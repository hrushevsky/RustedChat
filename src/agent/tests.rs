//! Tests of the agent loop with a scripted provider.

use std::collections::VecDeque;
use std::sync::Mutex;
use std::time::Duration;

use async_trait::async_trait;
use futures::stream::{self, BoxStream};

use super::*;
use crate::providers::Role;

type Script = Vec<Result<StreamEvent, ProviderError>>;

fn is_summarizer(request: &ChatRequest) -> bool {
    request
        .messages
        .first()
        .is_some_and(|m| m.content.contains("compress a conversation"))
}

/// Replays one scripted response per request and records the requests.
struct Scripted {
    responses: Mutex<VecDeque<Script>>,
    requests: Mutex<Vec<ChatRequest>>,
    /// When set, summarizer requests are answered with this text without
    /// using up the scripted responses.
    summarizer_reply: Option<String>,
}

impl Scripted {
    fn new(responses: Vec<Script>) -> Arc<Self> {
        Arc::new(Self {
            responses: Mutex::new(responses.into()),
            requests: Mutex::default(),
            summarizer_reply: None,
        })
    }

    fn with_summarizer(responses: Vec<Script>, reply: &str) -> Arc<Self> {
        Arc::new(Self {
            responses: Mutex::new(responses.into()),
            requests: Mutex::default(),
            summarizer_reply: Some(reply.to_string()),
        })
    }

    fn summarizer_requests(&self) -> Vec<ChatRequest> {
        self.requests().into_iter().filter(is_summarizer).collect()
    }

    fn requests(&self) -> Vec<ChatRequest> {
        self.requests.lock().expect("lock").clone()
    }
}

#[async_trait]
impl Provider for Scripted {
    async fn list_models(&self) -> Result<Vec<String>, ProviderError> {
        Ok(vec![])
    }

    async fn chat_stream(
        &self,
        request: ChatRequest,
        _cancel: CancellationToken,
    ) -> Result<BoxStream<'static, Result<StreamEvent, ProviderError>>, ProviderError> {
        let summarizing = is_summarizer(&request);
        self.requests.lock().expect("lock").push(request);
        if let (true, Some(reply)) = (summarizing, &self.summarizer_reply) {
            return Ok(stream::iter(vec![Ok(StreamEvent::Text(reply.clone()))]).boxed());
        }
        let next = self.responses.lock().expect("lock").pop_front();
        Ok(stream::iter(next.unwrap_or_default()).boxed())
    }
}

/// Answers every request with a fixed decision and remembers the requests.
struct Recording {
    decision: Decision,
    seen: Mutex<Vec<ApprovalRequest>>,
}

impl Recording {
    fn new(decision: Decision) -> Self {
        Self {
            decision,
            seen: Mutex::default(),
        }
    }

    fn seen(&self) -> Vec<ApprovalRequest> {
        self.seen.lock().expect("lock").clone()
    }
}

#[async_trait]
impl Approver for Recording {
    async fn approve(&self, request: &ApprovalRequest) -> Decision {
        self.seen.lock().expect("lock").push(request.clone());
        self.decision
    }
}

fn text(s: &str) -> Script {
    vec![Ok(StreamEvent::Text(s.into()))]
}

fn tool_call(id: &str, name: &str, args: &str) -> Script {
    vec![Ok(StreamEvent::ToolCalls(vec![ToolCall {
        id: id.into(),
        name: name.into(),
        arguments: args.into(),
    }]))]
}

fn model(native: bool, text_calls: bool) -> ModelInfo {
    ModelInfo {
        id: "m".into(),
        context_tokens: 8192,
        supports_native_tools: native,
        text_tool_calls: text_calls,
    }
}

fn project() -> (tempfile::TempDir, Arc<ToolContext>) {
    let dir = tempfile::tempdir().expect("tempdir");
    std::fs::write(dir.path().join("a.txt"), "hello from a\n").expect("write");
    let ctx = Arc::new(ToolContext::new(dir.path(), 4000).expect("ctx"));
    (dir, ctx)
}

fn params(
    provider: Arc<Scripted>,
    model: ModelInfo,
    tools: Option<Arc<ToolContext>>,
) -> TurnParams {
    TurnParams {
        provider,
        model,
        system_prompt: "sys".into(),
        history: vec![Message::user("hi")],
        tools,
        max_iterations: 10,
        approver: Arc::new(Recording::new(Decision::Approve)),
        summary: None,
        auto_compact: None,
        instructions: None,
    }
}

async fn collect(p: TurnParams, cancel: CancellationToken) -> Vec<AgentEvent> {
    let events = Mutex::new(Vec::new());
    run_turn(p, cancel, |e| events.lock().expect("lock").push(e)).await;
    events.into_inner().expect("lock")
}

fn messages(events: &[AgentEvent]) -> Vec<Message> {
    events
        .iter()
        .filter_map(|e| match e {
            AgentEvent::Message(m) => Some(m.clone()),
            _ => None,
        })
        .collect()
}

#[tokio::test]
async fn plain_chat_assembles_the_assistant_message() {
    let provider = Scripted::new(vec![vec![
        Ok(StreamEvent::Text("Hel".into())),
        Ok(StreamEvent::Text("lo".into())),
    ]]);
    let events = collect(
        params(provider, model(true, false), None),
        CancellationToken::new(),
    )
    .await;
    // The speed report is checked separately: its timings differ on every run.
    let (stats, rest): (Vec<_>, Vec<_>) = events
        .into_iter()
        .partition(|e| matches!(e, AgentEvent::Stats(_)));
    assert_eq!(
        rest,
        vec![
            AgentEvent::Delta("Hel".into()),
            AgentEvent::Delta("lo".into()),
            AgentEvent::Message(Message::assistant("Hello")),
            AgentEvent::Done(TurnOutcome::Completed),
        ]
    );
    let [AgentEvent::Stats(s)] = stats.as_slice() else {
        panic!("exactly one speed report expected: {stats:?}");
    };
    assert_eq!(
        (s.completion_tokens, s.estimated),
        (2, true),
        "no usage was reported"
    );
}

#[tokio::test]
async fn errors_keep_partial_text_and_report_failure() {
    let provider = Scripted::new(vec![vec![
        Ok(StreamEvent::Text("part".into())),
        Err(ProviderError::ContextExceeded("too long".into())),
    ]]);
    let events = collect(
        params(provider, model(true, false), None),
        CancellationToken::new(),
    )
    .await;
    assert_eq!(
        events.last(),
        Some(&AgentEvent::Done(TurnOutcome::Failed(
            ProviderError::ContextExceeded("too long".into())
        )))
    );
    assert!(events.contains(&AgentEvent::Message(Message::assistant("part"))));
}

#[tokio::test]
async fn cancellation_stops_a_hanging_stream() {
    // A stream that yields one item and then never ends.
    struct Hang;
    #[async_trait]
    impl Provider for Hang {
        async fn list_models(&self) -> Result<Vec<String>, ProviderError> {
            Ok(vec![])
        }
        async fn chat_stream(
            &self,
            _r: ChatRequest,
            _c: CancellationToken,
        ) -> Result<BoxStream<'static, Result<StreamEvent, ProviderError>>, ProviderError> {
            Ok(stream::iter(vec![Ok(StreamEvent::Text("x".into()))])
                .chain(stream::pending())
                .boxed())
        }
    }
    let p = TurnParams {
        provider: Arc::new(Hang),
        model: model(true, false),
        system_prompt: "sys".into(),
        history: vec![Message::user("hi")],
        tools: None,
        max_iterations: 5,
        approver: Arc::new(Recording::new(Decision::Approve)),
        summary: None,
        auto_compact: None,
        instructions: None,
    };
    let cancel = CancellationToken::new();
    let canceller = cancel.clone();
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(50)).await;
        canceller.cancel();
    });
    let events = tokio::time::timeout(Duration::from_secs(5), collect(p, cancel))
        .await
        .expect("run_turn must not hang after cancel");
    assert_eq!(
        events.last(),
        Some(&AgentEvent::Done(TurnOutcome::Cancelled))
    );
    assert!(events.contains(&AgentEvent::Message(Message::assistant("x"))));
}

#[tokio::test]
async fn native_tool_call_round_trip() {
    let (_d, tools) = project();
    let provider = Scripted::new(vec![
        tool_call("c1", "read_file", r#"{"path":"a.txt"}"#),
        text("The file says hello."),
    ]);
    let events = collect(
        params(provider.clone(), model(true, false), Some(tools)),
        CancellationToken::new(),
    )
    .await;

    let msgs = messages(&events);
    assert_eq!(msgs.len(), 3);
    assert_eq!(msgs[0].tool_calls[0].name, "read_file");
    assert_eq!(msgs[1].role, Role::Tool);
    assert_eq!(msgs[1].tool_call_id.as_deref(), Some("c1"));
    assert!(
        msgs[1].content.contains("1\thello from a"),
        "{}",
        msgs[1].content
    );
    assert_eq!(msgs[2], Message::assistant("The file says hello."));
    assert_eq!(
        events.last(),
        Some(&AgentEvent::Done(TurnOutcome::Completed))
    );

    let requests = provider.requests();
    assert_eq!(requests.len(), 2);
    let names: Vec<_> = requests[0].tools.iter().map(|t| t.name.as_str()).collect();
    assert_eq!(
        names,
        ["list_dir", "read_file", "search", "edit_file", "write_file"]
    );
    assert!(requests[0].messages[0].content.contains("project folder"));
    // The second request carries the call and its result.
    let second = &requests[1].messages;
    assert_eq!(second[2].tool_calls.len(), 1);
    assert_eq!(second[3].role, Role::Tool);
}

#[tokio::test]
async fn text_mode_call_is_detected_executed_and_cleaned() {
    let (_d, tools) = project();
    let provider = Scripted::new(vec![
        text(
            "Let me check.\n```json\n{\"name\":\"read_file\",\"arguments\":{\"path\":\"a.txt\"}}\n```",
        ),
        text("Done."),
    ]);
    let events = collect(
        params(provider.clone(), model(true, true), Some(tools)),
        CancellationToken::new(),
    )
    .await;
    let msgs = messages(&events);
    assert_eq!(msgs[0].content, "Let me check.");
    assert_eq!(msgs[0].tool_calls.len(), 1);
    assert_eq!(msgs[0].tool_calls[0].id, "text_call_1");
    assert!(msgs[1].content.contains("hello from a"));
    assert_eq!(msgs[2].content, "Done.");
}

#[tokio::test]
async fn text_calls_are_ignored_when_the_switch_is_off() {
    let (_d, tools) = project();
    let raw = "{\"name\":\"read_file\",\"arguments\":{\"path\":\"a.txt\"}}";
    let provider = Scripted::new(vec![text(raw)]);
    let events = collect(
        params(provider.clone(), model(true, false), Some(tools)),
        CancellationToken::new(),
    )
    .await;
    assert_eq!(messages(&events), vec![Message::assistant(raw)]);
    assert_eq!(provider.requests().len(), 1);
}

#[tokio::test]
async fn text_only_models_get_prompt_instructions_and_flattened_history() {
    let (_d, tools) = project();
    let provider = Scripted::new(vec![
        text("{\"name\":\"list_dir\",\"arguments\":{}}"),
        text("It has a.txt."),
    ]);
    let events = collect(
        params(provider.clone(), model(false, true), Some(tools)),
        CancellationToken::new(),
    )
    .await;
    assert_eq!(
        events.last(),
        Some(&AgentEvent::Done(TurnOutcome::Completed))
    );

    let requests = provider.requests();
    assert!(
        requests[0].tools.is_empty(),
        "no `tools` field for text-only models"
    );
    assert!(requests[0].messages[0].content.contains("Available tools"));
    let second = &requests[1].messages;
    assert!(
        second
            .iter()
            .all(|m| m.role != Role::Tool && m.tool_calls.is_empty())
    );
    assert!(
        second
            .last()
            .expect("last")
            .content
            .contains("Tool result (list_dir)")
    );
    assert!(second.last().expect("last").content.contains("a.txt"));
}

fn refusal() -> Script {
    vec![Err(ProviderError::Http {
        status: 400,
        message: "registry.ollama.ai/library/gemma3:12b does not support tools".into(),
    })]
}

#[tokio::test]
async fn a_server_that_refuses_tools_is_retried_in_text_mode() {
    let (_d, tools) = project();
    let provider = Scripted::new(vec![
        refusal(),
        text("{\"name\":\"list_dir\",\"arguments\":{}}"),
        text("It has a.txt."),
    ]);
    let events = collect(
        params(provider.clone(), model(true, false), Some(tools)),
        CancellationToken::new(),
    )
    .await;
    assert_eq!(
        events.last(),
        Some(&AgentEvent::Done(TurnOutcome::Completed))
    );
    assert!(events.contains(&AgentEvent::NativeToolsUnsupported("m".into())));
    assert!(
        events
            .iter()
            .any(|e| matches!(e, AgentEvent::Notice(n) if n.contains("text mode")))
    );
    let reqs = provider.requests();
    assert_eq!(reqs.len(), 3, "refused, retried, answered after the tool");
    assert!(!reqs[0].tools.is_empty(), "first try sends the tools field");
    assert!(reqs[1].tools.is_empty(), "the retry does not");
    assert!(reqs[1].messages[0].content.contains("Available tools"));
    // The tool call the model printed was executed.
    assert!(
        messages(&events)
            .iter()
            .any(|m| m.role == Role::Tool && m.content.contains("a.txt"))
    );
    // The refusal itself is not an error entry of the conversation.
    assert!(
        !events
            .iter()
            .any(|e| matches!(e, AgentEvent::Done(TurnOutcome::Failed(_))))
    );
}

#[tokio::test]
async fn the_refused_request_does_not_use_up_an_iteration() {
    let (_d, tools) = project();
    let provider = Scripted::new(vec![refusal(), text("hello")]);
    let mut p = params(provider.clone(), model(true, false), Some(tools));
    p.max_iterations = 1;
    let events = collect(p, CancellationToken::new()).await;
    assert_eq!(
        events.last(),
        Some(&AgentEvent::Done(TurnOutcome::Completed))
    );
    assert_eq!(messages(&events), vec![Message::assistant("hello")]);
}

#[tokio::test]
async fn other_errors_and_repeated_refusals_still_fail() {
    let (_d, tools) = project();
    // A refusal that keeps coming after the downgrade is reported, not looped on.
    let provider = Scripted::new(vec![refusal(), refusal(), refusal()]);
    let events = collect(
        params(provider.clone(), model(true, false), Some(tools)),
        CancellationToken::new(),
    )
    .await;
    assert!(matches!(
        events.last(),
        Some(AgentEvent::Done(TurnOutcome::Failed(_)))
    ));
    assert_eq!(provider.requests().len(), 2);

    let (_d, tools) = project();
    let provider = Scripted::new(vec![vec![Err(ProviderError::Http {
        status: 400,
        message: "something else is wrong".into(),
    })]]);
    let events = collect(
        params(provider.clone(), model(true, false), Some(tools)),
        CancellationToken::new(),
    )
    .await;
    assert!(matches!(
        events.last(),
        Some(AgentEvent::Done(TurnOutcome::Failed(_)))
    ));
    assert_eq!(provider.requests().len(), 1, "no retry for other errors");
    assert!(
        !events
            .iter()
            .any(|e| matches!(e, AgentEvent::NativeToolsUnsupported(_)))
    );
}

fn deltas(parts: &[&str]) -> Script {
    parts
        .iter()
        .map(|p| Ok(StreamEvent::Text((*p).into())))
        .collect()
}

fn reasoning_of(events: &[AgentEvent]) -> Vec<String> {
    events
        .iter()
        .filter_map(|e| match e {
            AgentEvent::Reasoning(t) => Some(t.clone()),
            _ => None,
        })
        .collect()
}

#[tokio::test]
async fn inline_think_blocks_are_shown_apart_and_kept_out_of_the_history() {
    // The tags are cut between deltas on purpose.
    let provider = Scripted::new(vec![deltas(&[
        "<thi",
        "nk>Two plus ",
        "two is four.</th",
        "ink>The answer is 4.",
    ])]);
    let events = collect(
        params(provider.clone(), model(true, false), None),
        CancellationToken::new(),
    )
    .await;
    assert_eq!(reasoning_of(&events), vec!["Two plus two is four."]);
    assert_eq!(
        messages(&events),
        vec![Message::assistant("The answer is 4.")]
    );
    // The reasoning arrives before the message it belongs to ...
    let at = |f: &dyn Fn(&AgentEvent) -> bool| events.iter().position(f).expect("event");
    assert!(
        at(&|e| matches!(e, AgentEvent::Reasoning(_)))
            < at(&|e| matches!(e, AgentEvent::Message(_)))
    );
    // ... and the answer deltas never contain it.
    let streamed: String = events
        .iter()
        .filter_map(|e| match e {
            AgentEvent::Delta(d) => Some(d.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(streamed, "The answer is 4.");
    let live: String = events
        .iter()
        .filter_map(|e| match e {
            AgentEvent::Thinking(d) => Some(d.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(live, "Two plus two is four.");
}

#[tokio::test]
async fn reasoning_from_a_separate_field_is_handled_the_same_way() {
    let provider = Scripted::new(vec![vec![
        Ok(StreamEvent::Thinking("Let me ".into())),
        Ok(StreamEvent::Thinking("check.".into())),
        Ok(StreamEvent::Text("Done.".into())),
    ]]);
    let events = collect(
        params(provider, model(true, false), None),
        CancellationToken::new(),
    )
    .await;
    assert_eq!(reasoning_of(&events), vec!["Let me check."]);
    assert_eq!(messages(&events), vec![Message::assistant("Done.")]);
    assert_eq!(
        events.last(),
        Some(&AgentEvent::Done(TurnOutcome::Completed))
    );
}

#[tokio::test]
async fn a_reply_with_only_a_closing_tag_is_split_when_it_ends() {
    let provider = Scripted::new(vec![text("I should add them.</think>\n4")]);
    let events = collect(
        params(provider, model(true, false), None),
        CancellationToken::new(),
    )
    .await;
    assert_eq!(reasoning_of(&events), vec!["I should add them."]);
    assert_eq!(messages(&events), vec![Message::assistant("4")]);
}

#[tokio::test]
async fn thinking_is_not_sent_back_and_tool_calls_inside_it_are_not_run() {
    let (_d, tools) = project();
    // The model "thinks" about a tool call (as text) and then really calls one.
    let provider = Scripted::new(vec![
        vec![
            Ok(StreamEvent::Text(
                "<think>maybe {\"name\":\"list_dir\",\"arguments\":{}}</think>".into(),
            )),
            Ok(StreamEvent::ToolCalls(vec![ToolCall {
                id: "c1".into(),
                name: "read_file".into(),
                arguments: r#"{"path":"a.txt"}"#.into(),
            }])),
        ],
        text("It says hello."),
    ]);
    let events = collect(
        params(provider.clone(), model(true, true), Some(tools)),
        CancellationToken::new(),
    )
    .await;
    let calls: Vec<String> = messages(&events)
        .iter()
        .flat_map(|m| m.tool_calls.iter().map(|c| c.name.clone()))
        .collect();
    assert_eq!(calls, ["read_file"], "only the real call ran");
    // The second request carries no trace of the thinking.
    for m in &provider.requests()[1].messages {
        assert!(!m.content.contains("maybe"), "{:?}", m.content);
        assert!(!m.content.contains("<think>"), "{:?}", m.content);
    }
}

#[tokio::test]
async fn a_model_that_cannot_use_tools_gets_plain_chat() {
    let (_d, tools) = project();
    let provider = Scripted::new(vec![text("hi")]);
    let _ = collect(
        params(provider.clone(), model(false, false), Some(tools)),
        CancellationToken::new(),
    )
    .await;
    let req = &provider.requests()[0];
    assert!(req.tools.is_empty());
    assert_eq!(req.messages[0].content, "sys");
}

#[tokio::test]
async fn iteration_cap_stops_runaway_tool_loops() {
    let (_d, tools) = project();
    let provider = Scripted::new(
        (0..10)
            .map(|i| tool_call(&format!("c{i}"), "list_dir", "{}"))
            .collect(),
    );
    let mut p = params(provider.clone(), model(true, false), Some(tools));
    p.max_iterations = 3;
    let events = collect(p, CancellationToken::new()).await;
    assert_eq!(
        events.last(),
        Some(&AgentEvent::Done(TurnOutcome::IterationLimit(3)))
    );
    assert_eq!(provider.requests().len(), 3);
    // Every call got its result.
    let msgs = messages(&events);
    assert_eq!(msgs.iter().filter(|m| !m.tool_calls.is_empty()).count(), 3);
    assert_eq!(msgs.iter().filter(|m| m.role == Role::Tool).count(), 3);
}

#[tokio::test]
async fn sandbox_violations_come_back_as_errors_and_the_loop_continues() {
    let (_d, tools) = project();
    let provider = Scripted::new(vec![
        tool_call("c1", "read_file", r#"{"path":"../../etc/passwd"}"#),
        text("I cannot read that."),
    ]);
    let events = collect(
        params(provider, model(true, false), Some(tools)),
        CancellationToken::new(),
    )
    .await;
    let msgs = messages(&events);
    assert!(msgs[1].content.starts_with("Error:"), "{}", msgs[1].content);
    assert!(msgs[1].content.contains("'..'"));
    assert_eq!(
        events.last(),
        Some(&AgentEvent::Done(TurnOutcome::Completed))
    );
}

#[tokio::test]
async fn tool_calls_without_a_project_folder_are_answered_with_an_error() {
    let provider = Scripted::new(vec![tool_call("c1", "list_dir", "{}"), text("ok")]);
    let events = collect(
        params(provider, model(true, false), None),
        CancellationToken::new(),
    )
    .await;
    let msgs = messages(&events);
    assert!(msgs[1].content.contains("tools are not available"));
}

#[tokio::test]
async fn an_exact_call_that_keeps_failing_gets_a_stop_repeating_hint() {
    let (_d, tools) = project();
    let bad = r#"{"path":"missing.txt"}"#;
    let provider = Scripted::new(vec![
        tool_call("c1", "read_file", bad),
        tool_call("c2", "read_file", bad),
        tool_call("c3", "read_file", r#"{"path":"also-missing.txt"}"#),
        text("giving up"),
    ]);
    let events = collect(
        params(provider, model(true, false), Some(tools)),
        CancellationToken::new(),
    )
    .await;
    let results: Vec<String> = messages(&events)
        .into_iter()
        .filter(|m| m.role == Role::Tool)
        .map(|m| m.content)
        .collect();
    assert_eq!(results.len(), 3);
    assert!(!results[0].contains("already failed"), "{}", results[0]);
    assert!(results[1].contains("already failed"), "{}", results[1]);
    assert!(
        !results[2].contains("already failed"),
        "a different call starts fresh: {}",
        results[2]
    );
}

const EDIT_A: &str =
    r#"{"path":"a.txt","old_string":"hello from a","new_string":"goodbye from a"}"#;

#[tokio::test]
async fn approved_edits_are_applied_and_journaled() {
    let (dir, tools) = project();
    let provider = Scripted::new(vec![tool_call("c1", "edit_file", EDIT_A), text("Edited.")]);
    let approver = Arc::new(Recording::new(Decision::Approve));
    let mut p = params(provider, model(true, false), Some(tools.clone()));
    p.approver = approver.clone();
    let events = collect(p, CancellationToken::new()).await;

    assert_eq!(
        std::fs::read_to_string(dir.path().join("a.txt")).expect("read"),
        "goodbye from a\n"
    );
    let seen = approver.seen();
    assert_eq!(seen.len(), 1);
    assert!(
        matches!(&seen[0], ApprovalRequest::Change { path, diff, .. }
            if path == "a.txt" && diff.contains("+goodbye from a"))
    );
    let msgs = messages(&events);
    assert_eq!(msgs[1].content, "Edited a.txt (+1 -1 lines)");
    assert_eq!(tools.journal().len(), 1);
    assert_eq!(
        events.last(),
        Some(&AgentEvent::Done(TurnOutcome::Completed))
    );
}

#[tokio::test]
async fn rejected_edits_change_nothing_and_the_model_is_told() {
    let (dir, tools) = project();
    let provider = Scripted::new(vec![
        tool_call("c1", "edit_file", EDIT_A),
        text("Understood, I will not change it."),
    ]);
    let mut p = params(provider, model(true, false), Some(tools.clone()));
    p.approver = Arc::new(Recording::new(Decision::Reject));
    let events = collect(p, CancellationToken::new()).await;

    assert_eq!(
        std::fs::read_to_string(dir.path().join("a.txt")).expect("read"),
        "hello from a\n"
    );
    let msgs = messages(&events);
    assert!(
        msgs[1].content.starts_with("Rejected by the user"),
        "{}",
        msgs[1].content
    );
    assert_eq!(tools.journal().len(), 0);
    assert_eq!(
        events.last(),
        Some(&AgentEvent::Done(TurnOutcome::Completed))
    );
}

#[tokio::test]
async fn invalid_edits_fail_without_bothering_the_user() {
    let (_d, tools) = project();
    let provider = Scripted::new(vec![
        tool_call(
            "c1",
            "edit_file",
            r#"{"path":"a.txt","old_string":"not in the file","new_string":"x"}"#,
        ),
        text("ok"),
    ]);
    let approver = Arc::new(Recording::new(Decision::Approve));
    let mut p = params(provider, model(true, false), Some(tools));
    p.approver = approver.clone();
    let events = collect(p, CancellationToken::new()).await;
    assert!(
        approver.seen().is_empty(),
        "no approval for a call that cannot work"
    );
    assert!(messages(&events)[1].content.contains("was not found"));
}

#[tokio::test]
async fn cancelling_while_waiting_for_approval_rejects_and_stops() {
    struct Never;
    #[async_trait]
    impl Approver for Never {
        async fn approve(&self, _r: &ApprovalRequest) -> Decision {
            std::future::pending().await
        }
    }
    let (dir, tools) = project();
    let provider = Scripted::new(vec![tool_call("c1", "edit_file", EDIT_A)]);
    let mut p = params(provider, model(true, false), Some(tools));
    p.approver = Arc::new(Never);
    let cancel = CancellationToken::new();
    let canceller = cancel.clone();
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(80)).await;
        canceller.cancel();
    });
    let events = tokio::time::timeout(Duration::from_secs(5), collect(p, cancel))
        .await
        .expect("must not hang while waiting for the user");
    assert_eq!(
        events.last(),
        Some(&AgentEvent::Done(TurnOutcome::Cancelled))
    );
    assert_eq!(
        std::fs::read_to_string(dir.path().join("a.txt")).expect("read"),
        "hello from a\n"
    );
    // The call still got an answer, so the history stays consistent.
    assert!(messages(&events)[1].content.starts_with("Rejected"));
}

#[tokio::test]
async fn commands_are_hidden_unless_enabled_and_always_ask() {
    let dir = tempfile::tempdir().expect("tempdir");

    // Disabled: not offered, and a call is refused without asking.
    let off = Arc::new(ToolContext::new(dir.path(), 4000).expect("ctx"));
    let provider = Scripted::new(vec![
        tool_call("c1", "run_command", r#"{"command":"echo hi"}"#),
        text("ok"),
    ]);
    let approver = Arc::new(Recording::new(Decision::Approve));
    let mut p = params(provider.clone(), model(true, false), Some(off));
    p.approver = approver.clone();
    let events = collect(p, CancellationToken::new()).await;
    assert!(
        provider.requests()[0]
            .tools
            .iter()
            .all(|t| t.name != "run_command")
    );
    assert!(messages(&events)[1].content.contains("disabled"));
    assert!(approver.seen().is_empty());

    // Enabled: offered, and the exact command is shown for approval.
    let on = Arc::new(
        ToolContext::new(dir.path(), 4000)
            .expect("ctx")
            .with_commands(true, 10),
    );
    let provider = Scripted::new(vec![
        tool_call("c1", "run_command", r#"{"command":"echo hi"}"#),
        text("ok"),
    ]);
    let approver = Arc::new(Recording::new(Decision::Approve));
    let mut p = params(provider.clone(), model(true, false), Some(on));
    p.approver = approver.clone();
    let events = collect(p, CancellationToken::new()).await;
    assert!(
        provider.requests()[0]
            .tools
            .iter()
            .any(|t| t.name == "run_command")
    );
    assert!(
        matches!(&approver.seen()[0], ApprovalRequest::Command { command, .. } if command == "echo hi")
    );
    let result = &messages(&events)[1].content;
    assert!(
        result.starts_with("exit code: 0") && result.contains("hi"),
        "{result}"
    );
}

// ---- context compaction ------------------------------------------------

fn long_history(turns: usize) -> Vec<Message> {
    let mut h = Vec::new();
    for i in 0..turns {
        h.push(Message::user(format!("question {i} {}", "x".repeat(300))));
        h.push(Message::assistant(format!(
            "answer {i} {}",
            "y".repeat(300)
        )));
    }
    h.push(Message::user("the current question"));
    h
}

fn compacting_params(provider: Arc<Scripted>, history: Vec<Message>) -> TurnParams {
    let mut p = params(provider, model(true, false), None);
    p.model.context_tokens = 600;
    p.history = history;
    p.auto_compact = Some(0.75);
    p
}

#[tokio::test]
async fn a_full_context_is_compacted_before_the_request() {
    let provider = Scripted::with_summarizer(
        vec![text("Final answer.")],
        "Summary: the user asked ten things.",
    );
    let events = collect(
        compacting_params(provider.clone(), long_history(6)),
        CancellationToken::new(),
    )
    .await;

    let compacted = events.iter().find_map(|e| match e {
        AgentEvent::Compacted {
            summary,
            covered,
            before_tokens,
            after_tokens,
        } => Some((summary.clone(), *covered, *before_tokens, *after_tokens)),
        _ => None,
    });
    let (summary, covered, before, after) = compacted.expect("a compaction event");
    assert_eq!(summary, "Summary: the user asked ten things.");
    assert_eq!(
        covered, 10,
        "all but the last exchange, which still fits the kept budget"
    );
    assert!(after < before / 2, "{before} -> {after}");
    assert_eq!(
        events.last(),
        Some(&AgentEvent::Done(TurnOutcome::Completed))
    );
    assert_eq!(messages(&events), vec![Message::assistant("Final answer.")]);

    // The summarizer saw the old turns (in as many chunks as the small window needs) without tools...
    let summarizer = provider.summarizer_requests();
    assert!(!summarizer.is_empty());
    assert!(summarizer.iter().all(|r| r.tools.is_empty()));
    assert!(summarizer[0].messages[1].content.contains("question 0"));
    // ...and each chunk builds on the summary so far.
    if summarizer.len() > 1 {
        assert!(
            summarizer[1].messages[1]
                .content
                .contains("Summary: the user asked ten things.")
        );
    }
    // The real request carries the summary in the system prompt and only the current turn.
    let requests = provider.requests();
    let last = &requests.last().expect("final request").messages;
    assert!(
        last[0]
            .content
            .contains("Summary: the user asked ten things.")
    );
    assert!(last[0].content.contains("summarized to save context"));
    assert_eq!(
        last.len(),
        4,
        "system prompt + last exchange + current question"
    );
    assert!(last[1].content.starts_with("question 5"));
    assert_eq!(last[3], Message::user("the current question"));
}

#[tokio::test]
async fn nothing_is_compacted_below_the_threshold_or_when_disabled() {
    // Small conversation: well under 75 % of the window.
    let provider = Scripted::new(vec![text("hi")]);
    let mut p = compacting_params(provider.clone(), vec![Message::user("hello")]);
    p.model.context_tokens = 8192;
    let events = collect(p, CancellationToken::new()).await;
    assert!(
        !events
            .iter()
            .any(|e| matches!(e, AgentEvent::Compacted { .. }))
    );
    assert_eq!(provider.requests().len(), 1);

    // Big conversation but compaction switched off: no summarizer request.
    let provider = Scripted::new(vec![text("hi")]);
    let mut p = compacting_params(provider.clone(), long_history(6));
    p.auto_compact = None;
    let events = collect(p, CancellationToken::new()).await;
    assert!(
        !events
            .iter()
            .any(|e| matches!(e, AgentEvent::Compacted { .. }))
    );
    assert_eq!(provider.requests().len(), 1);
    assert_eq!(provider.requests()[0].messages.len(), 1 + 13);
}

#[tokio::test]
async fn an_earlier_summary_is_merged_not_lost() {
    let provider = Scripted::with_summarizer(vec![text("ok")], "Merged summary.");
    let mut p = compacting_params(provider.clone(), long_history(6));
    p.summary = Some("OLD SUMMARY: the project is a Rust GUI.".into());
    let events = collect(p, CancellationToken::new()).await;
    assert!(events.iter().any(
        |e| matches!(e, AgentEvent::Compacted { summary, .. } if summary == "Merged summary.")
    ));
    let summarizer = provider.summarizer_requests();
    assert!(
        summarizer[0].messages[1]
            .content
            .contains("OLD SUMMARY: the project is a Rust GUI.")
    );
    let requests = provider.requests();
    let system = &requests.last().expect("final").messages[0].content;
    assert!(system.contains("Merged summary."));
    assert!(!system.contains("OLD SUMMARY"));
}

#[tokio::test]
async fn a_failed_summary_does_not_stop_the_turn() {
    let provider = Scripted::new(vec![
        vec![Err(ProviderError::Http {
            status: 500,
            message: "boom".into(),
        })],
        text("answer anyway"),
    ]);
    let events = collect(
        compacting_params(provider.clone(), long_history(6)),
        CancellationToken::new(),
    )
    .await;
    let notice = events.iter().find_map(|e| match e {
        AgentEvent::Notice(t) => Some(t.clone()),
        _ => None,
    });
    assert!(notice.expect("a notice").contains("Could not summarize"));
    assert!(
        !events
            .iter()
            .any(|e| matches!(e, AgentEvent::Compacted { .. }))
    );
    assert_eq!(messages(&events), vec![Message::assistant("answer anyway")]);
    assert_eq!(
        events.last(),
        Some(&AgentEvent::Done(TurnOutcome::Completed))
    );
}

#[tokio::test]
async fn one_huge_turn_drops_old_tool_outputs_instead() {
    // A single turn: there is no earlier turn to summarize.
    let mut history = vec![Message::user("read everything")];
    for i in 0..4 {
        let mut call = Message::assistant("");
        call.tool_calls.push(ToolCall {
            id: format!("c{i}"),
            name: "read_file".into(),
            arguments: "{}".into(),
        });
        history.push(call);
        history.push(Message::tool_result(format!("c{i}"), "z".repeat(1500)));
    }
    let provider = Scripted::new(vec![text("done")]);
    let mut p = compacting_params(provider.clone(), history);
    p.model.context_tokens = 1500;
    let events = collect(p, CancellationToken::new()).await;

    let notice = events.iter().find_map(|e| match e {
        AgentEvent::Notice(t) => Some(t.clone()),
        _ => None,
    });
    assert!(notice.expect("a notice").contains("Old tool outputs"));
    assert_eq!(
        provider.requests().len(),
        1,
        "no summarizer call is possible"
    );
    let sent = &provider.requests()[0].messages;
    let stubs = sent
        .iter()
        .filter(|m| m.content == "[output omitted to save context]")
        .count();
    assert_eq!(stubs, 2, "all but the last two tool outputs are dropped");
    assert!(
        sent.iter().filter(|m| m.role == Role::Tool).count() == 4,
        "calls keep their results"
    );
}

#[tokio::test]
async fn the_servers_token_count_triggers_compaction_mid_turn() {
    // The estimate says "fits", but after the first reply the server reports a nearly full window.
    let (_d, tools) = project();
    let first: Script = vec![
        Ok(StreamEvent::ToolCalls(vec![ToolCall {
            id: "c1".into(),
            name: "list_dir".into(),
            arguments: "{}".into(),
        }])),
        Ok(StreamEvent::Usage(crate::providers::Usage {
            prompt_tokens: 1900,
            completion_tokens: 20,
        })),
    ];
    let provider =
        Scripted::with_summarizer(vec![first, text("final")], "Summary of the earlier talk.");
    let mut history = long_history(2);
    history.pop(); // drop the generic final question
    history.push(Message::user("list the files please"));
    let mut p = params(provider.clone(), model(true, false), Some(tools));
    p.model.context_tokens = 2000;
    p.history = history;
    p.auto_compact = Some(0.75);
    let events = collect(p, CancellationToken::new()).await;

    assert!(
        events
            .iter()
            .any(|e| matches!(e, AgentEvent::Compacted { .. })),
        "{events:?}"
    );
    assert_eq!(
        events.last(),
        Some(&AgentEvent::Done(TurnOutcome::Completed))
    );
    let requests = provider.requests();
    // 1st request had no summary; the last one has it and still holds the current turn.
    assert!(
        !requests[0].messages[0]
            .content
            .contains("Summary of the earlier talk.")
    );
    let last = &requests.last().expect("final").messages;
    assert!(last[0].content.contains("Summary of the earlier talk."));
    assert!(last.contains(&Message::user("list the files please")));
    assert!(
        last.iter().any(|m| m.role == Role::Tool),
        "the tool result stays with its call"
    );
    assert!(
        !last.iter().any(|m| m.content.contains("question 0")),
        "old turns are gone"
    );
}

#[tokio::test]
async fn a_dangling_tool_call_marker_is_not_shown_to_the_user() {
    let provider = Scripted::new(vec![text("The kernel is 7.3.<tool_call>")]);
    let events = collect(
        params(provider, model(true, false), None),
        CancellationToken::new(),
    )
    .await;
    assert_eq!(
        messages(&events),
        vec![Message::assistant("The kernel is 7.3.")]
    );
    assert_eq!(
        events.last(),
        Some(&AgentEvent::Done(TurnOutcome::Completed))
    );
}

#[tokio::test]
async fn qwen3_xml_calls_are_executed_even_with_text_tool_calls_off() {
    let (_d, tools) = project();
    let xml = "Let me look.\n\n<function=list_dir>\n</function>\n</tool_call>";
    let provider = Scripted::new(vec![text(xml), text("It has a.txt.")]);
    let events = collect(
        params(provider.clone(), model(true, false), Some(tools)),
        CancellationToken::new(),
    )
    .await;
    let msgs = messages(&events);
    assert_eq!(msgs[0].content, "Let me look.");
    assert_eq!(msgs[0].tool_calls[0].name, "list_dir");
    assert!(msgs[1].content.contains("a.txt"), "{}", msgs[1].content);
    assert_eq!(msgs[2].content, "It has a.txt.");
    assert_eq!(
        events.last(),
        Some(&AgentEvent::Done(TurnOutcome::Completed))
    );
}

#[tokio::test]
async fn xml_calls_are_only_executed_for_tools_that_are_on() {
    // run_command is off: its XML call must stay plain text and never run.
    let (_d, tools) = project();
    let xml = "<function=run_command>\n<parameter=command>\necho pwned\n</parameter>\n</function>";
    let provider = Scripted::new(vec![text(xml)]);
    let events = collect(
        params(provider, model(true, false), Some(tools)),
        CancellationToken::new(),
    )
    .await;
    let msgs = messages(&events);
    assert_eq!(msgs.len(), 1);
    assert!(msgs[0].tool_calls.is_empty());
    assert_eq!(
        events.last(),
        Some(&AgentEvent::Done(TurnOutcome::Completed))
    );
}

// ---- generation speed ---------------------------------------------------

/// Sends its items with pauses in between, like a real model would.
struct Paced {
    steps: Vec<(u64, StreamEvent)>,
}

#[async_trait]
impl Provider for Paced {
    async fn list_models(&self) -> Result<Vec<String>, ProviderError> {
        Ok(vec![])
    }
    async fn chat_stream(
        &self,
        _r: ChatRequest,
        _c: CancellationToken,
    ) -> Result<BoxStream<'static, Result<StreamEvent, ProviderError>>, ProviderError> {
        let steps = self.steps.clone();
        Ok(stream::iter(steps)
            .then(|(pause_ms, event)| async move {
                tokio::time::sleep(Duration::from_millis(pause_ms)).await;
                Ok(event)
            })
            .boxed())
    }
}

#[tokio::test]
async fn speed_is_measured_from_the_stream_and_the_servers_token_count() {
    let provider = Arc::new(Paced {
        steps: vec![
            (150, StreamEvent::Text("Hello ".into())), // time to first token
            (400, StreamEvent::Text("world".into())),  // generation time
            (
                0,
                StreamEvent::Usage(crate::providers::Usage {
                    prompt_tokens: 30,
                    completion_tokens: 60,
                }),
            ),
        ],
    });
    let p = TurnParams {
        provider,
        model: model(true, false),
        system_prompt: "sys".into(),
        history: vec![Message::user("hi")],
        tools: None,
        max_iterations: 3,
        approver: Arc::new(Recording::new(Decision::Approve)),
        summary: None,
        auto_compact: None,
        instructions: None,
    };
    let events = collect(p, CancellationToken::new()).await;
    let stats = events
        .iter()
        .find_map(|e| match e {
            AgentEvent::Stats(s) => Some(*s),
            _ => None,
        })
        .expect("a speed report");
    assert_eq!((stats.completion_tokens, stats.estimated), (60, false));
    assert!(
        stats.first_token >= Duration::from_millis(150)
            && stats.first_token < Duration::from_millis(1500),
        "{:?}",
        stats.first_token
    );
    assert!(
        stats.generation >= Duration::from_millis(400),
        "{:?}",
        stats.generation
    );
    let speed = stats.tokens_per_second().expect("measurable speed");
    assert!(
        (5.0..=150.0).contains(&speed),
        "60 tokens over >= 0.4 s: {speed}"
    );
    // The report comes right after the reply it describes.
    let pos = |f: fn(&AgentEvent) -> bool| events.iter().position(f).expect("event");
    assert!(
        pos(|e| matches!(e, AgentEvent::Message(_))) < pos(|e| matches!(e, AgentEvent::Stats(_)))
    );
}

#[tokio::test]
async fn a_failed_reply_has_no_speed_report() {
    let provider = Scripted::new(vec![vec![Err(ProviderError::Http {
        status: 500,
        message: "x".into(),
    })]]);
    let events = collect(
        params(provider, model(true, false), None),
        CancellationToken::new(),
    )
    .await;
    assert!(!events.iter().any(|e| matches!(e, AgentEvent::Stats(_))));
}

// ---- project instructions (AGENTS.md) --------------------------------------

fn instructions(text: &str, truncated: bool) -> Instructions {
    Instructions {
        file_name: "AGENTS.md".into(),
        text: text.into(),
        truncated,
        file_bytes: text.len(),
    }
}

#[tokio::test]
async fn project_instructions_are_part_of_the_system_prompt() {
    let (_d, tools) = project();
    let provider = Scripted::new(vec![text("ok")]);
    let mut p = params(provider.clone(), model(true, false), Some(tools));
    p.instructions = Some(instructions(
        "Always run cargo fmt before finishing.",
        false,
    ));
    p.summary = Some("The user is porting the parser.".into());
    let _ = collect(p, CancellationToken::new()).await;
    let system = &provider.requests()[0].messages[0].content;
    assert!(
        system.contains("Project instructions from AGENTS.md"),
        "{system}"
    );
    assert!(system.contains("Always run cargo fmt before finishing."));
    assert!(
        system.contains("The user is porting the parser."),
        "the summary is still there"
    );
    assert!(
        system.find("Always run cargo fmt").expect("instr")
            < system.find("porting the parser").expect("summary"),
        "instructions come before the conversation summary"
    );
    assert!(!system.contains("cut to fit"), "{system}");
}

#[tokio::test]
async fn a_shortened_file_says_so_and_no_folder_means_no_instructions() {
    let (_d, tools) = project();
    let provider = Scripted::new(vec![text("ok")]);
    let mut p = params(provider.clone(), model(true, false), Some(tools));
    p.instructions = Some(instructions("Rule one.", true));
    let _ = collect(p, CancellationToken::new()).await;
    assert!(
        provider.requests()[0].messages[0]
            .content
            .contains("cut to fit the context window")
    );

    // Plain chat (no project folder): the file does not apply.
    let provider = Scripted::new(vec![text("ok")]);
    let mut p = params(provider.clone(), model(true, false), None);
    p.instructions = Some(instructions("Rule one.", false));
    let _ = collect(p, CancellationToken::new()).await;
    assert_eq!(provider.requests()[0].messages[0].content, "sys");
}

#[test]
fn instructions_count_towards_the_prompt_size() {
    let (_d, tools) = project();
    let est = HeuristicEstimator;
    let m = model(true, false);
    let without = prompt_setup("sys", Some(&tools), &m, None, None).tokens(&est);
    let big = instructions(&"Use four spaces. ".repeat(100), false);
    let with = prompt_setup("sys", Some(&tools), &m, None, Some(&big)).tokens(&est);
    assert!(with > without + 300, "{without} -> {with}");
}
