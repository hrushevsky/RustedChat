//! Live check against the real server from the user's config file.
//! Ignored by default: `cargo test --test live_ollama -- --ignored --nocapture`.

use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use rustedchat::agent::{AgentEvent, Approver, Decision, TurnOutcome, TurnParams, run_turn};
use rustedchat::backend::{BackendStatus, Launcher};
use rustedchat::config::{Config, config_path};
use rustedchat::providers::{self, Message};
use rustedchat::tools::ApprovalRequest;
use tokio_util::sync::CancellationToken;

/// Approves everything and records what was asked.
#[derive(Default)]
struct AutoApprove(Mutex<Vec<ApprovalRequest>>);

#[async_trait]
impl Approver for AutoApprove {
    async fn approve(&self, request: &ApprovalRequest) -> Decision {
        self.0.lock().expect("lock").push(request.clone());
        Decision::Approve
    }
}

#[tokio::test]
#[ignore = "talks to the real server configured in the user's config"]
async fn user_config_provider_answers_a_chat() {
    let path = config_path().expect("config path");
    let config = Config::load_or_create(&path).expect("config loads");
    let provider_cfg = config.providers[0].clone();
    println!(
        "provider: {} at {}",
        provider_cfg.name, provider_cfg.base_url
    );

    // The same step the GUI performs at start-up.
    let launcher = Launcher::new();
    let status = launcher.ensure_running(&provider_cfg, |_| {}).await;
    assert_eq!(status, BackendStatus::Ready, "backend must come up");
    println!("backend ready; started by us: {:?}", launcher.started());

    let provider = providers::build(&provider_cfg).expect("provider builds");
    let discovered = provider.list_models().await.expect("model discovery");
    println!("discovered: {discovered:?}");
    let models = provider_cfg.resolve_models(&discovered);
    let model = models.first().expect("at least one model").clone();
    println!("using {} (ctx {})", model.id, model.context_tokens);

    let events = Arc::new(Mutex::new(Vec::new()));
    let sink = events.clone();
    run_turn(
        TurnParams {
            provider: Arc::clone(&provider),
            model,
            system_prompt: "Reply with one short sentence.".into(),
            history: vec![Message::user("Say hello in Ukrainian.")],
            tools: None,
            max_iterations: 5,
            approver: Arc::new(AutoApprove::default()),
            summary: None,
            auto_compact: None,
            instructions: None,
        },
        CancellationToken::new(),
        move |e| sink.lock().expect("lock").push(e),
    )
    .await;

    let events = events.lock().expect("lock");
    let reply = events.iter().find_map(|e| match e {
        AgentEvent::Message(m) => Some(m.content.clone()),
        _ => None,
    });
    println!("reply: {reply:?}");
    assert_eq!(
        events.last(),
        Some(&AgentEvent::Done(TurnOutcome::Completed))
    );
    assert!(reply.is_some_and(|r| !r.trim().is_empty()));
}

#[tokio::test]
#[ignore = "talks to the real server configured in the user's config"]
async fn real_model_uses_the_file_tools() {
    use rustedchat::tools::ToolContext;

    let config = Config::load_or_create(&config_path().expect("path")).expect("config loads");
    let provider_cfg = config.providers[0].clone();
    let provider = providers::build(&provider_cfg).expect("provider builds");
    let model = provider_cfg
        .resolve_models(&provider.list_models().await.expect("discovery"))
        .remove(0);

    let project = tempfile::tempdir().expect("tempdir");
    std::fs::create_dir(project.path().join("docs")).expect("mkdir");
    std::fs::write(
        project.path().join("docs/notes.txt"),
        "Meeting notes\nThe launch codeword is PELICAN-4821.\n",
    )
    .expect("write");
    std::fs::write(project.path().join("README.md"), "# Demo\n").expect("write");
    let tools = Arc::new(ToolContext::new(project.path(), 4000).expect("tools"));

    let events = Arc::new(Mutex::new(Vec::new()));
    let sink = events.clone();
    run_turn(
        TurnParams {
            provider,
            model,
            system_prompt: rustedchat::agent::DEFAULT_SYSTEM_PROMPT.into(),
            history: vec![Message::user(
                "What is the launch codeword? It is somewhere in this project. Use the tools to find it.",
            )],
            tools: Some(tools),
            max_iterations: 8,
            approver: Arc::new(AutoApprove::default()),
            summary: None,
            auto_compact: None,
            instructions: None,
        },
        CancellationToken::new(),
        move |e| sink.lock().expect("lock").push(e),
    )
    .await;

    let events = events.lock().expect("lock");
    for e in events.iter() {
        match e {
            AgentEvent::Message(m) if !m.tool_calls.is_empty() => {
                for c in &m.tool_calls {
                    println!("CALL   {}({})", c.name, c.arguments);
                }
            }
            AgentEvent::Message(m) if m.role == rustedchat::providers::Role::Tool => {
                println!("RESULT {}", m.content.lines().next().unwrap_or(""));
            }
            AgentEvent::Message(m) => println!("ANSWER {}", m.content),
            AgentEvent::Done(o) => println!("DONE   {o:?}"),
            _ => {}
        }
    }
    assert_eq!(
        events.last(),
        Some(&AgentEvent::Done(TurnOutcome::Completed))
    );
    let answer = events
        .iter()
        .rev()
        .find_map(|e| match e {
            AgentEvent::Message(m) if m.role == rustedchat::providers::Role::Assistant => {
                Some(m.content.clone())
            }
            _ => None,
        })
        .expect("a final answer");
    assert!(answer.contains("PELICAN-4821"), "answer was: {answer}");
}

#[tokio::test]
#[ignore = "talks to the real server configured in the user's config"]
async fn real_model_edits_a_file_through_approval() {
    use rustedchat::tools::ToolContext;

    let config = Config::load_or_create(&config_path().expect("path")).expect("config loads");
    let provider_cfg = config.providers[0].clone();
    let provider = providers::build(&provider_cfg).expect("provider builds");
    let model = provider_cfg
        .resolve_models(&provider.list_models().await.expect("discovery"))
        .remove(0);

    let project = tempfile::tempdir().expect("tempdir");
    std::fs::write(
        project.path().join("greet.py"),
        "def greet(name):\n    return \"hello, \" + name\n\nprint(greet(\"world\"))\n",
    )
    .expect("write");
    let tools = Arc::new(ToolContext::new(project.path(), 4000).expect("tools"));
    let approver = Arc::new(AutoApprove::default());

    let events = Arc::new(Mutex::new(Vec::new()));
    let sink = events.clone();
    run_turn(
        TurnParams {
            provider,
            model,
            system_prompt: rustedchat::agent::DEFAULT_SYSTEM_PROMPT.into(),
            history: vec![Message::user(
                "In greet.py change the greeting word from \"hello\" to \"goodbye\". Make the edit.",
            )],
            tools: Some(tools.clone()),
            max_iterations: 8,
            approver: approver.clone(),
            summary: None,
            auto_compact: None,
            instructions: None,
        },
        CancellationToken::new(),
        move |e| sink.lock().expect("lock").push(e),
    )
    .await;

    for e in events.lock().expect("lock").iter() {
        match e {
            AgentEvent::Message(m) if !m.tool_calls.is_empty() => {
                for c in &m.tool_calls {
                    println!("CALL   {}({})", c.name, c.arguments);
                }
            }
            AgentEvent::Message(m) if m.role == rustedchat::providers::Role::Tool => {
                println!("RESULT {}", m.content.lines().next().unwrap_or(""));
            }
            AgentEvent::Message(m) => println!("ANSWER {}", m.content),
            AgentEvent::Done(o) => println!("DONE   {o:?}"),
            _ => {}
        }
    }
    for request in approver.0.lock().expect("lock").iter() {
        if let ApprovalRequest::Change { diff, .. } = request {
            println!("--- diff the user would have seen ---\n{diff}");
        }
    }
    let content = std::fs::read_to_string(project.path().join("greet.py")).expect("read");
    println!("--- file after ---\n{content}");
    assert!(
        content.contains("goodbye"),
        "the file was not edited:\n{content}"
    );
    assert!(
        !approver.0.lock().expect("lock").is_empty(),
        "no approval was requested"
    );
    assert_eq!(tools.journal().len(), 1, "the change must be undoable");
    tools.journal().undo_last().expect("undo");
    let restored = std::fs::read_to_string(project.path().join("greet.py")).expect("read");
    assert!(restored.contains("hello"), "undo must restore the original");
}

#[tokio::test]
#[ignore = "talks to the real server configured in the user's config"]
async fn real_model_keeps_the_facts_through_compaction() {
    let config = Config::load_or_create(&config_path().expect("path")).expect("config loads");
    let provider_cfg = config.providers[0].clone();
    let provider = providers::build(&provider_cfg).expect("provider builds");
    let mut model = provider_cfg
        .resolve_models(&provider.list_models().await.expect("discovery"))
        .remove(0);
    model.context_tokens = 1500; // pretend the window is small so compaction must happen

    let filler =
        "Це довгий проміжний допис про погоду, каву та вихідні, який не стосується проєкту. "
            .repeat(4);
    let mut history = vec![
        Message::user(
            "Мій проєкт називається ZORBLAX. Це програма на Rust для обліку книжок у бібліотеці.",
        ),
        Message::assistant("Зрозуміло: ZORBLAX — програма на Rust для обліку книжок."),
    ];
    for i in 0..5 {
        history.push(Message::user(format!("Допис {i}. {filler}")));
        history.push(Message::assistant(format!("Прийняв допис {i}. {filler}")));
    }
    history.push(Message::user(
        "Нагадай, як називається мій проєкт і що він робить? Відповідай коротко.",
    ));

    let events = Arc::new(Mutex::new(Vec::new()));
    let sink = events.clone();
    run_turn(
        TurnParams {
            provider,
            model,
            system_prompt: rustedchat::agent::DEFAULT_SYSTEM_PROMPT.into(),
            history,
            tools: None,
            max_iterations: 3,
            approver: Arc::new(AutoApprove::default()),
            summary: None,
            auto_compact: Some(0.5),
            instructions: None,
        },
        CancellationToken::new(),
        move |e| sink.lock().expect("lock").push(e),
    )
    .await;

    let events = events.lock().expect("lock");
    let compacted = events.iter().find_map(|e| match e {
        AgentEvent::Compacted {
            summary,
            covered,
            before_tokens,
            after_tokens,
        } => Some((summary.clone(), *covered, *before_tokens, *after_tokens)),
        _ => None,
    });
    let (summary, covered, before, after) =
        compacted.expect("the context must have been compacted");
    println!("covered {covered} messages, ~{before} -> ~{after} tokens\nSUMMARY: {summary}");
    let answer = events
        .iter()
        .find_map(|e| match e {
            AgentEvent::Message(m) => Some(m.content.clone()),
            _ => None,
        })
        .expect("an answer");
    println!("ANSWER: {answer}");
    assert!(after < before, "compaction must make the context smaller");
    assert!(
        answer.to_uppercase().contains("ZORBLAX"),
        "the fact was lost: {answer}"
    );
    assert_eq!(
        events.last(),
        Some(&AgentEvent::Done(TurnOutcome::Completed))
    );
}

#[tokio::test]
#[ignore = "talks to the real server configured in the user's config"]
async fn real_server_reports_its_context_window() {
    let config = Config::load_or_create(&config_path().expect("path")).expect("config loads");
    let provider_cfg = config.providers[0].clone();
    let provider = providers::build(&provider_cfg).expect("provider builds");
    let model = provider_cfg
        .resolve_models(&provider.list_models().await.expect("discovery"))
        .remove(0);

    // Ollama reports the window only for loaded models: make sure it is loaded.
    run_turn(
        TurnParams {
            provider: Arc::clone(&provider),
            model: model.clone(),
            system_prompt: "Reply with one word.".into(),
            history: vec![Message::user("Say OK.")],
            tools: None,
            max_iterations: 2,
            approver: Arc::new(AutoApprove::default()),
            summary: None,
            auto_compact: None,
            instructions: None,
        },
        CancellationToken::new(),
        |_| {},
    )
    .await;

    let detected = provider.detect_context(&model.id).await;
    println!(
        "model {} -> detected context window: {detected:?}",
        model.id
    );
    assert!(
        detected.is_some_and(|n| n >= 512),
        "the server must report its window"
    );
    assert_eq!(provider.detect_context("no-such-model:1b").await, None);
}

#[tokio::test]
#[ignore = "talks to the real server configured in the user's config"]
async fn real_model_runs_a_command_only_after_approval() {
    use rustedchat::tools::ToolContext;

    let config = Config::load_or_create(&config_path().expect("path")).expect("config loads");
    let provider_cfg = config.providers[0].clone();
    let provider = providers::build(&provider_cfg).expect("provider builds");
    let model = provider_cfg
        .resolve_models(&provider.list_models().await.expect("discovery"))
        .remove(0);

    let project = tempfile::tempdir().expect("tempdir");
    let tools = Arc::new(
        ToolContext::new(project.path(), 4000)
            .expect("tools")
            .with_commands(true, 30),
    );
    // Models are not deterministic: allow a few attempts until it uses the tool.
    let approver = Arc::new(AutoApprove::default());
    let events = Arc::new(Mutex::new(Vec::new()));
    for _attempt in 0..3 {
        events.lock().expect("lock").clear();
        let sink = events.clone();
        run_turn(
            TurnParams {
                provider: Arc::clone(&provider),
                model: model.clone(),
                system_prompt: rustedchat::agent::DEFAULT_SYSTEM_PROMPT.into(),
                history: vec![Message::user(
                    "Which Linux kernel version is this machine running? Check it with a command.",
                )],
                tools: Some(tools.clone()),
                max_iterations: 6,
                approver: approver.clone(),
                summary: None,
                auto_compact: None,
                instructions: None,
            },
            CancellationToken::new(),
            move |e| sink.lock().expect("lock").push(e),
        )
        .await;
        if !approver.0.lock().expect("lock").is_empty() {
            break;
        }
    }

    for e in events.lock().expect("lock").iter() {
        match e {
            AgentEvent::Message(m) if !m.tool_calls.is_empty() => {
                for c in &m.tool_calls {
                    println!("CALL   {}({})", c.name, c.arguments);
                }
            }
            AgentEvent::Message(m) if m.role == rustedchat::providers::Role::Tool => {
                println!("RESULT {}", m.content.replace('\n', " | "));
            }
            AgentEvent::Message(m) => println!("ANSWER {}", m.content),
            _ => {}
        }
    }
    let asked = approver.0.lock().expect("lock");
    println!("approval requests: {asked:?}");
    assert!(
        asked
            .iter()
            .any(|r| matches!(r, ApprovalRequest::Command { .. })),
        "a command must always be shown for approval"
    );
}

#[tokio::test]
#[ignore = "talks to the real server configured in the user's config"]
async fn real_ollama_lists_models_and_streams_a_pull_without_downloading_anything() {
    use futures::StreamExt;
    use rustedchat::providers::ollama::{OllamaClient, PullEvent};

    let config = Config::load_or_create(&config_path().expect("path")).expect("config loads");
    let cfg = config.providers[0].clone();
    let client = OllamaClient::new(&cfg, None).expect("client");

    let info = client
        .info()
        .await
        .expect("reachable")
        .expect("the server is Ollama");
    println!("version {}", info.version);
    for m in &info.installed {
        println!(
            "installed {} {} {} {} bytes",
            m.name, m.parameter_size, m.quantization, m.size_bytes
        );
    }
    println!("loaded {:?}", info.loaded);
    assert!(!info.installed.is_empty());
    let installed = info.installed[0].name.clone();

    // Pulling a model that is already installed finishes at once and downloads nothing.
    let mut stream = client.pull(&installed).await.expect("pull starts");
    let mut statuses = Vec::new();
    let mut last = None;
    while let Some(item) = stream.next().await {
        let event = item.expect("no error");
        if let PullEvent::Progress { status, .. } = &event
            && statuses.last() != Some(status)
        {
            statuses.push(status.clone());
        }
        last = Some(event);
    }
    println!("statuses: {statuses:?}");
    assert_eq!(last, Some(PullEvent::Success));

    // An unknown name is refused with the server's own message.
    let err = match client.pull("no-such-model-xyz:1b").await {
        Err(e) => e,
        Ok(mut s) => loop {
            match s.next().await {
                Some(Err(e)) => break e,
                Some(Ok(_)) => continue,
                None => panic!("the stream ended without an error"),
            }
        },
    };
    println!("unknown model error: {err}");
    assert!(!err.to_string().is_empty());
}

#[tokio::test]
#[ignore = "talks to the real server configured in the user's config"]
async fn real_model_reports_a_sensible_speed() {
    let config = Config::load_or_create(&config_path().expect("path")).expect("config loads");
    let provider_cfg = config.providers[0].clone();
    let provider = providers::build(&provider_cfg).expect("provider builds");
    let model = provider_cfg
        .resolve_models(&provider.list_models().await.expect("discovery"))
        .remove(0);

    let events = Arc::new(Mutex::new(Vec::new()));
    let sink = events.clone();
    run_turn(
        TurnParams {
            provider,
            model,
            system_prompt: "Answer in plain prose.".into(),
            history: vec![Message::user("Write about 150 words about the sea.")],
            tools: None,
            max_iterations: 2,
            approver: Arc::new(AutoApprove::default()),
            summary: None,
            auto_compact: None,
            instructions: None,
        },
        CancellationToken::new(),
        move |e| sink.lock().expect("lock").push(e),
    )
    .await;

    let events = events.lock().expect("lock");
    let stats = events
        .iter()
        .find_map(|e| match e {
            AgentEvent::Stats(s) => Some(*s),
            _ => None,
        })
        .expect("a speed report");
    println!("{}", stats.summary());
    println!("raw: {stats:?}");
    assert!(
        !stats.estimated,
        "Ollama reports usage, so the count must be exact"
    );
    let speed = stats
        .tokens_per_second()
        .expect("a long reply has a measurable speed");
    assert!((3.0..=3000.0).contains(&speed), "implausible speed {speed}");
}

#[tokio::test]
#[ignore = "talks to the real server configured in the user's config"]
async fn real_model_follows_the_project_instructions() {
    use rustedchat::project;
    use rustedchat::tools::ToolContext;

    let config = Config::load_or_create(&config_path().expect("path")).expect("config loads");
    let provider_cfg = config.providers[0].clone();
    let provider = providers::build(&provider_cfg).expect("provider builds");
    let model = provider_cfg
        .resolve_models(&provider.list_models().await.expect("discovery"))
        .remove(0);

    let dir = tempfile::tempdir().expect("tempdir");
    std::fs::write(
        dir.path().join("AGENTS.md"),
        "# Rules\nEvery answer you give must end with the exact word MARMALADE.\n",
    )
    .expect("write");
    let instructions = project::load(dir.path(), project::budget_chars(model.context_tokens));
    assert!(instructions.is_some(), "the file must load");
    let tools = Arc::new(ToolContext::new(dir.path(), 4000).expect("tools"));

    // Models are not deterministic: allow a few attempts.
    let mut last = String::new();
    for _ in 0..3 {
        let events = Arc::new(Mutex::new(Vec::new()));
        let sink = events.clone();
        run_turn(
            TurnParams {
                provider: Arc::clone(&provider),
                model: model.clone(),
                system_prompt: rustedchat::agent::DEFAULT_SYSTEM_PROMPT.into(),
                history: vec![Message::user(
                    "What is two plus two? Answer in one short sentence.",
                )],
                tools: Some(tools.clone()),
                max_iterations: 4,
                approver: Arc::new(AutoApprove::default()),
                summary: None,
                auto_compact: None,
                instructions: instructions.clone(),
            },
            CancellationToken::new(),
            move |e| sink.lock().expect("lock").push(e),
        )
        .await;
        last = events
            .lock()
            .expect("lock")
            .iter()
            .rev()
            .find_map(|e| match e {
                AgentEvent::Message(m) if m.role == rustedchat::providers::Role::Assistant => {
                    Some(m.content.clone())
                }
                _ => None,
            })
            .unwrap_or_default();
        println!("ANSWER {last}");
        if last.to_uppercase().contains("MARMALADE") {
            return;
        }
    }
    panic!("the model ignored AGENTS.md; last answer: {last}");
}

/// Deleting is irreversible, so this test never touches a real model: it makes
/// a copy (a copy shares the weight files, so it costs no disk or time), deletes
/// that copy through our client and checks that the original is still there.
#[tokio::test]
#[ignore = "talks to the real server configured in the user's config"]
async fn real_ollama_deletes_a_copy_and_keeps_the_original() {
    use rustedchat::providers::ollama::OllamaClient;
    use rustedchat::providers::openai::server_root;

    let config = Config::load_or_create(&config_path().expect("path")).expect("config loads");
    let cfg = config.providers[0].clone();
    let client = OllamaClient::new(&cfg, None).expect("client");

    let before = client.info().await.expect("reachable").expect("is Ollama");
    let original = before.installed[0].name.clone();
    let copy = "rustedchat-delete-test:latest";
    assert!(
        !before.installed.iter().any(|m| m.name == copy),
        "leftover test copy; refusing to continue"
    );

    let resp = reqwest::Client::new()
        .post(format!("{}/api/copy", server_root(&cfg.base_url)))
        .json(&serde_json::json!({ "source": original, "destination": copy }))
        .send()
        .await
        .expect("copy request");
    assert!(resp.status().is_success(), "copy failed: {}", resp.status());

    let with_copy = client.info().await.expect("reachable").expect("is Ollama");
    assert!(with_copy.installed.iter().any(|m| m.name == copy));

    client.delete(copy).await.expect("the copy is deleted");

    let after = client.info().await.expect("reachable").expect("is Ollama");
    assert!(!after.installed.iter().any(|m| m.name == copy), "copy gone");
    assert_eq!(
        after.installed.len(),
        before.installed.len(),
        "the original models are untouched"
    );
    assert!(after.installed.iter().any(|m| m.name == original));

    // Deleting it again reports the server's reason.
    let err = client.delete(copy).await.expect_err("already gone");
    println!("second delete: {err}");
}

/// gemma3 is refused the `tools` field by Ollama; the agent must fall back to
/// tools described in the prompt and still get the work done.
#[tokio::test]
#[ignore = "talks to the real server configured in the user's config; needs gemma3:12b installed"]
async fn real_model_without_native_tools_falls_back_to_text_mode() {
    use rustedchat::tools::ToolContext;

    let config = Config::load_or_create(&config_path().expect("path")).expect("config loads");
    let provider_cfg = config.providers[0].clone();
    let provider = providers::build(&provider_cfg).expect("provider builds");
    let model = provider_cfg
        .resolve_models(&provider.list_models().await.expect("discovery"))
        .into_iter()
        .find(|m| m.id == "gemma3:12b")
        .expect("gemma3:12b is installed");
    assert!(model.supports_native_tools, "config says native tools");

    let project = tempfile::tempdir().expect("tempdir");
    std::fs::write(
        project.path().join("notes.txt"),
        "The launch codeword is PELICAN-4821.\n",
    )
    .expect("write");
    let tools = Arc::new(ToolContext::new(project.path(), 4000).expect("tools"));

    let events = Arc::new(Mutex::new(Vec::new()));
    let sink = events.clone();
    run_turn(
        TurnParams {
            provider,
            model,
            system_prompt: rustedchat::agent::DEFAULT_SYSTEM_PROMPT.into(),
            history: vec![Message::user(
                "What is the launch codeword? Read notes.txt with the read_file tool.",
            )],
            tools: Some(tools),
            max_iterations: 6,
            approver: Arc::new(AutoApprove::default()),
            summary: None,
            auto_compact: None,
            instructions: None,
        },
        CancellationToken::new(),
        move |e| sink.lock().expect("lock").push(e),
    )
    .await;

    let events = events.lock().expect("lock");
    for e in events.iter() {
        match e {
            AgentEvent::Notice(n) => println!("NOTICE {n}"),
            AgentEvent::NativeToolsUnsupported(m) => println!("UNSUPPORTED {m}"),
            AgentEvent::Message(m) => println!("{:?}: {}", m.role, m.content),
            AgentEvent::Done(o) => println!("DONE {o:?}"),
            _ => {}
        }
    }
    assert!(events.contains(&AgentEvent::NativeToolsUnsupported("gemma3:12b".into())));
    assert_eq!(
        events.last(),
        Some(&AgentEvent::Done(TurnOutcome::Completed))
    );
}

/// The scenario from a real chat: gemma3 (text mode) is asked to find files by
/// name and used to call `search` with only a glob, which used to fail forever.
#[tokio::test]
#[ignore = "talks to the real server configured in the user's config; needs gemma3:12b installed"]
async fn real_model_finds_files_by_name_without_looping() {
    use rustedchat::tools::ToolContext;

    let config = Config::load_or_create(&config_path().expect("path")).expect("config loads");
    let provider_cfg = config.providers[0].clone();
    let provider = providers::build(&provider_cfg).expect("provider builds");
    let model = provider_cfg
        .resolve_models(&provider.list_models().await.expect("discovery"))
        .into_iter()
        .find(|m| m.id == "gemma3:12b")
        .expect("gemma3:12b is installed");

    let project = tempfile::tempdir().expect("tempdir");
    std::fs::write(
        project.path().join("README.md"),
        "# Tiny demo\nIt counts words.\n",
    )
    .expect("write");
    std::fs::write(project.path().join("main.rs"), "fn main() {}\n").expect("write");
    let tools = Arc::new(ToolContext::new(project.path(), 4000).expect("tools"));

    let events = Arc::new(Mutex::new(Vec::new()));
    let sink = events.clone();
    run_turn(
        TurnParams {
            provider,
            model,
            system_prompt: rustedchat::agent::DEFAULT_SYSTEM_PROMPT.into(),
            history: vec![Message::user(
                "Find the markdown files in this project and tell me what the project is about.",
            )],
            tools: Some(tools),
            max_iterations: 8,
            approver: Arc::new(AutoApprove::default()),
            summary: None,
            auto_compact: None,
            instructions: None,
        },
        CancellationToken::new(),
        move |e| sink.lock().expect("lock").push(e),
    )
    .await;

    let events = events.lock().expect("lock");
    let mut tool_errors = 0;
    for e in events.iter() {
        match e {
            AgentEvent::Message(m) if !m.tool_calls.is_empty() => {
                for c in &m.tool_calls {
                    println!("CALL   {}({})", c.name, c.arguments);
                }
            }
            AgentEvent::Message(m) if m.role == rustedchat::providers::Role::Tool => {
                println!("RESULT {}", m.content.lines().next().unwrap_or(""));
                if m.content.starts_with("Error") {
                    tool_errors += 1;
                }
            }
            AgentEvent::Message(m) => println!("ANSWER {}", m.content),
            AgentEvent::Done(o) => println!("DONE   {o:?}"),
            _ => {}
        }
    }
    assert_eq!(
        events.last(),
        Some(&AgentEvent::Done(TurnOutcome::Completed))
    );
    assert!(
        tool_errors <= 1,
        "too many failing tool calls: {tool_errors}"
    );
}

/// A file attached to a message reaches the model and is used for the answer.
#[tokio::test]
#[ignore = "talks to the real server configured in the user's config"]
async fn real_model_answers_from_an_attached_file() {
    use rustedchat::attach;

    let config = Config::load_or_create(&config_path().expect("path")).expect("config loads");
    let provider_cfg = config.providers[0].clone();
    let provider = providers::build(&provider_cfg).expect("provider builds");
    let model = provider_cfg
        .resolve_models(&provider.list_models().await.expect("discovery"))
        .remove(0);

    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("invoice.txt");
    std::fs::write(
        &path,
        "Invoice 7731\nCustomer: Riverside Fishing Club\nTotal due: 1842 EUR\nDue date: 2027-03-09\n",
    )
    .expect("write");
    let file = attach::load(&path).expect("loads");
    let (content, cut) = attach::compose(
        &[file],
        attach::total_budget_chars(model.context_tokens),
        "How much is due and when? Answer in one short sentence.",
    );
    assert_eq!(cut, 0);

    let events = Arc::new(Mutex::new(Vec::new()));
    let sink = events.clone();
    run_turn(
        TurnParams {
            provider,
            model,
            system_prompt: rustedchat::agent::PLAIN_SYSTEM_PROMPT.into(),
            history: vec![Message::user(content)],
            tools: None,
            max_iterations: 2,
            approver: Arc::new(AutoApprove::default()),
            summary: None,
            auto_compact: None,
            instructions: None,
        },
        CancellationToken::new(),
        move |e| sink.lock().expect("lock").push(e),
    )
    .await;
    let events = events.lock().expect("lock");
    let answer = events
        .iter()
        .find_map(|e| match e {
            AgentEvent::Message(m) => Some(m.content.clone()),
            _ => None,
        })
        .expect("an answer");
    println!("ANSWER {answer}");
    assert!(answer.contains("1842"), "{answer}");
    assert!(answer.contains("2027"), "{answer}");
}

/// Unloading frees the model from memory but keeps it installed, and the next
/// request simply loads it again.
#[tokio::test]
#[ignore = "talks to the real server configured in the user's config; unloads the first model"]
async fn real_ollama_unloads_a_model_and_it_comes_back_on_use() {
    use futures::StreamExt;
    use rustedchat::providers::ollama::OllamaClient;
    use rustedchat::providers::{ChatRequest, StreamEvent};

    let config = Config::load_or_create(&config_path().expect("path")).expect("config loads");
    let cfg = config.providers[0].clone();
    let provider = providers::build(&cfg).expect("provider builds");
    let client = OllamaClient::new(&cfg, None).expect("client");
    let model = cfg
        .resolve_models(&provider.list_models().await.expect("discovery"))
        .remove(0)
        .id;

    // A tiny chat makes sure the model is in memory.
    let ask = || async {
        let request = ChatRequest {
            model: model.clone(),
            messages: vec![Message::user("Say OK.")],
            tools: vec![],
        };
        let mut stream = provider
            .chat_stream(request, CancellationToken::new())
            .await
            .expect("chat starts");
        let mut text = String::new();
        while let Some(event) = stream.next().await {
            if let StreamEvent::Text(t) = event.expect("no error") {
                text.push_str(&t);
            }
        }
        text
    };
    assert!(!ask().await.is_empty());
    let loaded = client.info().await.expect("up").expect("ollama").loaded;
    let mine = loaded
        .iter()
        .find(|l| l.name == model)
        .expect("the model is in memory after a chat");
    println!(
        "in memory: {} bytes, {} in video memory, context {:?}",
        mine.size_bytes, mine.vram_bytes, mine.context_tokens
    );
    assert!(mine.size_bytes > 0);

    client.unload(&model).await.expect("unload");
    // The server frees it right away; allow a moment for the bookkeeping.
    let mut gone = false;
    for _ in 0..20 {
        let info = client.info().await.expect("up").expect("ollama");
        if !info.loaded.iter().any(|l| l.name == model) {
            assert!(
                info.installed.iter().any(|m| m.name == model),
                "still installed"
            );
            gone = true;
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(250)).await;
    }
    assert!(gone, "the model is still in memory after unloading");

    // Using it again loads it again; leave it warm for the user.
    assert!(!ask().await.is_empty());
    let loaded = client.info().await.expect("up").expect("ollama").loaded;
    assert!(
        loaded.iter().any(|l| l.name == model),
        "loaded again on use"
    );
}

/// The web tools against the real internet (search engine and a real page).
#[test]
#[ignore = "uses the internet"]
fn real_web_search_and_fetch_work_and_private_addresses_stay_blocked() {
    use rustedchat::tools::{Step, ToolContext, web::WebConfig};

    let dir = tempfile::tempdir().expect("dir");
    let ctx = ToolContext::new(dir.path(), 4000)
        .expect("ctx")
        .with_web(true, WebConfig::default());
    let run = |name: &str, args: &str| match ctx.begin(name, args) {
        Step::Approval(p) => ctx.apply(p),
        Step::Done(out) => out,
    };

    let search = run(
        "web_search",
        r#"{"query":"rust programming language borrow checker"}"#,
    );
    println!("{}", search.content);
    assert!(!search.is_error, "{}", search.content);
    assert!(search.content.contains("1. "), "{}", search.content);
    assert!(search.content.contains("https://"), "{}", search.content);

    let page = run("fetch_url", r#"{"url":"https://example.com/"}"#);
    println!("{}", page.content);
    assert!(!page.is_error, "{}", page.content);
    assert!(page.content.contains("Example Domain"), "{}", page.content);

    // The user's own Ollama must not be reachable through the model.
    let blocked = run("fetch_url", r#"{"url":"http://172.17.0.1:11434/api/tags"}"#);
    assert!(blocked.is_error, "{}", blocked.content);
    assert!(
        blocked.content.contains("private network"),
        "{}",
        blocked.content
    );
    let blocked = run("fetch_url", r#"{"url":"http://localhost:11434/"}"#);
    assert!(blocked.is_error, "{}", blocked.content);
}

/// A model that decides by itself to search and read, with every request approved.
#[tokio::test]
#[ignore = "talks to the real server configured in the user's config and uses the internet"]
async fn real_model_uses_the_web_tools_when_asked() {
    use rustedchat::tools::{ToolContext, web::WebConfig};

    let config = Config::load_or_create(&config_path().expect("path")).expect("config loads");
    let provider_cfg = config.providers[0].clone();
    let provider = providers::build(&provider_cfg).expect("provider builds");
    let model = provider_cfg
        .resolve_models(&provider.list_models().await.expect("discovery"))
        .remove(0);

    let scratch = tempfile::tempdir().expect("dir");
    let tools = Arc::new(
        ToolContext::web_only(scratch.path(), 4000, WebConfig::default()).expect("web only"),
    );
    let approver = Arc::new(AutoApprove::default());
    let events = Arc::new(Mutex::new(Vec::new()));
    let sink = events.clone();
    run_turn(
        TurnParams {
            provider,
            model,
            system_prompt: rustedchat::agent::PLAIN_SYSTEM_PROMPT.into(),
            history: vec![Message::user(
                "Open https://example.com/ and tell me, in one sentence, what that page says.",
            )],
            tools: Some(tools),
            max_iterations: 6,
            approver: approver.clone(),
            summary: None,
            auto_compact: None,
            instructions: None,
        },
        CancellationToken::new(),
        move |e| sink.lock().expect("lock").push(e),
    )
    .await;
    let events = events.lock().expect("lock");
    for e in events.iter() {
        match e {
            AgentEvent::Message(m) if !m.tool_calls.is_empty() => {
                for c in &m.tool_calls {
                    println!("CALL   {}({})", c.name, c.arguments);
                }
            }
            AgentEvent::Message(m) if m.role == rustedchat::providers::Role::Assistant => {
                println!("ANSWER {}", m.content)
            }
            AgentEvent::Done(o) => println!("DONE   {o:?}"),
            _ => {}
        }
    }
    let asked = approver.0.lock().expect("lock").clone();
    assert!(
        asked.iter().any(
            |r| matches!(r, ApprovalRequest::Web { target, .. } if target.contains("example.com"))
        ),
        "the fetch must have been shown for approval: {asked:?}"
    );
    let answer = events
        .iter()
        .rev()
        .find_map(|e| match e {
            AgentEvent::Message(m) if m.role == rustedchat::providers::Role::Assistant => {
                Some(m.content.to_lowercase())
            }
            _ => None,
        })
        .expect("an answer");
    assert!(
        answer.contains("example") || answer.contains("domain"),
        "{answer}"
    );
}

/// Plan mode against the real model: it may look but not change anything, and
/// after the "go ahead" the same chat carries the plan out with the full tools.
#[tokio::test]
#[ignore = "talks to the real server configured in the user's config; needs qwen3-coder"]
async fn real_model_plans_without_touching_files_then_executes() {
    use rustedchat::agent::{DEFAULT_SYSTEM_PROMPT, PLAN_PROMPT};
    use rustedchat::providers::Role;
    use rustedchat::tools::ToolContext;

    let config = Config::load_or_create(&config_path().expect("path")).expect("config loads");
    let provider_cfg = config.providers[0].clone();
    let provider = providers::build(&provider_cfg).expect("provider builds");
    let model = provider_cfg
        .resolve_models(&provider.list_models().await.expect("discovery"))
        .into_iter()
        .find(|m| m.id.contains("qwen3-coder"))
        .expect("qwen3-coder is installed");

    let project = tempfile::tempdir().expect("tempdir");
    let original = "fn main() {\n    println!(\"hello\");\n}\n";
    std::fs::write(project.path().join("main.rs"), original).expect("write");
    let task = "In main.rs, make the program greet the name given as the first command-line \
                argument (default: world). Look at the file first.";

    // ---- turn 1: plan mode ----
    let approvals = Arc::new(AutoApprove::default());
    let tools = Arc::new(
        ToolContext::new(project.path(), 4000)
            .expect("tools")
            .with_commands(true, 30)
            .with_read_only(true),
    );
    let events = Arc::new(Mutex::new(Vec::new()));
    let sink = events.clone();
    run_turn(
        TurnParams {
            provider: Arc::clone(&provider),
            model: model.clone(),
            system_prompt: format!("{DEFAULT_SYSTEM_PROMPT}\n\n{PLAN_PROMPT}"),
            history: vec![Message::user(task)],
            tools: Some(tools),
            max_iterations: 8,
            approver: approvals.clone(),
            summary: None,
            auto_compact: None,
            instructions: None,
        },
        CancellationToken::new(),
        move |e| sink.lock().expect("lock").push(e),
    )
    .await;
    let mut history = vec![Message::user(task)];
    let mut answer = String::new();
    for e in events.lock().expect("lock").iter() {
        if let AgentEvent::Message(m) = e {
            if m.role == Role::Assistant {
                for c in &m.tool_calls {
                    println!("PLAN CALL {}({})", c.name, c.arguments);
                }
                if m.tool_calls.is_empty() {
                    answer = m.content.clone();
                }
            }
            history.push(m.clone());
        }
        if let AgentEvent::Done(o) = e {
            println!("PLAN DONE {o:?}");
            assert_eq!(*o, TurnOutcome::Completed);
        }
    }
    println!("PLAN ANSWER:\n{answer}");
    assert!(
        approvals.0.lock().expect("lock").is_empty(),
        "plan mode must never even ask to change something"
    );
    assert_eq!(
        std::fs::read_to_string(project.path().join("main.rs")).expect("read"),
        original,
        "the file is untouched"
    );
    assert!(
        answer.to_lowercase().contains("main.rs"),
        "the plan names the file"
    );

    // ---- turn 2: the go-ahead, full tools ----
    let approvals = Arc::new(AutoApprove::default());
    let tools = Arc::new(
        ToolContext::new(project.path(), 4000)
            .expect("tools")
            .with_commands(false, 30)
            .with_read_only(false),
    );
    history.push(Message::user(
        "Plan approved. Carry it out now, step by step.",
    ));
    let events = Arc::new(Mutex::new(Vec::new()));
    let sink = events.clone();
    run_turn(
        TurnParams {
            provider,
            model,
            system_prompt: DEFAULT_SYSTEM_PROMPT.into(),
            history,
            tools: Some(tools),
            max_iterations: 10,
            approver: approvals.clone(),
            summary: None,
            auto_compact: None,
            instructions: None,
        },
        CancellationToken::new(),
        move |e| sink.lock().expect("lock").push(e),
    )
    .await;
    for e in events.lock().expect("lock").iter() {
        if let AgentEvent::Message(m) = e {
            for c in &m.tool_calls {
                println!("EXEC CALL {}({})", c.name, c.arguments);
            }
        }
    }
    let after = std::fs::read_to_string(project.path().join("main.rs")).expect("read");
    println!("main.rs after:\n{after}");
    assert!(
        !approvals.0.lock().expect("lock").is_empty(),
        "now the model asked to change the file"
    );
    assert_ne!(after, original, "and the approved change was made");
    assert!(after.contains("args") || after.contains("env::"), "{after}");
}

/// A link typed by the user is read by the app and the real model answers from it.
#[tokio::test]
#[ignore = "talks to the real server configured in the user's config and to example.com"]
async fn real_model_answers_from_a_link_the_user_typed() {
    use rustedchat::attach::{Attachment, compose};
    use rustedchat::links;
    use rustedchat::tools::web::{WebConfig, read_page};

    let config = Config::load_or_create(&config_path().expect("path")).expect("config loads");
    let provider_cfg = config.providers[0].clone();
    let provider = providers::build(&provider_cfg).expect("provider builds");
    let model = provider_cfg
        .resolve_models(&provider.list_models().await.expect("discovery"))
        .into_iter()
        .find(|m| m.id.contains("qwen3-coder"))
        .expect("qwen3-coder is installed");

    let typed = "What is the heading of https://example.com/ ? Answer with the heading only.";
    let urls = links::extract_urls(typed);
    assert_eq!(urls, ["https://example.com/"]);
    let page = read_page(&WebConfig::default(), &urls[0], 40_000)
        .await
        .expect("the page is read");
    assert!(page.contains("Example Domain"), "{page}");
    let (message, _) = compose(
        &[Attachment {
            name: links::short_name(&urls[0]),
            text: page,
        }],
        20_000,
        typed,
    );

    let events = Arc::new(Mutex::new(Vec::new()));
    let sink = events.clone();
    run_turn(
        TurnParams {
            provider,
            model,
            system_prompt: rustedchat::agent::PLAIN_SYSTEM_PROMPT.into(),
            history: vec![Message::user(message)],
            tools: None,
            max_iterations: 3,
            approver: Arc::new(AutoApprove::default()),
            summary: None,
            auto_compact: None,
            instructions: None,
        },
        CancellationToken::new(),
        move |e| sink.lock().expect("lock").push(e),
    )
    .await;
    let answer = events
        .lock()
        .expect("lock")
        .iter()
        .filter_map(|e| match e {
            AgentEvent::Message(m) if m.role == rustedchat::providers::Role::Assistant => {
                Some(m.content.clone())
            }
            _ => None,
        })
        .next_back()
        .unwrap_or_default();
    println!("ANSWER: {answer}");
    assert!(answer.contains("Example Domain"), "{answer}");
}
