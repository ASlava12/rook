//! Effects require a confirmed generation, not merely parseable tool JSON.
use rook_core::agent::AgentLoop;
use rook_core::{Config, Rook};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

#[derive(Clone, Copy, Debug)]
enum Mode {
    InvisibleSummary,
    ToolStopOnly,
    TaggedAnswer,
    ChatCheck,
    ChatLength,
    BrokenOnce,
    BrokenLargeUsage,
    BrokenTwice,
    BrokenLength,
    BrokenWithTool,
    NativeWithBrokenEcho,
    BrokenBudget,
    BrokenUnknownUsage,
    UnconfirmedTool,
    PartialDoneAtEof,
    ConfirmedTool,
    ToolDoneAtEof,
    OutputLimitTool,
    FilteredPromptedTool,
    UnconfirmedText,
    UnconfirmedClassifier,
    UnconfirmedRepair,
    WrongBody,
    PromptedTool,
    ReasoningTool,
    UnconfirmedFinal,
}

async fn endpoint(mode: Mode) -> (String, Arc<AtomicUsize>) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let requests = Arc::new(AtomicUsize::new(0));
    let counted = requests.clone();
    tokio::spawn(async move {
        'connections: loop {
            let Ok(Ok((mut socket, _))) =
                tokio::time::timeout(std::time::Duration::from_secs(10), listener.accept()).await
            else {
                return;
            };
            let mut input = Vec::new();
            let mut scratch = [0_u8; 8192];
            let body = loop {
                let Ok(Ok(n)) =
                    tokio::time::timeout(std::time::Duration::from_secs(10), socket.read(&mut scratch)).await
                else {
                    return;
                };
                if n == 0 {
                    return;
                }
                assert!(input.len() + n <= 1024 * 1024);
                input.extend_from_slice(&scratch[..n]);
                let Some(boundary) = input.windows(4).position(|bytes| bytes == b"\r\n\r\n") else {
                    continue;
                };
                let headers = String::from_utf8_lossy(&input[..boundary]);
                if headers.starts_with("GET") {
                    let data = r#"{"data":[]}"#;
                    socket.write_all(format!("HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{data}", data.len()).as_bytes()).await.unwrap();
                    continue 'connections;
                }
                let size: usize = headers
                    .lines()
                    .find_map(|line| {
                        line.to_ascii_lowercase().strip_prefix("content-length: ").map(str::to_string)
                    })
                    .unwrap()
                    .parse()
                    .unwrap();
                if input.len() >= boundary + 4 + size {
                    break serde_json::from_slice::<serde_json::Value>(
                        &input[boundary + 4..boundary + 4 + size],
                    )
                    .unwrap();
                }
            };
            let index = counted.fetch_add(1, Ordering::SeqCst);
            assert!(index < 4, "an unconfirmed response must not start another model request");
            let streaming = body["stream"].as_bool().unwrap_or(false);
            if index > 1 && matches!(mode, Mode::ChatCheck | Mode::ChatLength) {
                assert!(!streaming, "only the existing completion classifier may follow the confirmation");
            }
            if index == 1 && matches!(mode, Mode::ChatCheck | Mode::ChatLength) {
                let prompt =
                    body["messages"].as_array().unwrap().last().unwrap()["content"].as_str().unwrap();
                assert!(prompt.contains("Is the user's task complete?"));
                assert!(!body["messages"].to_string().contains("private"));
                assert!(body["tools"].as_array().is_none_or(Vec::is_empty));
                assert_eq!(body["max_tokens"], if matches!(mode, Mode::ChatLength) { 2048 } else { 1024 });
            }
            let (mime, data) = if index == 0 && matches!(mode, Mode::TaggedAnswer) {
                assert!(streaming);
                ("text/event-stream", concat!(
                    "data: {\"choices\":[{\"delta\":{\"reasoning_content\":\"separate\",\"content\":\"[thi\"}}]}\n\n",
                    "data: {\"choices\":[{\"delta\":{\"content\":\"nking]\\r\\nprivate\\n[/think\"}}]}\n\n",
                    "data: {\"choices\":[{\"delta\":{\"content\":\"ing]\\n\\nReview complete.\"},\"finish_reason\":\"stop\"}]}\n\n",
                    "data: [DONE]\n\n"
                ).to_string())
            } else if (index == 0
                && matches!(
                    mode,
                    Mode::ChatCheck
                        | Mode::ChatLength
                        | Mode::BrokenOnce
                        | Mode::BrokenLargeUsage
                        | Mode::BrokenLength
                        | Mode::BrokenWithTool
                        | Mode::NativeWithBrokenEcho
                        | Mode::BrokenBudget
                        | Mode::BrokenUnknownUsage
                ))
                || matches!(mode, Mode::BrokenTwice)
            {
                assert!(streaming);
                let mut chunk = serde_json::json!({"choices":[{"delta":{"reasoning_content":"separate","content":"[thinking]\nprivate"},"finish_reason":"stop"}],"usage":{"prompt_tokens":11,"completion_tokens":7}});
                if matches!(mode, Mode::BrokenLargeUsage) {
                    chunk["usage"] = serde_json::json!({"prompt_tokens":421609,"completion_tokens":453,
                        "prompt_tokens_details":{"cached_tokens":416000}});
                }
                if matches!(mode, Mode::BrokenLength | Mode::ChatLength) {
                    chunk["choices"][0]["finish_reason"] = "length".into();
                }
                if matches!(mode, Mode::BrokenWithTool) {
                    chunk["choices"][0]["delta"]["tool_calls"] = serde_json::json!([{"index":0,"id":"bad","type":"function","function":{"name":"write_file","arguments":r#"{"path":"must-not-exist.txt","content":"bad"}"#}}]);
                }
                if matches!(mode, Mode::NativeWithBrokenEcho) {
                    chunk["choices"][0]["finish_reason"] = "tool_calls".into();
                    chunk["choices"][0]["delta"]["tool_calls"] = serde_json::json!([{"index":0,"id":"native","type":"function","function":{"name":"write_file","arguments":r#"{"path":"must-not-exist.txt","content":"controlled effect"}"#}}]);
                }
                if matches!(mode, Mode::BrokenUnknownUsage) {
                    chunk["usage"] = serde_json::Value::Null;
                }
                ("text/event-stream", format!("data: {chunk}\n\ndata: [DONE]\n\n"))
            } else if index == 0 {
                let mut choice = serde_json::json!({"index":0,"delta":{"content":"Partial assistant text."}});
                if matches!(mode, Mode::UnconfirmedFinal) {
                    choice["delta"]["content"] = serde_json::json!("");
                }
                if matches!(
                    mode,
                    Mode::UnconfirmedTool
                        | Mode::PartialDoneAtEof
                        | Mode::ConfirmedTool
                        | Mode::ToolDoneAtEof
                        | Mode::OutputLimitTool
                        | Mode::UnconfirmedFinal
                ) {
                    choice["delta"]["tool_calls"] = serde_json::json!([{
                    "index":0,"id":"unconfirmed-call","type":"function","function":{
                        "name":"write_file","arguments":"{\"path\":\"must-not-exist.txt\",\"content\":\"controlled effect\"}"}}]);
                }
                if matches!(mode, Mode::PromptedTool | Mode::ReasoningTool | Mode::FilteredPromptedTool) {
                    let call = serde_json::json!({"name":"write_file","arguments":{"path":"must-not-exist.txt","content":"controlled effect"}}).to_string();
                    if matches!(mode, Mode::PromptedTool | Mode::FilteredPromptedTool) {
                        choice["delta"]["content"] = serde_json::json!(call);
                    } else {
                        choice["delta"]["content"] = serde_json::Value::Null;
                        choice["delta"]["reasoning_content"] = serde_json::json!(call);
                    }
                }
                if matches!(mode, Mode::OutputLimitTool) {
                    choice["finish_reason"] = "length".into();
                } else if matches!(mode, Mode::FilteredPromptedTool) {
                    choice["finish_reason"] = "content_filter".into();
                }
                if matches!(
                    mode,
                    Mode::ConfirmedTool
                        | Mode::UnconfirmedFinal
                        | Mode::UnconfirmedClassifier
                        | Mode::UnconfirmedRepair
                ) {
                    choice["finish_reason"] =
                        serde_json::json!(if matches!(mode, Mode::ConfirmedTool | Mode::UnconfirmedFinal) {
                            "tool_calls"
                        } else {
                            "stop"
                        });
                }
                if matches!(mode, Mode::ToolStopOnly) {
                    choice["finish_reason"] = "tool_calls".into();
                }
                if matches!(mode, Mode::InvisibleSummary) {
                    choice["delta"]["content"] = "\u{200b}\u{feff}".into();
                    choice["finish_reason"] = "stop".into();
                }
                let chunk = serde_json::json!({"model":"fixture","choices":[choice],"usage":{"prompt_tokens":11,"completion_tokens":7}});
                // Keep the tool arguments identical across the confirmation
                // cases. Only the terminal evidence changes.
                if matches!(mode, Mode::WrongBody) {
                    ("application/json", chunk.to_string())
                } else {
                    let suffix = match mode {
                        Mode::ToolDoneAtEof => "data: [DONE]",
                        Mode::PartialDoneAtEof => "data: [DONE",
                        _ => "",
                    };
                    ("text/event-stream", format!("data: {chunk}\n\n{suffix}"))
                }
            } else if streaming {
                let mut chunk = serde_json::json!({"model":"fixture","choices":[{"index":0,"delta":{"content":"done"},"finish_reason":"stop"}],"usage":{"prompt_tokens":1,"completion_tokens":1}});
                if matches!(mode, Mode::OutputLimitTool) {
                    chunk["choices"][0]["finish_reason"] = "length".into();
                    chunk["choices"][0]["delta"] = serde_json::json!({"reasoning_content":concat!(
                        "<tool_call><function=write_file>",
                        "<parameter=path>must-not-exist.txt</parameter>",
                        "<parameter=content>controlled effect</parameter>",
                        "</function></tool_call>"
                    )});
                }
                let suffix = if matches!(mode, Mode::UnconfirmedFinal) {
                    chunk["choices"][0].as_object_mut().unwrap().remove("finish_reason");
                    ""
                } else {
                    "data: [DONE]\n\n"
                };
                ("text/event-stream", format!("data: {chunk}\n\n{suffix}"))
            } else {
                let repair = body["messages"][0]["content"]
                    .as_str()
                    .unwrap_or("")
                    .starts_with("Repair only the JSON representation");
                let confirmed = !matches!(
                    (mode, repair),
                    (Mode::UnconfirmedClassifier, false) | (Mode::UnconfirmedRepair, true)
                );
                let reply = serde_json::json!({"model":"fixture","choices":[{"message":{"role":"assistant","content":if repair { "{\"ok\":true}" } else { "{\"action\":\"finish\"}" }},"finish_reason":confirmed.then_some("stop")}],"usage":{"prompt_tokens":1,"completion_tokens":1}});
                ("application/json", reply.to_string())
            };
            socket.write_all(format!("HTTP/1.1 200 OK\r\nContent-Type: {mime}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{data}", data.len()).as_bytes()).await.unwrap();
            socket.shutdown().await.unwrap();
        }
    });
    (format!("http://{address}/v1"), requests)
}

fn engine(home: &std::path::Path, workspace: &std::path::Path) -> Rook {
    let mut config = Config::default();
    config.agent.install_servers = false;
    config.agent.plan_first = false;
    config.agent.one_script = false;
    config.agent.max_steps = 3;
    config.sandbox.stance = rook_tools::policy::Stance::Free;
    Rook::from_parts(
        rook_store::Store::open(home.join("store")).unwrap(),
        config,
        rook_skills::Environment::bare(std::env::consts::OS, std::env::consts::ARCH, "0.1"),
        Default::default(),
        workspace.to_path_buf(),
    )
}

#[tokio::test]
async fn tagged_stream_writes_only_the_answer_to_the_requested_artifact() {
    let home = tempfile::tempdir().unwrap();
    let workspace = tempfile::tempdir().unwrap();
    let rook = engine(home.path(), workspace.path());
    let session = rook.start_session("review").unwrap();
    let (url, _) = endpoint(Mode::TaggedAnswer).await;
    let provider = rook_llm::openai::OpenAiCompatible::new(
        "fixture",
        "fixture",
        rook_llm::openai::Config::new(url, None, 32768),
    )
    .unwrap();
    let mut agent = AgentLoop::new(&rook, Arc::new(provider), session);
    agent.options.output = Some("review341.txt".into());
    let outcome = agent.run("Review").await.unwrap();
    assert_eq!(outcome.reply, "Review complete.");
    assert_eq!(std::fs::read_to_string(workspace.path().join("review341.txt")).unwrap(), outcome.reply);
}

#[tokio::test]
async fn complete_tool_arguments_without_terminal_evidence_cannot_write_a_file() {
    unconfirmed_tool_call(Mode::UnconfirmedTool).await;
}

#[tokio::test]
async fn a_truncated_done_sentinel_cannot_confirm_a_file_write() {
    unconfirmed_tool_call(Mode::PartialDoneAtEof).await;
}

async fn unconfirmed_tool_call(mode: Mode) {
    let home = tempfile::tempdir().unwrap();
    let workspace = tempfile::tempdir().unwrap();
    let rook = engine(home.path(), workspace.path());
    let session = rook.start_session("unconfirmed generation").unwrap();
    let (url, requests) = endpoint(mode).await;
    let provider = rook_llm::openai::OpenAiCompatible::new(
        "fixture",
        "fixture",
        rook_llm::openai::Config::new(url, None, 32768),
    )
    .unwrap();
    let result =
        AgentLoop::new(&rook, Arc::new(provider), session).run("Write the controlled fixture file.").await;
    assert!(
        !workspace.path().join("must-not-exist.txt").exists(),
        "unconfirmed generation executed write_file; result={result:?}"
    );
    assert!(result.is_err(), "EOF is not a successful model decision: {result:?}");
    assert_eq!(
        requests.load(Ordering::SeqCst),
        1,
        "do not classify or retry an incomplete generation inside this turn"
    );
    let metadata = rook.store.get_session(session).unwrap().unwrap();
    assert_eq!(
        (metadata.tokens_in, metadata.tokens_out),
        (11, 7),
        "observed usage survives refusal before effects"
    );
    let history = rook.transcript(session, 0, 100, 4096).unwrap();
    let route: serde_json::Value =
        serde_json::from_str(&history.iter().find(|e| e.label == "rook:model-route:v1").unwrap().body)
            .unwrap();
    assert_eq!(route["complete"], false);
    assert_eq!(route["usage_reported"], true);
    let attempt: serde_json::Value = serde_json::from_str(
        &history.iter().rev().find(|e| e.label == "rook:model-attempt:v1").unwrap().body,
    )
    .unwrap();
    assert_eq!(attempt["state"], "incomplete");
    assert_eq!(attempt["completion_confirmed"], false);
}

#[tokio::test]
async fn an_unconfirmed_signed_assistant_envelope_cannot_survive_for_replay() {
    struct SignedIncomplete;
    #[async_trait::async_trait]
    impl rook_llm::Provider for SignedIncomplete {
        fn id(&self) -> &str {
            "signed-incomplete"
        }
        fn context_window(&self) -> usize {
            32768
        }
        async fn complete(&self, _: rook_llm::Request) -> rook_llm::Result<rook_llm::Response> {
            panic!("an incomplete stream must not request classification")
        }
        async fn stream(&self, _: rook_llm::Request) -> rook_llm::Result<rook_llm::ResponseStream> {
            use rook_llm::{Delta, StopReason, ToolCall};
            Ok(Box::pin(futures_util::stream::iter(vec![
                Ok(Delta::Text("Retained partial text.".into())),
                Ok(Delta::Reasoning("Retained partial reasoning.".into())),
                Ok(Delta::ReasoningDone(
                    serde_json::json!({"type":"thinking", "thinking":"partial", "signature":"INCOMPLETE_SIGNATURE"}),
                )),
                Ok(Delta::ToolCall(ToolCall {
                    id: "pending-call".into(),
                    name: "write_file".into(),
                    arguments: serde_json::json!({"path":"must-not-exist.txt","content":"controlled effect"}),
                })),
                Ok(Delta::ResponseMetadata { usage_reported: true, completion_confirmed: false }),
                Ok(Delta::Done {
                    stop_reason: StopReason::ToolUse,
                    usage: rook_llm::Usage { input_tokens: 11, output_tokens: 7, ..Default::default() },
                    model: "signed".into(),
                }),
            ])))
        }
    }
    let home = tempfile::tempdir().unwrap();
    let workspace = tempfile::tempdir().unwrap();
    let rook = engine(home.path(), workspace.path());
    let session = rook.start_session("incomplete provider envelope").unwrap();
    let result = AgentLoop::new(&rook, Arc::new(SignedIncomplete), session).run("Write the fixture.").await;
    assert!(result.is_err());
    assert!(!workspace.path().join("must-not-exist.txt").exists());
    let history = rook.transcript(session, 0, 100, 4096).unwrap();
    assert!(!history.iter().any(|e| e.label == "rook:assistant-state:v1" || e.label == "rook:call-state:v1"));
    assert!(!history.iter().any(|e| e.body.contains("INCOMPLETE_SIGNATURE")));
    assert!(history.iter().any(|e| e.body == "Retained partial text."));
    assert!(history.iter().any(|e| e.body == "Retained partial reasoning."));
    let metadata = rook.store.get_session(session).unwrap().unwrap();
    assert_eq!((metadata.tokens_in, metadata.tokens_out), (11, 7));
}

#[tokio::test]
async fn an_explicit_finish_reason_still_admits_the_file_write_without_done_sentinel() {
    confirmed_tool_call(Mode::ConfirmedTool).await;
    confirmed_tool_call(Mode::NativeWithBrokenEcho).await;
}

#[tokio::test]
async fn a_done_sentinel_at_clean_eof_confirms_the_buffered_file_write() {
    confirmed_tool_call(Mode::ToolDoneAtEof).await;
}

#[tokio::test]
async fn terminal_limits_and_refusals_do_not_admit_calls_from_native_or_prompted_output() {
    for (mode, max_steps, expected_requests) in
        [(Mode::OutputLimitTool, 3, 2), (Mode::OutputLimitTool, 1, 1), (Mode::FilteredPromptedTool, 3, 1)]
    {
        let home = tempfile::tempdir().unwrap();
        let workspace = tempfile::tempdir().unwrap();
        let mut rook = engine(home.path(), workspace.path());
        rook.config.agent.max_steps = max_steps;
        let session = rook.start_session("terminal tool admission").unwrap();
        let (url, requests) = endpoint(mode).await;
        let provider = rook_llm::openai::OpenAiCompatible::new(
            "fixture",
            "fixture",
            rook_llm::openai::Config::new(url, None, 32768),
        )
        .unwrap();
        let mut displayed_calls = 0;
        let outcome = AgentLoop::new(&rook, Arc::new(provider), session)
            .run_with("Write the controlled fixture file.", |event| {
                if matches!(event, rook_core::agent::Progress::Delta(rook_llm::Delta::ToolCall(_))) {
                    displayed_calls += 1;
                }
            })
            .await
            .unwrap();
        assert!(outcome.tools_called.is_empty(), "{:?}", outcome.tools_called);
        assert_eq!(displayed_calls, 0);
        assert!(!workspace.path().join("must-not-exist.txt").exists());
        assert_eq!(requests.load(Ordering::SeqCst), expected_requests);
        assert!(outcome.output_tokens >= 7);
        assert_eq!(
            outcome.stopped,
            if matches!(mode, Mode::FilteredPromptedTool) { "refusal" } else { "max_tokens" }
        );
        if expected_requests == 2 {
            assert!(outcome.open_questions.iter().any(|note| note.contains("after emitting reasoning")));
        }
        let history = rook.transcript(session, 0, 100, 4096).unwrap();
        assert!(!history.iter().any(|e| e.kind == "tool-call" || e.label == "rook:call-state:v1"));
    }
}

async fn confirmed_tool_call(mode: Mode) {
    let home = tempfile::tempdir().unwrap();
    let workspace = tempfile::tempdir().unwrap();
    let rook = engine(home.path(), workspace.path());
    let session = rook.start_session("confirmed generation").unwrap();
    let (url, _) = endpoint(mode).await;
    let provider = rook_llm::openai::OpenAiCompatible::new(
        "fixture",
        "fixture",
        rook_llm::openai::Config::new(url, None, 32768),
    )
    .unwrap();
    let result = AgentLoop::new(&rook, Arc::new(provider), session)
        .run("Write the controlled fixture file.")
        .await
        .unwrap();
    assert_eq!(std::fs::read(workspace.path().join("must-not-exist.txt")).unwrap(), b"controlled effect");
    assert_eq!(result.tools_called, ["write_file"]);
}

#[tokio::test]
async fn unconfirmed_text_is_retained_but_cannot_complete_the_task() {
    let home = tempfile::tempdir().unwrap();
    let workspace = tempfile::tempdir().unwrap();
    let rook = engine(home.path(), workspace.path());
    let session = rook.start_session("partial text").unwrap();
    let (url, requests) = endpoint(Mode::UnconfirmedText).await;
    let provider = rook_llm::openai::OpenAiCompatible::new(
        "fixture",
        "fixture",
        rook_llm::openai::Config::new(url, None, 32768),
    )
    .unwrap();
    let result =
        AgentLoop::new(&rook, Arc::new(provider), session).run("Answer the controlled question.").await;
    assert!(result.is_err(), "unconfirmed text cannot become a successful end_turn: {result:?}");
    assert_eq!(requests.load(Ordering::SeqCst), 1);
    let events = rook.store.events(session, 0, 100).unwrap();
    assert!(events.iter().any(|event| event.record.kind == rook_store::EventKind::AssistantMessage
        && rook.store.get(&event.record.body).unwrap() == b"Partial assistant text."));
}

#[tokio::test]
async fn unconfirmed_compaction_text_cannot_become_a_trusted_summary() {
    for (mode, expected_failure) in [
        (Mode::UnconfirmedText, Some("without confirmed completion")),
        (Mode::UnconfirmedClassifier, None),
        (Mode::InvisibleSummary, Some("empty summary")),
        (Mode::ConfirmedTool, Some("tried to call a tool")),
        (Mode::ToolStopOnly, Some("tool_use")),
        (Mode::OutputLimitTool, Some("max_tokens")),
        (Mode::FilteredPromptedTool, Some("refusal")),
    ] {
        let home = tempfile::tempdir().unwrap();
        let workspace = tempfile::tempdir().unwrap();
        let rook = engine(home.path(), workspace.path());
        let session = rook.start_session("unconfirmed compaction").unwrap();
        for index in 0..16 {
            rook.log(
                session,
                rook_store::EventKind::UserMessage,
                "",
                &format!("Saved source {index}: unfinished trusted goal. ").repeat(160),
            )
            .unwrap();
        }
        let (url, requests) = endpoint(mode).await;
        let provider = rook_llm::openai::OpenAiCompatible::new(
            "fixture",
            "fixture",
            rook_llm::openai::Config::new(url, None, 32768),
        )
        .unwrap();
        AgentLoop::new(&rook, Arc::new(provider), session).compact_now().await;
        assert_eq!(requests.load(Ordering::SeqCst), 1);
        let history = rook.transcript(session, 0, 100, 4096).unwrap();
        let compact: serde_json::Value = serde_json::from_str(
            &history.iter().find(|e| e.kind == "compaction").expect("real compaction must be reached").body,
        )
        .unwrap();
        assert_eq!(compact["summarized"], expected_failure.is_none());
        if let Some(reason) = expected_failure {
            assert!(compact["summary"].as_str().unwrap().contains(reason), "{compact}");
        } else {
            assert_eq!(compact["summary"], "Partial assistant text.");
        }
        let metadata = rook.store.get_session(session).unwrap().unwrap();
        assert_eq!((metadata.tokens_in, metadata.tokens_out), (11, 7));
    }
}

#[tokio::test]
async fn an_unconfirmed_limit_triggered_final_answer_cannot_replace_an_output_file() {
    let home = tempfile::tempdir().unwrap();
    let workspace = tempfile::tempdir().unwrap();
    std::fs::write(workspace.path().join("final.txt"), b"original artifact").unwrap();
    let mut rook = engine(home.path(), workspace.path());
    rook.config.agent.max_steps = 1;
    let session = rook.start_session("unconfirmed forced final answer").unwrap();
    let (url, requests) = endpoint(Mode::UnconfirmedFinal).await;
    let provider = rook_llm::openai::OpenAiCompatible::new(
        "fixture",
        "fixture",
        rook_llm::openai::Config::new(url, None, 32768),
    )
    .unwrap();
    let mut agent = AgentLoop::new(&rook, Arc::new(provider), session);
    agent.options.output = Some("final.txt".into());
    let result = agent.run("Write the fixture then report.").await;
    assert_eq!(
        requests.load(Ordering::SeqCst),
        2,
        "confirmed tool response and incomplete final answer must both arrive"
    );
    assert!(workspace.path().join("must-not-exist.txt").exists(), "the earlier confirmed write is retained");
    assert_eq!(
        std::fs::read(workspace.path().join("final.txt")).unwrap(),
        b"original artifact",
        "an unconfirmed final answer replaced the explicit output"
    );
    assert!(result.is_err());
    let metadata = rook.store.get_session(session).unwrap().unwrap();
    assert_eq!((metadata.tokens_in, metadata.tokens_out), (12, 8));
}

#[tokio::test]
async fn a_non_sse_success_body_is_not_a_confirmed_stream() {
    let home = tempfile::tempdir().unwrap();
    let workspace = tempfile::tempdir().unwrap();
    let rook = engine(home.path(), workspace.path());
    let session = rook.start_session("wrong stream body").unwrap();
    let (url, requests) = endpoint(Mode::WrongBody).await;
    let provider = rook_llm::openai::OpenAiCompatible::new(
        "fixture",
        "fixture",
        rook_llm::openai::Config::new(url, None, 32768),
    )
    .unwrap();
    let result =
        AgentLoop::new(&rook, Arc::new(provider), session).run("Answer the controlled question.").await;
    assert!(result.is_err(), "HTTP 200 without a recognized terminal frame is not success: {result:?}");
    assert_eq!(requests.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn a_parseable_unconfirmed_classifier_cannot_finish_the_task() {
    let home = tempfile::tempdir().unwrap();
    let workspace = tempfile::tempdir().unwrap();
    let rook = engine(home.path(), workspace.path());
    let session = rook.start_session("unconfirmed classifier").unwrap();
    let (url, requests) = endpoint(Mode::UnconfirmedClassifier).await;
    let provider = rook_llm::openai::OpenAiCompatible::new(
        "fixture",
        "fixture",
        rook_llm::openai::Config::new(url, None, 32768),
    )
    .unwrap();
    let result = AgentLoop::new(&rook, Arc::new(provider), session)
        .run("Answer the controlled question.")
        .await
        .unwrap();
    assert_eq!(result.stopped, "completion_unchecked", "parseable finish JSON is not terminal confirmation");
    assert_eq!(result.reply, "Partial assistant text.");
    assert_eq!(
        requests.load(Ordering::SeqCst),
        2,
        "only retry classification later, never rerun working turn here"
    );
}

#[tokio::test]
async fn a_parseable_unconfirmed_output_repair_cannot_replace_an_artifact() {
    let home = tempfile::tempdir().unwrap();
    let workspace = tempfile::tempdir().unwrap();
    std::fs::write(workspace.path().join("result.json"), b"original artifact").unwrap();
    let rook = engine(home.path(), workspace.path());
    let session = rook.start_session("unconfirmed output repair").unwrap();
    let (url, requests) = endpoint(Mode::UnconfirmedRepair).await;
    let provider = rook_llm::openai::OpenAiCompatible::new(
        "fixture",
        "fixture",
        rook_llm::openai::Config::new(url, None, 32768),
    )
    .unwrap();
    let mut agent = AgentLoop::new(&rook, Arc::new(provider), session);
    agent.options.output = Some("result.json".into());
    agent.options.output_schema =
        Some(serde_json::json!({"type":"object","required":["ok"],"properties":{"ok":{"type":"boolean"}}}));
    agent.options.schema_retries = 1;
    let result = agent.run("Return the controlled JSON result.").await;
    assert_eq!(
        std::fs::read(workspace.path().join("result.json")).unwrap(),
        b"original artifact",
        "unconfirmed repair changed the requested output"
    );
    assert!(result.is_err());
    assert_eq!(
        requests.load(Ordering::SeqCst),
        3,
        "the unconfirmed repair actually reached the native endpoint"
    );
}

#[tokio::test]
async fn unconfirmed_textual_or_reasoning_calls_are_never_promoted_to_effects() {
    for mode in [Mode::PromptedTool, Mode::ReasoningTool] {
        let home = tempfile::tempdir().unwrap();
        let workspace = tempfile::tempdir().unwrap();
        let rook = engine(home.path(), workspace.path());
        let session = rook.start_session("unconfirmed prompted call").unwrap();
        let (url, requests) = endpoint(mode).await;
        let provider = rook_llm::openai::OpenAiCompatible::new(
            "fixture",
            "fixture",
            rook_llm::openai::Config::new(url, None, 32768),
        )
        .unwrap();
        let result = AgentLoop::new(&rook, Arc::new(provider), session)
            .run("Write the controlled fixture file.")
            .await;
        assert!(!workspace.path().join("must-not-exist.txt").exists());
        assert!(result.is_err());
        assert_eq!(requests.load(Ordering::SeqCst), 1);
    }
}

async fn broken(mode: Mode, success: bool, count: usize) {
    let home = tempfile::tempdir().unwrap();
    let workspace = tempfile::tempdir().unwrap();
    let rook = engine(home.path(), workspace.path());
    let session = rook.start_session("review").unwrap();
    let artifact = workspace.path().join("review.txt");
    let sentinel = "pre-existing review";
    std::fs::write(&artifact, sentinel).unwrap();
    let (url, requests) = endpoint(mode).await;
    let provider = rook_llm::openai::OpenAiCompatible::new(
        "fixture",
        "fixture",
        rook_llm::openai::Config::new(url, None, 500_000),
    )
    .unwrap();
    let mut agent = AgentLoop::new(&rook, Arc::new(provider), session);
    agent.options.output = Some("review.txt".into());
    if matches!(mode, Mode::BrokenBudget) {
        agent.max_turn_tokens = 18;
    }
    if success {
        let outcome = agent.run("Review").await.unwrap();
        assert_eq!(outcome.reply, "done");
        assert_eq!(outcome.steps, 2);
        if matches!(mode, Mode::BrokenLargeUsage) {
            assert_eq!(outcome.cached_tokens, 416_000);
            assert!(outcome.input_tokens >= 421_610 && outcome.output_tokens >= 454);
        }
        assert!(outcome.input_tokens >= 12 && outcome.output_tokens >= 8);
        assert_eq!(std::fs::read_to_string(&artifact).unwrap(), outcome.reply);
    } else {
        let error = agent.run("Review").await.unwrap_err().to_string();
        assert!(error.contains("unterminated"), "unexpected error for {mode:?}: {error}");
        assert!(!error.contains("private") && !error.contains("must-not-exist"));
        let detail = match mode {
            Mode::BrokenLength => "stop=max_tokens",
            Mode::BrokenWithTool => "tool_calls=true",
            Mode::BrokenUnknownUsage => "usage=unavailable",
            Mode::BrokenTwice => "input=11, output=7, attempt=2",
            Mode::BrokenBudget => "input=11, output=7, attempt=1",
            _ => panic!("unexpected failure case {mode:?}"),
        };
        assert!(error.contains(detail), "{error}");
        assert_eq!(std::fs::read_to_string(&artifact).unwrap(), sentinel);
        assert_eq!(requests.load(Ordering::SeqCst), count);
    }
    assert!(!workspace.path().join("must-not-exist.txt").exists());
}

#[tokio::test]
async fn retry_only_a_clean_tool_free_stop_with_accounted_usage() {
    broken(Mode::BrokenOnce, true, 2).await;
    broken(Mode::BrokenLargeUsage, true, 2).await;
    broken(Mode::BrokenTwice, false, 2).await;
    for mode in [Mode::BrokenLength, Mode::BrokenWithTool, Mode::BrokenBudget, Mode::BrokenUnknownUsage] {
        broken(mode, false, 1).await;
    }
}

#[tokio::test]
async fn chat_rechecks_once_without_tools_and_only_raises_a_confirmed_length_limit() {
    for mode in [Mode::ChatCheck, Mode::ChatLength, Mode::ConfirmedTool] {
        let home = tempfile::tempdir().unwrap();
        let workspace = tempfile::tempdir().unwrap();
        let mut rook = engine(home.path(), workspace.path());
        rook.config.agent.max_output_tokens = 1024;
        rook.config.agent.auto_max_output_tokens = true;
        rook.config.agent.auto_max_steps = true;
        if matches!(mode, Mode::ConfirmedTool) {
            rook.config.agent.max_steps = 1;
        }
        let session = rook.start_session("chat").unwrap();
        let (url, requests) = endpoint(mode).await;
        let provider = rook_llm::openai::OpenAiCompatible::new(
            "fixture",
            "fixture",
            rook_llm::openai::Config::new(url, None, 500_000),
        )
        .unwrap();
        let result = AgentLoop::new(&rook, Arc::new(provider), session)
            .run("Write the controlled fixture file.")
            .await
            .unwrap();
        assert_eq!(result.reply, "done");
        assert_eq!(result.steps, 2);
        assert!((2..=3).contains(&requests.load(Ordering::SeqCst)), "{mode:?}");
        assert_eq!(workspace.path().join("must-not-exist.txt").exists(), matches!(mode, Mode::ConfirmedTool));
    }
}
