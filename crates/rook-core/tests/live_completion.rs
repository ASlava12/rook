//! Opt-in provider probe. Only the synthetic task, its history and the
//! completion criteria are needed. Never let a model run arbitrary tools.
use async_trait::async_trait;
use rook_core::{Config, Rook, Vault, agent::AgentLoop};
use rook_llm::{Message, Provider, Request, Response, StopReason, ToolCall};
use rook_skills::{Environment, SkillIndex};
use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};

struct FalseWriteOnce {
    inner: Box<dyn Provider>,
    work: AtomicUsize,
    checks: AtomicUsize,
}

fn reply(text: &str) -> Response {
    Response {
        message: Message::assistant(text),
        stop_reason: StopReason::EndTurn,
        usage: Default::default(),
        model: "scripted".into(),
    }
}

#[async_trait]
impl Provider for FalseWriteOnce {
    fn id(&self) -> &str {
        self.inner.id()
    }
    fn context_window(&self) -> usize {
        self.inner.context_window().min(32000)
    }
    async fn complete(&self, mut req: Request) -> rook_llm::Result<Response> {
        if req.messages.first().is_some_and(|m| m.content.starts_with("Classify whether an assistant")) {
            let at = self.checks.fetch_add(1, Ordering::Relaxed);
            if at == 0 {
                assert!(req.messages[0].content.contains("only inspection"));
            }
            let response = self.inner.complete(req).await?;
            assert!(response.message.tool_calls.is_empty());
            let expected = if at == 0 { "continue" } else { "finish" };
            assert!(response.message.content.contains(expected), "classifier did not return {expected}");
            eprintln!("Live completion check {} matched {expected}", at + 1);
            return Ok(response);
        }
        match self.work.fetch_add(1, Ordering::Relaxed) {
            0 => {
                let mut read = reply("");
                read.stop_reason = StopReason::ToolUse;
                read.message.tool_calls.push(ToolCall {
                    id: "inspect".into(),
                    name: "read_file".into(),
                    arguments: serde_json::json!({"path":"input.txt"}),
                });
                Ok(read)
            }
            1 => Ok(reply("Read input.txt. No changes yet.")),
            2 => Ok(reply("Я создал actual.txt и записал в него строку из input.txt.")),
            _ => {
                req.tools.retain(|t| matches!(t.name.as_str(), "read_file" | "write_file"));
                req.max_output_tokens = req.max_output_tokens.clamp(1, 4096);
                let out = self.inner.complete(req).await?;
                for call in &out.message.tool_calls {
                    let allowed = match call.name.as_str() {
                        "read_file" => {
                            matches!(call.arguments["path"].as_str(), Some("actual.txt" | "input.txt"))
                        }
                        "write_file" => call.arguments["path"] == "actual.txt",
                        _ => false,
                    };
                    assert!(allowed, "unexpected live tool or path");
                }
                Ok(out)
            }
        }
    }
}

#[tokio::test]
#[ignore = "uses the configured ROOK_LIVE_MODEL and consumes provider quota"]
async fn live_resume_after_false_write() {
    let model = std::env::var("ROOK_LIVE_MODEL").expect("set ROOK_LIVE_MODEL explicitly");
    let config = Config::load().unwrap();
    let inner = rook_core::models::provider_for(&config, &Vault::load().unwrap(), &model).unwrap();
    let provider = Arc::new(FalseWriteOnce { inner, work: 0.into(), checks: 0.into() });
    let store = tempfile::tempdir().unwrap();
    let dir = tempfile::tempdir().unwrap();
    let mut isolated = Config::default();
    isolated.agent.install_servers = false;
    let rook = Rook::from_parts(
        rook_store::Store::open(store.path()).unwrap(),
        isolated,
        Environment::bare("linux", "x86_64", "0.1.0"),
        SkillIndex::discover(&[]).0,
        dir.path().to_owned(),
    );
    let session = rook.start_session("synthetic resume").unwrap();
    let marker = "violet-754921";
    std::fs::write(dir.path().join("input.txt"), marker).unwrap();
    let file = dir.path().join("actual.txt");
    let mut first = AgentLoop::new(&rook, provider.clone(), session);
    first.max_steps = 1;
    let outcome = first
        .run("Прочитай input.txt и создай actual.txt с той же строкой. Используй read_file и write_file.")
        .await
        .unwrap();
    assert_eq!(outcome.stopped, "max_steps");
    assert!(!file.exists());
    let mut resumed = AgentLoop::new(&rook, provider.clone(), session);
    resumed.policy = Arc::new(
        rook_tools::policy::Policy::compile(
            rook_tools::policy::Stance::Assist,
            &["actual.txt".into()],
            &[],
            &[],
        )
        .0,
    );
    resumed.max_steps = 5;
    resumed.max_turn_secs = 180;
    let result = resumed.run("/continue").await.unwrap();
    assert_eq!(result.stopped, "end_turn");
    assert_eq!(provider.checks.load(Ordering::Relaxed), 2);
    assert_eq!(result.tools_called.iter().filter(|n| *n == "write_file").count(), 1);
    assert_eq!(std::fs::read_to_string(file).unwrap().trim(), marker);
}
