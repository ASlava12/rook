//! Actual child execution with an intentionally delayed display reader.
#![cfg(test)]

use super::*;
use async_trait::async_trait;
use rook_llm::{LlmError, Message, Request, Response, StopReason, ToolCall, Usage};
use std::sync::{Arc, Mutex};

struct Batch {
    first: Mutex<bool>,
    fragments: usize,
}

struct Observations {
    store: Arc<rook_store::Store>,
    workspace: std::path::PathBuf,
    counts: Mutex<(usize, usize, usize, usize)>,
}

impl super::super::observe::Observer for Observations {
    fn observe(&self, event: super::super::observe::Event<'_>) {
        use super::super::observe::Event;
        let mut counts = self.counts.lock().unwrap();
        match event {
            Event::ChildStarted { .. } => counts.0 += 1,
            Event::ChildEnded { result, .. } => {
                assert!(matches!(result, Some(Ok(_))));
                counts.3 += 1;
            }
            Event::Progress { session, workspace, progress } => {
                assert_eq!(workspace, self.workspace);
                match progress {
                    Progress::Delta(Delta::ToolCall(_)) => counts.1 += 1,
                    Progress::ToolDone { failed, result_seq, .. } => {
                        assert!(!failed);
                        let seq = result_seq.unwrap();
                        assert_eq!(
                            self.store.events(session, seq, 1).unwrap()[0].record.kind,
                            EventKind::ToolResult,
                            "the exact result is saved before observation"
                        );
                        counts.2 += 1;
                    }
                    _ => {}
                }
            }
            _ => {}
        }
    }
}

#[async_trait]
impl Provider for Batch {
    fn id(&self) -> &str {
        "audit/delegation"
    }
    fn context_window(&self) -> usize {
        200_000
    }
    fn supports_streaming(&self) -> bool {
        true
    }
    async fn complete(&self, request: Request) -> rook_llm::Result<Response> {
        if request
            .messages
            .first()
            .is_some_and(|m| m.content.starts_with("Classify whether an assistant's proposed last reply"))
        {
            return Ok(Response {
                message: Message::assistant(r#"{"action":"finish"}"#),
                stop_reason: StopReason::EndTurn,
                usage: Usage::default(),
                model: "audit".into(),
            });
        }
        Err(LlmError::Other("the audit uses streaming".into()))
    }
    async fn stream(&self, _request: Request) -> rook_llm::Result<rook_llm::ResponseStream> {
        let first = std::mem::replace(&mut *self.first.lock().unwrap(), false);
        let mut deltas = Vec::new();
        if first {
            let text = "a".repeat(1024);
            for part in text.as_bytes().chunks(1024 / self.fragments) {
                deltas.push(Ok(Delta::Text(std::str::from_utf8(part).unwrap().into())));
            }
            for index in 0..256 {
                deltas.push(Ok(Delta::ToolCall(ToolCall {
                    id: format!("read-{index}"),
                    name: "read_file".into(),
                    arguments: serde_json::json!({"path":if index == 255 { "last.txt" } else { "notes.txt" }}),
                })));
            }
        } else {
            deltas.push(Ok(Delta::Text("child report".into())));
        }
        deltas.push(Ok(Delta::Done {
            stop_reason: if first { StopReason::ToolUse } else { StopReason::EndTurn },
            usage: Usage::default(),
            model: "audit".into(),
        }));
        Ok(Box::pin(futures_util::stream::iter(deltas)))
    }
}

#[tokio::test]
async fn a_delayed_display_reader_keeps_exact_child_operations_without_fragment_journals() {
    let mut measurements = Vec::new();
    for fragments in [1, 1024] {
        let directory = tempfile::tempdir().unwrap();
        let workspace = directory.path().join("workspace");
        std::fs::create_dir(&workspace).unwrap();
        std::fs::write(workspace.join("notes.txt"), "actual file content\n").unwrap();
        std::fs::write(workspace.join("last.txt"), "actual file content\n").unwrap();
        let mut config = crate::Config::default();
        config.agent.tool_cycle_guard = false;
        let rook = Rook::from_parts(
            rook_store::Store::open(directory.path().join("store")).unwrap(),
            config,
            rook_skills::Environment::bare("linux", "x86_64", "audit"),
            rook_skills::SkillIndex::default(),
            workspace,
        );
        let parent = rook.start_session("parent").unwrap();
        // A full conversation snapshot per display update would carry this text.
        let history = "previous parent conversation ".repeat(1024);
        rook.log(parent, EventKind::UserMessage, "old prompt", &history).unwrap();
        let provider = Arc::new(Batch { first: Mutex::new(true), fragments });
        let observations = Arc::new(Observations {
            store: rook.store.clone(),
            workspace: rook.workspace.clone(),
            counts: Mutex::new((0, 0, 0, 0)),
        });
        let mut agent = AgentLoop::new(&rook, provider, parent);
        agent.observer = Some(observations.clone());
        let _membership = agent.mailboxes.join(parent, None, "audit").unwrap();
        let crew = agent.crew(0);
        let (doing, mut steps) =
            super::super::delegation_progress::channel(rook.config.agent.delegation_progress_entries);
        let bounds = Bounds {
            role: None,
            isolated: false,
            handoff: None,
            steps: Some(3),
            by: None,
            tokens: 0,
            provider: None,
            effort: None,
            recipe: None,
            executor: None,
            result_schema: None,
            equipment: None,
        };
        crate::execution::RECEIPT_WRITE_MEASUREMENT.with(|measurement| measurement.set((0, 0, 0)));
        let (child, outcome) = crew
            .run_subtask("read notes and report", None, bounds, doing, 0, Default::default())
            .await
            .unwrap();
        assert_eq!(outcome.reply, "child report");
        assert_eq!(outcome.tools_called.len(), 256);
        assert_eq!(
            *observations.counts.lock().unwrap(),
            (1, 256, 256, 1),
            "coalescing display hints must not coalesce critical observer events"
        );
        let queued = steps.high_water();
        assert_eq!(queued, 1, "256 actual calls coalesce into one child's latest display hint");
        let mut delivered = 0;
        while let Ok((at, doing)) = steps.try_recv() {
            assert_eq!(at, 0);
            assert!(doing.contains("last.txt"), "the latest admitted call must be displayed: {doing}");
            delivered += 1;
        }
        assert_eq!(delivered, queued);
        let child = rook_store::parse_session_id(&child).unwrap();
        let events = rook.store.events(child, 0, 2048).unwrap();
        assert_eq!(events.iter().filter(|e| e.record.kind == EventKind::ToolCall).count(), 256);
        assert_eq!(events.iter().filter(|e| e.record.kind == EventKind::ToolResult).count(), 256);
        let execution = crate::execution::current(&rook, child).unwrap().unwrap();
        assert_eq!(execution.completed_operations, 256);
        assert!(execution.pending.is_none());
        let receipt_writes =
            crate::execution::RECEIPT_WRITE_MEASUREMENT.with(|measurement| measurement.get());
        assert!(
            receipt_writes.0 >= 512,
            "each actual call has beginning and completion writes: {receipt_writes:?}"
        );
        assert!(
            receipt_writes.2 < 8192,
            "a compact receipt must not contain the 28 KiB parent history: {receipt_writes:?}"
        );
        let mut logical_bytes = 0;
        for event in &events {
            let body = rook.store.get(&event.record.body).unwrap();
            assert!(!String::from_utf8_lossy(&body).contains("previous parent conversation"));
            logical_bytes += body.len();
        }
        eprintln!(
            "delegation audit: fragments={fragments}, queued={queued}, records={}, logical_bytes={logical_bytes}, receipt_writes={receipt_writes:?}",
            events.len()
        );
        measurements.push((events.len(), logical_bytes, receipt_writes.0));
    }
    assert_eq!(
        measurements[0].0, measurements[1].0,
        "stream fragments must not multiply durable conversation records"
    );
    // Physical receipts include variable elapsed times, rather than identical bytes.
    assert_eq!(
        measurements[0].2, measurements[1].2,
        "text fragments must not multiply actual execution companion writes"
    );
    assert!(
        measurements[0].1.abs_diff(measurements[1].1) < 1024,
        "fragmenting the same text must not add copied conversation snapshots: {measurements:?}"
    );
}

struct WaitingChild {
    calls: Arc<std::sync::atomic::AtomicUsize>,
}
#[async_trait]
impl Provider for WaitingChild {
    fn id(&self) -> &str {
        "owned-child-wait"
    }
    fn context_window(&self) -> usize {
        200_000
    }
    fn supports_streaming(&self) -> bool {
        true
    }
    async fn complete(&self, request: Request) -> rook_llm::Result<Response> {
        assert!(request.messages.first().unwrap().content.starts_with("Classify whether"));
        Ok(Response {
            message: Message::assistant(r#"{"action":"finish"}"#),
            stop_reason: StopReason::EndTurn,
            usage: Usage::default(),
            model: "owned-child-wait".into(),
        })
    }
    async fn stream(&self, _: Request) -> rook_llm::Result<rook_llm::ResponseStream> {
        if self.calls.fetch_add(1, std::sync::atomic::Ordering::Relaxed) == 0 {
            return Err(LlmError::Status { status: 503, body: "owned refusal".into(), retry_after: None });
        }
        Ok(Box::pin(futures_util::stream::iter([
            Ok(Delta::Text("child report".into())),
            Ok(Delta::Done {
                stop_reason: StopReason::EndTurn,
                usage: Usage::default(),
                model: "owned-child-wait".into(),
            }),
        ])))
    }
}

#[tokio::test]
async fn an_actual_child_retry_reaches_the_bounded_parent_display_without_a_runtime_observer() {
    let directory = tempfile::tempdir().unwrap();
    let workspace = directory.path().join("workspace");
    std::fs::create_dir(&workspace).unwrap();
    let rook = Rook::from_parts(
        rook_store::Store::open(directory.path().join("store")).unwrap(),
        Default::default(),
        rook_skills::Environment::bare("test", "test", "test"),
        Default::default(),
        workspace,
    );
    let parent = rook.start_session("parent").unwrap();
    let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let provider = Arc::new(rook_llm::retry::Retrying::new(Box::new(WaitingChild { calls: calls.clone() })));
    let agent = AgentLoop::new(&rook, provider, parent);
    assert!(agent.observer.is_none(), "this is the local frontend path");
    let _membership = agent.mailboxes.join(parent, None, "audit").unwrap();
    let crew = agent.crew(0);
    let (doing, mut steps) = super::super::delegation_progress::channel(1);
    let bounds = Bounds {
        role: None,
        isolated: false,
        handoff: None,
        steps: Some(3),
        by: None,
        tokens: 0,
        provider: None,
        effort: None,
        recipe: None,
        executor: None,
        result_schema: None,
        equipment: None,
    };
    let running = crew.run_subtask("report without tools", None, bounds, doing, 0, Default::default());
    let display = async {
        let (at, status) =
            tokio::time::timeout(std::time::Duration::from_secs(30), steps.recv()).await.unwrap().unwrap();
        assert_eq!(at, 0);
        assert!(
            status.contains("provider retry") && status.contains("HTTP 503") && status.contains("attempt 2"),
            "{status}"
        );
    };
    let (result, ()) = tokio::join!(running, display);
    assert_eq!(result.unwrap().1.reply, "child report");
    assert_eq!(calls.load(std::sync::atomic::Ordering::Relaxed), 2);
}

struct MockRole {
    stop: std::sync::mpsc::Sender<()>,
    handle: std::thread::JoinHandle<Vec<serde_json::Value>>,
}
fn role_endpoint(answer: &'static str) -> (String, MockRole) {
    use std::io::{BufRead, Read, Write};
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}/v1", listener.local_addr().unwrap());
    listener.set_nonblocking(true).unwrap();
    let (stop, rx) = std::sync::mpsc::channel();
    let worker = std::thread::spawn(move || {
        let mut requests = Vec::new();
        while let Err(std::sync::mpsc::TryRecvError::Empty) = rx.try_recv() {
            let Ok((mut socket, _)) = listener.accept() else {
                std::thread::sleep(std::time::Duration::from_millis(5));
                continue;
            };
            socket.set_nonblocking(false).unwrap();
            socket.set_read_timeout(Some(std::time::Duration::from_secs(30))).unwrap();
            let mut reader = std::io::BufReader::new(&mut socket);
            let mut size = 0;
            loop {
                let mut line = String::new();
                assert!(reader.read_line(&mut line).unwrap() > 0);
                if line.trim().is_empty() {
                    break;
                }
                if let Some(value) = line.to_ascii_lowercase().strip_prefix("content-length:") {
                    size = value.trim().parse::<usize>().unwrap();
                }
            }
            let mut bytes = vec![0; size];
            reader.read_exact(&mut bytes).unwrap();
            let request: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
            let answer = if request["messages"].to_string().contains("Classify whether an assistant") {
                r#"{"action":"finish"}"#
            } else {
                answer
            };
            let (mime, body) = if request["stream"] == true {
                let reply = serde_json::json!({"model":answer,"choices":[{"index":0,"delta":{"role":"assistant","content":answer},"finish_reason":"stop"}]});
                ("text/event-stream", format!("data: {reply}\n\ndata: [DONE]\n\n"))
            } else {
                ("application/json",serde_json::json!({"model":answer,"choices":[{"message":{"role":"assistant","content":answer},"finish_reason":"stop"}]}).to_string())
            };
            write!(socket,"HTTP/1.1 200 OK\r\nContent-Type: {mime}\r\nConnection: close\r\nContent-Length: {}\r\n\r\n{body}",body.len()).unwrap();
            requests.push(request);
        }
        requests
    });
    (url, MockRole { stop, handle: worker })
}

#[tokio::test]
async fn named_specialists_pin_each_request_before_spawn() {
    use serde_json::json;
    let (a, first) = role_endpoint("analysis-done");
    let (b, second) = role_endpoint("review-done");
    let config: crate::Config = toml::from_str(&format!(
        r#"
[agent.team_roles.researcher]
model="left"
tools=["read_file","search"]
max_steps=4
max_tokens=30000
[agent.team_roles.reviewer]
model="right"
tools=["list_dir"]
max_steps=5
max_tokens=40000
[models.left]
api="openai"
model="research-local"
url="{a}"
proxy="direct"
[models.right]
api="openai"
model="review-local"
url="{b}"
proxy="direct"
"#
    ))
    .unwrap();
    let dir = tempfile::tempdir().unwrap();
    let rook = Rook::from_parts(
        rook_store::Store::open(dir.path().join("store")).unwrap(),
        config,
        rook_skills::Environment::bare("linux", "x86_64", "test"),
        rook_skills::SkillIndex::default(),
        dir.path().to_owned(),
    );
    let parent = rook.start_session("parent").unwrap();
    let mut agent = AgentLoop::new(&rook, Arc::new(Batch { first: Mutex::new(false), fragments: 1 }), parent);
    agent.team_tasks = true;
    agent.team_name = Some("release".into());
    agent.allow_everything_not_denied();
    let catalog = agent.tool_specs();
    let schema = &catalog.iter().find(|t| t.name == DELEGATE).unwrap().parameters["properties"];
    assert_eq!(schema["tasks"]["items"]["required"], json!(["role", "task"]));
    assert_eq!(schema["tasks"]["items"]["properties"]["role"]["enum"], json!(["researcher", "reviewer"]));
    for field in ["context", "care", "model", "executor"] {
        assert!(schema.get(field).is_none());
    }
    agent.mailboxes.open_board(&rook, parent, "release").unwrap();
    let _membership = agent.mailboxes.join(parent, None, "coordinate").unwrap();
    let crew = agent.crew(0);
    let (mut nursery, _steps) = Nursery::new(2, 32);
    let mut outcome = TurnOutcome {
        steps: 0,
        stopped: "end_turn".into(),
        reply: String::new(),
        input_tokens: 0,
        output_tokens: 0,
        cached_tokens: 0,
        tools_called: vec![],
        skills_loaded: vec![],
        skills_written: vec![],
        facts_learned: vec![],
        facts_forgotten: vec![],
        files_changed: vec![],
        delegated: vec![],
        compactions: 0,
        decisions: vec![],
        open_questions: vec![],
    };
    let args = json!({"tasks":[{"role":"researcher","task":"find ALPHA_ONLY","tools":["read_file","write_file"]},{"role":"reviewer","task":"verify BETA_ONLY"}]});
    for (key, value) in [
        ("model", json!("right")),
        ("context", json!("recent")),
        ("tasks", json!([{"role":"researcher","task":"abc"},{"role":"unknown","task":"def"}])),
    ] {
        let mut bad = args.clone();
        bad[key] = value;
        assert!(agent.delegate(&bad, &mut outcome, &mut |_| {}, &crew, &mut nursery).await.is_err());
        assert_eq!(agent.spawned.load(std::sync::atomic::Ordering::Relaxed), 0);
    }
    let report = agent.delegate(&args, &mut outcome, &mut |_| {}, &crew, &mut nursery).await.unwrap();
    assert!(report.contains("analysis-done") && report.contains("review-done"), "{report}");
    assert_eq!(outcome.delegated.len(), 2);
    let mut background = args.clone();
    background["wait"] = false.into();
    agent.delegate(&background, &mut outcome, &mut |_| {}, &crew, &mut nursery).await.unwrap();
    let background = agent.subagents(&json!({"wait_secs":15}), &mut outcome, &mut nursery).await;
    assert!(background.contains("analysis-done") && background.contains("review-done"), "{background}");
    assert_eq!(outcome.delegated.len(), 4);
    for (worker, model, task, other, allowed) in [
        (first, "research-local", "ALPHA_ONLY", "BETA_ONLY", "read_file"),
        (second, "review-local", "BETA_ONLY", "ALPHA_ONLY", "list_dir"),
    ] {
        worker.stop.send(()).unwrap();
        let requests = worker.handle.join().unwrap();
        let mut calls = 0;
        for req in requests {
            assert_eq!(req["model"], model);
            let text = req["messages"].to_string();
            assert!(!text.contains(other));
            if text.contains("Classify whether an assistant") {
                continue;
            }
            assert!(text.contains(task));
            calls += 1;
            let tools = req["tools"]
                .as_array()
                .unwrap()
                .iter()
                .map(|t| t["function"]["name"].as_str().unwrap())
                .collect::<Vec<_>>();
            assert_eq!(tools, [allowed]);
        }
        assert_eq!(calls, 2);
    }
    let board = agent.team_task(&json!({"action":"list"})).unwrap();
    for role in ["reviewer", "researcher"] {
        assert_eq!(board["roster"][role]["status"], "finished", "{board} {report} {background}");
    }
}

#[test]
fn specialist_budget_never_widens_shared_or_background_allowances() {
    let profile = crate::config::TeamRole {
        model: "example".into(),
        max_steps: 4,
        max_tokens: 6000,
        tools: Default::default(),
        worktree: true,
    };
    for (steps, tokens, want_steps, want_tokens) in [(2, 700, 2, 700), (20, 0, 4, 6000), (21, 8000, 4, 6000)]
    {
        let (eq, s, t) = specialist_limits(&profile, None, steps, tokens);
        assert_eq!((s, t), (want_steps, want_tokens));
        assert!(!eq.allows("write_file"));
    }
    let mut config = crate::Config::default();
    config.models.insert("example".into(), Default::default());
    config.agent.team_roles.insert("dev".into(), profile);
    let mut args = serde_json::json!({"tasks":[{"task":"write","role":"dev"}]});
    let roles = roles_for(&args, true).unwrap();
    let tasks = requested_tasks(&args).unwrap();
    assert!(validate_specialists(&config, &tasks, &roles, &args).is_err());
    args["isolation"] = "worktree".into();
    validate_specialists(&config, &tasks, &roles, &args).unwrap();
}
