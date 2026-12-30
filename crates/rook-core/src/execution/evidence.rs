//! A bounded projection of the existing task journal. Never infer success from
//! model text, tool output, checklist marks or the presence of a tool call.
use super::{Execution, Result};
use rook_store::{Event, EventKind, Store};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ResultKind {
    FileChange,
    Command,
    Inspection,
    Delegation,
    Other,
}

impl ResultKind {
    pub fn name(self) -> &'static str {
        match self {
            Self::FileChange => "file_change",
            Self::Command => "command",
            Self::Inspection => "inspection",
            Self::Delegation => "delegation",
            Self::Other => "other",
        }
    }

    fn classify(label: &str) -> Option<Self> {
        use crate::completion::Activity;
        Some(match label {
            crate::agent::PLAN
            | crate::results::READ_RESULT
            | crate::agent::request_reader::TOOL
            | crate::session_recall::TOOL => return None,
            "write_file" | "edit_file" | "apply_patch" | "delete_file" | "move_file" => Self::FileChange,
            "run_command" | "run" | "shell" => Self::Command,
            crate::agent::DELEGATE | "subagents" => Self::Delegation,
            _ if matches!(Activity::NoAction.observe(label), Activity::Inspection) => Self::Inspection,
            _ => Self::Other,
        })
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TaskResult {
    pub result_id: u64,
    pub kind: ResultKind,
    /// Only dispatch status. A completed dispatch is not proof of the user's goal.
    pub failed: Option<bool>,
}
impl TaskResult {
    pub fn status(&self) -> &'static str {
        match self.failed {
            Some(false) => "returned",
            Some(true) => "failed",
            None => "unknown",
        }
    }
}

#[derive(Default, Debug, Clone, Serialize, Deserialize)]
pub struct TaskEvidence {
    pub goal_event: Option<u64>,
    pub results: Vec<TaskResult>,
    pub uncertain_calls: Vec<u64>,
    /// Recovery gate, independent of the sample. Task progress includes related delegations.
    /// None means an older daemon provided no such information.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub review_required: Option<bool>,
    pub partial: bool,
}

impl TaskEvidence {
    pub(crate) fn reminder(&self) -> Option<String> {
        if self.results.is_empty() && self.uncertain_calls.is_empty() && self.review_required != Some(true) {
            return None;
        }
        let rows = self
            .results
            .iter()
            .map(|r| format!("#{} {} {}", r.result_id, r.kind.name(), r.status()))
            .collect::<Vec<_>>()
            .join(", ");
        let mut text = format!(
            "Saved task result IDs (sample, newest first): {rows}. Dispatch status only. Verify outputs before claiming success or repeating work."
        );
        if !self.uncertain_calls.is_empty() {
            text.push_str(&format!(
                " Unknown side effects at call events {:?}. Inspect the actual state before any retry.",
                self.uncertain_calls
            ));
        }
        if self.review_required == Some(true) {
            text.push_str(
                " Unresolved effects in this session require operator review before changes resume.",
            );
        }
        Some(text)
    }
}

/// Observe newest first, sharing the scan used to recover user corrections.
/// Reserve slots for older edits even after many repeated reads.
#[derive(Default)]
pub(super) struct Collector {
    view: TaskEvidence,
    timings: Vec<(u64, bool)>,
    reads: usize,
}
impl Collector {
    pub(super) fn observe(&mut self, store: &Store, event: &Event) {
        if event.record.kind == EventKind::Note
            && event.record.label == crate::diagnostics::TIMING_LABEL
            && self.reads < 16
        {
            self.reads += 1;
            if let Ok(Some((id, m))) = crate::diagnostics::stored_dispatch_sample(store, event) {
                self.timings.push((id, m.failed));
            }
        }
        if event.record.kind != EventKind::ToolResult {
            return;
        }
        let Some(kind) = ResultKind::classify(&event.record.label) else { return };
        let failed = self.timings.iter().rev().find(|(seq, _)| *seq == event.seq).map(|(_, failed)| *failed);
        let same = |r: &&TaskResult| r.kind == kind;
        let limit = if kind == ResultKind::Inspection { 1 } else { 2 };
        // A later successful inspection of an unrelated file must not erase
        // the only measured failure. Keep one extra row across all kinds,
        // in traversal order, without reading any more timing records.
        let first_failure = failed == Some(true) && !self.view.results.iter().any(|r| r.failed == Some(true));
        if !first_failure && self.view.results.iter().filter(same).count() >= limit {
            self.view.partial = true;
            return;
        }
        self.view.results.push(TaskResult { result_id: event.seq, kind, failed });
    }
    pub(super) fn finish(
        mut self,
        session: &str,
        goal: u64,
        unknown: &[super::Operation],
        before: u64,
    ) -> TaskEvidence {
        self.view.goal_event = Some(goal);
        self.view.review_required = Some(!unknown.is_empty());
        for op in unknown.iter().rev().filter(|o| {
            o.session == session && o.may_have_effects && o.call_seq > goal && o.call_seq < before
        }) {
            if self.view.uncertain_calls.len() >= 4 {
                self.view.partial = true;
                break;
            }
            self.view.uncertain_calls.push(op.call_seq);
        }
        self.view
    }
}

pub(super) fn snapshot(store: &Store, session: u128, state: &Execution, end: u64) -> Result<TaskEvidence> {
    let missing = TaskEvidence { review_required: Some(!state.unknown.is_empty()), ..Default::default() };
    let Some((goal, identity)) = state
        .objective
        .as_ref()
        .map(|(seq, id)| (*seq, id))
        .or_else(|| state.prompt.as_ref().map(|p| (p.seq, &p.body)))
    else {
        return Ok(missing);
    };
    let from = goal.saturating_add(1);
    let valid = store
        .events_range_bounded(session, goal, from, 1, crate::transcript::EVENT_METADATA_BYTES)?
        .first()
        .is_some_and(|e| e.record.kind == EventKind::UserMessage && e.record.body.to_string() == *identity);
    if !valid {
        return Ok(TaskEvidence { partial: true, ..missing });
    }
    let mut collector = Collector::default();
    let events =
        store.events_before_bounded(session, from, end, 256, crate::transcript::EVENT_METADATA_BYTES)?;
    collector.view.partial = events.first().is_some_and(|e| e.seq > from);
    for e in events.iter().rev() {
        collector.observe(store, e);
    }
    // Bound the poll cost while retaining the last known dispatch after a long
    // tail of messages with no new tools. Do not mix in a prior task.
    if let Some(last) = state
        .last_result_seq
        .filter(|id| *id >= from && *id < end && events.first().is_some_and(|e| *id < e.seq))
    {
        let until = last.saturating_add(1 + crate::diagnostics::DISPATCH_LOOKAHEAD as u64).min(events[0].seq);
        let older =
            store.events_before_bounded(session, from, until, 48, crate::transcript::EVENT_METADATA_BYTES)?;
        for e in older.iter().rev() {
            collector.observe(store, e);
        }
    }
    Ok(collector.finish(&state.session, goal, &state.unknown, end))
}
