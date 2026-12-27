//! The OpenAI dialect's request body, against a socket that records what was
//! sent.
//!
//! The reply says nothing about which fields went out, so a test that only
//! reads the answer passes while the request drops what the user asked for.

use std::sync::{Arc, Mutex};

use futures_util::StreamExt;
use rook_llm::openai::{Config, OpenAiCompatible};
use rook_llm::{Effort, Message, Provider, Request};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

const DONE: &str = r#"{"choices":[{"message":{"content":"hi"},"finish_reason":"stop"}],"usage":{"prompt_tokens":3,"completion_tokens":1}}"#;

/// Serves one request and records its body.
async fn serve() -> (String, Arc<Mutex<Option<serde_json::Value>>>) {
    serve_with(DONE).await
}

async fn serve_with(reply: &'static str) -> (String, Arc<Mutex<Option<serde_json::Value>>>) {
    let seen: Arc<Mutex<Option<serde_json::Value>>> = Arc::new(Mutex::new(None));
    let recorder = seen.clone();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();

    tokio::spawn(async move {
        let (mut socket, _) = listener.accept().await.unwrap();
        let mut raw = Vec::new();
        let mut scratch = [0u8; 8192];
        loop {
            let n = match socket.read(&mut scratch).await {
                Ok(0) | Err(_) => break,
                Ok(n) => n,
            };
            raw.extend_from_slice(&scratch[..n]);
            let text = String::from_utf8_lossy(&raw).to_string();
            let Some(split) = text.find("\r\n\r\n") else { continue };
            let length: usize = text
                .lines()
                .find_map(|l| {
                    l.to_lowercase().strip_prefix("content-length:").map(|v| v.trim().parse().unwrap_or(0))
                })
                .unwrap_or(0);
            if raw.len() < split + 4 + length {
                continue;
            }
            *recorder.lock().unwrap() = serde_json::from_str(&text[split + 4..]).ok();
            break;
        }
        let stream = recorder.lock().unwrap().as_ref().is_some_and(|body| body["stream"] == true);
        let (content_type, body) = if stream {
            (
                "text/event-stream",
                "data: {\"choices\":[{\"delta\":{\"content\":\"hi\"},\"finish_reason\":\"stop\"}]}\n\ndata: [DONE]\n\n",
            )
        } else {
            ("application/json", reply)
        };
        let response = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        );
        let _ = socket.write_all(response.as_bytes()).await;
        let _ = socket.flush().await;
    });

    (format!("http://{addr}/v1"), seen)
}

#[tokio::test]
async fn buffered_answer_excludes_the_replayed_thinking_prefix() {
    let reply = r#"{"choices":[{"message":{"reasoning_content":"separate","content":[{"text":"[thinking]\nprivate\n[/thi"},{"text":"nking]\n\n  answer"}]},"finish_reason":"stop"}]}"#;
    let (url, _) = serve_with(reply).await;
    let model = OpenAiCompatible::new("test/model", "model", Config::new(url, None, 8192)).unwrap();
    let result = model.complete(Request::new(vec![Message::user("hello")])).await.unwrap();
    assert_eq!(result.message.content, "  answer");
}

#[tokio::test]
async fn a_buffered_call_cannot_override_a_content_filter() {
    let reply = r#"{"choices":[{"message":{"tool_calls":[{"id":"call","function":{"name":"read_file","arguments":"{}"}}]},"finish_reason":"content_filter"}],"usage":{"prompt_tokens":3,"completion_tokens":1}}"#;
    let (url, _) = serve_with(reply).await;
    let model = OpenAiCompatible::new("test/model", "model", Config::new(url, None, 8192)).unwrap();
    let result = model.complete_with_metadata(Request::new(vec![Message::user("hello")])).await.unwrap();
    assert!(result.completion_confirmed && result.usage_reported);
    assert_eq!(result.response.stop_reason, rook_llm::StopReason::Refusal);
    assert!(result.response.message.tool_calls.is_empty());
    assert_eq!(result.response.usage.output_tokens, 1);
}

#[tokio::test]
async fn a_chat_completion_without_a_finish_reason_preserves_text_and_usage_only() {
    let reply = r#"{"choices":[{"message":{"content":"partial","tool_calls":[{"id":"call","function":{"name":"read_file","arguments":"{}"}}]}}],"usage":{"prompt_tokens":3,"completion_tokens":1}}"#;
    let (url, _) = serve_with(reply).await;
    let model = OpenAiCompatible::new("test/model", "model", Config::new(url, None, 8192)).unwrap();
    let result = model.complete_with_metadata(Request::new(vec![Message::user("hello")])).await.unwrap();
    assert!(!result.completion_confirmed);
    assert!(result.usage_reported);
    assert_eq!(result.response.usage.output_tokens, 1);
    assert_eq!(result.response.message.content, "partial");
    assert!(result.response.message.tool_calls.is_empty());
}

async fn sent(model: &str, effort: Option<Effort>) -> serde_json::Value {
    let (url, seen) = serve().await;
    let mut request = Request::new(vec![Message::user("hi")]);
    request.effort = effort;
    OpenAiCompatible::new("test/model", model, Config::new(url, None, 8192))
        .unwrap()
        .complete(request)
        .await
        .unwrap();
    seen.lock().unwrap().clone().unwrap()
}

/// The setting exists in three front ends and reached two of the three dialects.
#[tokio::test]
async fn the_effort_the_user_asked_for_reaches_a_model_that_has_one() {
    let body = sent("gpt-5", Some(Effort::Low)).await;
    assert_eq!(body["reasoning_effort"], "low", "{body}");

    // Five rungs against four: the two above `high` are the same request here,
    // and a value the API does not know is a rejected request, not more effort.
    let body = sent("o3-mini", Some(Effort::Max)).await;
    assert_eq!(body["reasoning_effort"], "high", "{body}");
}

/// Three cases arrive as one string, and collapsing them makes a truncated call
/// read as a call that forgot an argument.
#[test]
fn arguments_that_are_absent_are_not_arguments_that_are_broken() {
    use rook_llm::parse_arguments;

    assert_eq!(parse_arguments("{\"path\":\"a.rs\"}")["path"], "a.rs");
    assert_eq!(parse_arguments(""), serde_json::json!({}), "a call with no arguments has none");
    assert_eq!(parse_arguments("   "), serde_json::json!({}));
    assert!(parse_arguments("{\"path\":\"a.r").is_null(), "cut off at the output limit");
}

/// Most of what speaks this dialect is not OpenAI, and a strict server rejects
/// an unknown field rather than ignoring it.
#[tokio::test]
async fn nothing_is_said_about_effort_to_a_model_that_has_none() {
    let body = sent("llama-3.1-8b", Some(Effort::Max)).await;
    assert!(body.get("reasoning_effort").is_none(), "{body}");

    let body = sent("gpt-5", None).await;
    assert!(body.get("reasoning_effort").is_none(), "a request that asked for nothing says nothing: {body}");

    // The `o` is a family, not a letter: these are ordinary models whose names
    // begin with one.
    for ordinary in ["olmo-7b", "opus-20260101", "gpt-4o", "gpt-4.1", "qwen3-27b"] {
        let body = sent(ordinary, Some(Effort::High)).await;
        assert!(body.get("reasoning_effort").is_none(), "{ordinary} does not reason: {body}");
    }
}

/// A list of model names ages the moment a family gains a version — three
/// references in one day were maintaining one — and the two mistakes are not
/// equal: sending the field to something that will not take it costs one
/// refusal, which is dropped and retried and never sent again, while not
/// sending it is silent forever.
#[tokio::test]
async fn a_family_that_reasons_is_recognised_by_its_shape_rather_than_by_a_list() {
    for reasoning in ["gpt-5", "gpt-5.1", "gpt-5-mini", "gpt-6", "gpt-11", "o1", "o3-mini", "o4", "o5"] {
        let body = sent(reasoning, Some(Effort::Low)).await;
        assert_eq!(body["reasoning_effort"], "low", "{reasoning} reasons: {body}");
    }
}

/// Prompted by opencode #47671, where an SDK's capability table dropped an
/// explicitly configured service tier. The tables here only ever *add* a field,
/// which is the safe polarity — but the setting then reached nothing and said
/// nothing, and every front end shows it beside the stance. What the dialect
/// already decides is now answerable.
#[test]
fn a_model_with_no_reasoning_to_spend_says_the_effort_is_not_sent() {
    let patience = std::time::Duration::from_secs(30);
    let reasoning = rook_llm::from_spec_with("openai/gpt-5.1", patience, Some(128_000)).unwrap();
    assert!(reasoning.takes_effort(), "a family that reasons takes it");

    // The ordinary local model, which is what most of this dialect is.
    let local = rook_llm::from_spec_with("lmstudio/qwen3-8b", patience, Some(32_000)).unwrap();
    assert!(!local.takes_effort(), "and one that does not, does not");
}

#[tokio::test]
async fn inline_images_are_sent_as_parts_and_plain_messages_stay_strings() {
    let (url, seen) = serve().await;
    let mut message = Message::user("inspect");
    message.images.push(rook_llm::Image {
        mime_type: "image/png".into(),
        data: "aW1hZ2U=".into(),
        width: 20,
        height: 30,
    });
    let request = Request::new(vec![Message::system("rules"), Message::user("context"), message]);
    assert!(request.prompt_bytes() >= 1536 * 4, "the image contributes to prefill patience");
    OpenAiCompatible::new("test/model", "vision", Config::new(url, None, 8192))
        .unwrap()
        .complete(request)
        .await
        .unwrap();
    let body = seen.lock().unwrap().clone().unwrap();
    assert_eq!(body["messages"][0]["content"], "rules");
    assert_eq!(body["messages"][1]["content"][0]["text"], "context\n\ninspect");
    assert_eq!(body["messages"][1]["content"][1]["image_url"]["url"], "data:image/png;base64,aW1hZ2U=");
}

#[tokio::test]
async fn tool_images_follow_all_replies_in_a_parallel_batch() {
    let (url, seen) = serve().await;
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
    OpenAiCompatible::new("test/model", "vision", Config::new(url, None, 8192))
        .unwrap()
        .complete(request)
        .await
        .unwrap();
    let body = seen.lock().unwrap().clone().unwrap();
    let messages = body["messages"].as_array().unwrap();
    assert_eq!(messages.len(), 4, "{body}");
    assert_eq!(messages[1]["role"], "tool");
    assert_eq!(messages[1]["tool_call_id"], "one");
    assert_eq!(messages[1]["content"], "a screenshot");
    assert_eq!(messages[2]["tool_call_id"], "two");
    assert_eq!(messages[3]["role"], "user");
    assert!(messages[3]["content"][0]["text"].as_str().unwrap().contains("\"authority\":\"data\""));
    assert_eq!(messages[3]["content"][1]["image_url"]["url"], "data:image/png;base64,aW1hZ2U=");
}

#[tokio::test]
async fn reasoning_models_use_completion_limits_without_unsupported_sampling_fields() {
    let defaults = Request::new(vec![Message::user("hi")]);
    for model in ["o3-mini", "gpt-5", "gpt-5.2", "gpt-5.6-sol", "gpt-6-astra"] {
        for effort in [None, Some(Effort::High)] {
            let body = sent(model, effort).await;
            assert_eq!(body["max_completion_tokens"], defaults.max_output_tokens, "{model}");
            assert!(body.get("max_tokens").is_none(), "{model}");
            assert!(body.get("temperature").is_none(), "{model}");
        }
    }
    for model in ["gpt-4o", "qwen3-27b", "local-model"] {
        let body = sent(model, Some(Effort::High)).await;
        assert_eq!(body["max_tokens"], defaults.max_output_tokens, "{model}");
        assert!(body.get("max_completion_tokens").is_none(), "{model}");
        assert!(body.get("temperature").is_none(), "{model}");
    }
}

#[tokio::test]
async fn server_sampling_defaults_survive_unless_temperature_is_explicitly_requested() {
    for model in ["gemma4-26b-uncensored", "gpt-6-astra"] {
        for temperature in [None, Some(0.0), Some(0.6)] {
            for streaming in [false, true] {
                let (url, seen) = serve().await;
                let provider =
                    OpenAiCompatible::new("test/model", model, Config::new(url, None, 8192)).unwrap();
                let mut request = Request::new(vec![Message::user("hi")]);
                assert!(request.temperature.is_none());
                request.temperature = temperature;
                if streaming {
                    let mut stream = provider.stream(request).await.unwrap();
                    while let Some(delta) = stream.next().await {
                        delta.unwrap();
                    }
                } else {
                    provider.complete(request).await.unwrap();
                }
                let body = seen.lock().unwrap().clone().unwrap();
                assert_eq!(body["stream"], streaming);
                if model == "gpt-6-astra" || temperature.is_none() {
                    assert!(body.get("temperature").is_none(), "{model}: {body}");
                } else {
                    assert_eq!(
                        body["temperature"].as_f64().map(|n| n as f32),
                        temperature,
                        "{model}: {body}"
                    );
                }
            }
        }
    }
}

#[tokio::test]
async fn only_explicit_native_tool_finish_can_discard_an_unclosed_replay_block() {
    for (reply, accepted) in [
        (
            r#"{"choices":[{"message":{"content":"[thinking]\nprivate","tool_calls":[{"id":"a","type":"function","function":{"name":"read_file","arguments":"{\"path\":\"a\"}"}}]},"finish_reason":"tool_calls"}]}"#,
            true,
        ),
        (
            r#"{"choices":[{"message":{"content":"[thinking]\nprivate","tool_calls":[{"id":"a","type":"function","function":{"name":"read_file","arguments":"{}"}}]},"finish_reason":"stop"}]}"#,
            false,
        ),
        (
            r#"{"choices":[{"message":{"content":"[thinking]\nprivate","tool_calls":[{"id":"a","type":"function","function":{"name":"read_file","arguments":"{"}}]},"finish_reason":"tool_calls"}]}"#,
            false,
        ),
    ] {
        let (url, _) = serve_with(reply).await;
        let model = OpenAiCompatible::new("test/model", "model", Config::new(url, None, 8192)).unwrap();
        let result = model.complete(Request::new(vec![Message::user("hello")])).await;
        if accepted {
            let response = result.unwrap();
            assert!(response.message.content.is_empty());
            assert_eq!(response.message.tool_calls.len(), 1);
            assert_eq!(response.message.tool_calls[0].arguments["path"], "a");
        } else {
            assert!(result.unwrap_err().to_string().contains("unterminated"));
        }
    }
}
