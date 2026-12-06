//! Integration tests of the OpenAI-compatible provider against a mock server
//! that speaks just enough HTTP/1.1 over a raw TCP socket.

use std::net::SocketAddr;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use futures::StreamExt;
use rustedchat::config::{Config, Secret};
use rustedchat::providers::http::RetryPolicy;
use rustedchat::providers::openai::OpenAiProvider;
use rustedchat::providers::{
    ChatRequest, Message, Provider, ProviderError, StreamEvent, ToolCall, Usage,
};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio_util::sync::CancellationToken;

#[derive(Debug, Clone)]
struct Req {
    method: String,
    path: String,
    headers: String,
    body: String,
}

enum Reply {
    Json(u16, String),
    /// Raw SSE byte chunks, written one by one with a short pause.
    Sse(Vec<Vec<u8>>),
}

type Handler = Arc<dyn Fn(usize, &Req) -> Reply + Send + Sync>;

struct Mock {
    addr: SocketAddr,
    hits: Arc<AtomicUsize>,
    requests: Arc<std::sync::Mutex<Vec<Req>>>,
}

async fn spawn_mock(handler: Handler) -> Mock {
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let addr = listener.local_addr().expect("addr");
    let hits = Arc::new(AtomicUsize::new(0));
    let requests = Arc::new(std::sync::Mutex::new(Vec::new()));
    let (h, r) = (hits.clone(), requests.clone());
    tokio::spawn(async move {
        loop {
            let Ok((socket, _)) = listener.accept().await else {
                return;
            };
            let (handler, h, r) = (handler.clone(), h.clone(), r.clone());
            tokio::spawn(async move {
                let _ = serve(socket, handler, h, r).await;
            });
        }
    });
    Mock {
        addr,
        hits,
        requests,
    }
}

async fn serve(
    mut socket: TcpStream,
    handler: Handler,
    hits: Arc<AtomicUsize>,
    requests: Arc<std::sync::Mutex<Vec<Req>>>,
) -> std::io::Result<()> {
    let mut buf = Vec::new();
    let mut tmp = [0u8; 4096];
    let header_end = loop {
        let n = socket.read(&mut tmp).await?;
        if n == 0 {
            return Ok(());
        }
        buf.extend_from_slice(&tmp[..n]);
        if let Some(p) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            break p + 4;
        }
    };
    let head = String::from_utf8_lossy(&buf[..header_end]).to_string();
    let content_length = head
        .lines()
        .find_map(|l| {
            let (k, v) = l.split_once(':')?;
            k.eq_ignore_ascii_case("content-length")
                .then(|| v.trim().parse::<usize>().ok())?
        })
        .unwrap_or(0);
    while buf.len() < header_end + content_length {
        let n = socket.read(&mut tmp).await?;
        if n == 0 {
            break;
        }
        buf.extend_from_slice(&tmp[..n]);
    }
    let mut first = head.lines().next().unwrap_or("").split_whitespace();
    let req = Req {
        method: first.next().unwrap_or("").to_string(),
        path: first.next().unwrap_or("").to_string(),
        headers: head.to_lowercase(),
        body: String::from_utf8_lossy(&buf[header_end..]).to_string(),
    };
    requests.lock().expect("lock").push(req.clone());
    let n = hits.fetch_add(1, Ordering::SeqCst);

    match handler(n, &req) {
        Reply::Json(status, body) => {
            let head = format!(
                "HTTP/1.1 {status} X\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                body.len()
            );
            socket.write_all(head.as_bytes()).await?;
            socket.write_all(body.as_bytes()).await?;
        }
        Reply::Sse(chunks) => {
            socket
                .write_all(b"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\n")
                .await?;
            for chunk in chunks {
                socket.write_all(&chunk).await?;
                socket.flush().await?;
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        }
    }
    socket.shutdown().await
}

fn provider(mock: &Mock, retry: RetryPolicy) -> OpenAiProvider {
    let cfg = Config::parse(&format!(
        "[[providers]]\nname = \"mock\"\nkind = \"openai\"\nbase_url = \"http://{}\"\ndiscover_models = true\nrequest_timeout_secs = 5\n",
        mock.addr
    ))
    .expect("valid config")
    .providers
    .remove(0);
    OpenAiProvider::new(&cfg, Some(Secret::new("test-key")))
        .expect("provider")
        .with_retry_policy(retry)
}

fn fast_retry() -> RetryPolicy {
    RetryPolicy {
        max_retries: 3,
        base_delay: Duration::from_millis(10),
    }
}

fn request(text: &str) -> ChatRequest {
    ChatRequest {
        model: "test-model".into(),
        messages: vec![Message::system("sys"), Message::user(text)],
        tools: vec![],
    }
}

async fn collect(
    provider: &OpenAiProvider,
    req: ChatRequest,
) -> Result<Vec<StreamEvent>, ProviderError> {
    let mut stream = provider.chat_stream(req, CancellationToken::new()).await?;
    let mut out = Vec::new();
    while let Some(item) = stream.next().await {
        out.push(item?);
    }
    Ok(out)
}

fn sse(payloads: &[&str]) -> Vec<u8> {
    payloads
        .iter()
        .map(|p| format!("data: {p}\n\n"))
        .collect::<String>()
        .into_bytes()
}

/// An address where connecting is refused: a socket holds the port without
/// listening on it, so no other test can take the port while the result lives.
/// (Binding a listener and dropping it would free the port for a parallel test.)
fn refused_mock() -> (tokio::net::TcpSocket, Mock) {
    let holder = tokio::net::TcpSocket::new_v4().expect("socket");
    holder
        .bind(SocketAddr::from(([127, 0, 0, 1], 0)))
        .expect("bind");
    let addr = holder.local_addr().expect("addr");
    let mock = Mock {
        addr,
        hits: Arc::new(AtomicUsize::new(0)),
        requests: Arc::default(),
    };
    (holder, mock)
}

#[tokio::test]
async fn streams_text_and_usage_across_odd_chunk_boundaries() {
    let body = sse(&[
        r#"{"choices":[{"delta":{"role":"assistant","content":""}}]}"#,
        r#"{"choices":[{"delta":{"content":"Привіт, "}}]}"#,
        r#"{"choices":[{"delta":{"content":"світе"},"finish_reason":"stop"}]}"#,
        r#"{"choices":[],"usage":{"prompt_tokens":7,"completion_tokens":2}}"#,
        "[DONE]",
    ]);
    // Split into 13-byte pieces: cuts inside events and inside UTF-8 sequences.
    let chunks: Vec<Vec<u8>> = body.chunks(13).map(<[u8]>::to_vec).collect();
    let mock = spawn_mock(Arc::new(move |_, _| Reply::Sse(chunks.clone()))).await;

    let events = collect(&provider(&mock, fast_retry()), request("hi"))
        .await
        .expect("stream");
    let text: String = events
        .iter()
        .filter_map(|e| match e {
            StreamEvent::Text(t) => Some(t.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(text, "Привіт, світе");
    assert!(events.contains(&StreamEvent::Usage(Usage {
        prompt_tokens: 7,
        completion_tokens: 2
    })));

    let reqs = mock.requests.lock().expect("lock");
    assert_eq!(reqs[0].method, "POST");
    assert_eq!(reqs[0].path, "/v1/chat/completions");
    assert!(reqs[0].headers.contains("authorization: bearer test-key"));
    let body: serde_json::Value = serde_json::from_str(&reqs[0].body).expect("json body");
    assert_eq!(body["model"], "test-model");
    assert_eq!(body["stream"], true);
    assert_eq!(body["messages"][1]["content"], "hi");
}

#[tokio::test]
async fn streams_native_tool_calls() {
    let body = sse(&[
        r#"{"choices":[{"delta":{"tool_calls":[{"index":0,"id":"c1","type":"function","function":{"name":"read_file","arguments":"{\"pa"}}]}}]}"#,
        r#"{"choices":[{"delta":{"tool_calls":[{"index":0,"function":{"arguments":"th\":\"a.rs\"}"}}]}}]}"#,
        r#"{"choices":[{"delta":{},"finish_reason":"tool_calls"}]}"#,
        "[DONE]",
    ]);
    let mock = spawn_mock(Arc::new(move |_, _| Reply::Sse(vec![body.clone()]))).await;
    let events = collect(&provider(&mock, fast_retry()), request("read it"))
        .await
        .expect("stream");
    assert_eq!(
        events,
        vec![StreamEvent::ToolCalls(vec![ToolCall {
            id: "c1".into(),
            name: "read_file".into(),
            arguments: "{\"path\":\"a.rs\"}".into(),
        }])]
    );
}

#[tokio::test]
async fn retries_transient_errors_then_succeeds() {
    let ok = sse(&[r#"{"choices":[{"delta":{"content":"ok"}}]}"#, "[DONE]"]);
    let mock = spawn_mock(Arc::new(move |n, _| {
        if n < 2 {
            Reply::Json(503, r#"{"error":{"message":"Loading model"}}"#.into())
        } else {
            Reply::Sse(vec![ok.clone()])
        }
    }))
    .await;
    let events = collect(&provider(&mock, fast_retry()), request("hi"))
        .await
        .expect("stream");
    assert_eq!(events, vec![StreamEvent::Text("ok".into())]);
    assert_eq!(mock.hits.load(Ordering::SeqCst), 3);
}

#[tokio::test]
async fn gives_up_after_max_retries() {
    let mock = spawn_mock(Arc::new(|_, _| Reply::Json(503, "{}".into()))).await;
    let err = collect(&provider(&mock, fast_retry()), request("hi"))
        .await
        .expect_err("must fail");
    assert!(
        matches!(err, ProviderError::Http { status: 503, .. }),
        "{err:?}"
    );
    assert_eq!(mock.hits.load(Ordering::SeqCst), 4); // 1 try + 3 retries
}

#[tokio::test]
async fn context_overflow_is_classified_and_not_retried() {
    let mock = spawn_mock(Arc::new(|_, _| {
        Reply::Json(
            400,
            r#"{"error":{"code":400,"message":"the request exceeds the available context size","type":"exceed_context_size_error"}}"#.into(),
        )
    }))
    .await;
    let err = collect(&provider(&mock, fast_retry()), request("hi"))
        .await
        .expect_err("must fail");
    assert!(matches!(err, ProviderError::ContextExceeded(_)), "{err:?}");
    assert_eq!(mock.hits.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn auth_errors_are_clear_and_not_retried() {
    let mock = spawn_mock(Arc::new(|_, _| {
        Reply::Json(
            401,
            r#"{"error":{"message":"Incorrect API key provided"}}"#.into(),
        )
    }))
    .await;
    let err = collect(&provider(&mock, fast_retry()), request("hi"))
        .await
        .expect_err("must fail");
    match &err {
        ProviderError::Auth {
            status: 401,
            message,
        } => assert!(message.contains("Incorrect API key")),
        other => panic!("unexpected error: {other:?}"),
    }
    assert_eq!(mock.hits.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn cancel_interrupts_the_backoff_wait() {
    let mock = spawn_mock(Arc::new(|_, _| Reply::Json(503, "{}".into()))).await;
    let slow = RetryPolicy {
        max_retries: 3,
        base_delay: Duration::from_secs(30),
    };
    let p = provider(&mock, slow);
    let cancel = CancellationToken::new();
    let c = cancel.clone();
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(150)).await;
        c.cancel();
    });
    let started = std::time::Instant::now();
    let result = p.chat_stream(request("hi"), cancel).await;
    assert!(matches!(result, Err(ProviderError::Cancelled)));
    assert!(started.elapsed() < Duration::from_secs(5));
}

#[tokio::test]
async fn connection_refused_is_reported_clearly() {
    let (_held, mock) = refused_mock();
    let err = collect(&provider(&mock, fast_retry()), request("hi"))
        .await
        .expect_err("must fail");
    assert!(
        matches!(&err, ProviderError::Network(m) if m.contains("Is the server running")),
        "{err:?}"
    );
}

#[tokio::test]
async fn lists_models() {
    let mock = spawn_mock(Arc::new(|_, req| {
        assert_eq!(req.method, "GET");
        assert_eq!(req.path, "/v1/models");
        Reply::Json(
            200,
            r#"{"object":"list","data":[{"id":"qwen3-coder","object":"model"},{"id":"llama3.1:8b"}]}"#.into(),
        )
    }))
    .await;
    let models = provider(&mock, fast_retry())
        .list_models()
        .await
        .expect("models");
    assert_eq!(models, ["qwen3-coder", "llama3.1:8b"]);
}

#[tokio::test]
async fn detects_the_context_window_of_llama_cpp_and_ollama() {
    // llama.cpp: /props
    let mock = spawn_mock(Arc::new(|_, req| match req.path.as_str() {
        "/props" => Reply::Json(
            200,
            r#"{"default_generation_settings":{"n_ctx":16384}}"#.into(),
        ),
        _ => Reply::Json(404, "{}".into()),
    }))
    .await;
    assert_eq!(
        provider(&mock, fast_retry()).detect_context("any").await,
        Some(16384)
    );

    // Ollama: /api/ps, only for the loaded model asked about
    let mock = spawn_mock(Arc::new(|_, req| match req.path.as_str() {
        "/api/ps" => Reply::Json(
            200,
            r#"{"models":[{"name":"qwen3-coder:30b","model":"qwen3-coder:30b","context_length":8192},
                           {"name":"other:1b","model":"other:1b","context_length":4096}]}"#
                .into(),
        ),
        _ => Reply::Json(404, "{}".into()),
    }))
    .await;
    let p = provider(&mock, fast_retry());
    assert_eq!(p.detect_context("qwen3-coder:30b").await, Some(8192));
    assert_eq!(p.detect_context("other:1b").await, Some(4096));
    assert_eq!(p.detect_context("not-loaded:7b").await, None);

    // A server that tells nothing (plain OpenAI-compatible): unknown, not an error.
    let mock = spawn_mock(Arc::new(|_, _| Reply::Json(404, "{}".into()))).await;
    assert_eq!(
        provider(&mock, fast_retry()).detect_context("m").await,
        None
    );
    // Nothing listening at all.
    let (_held, dead) = refused_mock();
    assert_eq!(
        provider(&dead, fast_retry()).detect_context("m").await,
        None
    );
}

// ---- Ollama's own API: installed models and downloads ------------------------

mod ollama {
    use super::*;
    use rustedchat::providers::ollama::{OllamaClient, PullEvent};

    fn client(mock: &Mock) -> OllamaClient {
        let cfg = Config::parse(&format!(
            "[[providers]]\nname = \"mock\"\nkind = \"openai\"\nbase_url = \"http://{}/v1\"\ndiscover_models = true\n",
            mock.addr
        ))
        .expect("valid config")
        .providers
        .remove(0);
        OllamaClient::new(&cfg, None).expect("client")
    }

    fn ollama_server() -> Handler {
        Arc::new(|_, req| {
            match req.path.as_str() {
            "/api/version" => Reply::Json(200, r#"{"version":"0.40.15"}"#.into()),
            "/api/tags" => Reply::Json(
                200,
                r#"{"models":[
                    {"name":"qwen3-coder:30b","size":19000417320,"details":{"parameter_size":"30.5B","quantization_level":"Q4_K_M"}},
                    {"name":"llama3.1:8b","size":4920000000,"details":{"parameter_size":"8.0B","quantization_level":"Q4_0"}}]}"#
                    .into(),
            ),
            "/api/ps" => Reply::Json(200, r#"{"models":[{"name":"qwen3-coder:30b","size":19000417320,"size_vram":17000000000,"context_length":8192}]}"#.into()),
            _ => Reply::Json(404, "{}".into()),
        }
        })
    }

    #[tokio::test]
    async fn lists_installed_and_loaded_models() {
        let mock = spawn_mock(ollama_server()).await;
        let info = client(&mock)
            .info()
            .await
            .expect("reachable")
            .expect("is ollama");
        assert_eq!(info.version, "0.40.15");
        let names: Vec<&str> = info.installed.iter().map(|m| m.name.as_str()).collect();
        assert_eq!(names, ["llama3.1:8b", "qwen3-coder:30b"]);
        assert_eq!(info.installed[1].quantization, "Q4_K_M");
        assert_eq!(info.installed[1].size_bytes, 19_000_417_320);
        assert_eq!(info.loaded.len(), 1);
        assert_eq!(info.loaded[0].name, "qwen3-coder:30b");
        assert_eq!(info.loaded[0].size_bytes, 19_000_417_320);
        assert_eq!(info.loaded[0].vram_bytes, 17_000_000_000);
        assert_eq!(info.loaded[0].context_tokens, Some(8192));
        // The /api paths hang off the server root, not off /v1.
        let reqs = mock.requests.lock().expect("lock");
        assert!(
            reqs.iter().all(|r| r.path.starts_with("/api/")),
            "{:?}",
            reqs.iter().map(|r| &r.path).collect::<Vec<_>>()
        );
    }

    #[tokio::test]
    async fn unloading_asks_the_server_to_drop_the_model_from_memory() {
        let mock = spawn_mock(Arc::new(|_, req| {
            if req.method == "POST" && req.path == "/api/generate" {
                Reply::Json(200, r#"{"done":true,"done_reason":"unload"}"#.into())
            } else {
                Reply::Json(404, "{}".into())
            }
        }))
        .await;
        client(&mock)
            .unload("qwen3-coder:30b")
            .await
            .expect("unloaded");
        {
            let reqs = mock.requests.lock().expect("lock");
            assert_eq!(reqs.len(), 1);
            let body: serde_json::Value = serde_json::from_str(&reqs[0].body).expect("json");
            assert_eq!(body["model"], "qwen3-coder:30b");
            assert_eq!(body["keep_alive"], 0);
            assert!(
                body.get("prompt").is_none(),
                "no prompt: nothing is generated"
            );
        }

        let missing = spawn_mock(Arc::new(|_, _| {
            Reply::Json(404, r#"{"error":"model 'nope:1b' not found"}"#.into())
        }))
        .await;
        let err = client(&missing)
            .unload("nope:1b")
            .await
            .expect_err("missing");
        assert!(err.to_string().contains("not found"), "{err}");
    }

    #[tokio::test]
    async fn deleting_a_model_sends_its_name_and_reports_success() {
        let mock = spawn_mock(Arc::new(|_, req| {
            if req.method == "DELETE" && req.path == "/api/delete" {
                Reply::Json(200, String::new())
            } else {
                Reply::Json(404, "{}".into())
            }
        }))
        .await;
        client(&mock).delete("llama3.1:8b").await.expect("deleted");
        let reqs = mock.requests.lock().expect("lock");
        assert_eq!(reqs.len(), 1);
        assert_eq!(reqs[0].method, "DELETE");
        let body: serde_json::Value = serde_json::from_str(&reqs[0].body).expect("json body");
        assert_eq!(body["model"], "llama3.1:8b");
    }

    #[tokio::test]
    async fn deleting_an_unknown_model_shows_the_servers_reason() {
        let mock = spawn_mock(Arc::new(|_, _| {
            Reply::Json(404, r#"{"error":"model 'nope:1b' not found"}"#.into())
        }))
        .await;
        let err = client(&mock).delete("nope:1b").await.expect_err("missing");
        assert!(err.to_string().contains("not found"), "{err}");
    }

    #[tokio::test]
    async fn another_kind_of_server_is_recognized_as_not_ollama() {
        let mock = spawn_mock(Arc::new(|_, _| {
            Reply::Json(404, r#"{"error":"not found"}"#.into())
        }))
        .await;
        assert_eq!(client(&mock).info().await.expect("reachable"), None);
        // 200 but not an Ollama answer.
        let mock = spawn_mock(Arc::new(|_, _| {
            Reply::Json(200, r#"{"hello":"world"}"#.into())
        }))
        .await;
        assert_eq!(client(&mock).info().await.expect("reachable"), None);
    }

    #[tokio::test]
    async fn an_unreachable_server_is_an_error_not_a_silent_none() {
        let (_held, dead) = refused_mock();
        let err = client(&dead).info().await.expect_err("must fail");
        assert!(matches!(err, ProviderError::Network(_)), "{err:?}");
    }

    fn ndjson(lines: &[&str]) -> Vec<u8> {
        lines
            .iter()
            .map(|l| format!("{l}\n"))
            .collect::<String>()
            .into_bytes()
    }

    async fn collect_pull(
        client: &OllamaClient,
        name: &str,
    ) -> Result<Vec<PullEvent>, ProviderError> {
        let mut stream = client.pull(name).await?;
        let mut events = Vec::new();
        while let Some(item) = stream.next().await {
            events.push(item?);
        }
        Ok(events)
    }

    #[tokio::test]
    async fn a_download_streams_progress_until_success() {
        let body = ndjson(&[
            r#"{"status":"pulling manifest"}"#,
            r#"{"status":"pulling 3f1a","digest":"sha256:3f1a","total":1000,"completed":250}"#,
            r#"{"status":"pulling 3f1a","digest":"sha256:3f1a","total":1000,"completed":1000}"#,
            r#"{"status":"verifying sha256 digest"}"#,
            r#"{"status":"success"}"#,
        ]);
        let chunks: Vec<Vec<u8>> = body.chunks(17).map(<[u8]>::to_vec).collect(); // lines cut anywhere
        let mock = spawn_mock(Arc::new(move |_, _| Reply::Sse(chunks.clone()))).await;
        let events = collect_pull(&client(&mock), "qwen2.5-coder:14b")
            .await
            .expect("pull");

        assert_eq!(events.len(), 5);
        assert_eq!(events.last(), Some(&PullEvent::Success));
        assert!(
            matches!(&events[1], PullEvent::Progress { completed: 250, total: 1000, digest: Some(d), .. } if d == "sha256:3f1a")
        );
        assert!(matches!(
            &events[2],
            PullEvent::Progress {
                completed: 1000,
                total: 1000,
                ..
            }
        ));

        let reqs = mock.requests.lock().expect("lock");
        assert_eq!(
            (reqs[0].method.as_str(), reqs[0].path.as_str()),
            ("POST", "/api/pull")
        );
        let sent: serde_json::Value = serde_json::from_str(&reqs[0].body).expect("json body");
        assert_eq!(sent["model"], "qwen2.5-coder:14b");
        assert_eq!(sent["stream"], true);
    }

    #[tokio::test]
    async fn a_failure_in_the_middle_of_a_download_is_reported() {
        let body = ndjson(&[
            r#"{"status":"pulling manifest"}"#,
            r#"{"error":"write /root/.ollama/blobs/sha256-3f1a: no space left on device"}"#,
        ]);
        let mock = spawn_mock(Arc::new(move |_, _| Reply::Sse(vec![body.clone()]))).await;
        let err = collect_pull(&client(&mock), "big:70b")
            .await
            .expect_err("must fail");
        assert!(err.to_string().contains("no space left on device"), "{err}");
    }

    #[tokio::test]
    async fn an_unknown_model_fails_up_front_with_the_servers_message() {
        let mock = spawn_mock(Arc::new(|_, _| {
            Reply::Json(
                404,
                r#"{"error":"pull model manifest: file does not exist"}"#.into(),
            )
        }))
        .await;
        let err = collect_pull(&client(&mock), "no-such:1b")
            .await
            .expect_err("must fail");
        assert!(err.to_string().contains("file does not exist"), "{err}");
    }

    #[tokio::test]
    async fn a_connection_that_ends_early_is_not_mistaken_for_success() {
        let body = ndjson(&[
            r#"{"status":"pulling manifest"}"#,
            r#"{"status":"pulling 3f1a","digest":"sha256:3f1a","total":1000,"completed":500}"#,
        ]);
        let mock = spawn_mock(Arc::new(move |_, _| Reply::Sse(vec![body.clone()]))).await;
        let err = collect_pull(&client(&mock), "m:1b")
            .await
            .expect_err("must fail");
        assert!(
            err.to_string().contains("before the download finished"),
            "{err}"
        );
    }
}
