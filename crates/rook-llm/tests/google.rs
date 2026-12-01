//! Google's own shape, which the OpenAI dialect does not cover: two roles, the
//! system prompt beside the conversation rather than in it, and tool calls and
//! results as parts of a message.

use std::time::Duration;

use rook_llm::google::{Config, Google};
use rook_llm::{Message, Provider, Request, Role, StopReason, ToolCall, ToolSpec};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

/// Answers once and hands back what it was sent, so the request can be asserted
/// on rather than assumed.
async fn serve(body: &str) -> (String, tokio::sync::oneshot::Receiver<String>) {
    let (tx, rx) = tokio::sync::oneshot::channel();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let response = format!(
        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nConnection: close\r\nContent-Length: {}\r\n\r\n{body}",
        body.len()
    );
    tokio::spawn(async move {
        let (mut socket, _) = listener.accept().await.unwrap();
        let mut scratch = vec![0u8; 65536];
        let read = socket.read(&mut scratch).await.unwrap_or(0);
        let _ = tx.send(String::from_utf8_lossy(&scratch[..read]).into_owned());
        let _ = socket.write_all(response.as_bytes()).await;
    });
    (format!("http://{addr}/v1beta"), rx)
}

fn provider(url: String) -> Google {
    let mut config = Config::new(url, "test-key".into(), "gemini-2.5-pro");
    config.stream_idle_timeout = Duration::from_secs(5);
    Google::new("google/gemini-2.5-pro", "gemini-2.5-pro", config).unwrap()
}

fn sent(raw: &str) -> serde_json::Value {
    let body = raw.split_once("\r\n\r\n").expect("a request with a body").1;
    serde_json::from_str(body).expect("the body is json")
}

const ANSWERED: &str = r#"{
  "candidates": [{"content": {"role":"model","parts": [{"text": "the sky is blue"}]}, "finishReason": "STOP"}],
  "promptFeedback": {"blockReason": "BLOCK_REASON_UNSPECIFIED"},
  "usageMetadata": {"promptTokenCount": 11, "candidatesTokenCount": 4, "cachedContentTokenCount": 7},
  "modelVersion": "gemini-2.5-pro-002"
}"#;

#[tokio::test]
async fn sampling_is_left_to_google_unless_the_caller_overrides_it() {
    for temperature in [None, Some(0.0), Some(0.6)] {
        let (url, sent_body) = serve(ANSWERED).await;
        let mut request = Request::new(vec![Message::user("hello")]);
        request.temperature = temperature;
        provider(url).complete(request).await.unwrap();
        let body = sent(&sent_body.await.unwrap());
        let config = &body["generationConfig"];
        if temperature.is_none() {
            assert!(config.get("temperature").is_none(), "{body}");
        } else {
            assert_eq!(config["temperature"], serde_json::json!(temperature), "{body}");
        }
    }
}

#[tokio::test]
async fn a_plain_answer_carries_its_usage_and_the_model_that_replied() {
    let (url, _sent) = serve(ANSWERED).await;
    let response = provider(url).complete(Request::new(vec![Message::user("what colour?")])).await.unwrap();

    assert_eq!(response.message.content, "the sky is blue");
    assert_eq!(response.stop_reason, StopReason::EndTurn);
    assert_eq!(response.usage.input_tokens, 11);
    assert_eq!(response.usage.cache_read_tokens, 7, "cached content is prompt tokens not paid for");
    assert_eq!(response.model, "gemini-2.5-pro-002", "the version that answered, not the one asked for");
}

#[tokio::test]
async fn the_system_prompt_travels_beside_the_conversation_not_inside_it() {
    let (url, sent_body) = serve(ANSWERED).await;
    let request = Request::new(vec![
        Message::system("be terse"),
        Message::system("and precise"),
        Message::user("hello"),
    ]);
    provider(url).complete(request).await.unwrap();

    let body = sent(&sent_body.await.unwrap());
    assert_eq!(
        body["systemInstruction"]["parts"][0]["text"], "be terse\n\nand precise",
        "there is one system field and no system role, so several become one: {body}"
    );
    assert_eq!(body["contents"].as_array().unwrap().len(), 1, "and none of them is a turn: {body}");
    assert_eq!(body["contents"][0]["role"], "user");
}

#[tokio::test]
async fn a_tool_result_names_the_call_it_answers() {
    let (url, sent_body) = serve(ANSWERED).await;
    let asked = Message {
        role: Role::Assistant,
        content: String::new(),
        tool_calls: vec![ToolCall {
            id: "read_file-0".into(),
            name: "read_file".into(),
            arguments: serde_json::json!({ "path": "a.txt" }),
        }],
        tool_call_id: None,
        cache: false,
        images: Vec::new(),
        reasoning: Vec::new(),
    };
    let request =
        Request::new(vec![Message::user("read a.txt"), asked, Message::tool_result("read_file-0", "hello")]);
    provider(url).complete(request).await.unwrap();

    let body = sent(&sent_body.await.unwrap());
    assert_eq!(body["contents"][1]["role"], "model");
    assert_eq!(body["contents"][1]["parts"][0]["functionCall"]["name"], "read_file");
    assert_eq!(
        body["contents"][2]["role"], "user",
        "a result goes back as a user turn, which is the part that surprises: {body}"
    );
    assert_eq!(
        body["contents"][2]["parts"][0]["functionResponse"]["name"], "read_file",
        "the protocol pairs by name, so the call the id referred to has to be remembered: {body}"
    );
}

#[tokio::test]
async fn tools_are_declared_under_one_entry() {
    let (url, sent_body) = serve(ANSWERED).await;
    let mut request = Request::new(vec![Message::user("go")]);
    request.tools = vec![
        ToolSpec {
            name: "read_file".into(),
            description: "Read a file.".into(),
            parameters: serde_json::json!({"type": "object"}),
        },
        ToolSpec {
            name: "run".into(),
            description: "Run a command.".into(),
            parameters: serde_json::json!({"type": "object"}),
        },
    ];
    provider(url).complete(request).await.unwrap();

    let body = sent(&sent_body.await.unwrap());
    let declarations = body["tools"][0]["functionDeclarations"].as_array().unwrap();
    assert_eq!(declarations.len(), 2, "one tools entry holding every function: {body}");
    assert_eq!(declarations[0]["name"], "read_file");
}

#[tokio::test]
async fn a_turn_that_called_a_tool_is_not_reported_as_finished() {
    let (url, _sent) = serve(
        r#"{"candidates":[{"content":{"role":"model","parts":[
             {"text":"looking"},
             {"functionCall":{"name":"read_file","args":{"path":"a.txt"}}}
           ]},"finishReason":"STOP"}]}"#,
    )
    .await;
    let response = provider(url).complete(Request::new(vec![Message::user("go")])).await.unwrap();

    assert_eq!(
        response.stop_reason,
        StopReason::ToolUse,
        "a turn ending in a call still reports STOP, so the calls are what says it is not over"
    );
    assert_eq!(response.message.tool_calls.len(), 1);
    assert_eq!(response.message.tool_calls[0].arguments["path"], "a.txt");
    assert!(!response.message.tool_calls[0].id.is_empty(), "the loop pairs results by id");
}

#[tokio::test]
async fn signed_buffered_parts_stay_bound_to_the_route_and_to_the_original_call() {
    let (url, _) = serve(r#"{"candidates":[{"content":{"parts":[
        {"text":"visible"}, {"text":"","thoughtSignature":"fixture-signed-empty-text"},
        {"functionCall":{"id":"native-id","name":"look","args":{"path":"first"}},"thoughtSignature":"fixture-signed-call"},
        {"functionCall":{"name":"look","args":{"path":"second"}}}
    ]},"finishReason":"STOP"}]}"#).await;
    let original = provider(url);
    let message = original.complete(Request::new(vec![Message::user("start")])).await.unwrap().message;
    assert_eq!(message.content, "visible");
    assert_eq!(
        (message.tool_calls[0].id.as_str(), message.tool_calls[1].id.as_str()),
        ("native-id", "look-1")
    );
    let state = message.reasoning[0]["parts"].as_array().unwrap();
    assert_eq!(state[1], serde_json::json!({"text":"","thoughtSignature":"fixture-signed-empty-text"}));
    assert_eq!(state[2]["thoughtSignature"], "fixture-signed-call");
    assert!(state[3].get("thoughtSignature").is_none());

    let mut history = vec![
        Message::user("start"),
        message,
        Message::tool_result("native-id", "first result"),
        Message::tool_result("look-1", "second result"),
    ];
    assert!(original.can_replay_reasoning(&history));
    let mut edited = history.clone();
    edited[1].tool_calls[0].arguments["path"] = serde_json::json!("changed");
    assert!(!original.can_replay_reasoning(&edited));

    let (foreign_url, seen) = serve(ANSWERED).await;
    let foreign = provider(foreign_url.clone());
    let chat = rook_llm::openai::OpenAiCompatible::new(
        "chat",
        "local",
        rook_llm::openai::Config::new(foreign_url, None, 8192),
    )
    .unwrap();
    assert!(!foreign.can_replay_reasoning(&history));
    assert!(!chat.can_replay_reasoning(&history));
    history.push(Message::user("new turn"));
    assert!(foreign.can_replay_reasoning(&history));
    assert!(chat.can_replay_reasoning(&history));
    foreign.complete(Request::new(history)).await.unwrap();
    let bytes = seen.await.unwrap();
    assert!(!bytes.contains("thoughtSignature"));
    assert!(bytes.contains("first result") && bytes.contains("new turn"));
}

#[tokio::test]
async fn thinking_is_asked_for_only_when_an_effort_is() {
    let (url, sent_body) = serve(ANSWERED).await;
    provider(url).complete(Request::new(vec![Message::user("go")])).await.unwrap();
    let body = sent(&sent_body.await.unwrap());
    assert!(
        body["generationConfig"]["thinkingConfig"].is_null(),
        "a model without a thinking budget rejects the field outright: {body}"
    );

    let (url, sent_body) = serve(ANSWERED).await;
    let mut request = Request::new(vec![Message::user("go")]);
    request.effort = Some(rook_llm::Effort::Low);
    provider(url).complete(request).await.unwrap();
    let body = sent(&sent_body.await.unwrap());
    assert_eq!(body["generationConfig"]["thinkingConfig"]["thinkingBudget"], 1024);
}

#[tokio::test]
async fn thinking_budgets_respect_small_output_limits_and_model_minimums() {
    for (model, limit, expected) in [
        ("gemini-2.5-pro", 128, None),
        ("gemini-2.5-pro", 180, Some(128)),
        ("gemini-2.5-flash", 1, Some(0)),
        ("gemini-2.5-flash-lite", 300, Some(0)),
        ("gemini-2.5-flash-lite", 600, Some(512)),
    ] {
        let (url, sent_body) = serve(ANSWERED).await;
        let config = Config::new(url, "test-key".into(), model);
        let provider = Google::new("google/test", model, config).unwrap();
        let mut request = Request::new(vec![Message::user("answer briefly")]);
        request.effort = Some(rook_llm::Effort::High);
        request.max_output_tokens = limit;
        provider.complete(request).await.unwrap();
        let body = sent(&sent_body.await.unwrap());
        let config = &body["generationConfig"];
        assert_eq!(config["maxOutputTokens"], limit);
        assert_eq!(
            config.pointer("/thinkingConfig/thinkingBudget").and_then(serde_json::Value::as_u64),
            expected,
            "{model} at {limit}"
        );
    }
}

#[tokio::test]
async fn the_listing_strips_the_prefix_every_name_carries() {
    let (url, _sent) = serve(
        r#"{"models":[{"name":"models/gemini-2.5-pro","displayName":"Gemini 2.5 Pro","inputTokenLimit":1048576}]}"#,
    )
    .await;
    let models = provider(url).models().await.unwrap();

    assert_eq!(models[0].id, "gemini-2.5-pro", "`models/` is addressing, not part of the name");
    assert_eq!(models[0].context_window, Some(1_048_576));
}

/// Frames as the SSE transport delivers them: each is a whole response object
/// carrying the next slice, not a diff of one.
async fn serve_sse(frames: &[&str]) -> String {
    serve_sse_body(frames.iter().map(|f| format!("data: {f}\n\n")).collect()).await
}

async fn serve_sse_body(body: String) -> String {
    serve_sse_body_with_missing_bytes(body, 0).await
}

async fn serve_sse_body_with_missing_bytes(body: String, missing_bytes: usize) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let (mut socket, _) = listener.accept().await.unwrap();
        let mut scratch = vec![0u8; 65536];
        let _ = socket.read(&mut scratch).await;
        let head = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\n\r\n",
            body.len() + missing_bytes
        );
        let _ = socket.write_all(head.as_bytes()).await;
        let _ = socket.write_all(body.as_bytes()).await;
    });
    format!("http://{addr}/v1beta")
}

#[tokio::test]
async fn an_error_at_eof_is_reported_even_after_a_candidate_finish_reason() {
    use futures_util::StreamExt;
    use rook_llm::{Delta, LlmError};

    let url = serve_sse_body(concat!(
        "data: {\"candidates\":[{\"content\":{\"parts\":[{\"text\":\"partial\"}]},\"finishReason\":\"STOP\"}]}\n\n",
        "data: {\"error\":{\"code\":503,\"message\":\"upstream unavailable\"}}",
    ).into()).await;
    let mut stream = provider(url).stream(Request::new(vec![Message::user("go")])).await.unwrap();
    assert!(matches!(stream.next().await, Some(Ok(Delta::Text(text))) if text == "partial"));
    assert!(matches!(
        stream.next().await,
        Some(Err(LlmError::Status { status: 503, body, .. })) if body.contains("upstream unavailable")
    ));
    assert!(stream.next().await.is_none());
}

#[tokio::test]
async fn a_stream_yields_text_as_it_arrives_and_calls_whole() {
    use futures_util::StreamExt;
    use rook_llm::stream::Delta;

    let url = serve_sse(&[
        r#"{"candidates":[{"content":{"parts":[{"text":"the "}]}}],"modelVersion":"gemini-2.5-flash"}"#,
        r#"{"candidates":[{"content":{"parts":[{"text":"sky "}]}}]}"#,
        r#"{"candidates":[{"content":{"parts":[{"thought":true,"text":"considering"}]}}]}"#,
        r#"{"candidates":[{"content":{"parts":[{"functionCall":{"name":"look","args":{"at":"up"}}}]},"finishReason":"STOP"}],"usageMetadata":{"promptTokenCount":9,"candidatesTokenCount":3}}"#,
    ])
    .await;

    let mut stream = provider(url).stream(Request::new(vec![Message::user("go")])).await.unwrap();
    let (mut text, mut reasoning, mut calls, mut done) = (String::new(), String::new(), 0, None);
    while let Some(delta) = stream.next().await {
        match delta.unwrap() {
            Delta::Effort(_) | Delta::Dispatch(_) | Delta::IncompleteDetails(_) => {
                panic!("no retry wrapper in this direct dialect test")
            }
            Delta::ResponseMetadata { usage_reported, completion_confirmed } => {
                assert!(usage_reported && completion_confirmed);
            }
            Delta::Text(t) => text.push_str(&t),
            Delta::Reasoning(t) => reasoning.push_str(&t),
            // Google signs nothing and asks for nothing back.
            Delta::ReasoningDone(block) => panic!("no blocks here: {block}"),
            Delta::ToolCall(c) => {
                assert_eq!(c.arguments["at"], "up", "a call is delivered complete or not at all");
                calls += 1;
            }
            Delta::Done { stop_reason, usage, model } => done = Some((stop_reason, usage, model)),
        }
    }

    assert_eq!(text, "the sky ");
    assert_eq!(reasoning, "considering", "thinking parts are marked rather than separated");
    assert_eq!(calls, 1);
    let (stop, usage, model) = done.expect("the stream says how it ended");
    assert_eq!(stop, StopReason::ToolUse);
    assert_eq!(usage.input_tokens, 9);
    assert_eq!(model, "gemini-2.5-flash", "reported once, on the first frame, and kept");
}

#[tokio::test]
async fn a_tool_call_in_an_earlier_frame_does_not_override_max_tokens() {
    use futures_util::StreamExt;
    const CALL_AND_LIMIT: &str = r#"{"candidates":[{"content":{"parts":[{"functionCall":{"name":"look","args":{}},"thoughtSignature":"unconfirmed"}]},"finishReason":"MAX_TOKENS"}],"usageMetadata":{"promptTokenCount":9,"candidatesTokenCount":3}}"#;
    let request = Request::new(vec![Message::user("go")]);
    let (url, _) = serve(CALL_AND_LIMIT).await;
    let buffered = provider(url).complete(request.clone()).await.unwrap();
    let url = serve_sse(&[
        r#"{"candidates":[{"content":{"parts":[{"functionCall":{"name":"look","args":{}},"thoughtSignature":"unconfirmed"}]}}]}"#,
        r#"{"candidates":[{"finishReason":"MAX_TOKENS"}],"usageMetadata":{"promptTokenCount":9,"candidatesTokenCount":3}}"#,
        r#"{"candidates":[{"finishReason":"STOP"}]}"#,
    ]).await;
    let mut stream = provider(url).stream(request).await.unwrap();
    let mut assembler = rook_llm::Assembler::default();
    while let Some(delta) = stream.next().await {
        let delta = delta.unwrap();
        assert!(!matches!(delta, rook_llm::Delta::ToolCall(_) | rook_llm::Delta::ReasoningDone(_)));
        assembler.push(delta).unwrap();
    }
    assert!(assembler.completion_confirmed() && assembler.usage_reported());
    for response in [buffered, assembler.finish()] {
        assert_eq!(response.stop_reason, StopReason::MaxTokens);
        assert!(response.message.tool_calls.is_empty());
        assert!(response.message.reasoning.is_empty());
        assert_eq!((response.usage.input_tokens, response.usage.output_tokens), (9, 3));
    }
}

#[tokio::test]
async fn gemini_keeps_text_and_usage_when_max_tokens_interrupts_a_malformed_tool_call() {
    use futures_util::StreamExt;

    let request = Request::new(vec![Message::user("go")]);
    let (url, _) = serve(
        r#"{"candidates":[{"content":{"parts":[{"text":"visible "},{"functionCall":{"args":{}},"thoughtSignature":"partial"},{"text":"reply"}]},"finishReason":"MAX_TOKENS"}],"usageMetadata":{"promptTokenCount":9,"candidatesTokenCount":3}}"#,
    )
    .await;
    let buffered = provider(url).complete_with_metadata(request.clone()).await.unwrap();
    assert!(buffered.completion_confirmed && buffered.usage_reported);
    let url = serve_sse(&[
        r#"{"candidates":[{"content":{"parts":[{"text":"visible "},{"functionCall":{"args":{}},"thoughtSignature":"partial"}]}}]}"#,
        r#"{"candidates":[{"content":{"parts":[{"text":"reply"}]},"finishReason":"MAX_TOKENS"}],"usageMetadata":{"promptTokenCount":9,"candidatesTokenCount":3}}"#,
    ])
    .await;
    let mut stream = provider(url).stream(request).await.unwrap();
    let mut assembler = rook_llm::Assembler::default();
    while let Some(delta) = stream.next().await {
        let delta = delta.unwrap();
        assert!(!matches!(delta, rook_llm::Delta::ToolCall(_) | rook_llm::Delta::ReasoningDone(_)));
        assembler.push(delta).unwrap();
    }
    assert!(assembler.completion_confirmed() && assembler.usage_reported());
    for response in [buffered.response, assembler.finish()] {
        assert_eq!(response.stop_reason, StopReason::MaxTokens);
        assert_eq!(response.message.content, "visible reply");
        assert!(response.message.tool_calls.is_empty() && response.message.reasoning.is_empty());
        assert_eq!((response.usage.input_tokens, response.usage.output_tokens), (9, 3));
    }
}

#[tokio::test]
async fn gemini_rejects_a_malformed_tool_in_a_confirmed_batch_before_releasing_any_calls() {
    use futures_util::StreamExt;

    let request = Request::new(vec![Message::user("go")]);
    let url = serve_sse(&[
        r#"{"candidates":[{"content":{"parts":[{"functionCall":{"name":"look","args":{}}},{"functionCall":{"args":{}}}]},"finishReason":"STOP"}]}"#,
    ])
    .await;
    let mut stream = provider(url).stream(request).await.unwrap();
    assert!(matches!(stream.next().await.unwrap(), Err(rook_llm::LlmError::Decode(_))));
    assert!(stream.next().await.is_none());
}

#[tokio::test]
async fn gemini_accounts_for_thinking_in_buffered_and_streamed_usage() {
    use futures_util::StreamExt;

    let request = Request::new(vec![Message::user("go")]);
    for (wire, expected) in [
        (
            r#"{"candidates":[{"content":{"parts":[{"text":"done"}]},"finishReason":"STOP"}],"usageMetadata":{"promptTokenCount":11,"cachedContentTokenCount":3,"candidatesTokenCount":4,"thoughtsTokenCount":23}}"#,
            27,
        ),
        (
            r#"{"candidates":[{"finishReason":"MAX_TOKENS"}],"usageMetadata":{"promptTokenCount":11,"cachedContentTokenCount":3,"thoughtsTokenCount":23}}"#,
            23,
        ),
    ] {
        let (url, _) = serve(wire).await;
        let completed = provider(url).complete_with_metadata(request.clone()).await.unwrap();
        assert!(completed.usage_reported);
        let usage = completed.response.usage;
        assert_eq!((usage.input_tokens, usage.cache_read_tokens, usage.output_tokens), (11, 3, expected));
    }

    let url = serve_sse(&[
        r#"{"candidates":[{"content":{"parts":[{"text":"done"}]}}],"usageMetadata":{"promptTokenCount":11,"cachedContentTokenCount":3,"candidatesTokenCount":1,"thoughtsTokenCount":20}}"#,
        r#"{"candidates":[{"finishReason":"STOP"}],"usageMetadata":{"candidatesTokenCount":4}}"#,
        r#"{"usageMetadata":{"thoughtsTokenCount":23}}"#,
    ])
    .await;
    let mut stream = provider(url).stream(request).await.unwrap();
    let mut assembler = rook_llm::Assembler::default();
    while let Some(delta) = stream.next().await {
        assembler.push(delta.unwrap()).unwrap();
    }
    assert!(assembler.completion_confirmed() && assembler.usage_reported());
    let usage = assembler.finish().usage;
    assert_eq!((usage.input_tokens, usage.cache_read_tokens, usage.output_tokens), (11, 3, 27));
}

#[tokio::test]
async fn gemini_releases_tools_only_after_an_explicit_stop() {
    use futures_util::StreamExt;

    for (reason, confirmed) in [
        ("", false),
        ("FINISH_REASON_UNSPECIFIED", false),
        ("CONTINUATION", false),
        ("OTHER", true),
        ("STOP", true),
    ] {
        let request = Request::new(vec![Message::user("go")]);
        let frame = serde_json::json!({"candidates":[{
            "content":{"parts":[{"text":"visible"},{"functionCall":{"name":"look","args":{}},"thoughtSignature":"signed"}]},
            "finishReason":reason
        }],"usageMetadata":{"promptTokenCount":9,"candidatesTokenCount":3}})
        .to_string();
        let (url, _) = serve(&frame).await;
        let buffered = provider(url).complete_with_metadata(request.clone()).await.unwrap();

        let mut frames = vec![frame.as_str()];
        if reason == "CONTINUATION" {
            frames.push(r#"{"candidates":[{"finishReason":"STOP"}]}"#);
        } else if reason == "STOP" {
            frames.push(r#"{"candidates":[{"finishReason":"FINISH_REASON_UNSPECIFIED"}]}"#);
        }
        let url = serve_sse(&frames).await;
        let mut stream = provider(url).stream(request).await.unwrap();
        let mut assembler = rook_llm::Assembler::default();
        while let Some(delta) = stream.next().await {
            assembler.push(delta.unwrap()).unwrap();
        }
        if reason == "CONTINUATION" {
            assert!(assembler.incomplete_details().contains("CONTINUATION"));
        }
        assert_eq!(assembler.completion_confirmed(), confirmed, "streamed {reason:?}");
        assert_eq!(buffered.completion_confirmed, confirmed, "buffered {reason:?}");
        assert!(assembler.usage_reported() && buffered.usage_reported);
        let allowed = reason == "STOP";
        for response in [buffered.response, assembler.finish()] {
            assert_eq!(response.message.content, "visible");
            assert_eq!(response.message.tool_calls.len(), usize::from(allowed), "{reason:?}");
            assert_eq!(response.message.reasoning.len(), usize::from(allowed), "{reason:?}");
            assert_eq!(response.stop_reason, if allowed { StopReason::ToolUse } else { StopReason::Other });
        }
    }
}

#[tokio::test]
async fn gemini_surfaces_a_blocked_prompt_in_buffered_and_streamed_responses() {
    use futures_util::StreamExt;

    const BLOCKED: &str = r#"{"promptFeedback":{"blockReason":"BLOCKLIST","blockReasonMessage":"This prompt matched a provider blocklist."},"usageMetadata":{"promptTokenCount":12,"candidatesTokenCount":0}}"#;
    let request = Request::new(vec![Message::user("go")]);
    let (url, _) = serve(BLOCKED).await;
    let buffered = provider(url).complete(request.clone()).await.unwrap_err();
    for (ending, missing_bytes) in [("\n\n", 0), ("", 0), ("", 2)] {
        let url = serve_sse_body_with_missing_bytes(format!("data: {BLOCKED}{ending}"), missing_bytes).await;
        let mut stream = provider(url).stream(request.clone()).await.unwrap();
        let error = stream.next().await.unwrap().unwrap_err();
        assert!(matches!(error, rook_llm::LlmError::PromptBlocked { usage: Some(ref usage), .. }
            if (usage.input_tokens, usage.output_tokens) == (12, 0)));
        let detail = error.to_string();
        assert!(detail.contains("blocked the prompt") && detail.contains("BLOCKLIST"), "{detail}");
        assert!(detail.contains("This prompt matched a provider blocklist."), "{detail}");
        assert!(stream.next().await.is_none());
    }
    let error = buffered.to_string();
    assert!(error.contains("blocked the prompt") && error.contains("BLOCKLIST"), "{error}");
}

#[tokio::test]
async fn inline_images_use_gemini_inline_data_beside_text() {
    let (url, seen) = serve(ANSWERED).await;
    let mut message = Message::user("inspect");
    message.images.push(rook_llm::Image {
        mime_type: "image/png".into(),
        data: "aW1hZ2U=".into(),
        width: 20,
        height: 30,
    });
    provider(url).complete(Request::new(vec![message])).await.unwrap();
    let body = sent(&seen.await.unwrap());
    assert_eq!(
        body["contents"][0]["parts"][1]["inlineData"],
        serde_json::json!({"mimeType":"image/png","data":"aW1hZ2U="})
    );
    assert_eq!(body["contents"][0]["parts"][0]["text"], "inspect");
}

#[tokio::test]
async fn legacy_tool_images_follow_a_separate_batch_of_function_responses() {
    let (url, seen) = serve(ANSWERED).await;
    let mut calls = Message::assistant("");
    calls.tool_calls = vec![
        rook_llm::ToolCall { id: "one".into(), name: "screenshot".into(), arguments: serde_json::json!({}) },
        rook_llm::ToolCall { id: "two".into(), name: "status".into(), arguments: serde_json::json!({}) },
    ];
    let mut image = Message::tool_result("one", "a screenshot");
    image.images.push(rook_llm::Image {
        mime_type: "image/png".into(),
        data: "aW1hZ2U=".into(),
        width: 1,
        height: 1,
    });
    let request = Request::new(vec![calls, image, Message::tool_result("two", "ready")]);
    provider(url).complete(request).await.unwrap();
    let body = sent(&seen.await.unwrap());
    let contents = body["contents"].as_array().unwrap();
    assert_eq!(contents.len(), 3, "{body}");
    let parts = contents[1]["parts"].as_array().unwrap();
    assert_eq!(parts.len(), 2);
    assert_eq!(parts[0]["functionResponse"]["name"], "screenshot");
    assert_eq!(parts[1]["functionResponse"]["name"], "status");
    assert_eq!(parts[1]["functionResponse"]["response"]["result"], "ready");
    assert_eq!(contents[2]["role"], "user");
    assert_eq!(contents[2]["parts"][1]["inlineData"]["data"], "aW1hZ2U=");
}

#[tokio::test]
async fn gemini_keeps_supported_tool_images_in_place_when_other_formats_need_a_media_turn() {
    let (url, seen) = serve(ANSWERED).await;
    let model = "gemini-3.1-pro-preview";
    let google = Google::new("google/test", model, Config::new(url, "test-key".into(), model)).unwrap();
    let mut call = Message::assistant("");
    call.tool_calls.push(ToolCall {
        id: "capture".into(),
        name: "screenshot".into(),
        arguments: serde_json::json!({}),
    });
    let mut result = Message::tool_result("capture", "two images");
    for (mime, data) in [("image/gif", "Z2lm"), ("image/png", "cG5n")] {
        result.images.push(rook_llm::Image {
            mime_type: mime.into(),
            data: data.into(),
            width: 1,
            height: 1,
        });
    }
    google.complete(Request::new(vec![Message::user("capture"), call, result])).await.unwrap();
    let body = sent(&seen.await.unwrap());
    let result = &body["contents"][2]["parts"][0]["functionResponse"];
    assert_eq!(result["response"]["result"], "two images");
    assert_eq!(result["parts"], serde_json::json!([{"inlineData":{"mimeType":"image/png","data":"cG5n"}}]));
    assert_eq!(
        body["contents"][3]["parts"][1]["inlineData"],
        serde_json::json!({"mimeType":"image/gif","data":"Z2lm"})
    );
}

#[tokio::test]
async fn a_tool_result_without_its_call_is_rejected_before_the_request() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/v1beta", listener.local_addr().unwrap());
    let google = provider(url);
    let mut call = Message::assistant("");
    call.tool_calls.push(ToolCall {
        id: "valid".into(),
        name: "read".into(),
        arguments: serde_json::json!({}),
    });
    let result = Message::tool_result("valid", "data");
    for history in [
        vec![Message::user("continue"), result.clone()],
        vec![call.clone(), result.clone(), result.clone()],
        vec![call, Message::user("new turn"), result],
    ] {
        let error = tokio::time::timeout(Duration::from_secs(2), google.complete(Request::new(history)))
            .await
            .unwrap()
            .unwrap_err();
        assert!(matches!(error, rook_llm::LlmError::Decode(message) if message.contains("no matching call")));
    }
    assert!(tokio::time::timeout(Duration::from_millis(30), listener.accept()).await.is_err());
}
