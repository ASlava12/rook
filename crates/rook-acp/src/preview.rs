//! Negotiated ACP v1 previews. Child controls follow the runtime's allowlist.
use super::{Peer, protocol};
use rook_core::Rook;
use rook_core::agent::{
    Progress,
    observe::{Event, Observer},
};
use rook_llm::Delta;
use std::collections::HashMap;
use std::sync::{Arc, Mutex};

const MAX_CHILDREN: usize = 1024;
const MAX_DISPLAY_BYTES: usize = 64 * 1024;

pub(super) fn restricted(rook: &Rook, session: &str) -> Result<bool, protocol::Error> {
    let Some(id) = rook_store::parse_session_id(session) else { return Ok(false) };
    let meta = rook.store.get_session(id).map_err(|error| protocol::Error::internal(error.to_string()))?;
    Ok(meta.is_some_and(|meta| meta.tags.iter().any(|tag| tag == "subtask")))
}

pub(super) fn prefix(text: &str, limit: usize) -> &str {
    let mut end = text.len().min(limit);
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    &text[..end]
}

#[derive(Default)]
struct Inbox {
    // At most one outstanding message. Keep the sequence after delivery so
    // retransmission cannot repeat an instruction within this delegation.
    input: Option<String>,
    sequence: u64,
    heard: u64,
}
impl Inbox {
    fn push(&mut self, p: &serde_json::Value) -> bool {
        let text = p["text"].as_str().unwrap_or("").trim();
        if self.heard != self.sequence
            || self.sequence >= 32
            || p["sequence"].as_u64() != Some(self.sequence + 1)
            || text.is_empty()
            || text.len() > 4096
        {
            return false;
        }
        self.input = Some(text.to_owned());
        self.sequence += 1;
        true
    }
    fn take(&mut self) -> Option<(u64, String)> {
        Some((self.sequence, self.input.take()?))
    }
    fn acknowledge(&mut self, id: u64) -> bool {
        if self.input.is_some() || self.sequence != id || self.heard >= id {
            return false;
        }
        self.heard = id;
        true
    }
}
struct Child {
    inbox: Inbox,
    listening: bool,
    cancel: Option<tokio::sync::oneshot::Sender<()>>,
    parent: u128,
    turn: String,
    message: u64,
    streaming: u8,
    started: u64,
    finished: u64,
    state: serde_json::Value,
}

pub(super) struct Preview {
    rook: Arc<Rook>,
    peer: Arc<Peer>,
    root: u128,
    pub(super) allow_child_stop: bool,
    pub(super) allow_child_input: bool,
    pub(super) tool_previews: bool,
    steering: Option<(String, Mutex<Inbox>)>,
    pub(super) child_results: bool,
    subagents: bool,
    compaction: bool,
    children: Mutex<HashMap<u128, Child>>,
}
pub(super) fn mask_result(mut text: String, secrets: &[String]) -> String {
    for secret in secrets {
        if !secret.is_empty() {
            text = text.replace(secret, "[redacted]");
        }
    }
    text
}

// A delta can list all 32 changes before the saved snapshot. Bound this
// header separately from the rows and the human-readable result preview.
fn checklist(text: &str) -> Option<(Option<u64>, serde_json::Value)> {
    let (version, snapshot, read) =
        if text.starts_with("revision ") || text.starts_with("plan delta revision ") {
            let (header, snapshot) = text.split_once('\n')?;
            if header.len() > 384 {
                return None;
            }
            let revision = header
                .strip_prefix("revision ")
                .or_else(|| header.strip_prefix("plan delta revision ")?.split_once(", ").map(|(r, _)| r))?;
            (
                Some(revision.parse::<u64>().ok()?),
                snapshot,
                header.starts_with("revision ") && snapshot.starts_with("- ["),
            )
        } else {
            (None, text, false)
        };
    if snapshot.len() > 4096 {
        return None;
    }
    let mut lines = snapshot.lines();
    // plan {} returns the saved revision and rows without a write receipt.
    let left = if read {
        None
    } else {
        Some(
            lines
                .next()?
                .strip_prefix("plan kept, ")?
                .strip_suffix(" step(s) left:")?
                .parse::<usize>()
                .ok()?,
        )
    };
    let mut remaining = 0;
    let mut rows = Vec::new();
    for line in lines {
        let (done, step) = if let Some(step) = line.strip_prefix("- [x] ") {
            (true, step)
        } else {
            remaining += 1;
            (false, line.strip_prefix("- [ ] ")?)
        };
        if rows.len() == 32 || step.trim().is_empty() {
            return None;
        }
        rows.push(serde_json::json!({"done":done,"step":step}));
    }
    (!rows.is_empty() && left.is_none_or(|n| n == remaining)).then_some((version, rows.into()))
}

// Keep both the start of the response and diagnostics at the end. Only
// verified text results qualify, never the model's arguments or reasoning.
pub(super) fn attach_result(
    update: &mut serde_json::Value,
    seq: u64,
    tool: &str,
    text: &str,
    secrets: &[String],
) {
    let safe = mask_result(text.to_owned(), secrets);
    let snapshot = match tool {
        "team_tasks" => Some(safe.as_str()),
        "delegate" | "subagents" => safe.strip_prefix("rook-team-v1 ").and_then(|s| s.lines().next()),
        _ => None,
    };
    if update["update"]["status"] == "completed"
        && let Some(data) = snapshot.filter(|s| s.len() <= 64 * 1024)
        && let Ok(board) = serde_json::from_str::<serde_json::Value>(data)
        && board["tasks"].as_array().is_some_and(|tasks| tasks.len() <= 32)
    {
        update["update"]["_meta"]["rook"]["teamBoard"] = board;
    }
    if tool == rook_core::agent::PLAN
        && update["update"]["status"] == "completed"
        && let Some((revision, steps)) = checklist(&safe)
    {
        let meta = &mut update["update"]["_meta"]["rook"];
        meta["checklist"] = steps;
        if let Some(revision) = revision {
            meta["checklistRevision"] = revision.into();
        }
    }
    let meta = &mut update["update"]["_meta"]["rook"];
    meta["resultSeq"] = seq.into();
    let safe = if meta.get("teamBoard").is_some() && tool != "team_tasks" {
        safe.split_once('\n').map(|(_, report)| report.to_owned()).unwrap_or_default()
    } else {
        safe
    };
    meta["resultPreview"] = if safe.len() <= 4096 {
        safe.into()
    } else {
        let head = prefix(&safe, 1360);
        let tail = &safe[prefix(&safe, safe.len() - 2700).len()..];
        format!("{head}\n[…]\n{tail}").into()
    };
}

// Keep identifiers, environment names and MCP addresses out of the envelope.
pub(super) fn attach_facts(
    meta: &mut serde_json::Value,
    changes: bool,
    details: Option<&rook_core::transcript::ToolDetails>,
) {
    use rook_core::transcript::ToolResultDetails;
    use serde_json::json;
    if changes {
        meta["savedChanges"] = true.into();
    }
    if let Some(details) = details {
        meta["facts"] = match &details.result {
            ToolResultDetails::Command { exit_code, timed_out, running, .. } => {
                json!({"type":"command","exitCode":exit_code,"timedOut":timed_out,"running":running})
            }
            ToolResultDetails::Search { matches, files_scanned, complete } => {
                json!({"type":"search","matches":matches,"files":files_scanned,"complete":complete})
            }
            ToolResultDetails::Mcp { text_blocks, resource_blocks, unsupported_blocks, images, .. } => {
                json!({"type":"mcp","texts":text_blocks,"resources":resource_blocks,"unsupported":unsupported_blocks,"images":images.len()})
            }
        };
    }
}

// A native workspace reports an owned receipt in its structured envelope.
// Only expose a link. NativeInspect rechecks ownership and workspace identity.
pub(super) fn attach_native(update: &mut serde_json::Value, event: &rook_store::Event, text: &str) {
    use serde_json::{Value, json};
    if event.record.label != "ssh_workspace" || event.record.kind != rook_store::EventKind::ToolResult {
        return;
    }
    let Some(Ok(report)) = serde_json::Deserializer::from_str(text).into_iter::<Value>().next() else {
        return;
    };
    let row = &report["receipt"];
    let obs = &report["observation"];
    let Some(call) = row["call"].as_str().filter(|s| rook_store::parse_session_id(s).is_some()) else {
        return;
    };
    // The local undo ledger deliberately records an unfinished mutation as
    // unknown. A matching remote observation still confirms a background start.
    let started = row["kind"] == "run"
        && row["background"] == true
        && row["status"] == "unknown"
        && obs["status"] == "running"
        && obs["execution"]["background"] == true
        && obs["execution"]["started"] == true;
    if obs["owner"] != rook_store::format_session_id(event.session)
        || obs["call"] != call
        || (!started && obs["status"] != row["status"])
        || obs["kind"] != row["kind"]
        || row["kind"] != report["operation"]
    {
        return;
    }
    let meta = &mut update["update"]["_meta"]["rook"];
    match row["kind"].as_str() {
        Some("edit" | "write") if row["status"] == "applied" => meta["nativeChange"] = call.into(),
        Some("run") if started => {
            meta["facts"] = json!({"type":"command","running":true});
        }
        Some("run") if row["status"] == "applied" && obs["execution"]["quiet"] == true => {
            let execution = &obs["execution"];
            meta["facts"] = json!({"type":"command","exitCode":execution["code"].as_i64(),
                "timedOut":execution["timed_out"]==true,"interrupted":execution["interrupted"]==true});
        }
        _ => {}
    }
}

impl Preview {
    pub(super) fn tool_done(
        &self,
        session: u128,
        name: &str,
        seq: Option<u64>,
        id: &str,
        failed: bool,
    ) -> serde_json::Value {
        let mut update = protocol::tool_call_done(&rook_store::format_session_id(session), id, failed);
        let server = &self.rook.config.server;
        if self.tool_previews
            && let Some(seq) = seq
            && let Ok(events) =
                self.rook.store.events_bounded(session, seq, 1, server.chat_queue_bytes.min(65536))
            && let Some(event) = events.first()
            && event.seq == seq
            && event.record.kind == rook_store::EventKind::ToolResult
            && event.record.label == name
        {
            let meta = &mut update["update"]["_meta"]["rook"];
            meta["resultSeq"] = seq.into();
            meta["resultObject"] = event.record.body.to_hex().into();
            if let Ok((changes, details)) = self.rook.tool_annotations(event) {
                attach_facts(meta, changes.is_some(), details.as_ref());
            }
            if let Ok(bytes) =
                super::history::admitted_body(&self.rook, event, server.acp_history_body_bytes.min(1 << 20))
                && let Ok(text) = std::str::from_utf8(&bytes)
            {
                attach_native(&mut update, event, text);
                attach_result(&mut update, seq, name, text, &super::setup::secrets(&self.rook));
            }
        }
        update
    }

    pub fn new(rook: Arc<Rook>, peer: Arc<Peer>, root: u128, subagents: bool, compaction: bool) -> Self {
        Self {
            allow_child_input: false,
            tool_previews: false,
            steering: None,
            child_results: false,
            allow_child_stop: false,
            rook,
            peer,
            root,
            subagents,
            compaction,
            children: Mutex::new(HashMap::new()),
        }
    }
    fn update(&self, session: u128, update: serde_json::Value) {
        self.peer.notify(
            "session/update",
            serde_json::json!({
                "sessionId": rook_store::format_session_id(session), "update": update,
            }),
        );
    }
    fn association(&self, parent: u128, child: u128, state: serde_json::Value) {
        self.update(parent, serde_json::json!({
            "sessionUpdate":"subagent_update", "sessionId":rook_store::format_session_id(child), "state":state,
        }));
    }
    fn announce(&self, parent: u128, child: u128, task: &str, running: bool) {
        if !self.subagents {
            return;
        }
        let mut children = self.children.lock().unwrap_or_else(|e| e.into_inner());
        if child == self.root || child == parent || (parent != self.root && !children.contains_key(&parent)) {
            self.peer.closed.notify_one();
            return;
        }
        if let Some(known) = children.get(&child) {
            if known.parent != parent {
                self.peer.closed.notify_one();
            }
            return;
        }
        if children.len() >= MAX_CHILDREN {
            self.peer.closed.notify_one();
            return;
        }
        children.insert(
            child,
            Child {
                cancel: None,
                inbox: Inbox::default(),
                listening: running && self.allow_child_input,
                parent,
                turn: rook_store::format_session_id(rook_store::new_session_id()),
                message: 0,
                streaming: 0,
                started: 0,
                finished: 0,
                state: serde_json::json!({"state":if running {"running"} else {"unknown"}}),
            },
        );
        // The association precedes every child-addressed event/request. The
        // Only a live delegation can register a stop handle after this announcement.
        self.update(
            parent,
            serde_json::json!({
                "sessionUpdate":"subagent_update", "sessionId":rook_store::format_session_id(child),
                "title":prefix(task.lines().next().unwrap_or(task), 256),
                "description":prefix(task, 1024),
                "capabilities":{},
                "state":{"state":if running {"running"} else {"unknown"}},
            }),
        );
        if running {
            let shown =
                prefix(task, MAX_DISPLAY_BYTES.min(self.peer.outbound.byte_limit().saturating_sub(1024) / 6));
            self.update(parent,serde_json::json!({
                "sessionUpdate":"session_message","messageId":format!("assign_{}",rook_store::format_session_id(child)),
                "senderSessionId":rook_store::format_session_id(parent),"recipientSessionId":rook_store::format_session_id(child),
                "content":[{"type":"text","text":shown}],
                "_meta":{"rook":{"taskTruncated":shown.len() != task.len(),"savedSession":rook_store::format_session_id(child)}},
            }));
        }
    }
    fn known(&self, session: u128) -> bool {
        session == self.root || self.children.lock().unwrap_or_else(|e| e.into_inner()).contains_key(&session)
    }
    pub fn action(&self, session: &str) -> Action<'_> {
        let child = rook_store::parse_session_id(session);
        if let Some(child) = child {
            self.child_state(child, "requires_action");
        }
        Action { preview: self, child }
    }
    pub fn approval_id(&self, session: &str, tool: &str) -> String {
        let children = self.children.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(child) = rook_store::parse_session_id(session).and_then(|id| children.get(&id))
            && child.finished < child.started
        {
            return format!("{}:call_{}", child.turn, child.finished);
        }
        format!("approval_{}", prefix(tool, 256))
    }
    fn child_state(&self, child: u128, state: &str) {
        let mut children = self.children.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(known) = children.get_mut(&child) {
            known.state = serde_json::json!({"state":state});
            self.association(known.parent, child, known.state.clone());
        }
    }
    fn child_progress(&self, session: u128, workspace: &std::path::Path, progress: &Progress<'_>) {
        let mut children = self.children.lock().unwrap_or_else(|e| e.into_inner());
        let Some(child) = children.get_mut(&session) else {
            return;
        };
        match progress {
            Progress::Turn { id } => {
                child.turn = prefix(id, 128).into();
                child.streaming = 0;
                child.message = 0;
                child.started = 0;
                child.finished = 0;
                child.state = serde_json::json!({"state":"running"});
                self.association(child.parent, session, child.state.clone());
            }
            Progress::Delta(Delta::Text(text) | Delta::Reasoning(text)) => {
                let kind = if matches!(progress, Progress::Delta(Delta::Text(_))) { 2 } else { 1 };
                if child.streaming != kind {
                    child.streaming = kind;
                    child.message += 1;
                }
                let message = format!("{}:msg_{}", child.turn, child.message);
                self.narrative_to(session, text, &message, kind == 1, (kind == 2).then_some(child.parent));
            }
            Progress::Delta(Delta::ToolCall(call)) => {
                child.streaming = 0;
                let id = format!("{}:call_{}", child.turn, child.started);
                child.started += 1;
                self.peer.notify(
                    "session/update",
                    protocol::tool_call(
                        &rook_store::format_session_id(session),
                        &id,
                        prefix(&call.name, 256),
                        prefix(&rook_core::calls::doing(&call.name, Some(&call.arguments), workspace), 1024),
                        protocol::tool_kind(&call.name),
                    ),
                );
            }
            Progress::ToolDone { name, failed, result_seq } => {
                let id = format!("{}:call_{}", child.turn, child.finished);
                child.finished += 1;
                self.peer.notify("session/update", self.tool_done(session, name, *result_seq, &id, *failed));
            }
            Progress::Context { used, size } => self.peer.notify(
                "session/update",
                protocol::usage_update(&rook_store::format_session_id(session), *used, *size),
            ),
            _ => {}
        }
    }
    pub fn narrative(&self, session: u128, text: &str, message: &str, thought: bool) {
        self.narrative_to(session, text, message, thought, None);
    }
    fn narrative_to(&self, session: u128, text: &str, message: &str, thought: bool, recipient: Option<u128>) {
        let id = rook_store::format_session_id(session);
        // Reserve JSON overhead before copying either root or child text.
        let limit = ((self.peer.outbound.byte_limit().saturating_sub(1024)) / 6).clamp(512, 32768);
        let mut left = text;
        while !left.is_empty() {
            let part = prefix(left, limit);
            let update = if let Some(parent) = recipient {
                serde_json::json!({"sessionId":id,"update":{
                    "sessionUpdate":"session_message_chunk","messageId":message,
                    "senderSessionId":id,"recipientSessionId":rook_store::format_session_id(parent),
                    "content":{"type":"text","text":part},
                }})
            } else if thought {
                protocol::agent_thought_chunk(&id, part, message)
            } else {
                protocol::agent_message_chunk(&id, part, message)
            };
            self.peer.notify("session/update", update);
            left = &left[part.len()..];
        }
    }
    pub fn enable_steering(&mut self) {
        let token = rook_store::format_session_id(rook_store::new_session_id());
        let inbox = Inbox::default();
        self.steering_status(&token, &inbox);
        self.steering = Some((token, Mutex::new(inbox)));
    }
    fn steering_status(&self, token: &str, inbox: &Inbox) {
        self.peer.notify(
            "_rook/steering",
            serde_json::json!({
                "sessionId":rook_store::format_session_id(self.root),
                "turn":token,"queued":inbox.sequence,"received":inbox.heard,
            }),
        );
    }
    pub fn steer(&self, p: &serde_json::Value) -> bool {
        let Some((token, inbox)) = &self.steering else { return false };
        if p["turn"].as_str() != Some(token.as_str()) {
            return false;
        }
        let mut inbox = inbox.lock().unwrap_or_else(|e| e.into_inner());
        if !inbox.push(p) {
            return false;
        }
        self.steering_status(token, &inbox);
        true
    }
    fn input_status(&self, id: u128, child: &Child) {
        self.update(
            child.parent,
            serde_json::json!({
                "sessionUpdate":"subagent_update","sessionId":rook_store::format_session_id(id),
                "state":child.state,"_meta":{"rook":{"messageChild":child.listening,
                    "queued":child.inbox.sequence,"received":child.inbox.heard}}
            }),
        );
    }
    pub fn message_child(&self, p: &serde_json::Value) -> bool {
        let Some(id) = p["childId"].as_str().and_then(rook_store::parse_session_id) else { return false };
        let mut children = self.children.lock().unwrap_or_else(|e| e.into_inner());
        let Some(child) = children.get_mut(&id) else { return false };
        if !child.listening || !child.inbox.push(p) {
            return false;
        }
        self.input_status(id, child);
        true
    }
    pub fn cancel_child(&self, id: &str) -> bool {
        let Some(child) = rook_store::parse_session_id(id) else { return false };
        let mut children = self.children.lock().unwrap_or_else(|e| e.into_inner());
        children
            .get_mut(&child)
            .and_then(|c| {
                c.listening = false;
                c.inbox.input = None;
                c.cancel.take()
            })
            .is_some_and(|tx| tx.send(()).is_ok())
    }

    pub fn snapshot(&self) {
        let children = self.children.lock().unwrap_or_else(|e| e.into_inner());
        let mut queue = std::collections::VecDeque::from([self.root]);
        while let Some(parent) = queue.pop_front() {
            for (&id, child) in children.iter().filter(|(_, child)| child.parent == parent) {
                self.update(parent,serde_json::json!({
                    "sessionUpdate":"subagent_update","sessionId":rook_store::format_session_id(id),"capabilities":{},
                    "state":child.state,
                }));
                queue.push_back(id);
            }
        }
    }
    fn compaction(&self, session: u128, id: &str, status: &str, summary: Option<&str>, error: Option<&str>) {
        if !self.known(session) {
            return;
        }
        if !self.compaction {
            self.peer.notify(
                "session/update",
                protocol::agent_thought_chunk(
                    &rook_store::format_session_id(session),
                    &format!("[context compaction: {status}]\n"),
                    &format!("compact_{id}"),
                ),
            );
            return;
        }
        let mut update =
            serde_json::json!({"sessionUpdate":"compaction_update", "compactionId":id, "status":status});
        if let Some(summary) = summary {
            let maximum = MAX_DISPLAY_BYTES.min(self.peer.outbound.byte_limit().saturating_sub(1024) / 6);
            let shown = prefix(summary, maximum);
            update["summary"] = serde_json::json!([{"type":"text", "text":shown}]);
            if shown.len() != summary.len() {
                update["_meta"] = serde_json::json!({"rook": {"summaryTruncated":true, "savedSession":rook_store::format_session_id(session)}});
            }
        }
        if let Some(error) = error {
            update["error"] = prefix(error, 512).into();
        }
        self.update(session, update);
    }

    pub fn recover(&self) -> rook_core::Result<bool> {
        // Restore only bounded metadata and completed compactions. Child history
        // replay is best-effort in this RFD; do not replay opaque provider state.
        let mut queue = std::collections::VecDeque::from([self.root]);
        let mut visited = std::collections::HashSet::new();
        let mut pages = 0;
        let mut truncated = false;
        let mut compactions = 0;
        // Leave capacity for root history and metadata even with many children.
        let mut result_bytes = (self.peer.outbound.byte_limit() / 12).min(256 * 1024);
        while let Some(parent) = queue.pop_front() {
            if visited.contains(&parent) {
                continue;
            }
            if visited.len() >= 64 {
                truncated = true;
                break;
            }
            visited.insert(parent);
            if self.compaction {
                let meta = self.rook.store.get_session(parent)?.ok_or_else(|| {
                    rook_core::CoreError::Other("session disappeared during ACP recovery".into())
                })?;
                truncated |= meta.next_seq > 128;
                for event in self.rook.store.events(parent, meta.next_seq.saturating_sub(128), 128)? {
                    if event.record.kind != rook_store::EventKind::Compaction {
                        continue;
                    }
                    if compactions >= 32 {
                        truncated = true;
                        break;
                    }
                    compactions += 1;
                    let Some(stat) = self.rook.store.stat_object(&event.record.body)? else {
                        continue;
                    };
                    // The core's configured summary cap is at most 1 MiB. JSON
                    // escaping may take six bytes per admitted source byte.
                    const MAX_RECORD: usize = 6 * 1024 * 1024 + 8192;
                    if stat.size_raw > MAX_RECORD as u64 {
                        self.compaction(
                            parent,
                            &format!("saved_{}_{}", rook_store::format_session_id(parent), event.seq),
                            "completed",
                            None,
                            None,
                        );
                        continue;
                    }
                    let body = self.rook.store.get_range(&event.record.body, 0, MAX_RECORD)?;
                    let Ok(body) = serde_json::from_slice::<serde_json::Value>(&body) else {
                        continue;
                    };
                    let id = body["compaction_id"]
                        .as_str()
                        .filter(|id| rook_store::parse_session_id(id).is_some())
                        .map(str::to_owned)
                        .unwrap_or_else(|| {
                            format!("saved_{}_{}", rook_store::format_session_id(parent), event.seq)
                        });
                    self.compaction(parent, &id, "completed", body["summary"].as_str(), None);
                }
            }
            if !self.subagents {
                continue;
            }
            let mut query = rook_core::branches::Query::default();
            loop {
                if pages >= 128 {
                    truncated = true;
                    break;
                }
                pages += 1;
                let page = rook_core::branches::page(&self.rook, parent, &query)?;
                for node in page.children.iter().filter(|node| node.delegated) {
                    if self.children.lock().unwrap_or_else(|e| e.into_inner()).len() >= 63 {
                        truncated = true;
                        break;
                    }
                    let Some(child) = rook_store::parse_session_id(&node.id) else {
                        continue;
                    };
                    self.announce(parent, child, &node.title, false);
                    if let Some(outcome) = self.rook.completed_turn(child)? {
                        if self.child_results {
                            let shown = prefix(&outcome.reply, result_bytes.min(32768));
                            result_bytes -= shown.len();
                            truncated |= shown.len() < outcome.reply.len();
                            self.narrative_to(child, shown, "saved-result", false, Some(parent));
                        }
                        self.association(
                            parent,
                            child,
                            serde_json::json!({"state":"idle", "stopReason":child_stop(&outcome.stopped)}),
                        );
                    } else if self.child_results
                        && let Some(meta) = self.rook.store.get_session_limited(child, 64 * 1024)?
                        && self.rook.store.events(child, meta.next_seq.saturating_sub(8), 8)?.iter().any(
                            |e| {
                                e.record.kind == rook_store::EventKind::Note
                                    && e.record.label == "delegation.cancelled"
                            },
                        )
                    {
                        self.association(
                            parent,
                            child,
                            serde_json::json!({"state":"idle","stopReason":"cancelled"}),
                        );
                    }
                    if queue.len() < 64 {
                        queue.push_back(child);
                    } else {
                        truncated = true;
                    }
                }
                let Some(next) = page.next else {
                    break;
                };
                query.after = Some(next);
            }
        }
        Ok(truncated)
    }
}

pub(super) struct Action<'a> {
    preview: &'a Preview,
    child: Option<u128>,
}
impl Drop for Action<'_> {
    fn drop(&mut self) {
        if let Some(child) = self.child {
            self.preview.child_state(child, "running");
        }
    }
}

fn child_stop(reason: &str) -> &str {
    match reason {
        "max_steps" => "max_turn_requests",
        "stop" => "end_turn",
        other => other,
    }
}
impl Observer for Preview {
    fn take_instruction(&self, session: u128) -> Option<(u64, String)> {
        if session == self.root {
            return self.steering.as_ref()?.1.lock().unwrap_or_else(|e| e.into_inner()).take();
        }
        if !self.allow_child_input {
            return None;
        }
        let mut children = self.children.lock().unwrap_or_else(|e| e.into_inner());
        let child = children.get_mut(&session)?;
        child.inbox.take()
    }
    fn instruction_received(&self, session: u128, id: u64) {
        if session == self.root {
            if let Some((token, inbox)) = &self.steering {
                let mut inbox = inbox.lock().unwrap_or_else(|e| e.into_inner());
                if inbox.acknowledge(id) {
                    self.steering_status(token, &inbox);
                }
            }
            return;
        }
        let mut children = self.children.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(child) = children.get_mut(&session)
            && child.inbox.acknowledge(id)
        {
            self.input_status(session, child);
        }
    }
    fn child_cancellation(&self, child: u128) -> Option<tokio::sync::oneshot::Receiver<()>> {
        let mut children = self.children.lock().unwrap_or_else(|e| e.into_inner());
        let known = children.get_mut(&child)?;
        if known.listening {
            self.input_status(child, known);
        }
        if !self.allow_child_stop {
            return None;
        }
        let (tx, rx) = tokio::sync::oneshot::channel();
        known.cancel = Some(tx);
        self.update(
            known.parent,
            serde_json::json!({
                "sessionUpdate":"subagent_update","sessionId":rook_store::format_session_id(child),
                "state":known.state, "_meta":{"rook":{"cancelChild":true}}
            }),
        );
        Some(rx)
    }

    fn observe(&self, event: Event<'_>) {
        match event {
            Event::ModelQueued { .. }
            | Event::ModelStarted { .. }
            | Event::ModelRetry { .. }
            | Event::ToolOutput { .. } => {}
            Event::ChildStarted { parent, child, task } => self.announce(parent, child, task, true),
            Event::ChildEnded { child, result } => {
                let mut children = self.children.lock().unwrap_or_else(|e| e.into_inner());
                let Some(known) = children.get_mut(&child) else {
                    return;
                };
                let state = match result {
                    None => serde_json::json!({"state":"unknown"}),
                    Some(Ok(reason)) => serde_json::json!({"state":"idle", "stopReason":child_stop(reason)}),
                    Some(Err(_)) => serde_json::json!({"state":"idle", "stopReason":"error",
                        "error":{"code":-32603,"message":"Child turn failed; inspect its saved session."}}),
                };
                known.cancel = None;
                known.listening = false;
                known.inbox.input = None;
                known.state = state;
                self.association(known.parent, child, known.state.clone());
            }
            Event::Progress { session, workspace, progress } if session != self.root => {
                self.child_progress(session, workspace, progress)
            }
            Event::Progress { .. } => {}
            Event::CompactionStarted { session, id } => {
                self.compaction(session, &rook_store::format_session_id(id), "in_progress", None, None)
            }
            Event::CompactionEnded { session, id, result } => match result {
                None => self.compaction(session, &rook_store::format_session_id(id), "cancelled", None, None),
                Some(Ok((_, summary))) => self.compaction(
                    session,
                    &rook_store::format_session_id(id),
                    "completed",
                    Some(summary),
                    None,
                ),
                Some(Err(_)) => self.compaction(
                    session,
                    &rook_store::format_session_id(id),
                    "failed",
                    None,
                    Some("Compaction failed; inspect the saved session."),
                ),
            },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    struct Fixture {
        preview: Preview,
        frames: rook_core::delivery::Receiver,
        _dirs: (tempfile::TempDir, tempfile::TempDir),
    }
    #[test]
    fn escaped_team_handoffs_fit_the_snapshot_and_keep_bounded_previews() {
        let tasks: Vec<_> = (1..=32)
            .map(|id| {
                serde_json::json!({
                    "id":id, "after":[], "done":false, "title":"\\".repeat(240), "note":"\\".repeat(384)
                })
            })
            .collect();
        let data = serde_json::json!({"revision":96,"name":"release","tasks":tasks}).to_string();
        assert!(data.len() > 32768);
        let mut u = protocol::tool_call_done("s", "c", false);
        attach_result(&mut u, 2, "team_tasks", &data, &[]);
        let meta = &u["update"]["_meta"]["rook"];
        assert_eq!(meta["teamBoard"]["tasks"].as_array().unwrap().len(), 32);
        assert!(meta["resultPreview"].as_str().unwrap().len() <= 4096);
    }
    #[test]
    fn large_plan_delta_keeps_all_rows_under_the_preview_cap() {
        let steps: Vec<_> = (0..32)
            .map(|i| {
                let width = 111 + usize::from(i < 25);
                let name = if i == 0 { "secret123".to_owned() } else { format!("step{i}") };
                format!("{name:.<width$}")
            })
            .collect();
        let body = steps.iter().map(|s| format!("- [x] {s}")).collect::<Vec<_>>().join("\n");
        assert_eq!(body.len(), 3800);
        let marks = (1..=32).map(|i| format!("{i}=done")).collect::<Vec<_>>().join(", ");
        let result = format!("plan delta revision 2, 0 left: {marks}\nplan kept, 0 step(s) left:\n{body}");
        assert!(result.len() > 4096);
        let mut u = protocol::tool_call_done("s", "c", false);
        attach_result(&mut u, 2, "plan", &result, &["secret123".into()]);
        let meta = &u["update"]["_meta"]["rook"];
        let rows = meta["checklist"].as_array().expect("missing plan snapshot");
        assert_eq!(rows.len(), 32);
        assert_eq!(meta["checklistRevision"], 2);
        for (row, step) in rows.iter().zip(steps) {
            assert_eq!(row["step"], step.replace("secret123", "[redacted]"));
            assert_eq!(row["done"], true);
        }
        assert!(meta["resultPreview"].as_str().unwrap().len() <= 4096);
        assert!(!u.to_string().contains("secret123"));
    }

    #[test]
    fn only_a_saved_successful_plan_can_publish_progress() {
        let list = "plan kept, 1 step(s) left:\n- [x] done\n- [ ] secret123";
        for (name, failed) in [("plan", true), ("run_command", false), ("plan", false)] {
            let mut u = protocol::tool_call_done("s", "c", failed);
            attach_result(&mut u, 2, name, list, &["secret123".into()]);
            let rows = &u["update"]["_meta"]["rook"]["checklist"];
            assert_eq!(rows.is_array(), name == "plan" && !failed);
            assert!(!u.to_string().contains("secret123"));
        }
        let (version, rows) = checklist(list).unwrap();
        assert_eq!(version, None);
        for text in [
            format!("revision 1\n{list}"),
            format!("plan delta revision 1, 1 left: 1=done\n{list}"),
            "revision 1\n- [x] done\n- [ ] secret123".into(),
        ] {
            assert_eq!(checklist(&text), Some((Some(1), rows.clone())));
        }
        assert!(checklist("revision 1\n- [x] done\nbad").is_none());
        assert!(checklist(&format!("plan delta revision 1, {}\n{list}", "x".repeat(385))).is_none());
        assert!(checklist(&format!("revision 1\n- [ ] {}", "a".repeat(4096))).is_none());
        assert!(checklist(&list.replace("1 step", "2 step")).is_none());
        assert!(checklist(&format!("{list}\ntruncated")).is_none());
    }

    #[test]
    fn result_preview_is_bounded_and_masks_credentials_before_clipping() {
        let mut update = protocol::tool_call_done("s", "c", true);
        let text = format!("secret123 {} ошибка secret123", "ы".repeat(4096));
        attach_result(&mut update, 10, "run_command", &text, &["secret123".into()]);
        let meta = &update["update"]["_meta"]["rook"];
        let result = meta["resultPreview"].as_str().unwrap();
        assert!(result.len() <= 4096 && result.contains("[…]") && result.ends_with("ошибка [redacted]"));
        assert!(!result.contains("secret123"));
        assert_eq!(meta["resultSeq"], 10);
        assert_eq!(update["update"]["status"], "failed");
    }

    fn fixture() -> Fixture {
        let store = tempfile::tempdir().unwrap();
        let workspace = tempfile::tempdir().unwrap();
        let rook = Rook::from_parts(
            rook_store::Store::open(store.path()).unwrap(),
            Default::default(),
            rook_skills::Environment::bare("linux", "x86_64", "0.1.0"),
            Default::default(),
            workspace.path().to_owned(),
        );
        let (sender, frames) = rook_core::delivery::channel(4096, 4 * 1024 * 1024);
        let peer = Arc::new(Peer::new(sender, Arc::new(tokio::sync::Notify::new())));
        Fixture {
            preview: Preview::new(Arc::new(rook), peer, 1, true, true),
            frames,
            _dirs: (store, workspace),
        }
    }
    #[test]
    fn ssh_facts_require_an_owned_result_and_confirmed_completion() {
        use rook_store::{EventKind, Kind, NewEvent, format_session_id};
        use serde_json::json;
        let f = fixture();
        let host = &f.preview.rook;
        let id = host.start_session("native").unwrap();
        let seq = host
            .store
            .append_event(
                id,
                NewEvent::new(EventKind::ToolResult, Kind::ToolResult, b"result").label("ssh_workspace"),
            )
            .unwrap();
        let event = host.store.events(id, seq, 1).unwrap().pop().unwrap();
        let call = format_session_id(123);
        let mut report = json!({"operation":"run","receipt":{"kind":"run","call":call,"status":"applied","exit_code":null},
            "observation":{"call":call,"kind":"run","owner":format_session_id(id),"status":"applied",
            "execution":{"quiet":true,"code":17,"stdout":"exit 0"}}});
        let facts = |v: &serde_json::Value| {
            let mut u = protocol::tool_call_done("s", "c", true);
            attach_native(&mut u, &event, &v.to_string());
            u["update"]["_meta"]["rook"]["facts"].clone()
        };
        assert_eq!(facts(&report)["exitCode"], 17);
        report["observation"]["execution"]["quiet"] = false.into();
        assert!(facts(&report).is_null());
        report["observation"]["status"] = "running".into();
        report["receipt"]["status"] = "unknown".into();
        assert!(facts(&report).is_null());
        report["observation"]["execution"] = json!({"background":true,"started":true,"quiet":false});
        report["receipt"]["background"] = true.into();
        assert_eq!(facts(&report), json!({"type":"command","running":true}));
        report["observation"]["owner"] = format_session_id(id + 1).into();
        assert!(facts(&report).is_null());
    }

    #[tokio::test]
    async fn output_stream_is_scoped_to_saved_results_in_the_delegation_tree() {
        use rook_store::{EventKind, Kind, NewEvent, ObjectId, SessionMeta, format_session_id};
        let mut f = fixture();
        let host = &f.preview.rook;
        let text = "а🙂".repeat(13000);
        for id in 1..=4 {
            let mut meta = SessionMeta::new(id, "", host.workspace.display().to_string(), 0);
            if id > 1 {
                meta.parent = Some(1);
            }
            if id == 2 || id == 4 {
                meta.tags.push("subtask".into());
            }
            host.store.create_session(&meta).unwrap();
            let kind = if id == 4 { EventKind::Reasoning } else { EventKind::ToolResult };
            host.store.append_event(id, NewEvent::new(kind, Kind::ToolResult, text.as_bytes())).unwrap();
        }
        let params = |owner| serde_json::json!({"sessionId":format_session_id(1),"owner":format_session_id(owner),"seq":0,"object":ObjectId::of(text.as_bytes()).to_hex()});
        for owner in [3, 4] {
            assert!(crate::tool_output::stream(host.clone(), &f.preview.peer, params(owner)).await.is_err());
        }
        let mut part = params(2);
        part["part"] = "changes".into();
        assert!(crate::tool_output::stream(host.clone(), &f.preview.peer, part).await.is_err());
        let receipt = crate::tool_output::stream(host.clone(), &f.preview.peer, params(2)).await.unwrap();
        assert_eq!(receipt["bytes"], text.len());
        let mut collected = String::new();
        while collected.len() < text.len() {
            let frame = tokio::time::timeout(std::time::Duration::from_secs(2), f.frames.recv())
                .await
                .unwrap()
                .unwrap();
            let v: serde_json::Value = serde_json::from_str(&frame.text).unwrap();
            assert_eq!(v["method"], "_rook/tool_output");
            assert_eq!(v["params"]["offset"], collected.len());
            collected.push_str(v["params"]["text"].as_str().unwrap());
        }
        assert_eq!(collected, text);
    }

    #[tokio::test]
    async fn steering_is_negotiated_per_prompt_and_acknowledged_after_delivery() {
        let mut f = fixture();
        let p = &mut f.preview;
        let mut msg = serde_json::json!({"turn":"old","sequence":1,"text":"next"});
        assert!(!p.steer(&msg));
        p.enable_steering();
        assert!(!p.steer(&msg));
        msg["turn"] = p.steering.as_ref().unwrap().0.clone().into();
        assert!(p.steer(&msg));
        p.instruction_received(1, 1);
        assert!(!p.steer(&msg));
        assert_eq!(p.take_instruction(2), None);
        assert_eq!(p.take_instruction(1), Some((1, "next".into())));
        msg["sequence"] = 2.into();
        assert!(!p.steer(&msg));
        p.instruction_received(1, 1);
        assert!(p.steer(&msg));
        p.enable_steering();
        msg["sequence"] = 1.into();
        assert!(!p.steer(&msg));
        assert_eq!(p.take_instruction(1), None);
    }
    #[tokio::test]
    async fn directed_input_is_scoped_and_ordered() {
        let mut f = fixture();
        f.preview.allow_child_input = true;
        let preview = &f.preview;
        preview.announce(1, 2, "first", true);
        preview.announce(1, 3, "second", true);
        let mut p =
            serde_json::json!({"childId":rook_store::format_session_id(2),"sequence":1,"text":"only here"});
        assert!(preview.message_child(&p));
        assert!(!preview.message_child(&p));
        assert_eq!(preview.take_instruction(1), None);
        assert_eq!(preview.take_instruction(3), None);
        assert_eq!(preview.take_instruction(2), Some((1, "only here".into())));
        assert_eq!(preview.take_instruction(2), None);
        p["sequence"] = 2.into();
        assert!(!preview.message_child(&p));
        preview.instruction_received(2, 1);
        assert!(preview.message_child(&p));
        preview.cancel_child(&rook_store::format_session_id(2));
        assert_eq!(preview.take_instruction(2), None);
    }
    #[tokio::test]
    async fn duplicate_child_announcements_are_idempotent_but_reparenting_and_cycles_close_observation() {
        for invalid in [(1, 3), (3, 1), (2, 2), (99, 4)] {
            let mut f = fixture();
            f.preview.announce(1, 2, "child", false);
            f.preview.announce(2, 3, "grandchild", false);
            f.frames.recv().await.unwrap();
            f.frames.recv().await.unwrap();
            f.preview.announce(1, 2, "duplicate", true);
            tokio::select! {
                biased;
                event = f.frames.recv() => panic!("duplicate announcement: {}",event.unwrap().text),
                _ = std::future::ready(()) => {}
            }
            f.preview.announce(invalid.0, invalid.1, "invalid association", true);
            tokio::select! {
                biased;
                _ = f.preview.peer.closed.notified() => {},
                _ = std::future::ready(()) => panic!("invalid relation was accepted: {invalid:?}")
            }
            assert_eq!(f.preview.children.lock().unwrap().len(), 2);
        }
    }
    #[tokio::test]
    async fn a_live_child_bound_closes_the_view_and_future_stop_reasons_survive() {
        let mut f = fixture();
        for child in 2..=MAX_CHILDREN as u128 + 1 {
            f.preview.announce(1, child, "child", true);
        }
        assert_eq!(f.preview.children.lock().unwrap().len(), MAX_CHILDREN);
        f.preview.announce(1, MAX_CHILDREN as u128 + 2, "excess", true);
        tokio::select! {
            biased;
            _ = f.preview.peer.closed.notified() => {},
            _ = std::future::ready(()) => panic!("child capacity was not enforced")
        }
        for _ in 0..MAX_CHILDREN * 2 {
            f.frames.recv().await.unwrap();
        }
        f.preview.observe(Event::ChildEnded { child: 2, result: Some(Ok("future_stop_reason")) });
        let frame: serde_json::Value = serde_json::from_str(&f.frames.recv().await.unwrap().text).unwrap();
        assert_eq!(frame["params"]["update"]["state"]["stopReason"], "future_stop_reason");
    }
}
