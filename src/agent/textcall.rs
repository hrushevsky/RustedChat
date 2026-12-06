//! Text-mode tool calling: some local models (e.g. Qwen2.5-Coder) print a
//! call like `{"name": "read_file", "arguments": {...}}` as plain text instead
//! of using the `tool_calls` field. This module detects such calls and, for
//! models that cannot take `tool` messages at all, flattens tool history into
//! plain text.

use std::collections::HashMap;
use std::sync::LazyLock;

use regex::Regex;
use serde_json::{Map, Value};

use crate::providers::{Message, Role, ToolCall, ToolSpec};

static STRAY_TAGS: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"</?tool_call>").expect("static regex"));
static EMPTY_FENCES: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?s)```[A-Za-z_]*[ \t]*\n?\s*```").expect("static regex"));
/// `<function=NAME> ... </function>` with an optional `<tool_call>` wrapper:
/// the native format of Qwen3-Coder, which Ollama sometimes fails to recognize
/// (the opening `<tool_call>` is missing) and returns as plain text.
static XML_CALL: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?s)(?:<tool_call>\s*)?<function=([A-Za-z0-9_.\-]+)>(.*?)</function>(?:\s*</tool_call>)?",
    )
    .expect("static regex")
});
static XML_PARAM: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?s)<parameter=([A-Za-z0-9_.\-]+)>(.*?)</parameter>").expect("static regex")
});
static DANGLING_MARKER: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?:\s*</?tool_call>)+\s*$").expect("static regex"));
static BLANK_RUNS: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\n{3,}").expect("static regex"));

/// Finds tool calls written in the `<function=NAME><parameter=KEY>value</parameter></function>`
/// format. Only tools listed in `specs` count; parameter values are converted to
/// the JSON type the tool's schema declares. Returns the calls and the text
/// with the call blocks (and stray `<tool_call>` tags) removed.
pub fn extract_xml_calls(
    text: &str,
    specs: &[ToolSpec],
    next_id: &mut usize,
) -> (Vec<ToolCall>, String) {
    if !text.contains("<function=") {
        return (Vec::new(), text.to_string());
    }
    let mut calls = Vec::new();
    let mut remaining = String::new();
    let mut last = 0;
    for caps in XML_CALL.captures_iter(text) {
        let (Some(whole), Some(name), Some(body)) = (caps.get(0), caps.get(1), caps.get(2)) else {
            continue;
        };
        let Some(spec) = specs.iter().find(|s| s.name == name.as_str()) else {
            continue; // an unknown name is left in the text untouched
        };
        let mut args = Map::new();
        for param in XML_PARAM.captures_iter(body.as_str()) {
            let (Some(key), Some(raw)) = (param.get(1), param.get(2)) else {
                continue;
            };
            args.insert(
                key.as_str().to_string(),
                typed_value(spec, key.as_str(), raw.as_str()),
            );
        }
        *next_id += 1;
        calls.push(ToolCall {
            id: format!("text_call_{}", *next_id),
            name: spec.name.clone(),
            arguments: Value::Object(args).to_string(),
        });
        remaining.push_str(&text[last..whole.start()]);
        last = whole.end();
    }
    if calls.is_empty() {
        return (calls, text.to_string());
    }
    remaining.push_str(&text[last..]);
    let remaining = STRAY_TAGS.replace_all(&remaining, "");
    let remaining = BLANK_RUNS.replace_all(&remaining, "\n\n");
    (calls, remaining.trim().to_string())
}

/// One `<parameter>` value as JSON of the type the schema asks for. The value
/// sits on its own lines, so exactly one leading and one trailing newline are
/// dropped; everything else (indentation, blank lines) is kept as written.
fn typed_value(spec: &ToolSpec, key: &str, raw: &str) -> Value {
    let raw = raw.strip_prefix('\n').unwrap_or(raw);
    let raw = raw.strip_suffix('\n').unwrap_or(raw);
    let kind = spec
        .parameters
        .pointer(&format!("/properties/{key}/type"))
        .and_then(Value::as_str)
        .unwrap_or("string");
    match kind {
        "integer" | "number" | "boolean" | "array" | "object" => {
            serde_json::from_str(raw.trim()).unwrap_or_else(|_| Value::String(raw.to_string()))
        }
        _ => Value::String(raw.to_string()),
    }
}

/// Removes a `<tool_call>` / `</tool_call>` marker left dangling at the very end
/// of a reply. Some models (Qwen3-Coder through Ollama) start a tool call, end
/// the message and leave only the opening tag behind; it is noise, not content.
/// Markers in the middle of the text are left alone.
pub fn strip_dangling_markers(text: &str) -> String {
    DANGLING_MARKER.replace(text, "").into_owned()
}

/// Finds tool calls printed as JSON in `text`.
///
/// Only objects naming a tool from `known` count, so JSON that merely appears
/// in an explanation is left alone. Returns the calls and the text with the
/// call JSON (and its code fences / `<tool_call>` tags) removed.
/// `next_id` numbers the generated call ids.
pub fn extract_tool_calls(
    text: &str,
    known: &[String],
    next_id: &mut usize,
) -> (Vec<ToolCall>, String) {
    if !text.contains("\"name\"") {
        return (Vec::new(), text.to_string());
    }
    let mut calls = Vec::new();
    let mut spans: Vec<(usize, usize)> = Vec::new();
    let mut pos = 0;
    while let Some(rel) = text[pos..].find(['{', '[']) {
        let start = pos + rel;
        let mut values = serde_json::Deserializer::from_str(&text[start..]).into_iter::<Value>();
        if let Some(Ok(value)) = values.next() {
            let mut found = Vec::new();
            collect(&value, known, &mut found);
            if !found.is_empty() {
                let end = start + values.byte_offset();
                calls.extend(found);
                spans.push((start, end));
                pos = end;
                continue;
            }
        }
        pos = start + 1; // '{' and '[' are one byte, so this is a char boundary
    }
    if calls.is_empty() {
        return (Vec::new(), text.to_string());
    }

    let mut remaining = String::new();
    let mut last = 0;
    for (start, end) in spans {
        remaining.push_str(&text[last..start]);
        last = end;
    }
    remaining.push_str(&text[last..]);
    let remaining = STRAY_TAGS.replace_all(&remaining, "");
    let remaining = EMPTY_FENCES.replace_all(&remaining, "");
    let remaining = BLANK_RUNS.replace_all(&remaining, "\n\n");

    let calls = calls
        .into_iter()
        .map(|(name, arguments)| {
            *next_id += 1;
            ToolCall {
                id: format!("text_call_{}", *next_id),
                name,
                arguments,
            }
        })
        .collect();
    (calls, remaining.trim().to_string())
}

/// Collects `(name, arguments_json)` pairs from a parsed value, looking through
/// arrays and the usual wrappers.
fn collect(value: &Value, known: &[String], out: &mut Vec<(String, String)>) {
    match value {
        Value::Array(items) => items.iter().for_each(|v| collect(v, known, out)),
        Value::Object(obj) => {
            if let Some(call) = call_from_object(obj, known) {
                out.push(call);
                return;
            }
            for key in ["tool_call", "tool_calls", "function_call"] {
                if let Some(inner) = obj.get(key) {
                    collect(inner, known, out);
                }
            }
        }
        _ => {}
    }
}

fn call_from_object(obj: &Map<String, Value>, known: &[String]) -> Option<(String, String)> {
    // OpenAI style: {"type":"function","function":{"name":..,"arguments":..}}
    let source = match obj.get("function") {
        Some(Value::Object(f)) if f.contains_key("name") => f,
        _ => obj,
    };
    let name = source.get("name")?.as_str()?;
    if !known.iter().any(|k| k == name) {
        return None;
    }
    let args = ["arguments", "parameters", "args", "input"]
        .iter()
        .find_map(|k| source.get(*k));
    let arguments = match args {
        None | Some(Value::Null) => "{}".to_string(),
        Some(Value::String(s)) => s.clone(),
        Some(other) => other.to_string(),
    };
    Some((name.to_string(), arguments))
}

/// Instructions appended to the system prompt for models that get no `tools`
/// field: they describe the tools and the exact format to print.
pub fn text_mode_instructions(specs: &[ToolSpec]) -> String {
    let mut out = String::from(
        "\n\nYou can call tools. To call one, reply with ONLY a JSON object in this exact format \
         (you may put it in a ```json block) and nothing else:\n\
         {\"name\": \"<tool name>\", \"arguments\": {<arguments>}}\n\
         You will receive the tool result in the next message; then continue, or call another tool. \
         When you have what you need, answer normally without JSON.\n\nAvailable tools:\n",
    );
    for spec in specs {
        out.push_str(&format!(
            "- {}: {} Parameters (JSON schema): {}\n",
            spec.name, spec.description, spec.parameters
        ));
    }
    out
}

/// Rewrites tool history as plain text for models whose chat template cannot
/// represent tool calls: calls become JSON in the assistant text, results
/// become user messages (consecutive results are merged to keep roles alternating).
pub fn flatten_for_text_mode(messages: &[Message]) -> Vec<Message> {
    let mut names: HashMap<&str, &str> = HashMap::new();
    for m in messages {
        for c in &m.tool_calls {
            names.insert(c.id.as_str(), c.name.as_str());
        }
    }

    let mut out: Vec<Message> = Vec::with_capacity(messages.len());
    let mut last_was_tool_result = false;
    for m in messages {
        match m.role {
            Role::Assistant if !m.tool_calls.is_empty() => {
                let mut text = m.content.clone();
                for call in &m.tool_calls {
                    let args: Value = serde_json::from_str(&call.arguments)
                        .unwrap_or_else(|_| Value::String(call.arguments.clone()));
                    let json = serde_json::json!({ "name": call.name, "arguments": args });
                    if !text.is_empty() {
                        text.push_str("\n\n");
                    }
                    text.push_str(&format!("```json\n{json}\n```"));
                }
                out.push(Message::assistant(text));
                last_was_tool_result = false;
            }
            Role::Tool => {
                let name = m
                    .tool_call_id
                    .as_deref()
                    .and_then(|id| names.get(id))
                    .copied()
                    .unwrap_or("tool");
                let block = format!("Tool result ({name}):\n{}", m.content);
                match out.last_mut() {
                    Some(prev) if last_was_tool_result => {
                        prev.content.push_str("\n\n");
                        prev.content.push_str(&block);
                    }
                    _ => out.push(Message::user(block)),
                }
                last_was_tool_result = true;
            }
            _ => {
                out.push(m.clone());
                last_was_tool_result = false;
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn known() -> Vec<String> {
        vec!["read_file".into(), "list_dir".into(), "search".into()]
    }

    fn extract(text: &str) -> (Vec<ToolCall>, String) {
        extract_tool_calls(text, &known(), &mut 0)
    }

    fn call(name: &str, args: &str) -> (String, String) {
        (name.to_string(), args.to_string())
    }

    fn pairs(calls: &[ToolCall]) -> Vec<(String, String)> {
        calls
            .iter()
            .map(|c| (c.name.clone(), c.arguments.clone()))
            .collect()
    }

    #[test]
    fn plain_json_object() {
        let (calls, rest) =
            extract(r#"{"name": "read_file", "arguments": {"path": "src/main.rs"}}"#);
        assert_eq!(
            pairs(&calls),
            [call("read_file", r#"{"path":"src/main.rs"}"#)]
        );
        assert_eq!(rest, "");
        assert_eq!(calls[0].id, "text_call_1");
    }

    #[test]
    fn fenced_block_with_prose_around_it() {
        let text = "I will look at the file.\n\n```json\n{\"name\":\"read_file\",\"arguments\":{\"path\":\"a.rs\"}}\n```\n";
        let (calls, rest) = extract(text);
        assert_eq!(pairs(&calls), [call("read_file", r#"{"path":"a.rs"}"#)]);
        assert_eq!(rest, "I will look at the file.");
    }

    #[test]
    fn hermes_tool_call_tags() {
        let text = "<tool_call>\n{\"name\": \"list_dir\", \"arguments\": {\"path\": \"src\"}}\n</tool_call>";
        let (calls, rest) = extract(text);
        assert_eq!(pairs(&calls), [call("list_dir", r#"{"path":"src"}"#)]);
        assert_eq!(rest, "");
    }

    #[test]
    fn several_calls_and_arrays() {
        let text = r#"{"name":"list_dir","arguments":{}} then {"name":"search","arguments":{"pattern":"fn main"}}"#;
        let (calls, _) = extract(text);
        assert_eq!(calls.len(), 2);
        assert_eq!(calls[1].name, "search");
        assert_eq!(calls[1].id, "text_call_2");

        let (calls, _) = extract(
            r#"[{"name":"read_file","arguments":{"path":"a"}},{"name":"read_file","arguments":{"path":"b"}}]"#,
        );
        assert_eq!(calls.len(), 2);
    }

    #[test]
    fn accepts_parameters_key_string_arguments_and_openai_shape() {
        let (calls, _) = extract(r#"{"name":"read_file","parameters":{"path":"x"}}"#);
        assert_eq!(calls[0].arguments, r#"{"path":"x"}"#);
        let (calls, _) = extract(r#"{"name":"read_file","arguments":"{\"path\":\"x\"}"}"#);
        assert_eq!(calls[0].arguments, r#"{"path":"x"}"#);
        let (calls, _) = extract(
            r#"{"type":"function","function":{"name":"search","arguments":{"pattern":"a"}}}"#,
        );
        assert_eq!(pairs(&calls), [call("search", r#"{"pattern":"a"}"#)]);
        let (calls, _) = extract(r#"{"tool_call":{"name":"list_dir"}}"#);
        assert_eq!(pairs(&calls), [call("list_dir", "{}")]);
    }

    #[test]
    fn braces_inside_strings_do_not_confuse_the_scanner() {
        let (calls, _) = extract(
            r#"{"name":"search","arguments":{"pattern":"fn \\w+\\(\\) \\{ \"}\" "}} trailing"#,
        );
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].name, "search");
    }

    #[test]
    fn ignores_unknown_tools_invalid_json_and_ordinary_text() {
        for text in [
            r#"{"name":"rm_rf","arguments":{}}"#,
            r#"{"name": "read_file", "arguments": {"path": "#, // cut off
            r#"The config looks like {"name": "demo", "version": 1}."#,
            "just a normal answer with [a link](http://x) and {braces}",
            "",
        ] {
            let (calls, rest) = extract(text);
            assert!(calls.is_empty(), "{text}");
            assert_eq!(rest, text);
        }
    }

    #[test]
    fn finds_a_call_nested_in_an_unrelated_object() {
        let (calls, _) = extract(r#"{"thought":"x","action":{"name":"list_dir","arguments":{}}}"#);
        // The wrapper has no known name; the inner object is found by the rescan.
        assert_eq!(pairs(&calls), [call("list_dir", "{}")]);
    }

    #[test]
    fn non_ascii_text_around_calls_is_preserved() {
        let (calls, rest) = extract(
            "Зараз прочитаю файл: {\"name\":\"read_file\",\"arguments\":{\"path\":\"а.txt\"}} ось.",
        );
        assert_eq!(calls.len(), 1);
        assert_eq!(rest, "Зараз прочитаю файл:  ось.");
    }

    #[test]
    fn instructions_list_every_tool() {
        let specs = vec![ToolSpec {
            name: "read_file".into(),
            description: "Read.".into(),
            parameters: serde_json::json!({"type":"object"}),
        }];
        let text = text_mode_instructions(&specs);
        assert!(text.contains("- read_file: Read."));
        assert!(text.contains("\"name\": \"<tool name>\""));
    }

    #[test]
    fn flattens_tool_history_into_plain_text() {
        let mut assistant = Message::assistant("Looking.");
        assistant.tool_calls = vec![
            ToolCall {
                id: "1".into(),
                name: "list_dir".into(),
                arguments: "{}".into(),
            },
            ToolCall {
                id: "2".into(),
                name: "read_file".into(),
                arguments: r#"{"path":"a"}"#.into(),
            },
        ];
        let history = vec![
            Message::user("go"),
            assistant,
            Message::tool_result("1", "src/\n"),
            Message::tool_result("2", "1\tfn main\n"),
            Message::assistant("Done."),
        ];
        let flat = flatten_for_text_mode(&history);
        assert_eq!(flat.len(), 4, "two results merge into one user message");
        assert_eq!(flat[1].role, Role::Assistant);
        assert!(flat[1].tool_calls.is_empty());
        assert!(
            flat[1]
                .content
                .starts_with("Looking.\n\n```json\n{\"arguments\":{},\"name\":\"list_dir\"}")
        );
        assert_eq!(flat[2].role, Role::User);
        assert!(flat[2].content.contains("Tool result (list_dir):\nsrc/"));
        assert!(
            flat[2]
                .content
                .contains("Tool result (read_file):\n1\tfn main")
        );
        assert_eq!(flat[3], Message::assistant("Done."));
        // No `tool` role survives.
        assert!(flat.iter().all(|m| m.role != Role::Tool));
    }

    #[test]
    fn flattened_calls_can_be_parsed_back() {
        let mut assistant = Message::assistant("");
        assistant.tool_calls = vec![ToolCall {
            id: "1".into(),
            name: "read_file".into(),
            arguments: r#"{"path":"a.rs"}"#.into(),
        }];
        let flat = flatten_for_text_mode(&[assistant]);
        let (calls, _) = extract(&flat[0].content);
        assert_eq!(pairs(&calls), [call("read_file", r#"{"path":"a.rs"}"#)]);
    }

    #[test]
    fn dangling_tool_call_markers_at_the_end_are_removed() {
        assert_eq!(
            strip_dangling_markers("The kernel is 7.3.<tool_call>"),
            "The kernel is 7.3."
        );
        assert_eq!(strip_dangling_markers("Done.\n<tool_call>\n"), "Done.");
        assert_eq!(
            strip_dangling_markers("Done. </tool_call><tool_call>"),
            "Done."
        );
        assert_eq!(strip_dangling_markers("<tool_call>"), "");
        // Not at the end: untouched, as is any ordinary text.
        assert_eq!(
            strip_dangling_markers("use <tool_call> tags like so"),
            "use <tool_call> tags like so"
        );
        assert_eq!(strip_dangling_markers("plain answer"), "plain answer");
        assert_eq!(strip_dangling_markers(""), "");
    }

    fn specs() -> Vec<ToolSpec> {
        vec![
            ToolSpec {
                name: "run_command".into(),
                description: String::new(),
                parameters: serde_json::json!({"type":"object","properties":{"command":{"type":"string"}}}),
            },
            ToolSpec {
                name: "read_file".into(),
                description: String::new(),
                parameters: serde_json::json!({"type":"object","properties":{
                    "path":{"type":"string"},"start_line":{"type":"integer"}}}),
            },
            ToolSpec {
                name: "write_file".into(),
                description: String::new(),
                parameters: serde_json::json!({"type":"object","properties":{
                    "path":{"type":"string"},"content":{"type":"string"}}}),
            },
        ]
    }

    fn xml(text: &str) -> (Vec<ToolCall>, String) {
        extract_xml_calls(text, &specs(), &mut 0)
    }

    #[test]
    fn qwen3_xml_call_without_the_opening_tag_is_recovered() {
        // Exactly what Ollama returned as plain text for the user.
        let text = "I will use the `uname -r` command.\n\n<function=run_command>\n<parameter=command>\nuname -r\n</parameter>\n</function>\n</tool_call>";
        let (calls, rest) = xml(text);
        assert_eq!(
            pairs(&calls),
            [call("run_command", r#"{"command":"uname -r"}"#)]
        );
        assert_eq!(calls[0].id, "text_call_1");
        assert_eq!(rest, "I will use the `uname -r` command.");
    }

    #[test]
    fn xml_calls_with_the_wrapper_types_and_several_parameters() {
        let text = "<tool_call>\n<function=read_file>\n<parameter=path>\nsrc/main.rs\n</parameter>\n<parameter=start_line>\n10\n</parameter>\n</function>\n</tool_call>";
        let (calls, rest) = xml(text);
        assert_eq!(
            pairs(&calls),
            [call(
                "read_file",
                r#"{"path":"src/main.rs","start_line":10}"#
            )]
        );
        assert_eq!(rest, "");
    }

    #[test]
    fn multiline_values_keep_their_indentation() {
        let text = "<function=write_file>\n<parameter=path>\na.py\n</parameter>\n<parameter=content>\ndef f():\n    return 1\n\n</parameter>\n</function>";
        let (calls, _) = xml(text);
        let args: Value = serde_json::from_str(&calls[0].arguments).expect("json");
        assert_eq!(args["content"], "def f():\n    return 1\n");
        assert_eq!(args["path"], "a.py");
    }

    #[test]
    fn several_xml_calls_and_prose_between_them() {
        let text = "First.\n<function=run_command>\n<parameter=command>\nls\n</parameter>\n</function>\nThen.\n<function=run_command>\n<parameter=command>\npwd\n</parameter>\n</function>";
        let (calls, rest) = xml(text);
        assert_eq!(calls.len(), 2);
        assert_eq!(calls[1].id, "text_call_2");
        assert!(calls[1].arguments.contains("pwd"));
        assert_eq!(rest, "First.\n\nThen.");
    }

    #[test]
    fn unknown_functions_and_plain_text_are_left_alone() {
        let text = "<function=format_disk>\n<parameter=dev>\n/dev/sda\n</parameter>\n</function>";
        let (calls, rest) = xml(text);
        assert!(calls.is_empty());
        assert_eq!(rest, text);
        let (calls, rest) = xml("no markup here");
        assert!(calls.is_empty() && rest == "no markup here");
        // A call that was never closed is not guessed at.
        assert!(
            xml("<function=run_command>\n<parameter=command>\nls")
                .0
                .is_empty()
        );
    }
}
