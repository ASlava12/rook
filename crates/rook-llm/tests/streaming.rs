//! The SSE path, over a real socket.
//!
//! Frames are deliberately split across writes: reassembling them is the part
//! that breaks, and it cannot be exercised by feeding the parser whole frames.

use std::time::Duration;

use futures_util::StreamExt;
use rook_llm::openai::{Config, OpenAiCompatible};
use rook_llm::{Delta, LlmError, Message, Provider, Request, Role, StopReason};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::TcpListener;

/// Serve one request, writing `pieces` with a pause between each.
async fn serve(pieces: Vec<&'static str>, gap: Duration, then_hang: bool) -> String {
    serve_bytes(pieces.into_iter().map(str::as_bytes).collect(), gap, then_hang).await
}

/// Serve one request after a pause, which is what a model reading a long prompt
/// looks like from here: the connection is open and nothing comes back.
async fn serve_after(initial: Option<&'static str>, pause: Duration, pieces: Vec<&'static str>) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let (mut socket, _) = listener.accept().await.unwrap();
        let mut scratch = [0u8; 8192];
        let _ = socket.read(&mut scratch).await;
        socket
            .write_all(b"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\n")
            .await
            .unwrap();
        if let Some(initial) = initial {
            socket.write_all(initial.as_bytes()).await.unwrap();
        }
        socket.flush().await.unwrap();
        tokio::time::sleep(pause).await;
        for piece in pieces {
            socket.write_all(piece.as_bytes()).await.unwrap();
            socket.flush().await.unwrap();
        }
        // Held open: dropping the socket here resets the connection while the
        // bytes are still in flight, and the client reads the reset instead of
        // the answer. The client stops itself at `[DONE]`.
        tokio::time::sleep(Duration::from_secs(30)).await;
    });
    format!("http://{addr}/v1")
}

/// The same, in bytes, so a write can end in the middle of a character. It is
/// where the network cuts that matters here, and a `&str` cannot be cut there.
async fn serve_bytes(pieces: Vec<&'static [u8]>, gap: Duration, then_hang: bool) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let (mut socket, _) = listener.accept().await.unwrap();
        let mut scratch = [0u8; 8192];
        let _ = socket.read(&mut scratch).await;
        socket
            .write_all(b"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\n")
            .await
            .unwrap();
        for piece in pieces {
            socket.write_all(piece).await.unwrap();
            socket.flush().await.unwrap();
            tokio::time::sleep(gap).await;
        }
        if then_hang {
            tokio::time::sleep(Duration::from_secs(30)).await;
        }
    });
    format!("http://{addr}/v1")
}

async fn serve_unfinished_body(body: &str, keep_open: bool) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    // Closing before the announced length produces a read error instead of clean EOF.
    let response = format!(
        "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len() + 1
    );
    tokio::spawn(async move {
        let (socket, _) = listener.accept().await.unwrap();
        let mut socket = BufReader::new(socket);
        let mut length = 0;
        let mut line = String::new();
        while socket.read_line(&mut line).await.unwrap() != 0 && line != "\r\n" {
            if let Some((name, value)) = line.split_once(':')
                && name.eq_ignore_ascii_case("content-length")
            {
                length = value.trim().parse().unwrap();
            }
            line.clear();
        }
        let mut request_body = vec![0; length];
        socket.read_exact(&mut request_body).await.unwrap();
        socket.write_all(response.as_bytes()).await.unwrap();
        if keep_open {
            tokio::time::sleep(Duration::from_secs(30)).await;
        } else {
            socket.shutdown().await.unwrap();
        }
    });
    format!("http://{addr}/v1")
}

fn provider(base_url: String, idle: Duration) -> OpenAiCompatible {
    let mut config = Config::new(base_url, None, 8192);
    config.stream_idle_timeout = idle;
    OpenAiCompatible::new("test/model", "model", config).unwrap()
}

fn request() -> Request {
    Request::new(vec![Message::user("hi")])
}

fn progress_provider(api: rook_llm::Api, url: String, idle: Duration) -> Box<dyn Provider> {
    match api {
        rook_llm::Api::OpenAi => Box::new(provider(url, idle)),
        rook_llm::Api::Anthropic => {
            let mut cfg = rook_llm::anthropic::Config::new(url, "fixture".into(), "fixture");
            cfg.stream_idle_timeout = idle;
            Box::new(rook_llm::anthropic::Anthropic::new("test/model", "fixture", cfg).unwrap())
        }
        rook_llm::Api::Google => {
            let mut cfg = rook_llm::google::Config::new(url, "fixture".into(), "fixture");
            cfg.stream_idle_timeout = idle;
            Box::new(rook_llm::google::Google::new("test/model", "fixture", cfg).unwrap())
        }
        rook_llm::Api::Responses => {
            let mut cfg = Config::new(url, None, 8192);
            cfg.stream_idle_timeout = idle;
            Box::new(rook_llm::openai::responses::Responses::new("test/model", "fixture", cfg).unwrap())
        }
    }
}

#[tokio::test]
async fn lifecycle_events_cannot_extend_a_stalled_generation() {
    use rook_llm::Api;

    let idle = Duration::from_millis(300);
    for (api, heartbeat, text) in [
        (Api::OpenAi, ": keepalive\n\n", "data: {\"choices\":[{\"delta\":{\"content\":\"start\"}}]}\n\n"),
        (
            Api::Anthropic,
            "event: ping\ndata: {\"type\":\"ping\"}\n\n",
            "data: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"text_delta\",\"text\":\"start\"}}\n\n",
        ),
        (
            Api::Google,
            "data: {\"candidates\":[]}\n\n",
            "data: {\"candidates\":[{\"content\":{\"role\":\"model\",\"parts\":[{\"text\":\"start\"}]}}]}\n\n",
        ),
        (
            Api::Responses,
            "data: {\"type\":\"response.in_progress\",\"response\":{\"status\":\"in_progress\"}}\n\n",
            "data: {\"type\":\"response.output_text.delta\",\"delta\":\"start\"}\n\n",
        ),
    ] {
        for started in [false, true] {
            let mut frames = Vec::new();
            if started {
                frames.push(text);
            }
            frames.extend(std::iter::repeat_n(heartbeat, 24));
            let url = serve(frames, Duration::from_millis(40), false).await;
            let mut stream = progress_provider(api, url, idle).stream(request()).await.unwrap();
            if started {
                assert!(matches!(stream.next().await, Some(Ok(Delta::Text(text))) if text == "start"));
            }
            let ended = tokio::time::timeout(Duration::from_secs(3), stream.next()).await.unwrap();
            assert!(
                matches!(
                    (started, &ended),
                    (true, Some(Err(LlmError::Stalled { .. })))
                        | (false, Some(Err(LlmError::NeverAnswered { .. })))
                ),
                "{api:?}, started={started}: {ended:?}"
            );
        }
    }
}

#[tokio::test]
async fn responses_tool_argument_deltas_keep_generation_alive_until_completion() {
    let arguments = "data: {\"type\":\"response.function_call_arguments.delta\",\"item_id\":\"tool\",\"delta\":\" \"}\n\n";
    let finished = "data: {\"type\":\"response.completed\",\"response\":{\"id\":\"response\",\"status\":\"completed\",\"output\":[{\"id\":\"tool\",\"type\":\"function_call\",\"call_id\":\"call\",\"name\":\"read_file\",\"arguments\":\"{}\"}]}}\n\n";
    let mut frames = vec![arguments; 12];
    frames.push(finished);
    let url = serve(frames, Duration::from_millis(60), false).await;
    let provider = progress_provider(rook_llm::Api::Responses, url, Duration::from_millis(300));
    let mut stream = provider.stream(request()).await.unwrap();
    let replay = stream.next().await.unwrap().unwrap();
    assert!(matches!(replay, Delta::ReasoningDone(_)), "{replay:?}");
    assert!(matches!(stream.next().await, Some(Ok(Delta::ToolCall(call))) if call.name == "read_file"));
    assert!(matches!(
        stream.next().await,
        Some(Ok(Delta::ResponseMetadata { completion_confirmed: true, .. }))
    ));
}

#[tokio::test]
async fn named_sse_error_preserves_multiline_provider_details_and_ends_the_stream() {
    let url = serve(
        vec![
            "data: {\"choices\":[{\"delta\":{\"content\":\"partial\"}}]}\r\n\r\n",
            "event: error\r",
            "\ndata: {\"error\": {\"code\":\"context_length_exceeded\",\r\n",
            "data: \"message\":\"the model only has 8192 tokens\"}}\r\n\r\ndata: [DONE]\r\n\r\n",
        ],
        Duration::from_millis(5),
        false,
    )
    .await;
    let mut stream = provider(url, Duration::from_secs(5)).stream(request()).await.unwrap();
    assert!(matches!(stream.next().await, Some(Ok(Delta::Text(text))) if text == "partial"));
    let error = stream.next().await.unwrap().unwrap_err();
    assert!(rook_llm::retry::names_the_context(&error));
    assert!(error.to_string().contains("only has 8192 tokens"));
    assert!(stream.next().await.is_none());
}

#[tokio::test]
async fn unnamed_sse_error_envelope_uses_the_provider_status() {
    for ending in ["\n\n", "\r\n", ""] {
        let url = serve(
            vec!["data: {\"error\":{\"code\":429,\"message\":\"slow down\"}}", ending],
            Duration::from_millis(5),
            false,
        )
        .await;
        let mut stream = provider(url, Duration::from_secs(5)).stream(request()).await.unwrap();
        assert!(
            matches!(stream.next().await, Some(Err(LlmError::Status { status: 429, body, .. })) if body.contains("slow down")),
            "SSE ending {ending:?}"
        );
        assert!(stream.next().await.is_none());
    }
}

#[tokio::test]
async fn an_http_success_with_a_json_error_and_no_sse_separator_preserves_the_error() {
    let url =
        serve(vec!["{\"status\":502,\"error\":\"upstream SSE stream failed\"}"], Duration::ZERO, false).await;
    let mut stream = provider(url, Duration::from_secs(5)).stream(request()).await.unwrap();
    assert!(
        matches!(stream.next().await, Some(Err(LlmError::Status { status: 502, body, .. })) if body.contains("upstream SSE stream failed"))
    );
    assert!(stream.next().await.is_none());
}

#[tokio::test]
async fn unfinished_http_bodies_preserve_complete_pending_provider_errors() {
    use rook_llm::Api;

    let named = "event: error\r\ndata: {\"error\":{\"status\":429,\"message\":\"provider refused\"}}";
    let unnamed = named.strip_prefix("event: error\r\n").unwrap();
    let failed = "data: {\"type\":\"response.failed\",\"response\":{\"status\":\"failed\",\"error\":{\"status\":429,\"message\":\"provider refused\"}}}";
    let after_text =
        format!("data: {{\"type\":\"response.output_text.delta\",\"delta\":\"partial\"}}\n\n{failed}");
    for (api, body) in [
        (Api::OpenAi, named),
        (Api::OpenAi, unnamed),
        (Api::Anthropic, named),
        (Api::Google, named),
        (Api::Responses, named),
        (Api::Responses, failed),
        (Api::Responses, after_text.as_str()),
    ] {
        for keep_open in [false, true] {
            let url = serve_unfinished_body(body, keep_open).await;
            let provider = progress_provider(api, url, Duration::from_millis(200));
            let mut stream = provider.stream(request()).await.unwrap();
            if body == after_text.as_str() {
                assert!(matches!(stream.next().await, Some(Ok(Delta::Text(text))) if text == "partial"));
            }
            let error = tokio::time::timeout(Duration::from_secs(3), stream.next())
                .await
                .unwrap()
                .unwrap()
                .unwrap_err();
            assert!(
                matches!(&error, LlmError::Status { status: 429, body, .. } if body.contains("provider refused")),
                "{api:?}, keep_open={keep_open}: {error}"
            );
            assert!(stream.next().await.is_none());
        }
    }
}

#[tokio::test]
async fn unfinished_http_bodies_without_a_complete_error_keep_the_read_failure() {
    for api in [rook_llm::Api::OpenAi, rook_llm::Api::Responses] {
        for body in ["event: error\r\ndata: {\"error\":{\"status\":429,\"message\":\"cut", "data: [DONE]"] {
            for keep_open in [false, true] {
                let url = serve_unfinished_body(body, keep_open).await;
                let provider = progress_provider(api, url, Duration::from_millis(200));
                let mut stream = provider.stream(request()).await.unwrap();
                let error = tokio::time::timeout(Duration::from_secs(3), stream.next()).await.unwrap();
                assert!(
                    matches!(
                        (keep_open, &error),
                        (false, Some(Err(LlmError::Unreachable { .. })))
                            | (true, Some(Err(LlmError::NeverAnswered { .. })))
                    ),
                    "{api:?}, keep_open={keep_open}, {body:?}: {error:?}"
                );
                assert!(stream.next().await.is_none());
            }
        }
    }
}

#[tokio::test]
async fn text_deltas_arrive_in_order_across_split_frames() {
    let url = serve(
        vec![
            // A frame cut in half mid-JSON, then completed by the next write.
            r#"data: {"model":"m","choices":[{"delta":{"content":"Hel"#,
            r#"lo "}}]}"#,
            "\n\ndata: {\"choices\":[{\"delta\":{\"content\":\"world\"},\"finish_reason\":\"stop\"}],\"usage\":{\"prompt_tokens\":7,\"completion_tokens\":2}}\n\n",
            "data: [DONE]\n\n",
        ],
        Duration::from_millis(5),
        false,
    )
    .await;

    let mut stream = provider(url, Duration::from_secs(5)).stream(request()).await.unwrap();
    let mut text = String::new();
    let mut done = None;
    while let Some(delta) = stream.next().await {
        match delta.unwrap() {
            Delta::Text(t) => text.push_str(&t),
            Delta::Done { stop_reason, usage, model } => done = Some((stop_reason, usage, model)),
            _ => {}
        }
    }
    assert_eq!(text, "Hello world");
    let (stop, usage, model) = done.expect("the stream must always end with Done");
    assert_eq!(stop, StopReason::EndTurn);
    assert_eq!(usage.input_tokens, 7);
    assert_eq!(usage.output_tokens, 2);
    assert_eq!(model, "m");
}

#[tokio::test]
async fn a_tool_call_is_emitted_once_whole_not_in_fragments() {
    let url = serve(
        vec![
            r#"data: {"choices":[{"delta":{"tool_calls":[{"index":0,"id":"c1","function":{"name":"read_file","arguments":"{\"pa"}}]}}]}"#,
            "\n\n",
            r#"data: {"choices":[{"delta":{"tool_calls":[{"index":0,"function":{"arguments":"th\":\"a.txt\"}"}}]},"finish_reason":"tool_calls"}]}"#,
            "\n\ndata: [DONE]\n\n",
        ],
        Duration::from_millis(5),
        false,
    )
    .await;

    let mut stream = provider(url, Duration::from_secs(5)).stream(request()).await.unwrap();
    let mut calls = Vec::new();
    let mut stop = None;
    while let Some(delta) = stream.next().await {
        match delta.unwrap() {
            Delta::ToolCall(c) => calls.push(c),
            Delta::Done { stop_reason, .. } => stop = Some(stop_reason),
            _ => {}
        }
    }
    assert_eq!(calls.len(), 1, "fragments must not surface as separate calls");
    assert_eq!(calls[0].name, "read_file");
    assert_eq!(calls[0].id, "c1");
    assert_eq!(calls[0].arguments["path"], "a.txt");
    assert_eq!(stop, Some(StopReason::ToolUse));
}

#[tokio::test]
async fn only_a_confirmed_chat_stream_releases_buffered_tool_calls() {
    let call = concat!(
        r#"data: {"choices":[{"delta":{"content":"partial","tool_calls":[{"index":0,"id":"call","function":{"name":"read_file","arguments":"{}"}}]}}],"usage":{"prompt_tokens":7,"completion_tokens":2}}"#,
        "\n\n",
    );
    for (ending, confirmed) in [
        ("", false),
        ("event: ping\ndata: [DONE]\n\n", false),
        ("data: [DONE]\n\n", true),
        ("event: message\r\ndata: [DONE]", true),
        ("data: {\"choices\":[{\"delta\":{},\"finish_reason\":\"tool_calls\"}]}\n\n", true),
    ] {
        let url = serve(vec![call, ending], Duration::ZERO, false).await;
        let stream = provider(url, Duration::from_secs(5)).stream(request()).await.unwrap();
        let deltas =
            stream.collect::<Vec<_>>().await.into_iter().collect::<rook_llm::Result<Vec<_>>>().unwrap();
        let calls = deltas.iter().filter(|delta| matches!(delta, Delta::ToolCall(_))).count();
        assert_eq!(calls, usize::from(confirmed), "terminator {ending:?}");
        let mut assembled = rook_llm::Assembler::default();
        for delta in deltas {
            assembled.push(delta).unwrap();
        }
        let result = assembled.finish_with_metadata();
        assert_eq!(result.completion_confirmed, confirmed, "terminator {ending:?}");
        assert!(result.usage_reported);
        assert_eq!(result.response.message.content, "partial");
        assert_eq!(result.response.usage.output_tokens, 2);
    }
}

/// Some gateways repeat `id` and `name` on every continuation chunk with
/// nothing in them. Taken at face value the name is wiped, and a call with no
/// name is dropped — so the model asked for a tool and nothing happened, with
/// nothing anywhere saying so.
#[tokio::test]
async fn a_later_chunk_that_repeats_the_name_as_empty_does_not_erase_it() {
    let url = serve(
        vec![
            r#"data: {"choices":[{"delta":{"tool_calls":[{"index":0,"id":"c1","function":{"name":"read_file","arguments":"{\"pa"}}]}}]}"#,
            "\n\n",
            r#"data: {"choices":[{"delta":{"tool_calls":[{"index":0,"id":"","function":{"name":"","arguments":"th\":\"a.txt\"}"}}]},"finish_reason":"tool_calls"}]}"#,
            "\n\ndata: [DONE]\n\n",
        ],
        Duration::from_millis(5),
        false,
    )
    .await;

    let mut stream = provider(url, Duration::from_secs(5)).stream(request()).await.unwrap();
    let mut calls = Vec::new();
    while let Some(delta) = stream.next().await {
        if let Delta::ToolCall(c) = delta.unwrap() {
            calls.push(c);
        }
    }
    assert_eq!(calls.len(), 1, "the call must survive a chunk that names nothing");
    assert_eq!(calls[0].name, "read_file");
    assert_eq!(calls[0].id, "c1");
    assert_eq!(calls[0].arguments["path"], "a.txt");
}

/// And the other direction, which is what goose had: a provider that sends the
/// index first and the name only once it knows it.
#[tokio::test]
async fn a_name_that_arrives_late_is_still_the_calls_name() {
    let url = serve(
        vec![
            r#"data: {"choices":[{"delta":{"tool_calls":[{"index":0,"function":{"arguments":""}}]}}]}"#,
            "\n\n",
            r#"data: {"choices":[{"delta":{"tool_calls":[{"index":0,"id":"c2","function":{"name":"list_dir","arguments":"{}"}}]},"finish_reason":"tool_calls"}]}"#,
            "\n\ndata: [DONE]\n\n",
        ],
        Duration::from_millis(5),
        false,
    )
    .await;

    let mut stream = provider(url, Duration::from_secs(5)).stream(request()).await.unwrap();
    let mut calls = Vec::new();
    while let Some(delta) = stream.next().await {
        if let Delta::ToolCall(c) = delta.unwrap() {
            calls.push(c);
        }
    }
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].name, "list_dir");
    assert_eq!(calls[0].id, "c2");
}

#[tokio::test]
async fn a_stalled_stream_gives_up_instead_of_hanging() {
    let url = serve(
        vec!["data: {\"choices\":[{\"delta\":{\"content\":\"start\"}}]}\n\n"],
        Duration::from_millis(5),
        true,
    )
    .await;

    let mut stream = provider(url, Duration::from_millis(150)).stream(request()).await.unwrap();
    let mut error = None;
    while let Some(delta) = stream.next().await {
        if let Err(e) = delta {
            error = Some(e);
            break;
        }
    }
    // `Stalled` and not `NeverAnswered`: this stream said "start" and then went
    // quiet, which is a stream that broke rather than a model still reading.
    assert!(
        matches!(error, Some(LlmError::Stalled { .. })),
        "a stream that went quiet must surface as a stall, not as a hang: {error:?}"
    );
}

#[tokio::test]
async fn malformed_frames_are_skipped_rather_than_killing_the_stream() {
    let url = serve(
        vec![
            ": this is an SSE comment\n\n",
            "data: not json at all\n\n",
            "event: ping\n\n",
            "data: {\"choices\":[{\"delta\":{\"content\":\"survived\"},\"finish_reason\":\"stop\"}]}\n\n",
            "data: [DONE]\n\n",
        ],
        Duration::from_millis(2),
        false,
    )
    .await;

    let mut stream = provider(url, Duration::from_secs(5)).stream(request()).await.unwrap();
    let mut text = String::new();
    while let Some(delta) = stream.next().await {
        if let Delta::Text(t) = delta.unwrap() {
            text.push_str(&t);
        }
    }
    assert_eq!(text, "survived");
}

#[tokio::test]
async fn reasoning_is_reported_separately_from_the_answer() {
    let url = serve(
        vec![
            "data: {\"choices\":[{\"delta\":{\"reasoning_content\":\"thinking\"}}]}\n\n",
            "data: {\"choices\":[{\"delta\":{\"content\":\"answer\"},\"finish_reason\":\"stop\"}]}\n\n",
            "data: [DONE]\n\n",
        ],
        Duration::from_millis(2),
        false,
    )
    .await;

    let mut stream = provider(url, Duration::from_secs(5)).stream(request()).await.unwrap();
    let (mut text, mut reasoning) = (String::new(), String::new());
    while let Some(delta) = stream.next().await {
        match delta.unwrap() {
            Delta::Text(t) => text.push_str(&t),
            Delta::Reasoning(t) => reasoning.push_str(&t),
            _ => {}
        }
    }
    assert_eq!(reasoning, "thinking");
    assert_eq!(text, "answer");
}

#[tokio::test]
async fn an_http_error_is_reported_before_any_delta() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let (mut socket, _) = listener.accept().await.unwrap();
        let mut scratch = [0u8; 8192];
        let _ = socket.read(&mut scratch).await;
        let body = r#"{"error":{"message":"model not found"}}"#;
        let _ = socket
            .write_all(
                format!(
                    "HTTP/1.1 404 Not Found\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                )
                .as_bytes(),
            )
            .await;
    });

    let result = provider(format!("http://{addr}/v1"), Duration::from_secs(5)).stream(request()).await;
    let Err(err) = result else {
        panic!("a 404 must fail the call, not produce an empty stream");
    };
    match err {
        LlmError::Status { status, body, .. } => {
            assert_eq!(status, 404);
            assert!(body.contains("model not found"), "{body}");
        }
        other => panic!("expected a status error, got {other:?}"),
    }
}

#[tokio::test]
async fn a_stream_that_never_sends_a_separator_is_cut_off_rather_than_buffered_forever() {
    // 64k of frame-less noise: the shape that turns a naive rescan quadratic and
    // an unbounded buffer into an out-of-memory.
    let noise: &'static str = Box::leak("data: {\"x\":1}".repeat(700_000).into_boxed_str());
    let url = serve(vec![noise, noise, noise], Duration::from_millis(1), true).await;

    let started = std::time::Instant::now();
    let mut stream = provider(url, Duration::from_secs(5)).stream(request()).await.unwrap();
    let mut error = None;
    while let Some(delta) = stream.next().await {
        if let Err(e) = delta {
            error = Some(e);
            break;
        }
    }
    assert!(matches!(error, Some(LlmError::Decode(_))), "expected the frame cap to fire, got {error:?}");
    assert!(
        started.elapsed() < Duration::from_secs(10),
        "cutting it off took {:?}, which means it was still rescanning",
        started.elapsed()
    );
}

/// The frame cap bounds one SSE event and says nothing about how many arrive.
/// A provider that never ends the stream is held only by the request timeout,
/// which bounds the time and not the memory.
#[test]
fn assembling_a_reply_that_never_ends_stops_rather_than_growing() {
    let mut assembler = rook_llm::Assembler::default();
    let megabyte = "x".repeat(1 << 20);

    let mut pushed = 0usize;
    let refusal = loop {
        pushed += megabyte.len();
        if let Err(e) = assembler.push(rook_llm::Delta::Text(megabyte.clone())) {
            break e.to_string();
        }
        assert!(pushed <= 64 << 20, "no cap was reached after {pushed} bytes");
    };

    assert!(pushed > 32 << 20, "the cap has to be passed for this to test anything: {pushed} bytes");
    assert!(refusal.contains("provider"), "and the message says whose fault it is: {refusal}");
}

/// The agent produces consecutive user turns honestly — a compaction summary in
/// front of the first replayed message, a loaded skill beside the prompt that
/// asked for it. Hosted APIs take the pair; a chat template on a self-hosted
/// server often does not, and this is aimed at local models.
#[test]
fn consecutive_user_turns_are_folded_into_one() {
    let request = Request::new(vec![
        Message::system("rules"),
        Message::user("a summary of earlier work"),
        Message::user("and the prompt itself"),
        Message::assistant("an answer"),
        Message::user("a follow-up"),
    ]);

    let roles: Vec<Role> = request.messages.iter().map(|m| m.role).collect();
    assert_eq!(
        roles,
        [Role::System, Role::User, Role::Assistant, Role::User],
        "two user turns in a row must arrive as one"
    );
    assert_eq!(request.messages[1].content, "a summary of earlier work\n\nand the prompt itself");
}

/// A tool result is a user turn on the wire and is not one here: the dialects
/// have their own rules for them, and folding one into a prompt loses the id it
/// answers.
#[test]
fn a_tool_result_is_not_folded_into_the_prompt_before_it() {
    let request =
        Request::new(vec![Message::user("do the thing"), Message::tool_result("call_1", "it is done")]);

    assert_eq!(request.messages.len(), 2, "{:?}", request.messages);
    assert_eq!(request.messages[1].tool_call_id.as_deref(), Some("call_1"));
}

/// The dialect says `content` is a string. Several servers that implement it
/// send a list of parts instead, and a field typed as a string makes the whole
/// frame fail to parse — which is skipped, so the reply arrives empty with
/// nothing anywhere saying why. This is aimed at self-hosted servers, where that
/// is the likeliest shape to meet.
#[tokio::test]
async fn a_content_delta_shaped_as_a_list_is_read_the_same_as_a_string() {
    let url = serve(
        vec![
            "data: {\"choices\":[{\"delta\":{\"content\":[{\"type\":\"text\",\"text\":\"in \"},{\"type\":\"text\",\"text\":\"parts\"}]}}]}\n\n",
            "data: {\"choices\":[{\"delta\":{\"content\":\" and a string\"},\"finish_reason\":\"stop\"}]}\n\n",
            "data: [DONE]\n\n",
        ],
        Duration::from_millis(2),
        false,
    )
    .await;

    let mut stream = provider(url, Duration::from_secs(5)).stream(request()).await.unwrap();
    let mut text = String::new();
    while let Some(delta) = stream.next().await {
        if let Delta::Text(t) = delta.unwrap() {
            text.push_str(&t);
        }
    }
    assert_eq!(text, "in parts and a string", "both shapes are the same text");
}

/// Ollama says `finish_reason: "stop"` for a reply that spoke and called. The
/// calls decide: a stream that carried one ends as a tool use whatever the
/// word said, or the calls are logged as text and never run.
#[tokio::test]
async fn a_call_beside_a_stop_finish_reason_is_still_a_tool_use() {
    let url = serve(
        vec![
            r#"data: {"choices":[{"delta":{"content":"Let me look."}}]}"#,
            "\n\n",
            r#"data: {"choices":[{"delta":{"tool_calls":[{"index":0,"id":"c1","function":{"name":"read_file","arguments":"{\"path\":\"a.txt\"}"}}]},"finish_reason":"stop"}]}"#,
            "\n\ndata: [DONE]\n\n",
        ],
        Duration::from_millis(5),
        false,
    )
    .await;

    let mut stream = provider(url, Duration::from_secs(5)).stream(request()).await.unwrap();
    let mut calls = 0;
    let mut stop = None;
    while let Some(delta) = stream.next().await {
        match delta.unwrap() {
            Delta::ToolCall(_) => calls += 1,
            Delta::Done { stop_reason, .. } => stop = Some(stop_reason),
            _ => {}
        }
    }
    assert_eq!(calls, 1);
    assert_eq!(stop, Some(StopReason::ToolUse), "the word was stop; the call decides");
}

/// A chunk that ends one byte into a Cyrillic letter does not kill the daemon.
///
/// It did. The scan for the next frame separator resumed one byte back from the
/// end of the last chunk — to catch a `\n\n` split across two of them — and one
/// byte back from a two-byte letter is inside it: `start byte index 8185 is not
/// a char boundary; it is inside 'т'`. Release builds abort on a panic, so the
/// whole daemon went, and the turn it had been running for half an hour went
/// with it. Reported as "the session is not working", because from outside that
/// is all it is.
#[tokio::test]
async fn a_chunk_ending_inside_a_cyrillic_letter_does_not_bring_the_stream_down() {
    let url = serve(
        vec![
            // No separator yet, and the last character is two bytes wide.
            r#"data: {"choices":[{"delta":{"content":"аудит"#,
            r#" проектов"}}]}"#,
            "

data: [DONE]

",
        ],
        Duration::from_millis(5),
        false,
    )
    .await;

    let mut stream = provider(url, Duration::from_secs(5)).stream(request()).await.unwrap();
    let mut text = String::new();
    while let Some(delta) = stream.next().await {
        if let Delta::Text(t) = delta.unwrap() {
            text.push_str(&t);
        }
    }
    assert_eq!(text, "аудит проектов");
}

/// A letter cut in half by the network arrives whole.
///
/// Each transport chunk was decoded on its own with `from_utf8_lossy`, so the
/// two halves of a two-byte letter became two replacement characters and the
/// letter was destroyed — wherever the network happened to cut, every few
/// kilobytes, in every language whose letters are not one byte wide.
#[tokio::test]
async fn a_letter_split_across_two_transport_chunks_arrives_whole() {
    // `е` is 0xD0 0xB5: the write ends between the two.
    let head = "data: {\"choices\":[{\"delta\":{\"content\":\"прив".as_bytes();
    let split_at = [head, &[0xD0]].concat();
    assert_eq!(
        std::str::from_utf8(&split_at).err().map(|e| e.error_len()),
        Some(None),
        "the first write must end on half a letter, or this proves nothing"
    );

    let url = serve_bytes(
        vec![
            Box::leak(split_at.into_boxed_slice()),
            Box::leak([&[0xB5u8][..], "т\"}}]}\n\ndata: [DONE]\n\n".as_bytes()].concat().into_boxed_slice()),
        ],
        Duration::from_millis(5),
        false,
    )
    .await;

    let mut stream = provider(url, Duration::from_secs(5)).stream(request()).await.unwrap();
    let mut text = String::new();
    while let Some(delta) = stream.next().await {
        if let Delta::Text(t) = delta.unwrap() {
            text.push_str(&t);
        }
    }
    assert_eq!(text, "привет", "the letter the network cut in half came back as {text:?}");
}

const READY: [&str; 2] = [
    "data: {\"choices\":[{\"delta\":{\"content\":\"ready\"},\"finish_reason\":\"stop\"}]}\n\n",
    "data: [DONE]\n\n",
];

/// A model still reading a long prompt is not given up on.
///
/// Before the first token there is nothing to read from the connection, and the
/// configured patience was spent waiting for it — so a local model filling a
/// large context was cut off mid-prefill, every step, and the turn that had
/// done the work went with it. What the model has to read is the one thing
/// known about how long that takes.
#[tokio::test]
async fn a_model_still_reading_a_long_prompt_is_not_given_up_on() {
    let long = "context ".repeat(2_000);
    let request = Request::new(vec![Message::user(&long)]);
    let idle = Duration::from_millis(300);
    let pause = Duration::from_millis(1_500);
    assert!(
        rook_llm::first_token_patience(idle, request.prompt_bytes()) > pause,
        "the allowance has to outlast the pause or this proves nothing"
    );

    let url = serve_after(
        Some("data: {\"choices\":[{\"delta\":{\"role\":\"assistant\"}}]}\n\n"),
        pause,
        READY.to_vec(),
    )
    .await;
    let mut stream = provider(url, idle).stream(request).await.unwrap();
    let mut text = String::new();
    while let Some(delta) = stream.next().await {
        if let Delta::Text(t) = delta.unwrap() {
            text.push_str(&t);
        }
    }
    assert_eq!(text, "ready", "it waited out the reading and got the answer");
}

#[tokio::test]
async fn prefill_patience_counts_native_schemas_and_replayed_tool_arguments() {
    let task = Message::user("Continue.");
    let properties = serde_json::json!({
        "type":"object","properties":{"path":{"type":"string","description":"field content ".repeat(120)}}
    });
    let mut advertised = Request::new(vec![task.clone()]);
    advertised.tools.push(rook_llm::ToolSpec {
        name: "read_file".into(),
        description: "Read a file.".into(),
        parameters: properties,
    });

    let mut call = Message::assistant("");
    call.tool_calls.push(rook_llm::ToolCall {
        id: "call".into(),
        name: "read_file".into(),
        arguments: serde_json::json!({"path":"path content ".repeat(120)}),
    });
    let replayed =
        Request::new(vec![Message::user("Read."), call, Message::tool_result("call", "Done."), task]);

    let mut replies = Vec::new();
    for (case, request) in [("schema", advertised), ("tool history", replayed)] {
        let url = serve_after(
            Some("data: {\"choices\":[{\"delta\":{\"role\":\"assistant\"}}]}\n\n"),
            Duration::from_millis(750),
            READY.to_vec(),
        )
        .await;
        let mut stream = provider(url, Duration::from_millis(300)).stream(request).await.unwrap();
        let first = tokio::time::timeout(Duration::from_secs(5), stream.next()).await.unwrap();
        replies.push((case, first));
    }
    assert!(
        replies.iter().all(|(_, first)| matches!(first, Some(Ok(Delta::Text(text))) if text == "ready")),
        "{replies:?}"
    );
}

/// And the allowance is what saved it: the same pause, a short prompt, and the
/// stream is cut off as before. Silence after a small prompt is a stall, not a
/// model reading.
#[tokio::test]
async fn the_same_pause_after_a_short_prompt_is_still_given_up_on() {
    let request = Request::new(vec![Message::user("hi")]);
    let idle = Duration::from_millis(300);
    assert!(
        rook_llm::first_token_patience(idle, request.prompt_bytes()) < Duration::from_millis(1_400),
        "a short prompt buys no allowance worth the name"
    );

    let url = serve_after(None, Duration::from_millis(1_500), READY.to_vec()).await;
    let mut stream = provider(url, idle).stream(request).await.unwrap();
    let ended = loop {
        match stream.next().await {
            Some(Err(e)) => break Some(e),
            Some(Ok(_)) => continue,
            None => break None,
        }
    };
    assert!(
        matches!(ended, Some(LlmError::NeverAnswered { .. })),
        "a short prompt buys no allowance, so the silence is still given up on: {ended:?}"
    );
}

/// Accept the connection, read the request, and never write a byte. A tunnel
/// whose far end has gone looks exactly like this from here: the listener is
/// still on the local port, so connecting succeeds and nothing follows.
async fn serve_nothing() -> String {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let (mut socket, _) = listener.accept().await.unwrap();
        let mut scratch = [0u8; 8192];
        let _ = socket.read(&mut scratch).await;
        tokio::time::sleep(Duration::from_secs(30)).await;
    });
    format!("http://{addr}/v1")
}

/// A reply that starts arriving and stops, without closing the connection.
/// `Content-Length` promises more than is sent, so the client is left waiting
/// for a body that is never finished.
async fn serve_half_a_body() -> String {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let (mut socket, _) = listener.accept().await.unwrap();
        let mut scratch = [0u8; 8192];
        let _ = socket.read(&mut scratch).await;
        socket
            .write_all(
                b"HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: 400\r\n\r\n\
                  {\"choices\":[{\"message\":{\"role\":\"assist",
            )
            .await
            .unwrap();
        socket.flush().await.unwrap();
        tokio::time::sleep(Duration::from_secs(30)).await;
    });
    format!("http://{addr}/v1")
}

/// A connection that is taken and then never answered has no clock of its own:
/// the bytes that would reset the stream's patience never arrive, so nothing
/// inside the stream is reached at all. It was covered by a ten-minute total
/// deadline on the client — the same deadline that cut replies still arriving —
/// and when that went, this had to be bounded where it can be judged.
#[tokio::test]
async fn a_connection_taken_and_never_answered_is_given_up_on_by_the_patience_that_was_set() {
    // Above the floor that covers connecting, so what is measured here is the
    // patience and not that floor.
    let idle = Duration::from_secs(6);
    let request = Request::new(vec![Message::user("hi")]);
    let patience = rook_llm::first_token_patience(idle, request.prompt_bytes());

    let url = serve_nothing().await;
    let started = std::time::Instant::now();
    let refused = provider(url, idle).stream(request).await.err();
    assert!(
        matches!(refused, Some(LlmError::NeverAnswered { .. })),
        "silence before a single byte is a model that never answered: {refused:?}"
    );
    // The bound was reached rather than something else ending it early, and it
    // is the one that was set rather than a deadline nobody chose.
    assert!(
        started.elapsed() >= patience && started.elapsed() < patience * 4,
        "given up on at the patience of {patience:?}, not at {:?}",
        started.elapsed()
    );
}

/// The patience is how long the model may be *silent*, not how long it may
/// take. A clock on the whole answer was set here once, at ten minutes, and a
/// reply arriving a token at a time was cut at exactly ten minutes and reported
/// as `operation timed out` — which reads as the endpoint having gone away, and
/// was read that way for weeks. The scale differs; the shape is this one.
#[tokio::test]
async fn the_patience_is_how_long_it_may_be_silent_not_how_long_it_may_take() {
    // The gap is what must stay well under the patience, and the total what
    // must exceed it. Twelve times over on the gap, because the runner that
    // found the last timing constant here is a virtual machine under load.
    let idle = Duration::from_millis(1_500);
    let gap = Duration::from_millis(100);
    let pieces = 30;
    let url = serve_bytes(
        std::iter::repeat_n(
            "data: {\"choices\":[{\"delta\":{\"content\":\"tok \"}}]}\n\n".as_bytes(),
            pieces,
        )
        .collect(),
        gap,
        false,
    )
    .await;

    let request = Request::new(vec![Message::user("hi")]);
    let patience = rook_llm::first_token_patience(idle, request.prompt_bytes());
    let started = std::time::Instant::now();
    let mut stream = provider(url, idle).stream(request).await.unwrap();
    let mut text = String::new();
    while let Some(delta) = stream.next().await {
        if let Delta::Text(t) = delta.expect("a reply still arriving is not late") {
            text.push_str(&t);
        }
    }
    // The precondition, and the whole of the claim: the answer took several
    // times the patience to arrive, and no gap in it came close.
    assert!(
        started.elapsed() > patience,
        "the answer has to outlast the patience or this proves nothing: {:?} against {patience:?}",
        started.elapsed()
    );
    assert_eq!(text, "tok ".repeat(pieces), "and all of it arrived");
}

/// The same question for a reply that is not streamed. Its body arrives after
/// the model has already finished, so a pause in it is a connection that has
/// stopped — and with no total deadline on the client, waiting on one is a turn
/// that waits for ever.
#[tokio::test]
async fn a_body_that_stops_halfway_is_given_up_on_rather_than_waited_out() {
    // Generous enough that a runner pausing between two reads is not mistaken
    // for a body that stopped: what is being told apart here is stopped from
    // slow, and the number only has to be longer than slow.
    let idle = Duration::from_secs(2);
    let url = serve_half_a_body().await;
    let started = std::time::Instant::now();
    let refused = provider(url, idle).complete(request()).await.err();
    assert!(
        matches!(refused, Some(LlmError::Stalled { .. })),
        "a body that stopped arriving is a stall: {refused:?}"
    );
    assert!(
        started.elapsed() >= idle && started.elapsed() < idle * 5,
        "given up on by the patience rather than by a deadline nobody set: {:?}",
        started.elapsed()
    );
}

#[test]
fn sse_line_endings_and_utf8_can_split_at_every_byte_boundary() {
    for separator in ["\n", "\r\n", "\r"] {
        let text = format!("data: привет{separator}{separator}data: next{separator}{separator}");
        for split in 0..=text.len() {
            let mut frames = rook_llm::Frames::new();
            frames.feed(&text.as_bytes()[..split]);
            let mut ready = frames.ready();
            frames.feed(&text.as_bytes()[split..]);
            ready.extend(frames.ready());
            assert_eq!(
                ready,
                ["data: привет\n\n", "data: next\n\n"],
                "separator {separator:?}, split {split}"
            );
            assert_eq!(frames.held(), 0);
        }
    }
    let mut frames = rook_llm::Frames::new();
    let mut ready = Vec::new();
    for byte in "data: я\r\n\r\ndata: ю\r\rdata: z\n\n".bytes() {
        frames.feed(&[byte]);
        ready.extend(frames.ready());
    }
    assert_eq!(ready, ["data: я\n\n", "data: ю\n\n", "data: z\n\n"]);
}

#[tokio::test]
async fn a_provider_using_the_default_stream_keeps_its_signed_reasoning() {
    struct CompletionOnly;
    #[async_trait::async_trait]
    impl Provider for CompletionOnly {
        fn id(&self) -> &str {
            "completion-only"
        }
        fn context_window(&self) -> usize {
            32000
        }
        async fn complete(&self, _: Request) -> rook_llm::Result<rook_llm::Response> {
            let mut message = Message::assistant("checked");
            message
                .reasoning
                .push(serde_json::json!({"type":"thinking","thinking":"working","signature":"opaque"}));
            message.tool_calls.push(rook_llm::ToolCall {
                id: "original".into(),
                name: "inspect".into(),
                arguments: serde_json::json!({}),
            });
            Ok(rook_llm::Response {
                message,
                model: self.id().into(),
                stop_reason: StopReason::ToolUse,
                usage: Default::default(),
            })
        }
    }
    let mut stream = CompletionOnly.stream(Request::new(vec![])).await.unwrap();
    let mut assembler = rook_llm::Assembler::default();
    while let Some(delta) = stream.next().await {
        assembler.push(delta.unwrap()).unwrap();
    }
    let response = assembler.finish();
    assert_eq!(response.message.reasoning[0]["signature"], "opaque");
    assert_eq!(response.message.tool_calls[0].id, "original");
}

#[tokio::test]
async fn broken_echo_needs_an_explicit_native_stop_and_a_complete_batch() {
    let first = concat!(
        r#"data: {"choices":[{"delta":{"content":"[think"}}]}"#,
        "\n\n",
        r#"data: {"choices":[{"delta":{"content":"ing]\nprivate\n{\"tool\":\"write_file\"}","tool_calls":[{"index":0,"id":"c1","function":{"name":"read_file","arguments":"{\"pa"}}]}}]}"#,
        "\n\n",
        r#"data: {"choices":[{"delta":{"tool_calls":[{"index":0,"function":{"arguments":"th\":\"a.txt\"}"}}]}}]}"#,
        "\n\n",
    );
    let finish = "data: {\"choices\":[{\"delta\":{},\"finish_reason\":\"tool_calls\"}],\"usage\":{\"prompt_tokens\":39622,\"completion_tokens\":660}}\n\n";
    let broken = "data: {\"choices\":[{\"delta\":{\"tool_calls\":[{\"index\":1,\"id\":\"c2\",\"function\":{\"name\":\"read_file\",\"arguments\":\"{\"}}]}}]}\n\n";
    for (extra, ending, accepted) in [
        ("", finish, true),
        (broken, finish, false),
        ("", "", false),
        ("", "data: [DONE]\n\n", false),
        ("", "data: {\"choices\":[{\"delta\":{},\"finish_reason\":\"length\"}]}\n\n", false),
    ] {
        let url = serve(vec![first, extra, ending], Duration::ZERO, false).await;
        let mut stream = provider(url, Duration::from_secs(5)).stream(request()).await.unwrap();
        let mut calls = 0;
        let mut done = false;
        let mut failed = false;
        while let Some(delta) = stream.next().await {
            match delta {
                Ok(Delta::ToolCall(call)) => {
                    calls += 1;
                    assert_eq!(call.name, "read_file");
                    assert_eq!(call.arguments["path"], "a.txt");
                }
                Ok(Delta::Done { stop_reason, usage, .. }) => {
                    assert_eq!(stop_reason, StopReason::ToolUse);
                    assert_eq!((usage.input_tokens, usage.output_tokens), (39622, 660));
                    done = true;
                }
                Ok(Delta::Text(_) | Delta::Reasoning(_)) => panic!("private content escaped"),
                Err(error) => {
                    assert!(error.to_string().contains("unterminated"));
                    assert!(!error.to_string().contains("private"));
                    failed = true;
                }
                _ => {}
            }
        }
        assert_eq!((calls, done, failed), (usize::from(accepted), accepted, !accepted));
    }
}
