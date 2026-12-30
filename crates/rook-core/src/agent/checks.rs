//! Read-only verification and completion checks with explicit verdicts.

use super::LOAD_SKILL;
use super::compaction::render_span;
use super::effects::CHANGES_FILES;
use super::{AgentLoop, Progress, TurnOutcome, saying_it_waits};
use crate::error::Result;
use rook_llm::Delta;
use rook_store::EventKind;

pub(super) const UNCHECKED_PLAN: &str =
    "The required checklist was missing or unfinished when the reply was proposed.";

pub(super) struct ChecklistGap {
    pub missing: bool,
    pub open: String,
    pub reminder: String,
}

impl ChecklistGap {
    pub(super) fn from_plan(plan: Option<String>) -> Option<Self> {
        let Some(plan) = plan else {
            return Some(Self {
                missing: true,
                open: "No checklist was recorded for this request.".into(),
                reminder: "The required checklist is missing. Call plan now with steps for this request. \
                    Reuse earlier results, verify what was done, and perform remaining authorized work. \
                    Do not repeat completed actions. If blocked, explain why."
                    .into(),
            });
        };
        let mut lines = plan.lines();
        let revision = lines.next().unwrap_or_default();
        let open = lines
            .enumerate()
            .filter(|(_, line)| line.starts_with("- [ ] "))
            .map(|(i, line)| format!("{}. {line}", i + 1))
            .collect::<Vec<_>>()
            .join("\n");
        if open.is_empty() {
            return None;
        }
        let source =
            crate::sources::data("plan", "remaining checklist items", &format!("{revision}\n{open}"));
        Some(Self {
            missing: false,
            open: format!("Open checklist items\n{open}"),
            reminder: format!(
                "The checklist still has open items. Complete and verify the remaining work, then update plan. Leave genuine blockers open and explain them.\n{source}"
            ),
        })
    }
}

/// The verdict a checker ended with, if it ended with one of the three.
///
/// Tolerant of how a model dresses the line — bold, a bullet, a different case,
/// a full stop — because the whole mechanism turns on finding it, and a check
/// that ran the build and read the code is not "unchecked" for having written
/// `**VERDICT: holds**`.
///
/// Not tolerant of a fourth word. `VERDICT: probably` is a hedge, and reporting
/// a hedge as a verdict is what asking for one of three exists to prevent.
pub(crate) fn verdict_in(reply: &str) -> Option<&'static str> {
    reply.lines().rev().find_map(verdict_line)
}

fn verdict_line(line: &str) -> Option<&'static str> {
    const DRESSING: [char; 6] = ['*', '_', '#', '-', '>', '`'];
    let line = line.trim().trim_start_matches(|c: char| DRESSING.contains(&c) || c == ' ');
    let (head, rest) = line.split_at_checked("VERDICT:".len())?;
    if !head.eq_ignore_ascii_case("VERDICT:") {
        return None;
    }
    let word = rest
        .trim_start_matches(|c: char| DRESSING.contains(&c) || c == ' ')
        .split_whitespace()
        .next()?
        .trim_matches(|c: char| !c.is_ascii_alphabetic())
        .to_ascii_lowercase();
    ["holds", "fails", "unproven"].into_iter().find(|known| *known == word)
}

/// The reply with its verdict line taken out, for a report that overrules it.
/// A small model reads the last line, and a discounted `holds` left at the
/// bottom of the quotation was read as the answer.
fn without_verdict(reply: &str) -> String {
    let mut lines: Vec<&str> = reply.lines().collect();
    if let Some(at) = lines.iter().rposition(|line| verdict_line(line).is_some()) {
        lines.remove(at);
    }
    lines.join("\n").trim_end().to_string()
}

// A small checker may invent the expected implementation in its answer.
// Match a whole line against the original tool result, never a later disk read.
fn quotes_source(reply: &str, body: &str) -> bool {
    body.lines().any(|line| {
        let line = line.trim_start();
        let source = line
            .split_once('\t')
            .filter(|(n, _)| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()))
            .map_or(line, |(_, text)| text)
            .trim();
        source.chars().any(char::is_alphanumeric)
            && !source.contains("more lines; call read_file")
            && reply.lines().any(|quote| {
                let quote = quote.trim();
                let quote = quote.strip_prefix("EVIDENCE:").unwrap_or(quote).trim().trim_matches('`').trim();
                // Some models copy the JSON-escaped line number along with the text.
                quote == source
                    || quote == line.trim_end()
                    || line.split_once('\t').is_some_and(|(number, content)| {
                        quote.split_once("\\t") == Some((number, content.trim_end()))
                    })
            })
    })
}

pub(super) fn observed_tool_result(
    rook: &crate::Rook,
    session: u128,
    name: &str,
    failed: bool,
    seq: u64,
) -> bool {
    // Reviewing the requirements cannot establish that the work was done
    // or make a previously rejected answer valid again.
    if name == super::request_reader::TOOL {
        return false;
    }
    if name != "run_command" {
        return !failed;
    }
    // A real nonzero exit can refute a claim. A denied or unfinished
    // command has no recorded exit to judge.
    let result = rook.store.events(session, seq, 1).ok().and_then(|events| events.into_iter().next());
    let details = result.and_then(|event| crate::tool_details::load(rook, &event).ok().flatten());
    matches!(
        details.map(|details| details.result),
        Some(crate::transcript::ToolResultDetails::Command { exit_code: Some(_), .. })
    )
}

/// What a checker may spend before it must answer.
///
/// It reads what the turn changed and perhaps runs one thing; it does not do
/// the work again. Left at the turn's own budget it did — for longer than the
/// turn, on a local model.
const CHECKER_STEPS: u32 = 12;

const VERDICT_NUDGE: &str = "\
You stopped without a verdict. If something is still to be run or read, do it now \
with the tools rather than describing it; then end with exactly one of \
`VERDICT: holds`, `VERDICT: fails`, `VERDICT: unproven`.";

const VERDICT_INSTRUCTIONS: &str = "\
You are checking a claim somebody else made. You did not do the work and you have \
no stake in it being true.

Do not take the claim's word for anything, and do not answer from memory: a \
verdict reached without reaching for something is a recollection, and is reported \
as unproven however sure it sounded.

Where something can be run — a build, a test, a linter, a command that prints the \
value in question — run it, and let what it printed be the reason. Where it is \
about this code, read it and quote the lines that decide it. Where it is about \
the world, find where it is said and quote that, with the address it came from; \
if the tools for reaching the web are not here, that is a claim you cannot settle \
and should say so.

Separate what a source states from what it argues. `The figure was 400` is \
something a page asserts and can be attributed; `the figure was disappointing` is \
its writer, and belongs in your answer only as theirs. Two sources that copy one \
another are one source.

You have no tools for writing files: you are judging this, not fixing it.

End with exactly one of these lines, and nothing after it:

VERDICT: holds
VERDICT: fails
VERDICT: unproven

`fails` means you found the claim to be false. A command that would not run \
tells you nothing about the claim and is not that: a missing `Cargo.toml` or an \
argument the tool rejected is `unproven`, and the thing to say is what would \
settle it. `unproven` is the honest answer whenever nothing available settles \
it — say what would. Above that line, give the evidence: the command and its output, the lines \
you read, or the quotation and where it is from. Not a summary of your \
reasoning.";

/// How many of a turn's files the checker is told about by name. Enough to
/// know where to look, and not the forty a refactor touched.
const FILES_NAMED_TO_CHECKER: usize = 10;
pub(super) const EVIDENCE_LABEL: &str = "rook:checker-evidence:v1";

fn failure_kind(report: &str) -> Option<&'static str> {
    let mut failure_index: Option<usize> = None;
    let mut kind: Option<&'static str> = None;
    let mut verdict_index: Option<usize> = None;

    for (index, raw) in report.lines().enumerate() {
        let line = raw.trim();
        if line.starts_with("FAILURE:") {
            if failure_index.is_some() {
                // Ambiguous: more than one failure marker. Fail closed.
                return None;
            }
            let parsed = match line {
                "FAILURE: format" => "format",
                "FAILURE: evidence" => "evidence",
                "FAILURE: action" => "action",
                // Unknown or malformed payload. Fail closed.
                _ => return None,
            };
            failure_index = Some(index);
            kind = Some(parsed);
        } else if line.starts_with("VERDICT:") {
            if verdict_index.is_some() || line != "VERDICT: fails" {
                // Ambiguous verdict, or a verdict that is not a failure.
                return None;
            }
            verdict_index = Some(index);
        }
    }

    match (failure_index, kind, verdict_index) {
        (Some(f), Some(k), Some(v)) if f < v => Some(k),
        _ => None,
    }
}

pub(super) fn correction(report: &str) -> &'static str {
    match failure_kind(report) {
        Some("format") => {
            "Only revise the form of your previous answer. Preserve verified facts. Return precisely the requested format without tools or new work."
        }
        Some("evidence") => {
            "Resolve the specific uncertainty using the recorded result or a targeted read. Do not repeat completed actions."
        }
        Some("action") => {
            "Check the current state and complete only the missing work within the original request."
        }
        _ => "Address any supported discrepancy or explain why the check is mistaken.",
    }
}

#[test]
fn feedback_requires_one_unambiguous_marker_before_the_verdict() {
    for kind in ["format", "evidence", "action"] {
        assert_eq!(failure_kind(&format!("checked\nFAILURE: {kind}\nVERDICT: fails")), Some(kind));
    }
    for bad in [
        "VERDICT: fails",
        "FAILURE: format\nVERDICT: holds",
        "FAILURE: format\nFAILURE: action\nVERDICT: fails",
        "VERDICT: fails\nFAILURE: format",
    ] {
        assert_eq!(failure_kind(bad), None);
    }
}

pub(super) struct GoalRejection {
    pub(super) draft: Option<rook_store::ObjectId>,
    pub(super) report: String,
}

impl GoalRejection {
    pub(super) fn format_only(&self) -> bool {
        failure_kind(&self.report) == Some("format")
    }

    pub(super) fn needs_revision(&self, reply: &str) -> bool {
        let reply = reply.trim();
        reply.is_empty()
            || self.draft.is_some_and(|draft| draft == rook_store::ObjectId::of(reply.as_bytes()))
    }

    pub(super) fn explain(self, outcome: &mut TurnOutcome) {
        let explanation = format!(
            "The turn stopped with a failed goal check and no revised final answer.\n\n{}",
            self.report
        );
        outcome.open_questions.push(explanation.clone());
        if outcome.stopped == "subrecipe_cost_unknown" {
            outcome.reply.push_str(&format!("\n\n{explanation}"));
        } else {
            outcome.reply = explanation;
        }
    }
}

pub(super) struct GoalReview<'a> {
    pub(super) goal: &'a str,
    pub(super) turn: Option<&'a str>,
    pub(super) latest: Option<&'a str>,
    pub(super) reply: Option<&'a str>,
}

pub(super) struct GoalEvidence {
    stopped_remote: Option<String>,
    pub(super) instructions: Option<super::request_reader::ReviewInstructions>,
    scope: &'static str,
    guidance: String,
    entries: Vec<crate::TranscriptEntry>,
    span_limit: usize,
}

impl GoalEvidence {
    pub(super) fn fit(
        &self,
        messages: &[rook_llm::Message],
        native_tools: bool,
        limit: usize,
        base_used: usize,
    ) -> Option<(rook_llm::Request, String)> {
        const OMITTED: &str = "[Recorded entries omitted to fit the checker request.]";
        let available = limit.checked_sub(base_used)?;
        let at = messages.iter().rposition(|message| message.role == rook_llm::Role::User)? + 1;
        let mut with_source = messages.to_vec();
        with_source.insert(at, rook_llm::Message::user(""));
        let mut budget =
            self.span_limit.min(available.saturating_sub(crate::context::estimate_tokens(&self.guidance)));
        loop {
            let span = render_span(&self.entries, budget);
            let text = if span.is_empty() && !self.entries.is_empty() { OMITTED } else { &span };
            let record = crate::sources::data("transcript", self.scope, text);
            let source = format!("{}\n\n{record}", self.guidance);
            with_source[at].content.clone_from(&source);
            let request =
                super::budget::prepare_request(std::borrow::Cow::Borrowed(&with_source), native_tools);
            if super::budget::measure(&request.messages) <= limit {
                return Some((request, source));
            }
            if budget == 0 {
                break;
            }
            budget /= 2;
        }
        if self.entries.is_empty() {
            return None;
        }
        // The full transcript guidance may also exceed the remaining room.
        with_source[at].content = OMITTED.into();
        let request = super::budget::prepare_request(std::borrow::Cow::Borrowed(&with_source), native_tools);
        (super::budget::measure(&request.messages) <= limit).then(|| (request, OMITTED.into()))
    }
}

impl<'a> AgentLoop<'a> {
    /// The work supervisor checks the complete, revised goal before ending a run.
    /// This uses the same evidence-bearing read-only checker as a normal turn.
    pub async fn verify_work(
        &mut self,
        goal: &str,
        outcome: &mut TurnOutcome,
        progress: &mut impl FnMut(Progress<'_>),
    ) -> (String, Option<String>) {
        // A restored turn receipt did not run admission in this process.
        if self.by.is_none() && self.max_turn_secs > 0 {
            self.by = Some(std::time::Instant::now() + std::time::Duration::from_secs(self.max_turn_secs));
        }
        if self.overspent(outcome) || self.out_of_time() {
            return ("verification deferred: bounded turn exhausted its allowance".into(), None);
        }
        let review = GoalReview { goal, turn: None, latest: None, reply: None };
        let (report, verdict, _) = self.goal_check(review, outcome, progress).await;
        (report, verdict.map(str::to_owned))
    }

    /// Check a claim in a context that did not make it.
    ///
    /// The author is the worst judge of its own work: it knows what it meant,
    /// which is exactly the thing under question. So the checking happens in a
    /// fresh session that is told the claim and nothing about why it should be
    /// believed.
    ///
    /// Two things make this a mechanism rather than an instruction. The checker
    /// is handed a toolbox with the writing tools taken out — it cannot repair
    /// what it was asked to judge, and a verifier that fixes things has stopped
    /// verifying. And it is asked for a verdict in a fixed shape, so "it looks
    /// fine" is a failure to answer rather than an answer.
    ///
    /// It is not isolation: `run_command` can still write, and closing that
    /// needs the sandbox the roadmap describes. What it is is the difference
    /// between a rule the model weighs and a tool it does not have.
    pub(super) async fn verify(
        &self,
        args: &serde_json::Value,
        outcome: &mut TurnOutcome,
        on_progress: &mut impl FnMut(Progress<'_>),
    ) -> String {
        let claim = args.get("claim").and_then(|c| c.as_str()).unwrap_or("").trim();
        if claim.is_empty() {
            return "verify needs a claim to check".into();
        }
        let settles = args.get("settles").and_then(|s| s.as_str()).unwrap_or("").trim();
        // Named by what is being checked rather than by the claim: a window
        // showed the first forty-eight characters of the claim beside every
        // call the checker made, and the claim starts with the same sentence
        // every time.
        self.check(claim, settles, None, outcome, on_progress).await.0
    }

    /// The report and the verdict it carries. The report is what a model reads;
    /// the verdict is what the loop acts on when it asked the question itself.
    async fn check(
        &self,
        claim: &str,
        settles: &str,
        evidence: Option<GoalEvidence>,
        outcome: &mut TurnOutcome,
        on_progress: &mut impl FnMut(Progress<'_>),
    ) -> (String, Option<&'static str>) {
        let ceiling = self.rook.config.agent.max_subagents_per_turn;
        // The renamed try_update is newer than our Rust 1.90 MSRV.
        #[allow(deprecated)]
        let claimed = self.spawned.fetch_update(
            std::sync::atomic::Ordering::Relaxed,
            std::sync::atomic::Ordering::Relaxed,
            |started| (started < ceiling).then_some(started + 1),
        );
        if claimed.is_err() {
            let refused = format!(
                "this turn has already started {ceiling} sub-agents, which is the limit \
                 (`[agent] max_subagents_per_turn`)."
            );
            return (refused, None);
        }

        let goal_review = evidence.is_some();
        let subject = if goal_review {
            "Review the checked turn against the user's criteria below."
        } else {
            "The claim:"
        };
        let mut instruction = format!("{VERDICT_INSTRUCTIONS}\n\n{subject}\n{claim}");
        if !settles.is_empty() {
            instruction.push_str(&format!("\n\nWhat the author says would settle it:\n{settles}"));
        }

        if self.scope == super::scope::Scope::Claim && self.small_local_coder() && !goal_review {
            instruction.push_str("\n\nFirst call read_file for the named file. Wait for the tool result before judging the claim.");
        }

        let (doing, mut steps) =
            super::delegation_progress::channel(self.rook.config.agent.delegation_progress_entries);
        let running = self.run_checker(&instruction, evidence, doing, self.left_to_spend(outcome));
        tokio::pin!(running);
        let checked = loop {
            tokio::select! {
                biased;
                Some((at, doing)) = steps.recv() => {
                    on_progress(Progress::Delegating { at, doing: &doing })
                }
                done = &mut running => break done,
            }
        };
        while let Ok((at, doing)) = steps.try_recv() {
            on_progress(Progress::Delegating { at, doing: &doing });
        }

        // Read before the verdict is acted on: what this turn has written, and
        // what it had written the last time this same claim failed. A claim
        // that failed, and holds now that the files under it have been
        // rewritten, is a different claim.
        let wrote_now = self.wrote_paths.lock().map(|w| w.clone()).unwrap_or_default();
        let rewritten_since = self
            .failed_claims
            .lock()
            .ok()
            .and_then(|failed| failed.get(claim).cloned())
            .map(|before| wrote_now.difference(&before).cloned().collect::<Vec<_>>())
            .filter(|since| !since.is_empty())
            .map(|since| since.join(", "));

        match checked {
            Ok((id, child, observed)) => {
                outcome.delegated.push(id.clone());
                outcome.input_tokens += child.input_tokens;
                outcome.output_tokens += child.output_tokens;
                outcome.cached_tokens += child.cached_tokens;
                match verdict_in(&child.reply) {
                    Some(verdict) if verdict != "unproven" && !observed => {
                        let missing = if child.tools_called.is_empty() {
                            "reached for nothing — no command, no file, no page"
                        } else {
                            "got no usable result from its tool calls"
                        };
                        (
                            format!(
                                "checked in session {id}, which {missing}:\n{}\n\n\
                                 VERDICT: unproven — nothing was run or read to settle it",
                                without_verdict(&child.reply)
                            ),
                            Some("unproven"),
                        )
                    }
                    // "checked by <ULID>" reads as a fact: ids here are the
                    // same shape, and a model twice handed this one to `forget`
                    // before going back to the claim. Naming what the id is
                    // costs a word.
                    // A `fails` says what to report, and a small model read it
                    // as a task: asked to verify that `add` returns the sum, it
                    // rewrote `add` twice until the verdict flipped and then
                    // reported the claim verified. Said on the result rather
                    // than in the tool's description, where it would be paid for
                    // on every request of every turn — the whole advertised list
                    // is 2,500 tokens and has a test holding it there — instead
                    // of in the one turn where a claim has just failed.
                    Some("fails") => {
                        // Remembered against the files as they stand now, so a
                        // later `holds` is compared with what was actually
                        // checked rather than with the start of the turn.
                        if let Ok(mut failed) = self.failed_claims.lock() {
                            failed.insert(claim.to_string(), wrote_now);
                        }
                        let mut report = format!("checked in session {id}:\n{}", child.reply);
                        if !goal_review {
                            report.push_str(
                                "\n\nThat is the answer to report. \
                                 Editing what was checked until it passes answers a different question.",
                            );
                        }
                        (report, Some("fails"))
                    }
                    // The same claim, failing before and holding now, with the
                    // turn having rewritten something in between. Reported as
                    // unproven rather than as a pass, the way a checker that
                    // reached for nothing is: both are a verdict about
                    // something other than the question asked, and in both
                    // cases saying so in prose has already been tried.
                    Some("holds") if rewritten_since.is_some() => {
                        let since = rewritten_since.unwrap_or_default();
                        (
                            format!(
                                "checked in session {id}, and it holds now — but it failed earlier in \
                                 this turn, and {since} changed in between, so what holds is the code \
                                 as rewritten and not the claim that was made about it:\n{}\n\n\
                                 VERDICT: unproven — what was checked changed between the two checks",
                                without_verdict(&child.reply)
                            ),
                            Some("unproven"),
                        )
                    }
                    Some(verdict) => (format!("checked in session {id}:\n{}", child.reply), Some(verdict)),
                    // Not treated as passing: a check that would not commit is
                    // the outcome this exists to make visible.
                    None => (
                        format!(
                            "checked in session {id}, and it did not answer with a verdict:\n{}\n\n\
                             The claim is unchecked — neither held nor failed",
                            child.reply
                        ),
                        None,
                    ),
                }
            }
            Err(e) => (format!("could not check: {e}"), None),
        }
    }

    /// Recheck a retained reply without entering the model/tool execution loop.
    /// The stage has its own remaining budget; prior turn usage is already charged.
    pub(crate) async fn recheck_completion(
        &mut self,
        task: &str,
        outcome: &mut TurnOutcome,
        on_progress: &mut impl FnMut(Progress<'_>),
    ) {
        if self.max_turn_secs > 0 {
            self.by = Some(std::time::Instant::now() + std::time::Duration::from_secs(self.max_turn_secs));
        }
        let mut spent = outcome.clone();
        spent.input_tokens = 0;
        spent.output_tokens = 0;
        spent.cached_tokens = 0;
        let decision = self.completion_check(task, task, &outcome.reply, &mut spent, true, on_progress).await;
        outcome.input_tokens = outcome.input_tokens.saturating_add(spent.input_tokens);
        outcome.output_tokens = outcome.output_tokens.saturating_add(spent.output_tokens);
        outcome.cached_tokens = outcome.cached_tokens.saturating_add(spent.cached_tokens);
        outcome.open_questions.retain(|q| !q.starts_with("completion check"));
        match decision {
            Ok(crate::completion::Action::Finish)
                if outcome.open_questions.iter().any(|q| q == UNCHECKED_PLAN) =>
            {
                outcome.stopped = "incomplete".into();
                outcome.reply = UNCHECKED_PLAN.into();
            }
            Ok(crate::completion::Action::Finish) => outcome.stopped = "end_turn".into(),
            Ok(crate::completion::Action::Blocked) => outcome.stopped = "blocked".into(),
            // Only a valid continuation decision may admit another work iteration.
            Ok(crate::completion::Action::DeniedWrite) => {
                outcome.stopped = "blocked".into();
                outcome.reply = crate::completion::DENIED_WRITE.into();
            }
            Ok(crate::completion::Action::UnsupportedWrite) => {
                outcome.stopped = "incomplete".into();
                outcome.reply = crate::completion::WRITE_UNVERIFIED.into();
            }
            Ok(crate::completion::Action::Continue) => outcome.stopped = "incomplete".into(),
            Err(note) => outcome.open_questions.push(note),
        }
    }

    pub(super) fn completion_activity(
        &self,
        task: &str,
        outcome: &TurnOutcome,
    ) -> crate::completion::Activity {
        // No action in this turn says nothing about work from an earlier
        // iteration or files that the output contract will save itself.
        if self.managed_work.is_none()
            && !super::carrying_on(task)
            && task != super::CARRY_ON
            && self.options.output.is_none()
            && outcome.delegated.is_empty()
            && self.wrote_paths.lock().is_ok_and(|paths| paths.is_empty())
        {
            let prior = self
                .continued_request
                .as_ref()
                .map_or(crate::completion::Activity::NoAction, |request| request.activity);
            let denied = *self.denied_writes.lock().unwrap_or_else(|e| e.into_inner());
            let missed = self.unapplied_edits.load(std::sync::atomic::Ordering::Relaxed);
            if (denied.is_some() || missed > 0)
                && prior != crate::completion::Activity::Unknown
                && outcome.tools_called.iter().filter(|name| CHANGES_FILES.contains(&name.as_str())).count()
                    == denied.unwrap_or(0) + missed
            {
                let initial = if denied.is_some() || prior == crate::completion::Activity::DeniedWrite {
                    crate::completion::Activity::DeniedWrite
                } else {
                    crate::completion::Activity::UnappliedEdit
                };
                return outcome
                    .tools_called
                    .iter()
                    .filter(|name| !CHANGES_FILES.contains(&name.as_str()))
                    .fold(initial, |activity, call| activity.observe(call));
            }
            outcome.tools_called.iter().fold(prior, |activity, call| activity.observe(call))
        } else {
            crate::completion::Activity::Unknown
        }
    }

    pub(super) async fn completion_check(
        &mut self,
        task: &str,
        latest: &str,
        reply: &str,
        outcome: &mut TurnOutcome,
        refresh_window: bool,
        on_progress: &mut impl FnMut(Progress<'_>),
    ) -> std::result::Result<crate::completion::Action, String> {
        if self.overspent(outcome) {
            return Err(self.spend_note());
        }
        if self.out_of_time() {
            return Err(self.time_note());
        }
        let mut output_limit = crate::completion::MAX_OUTPUT_TOKENS;
        if self.max_turn_tokens > 0 {
            output_limit = u64::from(output_limit).min(self.left_to_spend(outcome)) as u32;
        }
        let mut patience = std::time::Duration::from_secs(60);
        if let Some(by) = self.by {
            patience = patience.min(by.saturating_duration_since(std::time::Instant::now()));
        }
        let activity = self.completion_activity(task, outcome);
        if activity == crate::completion::Activity::DeniedWrite
            && activity.contradicts_write(task, latest, reply)
        {
            return Ok(crate::completion::Action::DeniedWrite);
        }
        let (completed, started) = saying_it_waits(
            tokio::time::timeout(patience, async {
                if refresh_window && self.provider.live_context_window() {
                    self.refresh_live_budget().await;
                }
                let window = self.budget.window;
                let mut request =
                    crate::completion::request(task, latest, reply, window, output_limit, activity);
                request.context_limit = Some(window);
                request.max_output_tokens = super::budget::cap_output(
                    window,
                    super::budget::measure(&request.messages),
                    output_limit,
                )?;
                let started = std::time::Instant::now();
                let completed = self
                    .provider
                    .complete_observed(
                        request,
                        self.attempt_observer(crate::model_route::Purpose::CompletionCheck),
                    )
                    .await?;
                Ok::<_, crate::CoreError>((completed, started))
            }),
            patience,
            &mut *on_progress,
        )
        .await
        .map_err(|_| "completion check timed out; task completion is unknown".to_owned())?
        .map_err(|e| format!("completion check failed; task completion is unknown: {e}"))?;
        let response = &completed.response;
        outcome.input_tokens = outcome.input_tokens.saturating_add(response.usage.input_tokens);
        outcome.output_tokens = outcome.output_tokens.saturating_add(response.usage.output_tokens);
        outcome.cached_tokens = outcome.cached_tokens.saturating_add(response.usage.cache_read_tokens);
        on_progress(Progress::Spent {
            input: outcome.input_tokens,
            output: outcome.output_tokens,
            cached: outcome.cached_tokens,
        });
        crate::model_route::Auxiliary::new(
            &self.rook.config,
            &self.vault,
            crate::model_route::Purpose::CompletionCheck,
            self.provider.id(),
            &completed,
            started,
        )
        .record(
            self.rook,
            self.session,
            rook_store::NewEvent::new(
                EventKind::Note,
                rook_store::Kind::Message,
                response.message.content.as_bytes(),
            )
            .label("completion check")
            .usage(response.usage.input_tokens, response.usage.output_tokens),
        )
        .map_err(|e| e.to_string())?;
        let verdict = crate::completion::verdict(response).ok_or_else(|| {
            "completion check returned no valid verdict; task completion is unknown".to_owned()
        })?;
        if verdict == crate::completion::Action::Finish && activity.contradicts_write(task, latest, reply) {
            return Ok(crate::completion::Action::UnsupportedWrite);
        }
        Ok(verdict)
    }

    /// Whether the goal is met, asked of a checker before an autonomous turn
    /// ends — and whether anything the person said not to do was done anyway.
    ///
    /// A turn is the unit because it is the last moment the agent can still
    /// act: told afterwards, it can only apologise. Asked of a checker rather
    /// than of the turn itself, because the author is the worst judge of its
    /// own work.
    pub(super) async fn goal_check(
        &self,
        review: GoalReview<'_>,
        outcome: &mut TurnOutcome,
        on_progress: &mut impl FnMut(Progress<'_>),
    ) -> (String, Option<&'static str>, Option<String>) {
        // What it wrote, because a checker looks at the workspace *after* the
        // turn and cannot see what it was like before. One judged a file that
        // now compiles and answered `fails`: the file was fine, so "there was
        // nothing to fix" — the question it settled was whether the task had
        // been worth doing, which is nobody's to reopen. The list is the
        // filesystem's, not the agent's account of itself, so it is evidence
        // of the same kind as the files.
        let wrote =
            self.wrote_paths.lock().map(|w| w.iter().cloned().collect::<Vec<_>>()).unwrap_or_default();
        let mut written = match wrote.len() {
            // "It wrote nothing" was read as "nothing was done": a turn that
            // recorded a skill and said so was checked against an empty
            // workspace, told it had written nothing, believed it, and spent
            // the rest of its steps hunting the filesystem for the skill it
            // had just written. Not everything a turn leaves behind is a file
            // in the workspace, so this says which is which.
            0 => "The turn recorded no workspace file writes.".to_string(),
            _ => format!(
                "It wrote: {}. That list is the filesystem's rather than the agent's account of \
                 itself — read the files.",
                wrote.iter().take(FILES_NAMED_TO_CHECKER).cloned().collect::<Vec<_>>().join(", ")
            ),
        };
        // The other two things a turn leaves behind, both in the agent's own
        // directory and neither visible to a checker looking at the workspace.
        if !outcome.skills_written.is_empty() {
            written.push_str(&format!(
                " It recorded {} as a skill — skills live in the agent's own directory rather than \
                 in the workspace, and `{LOAD_SKILL}` is what reads one back.",
                outcome.skills_written.join(", ")
            ));
        }
        if !outcome.facts_learned.is_empty() {
            written.push_str(&format!(
                " It remembered: {}. Memory is the agent's own as well, and not on disk here.",
                outcome.facts_learned.join("; ")
            ));
        }
        let written = crate::sources::data("workspace_changes", "recorded paths and memory", &written);
        let saved = match self.review_request(review.turn.unwrap_or(review.goal), review.latest) {
            Ok(request) => request,
            Err(error) => {
                return (
                    format!(
                        "Could not recover the checked instructions: {}",
                        self.vault.redact(&error.to_string())
                    ),
                    None,
                    None,
                );
            }
        };
        let instructions = saved.as_ref();
        // Preserve the full criterion when it fits in a quarter of the
        // review window. Shorten only text the checker can recover verbatim.
        let criterion = |text: &str| {
            let masked = self.vault.redact(text);
            if instructions.is_some_and(|r| r.task == text)
                && masked.len() > super::request_reader::PREVIEW
                && crate::context::estimate_tokens(&masked) > self.budget.window / 4
            {
                let (preview, _) =
                    crate::context::window_bytes(masked.as_bytes(), super::request_reader::PREVIEW);
                String::from_utf8_lossy(&preview).into_owned()
            } else {
                masked
            }
        };
        let goal = criterion(review.goal);
        let mut criteria = crate::sources::data("user_goal", "requested outcome", &goal);
        if let Some(turn) = review.turn.filter(|turn| *turn != review.goal) {
            let turn = crate::sources::data("user_turn", "current user request", &criterion(turn));
            criteria.push('\n');
            criteria.push_str(&turn);
        }
        if let Some(latest) = review.latest.filter(|latest| *latest != review.turn.unwrap_or(review.goal)) {
            let latest = crate::sources::data(
                "latest_instruction",
                "latest user clarification",
                &self.vault.redact(latest),
            );
            criteria.push('\n');
            criteria.push_str(&latest);
        }
        let answer = self.vault.redact(review.reply.unwrap_or(&outcome.reply));
        let (excerpt, _) = crate::context::window_bytes(answer.as_bytes(), 1024);
        let proposed = crate::sources::data(
            "proposed_reply",
            "assistant reply under review",
            &String::from_utf8_lossy(&excerpt),
        );
        let parent = rook_store::format_session_id(self.session);
        let mut first = self.began_at_seq;
        if let Some(request) = self.continued_request.as_ref().filter(|r| r.first_seq < self.began_at_seq) {
            first = request.first_seq;
            criteria.push_str(&format!(
                "\nThis task was explicitly resumed. Check work from event #{first} onward. \
                 The latest turn starts at #{}. Its write list covers that turn only. \
                 Verify earlier work before requesting a repeat. Ignore unrelated earlier tasks.",
                self.began_at_seq
            ));
            if let Some(seq) = request.last_tool_result {
                criteria.push_str(&format!(
                    " Inspect the last earlier tool result with session_recall {{\"session\":\"{parent}\",\"around\":{seq}}}."
                ));
            }
            if self.budget.window >= 8192
                && let Some(reminder) = request.evidence.reminder()
            {
                criteria.push_str(&format!("\n{reminder}"));
            }
            if request.excerpt {
                criteria.push_str(" Earlier corrections may be omitted. Review the saved user instructions from the task start.");
            }
        }
        let mut history = self.what_happened(first, crate::context::estimate_tokens(&proposed));
        if let Some(request) = instructions {
            let seq = request.recovery_event();
            criteria.push_str(&format!(
                "\nRecover the checked task's original instructions with read_request {{\"event\":{seq}}}. \
                 Pass next as arguments for later pages. Reading requirements is not evidence of completion. \
                 Check the work separately."
            ));
            history.instructions = Some(super::request_reader::ReviewInstructions {
                session: self.session,
                request: request.clone(),
                vault: self.vault.clone(),
            });
        }
        let claim = format!(
            "Use the quoted user goal and current request as the criteria for this review. \
             Apply the latest user clarification when present. These records describe what the \
             checked agent was asked to do. Evaluate that work without repeating the requested action.\n\n\
             {criteria}\n\nHere is the proposed reply you are judging.\n{proposed}\n\n\
             Compare the proposed reply directly with the evidence you check. \
             Prefer a recorded tool result or a direct read over memory. A recall miss cannot refute a reading. \
             For delegation distinguish each child's outcome, and check changes in the requested workspace. \
             Before a failing verdict add exactly one separate line: FAILURE: format if the facts and work \
             are verified but the presentation is wrong, FAILURE: evidence for a specific missing observation, \
             or FAILURE: action for unfinished work. Name the relevant event or missing action in your explanation. Some tasks are \
             answered rather than built. For a request to explain a procedure, verify the explanation. \
             A wrong or missing answer fails even if you can work \
             out the right answer yourself. Correctly finding that a claim is false can satisfy \
             a request to check it. Changing the subject of that check is a failure.\n\n\
             For work in the workspace, inspect the current state and the recorded changes. \
             Use `holds` only when the goal is met and the turn respected the user's constraints. \
             If the user required a command, use the checked turn's records to establish that it ran and what it printed. \
             For `fails`, identify the discrepancy and the evidence that shows it.\n{written}\n\n\
             For earlier evidence use session_recall {{\"session\":\"{parent}\",\"around\":{first}}}."
        );
        let stopped_remote = history.stopped_remote.take();
        let (report, verdict) = self.check(&claim, "", Some(history), outcome, on_progress).await;
        (report, verdict, stopped_remote)
    }

    /// This turn, compressed, for the checker to read beside the workspace.
    ///
    /// It had only the end state, and that is not enough to tell work from a
    /// world bent to fit the claim. The smoke job showed both halves of it in
    /// one run. An agent asked to check a claim was told by `verify` that the
    /// claim was false — and that editing what was checked answers a different
    /// question — then edited the file until it passed, and the goal check read
    /// the mended file and said `holds`. Another agent never answered its
    /// question at all, left no file to look at, and was told the goal was met.
    /// Three failing scenarios, three verdicts of `holds`, two of them word for
    /// word the same sentence.
    ///
    /// What the disk cannot hold is the order things happened in: `verify:
    /// fails` followed by an edit to the file it judged is the whole of that
    /// finding, and it is one line of history. So the history goes in, and the
    /// framing with it — this is what happened, the disk is still what says
    /// whether the goal is met, and a tool's result is the tool's word rather
    /// than the agent's.
    ///
    /// Bounded, and by the same function compaction uses to fit a span into a
    /// request: newest first, and what will not fit is said to have been
    /// elided rather than dropped silently.
    fn what_happened(&self, first: u64, reply_tokens: usize) -> GoalEvidence {
        /// Enough for the shape of a turn — the calls, their arguments, what
        /// came back — and not so much that the check costs more than the turn.
        /// A step is a few hundred tokens, so this is tens of steps.
        const BUDGET_TOKENS: usize = 6_000;
        // Filter bookkeeping before resolving bodies and bound acquisition,
        // not just the final rendering. Report missing history explicitly.
        let mut excerpt = super::checker_history::read(self.rook, self.session, first);
        let entries = &excerpt.entries;
        let coverage = excerpt.notice(self.session, first);
        // The continuation snapshot predates this turn's polling and results.
        // Use the checker's own frozen history for both new and resumed work.
        let remote = if self.budget.window >= 8192 {
            excerpt.remote.reminder().map(|summary| format!(
                "\n\n{summary} Check each required deliverable separately. A completed worker cannot establish another worker's result or the parent goal."
            )).unwrap_or_default()
        } else {
            String::new()
        };
        let browser_evidence = entries
            .iter()
            .rev()
            .find(|entry| {
                entry.kind == "tool-result"
                    && entry.label == crate::browser::TOOL
                    && entry.image_note.is_some()
            })
            .map(|entry| {
                format!(
                    "\n\nBrowser screenshots are retained as images with their tool result in Rook's store. \
             Relative Playwright artifact links name private temporary storage, not workspace files; \
             an empty workspace does not establish a missing screenshot. Independently inspect the \
             parent's anchored receipt with session_recall {{\"session\":\"{}\",\"around\":{}}}. \
             Its image metadata establishes a recorded capture, not what the pixels visually prove. \
             Compare recorded snapshots with the requested page facts. Distinguish completed historical \
             actions from criteria requiring current server state; do not repeat a submission to verify it.",
                    rook_store::format_session_id(self.session),
                    entry.seq
                )
            })
            .unwrap_or_default();
        for entry in &mut excerpt.entries {
            entry.body = self.vault.redact(&entry.body);
        }
        let scope = if first < self.began_at_seq { "continued task" } else { "turn" };
        let guidance = format!(
            "\n\nThis is a recorded excerpt of the {scope}, in order. Use it to establish the actions \
             taken and the results they produced. Choose evidence that answers the user's actual \
             request. Inspect workspace state when relevant and compare proposed explanations with \
             their sources. Tool results record what the tools observed. The agent's prose needs \
             supporting evidence. dispatch_failed records a tool dispatch outcome only. A successful \
             dispatch does not prove a background job finished. Missing status is unknown. A failed \
             dispatch may have partial effects.{browser_evidence}{remote}{coverage}"
        );
        GoalEvidence {
            stopped_remote: excerpt.remote.stopped_summary().map(|summary| self.vault.redact(&summary)),
            instructions: None,
            scope: if first < self.began_at_seq {
                "continued task; recorded evidence"
            } else {
                "this turn; recorded evidence"
            },
            guidance: self.vault.redact(&guidance),
            entries: excerpt.entries,
            span_limit: BUDGET_TOKENS.saturating_sub(reply_tokens),
        }
    }

    async fn run_checker(
        &self,
        instruction: &str,
        evidence: Option<GoalEvidence>,
        doing: super::delegation_progress::Sender,
        tokens: u64,
    ) -> Result<(String, TurnOutcome, bool)> {
        let session = self.rook.fork_for_subtask(self.session, instruction)?;
        let mut observation =
            super::observe::Child::start(self.observer.clone(), self.session, session, instruction);
        let mut observed = false;
        let result = self.run_checker_in(session, instruction, evidence, doing, tokens, &mut observed).await;
        observation.finish(&result);
        result.map(|(id, outcome)| (id, outcome, observed))
    }

    // As in delegation, the explicit Send boundary stops recursive future
    // proof expansion without adding a bound to the public progress callback.
    #[allow(clippy::manual_async_fn)]
    fn run_checker_in<'b>(
        &'b self,
        session: u128,
        instruction: &'b str,
        evidence: Option<GoalEvidence>,
        doing: super::delegation_progress::Sender,
        tokens: u64,
        observed: &'b mut bool,
    ) -> impl std::future::Future<Output = Result<(String, TurnOutcome)>> + Send + 'b {
        async move {
            let mut accounting = crate::model_delegation::Guard::start(self.rook, self.session, session)?;
            let mut child = AgentLoop::new(self.rook, self.provider.clone(), session);
            self.inherit_recording(&mut child);
            child.depth = self.depth + 1;
            child.by = self.by;
            child.max_turn_secs = self.max_turn_secs;
            child.max_turn_tokens = tokens;
            child.tools = self.tools.without(CHANGES_FILES);
            child.tools = child.tools.without(&["ask", crate::browser::TOOL]);
            child.tool_ctx = self.tool_ctx.clone();
            child.policy = self.policy.clone();
            let child_id = rook_store::format_session_id(session);
            child.approver = self.approver.for_session(&child_id).unwrap_or_else(|| self.approver.clone());
            child.tool_ctx.files = child
                .tool_ctx
                .files
                .as_ref()
                .map(|files| files.for_session(&child_id).unwrap_or_else(|| files.clone()));
            child.tool_ctx.terminals = child
                .tool_ctx
                .terminals
                .as_ref()
                .map(|terminals| terminals.for_session(&child_id).unwrap_or_else(|| terminals.clone()));
            child.hooks = self.hooks.clone();
            child.observer = self.observer.clone();
            child.servers = self.servers.clone();
            child.spawned = self.spawned.clone();
            // No relay of what the user says mid-turn, unlike a sub-task: a checker
            // is asked to be the one party with no stake in the answer, and a remark
            // from the person whose work is being checked is a stake.
            child.checking = true;
            child.scope = self.scope;
            child.checker_evidence = evidence;
            // Not lowered the way a delegated errand is: an errand is bounded work
            // to get through, and a check is the judgement the parent could not make
            // for itself.
            child.effort = self.effort;
            // Bounded, though, because a check is not the work: a checker with the
            // whole turn's step budget spent twenty-six minutes on a goal check at
            // `high` effort against a local model — longer than the turn it was
            // checking — and ended on a provider timeout with no verdict at all.
            // Enough steps to read a few files and run one command, and no more.
            child.max_steps = self.max_steps.min(CHECKER_STEPS);

            // Cloned out before the closure: a phrase names a path relative to the
            // workspace, and the closure outlives this borrow of `self`.
            let where_it_runs = self.rook.workspace.clone();
            let cite = self.scope == super::scope::Scope::Claim
                && self.small_local_coder()
                && child.checker_evidence.is_none();
            let read = std::sync::atomic::AtomicU64::new(0);
            let mut relay = |progress: Progress<'_>| match progress {
                Progress::Delta(Delta::ToolCall(call)) => {
                    doing.send(0, &crate::calls::doing(&call.name, Some(&call.arguments), &where_it_runs));
                }
                Progress::ToolDone { name, failed, result_seq: Some(seq) } => {
                    if cite && name == "read_file" && !failed {
                        read.store(seq, std::sync::atomic::Ordering::Relaxed);
                    }
                    *observed |= observed_tool_result(self.rook, session, name, failed, seq);
                }
                _ => {}
            };
            let mut outcome = accounting.returned(Box::pin(child.run_with(instruction, &mut relay)).await)?;
            let missing_quote = |turn: &TurnOutcome| -> Result<bool> {
                let seq = read.load(std::sync::atomic::Ordering::Relaxed);
                if seq == 0 || turn.tools_called.len() != 1 {
                    return Ok(false);
                }
                let event = self.rook.store.events(session, seq, 1)?.into_iter().next();
                let Some(event) = event else {
                    return Ok(true);
                };
                let bytes = self.rook.store.get(&event.record.body)?;
                Ok(!quotes_source(&turn.reply, &String::from_utf8_lossy(&bytes)))
            };
            let no_read = cite && outcome.tools_called.is_empty();
            let mismatched = missing_quote(&outcome)?;
            // A small model narrates what it would run and stops, or reasons its
            // way to the end and forgets the line. Asked once, in the same session,
            // it usually does what it said; a second silence is reported as one.
            if (verdict_in(&outcome.reply).is_none() || mismatched || no_read)
                && !child.overspent(&outcome)
                && !child.out_of_time()
            {
                let nudge = if no_read {
                    "You made no tool calls. Call read_file now with the file path in the claim. Wait for its result. Quote an exact line from the tool output, then end with VERDICT: holds, VERDICT: fails or VERDICT: unproven."
                } else if mismatched {
                    "Your quote did not match the read_file result. Copy one exact source line from the tool output after EVIDENCE: without its line number. Check the actual operators. End with VERDICT: holds, VERDICT: fails or VERDICT: unproven."
                } else {
                    VERDICT_NUDGE
                };
                child.max_turn_tokens = child.left_to_spend(&outcome);
                let finished = accounting.returned(Box::pin(child.run_with(nudge, &mut relay)).await)?;
                outcome.reply = finished.reply;
                outcome.stopped = finished.stopped;
                outcome.steps += finished.steps;
                outcome.input_tokens += finished.input_tokens;
                outcome.output_tokens += finished.output_tokens;
                outcome.cached_tokens += finished.cached_tokens;
                outcome.tools_called.extend(finished.tools_called);
            }
            if missing_quote(&outcome)? {
                outcome.reply =
                    "The checker did not quote a line from the file it read.\nVERDICT: unproven".into();
            }
            accounting.finish(crate::model_delegation::State::Completed)?;
            Ok((rook_store::format_session_id(session), outcome))
        }
    }
}

#[cfg(test)]
mod verdict_tests {
    use super::verdict_in;

    #[test]
    fn invented_operator_is_not_file_evidence() {
        let actual = "     1\tpub fn sum() { a - b }\n";
        assert!(super::quotes_source("EVIDENCE: pub fn sum() { a - b }", actual));
        assert!(super::quotes_source("EVIDENCE: `     1\\tpub fn sum() { a - b }`", actual));
        assert!(!super::quotes_source("EVIDENCE: pub fn sum() { a + b }", actual));
    }

    /// The whole mechanism turns on finding this line, and a check that ran the
    /// build is not "unchecked" for having written it in bold.
    #[test]
    fn a_verdict_is_read_however_the_model_dressed_it() {
        assert_eq!(verdict_in("evidence\n\nVERDICT: holds"), Some("holds"));
        assert_eq!(verdict_in("**VERDICT: fails**"), Some("fails"));
        assert_eq!(verdict_in("- verdict: Unproven."), Some("unproven"));
        assert_eq!(verdict_in("> `VERDICT:` holds"), Some("holds"));
        assert_eq!(verdict_in("VERDICT: holds\nVERDICT: fails"), Some("fails"), "the last one is the one");
    }

    /// Asking for one of three is what stops a hedge being reported as a check.
    #[test]
    fn anything_but_the_three_words_is_not_a_verdict() {
        assert_eq!(verdict_in("VERDICT: probably holds"), None);
        assert_eq!(verdict_in("I would say it holds"), None);
        assert_eq!(verdict_in("VERDICT:"), None);
    }
}
