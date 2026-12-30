//! Durable receipts distinguish an interrupted request from a known tool result.
//! Nothing here retries an operation. A missing receipt is a reason to inspect.
mod evidence;
pub use evidence::{ResultKind, TaskEvidence, TaskResult};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, LazyLock, Mutex};

use rook_store::{EventKind, Kind, NewEvent, Store};
use serde::{Deserialize, Serialize};

use crate::{CoreError, Result, Rook};

const MAX_PENDING: usize = 64;
const MAX_STOP_RECEIPTS: usize = 64;
const MAX_FAMILY: usize = 256;
const PREVIEW: usize = 2048;
static OWNER: LazyLock<String> = LazyLock::new(|| ulid::Ulid::generate().to_string());
type Active = BTreeMap<(std::path::PathBuf, u128), String>;
// Also serializes read/modify/write of receipts; never held across an await.
static ACTIVE: Mutex<Active> = Mutex::new(BTreeMap::new());

#[cfg(test)]
thread_local! {
    // Actual successful save_with_claim writes, per current-thread engine fixture.
    pub(crate) static RECEIPT_WRITE_MEASUREMENT: std::cell::Cell<(usize, usize, usize)> = const { std::cell::Cell::new((0, 0, 0)) };
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Operation {
    pub session: String,
    pub id: String,
    pub tool: String,
    pub arguments: String,
    pub started_at: i64,
    pub call_seq: u64,
    pub may_have_effects: bool,
    pub job: Option<String>,
    pub registry: Option<u64>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Execution {
    pub version: u32,
    pub session: String,
    pub turn: String,
    pub owner: String,
    pub pid: u32,
    pub started_at: i64,
    pub updated_at: i64,
    pub status: String,
    pub task: String,
    pub start_seq: u64,
    /// Missing on older receipts and until the prompt hooks have admitted it.
    #[serde(default)]
    pub prompt: Option<PromptAdmission>,
    #[serde(default)]
    pub follow_up: Option<String>,
    /// Explicit continuations share a completion boundary, but retain their
    /// own execution and prompt receipts. Missing means this turn starts it.
    #[serde(default)]
    pub continuation: Option<String>,
    /// Original admission for this chain of explicit continuations. Never store
    /// another copy of the user's attachments or hook context here.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub objective: Option<(u64, String)>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub checklist: Option<String>,
    #[serde(default)]
    pub checklist_revision: u64,
    /// Indexed separately to preserve checklist text and mark offsets for older readers.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub checklist_kinds: Vec<StepKind>,
    pub completed_operations: u64,
    pub last_result_seq: Option<u64>,
    pub pending: Option<Operation>,
    pub background: Vec<Operation>,
    pub unknown: Vec<Operation>,
    /// Caller-owned Stop IDs survive later turns in this session.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub stop_receipts: Vec<StopReceipt>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct StopReceipt {
    pub id: String,
    pub turn: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct PromptAdmission {
    pub seq: u64,
    pub body: String,
    pub label: String,
    /// Present for recoverable admission, including an empty hook context.
    #[serde(default)]
    pub context: Option<String>,
    #[serde(default)]
    pub prompt_context: Option<String>,
}

impl Execution {
    // Revisions identify checklist contents. Callers must still validate
    // ownership and the expected revision before accepting an identical edit.
    fn replace_checklist(&mut self, plan: String) -> Result<bool> {
        if self.checklist.as_ref() == Some(&plan) {
            return Ok(false);
        }
        if plan.len() > 3800 {
            return Err(CoreError::Other("shorten the checklist to 3800 UTF-8 bytes".into()));
        }
        self.checklist_revision = self
            .checklist_revision
            .checked_add(1)
            .ok_or_else(|| CoreError::Other("checklist revision exhausted".into()))?;
        self.checklist = Some(plan);
        Ok(true)
    }

    pub(crate) fn completion_boundary(&self) -> &str {
        self.continuation.as_deref().unwrap_or(&self.turn)
    }
}

fn key(session: u128) -> String {
    format!("execution/{session:032x}")
}

pub(crate) fn current(rook: &Rook, session: u128) -> Result<Option<Execution>> {
    load(&rook.store, session)
}

/// Commit an identified Stop once, even if a later turn or daemon has replaced
/// its live owner. The callback atomically writes the updated execution and
/// frontend follow-up pause while the reservation writer is held.
pub fn stop_identified(
    rook: &Rook,
    session: u128,
    expected: &str,
    id: &str,
    commit: impl FnOnce(&str, &[u8]) -> Result<()>,
) -> Result<bool> {
    if rook_store::parse_session_id(expected).is_none() {
        return Err(CoreError::Other("invalid observed turn ID".into()));
    }
    if id.is_empty()
        || id.len() > 64
        || !id.bytes().all(|byte| byte.is_ascii_alphanumeric() || byte == b'-' || byte == b'_')
    {
        return Err(CoreError::Other("invalid Stop ID".into()));
    }
    let _writing = crate::work::receipts::WRITING.lock().unwrap_or_else(|e| e.into_inner());
    let mut state = load(&rook.store, session)?
        .ok_or_else(|| CoreError::Other("the observed ordinary turn has no execution receipt".into()))?;
    if let Some(receipt) = state.stop_receipts.iter().find(|receipt| receipt.id == id) {
        if receipt.turn != expected {
            return Err(CoreError::Other("Stop ID was already used for another ordinary turn".into()));
        }
        return Ok(true);
    }
    let active = ACTIVE.lock().unwrap_or_else(|e| e.into_inner());
    let same_active =
        active.get(&(rook.store.root().to_path_buf(), session)).is_some_and(|turn| turn == expected);
    if !same_active || state.status != "running" || state.owner != *OWNER || state.turn != expected {
        return Err(CoreError::Other(
            "this Stop belongs to an earlier ordinary turn; inspect the current turn".into(),
        ));
    }
    if state.stop_receipts.len() == MAX_STOP_RECEIPTS {
        // A long-lived session must remain stoppable. An evicted old retry is
        // still harmless: its turn no longer matches the active execution.
        state.stop_receipts.remove(0);
    }
    state.stop_receipts.push(StopReceipt { id: id.into(), turn: expected.into() });
    state.updated_at = rook_store::now_unix();
    let encoded = crate::persistence::encode(&state)?;
    commit(&key(session), &encoded)?;
    drop(active);
    Ok(false)
}

pub(crate) fn is_active(rook: &Rook, session: u128) -> bool {
    is_active_in(&rook.store, session)
}
pub(crate) fn is_active_in(store: &Store, session: u128) -> bool {
    ACTIVE.lock().unwrap_or_else(|e| e.into_inner()).contains_key(&(store.root().to_path_buf(), session))
}

fn load(store: &Store, session: u128) -> Result<Option<Execution>> {
    let Some(state): Option<Execution> = crate::persistence::read_json(store, &key(session))? else {
        return Ok(None);
    };
    if state.version != 1
        || state.background.len() > MAX_PENDING
        || state.unknown.len() > MAX_PENDING + 1
        || state.stop_receipts.len() > MAX_STOP_RECEIPTS
        || state.stop_receipts.iter().any(|receipt| {
            receipt.id.is_empty()
                || receipt.id.len() > 64
                || rook_store::parse_session_id(&receipt.turn).is_none()
        })
    {
        return Err(CoreError::Other(
            "unsupported or oversized execution receipt; preserve the store and inspect it before continuing"
                .into(),
        ));
    }
    Ok(Some(state))
}

pub(crate) fn diagnostic_state(store: &Store, session: u128) -> Result<serde_json::Value> {
    let Some(state) = load(store, session)? else { return Ok(serde_json::Value::Null) };
    let status = match state.status.as_str() {
        "running" | "interrupted" | "needs_review" | "end_turn" | "failed" | "cancelled" | "complete"
        | "stopped" | "max_tokens" | "blocked" | "incomplete" | "time" | "budget" | "steps" => {
            state.status.as_str()
        }
        _ => "other",
    };
    Ok(serde_json::json!({"status":status,"pid":state.pid,"started_at":state.started_at,
        "updated_at":state.updated_at,"completed_operations":state.completed_operations,
        "pending":state.pending.is_some(),"background":state.background.len(),"unknown":state.unknown.len()}))
}

fn save(store: &Store, session: u128, state: &mut Execution) -> Result<()> {
    save_with_claim(store, session, state, None)
}

fn save_with_claim(
    store: &Store,
    session: u128,
    state: &mut Execution,
    claim: Option<(&str, &[u8])>,
) -> Result<()> {
    state.updated_at = rook_store::now_unix();
    let receipt = crate::persistence::encode(state)?;
    let execution_key = key(session);
    match claim {
        Some((claim_key, claim_value)) => store.kv_update_session_values(
            session,
            &[(execution_key.as_str(), receipt.as_slice()), (claim_key, claim_value)],
        )?,
        None => store.kv_set(&execution_key, &receipt)?,
    }
    let protect = state.status == "running" || !state.unknown.is_empty() || !state.background.is_empty();
    store.update_session(session, |meta| {
        meta.tags.retain(|tag| tag != "rook:execution");
        if protect {
            meta.tags.push("rook:execution".into());
        }
    })?;
    // A command must never start before the receipt saying it could have run.
    store.flush()?;
    #[cfg(test)]
    RECEIPT_WRITE_MEASUREMENT.with(|measurement| {
        let (count, total, largest) = measurement.get();
        measurement.set((
            count.saturating_add(1),
            total.saturating_add(receipt.len()),
            largest.max(receipt.len()),
        ));
    });
    Ok(())
}

fn uncertain(state: &mut Execution, operation: Operation) {
    if operation.may_have_effects && !state.unknown.iter().any(|p| p.id == operation.id) {
        state.unknown.push(operation);
    }
}

fn interrupt(state: &mut Execution, lost_owner: bool) {
    state.status = "interrupted".into();
    if let Some(operation) = state.pending.take() {
        uncertain(state, operation);
    }
    if lost_owner {
        for operation in std::mem::take(&mut state.background) {
            uncertain(state, operation);
        }
    }
}

/// Called only after acquiring the store's exclusive process lock.
pub(crate) fn recover(store: &Store) -> Result<()> {
    let _active = ACTIVE.lock().unwrap_or_else(|e| e.into_inner());
    for meta in store.list_sessions()? {
        let Some(mut state) = load(store, meta.id)? else { continue };
        if state.status != "running" && state.background.is_empty() {
            continue;
        }
        interrupt(&mut state, true);
        let message = format!(
            "Execution {} lost owner {} (pid {}). {} operation(s) have an unknown result. Nothing was retried. Inspect `rook session recovery {}` before acknowledging any unknown operation.",
            state.turn,
            state.owner,
            state.pid,
            state.unknown.len(),
            state.session
        );
        store.append_event(
            meta.id,
            NewEvent::new(EventKind::Note, Kind::Message, message.as_bytes()).label("execution interrupted"),
        )?;
        save(store, meta.id, &mut state)?;
    }
    Ok(())
}

/// A fork changes the transcript, not whether an external side effect happened.
pub(crate) fn fork_receipt(rook: &Rook, parent: u128, child: u128) -> Result<Option<(String, Vec<u8>)>> {
    let _active = ACTIVE.lock().unwrap_or_else(|e| e.into_inner());
    // An ordinary fork leaves the delegation tree. Never let it escape a
    // sibling's recovery gate or copy unrelated arguments into the branch.
    let root = rook.delegation_root(parent)?;
    let subtree = rook.delegated_ids(parent)?;
    if root != parent {
        for id in rook.delegated_ids(root)?.difference(&subtree) {
            let Some(state) = load(&rook.store, *id)? else { continue };
            if !state.unknown.is_empty() {
                return Err(CoreError::RecoveryConflict(
                    "review interrupted operations in the delegation family before forking this subtask"
                        .into(),
                ));
            }
            // The new branch cannot see a later interruption in a sibling.
            // A live read cannot leave a side effect to reconcile.
            if state.pending.iter().chain(&state.background).any(|op| op.may_have_effects) {
                return Err(CoreError::RecoveryConflict(
                    "wait for related operations to finish before forking this subtask".into(),
                ));
            }
        }
    }
    // Keep only unresolved operations. A large delegation tree may have
    // many completed or running receipts but only a handful of effects.
    let mut unknown = Vec::new();
    for id in subtree {
        let Some(mut state) = load(&rook.store, id)? else { continue };
        interrupt(&mut state, true);
        for operation in state.unknown {
            if !unknown.iter().any(|p: &Operation| p.id == operation.id) {
                if unknown.len() >= MAX_PENDING + 1 {
                    return Err(CoreError::RecoveryConflict(
                        "too many unknown operations to fork; review the source session first".into(),
                    ));
                }
                unknown.push(operation);
            }
        }
    }
    if unknown.is_empty() {
        return Ok(None);
    }
    let state = Execution {
        version: 1,
        session: rook_store::format_session_id(child),
        turn: ulid::Ulid::generate().to_string(),
        owner: OWNER.clone(),
        pid: std::process::id(),
        started_at: rook_store::now_unix(),
        updated_at: rook_store::now_unix(),
        status: "interrupted".into(),
        task: "fork inherits unknown side effects from the source execution".into(),
        start_seq: 0,
        prompt: None,
        follow_up: None,
        continuation: None,
        objective: None,
        checklist: None,
        checklist_revision: 0,
        checklist_kinds: Vec::new(),
        completed_operations: 0,
        last_result_seq: None,
        pending: None,
        background: Vec::new(),
        unknown,
        stop_receipts: Vec::new(),
    };
    Ok(Some((key(child), crate::persistence::encode(&state)?)))
}

const EFFECT_RECEIPT: &str = "managed effect receipt";

/// Restore confirmed actions from this unfinished stage, independent of
/// provider call IDs, visible transcript and compaction boundaries.
pub(crate) fn stage_effects(rook: &Rook, session: u128, start: u64) -> Result<BTreeMap<String, u64>> {
    let mut effects = BTreeMap::new();
    let mut cursor = start;
    loop {
        let page = rook.store.events(session, cursor, 256)?;
        if page.is_empty() {
            break;
        }
        for event in page {
            cursor = event.seq + 1;
            if event.record.kind != EventKind::Note || event.record.label != EFFECT_RECEIPT {
                continue;
            }
            let bytes = rook.store.get_limited(&event.record.body, 128, 256)?;
            let (identity, result): (String, u64) = serde_json::from_slice(&bytes)?;
            if !(start..event.seq).contains(&result) || identity.len() != 64 {
                return Err(CoreError::Other("Invalid managed effect receipt".into()));
            }
            effects.insert(identity, result);
        }
    }
    Ok(effects)
}

/// One guard per active turn; cancelling its future leaves an interrupted receipt.
pub(crate) struct Journal {
    output_dir: std::path::PathBuf,
    store: Arc<Store>,
    session: u128,
    turn: String,
    resumed: bool,
    submission_key: Option<String>,
}

#[derive(Clone)]
pub(crate) struct ContinuedRequest {
    /// Verified original user event. Only an explicit continuation inherits it.
    pub first_seq: u64,
    pub last_tool_result: Option<u64>,
    pub evidence: TaskEvidence,
    pub remote: crate::remote_agents::RecentReceipts,
    pub activity: crate::completion::Activity,
    /// A successful operation can make aggregate activity unknown. A previous
    /// refusal still matters when another requested file is missing.
    pub refused_change: bool,
    pub first_update: Option<u64>,
    pub before: u64,
    pub task: String,
    pub corrections: Vec<String>,
    pub excerpt: bool,
}

impl Journal {
    pub(crate) fn turn(&self) -> &str {
        &self.turn
    }

    pub(crate) fn start(
        rook: &Rook,
        session: u128,
        jobs: Option<&rook_tools::jobs::Jobs>,
        continuing: bool,
    ) -> Result<Arc<Self>> {
        Self::start_with_claim(rook, session, jobs, continuing, None)
    }

    pub(crate) fn start_with_claim(
        rook: &Rook,
        session: u128,
        jobs: Option<&rook_tools::jobs::Jobs>,
        continuing: bool,
        submission_key: Option<&str>,
    ) -> Result<Arc<Self>> {
        let _queue = crate::work::receipts::WRITING.lock().unwrap_or_else(|e| e.into_inner());
        let mut active = ACTIVE.lock().unwrap_or_else(|e| e.into_inner());
        let identity = (rook.store.root().to_path_buf(), session);
        if active.contains_key(&identity) {
            return Err(CoreError::Other("this session already has an active execution".into()));
        }
        let meta = rook
            .store
            .get_session(session)?
            .ok_or_else(|| CoreError::NoSession(rook_store::format_session_id(session)))?;
        let mut previous = load(&rook.store, session)?;
        if let Some(state) = &mut previous {
            if state.status == "running" {
                let lost_owner = state.owner != *OWNER;
                interrupt(state, lost_owner);
            }
            refresh(&rook.store, &rook.output_dir, session, state, jobs)?;
        }
        let turn = ulid::Ulid::generate().to_string();
        let continuation = previous
            .as_ref()
            .filter(|state| continuing && state.status != "evaluated")
            .map(|state| state.completion_boundary().to_owned());
        let mut state = Execution {
            version: 1,
            session: rook_store::format_session_id(session),
            turn: turn.clone(),
            owner: OWNER.clone(),
            pid: std::process::id(),
            started_at: rook_store::now_unix(),
            updated_at: 0,
            status: "running".into(),
            task: "prompt awaiting admission by configured hooks".into(),
            start_seq: meta.next_seq,
            prompt: None,
            follow_up: None,
            objective: previous.as_ref().filter(|_| continuation.is_some()).and_then(|state| {
                state.objective.clone().or_else(|| state.prompt.as_ref().map(|p| (p.seq, p.body.clone())))
            }),
            checklist_kinds: previous
                .as_ref()
                .filter(|_| continuation.is_some())
                .map(|s| s.checklist_kinds.clone())
                .unwrap_or_default(),
            checklist_revision: previous
                .as_ref()
                .filter(|_| continuation.is_some())
                .map_or(0, |s| s.checklist_revision),
            checklist: previous
                .as_ref()
                .filter(|_| continuation.is_some())
                .and_then(|state| state.checklist.clone()),
            continuation,
            completed_operations: 0,
            last_result_seq: None,
            pending: None,
            background: previous.as_ref().map(|s| s.background.clone()).unwrap_or_default(),
            stop_receipts: previous.as_ref().map(|s| s.stop_receipts.clone()).unwrap_or_default(),
            unknown: previous.map(|s| s.unknown).unwrap_or_default(),
        };
        let claim = submission_key
            .map(|key| {
                crate::chat_submission::started_value(&rook.store, key, session, &turn)
                    .map(|value| (key, value))
            })
            .transpose()?;
        save_with_claim(
            &rook.store,
            session,
            &mut state,
            claim.as_ref().map(|(key, value)| (*key, value.as_slice())),
        )?;
        active.insert(identity, turn.clone());
        Ok(Arc::new(Self {
            output_dir: rook.output_dir.clone(),
            store: rook.store.clone(),
            session,
            turn,
            resumed: false,
            submission_key: submission_key.map(str::to_owned),
        }))
    }

    pub(crate) fn reserve_follow_up(
        rook: &Rook,
        session: u128,
    ) -> Result<Option<(Arc<Self>, rook_proto::work::Steering)>> {
        let _queue = crate::work::receipts::WRITING.lock().unwrap_or_else(|e| e.into_inner());
        let mut active = ACTIVE.lock().unwrap_or_else(|e| e.into_inner());
        let identity = (rook.store.root().to_path_buf(), session);
        if active.contains_key(&identity) {
            return Ok(None);
        }
        let mut messages = crate::message_queue::list(rook, session)?;
        if let Some(at) = crate::message_queue::followups::resumable(rook, session, &messages)? {
            let mut state = load(&rook.store, session)?
                .ok_or_else(|| CoreError::Other("reserved execution disappeared".into()))?;
            state.owner = OWNER.clone();
            state.pid = std::process::id();
            state.status = "running".into();
            save(&rook.store, session, &mut state)?;
            active.insert(identity, state.turn.clone());
            return Ok(Some((
                Arc::new(Self {
                    output_dir: rook.output_dir.clone(),
                    store: rook.store.clone(),
                    session,
                    turn: state.turn,
                    resumed: true,
                    submission_key: None,
                }),
                messages[at].clone(),
            )));
        }
        let Some(at) = crate::message_queue::followups::next(rook, session, &messages)? else {
            return Ok(None);
        };
        let previous = load(&rook.store, session)?;
        let Some(follow) = messages[at].follow_up.as_ref() else { return Ok(None) };
        let after = follow.after.clone();
        let goal = follow.goal.clone();
        crate::message_queue::followups::arm(&mut messages, &after, &goal);
        let turn = ulid::Ulid::generate().to_string();
        if let Some(follow) = &mut messages[at].follow_up {
            follow.reserved = Some(turn.clone());
        }
        let message = messages[at].clone();
        let meta = rook
            .store
            .get_session(session)?
            .ok_or_else(|| CoreError::NoSession(rook_store::format_session_id(session)))?;
        let state = Execution {
            version: 1,
            session: rook_store::format_session_id(session),
            turn: turn.clone(),
            owner: OWNER.clone(),
            pid: std::process::id(),
            started_at: rook_store::now_unix(),
            updated_at: rook_store::now_unix(),
            status: "running".into(),
            task: "follow-up awaiting admission by configured hooks".into(),
            start_seq: meta.next_seq,
            prompt: None,
            follow_up: Some(message.id.clone()),
            continuation: None,
            objective: None,
            checklist: None,
            checklist_revision: 0,
            checklist_kinds: Vec::new(),
            completed_operations: 0,
            last_result_seq: None,
            pending: None,
            background: previous.as_ref().map(|s| s.background.clone()).unwrap_or_default(),
            stop_receipts: previous.as_ref().map(|s| s.stop_receipts.clone()).unwrap_or_default(),
            unknown: previous.map(|s| s.unknown).unwrap_or_default(),
        };
        // Protect before reserving. A crash here can leave a harmless protection
        // tag, but cannot leave a reserved execution eligible for retention.
        rook.store.update_session(session, |meta| {
            if !meta.tags.iter().any(|tag| tag == "rook:execution") {
                meta.tags.push("rook:execution".into());
            }
        })?;
        rook.store.append_events_with_values(
            session,
            [],
            &[
                (&key(session), &crate::persistence::encode(&state)?),
                (&crate::message_queue::key(session), &crate::persistence::encode(&messages)?),
            ],
        )?;
        active.insert(identity, turn.clone());
        Ok(Some((
            Arc::new(Self {
                output_dir: rook.output_dir.clone(),
                store: rook.store.clone(),
                session,
                turn,
                resumed: false,
                submission_key: None,
            }),
            message,
        )))
    }

    pub(crate) fn recovered_outcome(&self) -> Result<Option<crate::agent::TurnOutcome>> {
        if !self.resumed {
            return Ok(None);
        }
        let Some((turn, outcome)): Option<(String, crate::agent::TurnOutcome)> =
            crate::persistence::read_json(&self.store, &format!("execution-outcome/{:032x}", self.session))?
        else {
            return Ok(None);
        };
        Ok((turn == self.turn).then_some(outcome))
    }

    pub(crate) fn change_checklist(
        &self,
        revision: Option<u64>,
        kinds: Option<&[Option<StepKind>]>,
        change: impl FnOnce(Option<&str>) -> std::result::Result<String, String>,
    ) -> Result<(u64, String)> {
        let mut saved = None;
        self.update(|state| {
            if revision != Some(state.checklist_revision) && (revision.is_some() || state.checklist.is_some())
            {
                return Err(CoreError::Other(
                    "checklist changed or missing revision. Call plan with {} to read it first".into(),
                ));
            }
            let plan = change(state.checklist.as_deref()).map_err(CoreError::Other)?;
            if let Some(kinds) = kinds {
                let old = state.checklist.as_deref().unwrap_or_default().lines().count();
                if kinds.len() != plan.lines().count() || kinds.len() < old {
                    return Err(CoreError::Other("checklist length mismatch".into()));
                }
                let mut next = Vec::with_capacity(kinds.len());
                for (i, requested) in kinds.iter().enumerate() {
                    let prior = state.checklist_kinds.get(i).copied().unwrap_or_default();
                    if i < old && requested.is_some_and(|k| k != prior) {
                        return Err(CoreError::Other("preserve each existing step kind".into()));
                    }
                    next.push(requested.unwrap_or(prior));
                }
                state.checklist_kinds = next;
            }
            state.replace_checklist(plan.clone())?;
            saved = Some((state.checklist_revision, plan));
            Ok(())
        })?;
        saved.ok_or_else(|| CoreError::Other("checklist unavailable".into()))
    }

    pub(crate) fn checklist(&self) -> Result<Option<String>> {
        Ok(load(&self.store, self.session)?.filter(|s| s.turn == self.turn).and_then(|s| {
            s.checklist.map(|plan| {
                let mut text = format!("revision {}\n{plan}", s.checklist_revision);
                for kind in [StepKind::Requirement, StepKind::Assumption] {
                    let indices = s
                        .checklist_kinds
                        .iter()
                        .enumerate()
                        .filter(|(_, k)| **k == kind)
                        .map(|(i, _)| (i + 1).to_string())
                        .collect::<Vec<_>>();
                    if !indices.is_empty() {
                        text.push_str(&format!("\n{} steps: {}", kind.name(), indices.join(", ")));
                    }
                }
                text
            })
        }))
    }

    pub(crate) fn original_request(&self, replay_from: Option<u64>) -> Result<Option<ContinuedRequest>> {
        let Some(state) = load(&self.store, self.session)?.filter(|s| s.turn == self.turn) else {
            return Ok(None);
        };
        // The work loop stops at the replay boundary. A checker can instead
        // freeze all accepted instructions through the start of its review.
        let cutoff = replay_from.unwrap_or(state.start_seq).max(state.start_seq);
        let Some((seq, identity)) =
            state.objective.or_else(|| state.prompt.filter(|p| p.seq < cutoff).map(|p| (p.seq, p.body)))
        else {
            return Ok(None);
        };
        let event = self
            .store
            .events_range_bounded(
                self.session,
                seq,
                seq.saturating_add(1),
                1,
                crate::transcript::EVENT_METADATA_BYTES,
            )?
            .into_iter()
            .next()
            .filter(|event| {
                event.record.kind == EventKind::UserMessage && event.record.body.to_string() == identity
            })
            .ok_or_else(|| {
                CoreError::Other("the original request for this continuation is unavailable".into())
            })?;
        let body = self.store.get(&event.record.body)?;
        let text = if event.record.label == crate::attachments::LABEL {
            crate::attachments::edit(&body, usize::MAX)?.text
        } else {
            String::from_utf8(body).map_err(|_| CoreError::Other("invalid original request".into()))?
        };
        if text.trim().is_empty() || crate::agent::carrying_on(&text) || text == crate::agent::CARRY_ON {
            return Ok(None);
        }

        // Acceptance and the user event commit together, even if a crash
        // prevents delivery. Read only those events within this request chain.
        // Never reconstruct corrections from a model summary or queue drafts.
        let mut before = cutoff;
        let mut last_tool_result = None;
        let mut evidence = evidence::Collector::default();
        let mut activity = crate::completion::Activity::NoAction;
        let mut denied = BTreeSet::new();
        let mut refused_change = false;
        let mut unapplied = BTreeSet::new();
        let mut remote = crate::remote_agents::RecentReceipts::default();
        let mut corrections = Vec::new();
        let mut remaining = 4096usize;
        let mut excerpt = false;
        let mut first_update = None;
        while before > seq.saturating_add(1) {
            let page = self.store.events_before_bounded(
                self.session,
                seq.saturating_add(1),
                before,
                128,
                crate::transcript::EVENT_METADATA_BYTES,
            )?;
            let Some(first) = page.first() else { break };
            before = first.seq;
            for entry in page.into_iter().rev() {
                evidence.observe(&self.store, &entry);
                // Current-turn activity is already tracked by the live loop.
                // Its results must not become evidence of prior work.
                if entry.seq >= state.start_seq && entry.record.kind != EventKind::UserMessage {
                    continue;
                }
                // Reuse the metadata scan. Account for an interrupted call
                // without a result as well as automatically saved output.
                match entry.record.kind {
                    EventKind::Note if entry.record.label == crate::remote_agents::OBSERVATION => {
                        remote.observe(&self.store, &entry);
                    }
                    EventKind::Note if entry.record.label == crate::completion::CHILD_DENIAL_NOTE => {
                        refused_change = true;
                    }
                    EventKind::Note if entry.record.label == crate::completion::DENIAL_NOTE => {
                        // Only Rook's own receipt may disqualify an attempted write.
                        // Missing or malformed markers leave activity unknown.
                        if denied.len() <= 64
                            && let Ok(bytes) = self.store.get_limited(&entry.record.body, 64, 1024)
                            && let Ok((call, result)) = serde_json::from_slice::<(Option<u64>, u64)>(&bytes)
                            && result < entry.seq
                            && call.is_none_or(|id| id < result)
                        {
                            denied.extend(call);
                            denied.insert(result);
                        }
                    }
                    EventKind::Note if entry.record.label == crate::completion::UNAPPLIED_NOTE => {
                        // Only the preimage checkpoint of this exact failed batch
                        // can be ignored. Other checkpoints still imply possible writes.
                        if unapplied.len() <= 64
                            && let Ok(bytes) = self.store.get_limited(&entry.record.body, 96, 1024)
                            && let Ok((call, result, checkpoint)) =
                                serde_json::from_slice::<(u64, u64, Option<u64>)>(&bytes)
                            && call < result
                            && result < entry.seq
                            && checkpoint.is_none_or(|id| call < id && id < result)
                        {
                            unapplied.extend([call, result]);
                            unapplied.extend(checkpoint);
                        }
                    }
                    EventKind::ToolCall | EventKind::ToolResult | EventKind::Checkpoint
                        if entry.record.label == "edit_file" && unapplied.remove(&entry.seq) =>
                    {
                        use crate::completion::Activity;
                        if !matches!(activity, Activity::Unknown | Activity::DeniedWrite) {
                            activity = Activity::UnappliedEdit;
                        }
                    }
                    EventKind::ToolCall | EventKind::ToolResult => {
                        if denied.remove(&entry.seq)
                            && matches!(
                                entry.record.label.as_str(),
                                "write_file" | "edit_file" | "move_file" | "delete_file"
                            )
                        {
                            refused_change = true;
                            if activity != crate::completion::Activity::Unknown {
                                activity = crate::completion::Activity::DeniedWrite;
                            }
                        } else {
                            activity = activity.observe(&entry.record.label);
                        }
                    }
                    EventKind::Checkpoint => activity = crate::completion::Activity::Unknown,
                    EventKind::Note if entry.record.label == "output" => {
                        activity = crate::completion::Activity::Unknown;
                    }
                    _ => {}
                }
                // Reading an excerpt must not displace the earlier work
                // receipt on the next /continue.
                if entry.record.kind == EventKind::ToolResult
                    && entry.record.label != crate::agent::request_reader::TOOL
                {
                    last_tool_result.get_or_insert(entry.seq);
                }
                if entry.record.kind != EventKind::UserMessage || entry.record.label != "while running" {
                    continue;
                }
                // Keep scanning metadata for the last result and the earliest
                // accepted update even after the reminder budget runs out.
                first_update = Some(entry.seq);
                if excerpt || corrections.len() == 8 || remaining < 128 {
                    excerpt = true;
                    continue;
                }
                let id = &entry.record.body;
                let size = self
                    .store
                    .stat_object(id)?
                    .ok_or_else(|| CoreError::Other("saved user correction is unavailable".into()))?
                    .size_raw;
                if size > remaining as u64 {
                    let part = (remaining - 80) / 2;
                    let (head, tail) = self.store.get_ends(id, part + 1, part)?;
                    let end = crate::context::floor_char_boundary(&head, part);
                    let start = crate::context::ceil_char_boundary(&tail, 0);
                    corrections.push(format!(
                        "{}\n[... excerpt of user event #{} ...]\n{}",
                        String::from_utf8_lossy(&head[..end]),
                        entry.seq,
                        String::from_utf8_lossy(&tail[start..])
                    ));
                    excerpt = true;
                    continue;
                }
                let correction = String::from_utf8(self.store.get(id)?)
                    .map_err(|_| CoreError::Other("invalid saved user correction".into()))?;
                remaining = remaining.saturating_sub(correction.len() + 2);
                corrections.push(correction);
            }
        }
        corrections.reverse();
        Ok(Some(ContinuedRequest {
            first_seq: seq,
            last_tool_result,
            evidence: evidence.finish(&state.session, seq, &state.unknown, cutoff),
            remote,
            activity,
            refused_change,
            first_update,
            before: cutoff,
            task: text,
            corrections,
            excerpt,
        }))
    }

    pub(crate) fn recovered_prompt(&self, body: &str) -> Result<Option<PromptAdmission>> {
        if !self.resumed {
            return Ok(None);
        }
        let state = load(&self.store, self.session)?
            .ok_or_else(|| CoreError::Other("reserved execution disappeared".into()))?;
        let Some(prompt) = state.prompt else { return Ok(None) };
        if prompt.body != rook_store::ObjectId::of(body.as_bytes()).to_string()
            || !matches!(prompt.label.as_str(), "" | rook_store::replay::PHONE | rook_store::replay::LOCAL)
            || prompt.context.is_none()
        {
            return Err(CoreError::Other("saved follow-up admission is incompatible; inspect session recovery before continuing explicitly".into()));
        }
        Ok(Some(prompt))
    }

    fn update(&self, change: impl FnOnce(&mut Execution) -> Result<()>) -> Result<()> {
        self.update_with_companion(None, change)
    }

    fn update_with_companion(
        &self,
        companion: Option<(&str, &[u8])>,
        change: impl FnOnce(&mut Execution) -> Result<()>,
    ) -> Result<()> {
        let _active = ACTIVE.lock().unwrap_or_else(|e| e.into_inner());
        let mut state = load(&self.store, self.session)?
            .ok_or_else(|| CoreError::Other("execution receipt disappeared".into()))?;
        if state.turn != self.turn || state.status != "running" {
            return Err(CoreError::Other(
                "execution ownership changed; the operation was not started".into(),
            ));
        }
        change(&mut state)?;
        save_with_claim(&self.store, self.session, &mut state, companion)
    }

    pub(crate) fn admit(&self, task: &str) -> Result<()> {
        self.update(|state| {
            state.task = rook_tools::elide_middle(task, PREVIEW);
            Ok(())
        })
    }

    /// Hooks run before admission. Recording the prompt and its identity must
    /// commit together: recovery cannot infer admission from a task preview or
    /// mistake a hook's intervening event for the prompt's sequence.
    pub(crate) fn admit_prompt(
        &self,
        rook: &Rook,
        task: &str,
        body: &str,
        label: &str,
        context: Option<&str>,
        prompt_context: Option<&str>,
    ) -> Result<(u64, Option<rook_proto::queue::Notice>)> {
        let _queue = crate::work::receipts::WRITING.lock().unwrap_or_else(|e| e.into_inner());
        let _active = ACTIVE.lock().unwrap_or_else(|e| e.into_inner());
        let mut state = load(&self.store, self.session)?
            .ok_or_else(|| CoreError::Other("execution receipt disappeared".into()))?;
        if state.turn != self.turn || state.status != "running" {
            return Err(CoreError::Other("execution ownership changed; the prompt was not admitted".into()));
        }
        if context.map_or(0, str::len).saturating_add(prompt_context.map_or(0, str::len)) > 1024 * 1024 {
            return Err(CoreError::Other(
                "session hook context exceeds the 1 MiB recovery limit; reduce hook output".into(),
            ));
        }
        let identity = rook_store::ObjectId::of(body.as_bytes()).to_string();
        if let Some(prompt) = &state.prompt {
            if prompt.body == identity && prompt.label == label {
                return Ok((prompt.seq, None));
            }
            return Err(CoreError::Other("this execution already admitted a different prompt".into()));
        }
        state.task = rook_tools::elide_middle(task, PREVIEW);
        state.updated_at = rook_store::now_unix();
        let mut notice = None;
        let mut values = Vec::new();
        if let Some(id) = &state.follow_up {
            let mut messages = crate::message_queue::read_from(&self.store, self.session)?;
            let message = messages
                .iter_mut()
                .find(|m| &m.id == id)
                .ok_or_else(|| CoreError::Other("follow-up reservation disappeared".into()))?;
            let current_goal = crate::work::managed::for_session(rook, self.session)?;
            let scope_changed = message.follow_up.as_ref().is_none_or(|follow| {
                follow.goal != current_goal.as_ref().map(|run| run.identity())
                    || current_goal.as_ref().is_some_and(|run| {
                        !run.status.terminal()
                            || (follow.after.starts_with("goal.")
                                && run.status != rook_proto::work::Status::Completed)
                    })
            });
            if scope_changed
                || !message.queued()
                || message.text != body
                || message.follow_up.as_ref().and_then(|f| f.reserved.as_deref()) != Some(self.turn.as_str())
            {
                return Err(CoreError::Other(
                    "follow-up reservation changed; the prompt was not admitted".into(),
                ));
            }
            message.applied_at = Some(crate::work::managed::now());
            message.session = Some(rook_store::format_session_id(self.session));
            notice = Some(rook_proto::queue::Notice::new(
                rook_store::format_session_id(self.session),
                format!("session.{}", id),
                message,
            ));
            values.push((crate::message_queue::key(self.session), crate::persistence::encode(&messages)?));
            values.push((format!("goal/{:032x}", self.session), body.as_bytes().to_vec()));
        }
        if let Some(key) = self.submission_key.as_deref() {
            values.push((
                key.to_owned(),
                crate::chat_submission::admitted_value(&self.store, key, self.session, &self.turn)?,
            ));
        }
        let references: Vec<_> = values.iter().map(|(key, bytes)| (key.as_str(), bytes.as_slice())).collect();
        let encode = |seq| {
            state.prompt = Some(PromptAdmission {
                seq,
                body: identity,
                label: label.into(),
                context: context.map(str::to_owned),
                prompt_context: prompt_context.map(str::to_owned),
            });
            crate::persistence::encode(&state)
                .map_err(|error| rook_store::StoreError::Encoding(error.to_string()))
        };
        let prompt = NewEvent::new(EventKind::UserMessage, Kind::Message, body.as_bytes()).label(label);
        let seq = if notice.is_some() {
            let [_, seq] = self.store.append_events_with_receipt(
                self.session,
                [NewEvent::new(EventKind::Note, Kind::Message, body.as_bytes()).label("goal"), prompt],
                &key(self.session),
                &references,
                |[_, seq]| encode(seq),
            )?;
            seq
        } else if values.is_empty() {
            self.store.append_event_with_receipt(self.session, prompt, &key(self.session), encode)?
        } else {
            let [seq] = self.store.append_events_with_receipt(
                self.session,
                [prompt],
                &key(self.session),
                &references,
                |[seq]| encode(seq),
            )?;
            seq
        };
        Ok((seq, notice))
    }

    pub(crate) fn begin(
        &self,
        tool: &str,
        arguments: &str,
        effects: bool,
        background: bool,
        jobs: Option<&rook_tools::jobs::Jobs>,
    ) -> Result<u64> {
        let mut call_seq = 0;
        self.update(|state| {
            refresh(&self.store, &self.output_dir, self.session, state, jobs)?;
            if effects && !state.unknown.is_empty() {
                return Err(CoreError::Other(
                    "unknown operation results require inspection before changes resume".into(),
                ));
            }
            if state.pending.is_some() {
                return Err(CoreError::Other("another operation has no completion receipt".into()));
            }
            if background && state.background.len() >= MAX_PENDING {
                return Err(CoreError::Other(
                    "64 background operations await receipts; inspect them before starting another".into(),
                ));
            }
            let kind = if tool.starts_with("harness:") { EventKind::Note } else { EventKind::ToolCall };
            let seq = self.store.append_event(
                self.session,
                NewEvent::new(kind, Kind::Message, arguments.as_bytes()).label(tool),
            )?;
            call_seq = seq;
            state.pending = Some(Operation {
                session: state.session.clone(),
                id: ulid::Ulid::generate().to_string(),
                tool: tool.into(),
                arguments: rook_tools::elide_middle(arguments, PREVIEW),
                started_at: rook_store::now_unix(),
                call_seq: seq,
                may_have_effects: effects,
                job: None,
                registry: None,
            });
            Ok(())
        })?;
        Ok(call_seq)
    }

    pub(crate) fn retain_unknown(&self) -> Result<()> {
        self.update(|state| {
            let pending = state
                .pending
                .clone()
                .ok_or_else(|| CoreError::Other("uncertain operation has no retained admission".into()))?;
            uncertain(state, pending);
            Ok(())
        })
    }

    pub(crate) fn complete(
        &self,
        result: &str,
        jobs: Option<&rook_tools::jobs::Jobs>,
        new_job: Option<&str>,
    ) -> Result<()> {
        self.complete_with_phase(result, jobs, new_job, None).map(|_| ())
    }

    pub(crate) fn complete_with_phase(
        &self,
        result: &str,
        jobs: Option<&rook_tools::jobs::Jobs>,
        new_job: Option<&str>,
        phase: Option<(&Rook, &str, &str)>,
    ) -> Result<u64> {
        self.complete_with_companion(result, jobs, new_job, phase, None, None)
    }

    /// A deferred stage has no external tool effect: its result, closed
    /// operation and managed checkpoint must become durable together.
    pub(crate) fn complete_checkpoint(
        &self,
        tool: &str,
        result: &str,
        checkpoint: &str,
        bytes: &[u8],
    ) -> Result<u64> {
        let _active = ACTIVE.lock().unwrap_or_else(|e| e.into_inner());
        let mut state = load(&self.store, self.session)?
            .ok_or_else(|| CoreError::Other("execution receipt disappeared".into()))?;
        if ![crate::work::managed::deferred::TOOL, crate::work::managed::blocked::TOOL].contains(&tool)
            || state.turn != self.turn
            || state.status != "running"
            || state.pending.as_ref().is_none_or(|operation| operation.tool != tool)
        {
            return Err(CoreError::Other("execution ownership changed; wait was not committed".into()));
        }
        if !state.unknown.is_empty() {
            return Err(CoreError::Other(
                "an operation has an unknown result; inspect /recovery before deferring this goal".into(),
            ));
        }
        state.pending = None;
        state.completed_operations = state.completed_operations.saturating_add(1);
        state.updated_at = rook_store::now_unix();
        let event = NewEvent::new(EventKind::ToolResult, Kind::Message, result.as_bytes()).label(tool);
        let [seq] = self.store.append_events_with_receipt(
            self.session,
            [event],
            &key(self.session),
            &[(checkpoint, bytes)],
            |[seq]| {
                state.last_result_seq = Some(seq);
                crate::persistence::encode(&state)
                    .map_err(|error| rook_store::StoreError::Encoding(error.to_string()))
            },
        )?;
        Ok(seq)
    }

    pub(crate) fn complete_with_companion(
        &self,
        result: &str,
        jobs: Option<&rook_tools::jobs::Jobs>,
        new_job: Option<&str>,
        phase: Option<(&Rook, &str, &str)>,
        companion: Option<(&str, &[u8])>,
        managed_effect: Option<&str>,
    ) -> Result<u64> {
        let mut result_seq = 0;
        self.update_with_companion(companion, |state| {
            let operation = state
                .pending
                .take()
                .ok_or_else(|| CoreError::Other("operation receipt disappeared".into()))?;
            // Reuse a tool's own final log entry. Some refused built-ins log an
            // Error or no result, so retain their actual answer here as well.
            let latest = self.store.get_session(self.session)?.and_then(|m| m.next_seq.checked_sub(1));
            let result_kind =
                if operation.tool.starts_with("harness:") { EventKind::Note } else { EventKind::ToolResult };
            let recorded = latest
                .and_then(|seq| self.store.events(self.session, seq, 1).ok())
                .and_then(|v| v.into_iter().next())
                .filter(|e| {
                    e.record.kind == result_kind
                        && e.record.label == operation.tool
                        && e.record.body == rook_store::ObjectId::of(result.as_bytes())
                });
            let seq = match recorded {
                Some(event) => event.seq,
                None => self.store.append_event(
                    self.session,
                    NewEvent::new(result_kind, Kind::Message, result.as_bytes()).label(&operation.tool),
                )?,
            };
            // Persist before clearing pending. A crash in this gap still
            // requires review through the existing unknown-effect gate.
            if let Some(identity) = managed_effect {
                let body = serde_json::to_vec(&(identity, seq))?;
                self.store.append_event(
                    self.session,
                    NewEvent::new(EventKind::Note, Kind::Message, &body).label(EFFECT_RECEIPT),
                )?;
            }
            state.last_result_seq = Some(seq);
            result_seq = seq;
            state.completed_operations += 1;
            if let Some(id) = new_job {
                if state.background.len() >= MAX_PENDING {
                    return Err(CoreError::Other("background receipt limit reached".into()));
                }
                let mut pending = operation.clone();
                pending.job = Some(id.into());
                pending.registry = jobs.map(rook_tools::jobs::Jobs::identity);
                state.background.push(pending);
            }
            // Persist phase intent before closing the operation receipt. A lost
            // owner before this point leaves an unknown side effect, never a
            // safely completed write with its phase silently missing.
            if let Some((rook, selected, target)) = phase {
                crate::phase_routing::edited(rook, self.session, selected, target)?;
            }
            Ok(())
        })?;
        Ok(result_seq)
    }

    pub(crate) fn background(&self, tool: &str, arguments: &str) -> Result<Background> {
        let id = ulid::Ulid::generate().to_string();
        self.update(|state| {
            if state.background.len() >= MAX_PENDING {
                return Err(CoreError::Other("background receipt limit reached".into()));
            }
            let seq = self.store.append_event(
                self.session,
                NewEvent::new(EventKind::Note, Kind::Message, arguments.as_bytes()).label(tool),
            )?;
            state.background.push(Operation {
                session: state.session.clone(),
                id: id.clone(),
                tool: tool.into(),
                arguments: rook_tools::elide_middle(arguments, PREVIEW),
                started_at: rook_store::now_unix(),
                call_seq: seq,
                may_have_effects: true,
                registry: None,
                job: Some(format!("harness:{id}")),
            });
            Ok(())
        })?;
        Ok(Background { store: self.store.clone(), session: self.session, id, done: false })
    }

    pub(crate) fn record_outcome(&self, outcome: &crate::agent::TurnOutcome) -> Result<()> {
        let _queue = crate::work::receipts::WRITING.lock().unwrap_or_else(|e| e.into_inner());
        self.update(|state| {
            let mut ledger = crate::turns::ledger(&self.store, self.session)?;
            if ledger.last_turn.as_deref() == Some(self.turn.as_str()) {
                return Ok(());
            }
            let mut messages = crate::message_queue::read_from(&self.store, self.session)?;
            if crate::agent::finished(&outcome.stopped) && state.unknown.is_empty() {
                for message in &mut messages {
                    if let Some(follow) = &mut message.follow_up
                        && follow.after == format!("turn.{}", state.completion_boundary())
                        && follow.reserved.is_none()
                    {
                        follow.ready = true;
                    }
                }
            }
            let summary = crate::turns::prepare(state, outcome, &mut ledger)?;
            let outcome = crate::persistence::encode(&(self.turn.as_str(), outcome))?;
            self.store.append_events_with_values(
                self.session,
                [
                    NewEvent::new(EventKind::Note, Kind::Message, &summary).label(crate::turns::LABEL),
                    NewEvent::new(EventKind::Note, Kind::Message, &outcome).label(crate::turns::RESULT),
                ],
                &[
                    (&format!("execution-outcome/{:032x}", self.session), &outcome),
                    (&crate::message_queue::key(self.session), &crate::persistence::encode(&messages)?),
                    (&crate::turns::key(self.session), &crate::persistence::encode(&ledger)?),
                ],
            )?;
            Ok(())
        })
    }

    pub(crate) fn finish(&self, status: &str, jobs: Option<&rook_tools::jobs::Jobs>) -> Result<bool> {
        let mut review = false;
        self.update(|state| {
            refresh(&self.store, &self.output_dir, self.session, state, jobs)?;
            if state.pending.is_some() {
                interrupt(state, false);
            } else {
                state.status = status.into();
            }
            review = !state.unknown.is_empty();
            if review {
                state.status = "needs_review".into();
            }
            Ok(())
        })?;
        ACTIVE
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&(self.store.root().to_path_buf(), self.session));
        crate::message_queue::followups::stopped(
            &self.store,
            self.session,
            &self.turn,
            if review { "needs_review" } else { status },
        )?;
        Ok(review)
    }
}

pub(crate) struct Background {
    store: Arc<Store>,
    session: u128,
    id: String,
    done: bool,
}

impl Background {
    pub(crate) fn finish(mut self, result: &str) -> Result<()> {
        let _active = ACTIVE.lock().unwrap_or_else(|e| e.into_inner());
        let mut state = load(&self.store, self.session)?
            .ok_or_else(|| CoreError::Other("execution receipt disappeared".into()))?;
        let Some(at) = state.background.iter().position(|p| p.id == self.id) else {
            return Err(CoreError::Other("background operation no longer owned by this process".into()));
        };
        let operation = state.background.remove(at);
        self.store.append_event(
            self.session,
            NewEvent::new(EventKind::Note, Kind::Message, result.as_bytes()).label(&operation.tool),
        )?;
        save(&self.store, self.session, &mut state)?;
        self.done = true;
        Ok(())
    }
}

impl Drop for Background {
    fn drop(&mut self) {
        if self.done {
            return;
        }
        let _active = ACTIVE.lock().unwrap_or_else(|e| e.into_inner());
        if let Ok(Some(mut state)) = load(&self.store, self.session)
            && let Some(at) = state.background.iter().position(|p| p.id == self.id)
        {
            let operation = state.background.remove(at);
            uncertain(&mut state, operation);
            if let Err(error) = save(&self.store, self.session, &mut state) {
                tracing::error!("background recovery receipt failed: {error}");
            }
        }
    }
}

fn refresh(
    store: &Store,
    output_dir: &std::path::Path,
    session: u128,
    state: &mut Execution,
    jobs: Option<&rook_tools::jobs::Jobs>,
) -> Result<()> {
    for operation in std::mem::take(&mut state.background) {
        if state.owner == *OWNER && operation.job.as_deref().is_some_and(|id| id.starts_with("harness:")) {
            state.background.push(operation);
            continue;
        }
        let job = operation.job.as_deref().and_then(|id| jobs.and_then(|jobs| jobs.get(id)));
        match job {
            Some(job)
                if state.owner == *OWNER
                    && operation.registry == jobs.map(rook_tools::jobs::Jobs::identity) =>
            {
                if job.exit_code.is_none() {
                    state.background.push(operation);
                } else if job.processes_stopped == Some(false) {
                    uncertain(state, operation);
                } else {
                    let body = serde_json::json!({"job":job.id,"exit_code":job.exit_code,"output":job.output,
                        "output_file":job.output_file,"output_complete":job.output_complete});
                    let seq = store.append_event(
                        session,
                        NewEvent::new(EventKind::ToolResult, Kind::Message, &serde_json::to_vec(&body)?)
                            .label("job"),
                    )?;
                    let meta = BTreeMap::from([
                        ("output_file".into(), body["output_file"].clone()),
                        ("output_complete".into(), body["output_complete"].clone()),
                    ]);
                    crate::results::register_capture(store, output_dir, session, seq, &meta)?;
                    state.last_result_seq = Some(seq);
                }
            }
            _ => uncertain(state, operation),
        }
    }
    Ok(())
}

impl Drop for Journal {
    fn drop(&mut self) {
        let mut active = ACTIVE.lock().unwrap_or_else(|e| e.into_inner());
        let identity = (self.store.root().to_path_buf(), self.session);
        if active.get(&identity) != Some(&self.turn) {
            return;
        }
        if let Ok(Some(mut state)) = load(&self.store, self.session)
            && state.turn == self.turn
            && state.status == "running"
        {
            interrupt(&mut state, false);
            if let Err(error) = save(&self.store, self.session, &mut state) {
                tracing::error!("could not persist interrupted execution: {error}");
            }
        }
        active.remove(&identity);
        drop(active);
        if let Err(error) = crate::message_queue::followups::stopped(
            &self.store,
            self.session,
            &self.turn,
            "interrupted; inspect session recovery before continuing",
        ) {
            tracing::warn!("could not record interrupted follow-up: {error}");
        }
    }
}

#[derive(Serialize, Deserialize)]
struct EvaluationCache {
    contract: String,
    entries: Vec<CachedCheck>,
}

#[derive(Serialize, Deserialize)]
struct CachedCheck {
    result: Option<crate::evaluation::Scored>,
    witness: String,
}

fn witness_hash(workspace: &std::path::Path, card: &crate::evaluation::Scorecard) -> Result<String> {
    Ok(rook_store::ObjectId::of(&crate::persistence::encode(&crate::evaluation::witness(workspace, card))?)
        .to_string())
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Mark {
    pub index: usize,
    pub done: bool,
}

pub(crate) fn apply_marks(plan: &str, marks: &[Mark]) -> std::result::Result<String, String> {
    let mut lines: Vec<_> = plan.lines().map(str::to_owned).collect();
    if lines.is_empty() || lines.len() > 32 || marks.is_empty() || marks.len() > lines.len() {
        return Err("supply one mark per changed step, numbered from 1".into());
    }
    let mut seen = [false; 32];
    for mark in marks {
        if mark.index == 0 || mark.index > lines.len() || seen[mark.index - 1] {
            return Err(format!("invalid or duplicate mark index {}", mark.index));
        }
        seen[mark.index - 1] = true;
        let line = &mut lines[mark.index - 1];
        if !line.starts_with("- [ ] ") && !line.starts_with("- [x] ") {
            return Err("malformed checklist line".into());
        }
        line.replace_range(3..4, if mark.done { "x" } else { " " });
    }
    Ok(lines.join("\n"))
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TaskEdit {
    pub turn: String,
    pub revision: u64,
    pub marks: Vec<Mark>,
}

/// Deliberately excludes prompt bodies, tool arguments, owners and child sessions.
#[derive(Debug, Serialize, Deserialize)]
pub struct TaskProgress {
    pub turn: String,
    pub status: String,
    pub revision: u64,
    pub steps: Vec<TaskStep>,
    #[serde(default)]
    pub evidence: TaskEvidence,
}
impl TaskProgress {
    /// An absent recovery flag from a legacy daemon is not clearance.
    pub fn review_state(&self) -> &'static str {
        if self.status == "needs_review"
            || self.evidence.review_required == Some(true)
            || !self.evidence.uncertain_calls.is_empty()
        {
            "required"
        } else if self.evidence.review_required == Some(false) {
            "none_recorded"
        } else {
            "unavailable"
        }
    }
}

#[derive(Clone, Copy, Default, PartialEq, Eq, Debug, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StepKind {
    #[default]
    Action,
    Requirement,
    Assumption,
}

impl StepKind {
    pub fn name(self) -> &'static str {
        match self {
            Self::Action => "action",
            Self::Requirement => "requirement",
            Self::Assumption => "assumption",
        }
    }
}

#[derive(Debug, Serialize, Deserialize)]
pub struct TaskStep {
    #[serde(default)]
    pub kind: StepKind,
    pub index: usize,
    pub step: String,
    pub done: bool,
}

/// A local inspection page omits unrelated prompts, plans and completed work.
#[derive(Debug, Serialize)]
pub struct ReviewPage {
    pub root: String,
    pub owners: Vec<ReviewOwner>,
    pub next: Option<String>,
}

#[derive(Debug, Serialize)]
pub struct ReviewOwner {
    pub session: String,
    pub workspace: String,
    pub status: String,
    pub unknown: Vec<Operation>,
}

/// Follow only delegation edges. Ordinary forks own separate receipts.
/// A cycle or excessive depth cannot safely identify a recovery boundary.
pub fn recovery_root<E: From<CoreError>>(
    session: u128,
    mut metadata: impl FnMut(u128) -> std::result::Result<rook_store::SessionMeta, E>,
) -> std::result::Result<u128, E> {
    let mut root = session;
    let mut visited = BTreeSet::new();
    while visited.len() < MAX_FAMILY && visited.insert(root) {
        let meta = metadata(root)?;
        match meta.parent {
            Some(parent) if meta.tags.iter().any(|tag| tag == "subtask") => root = parent,
            _ => return Ok(root),
        }
    }
    Err(CoreError::Other("cyclic or overly deep delegated session tree".into()).into())
}

impl Rook {
    /// Serialize with admission. An observer can annotate an incomplete
    /// turn, but cannot move the completion boundary or edit a live plan.
    pub fn edit_incomplete_tasks(&self, session: u128, edit: TaskEdit) -> Result<u64> {
        if !self.config.agent.turn_checklist {
            return Err(CoreError::Other("enable agent.turn_checklist before editing tasks".into()));
        }
        let active = ACTIVE.lock().unwrap_or_else(|e| e.into_inner());
        let mut state =
            load(&self.store, session)?.ok_or_else(|| CoreError::Other("no task execution".into()))?;
        if active.contains_key(&(self.store.root().to_path_buf(), session))
            || state.status != "incomplete"
            || state.turn != edit.turn
            || state.checklist_revision != edit.revision
            || state.pending.is_some()
            || !state.background.is_empty()
            || !state.unknown.is_empty()
            || self.related_review_required(session)?
        {
            return Err(CoreError::Other(
                "task changed or is not idle and incomplete. Read task_progress again".into(),
            ));
        }
        let plan = apply_marks(state.checklist.as_deref().unwrap_or_default(), &edit.marks)
            .map_err(CoreError::Other)?;
        if state.replace_checklist(plan)? {
            save(&self.store, session, &mut state)?;
        }
        Ok(state.checklist_revision)
    }

    pub fn task_progress(&self, session: u128) -> Result<Option<TaskProgress>> {
        let meta = self
            .store
            .get_session(session)?
            .ok_or_else(|| CoreError::NoSession(rook_store::format_session_id(session)))?;
        let Some(state) = load(&self.store, session)? else { return Ok(None) };
        let mut evidence = evidence::snapshot(&self.store, session, &state, meta.next_seq)?;
        // Project only the write gate. Never copy a related session's IDs,
        // arguments or results into this task's observer-visible evidence.
        if state.unknown.is_empty() {
            evidence.review_required = Some(self.related_review_required(session)?);
        }
        let mut steps = Vec::new();
        if let Some(plan) = state.checklist {
            for line in plan.lines() {
                let (done, step) = if let Some(text) = line.strip_prefix("- [x] ") {
                    (true, text)
                } else if let Some(text) = line.strip_prefix("- [ ] ") {
                    (false, text)
                } else {
                    return Err(CoreError::Other("invalid checklist line".into()));
                };
                steps.push(TaskStep {
                    kind: state.checklist_kinds.get(steps.len()).copied().unwrap_or_default(),
                    index: steps.len() + 1,
                    step: step.into(),
                    done,
                });
            }
        }
        Ok(Some(TaskProgress {
            evidence,
            turn: state.turn,
            status: state.status,
            revision: state.checklist_revision,
            steps,
        }))
    }
}

impl Rook {
    /// A long-lived host can observe a job exit between turns. Commit its
    /// receipt under the same lock as turn admission so restarting the host
    /// won't turn a known result into a lost-owner recovery prompt.
    pub fn reconcile_background_jobs(&self, session: u128, jobs: &rook_tools::jobs::Jobs) -> Result<bool> {
        let active = ACTIVE.lock().unwrap_or_else(|e| e.into_inner());
        if active.contains_key(&(self.store.root().to_path_buf(), session)) {
            return Ok(false);
        }
        let Some(mut state) = load(&self.store, session)? else { return Ok(true) };
        if state.owner != *OWNER || state.background.is_empty() {
            return Ok(true);
        }
        if state.background.iter().any(|op| {
            op.registry != Some(jobs.identity())
                && !op.job.as_deref().is_some_and(|id| id.starts_with("harness:"))
        }) {
            return Ok(true);
        }
        let before = state.background.len();
        refresh(&self.store, &self.output_dir, session, &mut state, Some(jobs))?;
        if state.background.len() != before {
            if !state.unknown.is_empty() {
                state.status = "needs_review".into();
            }
            save(&self.store, session, &mut state)?;
        }
        Ok(true)
    }

    /// Work's evaluator uses the same durable boundary as an agent tool call.
    pub fn evaluate_recorded(
        &self,
        session: u128,
        card: &crate::evaluation::Scorecard,
        before: &crate::evaluation::Witness,
        jobs: Option<&rook_tools::jobs::Jobs>,
    ) -> Result<crate::evaluation::Report> {
        if let Some(reason) = self.recovery_block(session)? {
            return Err(CoreError::Other(reason));
        }
        if card.checks.len() > 256 {
            return Err(CoreError::Other("work recovery supports at most 256 checks".into()));
        }
        let key = format!("evaluation/{session:032x}");
        let contract = rook_store::ObjectId::of(&crate::persistence::encode(&(card, before))?).to_string();
        let mut cache: EvaluationCache = crate::persistence::read_json(&self.store, &key)?
            .unwrap_or_else(|| EvaluationCache { contract: contract.clone(), entries: Vec::new() });
        if cache.contract != contract || cache.entries.len() > card.checks.len() {
            return Err(CoreError::Other("the saved evaluation uses a different scorecard or baseline; start a new work iteration to evaluate again".into()));
        }
        if cache.entries.iter().any(|entry| entry.result.is_none()) {
            return Err(CoreError::Other("a selected evaluation check has no saved result; resuming will not repeat it. Inspect the operation and start a new work run to evaluate again".into()));
        }
        let current_witness = witness_hash(&self.workspace, card)?;
        let previous: Vec<_> = cache
            .entries
            .iter()
            .filter_map(|entry| {
                let mut scored = entry.result.clone()?;
                if entry.witness != current_witness {
                    scored.touched.push(
                        "guarded files changed since this recorded check; the command was not repeated"
                            .into(),
                    );
                }
                Some(scored)
            })
            .collect();
        // Refused recovery data must not replace an execution or admit a task.
        let journal = Journal::start(self, session, jobs, false)?;
        journal.admit("Evaluate the work scorecard")?;
        let result = crate::evaluation::run_observed(&self.workspace, card, before, &previous, |progress| {
            match progress {
                crate::evaluation::CheckProgress::Starting(check) => {
                    // Persist the fact that this check was selected before its intent.
                    // Even a crash in this gap must not cause an automatic replay.
                    cache
                        .entries
                        .push(CachedCheck { result: None, witness: witness_hash(&self.workspace, card)? });
                    crate::persistence::save_json(&self.store, &key, &cache)?;
                    journal
                        .begin("harness:evaluation", &serde_json::to_string(check)?, true, false, jobs)
                        .map(|_| ())
                }
                crate::evaluation::CheckProgress::Completed(scored) => {
                    if let Some(entry) = cache.entries.last_mut() {
                        entry.result = Some(scored.clone());
                        entry.witness = witness_hash(&self.workspace, card)?;
                    }
                    // A crash after this flush may leave an unknown operation receipt,
                    // but after inspection the known check result is reused, never rerun.
                    crate::persistence::save_json(&self.store, &key, &cache)?;
                    journal.complete(&serde_json::to_string(scored)?, jobs, None)
                }
            }
        });
        journal.finish(if result.is_ok() { "evaluated" } else { "failed" }, jobs)?;
        result
    }

    /// A final answer saved before the caller could publish its own run summary.
    pub fn completed_turn(&self, session: u128) -> Result<Option<crate::agent::TurnOutcome>> {
        let Some(state) = load(&self.store, session)? else { return Ok(None) };
        if state.status == "running" {
            return Ok(None);
        }
        let Some((turn, outcome)): Option<(String, crate::agent::TurnOutcome)> =
            crate::persistence::read_json(&self.store, &format!("execution-outcome/{session:032x}"))?
        else {
            return Ok(None);
        };
        Ok((turn == state.turn).then_some(outcome))
    }

    fn delegation_root(&self, session: u128) -> Result<u128> {
        recovery_root(session, |id| {
            self.store.get_session(id)?.ok_or_else(|| CoreError::NoSession(rook_store::format_session_id(id)))
        })
    }

    fn delegated_ids(&self, session: u128) -> Result<BTreeSet<u128>> {
        let mut children = BTreeMap::<u128, Vec<u128>>::new();
        let mut found = false;
        for meta in self.store.list_sessions()? {
            found |= meta.id == session;
            if let Some(parent) = meta.parent
                && meta.tags.iter().any(|t| t == "subtask")
            {
                children.entry(parent).or_default().push(meta.id);
            }
        }
        if !found {
            return Err(CoreError::NoSession(rook_store::format_session_id(session)));
        }
        let mut family = BTreeSet::from([session]);
        let mut queue = vec![session];
        while let Some(parent) = queue.pop() {
            for child in children.remove(&parent).unwrap_or_default() {
                if family.insert(child) {
                    queue.push(child);
                }
            }
        }
        Ok(family)
    }

    /// Expose only the presence of a write barrier to a scoped chat viewer.
    /// A related operation may belong to another session or workspace.
    pub fn requires_local_review(&self, session: u128) -> Result<bool> {
        Ok(load(&self.store, session)?.is_some_and(|s| !s.unknown.is_empty())
            || self.related_review_required(session)?)
    }

    // Stop at the first blocker without retaining the other sessions' receipts.
    fn related_review_required(&self, session: u128) -> Result<bool> {
        for id in self.delegated_ids(self.delegation_root(session)?)? {
            if id != session && load(&self.store, id)?.is_some_and(|s| !s.unknown.is_empty()) {
                return Ok(true);
            }
        }
        Ok(false)
    }

    /// Local inspection uses the same boundary as the execution gate. Page
    /// by owner, so acknowledging one entry cannot shift later pages.
    pub fn review_page(&self, session: u128, after: Option<u128>) -> Result<ReviewPage> {
        let root = self.delegation_root(session)?;
        let mut page =
            ReviewPage { root: rook_store::format_session_id(root), owners: Vec::new(), next: None };
        for id in self.delegated_ids(root)? {
            if after.is_some_and(|cursor| id <= cursor) {
                continue;
            }
            let Some(state) = load(&self.store, id)? else { continue };
            if state.unknown.is_empty() {
                continue;
            }
            if page.owners.len() == 8 {
                page.next = page.owners.last().map(|o| o.session.clone());
                break;
            }
            let owner = rook_store::format_session_id(id);
            let meta = self.store.get_session(id)?.ok_or_else(|| CoreError::NoSession(owner.clone()))?;
            page.owners.push(ReviewOwner {
                session: owner,
                workspace: rook_tools::elide_middle(&meta.workspace, 4096),
                status: state.status,
                unknown: state.unknown,
            });
        }
        Ok(page)
    }

    /// Latest execution receipts for this session and its delegated descendants.
    pub fn execution(&self, session: u128) -> Result<Vec<Execution>> {
        let mut receipts = Vec::new();
        for id in self.delegated_ids(session)? {
            if let Some(state) = load(&self.store, id)?
                && (id == session
                    || state.status == "running"
                    || state.status == "interrupted"
                    || !state.background.is_empty()
                    || !state.unknown.is_empty())
            {
                receipts.push(state);
                if receipts.len() > MAX_FAMILY {
                    return Err(CoreError::Other(
                        "more than 256 unresolved related executions; inspect child sessions separately"
                            .into(),
                    ));
                }
            }
        }
        Ok(receipts)
    }

    /// A user records their inspection; this never claims the operation succeeded.
    pub fn acknowledge_operation(&self, session: u128, operation: &str, note: &str) -> Result<()> {
        if note.trim().is_empty() || note.len() > 4096 {
            return Err(CoreError::InvalidInspectionNote);
        }
        let _active = ACTIVE.lock().unwrap_or_else(|e| e.into_inner());
        let mut state = load(&self.store, session)?
            .ok_or_else(|| CoreError::RecoveryConflict("no execution receipt for this session".into()))?;
        if state.status == "running" {
            return Err(CoreError::RecoveryConflict(
                "stop the active turn before acknowledging an unknown operation".into(),
            ));
        }
        let Some(at) = state.unknown.iter().position(|p| p.id == operation) else {
            return Err(CoreError::RecoveryConflict(
                "that operation no longer needs acknowledgement; refresh the recovery report".into(),
            ));
        };
        let body = serde_json::json!({"operation":operation,"note":note,"meaning":"user reviewed the unknown result; this is not a success receipt"});
        self.log(session, EventKind::Note, "execution reviewed", &body.to_string())?;
        state.unknown.remove(at);
        if state.unknown.is_empty() && state.status == "needs_review" {
            state.status = "reviewed".into();
        }
        save(&self.store, session, &mut state)
    }

    pub(crate) fn recovery_block(&self, session: u128) -> Result<Option<String>> {
        // A resumed child also inherits unresolved work in its ancestor's family.
        let states = self.execution(self.delegation_root(session)?)?;
        let unknown: Vec<_> = states
            .iter()
            .filter(|s| !s.unknown.is_empty())
            .map(|s| format!("{}: {} unknown operation(s)", s.session, s.unknown.len()))
            .collect();
        Ok((!unknown.is_empty()).then(|| format!("Changes are paused because an interrupted execution has unknown results ({}). Read the files and recorded output to inspect what happened. A user must inspect `rook session recovery <session>` and acknowledge each operation with an inspection note before changes resume. Do not retry commands or delegate around this restriction.", unknown.join("; "))))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn engine(dir: &std::path::Path) -> Rook {
        Rook::from_parts(
            Store::open(dir.join("store")).unwrap(),
            crate::Config::default(),
            rook_skills::Environment::bare("linux", "x86_64", "0.10.0"),
            rook_skills::SkillIndex::default(),
            dir.into(),
        )
    }

    #[test]
    fn task_review_matches_the_delegation_gate_and_hides_other_sessions() {
        let dir = tempfile::tempdir().unwrap();
        let mut rook = engine(dir.path());
        rook.config.agent.turn_checklist = true;
        let root = rook.start_session("parent").unwrap();
        let branch = |parent, delegated| {
            let child = rook.start_session("private delegate").unwrap();
            rook.store
                .update_session(child, |meta| {
                    meta.parent = Some(parent);
                    if delegated {
                        meta.tags.push("subtask".into());
                    }
                })
                .unwrap();
            child
        };
        let child = branch(root, true);
        let sibling = branch(root, true);
        let nested = branch(child, true);
        let fork = branch(root, false);
        for id in [root, child, sibling, fork] {
            let journal = Journal::start(&rook, id, None, false).unwrap();
            journal.admit_prompt(&rook, "local", "local", "", None, None).unwrap();
            journal.change_checklist(None, None, |_| Ok("- [ ] verify".into())).unwrap();
            journal.finish("incomplete", None).unwrap();
        }
        let before = rook.task_progress(root).unwrap().unwrap();
        let writer = Journal::start(&rook, nested, None, false).unwrap();
        writer.admit_prompt(&rook, "private", "private task", "", None, None).unwrap();
        writer.begin("write_file", r#"{"path":"private.txt"}"#, true, false, None).unwrap();
        drop(writer);
        drop(rook);
        let mut rook = engine(dir.path());
        rook.config.agent.turn_checklist = true;
        for id in [root, child, sibling, fork] {
            let snapshot = rook.task_progress(id).unwrap().unwrap();
            let blocked = id != fork;
            assert_eq!(snapshot.review_state() == "required", blocked);
            assert_eq!(rook.recovery_block(id).unwrap().is_some(), blocked);
            assert_eq!(rook.requires_local_review(id).unwrap(), blocked);
            assert!(snapshot.evidence.uncertain_calls.is_empty());
            let json = serde_json::to_string(&snapshot).unwrap();
            assert!(!json.contains("private") && !json.contains(&rook_store::format_session_id(nested)));
        }
        let page = rook.review_page(sibling, None).unwrap();
        assert_eq!(page.root, rook_store::format_session_id(root));
        assert_eq!(page.owners.len(), 1);
        assert_eq!(page.owners[0].session, rook_store::format_session_id(nested));
        assert!(rook.review_page(fork, None).unwrap().owners.is_empty());
        let count = rook.store.list_sessions().unwrap().len();
        assert!(matches!(rook.fork_session(sibling, 0), Err(CoreError::RecoveryConflict(_))));
        assert_eq!(rook.store.list_sessions().unwrap().len(), count);
        let copy = rook.fork_session(child, 0).unwrap();
        assert!(!copy.tags.iter().any(|tag| tag == "subtask"));
        assert!(copy.tags.iter().any(|tag| tag == "rook:execution"));
        let inherited = rook.review_page(copy.id, None).unwrap();
        assert_eq!(inherited.owners[0].session, rook_store::format_session_id(copy.id));
        assert_eq!(inherited.owners[0].unknown[0].session, rook_store::format_session_id(nested));
        let edit = || TaskEdit {
            turn: before.turn.clone(),
            revision: before.revision,
            marks: vec![Mark { index: 1, done: true }],
        };
        assert!(rook.edit_incomplete_tasks(root, edit()).is_err());
        let op = load(&rook.store, nested).unwrap().unwrap().unknown[0].id.clone();
        assert!(rook.acknowledge_operation(root, &op, "wrong session").is_err());
        assert!(rook.requires_local_review(nested).unwrap());
        rook.acknowledge_operation(nested, &op, "file inspected").unwrap();
        for id in [root, child, sibling, nested, fork] {
            assert!(!rook.requires_local_review(id).unwrap());
        }
        assert_eq!(rook.task_progress(root).unwrap().unwrap().review_state(), "none_recorded");
        assert!(rook.requires_local_review(copy.id).unwrap());
        assert!(rook.fork_session(sibling, 0).is_ok());
        assert_eq!(rook.edit_incomplete_tasks(root, edit()).unwrap(), before.revision + 1);
    }

    #[test]
    fn fork_waits_for_related_effects_but_not_reads_or_unrelated_work() {
        let dir = tempfile::tempdir().unwrap();
        let rook = engine(dir.path());
        let root = rook.start_session("parent").unwrap();
        let sibling = rook.fork_for_subtask(root, "sibling").unwrap();
        let child = rook.fork_for_subtask(root, "child").unwrap();
        let nested = rook.fork_for_subtask(child, "nested").unwrap();
        let other = rook.start_session("unrelated").unwrap();
        let refuse = || {
            let count = rook.store.list_sessions().unwrap().len();
            let error = rook.fork_session(nested, 0).unwrap_err();
            assert!(matches!(error, CoreError::RecoveryConflict(_)));
            assert!(!error.to_string().contains("private"));
            assert_eq!(rook.store.list_sessions().unwrap().len(), count);
        };
        let writer = Journal::start(&rook, sibling, None, false).unwrap();
        writer.admit_prompt(&rook, "local", "private", "", None, None).unwrap();
        writer.begin("read_file", "private", false, false, None).unwrap();
        assert!(rook.fork_session(nested, 0).is_ok());
        writer.complete("ok", None, None).unwrap();
        writer.begin("run_command", "private", true, false, None).unwrap();
        refuse();
        assert!(rook.fork_session(other, 0).is_ok());
        let snapshot = rook.fork_session(root, 0).unwrap();
        assert!(rook.requires_local_review(snapshot.id).unwrap());
        writer.complete("ok", None, None).unwrap();
        assert!(rook.fork_session(nested, 0).is_ok());
        assert!(rook.requires_local_review(snapshot.id).unwrap());
        let job = writer.background("harness:job", "private").unwrap();
        writer.finish("end_turn", None).unwrap();
        refuse();
        job.finish("ok").unwrap();
        assert!(rook.fork_session(nested, 0).is_ok());
        let parent = Journal::start(&rook, root, None, false).unwrap();
        parent.admit_prompt(&rook, "local", "private", "", None, None).unwrap();
        let job = parent.background("harness:job", "private").unwrap();
        refuse();
        drop(job);
        drop(parent);
        refuse();
        let operation = rook.review_page(nested, None).unwrap().owners[0].unknown[0].id.clone();
        rook.acknowledge_operation(root, &operation, "observed once").unwrap();
        assert!(rook.fork_session(nested, 0).is_ok());
    }

    #[test]
    fn review_pages_survive_acknowledgement_and_exclude_prompts() {
        let dir = tempfile::tempdir().unwrap();
        let rook = engine(dir.path());
        let root = rook.start_session("parent").unwrap();
        for _ in 0..9 {
            let id = rook.start_session("subtask").unwrap();
            rook.store
                .update_session(id, |m| {
                    m.parent = Some(root);
                    m.tags.push("subtask".into());
                })
                .unwrap();
            let writer = Journal::start(&rook, id, None, false).unwrap();
            writer.admit_prompt(&rook, "local", "private prompt", "", None, None).unwrap();
            writer.begin("write_file", "{}", true, false, None).unwrap();
        }
        let page = rook.review_page(root, None).unwrap();
        assert_eq!(page.owners.len(), 8);
        assert!(!serde_json::to_string(&page).unwrap().contains("private prompt"));
        let cursor = rook_store::parse_session_id(page.next.as_deref().unwrap()).unwrap();
        let last = page.owners.last().unwrap();
        rook.acknowledge_operation(cursor, &last.unknown[0].id, "checked").unwrap();
        let rest = rook.review_page(root, Some(cursor)).unwrap();
        assert_eq!(rest.owners.len(), 1);
        assert!(rest.next.is_none());
        assert!(!page.owners.iter().any(|item| item.session == rest.owners[0].session));
    }

    #[test]
    fn fork_stays_guarded_if_copying_bookmarks_fails() {
        let dir = tempfile::tempdir().unwrap();
        let rook = engine(dir.path());
        let root = rook.start_session("parent").unwrap();
        let writer = Journal::start(&rook, root, None, false).unwrap();
        writer.admit_prompt(&rook, "local", "goal", "", None, None).unwrap();
        writer.begin("write_file", "{}", true, false, None).unwrap();
        drop(writer);
        rook.store.kv_set(&format!("bookmarks/{root:032x}"), b"invalid").unwrap();
        assert!(rook.fork_session(root, 0).is_err());
        drop(rook);
        let rook = engine(dir.path());
        let copy = rook.store.list_sessions().unwrap().into_iter().find(|m| m.parent == Some(root)).unwrap();
        assert!(rook.requires_local_review(copy.id).unwrap());
        assert!(copy.tags.iter().any(|tag| tag == "rook:execution"));
    }

    #[test]
    fn task_review_rejects_cyclic_delegation() {
        let dir = tempfile::tempdir().unwrap();
        let rook = engine(dir.path());
        let id = rook.start_session("cycle").unwrap();
        rook.store
            .update_session(id, |m| {
                m.parent = Some(id);
                m.tags.push("subtask".into());
            })
            .unwrap();
        assert!(rook.recovery_block(id).is_err());
    }

    #[test]
    fn task_review_outlives_the_goal_without_exposing_its_operations() {
        let dir = tempfile::tempdir().unwrap();
        let rook = engine(dir.path());
        let session = rook.start_session("review").unwrap();
        let first = Journal::start(&rook, session, None, false).unwrap();
        first.admit_prompt(&rook, "first", "private request", "", None, None).unwrap();
        first.begin("write_file", r#"{"path":"private.txt"}"#, true, false, None).unwrap();
        drop(first);
        let prior = rook.task_progress(session).unwrap().unwrap();
        assert_eq!(prior.review_state(), "required");
        assert_eq!(prior.evidence.uncertain_calls.len(), 1);
        drop(rook);
        let rook = engine(dir.path());
        let next = Journal::start(&rook, session, None, false).unwrap();
        assert_eq!(rook.task_progress(session).unwrap().unwrap().review_state(), "required");
        next.admit_prompt(&rook, "next", "other task", "", None, None).unwrap();
        let view = rook.task_progress(session).unwrap().unwrap();
        assert_ne!(view.evidence.goal_event, prior.evidence.goal_event);
        assert!(view.evidence.uncertain_calls.is_empty());
        assert_eq!(view.review_state(), "required");
        assert!(view.evidence.reminder().unwrap().contains("operator review"));
        assert!(!serde_json::to_string(&view).unwrap().contains("private"));
        assert!(next.begin("write_file", "{}", true, false, None).is_err());
        drop(next);
        let op = load(&rook.store, session).unwrap().unwrap().unknown[0].id.clone();
        rook.acknowledge_operation(session, &op, "file inspected").unwrap();
        assert_eq!(rook.task_progress(session).unwrap().unwrap().review_state(), "none_recorded");
    }

    #[test]
    fn a_file_operation_cannot_close_before_its_phase_state_is_durable() {
        let dir = tempfile::tempdir().unwrap();
        let rook = engine(dir.path());
        let session = rook.start_session("phase receipt").unwrap();
        let journal = Journal::start(&rook, session, None, false).unwrap();
        journal.admit("write a file").unwrap();
        journal.begin("write_file", "{}", true, false, None).unwrap();
        let phase_key = format!("model-phase/{session:032x}");
        let mut oversized = vec![b' '; 16385];
        oversized[..2].copy_from_slice(b"[]");
        assert!(oversized.len() > 16384);
        assert!(serde_json::from_slice::<serde_json::Value>(&oversized).is_ok());
        rook.store.kv_set(&phase_key, &oversized).unwrap();
        let error = journal
            .complete_with_phase("write succeeded", None, None, Some((&rook, "analysis", "implementation")))
            .unwrap_err();
        assert!(error.to_string().contains("exceeds"), "{error}");
        let state = load(&rook.store, session).unwrap().unwrap();
        assert!(state.pending.is_some(), "failed phase persistence leaves the operation open");
        assert_eq!(state.completed_operations, 0);
        drop(journal);
        assert!(
            rook.recovery_block(session).unwrap().is_some(),
            "lost ownership remains an unknown side effect"
        );
        let successful = rook.start_session("durable phase receipt").unwrap();
        let journal = Journal::start(&rook, successful, None, false).unwrap();
        journal.admit("write a file").unwrap();
        journal.begin("write_file", "{}", true, false, None).unwrap();
        let seq = journal
            .complete_with_phase("write succeeded", None, None, Some((&rook, "analysis", "implementation")))
            .unwrap();
        let state = load(&rook.store, successful).unwrap().unwrap();
        assert!(state.pending.is_none());
        assert_eq!(state.last_result_seq, Some(seq));
        assert!(crate::phase_routing::implementing(&rook, successful, "analysis", "implementation").unwrap());
        assert_eq!(rook.store.events(successful, seq, 1).unwrap()[0].record.kind, EventKind::ToolResult);
        assert_eq!(
            rook.store.events(successful, seq + 1, 1).unwrap()[0].record.label,
            crate::phase_routing::LABEL
        );
    }

    #[test]
    fn saved_outcomes_are_bounded_before_completion_reads_and_recovery() {
        let dir = tempfile::tempdir().unwrap();
        let rook = engine(dir.path());
        let session = rook.start_session("outcome reader bound").unwrap();
        let journal = Journal::start(&rook, session, None, false).unwrap();
        journal.admit("a completed task").unwrap();
        // Omit newer optional fields to exercise legacy outcome defaults.
        let outcome: crate::agent::TurnOutcome = serde_json::from_value(serde_json::json!({
            "steps":1, "stopped":"end_turn", "reply":"saved 🙂", "input_tokens":0,
            "output_tokens":0, "cached_tokens":0, "tools_called":[], "skills_loaded":[],
            "skills_written":[], "facts_learned":[], "facts_forgotten":[],
            "delegated":[], "compactions":0
        }))
        .unwrap();
        journal.record_outcome(&outcome).unwrap();
        journal.finish("end_turn", None).unwrap();
        drop(journal);
        let outcome_key = format!("execution-outcome/{session:032x}");
        let mut bytes = rook.store.kv_get(&outcome_key).unwrap().unwrap();
        bytes.resize(crate::persistence::MAX_JSON_BYTES, b' ');
        rook.store.kv_set(&outcome_key, &bytes).unwrap();
        assert_eq!(rook.completed_turn(session).unwrap().unwrap().reply, outcome.reply);
        bytes.push(b' ');
        assert!(bytes.len() > crate::persistence::MAX_JSON_BYTES);
        assert!(serde_json::from_slice::<(String, crate::agent::TurnOutcome)>(&bytes).is_ok());
        rook.store.kv_set(&outcome_key, &bytes).unwrap();
        let execution = rook.store.kv_get(&key(session)).unwrap().unwrap();
        let error = rook.completed_turn(session).unwrap_err();
        assert!(error.to_string().contains("exceeds 8388608 bytes"), "{error}");
        assert_eq!(rook.store.kv_get(&key(session)).unwrap().unwrap(), execution);
        bytes.pop();
        rook.store.kv_set(&outcome_key, &bytes).unwrap();
        let target = crate::message_queue::followups::target(&rook, session).unwrap().unwrap();
        crate::message_queue::followups::submit(
            &rook,
            session,
            &target,
            rook_proto::work::Steer { id: "reserved".into(), text: "next task".into() },
        )
        .unwrap();
        let (followup, _) = Journal::reserve_follow_up(&rook, session).unwrap().unwrap();
        followup.record_outcome(&outcome).unwrap();
        // A killed process cannot run Drop's explicit blocked-receipt write.
        // Retain its original reservation while releasing this test's owner.
        let queue_key = crate::message_queue::key(session);
        let reservation = rook.store.kv_get(&queue_key).unwrap().unwrap();
        drop(followup);
        rook.store.kv_set(&queue_key, &reservation).unwrap();
        bytes = rook.store.kv_get(&outcome_key).unwrap().unwrap();
        bytes.resize(crate::persistence::MAX_JSON_BYTES + 1, b' ');
        assert!(bytes.len() > crate::persistence::MAX_JSON_BYTES);
        rook.store.kv_set(&outcome_key, &bytes).unwrap();
        let (recovered, _) = Journal::reserve_follow_up(&rook, session).unwrap().unwrap();
        assert!(recovered.resumed, "the real resume path retains the outcome owner");
        let execution = rook.store.kv_get(&key(session)).unwrap().unwrap();
        let error = recovered.recovered_outcome().unwrap_err();
        assert!(error.to_string().contains("exceeds 8388608 bytes"), "{error}");
        assert_eq!(rook.store.kv_get(&key(session)).unwrap().unwrap(), execution);
        assert_eq!(rook.store.kv_get(&outcome_key).unwrap().unwrap(), bytes);
    }

    #[test]
    fn refused_evaluation_cache_does_not_replace_execution_or_admit_another_task() {
        let dir = tempfile::tempdir().unwrap();
        let rook = engine(dir.path());
        let session = rook.start_session("evaluation reader bound").unwrap();
        let card = crate::evaluation::Scorecard::default();
        let before = crate::evaluation::witness(&rook.workspace, &card);
        let contract =
            rook_store::ObjectId::of(&crate::persistence::encode(&(&card, &before)).unwrap()).to_string();
        let cache = EvaluationCache { contract, entries: Vec::new() };
        let cache_key = format!("evaluation/{session:032x}");
        let mut bytes = serde_json::to_vec(&cache).unwrap();
        bytes.resize(crate::persistence::MAX_JSON_BYTES, b' ');
        rook.store.kv_set(&cache_key, &bytes).unwrap();
        rook.evaluate_recorded(session, &card, &before, None).unwrap();
        bytes.push(b' ');
        assert!(bytes.len() > crate::persistence::MAX_JSON_BYTES);
        assert!(serde_json::from_slice::<EvaluationCache>(&bytes).is_ok());
        rook.store.kv_set(&cache_key, &bytes).unwrap();
        let execution = rook.store.kv_get(&key(session)).unwrap().unwrap();
        let events = rook.store.events(session, 0, 100).unwrap().len();
        let error = rook.evaluate_recorded(session, &card, &before, None).unwrap_err();
        assert!(error.to_string().contains("exceeds 8388608 bytes"), "{error}");
        assert_eq!(rook.store.kv_get(&key(session)).unwrap().unwrap(), execution);
        assert_eq!(rook.store.events(session, 0, 100).unwrap().len(), events);
        assert_eq!(rook.store.kv_get(&cache_key).unwrap().unwrap(), bytes);
    }

    #[test]
    fn concurrent_prompt_admission_has_one_event_and_a_durable_matching_receipt() {
        let dir = tempfile::tempdir().unwrap();
        let rook = engine(dir.path());
        let session = rook.start_session("prompt reservation").unwrap();
        let journal = Journal::start(&rook, session, None, false).unwrap();
        assert!(load(&rook.store, session).unwrap().unwrap().prompt.is_none());
        rook.log(session, EventKind::Note, "hook", "setup before admission").unwrap();
        let barrier = std::sync::Barrier::new(2);
        let (one, two) = std::thread::scope(|scope| {
            let admit = || {
                barrier.wait();
                journal
                    .admit_prompt(&rook, "redacted preview", "original 🙂 prompt", "", None, None)
                    .unwrap()
                    .0
            };
            let one = scope.spawn(admit);
            let two = scope.spawn(admit);
            (one.join().unwrap(), two.join().unwrap())
        });
        assert_eq!(one, two);
        assert_eq!(one, 1, "a hook note occupies the reservation's original sequence");
        assert!(journal.admit_prompt(&rook, "other", "different prompt", "", None, None).is_err());
        assert!(
            journal.admit_prompt(&rook, "other", "original 🙂 prompt", "other label", None, None).is_err()
        );
        let state = load(&rook.store, session).unwrap().unwrap();
        assert_eq!(state.task, "redacted preview");
        assert_eq!(state.prompt.unwrap().seq, one);
        assert_eq!(rook.store.not_on_disk_yet(), 0);
        drop(journal);
        drop(rook);
        let rook = engine(dir.path());
        let state = load(&rook.store, session).unwrap().unwrap();
        assert_eq!(state.status, "interrupted");
        let admission = state.prompt.unwrap();
        let events = rook.store.events(session, 0, 100).unwrap();
        assert_eq!(events.iter().filter(|e| e.record.kind == EventKind::UserMessage).count(), 1);
        let event = events.iter().find(|e| e.seq == admission.seq).unwrap();
        assert_eq!(admission.body, event.record.body.to_string());
        assert_eq!(rook.store.get(&event.record.body).unwrap(), "original 🙂 prompt".as_bytes());
    }

    #[test]
    fn an_old_execution_cannot_admit_into_its_replacement() {
        let dir = tempfile::tempdir().unwrap();
        let rook = engine(dir.path());
        let session = rook.start_session("ownership").unwrap();
        let old = Journal::start(&rook, session, None, false).unwrap();
        old.finish("failed", None).unwrap();
        let current = Journal::start(&rook, session, None, false).unwrap();
        assert!(old.admit_prompt(&rook, "stale", "stale", "", None, None).is_err());
        assert!(load(&rook.store, session).unwrap().unwrap().prompt.is_none());
        assert!(rook.store.events(session, 0, 100).unwrap().is_empty());
        current.admit_prompt(&rook, "current", "current", "", None, None).unwrap();
        let state = load(&rook.store, session).unwrap().unwrap();
        assert_eq!(state.turn, current.turn);
        let mut legacy = serde_json::to_value(state).unwrap();
        legacy.as_object_mut().unwrap().remove("prompt");
        legacy.as_object_mut().unwrap().remove("continuation");
        legacy.as_object_mut().unwrap().remove("stop_receipts");
        let legacy = serde_json::from_value::<Execution>(legacy).unwrap();
        assert!(legacy.prompt.is_none());
        assert!(legacy.continuation.is_none());
        assert!(legacy.stop_receipts.is_empty());
        assert_eq!(legacy.completion_boundary(), legacy.turn);
    }

    #[test]
    fn identified_stop_receipts_survive_replacement_and_reopen_without_reapplication() {
        let dir = tempfile::tempdir().unwrap();
        let rook = engine(dir.path());
        let session = rook.start_session("Stop receipts").unwrap();
        let first = Journal::start(&rook, session, None, false).unwrap();
        let commit = |key: &str, bytes: &[u8]| {
            rook.store.kv_update_session_values(session, &[(key, bytes)])?;
            rook.store.flush()?;
            Ok(())
        };
        assert!(
            stop_identified(&rook, session, first.turn(), "stop-1", |_, _| {
                Err(CoreError::Other("commit failed".into()))
            })
            .is_err()
        );
        assert!(load(&rook.store, session).unwrap().unwrap().stop_receipts.is_empty());
        assert!(!stop_identified(&rook, session, first.turn(), "stop-1", commit).unwrap());
        first.finish("cancelled", None).unwrap();
        let second = Journal::start(&rook, session, None, false).unwrap();
        assert!(stop_identified(&rook, session, first.turn(), "stop-1", |_, _| panic!("reapplied")).unwrap());
        assert!(
            stop_identified(&rook, session, second.turn(), "stop-1", |_, _| panic!("reapplied")).is_err()
        );
        assert!(stop_identified(&rook, session, first.turn(), "new-stop", |_, _| panic!("stale")).is_err());
        second.finish("cancelled", None).unwrap();
        drop(first);
        drop(second);
        drop(rook);
        let rook = engine(dir.path());
        assert!(
            stop_identified(
                &rook,
                session,
                &load(&rook.store, session).unwrap().unwrap().stop_receipts[0].turn,
                "stop-1",
                |_, _| panic!("reapplied after reopen")
            )
            .unwrap()
        );
    }

    #[test]
    fn ordinary_stop_receipts_rotate_without_disabling_stop_for_long_sessions() {
        let dir = tempfile::tempdir().unwrap();
        let rook = engine(dir.path());
        let session = rook.start_session("bounded Stops").unwrap();
        let journal = Journal::start(&rook, session, None, false).unwrap();
        let mut state = load(&rook.store, session).unwrap().unwrap();
        state.stop_receipts = (0..MAX_STOP_RECEIPTS)
            .map(|n| StopReceipt { id: format!("stop-{n}"), turn: journal.turn().into() })
            .collect();
        save(&rook.store, session, &mut state).unwrap();
        assert!(
            stop_identified(&rook, session, journal.turn(), "stop-0", |_, _| panic!("reapplied")).unwrap()
        );
        journal.finish("cancelled", None).unwrap();
        let next = Journal::start(&rook, session, None, false).unwrap();
        assert!(
            !stop_identified(&rook, session, next.turn(), "new-stop", |key, bytes| {
                rook.store.kv_update_session_values(session, &[(key, bytes)])?;
                rook.store.flush()?;
                Ok(())
            })
            .unwrap()
        );
        let state = load(&rook.store, session).unwrap().unwrap();
        assert_eq!(state.stop_receipts.len(), MAX_STOP_RECEIPTS);
        assert!(!state.stop_receipts.iter().any(|receipt| receipt.id == "stop-0"));
        assert!(state.stop_receipts.iter().any(|receipt| receipt.id == "new-stop"));
        assert!(
            stop_identified(&rook, session, next.turn(), "new-stop", |_, _| panic!("reapplied")).unwrap()
        );
        assert!(
            stop_identified(&rook, session, journal.turn(), "stop-0", |_, _| panic!("old turn")).is_err()
        );
    }
}
