//! A whole turn over a real socket, against a server that speaks the
//! OpenAI dialect and checks what it was sent.
//!
//! Every other loop test hands the agent a scripted provider, which skips the
//! wire entirely: a request the agent builds wrongly — a mis-shaped tool schema,
//! an unpaired tool_call_id, a role a server rejects — would pass all of them
//! and fail against the first real model.

use std::sync::{Arc, Mutex};

use rook_core::agent::AgentLoop;
use rook_core::{Config, Rook};
use rook_skills::{Environment, SkillIndex};
use rook_store::Store;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

/// The bodies the server was sent, in order.
type Seen = Arc<Mutex<Vec<serde_json::Value>>>;

/// Answers each request from `replies` in turn, recording what it was asked.
async fn serve(replies: Vec<serde_json::Value>) -> (String, Seen) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let seen: Seen = Default::default();
    let recorded = seen.clone();

    tokio::spawn(async move {
        // The replies are for the turn's requests. A model listing is not one
        // of them and takes none: the agent asks what window this endpoint
        // holds before summarising to fit a guess, and a fixture that spent a
        // scripted reply on that question would answer the next one wrongly.
        let mut replies = replies.into_iter();
        let mut reply = match replies.next() {
            Some(first) => first,
            None => return,
        };
        'connections: loop {
            let Ok((mut socket, _)) = listener.accept().await else { return };
            let mut raw = Vec::new();
            let mut scratch = [0u8; 16384];
            // Read until the body is complete, which for these requests is one
            // read — but a large tool schema can split across frames.
            loop {
                let Ok(n) = socket.read(&mut scratch).await else { return };
                if n == 0 {
                    break;
                }
                raw.extend_from_slice(&scratch[..n]);
                let text = String::from_utf8_lossy(&raw);
                if let Some((head, body)) = text.split_once("\r\n\r\n") {
                    let length: usize = head
                        .lines()
                        .find_map(|l| l.strip_prefix("content-length: "))
                        .or_else(|| head.lines().find_map(|l| l.strip_prefix("Content-Length: ")))
                        .and_then(|v| v.trim().parse().ok())
                        .unwrap_or(0);
                    if body.len() >= length {
                        // A model listing has no body and is not a turn asking
                        // anything: the agent asks what window this endpoint
                        // holds before it summarises to fit a guess, and a
                        // fixture that recorded that as a request would be
                        // counting the question rather than the work.
                        if head.starts_with("GET") {
                            let body = r#"{"object":"list","data":[]}"#;
                            let _ = socket
                                .write_all(
                                    format!(
                                        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                                        body.len()
                                    )
                                    .as_bytes(),
                                )
                                .await;
                            continue 'connections;
                        }
                        recorded.lock().unwrap().push(serde_json::from_str(body).unwrap());
                        break;
                    }
                }
            }
            // The loop streams, so the answer goes back as server-sent events —
            // the same shape a real provider uses.
            let _ = socket
                .write_all(b"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nConnection: close\r\n\r\n")
                .await;
            let _ = socket.write_all(format!("data: {reply}\n\ndata: [DONE]\n\n").as_bytes()).await;
            let _ = socket.flush().await;
            reply = match replies.next() {
                Some(next) => next,
                None => return,
            };
        }
    });
    (format!("http://{addr}/v1"), seen)
}

fn answer(content: &str) -> serde_json::Value {
    serde_json::json!({
        "id": "1",
        "choices": [{ "index": 0, "delta": { "role": "assistant", "content": content }, "finish_reason": "stop" }],
        "usage": { "prompt_tokens": 10, "completion_tokens": 5 }
    })
}

fn tool_call(name: &str, arguments: serde_json::Value) -> serde_json::Value {
    serde_json::json!({
        "id": "1",
        "choices": [{
            "index": 0,
            "delta": {
                "role": "assistant",
                "tool_calls": [{
                    "index": 0,
                    "id": "call_1",
                    "type": "function",
                    "function": { "name": name, "arguments": arguments.to_string() }
                }]
            },
            "finish_reason": "tool_calls"
        }],
        "usage": { "prompt_tokens": 10, "completion_tokens": 5 }
    })
}

struct Fixture {
    _home: tempfile::TempDir,
    workspace: tempfile::TempDir,
    rook: Rook,
}

fn fixture() -> Fixture {
    let home = tempfile::tempdir().unwrap();
    let workspace = tempfile::tempdir().unwrap();
    unsafe { std::env::set_var("ROOK_HOME", home.path()) };
    let store = Store::open(home.path().join("store")).unwrap();
    let mut config = Config::default();
    config.agent.lazy_tools = true;
    let (skills, _) = SkillIndex::discover(&[]);
    let rook = Rook::from_parts(
        store,
        config,
        Environment::bare("linux", "x86_64", "0.1.0"),
        skills,
        workspace.path().to_path_buf(),
    );
    Fixture { _home: home, workspace, rook }
}

fn provider(base: &str) -> Arc<dyn rook_llm::Provider> {
    let config = rook_llm::openai::Config::new(base.to_string(), None, 32_768);
    Arc::new(rook_llm::openai::OpenAiCompatible::new("test/model", "model", config).unwrap())
}

#[tokio::test]
async fn a_turn_with_a_tool_call_round_trips_over_http() {
    let f = fixture();
    std::fs::write(f.workspace.path().join("notes.txt"), "the answer is 42\n").unwrap();

    let (base, seen) = serve(vec![
        tool_call("read_file", serde_json::json!({"path": "notes.txt"})),
        answer("the answer is 42"),
    ])
    .await;

    let session = f.rook.start_session("http").unwrap();
    let outcome =
        AgentLoop::new(&f.rook, provider(&base), session).run("what is in notes.txt?").await.unwrap();

    assert_eq!(outcome.reply, "the answer is 42");
    assert_eq!(outcome.tools_called, ["read_file"]);

    let sent = seen.lock().unwrap();
    assert_eq!(sent.len(), 2, "one request to ask, one to report the result");

    // What the first request has to carry for any real server to accept it.
    let first = &sent[0];
    assert_eq!(first["model"], "model");
    assert_eq!(first["messages"][0]["role"], "system");
    assert_eq!(first["messages"].as_array().unwrap().last().unwrap()["role"], "user");
    let tools = first["tools"].as_array().unwrap();
    let read = tools.iter().find(|t| t["function"]["name"] == "read_file").unwrap();
    assert_eq!(read["type"], "function");
    assert!(read["function"]["parameters"]["properties"]["path"].is_object(), "{read}");

    // And what the second must carry so the server can pair the result up.
    let second = &sent[1];
    let messages = second["messages"].as_array().unwrap();
    let call = messages.iter().find(|m| m["role"] == "assistant" && !m["tool_calls"].is_null()).unwrap();
    assert_eq!(call["tool_calls"][0]["id"], "call_1");
    let result = messages.iter().find(|m| m["role"] == "tool").unwrap();
    assert_eq!(result["tool_call_id"], "call_1", "an unpaired id is what a real server rejects");
    assert!(result["content"].as_str().unwrap().contains("42"), "{result}");
}

#[tokio::test]
async fn a_plain_answer_needs_only_one_request() {
    let f = fixture();
    let (base, seen) = serve(vec![answer("nothing to do")]).await;

    let session = f.rook.start_session("http").unwrap();
    let outcome = AgentLoop::new(&f.rook, provider(&base), session).run("say hello").await.unwrap();

    assert_eq!(outcome.reply, "nothing to do");
    assert_eq!(seen.lock().unwrap().len(), 1);
    assert_eq!(outcome.input_tokens, 10, "usage is read back off the wire");
    assert_eq!(outcome.output_tokens, 5);
}

#[tokio::test]
async fn a_provider_that_answers_with_an_error_ends_the_turn_with_the_reason() {
    let f = fixture();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let (mut socket, _) = listener.accept().await.unwrap();
        // The whole request, not one read of it. A turn's request carries the
        // system prompt and every tool schema, which is many times a single
        // read — and closing a socket that still has data in its receive
        // buffer is an abortive close on Windows. The client then reads a
        // reset instead of the 404 this exists to send, and the test failed on
        // the state of a connection rather than on the answer. The same trap
        // `streaming.rs` records for the other direction.
        let mut raw = Vec::new();
        let mut scratch = [0u8; 8192];
        loop {
            let Ok(n) = socket.read(&mut scratch).await else { return };
            if n == 0 {
                break;
            }
            raw.extend_from_slice(&scratch[..n]);
            let text = String::from_utf8_lossy(&raw);
            let Some((head, sent)) = text.split_once("\r\n\r\n") else { continue };
            let length: usize = head
                .lines()
                .find_map(|l| l.strip_prefix("content-length: "))
                .or_else(|| head.lines().find_map(|l| l.strip_prefix("Content-Length: ")))
                .and_then(|v| v.trim().parse().ok())
                .unwrap_or(0);
            if sent.len() >= length {
                break;
            }
        }
        let body = r#"{"error":{"message":"model not found","type":"invalid_request_error"}}"#;
        let _ = socket
            .write_all(
                format!(
                    "HTTP/1.1 404 Not Found\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                )
                .as_bytes(),
            )
            .await;
        // Closed from this side rather than dropped, so the last bytes are
        // delivered before the socket goes.
        let _ = socket.shutdown().await;
    });

    let session = f.rook.start_session("http").unwrap();
    let err = AgentLoop::new(&f.rook, provider(&format!("http://{addr}/v1")), session)
        .run("anything")
        .await
        .unwrap_err()
        .to_string();

    assert!(err.contains("404"), "the status a real server sent must survive: {err}");
    assert!(err.contains("model not found"), "and so must its reason: {err}");
}

#[tokio::test]
async fn the_prompt_is_logged_before_the_provider_is_called() {
    let f = fixture();
    // Nothing is listening: the turn fails, and the prompt must still be in the
    // log, or a failed first turn loses what was asked.
    let session = f.rook.start_session("http").unwrap();
    let _ = AgentLoop::new(&f.rook, provider("http://127.0.0.1:1/v1"), session)
        .run("remember this question")
        .await;

    let events = f.rook.transcript(session, 0, 10, 200).unwrap();
    assert!(
        events.iter().any(|e| e.body.contains("remember this question")),
        "{:?}",
        events.iter().map(|e| &e.kind).collect::<Vec<_>>()
    );
}

#[tokio::test]
async fn a_session_killed_mid_tool_call_can_still_be_resumed() {
    let f = fixture();
    let session = f.rook.start_session("crashed").unwrap();
    f.rook.log(session, rook_store::EventKind::UserMessage, "prompt", "do it").unwrap();
    // What a process killed between logging a call and logging its result
    // leaves behind. Every provider refuses a request where an assistant asked
    // for a tool and nothing answered.
    f.rook.log(session, rook_store::EventKind::ToolCall, "read_file", r#"{"path":"a.txt"}"#).unwrap();

    let (base, seen) = serve(vec![answer("carrying on")]).await;
    let outcome = AgentLoop::new(&f.rook, provider(&base), session).run("and again").await.unwrap();

    assert_eq!(outcome.reply, "carrying on");

    let sent = seen.lock().unwrap();
    let messages = sent[0]["messages"].as_array().unwrap();
    let asked = messages.iter().position(|m| !m["tool_calls"].is_null()).unwrap();
    let answered = messages
        .iter()
        .position(|m| m["role"] == "tool" && m["tool_call_id"] == messages[asked]["tool_calls"][0]["id"]);

    assert!(
        answered.is_some_and(|i| i == asked + 1),
        "the call must be answered, and immediately: {:?}",
        sent[0]["messages"]
    );
    assert!(
        messages[answered.unwrap()]["content"].as_str().unwrap().contains("did not finish"),
        "and say what happened rather than leave a blank"
    );
}

#[tokio::test]
async fn several_unanswered_calls_are_each_answered_in_place() {
    let f = fixture();
    let session = f.rook.start_session("crashed twice").unwrap();
    for i in 0..2 {
        f.rook.log(session, rook_store::EventKind::ToolCall, "read_file", &format!("{{\"n\":{i}}}")).unwrap();
    }
    f.rook.log(session, rook_store::EventKind::UserMessage, "prompt", "carry on").unwrap();

    let (base, seen) = serve(vec![answer("fine")]).await;
    AgentLoop::new(&f.rook, provider(&base), session).run("again").await.unwrap();

    let sent = seen.lock().unwrap();
    let messages = sent[0]["messages"].as_array().unwrap();
    let calls = messages.iter().filter(|m| !m["tool_calls"].is_null()).count();
    let results = messages.iter().filter(|m| m["role"] == "tool").count();

    assert_eq!(calls, 2, "{:?}", sent[0]["messages"]);
    assert_eq!(results, 2, "one answer each, not one for the pair: {:?}", sent[0]["messages"]);
}

#[tokio::test]
async fn a_prompt_larger_than_the_window_is_refused_before_it_is_sent() {
    let f = fixture();
    let session = f.rook.start_session("huge").unwrap();
    let (base, seen) = serve(vec![answer("ok")]).await;

    // A pasted build log. Compaction summarises history and cannot make one
    // message smaller, so without this it goes out whole and comes back as a
    // provider error about a limit the user never saw.
    let huge = "error: something went wrong\n".repeat(20_000);
    let err = AgentLoop::new(&f.rook, provider(&base), session).run(&huge).await.unwrap_err();
    let said = err.to_string();

    assert_eq!(seen.lock().unwrap().len(), 0, "nothing should have been sent");
    assert!(
        matches!(err, rook_core::CoreError::Llm(rook_llm::LlmError::ContextOverflow {
        used, window: 32768
    }) if used > 32768),
        "{said}"
    );
    assert!(said.contains("32768"), "it reports the full model window: {said}");
    assert!(said.contains("read"), "and what to do instead: {said}");
}

#[tokio::test]
async fn a_turn_that_fits_is_not_touched_by_the_check() {
    let f = fixture();
    let session = f.rook.start_session("normal").unwrap();
    let (base, seen) = serve(vec![answer("fine")]).await;

    let outcome = AgentLoop::new(&f.rook, provider(&base), session)
        .run(&"a reasonable question ".repeat(200))
        .await
        .unwrap();

    assert_eq!(outcome.reply, "fine");
    assert_eq!(seen.lock().unwrap().len(), 1);
}

#[tokio::test]
async fn the_prompt_is_still_logged_when_it_is_refused_for_size() {
    let f = fixture();
    let session = f.rook.start_session("huge").unwrap();
    let (base, _) = serve(vec![]).await;

    let huge = "x".repeat(600_000);
    let _ = AgentLoop::new(&f.rook, provider(&base), session).run(&huge).await;

    let events = f.rook.transcript(session, 0, 10, 50).unwrap();
    assert!(!events.is_empty(), "a refused turn still asked something, and the log is the record");
}

/// A turn that runs for minutes across a dozen steps reported nothing about
/// what it was spending until it was over, when the number can no longer change
/// a decision.
#[tokio::test]
async fn a_turn_says_what_it_has_spent_after_every_reply() {
    let f = fixture();
    let session = f.rook.start_session("running total").unwrap();
    let (base, _seen) =
        serve(vec![tool_call("list_dir", serde_json::json!({ "path": "." })), answer("done")]).await;

    let mut totals = Vec::new();
    AgentLoop::new(&f.rook, provider(&base), session)
        .run_with("go", |progress| {
            if let rook_core::agent::Progress::Spent { input, output, .. } = progress {
                totals.push((input, output));
            }
        })
        .await
        .unwrap();

    assert_eq!(totals.len(), 2, "one after each reply, not one at the end: {totals:?}");
    assert!(totals[1].0 > totals[0].0, "and it is the running total, not the last step: {totals:?}");
}
