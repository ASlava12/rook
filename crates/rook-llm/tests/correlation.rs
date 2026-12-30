//! Native wire capture, including failures, retries and a dropped stream.
use futures_util::StreamExt;
use rook_llm::{
    Api, Attempt, AttemptFacts, AttemptObserver, AttemptStatus, Message, Provider, Request, ToolCall,
    ToolSpec, TraceContext,
};
use serde_json::json;
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicUsize, Ordering},
};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

const KEY: &str = "private-provider-credential-42";

fn content_length(head: &str) -> usize {
    head.lines()
        .find_map(|line| {
            line.to_ascii_lowercase().strip_prefix("content-length:").map(|n| n.trim().parse().unwrap())
        })
        .unwrap()
}

fn tool() -> ToolSpec {
    ToolSpec {
        name: "read_file".into(),
        description: "private-description".into(),
        parameters: serde_json::json!({"type":"object"}),
    }
}
#[derive(Default)]
struct Log {
    starts: AtomicUsize,
    ended: Mutex<Vec<(AttemptStatus, AttemptFacts)>>,
}
struct Recorder {
    log: Arc<Log>,
    propagate: bool,
}
struct Receipt {
    log: Arc<Log>,
    span: String,
    propagate: bool,
}
impl AttemptObserver for Recorder {
    fn start(&self, _: Option<&rook_llm::Dispatch>) -> rook_llm::Result<Box<dyn Attempt>> {
        let n = self.log.starts.fetch_add(1, Ordering::SeqCst) + 1;
        Ok(Box::new(Receipt { log: self.log.clone(), span: format!("{n:016x}"), propagate: self.propagate }))
    }
}
impl Attempt for Receipt {
    fn trace_context(&self) -> Option<(TraceContext, bool)> {
        Some((TraceContext::bounded(&"a".repeat(32), &self.span, None).unwrap(), self.propagate))
    }
    fn finish(&mut self, status: AttemptStatus, facts: &AttemptFacts) -> rook_llm::Result<()> {
        self.log.ended.lock().unwrap().push((status, facts.clone()));
        Ok(())
    }
}
struct Server {
    url: String,
    seen: Arc<Mutex<Vec<(String, serde_json::Value)>>>,
    task: tokio::task::JoinHandle<()>,
}
impl Drop for Server {
    fn drop(&mut self) {
        self.task.abort();
    }
}
impl Server {
    async fn new(dialect: &str, failures: usize, stream: bool) -> Self {
        Self::serve(dialect, failures, stream, Vec::new()).await
    }

    async fn serve(dialect: &str, failures: usize, stream: bool, bodies: Vec<String>) -> Self {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let seen = Arc::new(Mutex::new(Vec::new()));
        let log = seen.clone();
        let dialect = dialect.to_owned();
        let task = tokio::spawn(async move {
            let mut count = 0;
            while let Ok((mut socket, _)) = listener.accept().await {
                count += 1;
                assert!(count <= 16);
                let mut raw = Vec::new();
                let (head, body) = loop {
                    let mut part = [0; 4096];
                    let n = socket.read(&mut part).await.unwrap();
                    assert!(n > 0 && raw.len() + n <= 1024 * 1024);
                    raw.extend_from_slice(&part[..n]);
                    let Some(split) = raw.windows(4).position(|p| p == b"\r\n\r\n") else { continue };
                    let head = String::from_utf8(raw[..split].to_vec()).unwrap();
                    let size = content_length(&head);
                    if raw.len() < split + 4 + size {
                        continue;
                    }
                    break (head, serde_json::from_slice(&raw[split + 4..split + 4 + size]).unwrap());
                };
                log.lock().unwrap().push((head, body));
                if dialect == "closed" {
                    continue;
                }
                let status = if count <= failures { 503 } else { 200 };
                let body = if status != 200 {
                    r#"{"error":{"message":"temporarily overloaded"}}"#.to_owned()
                } else if let Some(body) = bodies.get(count - 1) {
                    body.clone()
                } else if stream {
                    "data: {\"choices\":[{\"index\":0,\"delta\":{\"content\":\"ok\"},\"finish_reason\":\"stop\"}]}\n\ndata: [DONE]\n\n".into()
                } else {
                    match dialect.as_str() {
                    "openai" => r#"{"choices":[{"message":{"role":"assistant","content":"ok"},"finish_reason":"stop"}],"usage":{"prompt_tokens":1,"completion_tokens":1}}"#,
                    "responses" => r#"{"id":"resp_1","status":"completed","model":"test","output":[{"type":"message","id":"m1","role":"assistant","content":[{"type":"output_text","text":"ok","annotations":[]}]}],"usage":{"input_tokens":1,"output_tokens":1}}"#,
                    "anthropic" => r#"{"id":"msg_1","type":"message","role":"assistant","model":"test","content":[{"type":"text","text":"ok"}],"stop_reason":"end_turn","usage":{"input_tokens":1,"output_tokens":1}}"#,
                    "google" => r#"{"candidates":[{"content":{"parts":[{"text":"ok"}],"role":"model"},"finishReason":"STOP"}],"usageMetadata":{"promptTokenCount":1,"candidatesTokenCount":1},"modelVersion":"test"}"#,
                    _ => unreachable!(),
                }.to_owned()
                };
                let mime = if stream { "text/event-stream" } else { "application/json" };
                let oversized = "x".repeat(129);
                assert!(oversized.len() > 128);
                let reply = format!(
                    "HTTP/1.1 {status} Reply\r\nContent-Type: {mime}\r\nContent-Length: {}\r\nConnection: close\r\nx-request-id: req-{count}\r\nrequest-id: {KEY}\r\ncf-ray: {oversized}\r\nSet-Cookie: private-cookie\r\n\r\n{body}",
                    body.len()
                );
                socket.write_all(reply.as_bytes()).await.unwrap();
            }
        });
        Self { url, seen, task }
    }
}
fn provider(dialect: &str, url: &str) -> Box<dyn Provider> {
    match dialect {
        "openai" | "responses" => {
            let mut config = rook_llm::openai::Config::new(url.into(), Some(KEY.into()), 32000);
            config.proxy = rook_llm::Proxy::Direct;
            if dialect == "openai" {
                Box::new(rook_llm::openai::OpenAiCompatible::new("local", "qwen", config).unwrap())
            } else {
                Box::new(rook_llm::openai::responses::Responses::new("local", "gpt-6.1", config).unwrap())
            }
        }
        "anthropic" => {
            let mut config = rook_llm::anthropic::Config::new(url.into(), KEY.into(), "claude");
            config.proxy = rook_llm::Proxy::Direct;
            Box::new(rook_llm::anthropic::Anthropic::new("local", "claude", config).unwrap())
        }
        "google" => {
            let mut config = rook_llm::google::Config::new(url.into(), KEY.into(), "gemini-flash");
            config.proxy = rook_llm::Proxy::Direct;
            Box::new(rook_llm::google::Google::new("local", "gemini-flash", config).unwrap())
        }
        _ => unreachable!(),
    }
}

fn frame(value: serde_json::Value) -> String {
    format!("data: {value}\n\n")
}

#[tokio::test]
async fn failed_native_streams_preserve_only_observed_counters_and_keep_the_original_error() {
    let error = "event: error\ndata: {\"error\":{\"type\":\"invalid_request_error\",\"message\":\"fixture stream failure\"}}\n\n";
    let cases = [
        (
            "openai",
            frame(
                json!({"usage":{"prompt_tokens":27,"completion_tokens":2,"prompt_tokens_details":{"cached_tokens":6}}}),
            ) + &frame(json!({"usage":{"completion_tokens":7,"prompt_tokens_details":{}}}))
                + error,
            json!({"input_tokens":27,"output_tokens":7,"cache_read_tokens":6}),
        ),
        (
            "anthropic",
            frame(
                json!({"type":"message_start","message":{"usage":{"input_tokens":0,"output_tokens":1,"cache_read_input_tokens":6,"cache_creation_input_tokens":3}}}),
            ) + &frame(
                json!({"type":"message_delta","delta":{},"usage":{"output_tokens":7,"cache_creation_input_tokens":0}}),
            ) + error,
            json!({"input_tokens":0,"output_tokens":7,"cache_read_tokens":6,"cache_write_tokens":0}),
        ),
        (
            "google",
            frame(json!({"usageMetadata":{"promptTokenCount":27,"cachedContentTokenCount":0}}))
                + &frame(json!({"usageMetadata":{"candidatesTokenCount":7}}))
                + error,
            json!({"input_tokens":27,"output_tokens":7,"cache_read_tokens":0}),
        ),
        (
            "responses",
            frame(
                json!({"type":"response.in_progress","response":{"status":"in_progress","usage":{"input_tokens":27}}}),
            ) + &frame(
                json!({"type":"response.failed","response":{"status":"failed","error":{"code":"invalid_request_error","message":"fixture stream failure"},"usage":{"input_tokens":"invalid","output_tokens":7,"input_tokens_details":{"cache_write_tokens":0}}}}),
            ),
            json!({"input_tokens":27,"output_tokens":7,"cache_write_tokens":0}),
        ),
    ];
    for (dialect, body, expected) in cases {
        let server = Server::serve(dialect, 0, true, vec![body]).await;
        let log = Arc::new(Log::default());
        let observer = Arc::new(Recorder { log: log.clone(), propagate: false });
        let provider = provider(dialect, &server.url);
        let mut stream = provider
            .stream_observed(Request::new(vec![Message::user("failure fixture")]), observer)
            .await
            .unwrap();
        let error = stream.next().await.unwrap().unwrap_err();
        assert!(error.to_string().contains("fixture stream failure"), "{dialect}: {error}");
        assert!(stream.next().await.is_none());
        let ended = log.ended.lock().unwrap();
        assert_eq!(ended.len(), 1);
        let (status, facts) = &ended[0];
        assert_eq!(*status, AttemptStatus::Failed);
        assert!(!facts.completion_confirmed && !facts.usage_reported && facts.usage.is_none());
        assert_eq!(serde_json::to_value(facts.observed_usage).unwrap(), expected, "{dialect}");
    }
}

#[tokio::test]
async fn failed_responses_json_keeps_usage_when_http_succeeds() {
    let response = json!({"status":"failed","error":{"code":"invalid_request_error","message":"failed response fixture"},
        "usage":{"input_tokens":8,"output_tokens":0}});
    let server = Server::serve("responses", 0, false, vec![response.to_string()]).await;
    let log = Arc::new(Log::default());
    let observer = Arc::new(Recorder { log: log.clone(), propagate: false });
    let failure = provider("responses", &server.url)
        .complete_observed(Request::new(vec![Message::user("failure fixture")]), observer)
        .await
        .unwrap_err();
    assert!(failure.to_string().contains("failed response fixture"));
    let ended = log.ended.lock().unwrap();
    assert_eq!(ended.len(), 1);
    assert_eq!(ended[0].0, AttemptStatus::Failed);
    assert_eq!(
        serde_json::to_value(ended[0].1.observed_usage).unwrap(),
        json!({"input_tokens":8,"output_tokens":0})
    );
}

#[tokio::test]
async fn retry_before_text_and_interrupted_replacement_keep_separate_usage() {
    let failed = frame(json!({"usage":{"prompt_tokens":31,"completion_tokens":2}}))
        + "event: error\ndata: {\"error\":{\"type\":\"overloaded_error\",\"message\":\"retry fixture\"}}\n\n";
    let replacement =
        frame(json!({"usage":{"completion_tokens":0},"choices":[{"delta":{"content":"replacement"}}]}));
    let server = Server::serve("openai", 0, true, vec![failed, replacement]).await;
    let log = Arc::new(Log::default());
    let observer = Arc::new(Recorder { log: log.clone(), propagate: false });
    let provider = rook_llm::retry::Retrying::new(provider("openai", &server.url));
    let mut stream =
        provider.stream_observed(Request::new(vec![Message::user("retry fixture")]), observer).await.unwrap();
    tokio::time::timeout(std::time::Duration::from_secs(8), async {
        loop {
            match stream.next().await.unwrap().unwrap() {
                rook_llm::Delta::Dispatch(_) => {}
                rook_llm::Delta::Text(text) => {
                    assert_eq!(text, "replacement");
                    break;
                }
                other => panic!("unexpected delta: {other:?}"),
            }
        }
    })
    .await
    .unwrap();
    drop(stream);
    let ended = log.ended.lock().unwrap();
    assert_eq!(ended.len(), 2);
    assert_eq!((ended[0].0, ended[1].0), (AttemptStatus::Failed, AttemptStatus::Interrupted));
    assert_eq!(
        serde_json::to_value(ended[0].1.observed_usage).unwrap(),
        json!({"input_tokens":31,"output_tokens":2})
    );
    assert_eq!(serde_json::to_value(ended[1].1.observed_usage).unwrap(), json!({"output_tokens":0}));
}

#[tokio::test]
async fn native_dialects_capture_bounded_response_ids_and_only_propagate_when_enabled() {
    for dialect in ["openai", "responses", "anthropic", "google"] {
        for propagate in [false, true] {
            let server = Server::new(dialect, 0, false).await;
            let log = Arc::new(Log::default());
            let observer = Arc::new(Recorder { log: log.clone(), propagate });
            let mut assistant = Message::assistant("private-assistant");
            assistant.tool_calls.push(ToolCall {
                id: "owned-call".into(),
                name: "read_file".into(),
                arguments: serde_json::json!({"path":"private-argument"}),
            });
            let mut request = Request::new(vec![
                Message::system("private-system"),
                Message::system("other-system"),
                Message::user("private-prompt Ω"),
                assistant,
                Message::tool_result("owned-call", "private-result"),
                Message::user(""),
            ]);
            request.max_output_tokens = 333;
            request.tools.push(tool());
            provider(dialect, &server.url).complete_observed(request, observer).await.unwrap();
            let ended = log.ended.lock().unwrap();
            assert_eq!(ended.len(), 1);
            assert_eq!(
                ended[0].1.provider_request_ids,
                std::collections::BTreeMap::from([("x-request-id".into(), "req-1".into())])
            );
            let seen = server.seen.lock().unwrap();
            assert_eq!(seen[0].0.to_lowercase().contains("traceparent:"), propagate, "{dialect}");
            assert!(!seen[0].1.to_string().contains("trace_id"));
            let facts = &ended[0].1;
            let wire = facts.wire_request.unwrap();
            assert_eq!(wire.api, Api::parse(dialect).unwrap());
            assert_eq!(wire.body_bytes, content_length(&seen[0].0));
            let shape = wire.shape.unwrap();
            assert_eq!(
                shape.system,
                if matches!(dialect, "anthropic" | "google") { 1 } else { 2 },
                "{dialect}"
            );
            assert_eq!(shape.user, 1, "{dialect}");
            assert_eq!(
                (shape.assistant, shape.tool_calls, shape.tool_results, shape.tools),
                (1, 1, 1, 1),
                "{dialect}"
            );
            assert_eq!(shape.max_output_tokens, Some(333));
            assert_eq!(facts.request_shape.unwrap().system, 2);
            assert!(facts.observed_usage.is_none());
            assert!(!format!("{facts:?}").contains("private-"));
        }
    }
}

#[tokio::test]
async fn wire_counts_distinguish_tools_only_from_user_and_system_input() {
    let server = Server::new("openai", 0, false).await;
    let log = Arc::new(Log::default());
    let observer = Arc::new(Recorder { log: log.clone(), propagate: false });
    let mut request = Request::new(vec![]);
    request.tools.push(tool());
    provider("openai", &server.url).complete_observed(request, observer).await.unwrap();
    let ended = log.ended.lock().unwrap();
    let shape = ended[0].1.wire_request.unwrap().shape.unwrap();
    assert_eq!((shape.system, shape.user, shape.assistant, shape.tools), (0, 0, 0, 1));
}

#[tokio::test]
async fn physical_retries_have_distinct_spans_and_dropping_a_stream_keeps_its_response_id() {
    let server = Server::new("openai", 1, false).await;
    let log = Arc::new(Log::default());
    let observer = Arc::new(Recorder { log: log.clone(), propagate: true });
    let retrying = rook_llm::retry::Retrying::new(provider("openai", &server.url));
    retrying.complete_observed(Request::new(vec![Message::user("retry")]), observer).await.unwrap();
    {
        let ended = log.ended.lock().unwrap();
        assert_eq!(ended.len(), 2);
        assert_eq!((ended[0].0, ended[1].0), (AttemptStatus::Failed, AttemptStatus::Completed));
        assert_eq!(ended[0].1.provider_request_ids["x-request-id"], "req-1");
        assert_eq!(ended[1].1.provider_request_ids["x-request-id"], "req-2");
        let seen = server.seen.lock().unwrap();
        for ((_, facts), (head, _)) in ended.iter().zip(seen.iter()) {
            assert_eq!(facts.wire_request.unwrap().body_bytes, content_length(head));
        }
        let traces: Vec<_> = seen
            .iter()
            .map(|(head, _)| head.lines().find(|l| l.starts_with("traceparent:")).unwrap())
            .collect();
        assert_ne!(traces[0], traces[1]);
    }

    let server = Server::new("openai", 0, true).await;
    let log = Arc::new(Log::default());
    let observer = Arc::new(Recorder { log: log.clone(), propagate: false });
    let provider = provider("openai", &server.url);
    let stream =
        provider.stream_observed(Request::new(vec![Message::user("cancel")]), observer).await.unwrap();
    drop(stream);
    let ended = log.ended.lock().unwrap();
    assert_eq!(ended.len(), 1);
    assert_eq!(ended[0].0, AttemptStatus::Interrupted);
    assert_eq!(ended[0].1.provider_request_ids["x-request-id"], "req-1");
    assert_eq!(ended[0].1.wire_request.unwrap().shape.unwrap().user, 1);
    assert!(ended[0].1.observed_usage.is_none());
}

#[tokio::test]
async fn failover_keeps_the_actual_leaf_attempt_and_its_provider_request_id() {
    let failed = Server::new("closed", 0, false).await;
    let answered = Server::new("responses", 0, false).await;
    let endpoint = |server: &Server, api| rook_llm::Endpoint {
        name: format!("correlation:{}", server.url),
        api,
        metadata_api: rook_llm::MetadataApi::Auto,
        assumed_context_window: Some(32000),
        url: server.url.clone(),
        key: Some(KEY.into()),
        model: "qwen".into(),
        context_window: Some(32000),
        parallel: None,
        key_in_the_clear: false,
        proxy: rook_llm::Proxy::Direct,
        queue: None,
    };
    let provider = rook_llm::from_endpoints_with(
        vec![endpoint(&failed, Api::OpenAi), endpoint(&answered, Api::Responses)],
        std::time::Duration::from_secs(5),
        rook_llm::Prefer::AsConfigured,
    )
    .unwrap();
    let log = Arc::new(Log::default());
    provider
        .complete_observed(
            Request::new(vec![Message::user("fail over")]),
            Arc::new(Recorder { log: log.clone(), propagate: true }),
        )
        .await
        .unwrap();
    let ended = log.ended.lock().unwrap();
    assert_eq!(ended.len(), 2);
    assert_eq!(ended[0].0, AttemptStatus::Failed);
    assert!(ended[0].1.provider_request_ids.is_empty());
    assert_eq!(ended[0].1.wire_request.unwrap().api, Api::OpenAi);
    assert_eq!(ended[1].0, AttemptStatus::Completed);
    assert_eq!(ended[1].1.provider_request_ids["x-request-id"], "req-1");
    assert_eq!(ended[1].1.wire_request.unwrap().api, Api::Responses);
    assert_eq!(answered.seen.lock().unwrap().len(), 1);
}

#[tokio::test]
async fn serialized_window_caps_all_dialects_without_losing_input() {
    for dialect in ["openai", "responses", "anthropic", "google"] {
        let server = Server::new(dialect, 0, false).await;
        let model = provider(dialect, &server.url);
        let text = format!("preserve-task {} end-of-task", "\"\\\n".repeat(250));
        let mut req = Request::new(vec![Message::system("preserve-system"), Message::user(text.clone())]);
        req.tools.push(tool());
        req.context_limit = Some(350);
        req.max_output_tokens = 1;
        // The unescaped text alone fits. The encoded envelope cannot fit.
        assert!(
            matches!(
                model.complete(req.clone()).await,
                Err(rook_llm::LlmError::ContextOverflow { window: 350, .. })
            ),
            "{dialect}"
        );
        assert!(server.seen.lock().unwrap().is_empty());
        req.context_limit = Some(1024);
        req.max_output_tokens = 1024;
        let log = Arc::new(Log::default());
        let observer = Arc::new(Recorder { log: log.clone(), propagate: false });
        model.complete_observed(req, observer).await.unwrap();
        let seen = server.seen.lock().unwrap();
        assert_eq!(seen.len(), 1);
        let (headers, body) = &seen[0];
        let wire = log.ended.lock().unwrap()[0].1.wire_request.unwrap();
        let shape = wire.shape.unwrap();
        let output = shape.max_output_tokens.unwrap() as usize;
        assert!(output > 0 && output + content_length(headers).div_ceil(4) <= 1024, "{dialect}: {output}");
        assert_eq!((shape.user, shape.system, shape.tools), (1, 1, 1));
        assert!(body.to_string().contains(&serde_json::to_string(&text).unwrap()), "{dialect}");
        assert!(body.to_string().contains("preserve-system"));
        assert!(!body.to_string().contains("context_limit"));
    }
}

#[tokio::test]
async fn image_payload_is_charged_by_dimensions_instead_of_base64() {
    let server = Server::new("openai", 0, false).await;
    let model = provider("openai", &server.url);
    let mut message = Message::user("describe");
    message.images.push(rook_llm::Image {
        mime_type: "image/png".into(),
        width: 64,
        height: 64,
        data: "AAAA".repeat(4000),
    });
    let mut req = Request::new(vec![message]);
    req.context_limit = Some(2048);
    model.complete(req).await.unwrap();
    let seen = server.seen.lock().unwrap();
    let output = seen[0].1["max_tokens"].as_u64().unwrap();
    assert!(output > 0 && output <= 512);
    assert!(content_length(&seen[0].0) > 16000);
}

#[tokio::test]
async fn explicit_endpoint_caps_even_without_a_host_budget() {
    let server = Server::new("openai", 0, false).await;
    let mut config = rook_llm::openai::Config::new(server.url.clone(), None, 1024);
    config.proxy = rook_llm::Proxy::Direct;
    config.context_window_explicit = true;
    let model = rook_llm::openai::OpenAiCompatible::new("test", "gpt-5-mini", config).unwrap();
    for cap in [0, 32000] {
        let mut req = Request::new(vec![Message::user("small task")]);
        req.max_output_tokens = cap;
        req.context_limit = (cap != 0).then_some(32000);
        model.complete(req).await.unwrap();
    }
    let seen = server.seen.lock().unwrap();
    assert_eq!(seen.len(), 2);
    for (header, body) in seen.iter() {
        let output = body["max_completion_tokens"].as_u64().unwrap() as usize;
        assert!(output > 0 && output + content_length(header).div_ceil(4) <= 1024);
    }
}
