//! The selection is recomputed under the session reservation on both calls.
//! Remote mutations keep the ordinary per-receipt journal and conflict checks.
use super::*;
use rook_core::environments::Request;
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;

#[derive(serde::Serialize, serde::Deserialize)]
struct Pending {
    seq: u64,
    next: u64,
    branch: bool,
    calls: Vec<String>,
}

fn key(owner: u128) -> String {
    format!("ssh-rewind/v1/{}", rook_store::format_session_id(owner))
}

fn pending(rook: &Rook, owner: u128, next: u64) -> Result<Option<Pending>, Error> {
    let Some(bytes) = rook.store.kv_get_limited(&key(owner), 4096).map_err(internal)? else {
        return Ok(None);
    };
    let saved: Pending = serde_json::from_slice(&bytes).map_err(internal)?;
    if saved.calls.is_empty()
        || saved.calls.len() > 32
        || saved.calls.iter().any(|id| rook_store::parse_session_id(id).is_none())
    {
        return Err(Error::internal("invalid SSH recovery record"));
    }
    Ok((saved.next == next).then_some(saved))
}

fn next_seq(rook: &Rook, owner: u128) -> Result<u64, Error> {
    Ok(rook
        .store
        .get_session_limited(owner, 65536)
        .map_err(internal)?
        .ok_or_else(|| Error::invalid_params("missing session"))?
        .next_seq)
}

fn receipt<'a>(ledger: &'a Value, id: &str) -> Result<&'a Value, Error> {
    ledger["receipts"]
        .as_array()
        .and_then(|rows| rows.iter().find(|r| r["call"] == id))
        .ok_or_else(|| Error::invalid_params("Missing SSH recovery receipt. Check /diff."))
}

pub(super) fn status(rook: &Rook, owner: u128, ledger: &Value) -> Result<Value, Error> {
    let Some(saved) = pending(rook, owner, next_seq(rook, owner)?)? else { return Ok(Value::Null) };
    let mut confirmed = 0;
    let mut unknown = 0;
    for id in &saved.calls {
        match receipt(ledger, id)?["status"].as_str() {
            Some("undone") => confirmed += 1,
            Some("applied") => {}
            _ => unknown += 1,
        }
    }
    Ok(
        json!({"parent":rook_store::format_session_id(owner),"seq":saved.seq,"branch":saved.branch,"total":saved.calls.len(),"confirmed":confirmed,"unknown":unknown}),
    )
}

// A closed SSH stream can lose the last acknowledgement. Only reconcile
// receipts in the recorded batch. Never dispatch an original command.
async fn reconcile(rook: &Rook, owner: u128, ledger: &mut Value, saved: &Pending) -> Result<usize, Error> {
    let mut confirmed = 0;
    for id in &saved.calls {
        let row = receipt(ledger, id)?;
        if row["status"] == "undone" {
            confirmed += 1;
            continue;
        }
        let data = rook
            .environment_request(owner, Request::NativePreview { id: id.clone() })
            .await
            .map_err(internal)?;
        match data["observation"]["status"].as_str() {
            Some("undone") => confirmed += 1,
            Some("applied") => {}
            _ => return Err(Error::invalid_params("Unconfirmed SSH operation. Check /jobs and /diff.")),
        }
        let entry = ledger["receipts"]
            .as_array_mut()
            .and_then(|rows| rows.iter_mut().find(|r| r["call"] == *id))
            .ok_or_else(|| Error::internal("missing SSH receipt"))?;
        *entry = data["receipt"].clone();
    }
    Ok(confirmed)
}

fn selected(ledger: &Value, boundary: u64) -> Result<BTreeMap<u64, &Value>, Error> {
    let mut rows = BTreeMap::new();
    for row in ledger["receipts"].as_array().ok_or_else(|| Error::internal("missing SSH ledger"))? {
        match row["status"].as_str() {
            Some("undone" | "failed") => continue,
            Some("applied") => {}
            _ => return Err(Error::invalid_params("Unconfirmed SSH operation. Check /jobs and /diff.")),
        }
        let seq = row["call_seq"]
            .as_u64()
            .ok_or_else(|| Error::invalid_params("SSH receipt predates history tracking. Use /diff."))?;
        if seq >= boundary && rows.insert(seq, row).is_some() {
            return Err(Error::invalid_params("Ambiguous SSH history. Use /diff."));
        }
    }
    Ok(rows)
}

pub(super) async fn run(rook: &Rook, owner: u128, p: &Value) -> Result<Value, Error> {
    let seq = prompt(rook, owner, p)?;
    let branch = p["branch"].as_bool().ok_or_else(|| Error::invalid_params("missing branch choice"))?;
    let mut ledger =
        rook.environment_request(owner, Request::NativeInspect { id: None }).await.map_err(internal)?;
    let parent = rook_store::format_session_id(owner);
    let next = next_seq(rook, owner)?;
    let previous = pending(rook, owner, next)?.filter(|s| s.seq == seq && s.branch == branch);
    let confirmed =
        if let Some(saved) = &previous { reconcile(rook, owner, &mut ledger, saved).await? } else { 0 };
    let rows = selected(&ledger, seq)?;
    if let Some(saved) = &previous
        && (rows.len() + confirmed != saved.calls.len()
            || rows.values().any(|r| !saved.calls.iter().any(|id| r["call"] == *id)))
    {
        return Err(Error::invalid_params("SSH history changed. Reopen /events."));
    }
    let token = format!(
        "{:x}",
        Sha256::digest(
            serde_json::to_vec(&(&parent, next, seq, branch, &ledger, &previous)).map_err(internal)?
        )
    );
    let apply = p["action"] == "native_rewind";
    if apply && (p["token"] != token || (rows.is_empty() && confirmed == 0)) {
        return Err(Error::invalid_params("SSH history changed. Reopen /events."));
    }
    let mut plan = Vec::new();
    let mut paths = BTreeMap::new();
    let mut tree = false;
    let mut blocked = false;
    for (&position, &row) in rows.iter().rev() {
        let event = rook.store.events_bounded(owner, position, 1, 16384).map_err(internal)?;
        if !event.first().is_some_and(|e| {
            e.seq == position
                && e.record.kind == rook_store::EventKind::ToolCall
                && e.record.label == "ssh_workspace"
        }) {
            return Err(Error::invalid_params("SSH operation does not match history. Use /diff."));
        }
        let id = row["call"].as_str().ok_or_else(|| Error::internal("invalid SSH receipt"))?.to_owned();
        let data = rook.environment_request(owner, Request::NativePreview { id }).await.map_err(internal)?;
        let obs = &data["observation"];
        if data["receipt"] != *row || obs["status"] != "applied" {
            return Err(Error::invalid_params("SSH operation changed. Refresh /diff."));
        }
        // A later snapshot can cover a whole tree. Check dependent snapshots
        // again after undoing their successors, never against stale content.
        let path = row["path"].as_str().ok_or_else(|| Error::internal("missing SSH path"))?;
        let state = if tree || (row["kind"] == "run" && !plan.is_empty()) {
            "dependent"
        } else if let Some(before) = paths.get(path) {
            if before == &row["after_sha256"] { "dependent" } else { "conflict" }
        } else if obs["matches_after"] == true {
            "ready"
        } else {
            "conflict"
        };
        blocked |= state == "conflict";
        tree |= row["kind"] == "run";
        paths.insert(path, row["before_sha256"].clone());
        let preview = obs["preview"].as_str().filter(|s| s.len() <= 32768);
        plan.push(json!({"seq":position,"call":row["call"],"path":path,"operation":row["kind"],"state":state,"preview":preview}));
    }
    if !apply {
        return Ok(
            json!({"kind":"ssh_rewind_preview","parent":parent,"seq":seq,"branch":branch,"token":token,"blocked":blocked,"confirmed":confirmed,"items":plan}),
        );
    }
    if blocked {
        return Err(Error::invalid_params("SSH files changed. No files restored. Refresh /events."));
    }
    if previous.is_none() {
        let saved = Pending {
            seq,
            next,
            branch,
            calls: plan.iter().map(|step| step["call"].as_str().unwrap().to_owned()).collect(),
        };
        rook.store
            .kv_update_session_values(owner, &[(&key(owner), &serde_json::to_vec(&saved).map_err(internal)?)])
            .map_err(internal)?;
    }
    let mut done = Vec::new();
    for step in &plan {
        let id = step["call"].as_str().unwrap().to_owned();
        let outcome = rook.environment_request(owner, Request::NativeUndo { id }).await;
        match outcome {
            Ok(data) if data["observation"]["status"] == "undone" => done.push(data["session"].clone()),
            other => {
                let reason = other.err().map(|e| e.to_string()).unwrap_or_else(|| "unknown result".into());
                return Err(Error::internal(format!(
                    "SSH restore stopped at #{} after {} confirmed operations. Check /diff before continuing. {reason}",
                    step["seq"],
                    confirmed + done.len()
                )));
            }
        }
    }
    let session = if branch {
        let fork = rook
            .fork_session(owner, seq)
            .map_err(|e| Error::internal(format!("SSH files restored. Branch creation failed: {e}")))?;
        rook_store::format_session_id(fork.id)
    } else {
        parent.clone()
    };
    rook.store.kv_update(&[], &[&key(owner)]).map_err(internal)?;
    Ok(
        json!({"confirmed":confirmed,"kind":"ssh_rewind_done","session":session,"parent":parent,"journals":done}),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn exact_boundary_and_ambiguous_receipts() {
        let ledger = json!({"receipts":[{"status":"applied","call_seq":5},{"status":"applied","call_seq":1},{"status":"undone"},{"status":"failed"}]});
        assert_eq!(selected(&ledger, 3).unwrap().keys().copied().collect::<Vec<_>>(), [5]);
        for row in [
            json!({"status":"applied"}),
            json!({"status":"unknown"}),
            json!({"status":"applied","call_seq":5}),
        ] {
            let mut changed = ledger.clone();
            changed["receipts"].as_array_mut().unwrap().push(row);
            assert!(selected(&changed, 3).is_err());
        }
    }
}
