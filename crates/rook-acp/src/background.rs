//! Optional host ownership across short-lived ACP peers. Each session has a
//! separate registry. Only idle, unreferenced registries may be evicted.
use crate::{project, protocol::Error};
use rook_core::Rook;
use rook_tools::jobs::Jobs;
use serde_json::{Value, json};
use std::{
    collections::{BTreeSet, HashMap},
    sync::{Arc, Mutex},
    time::Instant,
};

struct Slot {
    last: Instant,
    jobs: Arc<Jobs>,
    recorded: u64,
}
impl Slot {
    fn finished(&self) -> u64 {
        self.jobs.started_count().saturating_sub(self.jobs.running_count() as u64)
    }
}
#[derive(Default)]
pub struct JobPool(Mutex<HashMap<u128, Slot>>, pub(super) super::detached::Runs);

impl JobPool {
    /// Polling the process registry is cheap. Only new exits need disk I/O.
    pub fn reap(&self, rook: &Rook) {
        let pending: Vec<_> = self
            .0
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .filter_map(|(&id, slot)| {
                let count = slot.finished();
                (count > slot.recorded).then(|| (id, count, slot.jobs.clone()))
            })
            .collect();
        for (id, count, jobs) in pending {
            if let Ok(true) = rook.reconcile_background_jobs(id, &jobs)
                && let Some(slot) = self.0.lock().unwrap_or_else(|e| e.into_inner()).get_mut(&id)
                && Arc::ptr_eq(&slot.jobs, &jobs)
            {
                slot.recorded = slot.recorded.max(count);
            }
        }
    }

    pub(super) fn acquire(&self, rook: &Rook, id: u128) -> Result<Arc<Jobs>, Error> {
        let mut pool = self.0.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(slot) = pool.get_mut(&id) {
            slot.last = Instant::now();
            return Ok(slot.jobs.clone());
        }
        let limit = rook.config.server.max_acp_sessions;
        if pool.len() >= limit {
            let oldest = pool
                .iter()
                .filter(|(_, slot)| {
                    Arc::strong_count(&slot.jobs) == 1
                        && !slot.jobs.is_running(None)
                        && slot.finished() == slot.recorded
                })
                .min_by_key(|(_, slot)| slot.last)
                .map(|(key, _)| *key);
            if let Some(old) = oldest {
                pool.remove(&old);
            } else {
                return Err(Error::invalid_params("background session capacity reached; stop an active job"));
            }
        }
        let sandbox = &rook.config.sandbox;
        let jobs = Arc::new(Jobs::retained(sandbox.max_background_jobs, sandbox.max_output_bytes));
        pool.insert(id, Slot { last: Instant::now(), jobs: jobs.clone(), recorded: 0 });
        Ok(jobs)
    }

    pub(super) fn report(&self, rook: &Rook, params: &Value) -> Result<Value, Error> {
        let session = project::session(rook, params)?;
        if rook.config.execution_environment.native_workspace {
            return Err(Error::invalid_params("SSH-native jobs require the profile monitor"));
        }
        let jobs = self.0.lock().unwrap_or_else(|e| e.into_inner()).get_mut(&session).map(|slot| {
            slot.last = Instant::now();
            slot.jobs.clone()
        });
        let Some(jobs) = jobs else {
            if params.get("stop").is_some() {
                return Err(Error::invalid_params("job owner unavailable"));
            }
            return Ok(json!({"jobs":[],"retained":false}));
        };
        let overview = jobs.overview(&BTreeSet::from([session]), 256);
        let mut stopped = None;
        if let Some(value) = params.get("stop") {
            let id = value.as_str().ok_or_else(|| Error::invalid_params("invalid job ID"))?;
            if !overview.jobs.iter().any(|j| j.id == id && j.exit_code.is_none()) || !jobs.stop(id) {
                return Err(Error::invalid_params("no running job in this session"));
            }
            stopped = Some(id);
        }
        let mut detail = Value::Null;
        if let Some(id) = params["output"].as_str()
            && overview.jobs.iter().any(|j| j.id == id)
            && let Some(job) = jobs.get(id)
        {
            let mut start = job.output.len().saturating_sub(16384);
            while !job.output.is_char_boundary(start) {
                start += 1;
            }
            detail = json!({"id":id,"command":job.command.chars().take(512).collect::<String>(),
                "output":&job.output[start..],"truncated":start>0 || jobs.output_truncated(id)==Some(true)});
        }
        let mut rows = json!(overview.jobs);
        for (i, meta) in overview.jobs.iter().enumerate() {
            rows[i]["label"] = json!(jobs.command_label(&meta.id));
        }
        Ok(json!({"jobs":rows,"omitted":overview.omitted,"detail":detail,"stopping":stopped,"retained":true}))
    }
}

/// A detached SSH supervisor owns its processes. Reopen only this session's
/// receipts, and avoid contacting the host for historical rows without output.
pub(super) async fn remote(rook: &Rook, params: &Value) -> Result<Value, Error> {
    use rook_core::environments::Request;
    let owner = project::session(rook, params)?;
    let internal = |e: rook_core::CoreError| Error::internal(e.to_string());
    let list =
        rook.environment_request(owner, Request::NativeInspect { id: None }).await.map_err(internal)?;
    let stop = params
        .get("stop")
        .map(|v| v.as_str().ok_or_else(|| Error::invalid_params("invalid job ID")))
        .transpose()?;
    let output = params["output"].as_str();
    let mut rows = Vec::new();
    let mut detail = Value::Null;
    let mut stopped = false;
    for entry in list["receipts"].as_array().into_iter().flatten() {
        if entry["background"] != true
            || !matches!(entry["status"].as_str(), Some("unknown" | "applied" | "undone" | "prepared"))
        {
            continue;
        }
        let Some(id) = entry["call"].as_str() else { continue };
        let suffix = id.get(id.len().saturating_sub(6)..).unwrap_or(id);
        let path = entry["path"].as_str().unwrap_or(".");
        let mut row = json!({
            "id":id,"session":params["sessionId"],"label":format!("SSH · {path} · {suffix}"),
            "exit_code":entry["exit_code"],"interrupted":entry["interrupted"],
            "timed_out":entry["timed_out"],"running":false
        });
        if entry["status"] == "unknown"
            || entry["status"] == "prepared"
            || Some(id) == stop
            || Some(id) == output
        {
            let req = if Some(id) == stop {
                stopped = true;
                Request::NativeStop { id: id.into() }
            } else {
                Request::NativeStatus { id: id.into() }
            };
            let result = rook.environment_request(owner, req).await.map_err(internal)?;
            let obs = &result["observation"];
            let e = &obs["execution"];
            row["running"] = json!(obs["status"] == "running" && obs["live"] == true);
            row["exit_code"] = e["code"].clone();
            row["interrupted"] = e["interrupted"].clone();
            row["timed_out"] = e["timed_out"].clone();
            row["elapsed"] = e["elapsed"].clone();
            row["output_bytes"] = e["output_bytes"].clone();
            if Some(id) == output {
                let stdout = e["stdout"].as_str().unwrap_or("");
                let stderr = e["stderr"].as_str().unwrap_or("");
                let text = if stderr.is_empty() {
                    stdout.to_owned()
                } else {
                    format!("{stdout}\n[stderr]\n{stderr}")
                };
                let mut end = text.len().min(16384);
                while !text.is_char_boundary(end) {
                    end -= 1;
                }
                detail =
                    json!({"id":id,"output":&text[..end],"truncated":e["truncated"]==true || end<text.len()});
            }
        }
        rows.push(row);
    }
    if stop.is_some() && !stopped {
        return Err(Error::invalid_params("no background command in this session"));
    }
    Ok(json!({"jobs":rows,"detail":detail,"retained":true}))
}
