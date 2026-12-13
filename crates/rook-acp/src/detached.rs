//! A daemon-owned turn has no editor capabilities, approvals or input channel.
//! The normal session log holds its answer. Persist only bounded status metadata.
use super::{AgentLoop, Delta, PreparedPrompt, Progress, Rook, Shared, project, protocol::Error, setup};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use tokio::sync::oneshot;

struct Active {
    report: Value,
    saved: Vec<u8>,
    team: Option<rook_core::agent::TeamMonitor>,
    stop: Option<oneshot::Sender<()>>,
}
#[derive(Default, Clone)]
pub(super) struct Runs(Arc<Mutex<HashMap<u128, Active>>>);
struct Lease(Runs, u128, #[allow(dead_code)] Box<dyn Send>);
impl Drop for Lease {
    fn drop(&mut self) {
        self.0.lock().remove(&self.1);
    }
}
fn key(id: u128) -> String {
    format!("detached-turn-v1/{id:032x}")
}
fn internal(e: impl std::fmt::Display) -> Error {
    Error::internal(e.to_string())
}

impl Active {
    // Only the last successfully committed bytes can authorize a replacement.
    fn persist(&mut self, rook: &Rook, id: u128) -> Result<(), Error> {
        let k = key(id);
        let raw = serde_json::to_vec(&self.report).map_err(internal)?;
        if raw.len() > 4096
            || !rook
                .store
                .kv_update_checked(&k, Some(&self.saved), &[(&k, &raw)], Some(id))
                .map_err(internal)?
        {
            return Err(Error::internal("detached receipt changed"));
        }
        self.saved = raw;
        Ok(())
    }
}

pub(super) async fn resume(
    host: &dyn super::Admission,
    rook: &Rook,
    settings: &super::Settings,
    p: &Value,
) -> Result<Value, Error> {
    let id = project::session(rook, p)?;
    let guard = host.reserve(id).await.map_err(Error::invalid_params)?;
    let pool = host.job_pool().ok_or_else(|| Error::invalid_params("shared host required"))?;
    let old = pool.1.report(rook, p)?;
    if old["run"] != p["run"] || old["canContinue"] != true {
        return Err(Error::invalid_params("detached turn cannot be continued"));
    }
    let mode = |v: &Value| {
        v.as_str()
            .and_then(super::protocol::mode_from_id)
            .ok_or_else(|| Error::invalid_params("missing recovery policy"))
    };
    let (stance, effort) = settings.choice(rook, id)?;
    let effective = stance.min(mode(&old["mode"])?).min(mode(&p["mode"])?);
    let project = setup::prepare(rook, Some(id), p)?.build(rook)?;
    let mut runtime = Shared::new(project, effective).await;
    if !runtime.rook.config.execution_environment.native_workspace {
        runtime.jobs = pool.acquire(&runtime.rook, id)?;
    }
    let req = PreparedPrompt {
        session: id,
        session_id: rook_store::format_session_id(id),
        text: rook_core::agent::CARRY_ON.into(),
        attachments: vec![],
    };
    pool.1.start(runtime, req, effort, guard, old["team"].as_str().map(str::to_owned), None)
}

impl Runs {
    fn lock(&self) -> std::sync::MutexGuard<'_, HashMap<u128, Active>> {
        self.0.lock().unwrap_or_else(|e| e.into_inner())
    }
    // List pages only need the lifecycle flag, never prompt contents or a
    // recursive scan of every delegated session.
    pub(super) fn badge(&self, rook: &Rook, id: u128) -> Option<&'static str> {
        if let Some(active) = self.lock().get(&id) {
            return match active.report["status"].as_str() {
                Some("running") => Some("running"),
                Some("stopping") => Some("stopping"),
                _ => None,
            };
        }
        let raw = rook.store.kv_get_limited(&key(id), 4096).ok()??;
        let saved: Value = serde_json::from_slice(&raw).ok()?;
        (saved["status"] == "running").then_some("check")
    }

    pub(super) fn report(&self, rook: &Rook, p: &Value) -> Result<Value, Error> {
        let id = project::session(rook, p)?;
        let mut runs = self.lock();
        let stop = p["action"] == "turn_stop";
        if let Some(active) = runs.get_mut(&id) {
            if stop {
                if active.report["run"] != p["run"] {
                    return Err(Error::invalid_params("stale run"));
                }
                if let Some(tx) = active.stop.take() {
                    active.report["status"] = json!("stopping");
                    if let Err(e) = active.persist(rook, id) {
                        active.report["status"] = json!("running");
                        active.stop = Some(tx);
                        return Err(e);
                    }
                    let _ = tx.send(());
                }
            }
            let mut report = active.report.clone();
            let live = active.team.clone();
            drop(runs);
            attach_board(rook, id, &mut report, live);
            return Ok(report);
        }
        if stop {
            return Err(Error::invalid_params("no active run"));
        }
        let Some(raw) = rook.store.kv_get_limited(&key(id), 4096).map_err(internal)? else {
            return Ok(json!({"kind":"detached","session":p["sessionId"],"status":"none"}));
        };
        drop(runs);
        let mut report: Value = serde_json::from_slice(&raw).map_err(internal)?;
        if report["status"] == "running" {
            report["status"] = json!("interrupted");
        }
        if report["status"] == "stopping" {
            report["status"] = json!("cancelled");
        }
        if report["status"] == "interrupted" && report["turn"].is_string() {
            let family = rook.execution(id).map_err(internal)?;
            if let Some(root) =
                family.iter().find(|row| report["session"] == row.session && report["turn"] == row.turn)
            {
                let unresolved = family
                    .iter()
                    .map(|row| {
                        row.unknown.len()
                            + row.background.len()
                            + usize::from(row.pending.is_some())
                            + usize::from(row.status == "running")
                    })
                    .sum::<usize>();
                report["completed"] = json!(root.completed_operations);
                report["unresolved"] = json!(unresolved);
                if let Some(out) = rook.completed_turn(id).map_err(internal)? {
                    report["status"] =
                        json!(if rook_core::agent::finished(&out.stopped) { "finished" } else { "stopped" });
                } else {
                    report["canContinue"] = json!(
                        report["role"].is_null()
                            && root.status == "interrupted"
                            && root.prompt.is_some()
                            && unresolved == 0
                    );
                }
            } else {
                report["superseded"] = json!(true);
            }
        }
        attach_board(rook, id, &mut report, None);
        Ok(report)
    }
    pub(super) fn start(
        &self,
        runtime: Shared,
        req: PreparedPrompt,
        effort: rook_llm::Effort,
        guard: Box<dyn Send>,
        team: Option<String>,
        direct_role: Option<String>,
    ) -> Result<Value, Error> {
        let id = req.session;
        let rook = &runtime.rook;
        project::session(rook, &json!({"sessionId":req.session_id}))?;
        let report = json!({"kind":"detached","team":team,"role":direct_role,"session":req.session_id,"status":"running","step":0,"tools":0,"mode":runtime.policy.stance().as_str(),
            "run":rook_store::format_session_id(rook_store::new_session_id())});
        let key = key(id);
        let mut runs = self.lock();
        if runs.contains_key(&id) || runs.len() >= rook.config.server.max_acp_sessions {
            return Err(Error::invalid_params("detached turn busy"));
        }
        let old = rook.store.kv_get_limited(&key, 4096).map_err(internal)?;
        let initial = serde_json::to_vec(&report).map_err(internal)?;
        if !rook
            .store
            .kv_update_checked(&key, old.as_deref(), &[(&key, &initial)], Some(id))
            .map_err(internal)?
        {
            return Err(Error::invalid_params("session changed"));
        }
        let (tx, rx) = oneshot::channel();
        runs.insert(
            id,
            Active {
                report: report.clone(),
                saved: initial,
                stop: Some(tx),
                team: team.as_ref().map(|_| Default::default()),
            },
        );
        drop(runs);
        let lease = Lease(self.clone(), id, guard);
        let registry = self.clone();
        tokio::spawn(async move {
            let status = tokio::select! {
                biased;
                _=rx=>"cancelled",
                result=registry.run(&runtime,req,effort)=>result,
            };
            {
                let mut runs = registry.lock();
                let active = runs
                    .get_mut(&id)
                    .expect("the active task lease keeps this session registered until shutdown");
                active.stop = None;
                active.report["status"] = json!(status);
                if active.persist(&runtime.rook, id).is_err() {
                    active.report["status"] = json!("error");
                }
            }
            runtime.shutdown().await;
            drop(lease);
        });
        Ok(report)
    }
    async fn run(&self, runtime: &Shared, req: PreparedPrompt, effort: rook_llm::Effort) -> &'static str {
        let rook = &runtime.rook;
        let id = req.session;
        let Ok(provider) = rook.provider_for_turn(id, None) else { return "error" };
        let mut agent = AgentLoop::new(rook, provider.into(), id);
        for value in setup::secrets(rook) {
            agent.hide_connection_secret(&value);
        }
        {
            let runs = self.lock();
            let active = &runs[&id];
            agent.team_tasks = active.team.is_some();
            agent.direct_role = active.report["role"].as_str().map(str::to_owned);
            agent.team_name = active.report["team"].as_str().map(str::to_owned);
            agent.team_monitor = active.team.clone();
        }
        agent.options.attachments = req.attachments;
        agent.policy = runtime.policy.clone();
        agent.effort = effort;
        let mcp = runtime.mcp.get_or_init(|| async { Arc::new(rook.connect_mcp().await) }).await;
        rook_core::agent::equip(&mut agent, runtime.servers.clone(), mcp, runtime.jobs.clone());
        let result = agent
            .run_with(&req.text, |progress| match progress {
                Progress::Turn { id: turn } => {
                    let mut runs = self.lock();
                    let active = runs
                        .get_mut(&id)
                        .expect("the active task lease keeps this session registered until shutdown");
                    active.report["turn"] = json!(turn);
                    if active.persist(rook, id).is_err() {
                        active.report["checkpointFailed"] = json!(true);
                    }
                }
                Progress::Step { at, .. } => {
                    let mut runs = self.lock();
                    let active = runs
                        .get_mut(&id)
                        .expect("the active task lease keeps this session registered until shutdown");
                    active.report["step"] = json!(at);
                    if active.persist(rook, id).is_err() {
                        active.report["checkpointFailed"] = json!(true);
                    }
                }
                Progress::Delta(Delta::ToolCall(call)) => {
                    let mut runs = self.lock();
                    let report = &mut runs
                        .get_mut(&id)
                        .expect("the active task lease keeps this session registered until shutdown")
                        .report;
                    report["tools"] = json!(report["tools"].as_u64().unwrap_or_default() + 1);
                    report["tool"] = json!(super::preview::prefix(&call.name, 128));
                }
                _ => {}
            })
            .await;
        match result {
            Ok(out) if rook_core::agent::finished(&out.stopped) => "finished",
            Ok(_) => "stopped",
            Err(_) => "error",
        }
    }
}

// Never persist a live claim in a turn receipt. After disconnect the board
// archive remains authoritative for all but the current membership leases.
fn attach_board(rook: &Rook, id: u128, report: &mut Value, monitor: Option<rook_core::agent::TeamMonitor>) {
    let Some(name) = report["team"].as_str().map(str::to_owned) else { return };
    let live = monitor.and_then(|m| m.snapshot());
    let active = live.is_some();
    if let Some(mut board) = live.or_else(|| rook.team_boards(id).ok()?.get(&name).cloned()) {
        board["name"] = json!(name);
        report["board"] = board;
        report["liveBoard"] = json!(active);
    }
}
