//! Tool dispatch, execution receipts, skills, memory and documentation.

use super::delegation::{Crew, Nursery};
use super::effects::Shown;
use super::{
    AgentLoop, CHANGES_THINGS, DELEGATE, DOCS, FIND_SKILL, FORGET, LOAD_SKILL, PLAN, Progress, RECALL,
    REMEMBER, STANCE, SUBAGENTS, TurnOutcome, VERIFY, WRITE_SKILL,
};
use crate::error::{CoreError, Result};
use crate::hooks::{self};
use rook_store::EventKind;

/// A set, read for whoever asked.
///
/// Both addresses on every answer: the local one, which is what the answer was
/// made of, and the source, which is what somebody else can check. A model
/// asked for "the link" has no way to know there are two unless it is holding
/// both — and the local copy alone is a citation of ourselves.
fn answer_from(set: &crate::docs::DocSet, question: &str, preamble: String) -> String {
    let reference = crate::docs::reference(&set.topic, &set.version);
    let mut out = preamble;
    out.push_str(&format!(
        "{} ({}) — kept here as {reference}, read {} from {} page(s).\n",
        set.topic,
        set.version,
        crate::docs::age(set.fetched_at),
        set.pages.len()
    ));

    let passages = match question.is_empty() {
        true => Vec::new(),
        false => set.passages(question, DOC_PASSAGES),
    };
    if passages.is_empty() && !question.is_empty() {
        out.push_str(
            "\nNothing in the local copy is about that in those words. What it does cover is \
             below; `refresh` reads the site again, and `web_search` looks wider.\n",
        );
    }
    for (text, url) in passages {
        out.push_str(&format!("\n[from {url}]\n{}\n", rook_tools::elide_middle(&text, DOC_PASSAGE_BYTES)));
    }

    // Always, and numbered. A model handed four passages and wanting the rest
    // asked the same question again, because nothing said there was a whole
    // page to read or how to ask for one — it looped until the turn ended.
    out.push_str("\nThe pages it was made from — `page: n` reads one whole:\n");
    for (n, page) in set.pages.iter().enumerate() {
        out.push_str(&format!("{}. {} — {}\n", n + 1, page.title, page.url));
    }
    out
}

/// One page of a set, as it was read.
///
/// The rest of what a set holds, for a model that has seen the passages and
/// wants what is around them. Bounded, because a documentation page can be a
/// hundred kilobytes and the middle of one is where a context window goes.
fn whole_page(set: &crate::docs::DocSet, at: usize) -> String {
    let Some(page) = at.checked_sub(1).and_then(|at| set.pages.get(at)) else {
        return format!(
            "{} ({}) has {} page(s), so there is no page {at} — ask for one of them, or ask a \
             question and get the passages that answer it.",
            set.topic,
            set.version,
            set.pages.len()
        );
    };
    format!(
        "{} — read from {}, kept in {}.\n\n{}",
        page.title,
        page.url,
        crate::docs::reference(&set.topic, &set.version),
        rook_tools::elide_middle(&page.text, DOC_PAGE_BYTES)
    )
}

/// How many passages one `docs` answer carries, and how long each may be.
///
/// A documentation page is mostly navigation, and handing a model the whole of
/// one to answer a sentence is how a context window goes. Four paragraphs is
/// enough to answer from and short enough to read.
const DOC_PASSAGES: usize = 4;

const DOC_PASSAGE_BYTES: usize = 1_200;

/// And one whole page, when the passages were not enough: a documentation page
/// is a few thousand words, and the ones that are not are mostly navigation.
const DOC_PAGE_BYTES: usize = 8_000;

#[derive(Default)]
enum NoWrite {
    #[default]
    Unconfirmed,
    Refused,
    EditMismatch {
        checkpoint: Option<u64>,
    },
}

pub(super) struct Recorded {
    pub(super) text: String,
    pub(super) failed: bool,
    pub(super) seq: Option<u64>,
    pub(super) job: Option<String>,
}

impl<'a> AgentLoop<'a> {
    fn refused_file_change(&self, name: &str, call: Option<u64>, result: u64, counted: bool) -> Result<()> {
        if super::CHANGES_FILES.contains(&name) {
            let ids = serde_json::to_string(&(call, result))?;
            self.rook.log(self.session, EventKind::Note, crate::completion::DENIAL_NOTE, &ids)?;
            // Record the refusal at dispatch, even if the child is cancelled
            // before collection. No path, child ID or tool data crosses sessions.
            for &ancestor in &self.refusal_ancestors {
                self.rook.log(ancestor, EventKind::Note, crate::completion::CHILD_DENIAL_NOTE, "1")?;
            }
            let mut denied = self.denied_writes.lock().unwrap_or_else(|e| e.into_inner());
            *denied.get_or_insert(0) += usize::from(counted);
        }
        Ok(())
    }

    pub(super) async fn dispatch_recorded<'f>(
        &self,
        call: &rook_llm::ToolCall,
        outcome: &mut TurnOutcome,
        on_progress: &mut impl FnMut(Progress<'_>),
        crew: &'f Crew<'a>,
        nursery: &mut Nursery<'f>,
    ) -> Result<(String, bool, Option<u64>)>
    where
        'a: 'f,
    {
        let recorded = Box::pin(self.dispatch_receipt(call, outcome, on_progress, crew, nursery)).await?;
        Ok((recorded.text, recorded.failed, recorded.seq))
    }

    pub(super) async fn dispatch_receipt<'f>(
        &self,
        call: &rook_llm::ToolCall,
        outcome: &mut TurnOutcome,
        on_progress: &mut impl FnMut(Progress<'_>),
        crew: &'f Crew<'a>,
        nursery: &mut Nursery<'f>,
    ) -> Result<Recorded>
    where
        'a: 'f,
    {
        let effective =
            self.tools.get(&call.name).map(|tool| tool.invocation(&call.arguments).0).unwrap_or(&call.name);
        if !self.scope.allows(&call.name) || !self.scope.allows(effective) {
            let text = format!(
                "{} is outside this request's scope. Report the evidence already collected.",
                call.name
            );
            let seq = self.rook.log(self.session, EventKind::ToolResult, &call.name, &text)?;
            self.refused_file_change(&call.name, None, seq, false)?;
            return Ok(Recorded { text, failed: true, seq: Some(seq), job: None });
        }
        if !self.equipment.allows(&call.name) || !self.equipment.allows(effective) {
            let text = if self.policy.is_fixed_read_only() {
                format!("refused: {} is unavailable in phone read-only mode", call.name)
            } else {
                format!("{} is unavailable under the selected recipe equipment", call.name)
            };
            let call_seq = self.rook.log(
                self.session,
                EventKind::ToolCall,
                &call.name,
                &self.vault.redact(&call.arguments.to_string()),
            )?;
            let seq = self.rook.log(self.session, EventKind::ToolResult, &call.name, &text)?;
            self.refused_file_change(&call.name, Some(call_seq), seq, false)?;
            return Ok(Recorded { text, failed: true, seq: Some(seq), job: None });
        }
        let checkpoint = [crate::work::managed::deferred::TOOL, crate::work::managed::blocked::TOOL]
            .contains(&call.name.as_str());
        let effects = if call.name == DELEGATE {
            !self.hooks.is_empty() || !super::delegation::inspection_only(&call.arguments)
        } else if checkpoint {
            // The wait itself is one atomic metadata transaction. Only a hook
            // that can actually run before it introduces an external effect;
            // observer and closing hooks have separate ownership receipts.
            self.hooks.has_matching(hooks::Event::PreTool, &call.name)
        } else {
            !self.hooks.is_empty()
                || self
                    .tools
                    .get(&call.name)
                    .map(|tool| tool.risk(&call.arguments) != rook_tools::policy::Risk::ReadOnly)
                    .unwrap_or_else(|| CHANGES_THINGS.contains(&call.name.as_str()))
        };
        if (effects || call.name == DELEGATE)
            && let Some(reason) = self.rook.recovery_block(self.session)?
        {
            let call_seq = self.rook.log(
                self.session,
                EventKind::ToolCall,
                &call.name,
                &self.vault.redact(&call.arguments.to_string()),
            )?;
            let seq = self.rook.log(self.session, EventKind::ToolResult, &call.name, &reason)?;
            self.refused_file_change(&call.name, Some(call_seq), seq, false)?;
            return Ok(Recorded { text: reason, failed: true, seq: None, job: None });
        }
        // A provider can regenerate a new call ID for the same action after
        // an outage. Match the actual request, independently of cycle detection.
        let effect_key = if effects
            && !checkpoint
            && self.managed_iteration
            && self.depth == 0
            && !self.checking
        {
            let mut args = call.arguments.clone();
            args.sort_all_objects();
            let key = rook_store::ObjectId::of(&serde_json::to_vec(&(&call.name, args))?).to_hex();
            if let Some(previous) = self.recovered_effects.get(&key) {
                let note = format!(
                    "Recovery: this operation already succeeded before the interruption (result #{previous}). It was not repeated. Inspect the saved result and current state before continuing."
                );
                self.rook.log(
                    self.session,
                    EventKind::ToolCall,
                    &call.name,
                    &self.vault.redact(&call.arguments.to_string()),
                )?;
                let seq = self.rook.log(self.session, EventKind::ToolResult, &call.name, &note)?;
                return Ok(Recorded { text: note, failed: true, seq: Some(seq), job: None });
            }
            Some(key)
        } else {
            None
        };
        let journal = self
            .execution
            .as_ref()
            .and_then(std::sync::Weak::upgrade)
            .ok_or_else(|| CoreError::Other("execution receipt is missing".into()))?;
        let background = call.name == "run_command"
            && call.arguments.get("background").and_then(serde_json::Value::as_bool) == Some(true);
        let before = if self.rook.config.agent.tool_cycle_guard && self.cycle_may_write(call) {
            self.cycle_workspace()
        } else {
            None
        };
        let call_seq = journal.begin(
            &call.name,
            &self.vault.redact(&call.arguments.to_string()),
            effects,
            background,
            self.tool_ctx.jobs.as_deref(),
        )?;
        if checkpoint {
            return self.checkpoint_work(call, outcome, nursery.busy(), &journal).await;
        }
        self.tool_execution_uncertain.store(false, std::sync::atomic::Ordering::Release);
        *self.launched_job.lock().unwrap_or_else(|e| e.into_inner()) = None;
        *self.tool_cycle_outcome.lock().unwrap_or_else(|e| e.into_inner()) = None;
        // A dispatch can poll another agent. Keep each suspended dispatch off
        // the caller's stack, including the Windows CLI's 1 MiB main stack.
        let mut no_write = NoWrite::default();
        let result = Box::pin(self.dispatch(call, outcome, on_progress, crew, nursery, &mut no_write)).await;
        if self.tool_execution_uncertain.load(std::sync::atomic::Ordering::Acquire) {
            journal.retain_unknown()?;
        }
        let job = self.launched_job.lock().unwrap_or_else(|e| e.into_inner()).take();
        let phase = self.routing.as_ref().filter(|_| {
            !result.1
                && !self.checking
                && self.depth == 0
                && super::CHANGES_FILES.contains(&call.name.as_str())
        });
        let companion = self.cycle_observe(call, &result.0, result.1, before, nursery.live_poll(call))?;
        let seq = journal.complete_with_companion(
            &result.0,
            self.tool_ctx.jobs.as_deref(),
            job.as_deref(),
            phase.map(|(selected, target)| (self.rook, selected.as_str(), target.as_str())),
            companion.as_ref().map(|(key, bytes)| (key.as_str(), bytes.as_slice())),
            effect_key.as_deref().filter(|_| !result.1),
        )?;
        match no_write {
            NoWrite::Refused => self.refused_file_change(&call.name, Some(call_seq), seq, true)?,
            NoWrite::EditMismatch { checkpoint } => {
                let ids = serde_json::to_string(&(call_seq, seq, checkpoint))?;
                self.rook.log(self.session, EventKind::Note, crate::completion::UNAPPLIED_NOTE, &ids)?;
                self.unapplied_edits.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            }
            NoWrite::Unconfirmed => {}
        }
        Ok(Recorded { text: result.0, failed: result.1, seq: Some(seq), job })
    }

    /// The text the model sees, and whether the call failed — which the outcome
    /// knows and the text only hints at.
    async fn dispatch<'f>(
        &self,
        call: &rook_llm::ToolCall,
        outcome: &mut TurnOutcome,
        on_progress: &mut impl FnMut(Progress<'_>),
        crew: &'f Crew<'a>,
        nursery: &mut Nursery<'f>,
        no_write: &mut NoWrite,
    ) -> (String, bool)
    where
        'a: 'f,
    {
        // Refused before it is recorded, and the order is the point: a verdict
        // from a checker that called nothing is reported as unproven, and a
        // reach for a tool it was never given is not a call it made. Counting it
        // would let a check reach for `write_skill`, be refused, and have its
        // recollection stand as evidence.
        if self.checking && CHANGES_THINGS.contains(&call.name.as_str()) {
            let refusal = format!("{}: a check may not change anything", call.name);
            return (refusal, true);
        }

        // Before the gate, not after: a call whose arguments did not parse has
        // no risk worth weighing, and asking somebody to approve running the
        // empty string is a question with no answer.
        if self.review_only && call.name != crate::review::READ_TOOL {
            let refusal = "review context can only read retained review sources".to_string();
            self.rook.log(self.session, EventKind::ToolResult, &call.name, &refusal).ok();
            return (refusal, true);
        }
        if let Some(unusable) = rook_tools::unusable_arguments(&call.name, &call.arguments) {
            let refusal = unusable.to_string();
            self.rook.log(self.session, EventKind::Error, &call.name, &refusal).ok();
            return (refusal, true);
        }

        outcome.tools_called.push(call.name.clone());
        if call.name == crate::remote_agents::TOOL {
            let result = match self.remote_agent(&call.arguments).await {
                Ok(value) => (value.to_string(), false),
                Err(error) => (self.vault.redact(&error.to_string()), true),
            };
            self.rook.log(self.session, EventKind::ToolResult, &call.name, &result.0).ok();
            return result;
        }
        if matches!(call.name.as_str(), super::messaging::TOOL | super::team::TOOL) {
            let response = if call.name == super::team::TOOL {
                self.team_task(&call.arguments)
            } else {
                self.agent_message(&call.arguments)
            };
            let result = match response {
                Ok(value) => (value.to_string(), false),
                Err(why) => (why, true),
            };
            self.rook.log(self.session, EventKind::ToolResult, &call.name, &result.0).ok();
            return result;
        }
        if call.name == super::capabilities::TOOL {
            let result = match self.tool_status(&call.arguments) {
                Ok(value) => (value.to_string(), false),
                Err(why) => (why, true),
            };
            self.rook.log(self.session, EventKind::ToolResult, &call.name, &result.0).ok();
            return result;
        }
        if self.rook.config.sandbox.network_policy.enabled && (call.name == DOCS || call.name == FIND_SKILL) {
            let refusal = format!(
                "{} is unavailable under domain network policy; fetch permitted sources with a local foreground run_command",
                call.name
            );
            self.rook.log(self.session, EventKind::ToolResult, &call.name, &refusal).ok();
            return (refusal, true);
        }

        if call.name == crate::review::TOOL {
            let result = self.review_changes(&call.arguments, outcome, on_progress).await;
            self.rook.log(self.session, EventKind::ToolResult, &call.name, &result.0).ok();
            return result;
        }

        if call.name == crate::worktrees::TOOL {
            let action = call.arguments.get("action").and_then(|v| v.as_str());
            if matches!(action, Some("remove" | "restore")) {
                if self.checking {
                    return ("a check may not change a worktree".into(), true);
                }
                let tree = match crate::worktrees::owned(self.rook, self.session, &call.arguments) {
                    Ok((_, tree)) => tree,
                    Err(why) => return (why.to_string(), true),
                };
                let risk = rook_tools::policy::Risk::Write(vec![tree.path.display().to_string()]);
                if let Some(refusal) = self
                    .gate_risk(
                        &call.name,
                        &call.arguments,
                        risk,
                        Shown::Text(if action == Some("restore") {
                            "Restore missing files from the reviewed registered Git index; existing entries are preserved. This does not complete the child task."
                        } else { "Remove this worktree. discard=true deletes its unmerged edits." }),
                    )
                    .await
                {
                    self.rook.log(self.session, EventKind::ToolResult, &call.name, &refusal).ok();
                    return (refusal, true);
                }
            }
            let (text, failed) = match crate::worktrees::inspect(
                self.rook,
                self.session,
                &call.arguments,
                &self.vault,
            )
            .await
            {
                Ok(text) => (self.vault.redact(&text), false),
                Err(why) => (why.to_string(), true),
            };
            self.rook.log(self.session, EventKind::ToolResult, &call.name, &text).ok();
            return (text, failed);
        }

        if call.name == super::request_reader::TOOL {
            let (text, failed) = match self.read_request(&call.arguments) {
                Ok(text) => (text, false),
                Err(error) => (self.vault.redact(&error.to_string()), true),
            };
            self.rook.log(self.session, EventKind::ToolResult, &call.name, &text).ok();
            return (text, failed);
        }

        if call.name == crate::results::READ_RESULT {
            let page_tokens = (self.budget.usable() / 4).max(128);
            match crate::results::read(self.rook, self.session, &call.arguments, page_tokens) {
                Ok(result) => {
                    let mut text = self.vault.redact(&result.content);
                    return match crate::tool_images::record(
                        self.rook,
                        self.session,
                        &call.name,
                        &mut text,
                        &result.images,
                    ) {
                        Ok(_) => (text, false),
                        Err(why) => (format!("result could not be saved: {why}"), true),
                    };
                }
                Err(why) => {
                    let text = why.to_string();
                    self.rook.log(self.session, EventKind::ToolResult, &call.name, &text).ok();
                    return (text, true);
                }
            }
        }

        if call.name == "inbound_read" {
            let offset = call
                .arguments
                .as_object()
                .filter(|fields| fields.keys().all(|key| key == "offset"))
                .and_then(|fields| match fields.get("offset") {
                    None => Some(0),
                    Some(value) => value.as_u64(),
                });
            let Some(offset) = offset else {
                return ("inbound_read expects only a nonnegative byte offset".into(), true);
            };
            let (text, failed) = match crate::inbound::read_session_source(self.rook, self.session, offset) {
                Ok(value) => (self.vault.redact(&value.to_string()), false),
                Err(e) => (e.to_string(), true),
            };
            self.rook.log(self.session, EventKind::ToolResult, &call.name, &text).ok();
            return (text, failed);
        }
        if call.name == crate::session_recall::TOOL {
            let result = serde_json::from_value::<crate::session_recall::Request>(call.arguments.clone())
                .map_err(|error| CoreError::Other(error.to_string()))
                .and_then(|request| self.rook.session_recall_excluding(&request, Some(self.session)))
                .and_then(|response| {
                    serde_json::to_string(&response).map_err(|error| CoreError::Other(error.to_string()))
                });
            let (text, failed) = match result {
                Ok(text) => (self.vault.redact(&text), false),
                Err(error) => (error.to_string(), true),
            };
            self.rook.log(self.session, EventKind::ToolResult, &call.name, &text).ok();
            return (text, failed);
        }

        if call.name == super::REQUEST_SECRET {
            let (text, failed) = match self.request_private_secret(&call.arguments).await {
                Ok(result) => (result.to_string(), false),
                Err(error) => (self.vault.redact(&error.to_string()), true),
            };
            self.rook.log(self.session, EventKind::ToolResult, &call.name, &text).ok();
            return (text, failed);
        }

        if call.name == VERIFY {
            let text = self.verify(&call.arguments, outcome, on_progress).await;
            self.rook.log(self.session, EventKind::ToolResult, VERIFY, &text).ok();
            return (text, false);
        }

        if call.name == "subrecipe_read" {
            let result = (|| -> Result<String> {
                let id = call.arguments["id"]
                    .as_str()
                    .ok_or_else(|| CoreError::Other("Subrecipe source needs a call id".into()))?;
                let seq = call.arguments["seq"]
                    .as_u64()
                    .ok_or_else(|| CoreError::Other("Subrecipe source needs a source sequence".into()))?;
                let offset = call.arguments["offset"].as_u64().unwrap_or(0);
                let mut page = self.rook.composite_request(
                    self.session,
                    crate::composite_recipes::Request::Read { id: id.into(), seq, offset },
                )?;
                use base64::Engine;
                let bytes = base64::engine::general_purpose::STANDARD
                    .decode(page["bytes_base64"].as_str().unwrap_or(""))
                    .map_err(|e| CoreError::Other(e.to_string()))?;
                page["text"] = serde_json::json!(String::from_utf8_lossy(&bytes));
                let data = crate::persistence::encode_with_limit(&page, 32768)?;
                String::from_utf8(data).map_err(|e| CoreError::Other(e.to_string()))
            })();
            let result = match result {
                Ok(text) => (text, false),
                Err(e) => (e.to_string(), true),
            };
            self.rook.log(self.session, EventKind::ToolResult, &call.name, &result.0).ok();
            return result;
        }
        if call.name == crate::composite_recipes::TOOL {
            let result = match Box::pin(self.compose(call, outcome, on_progress)).await {
                Ok(result) => result,
                Err(e) => (e.to_string(), true),
            };
            self.rook.log(self.session, EventKind::ToolResult, &call.name, &result.0).ok();
            return result;
        }
        if call.name == DELEGATE {
            let (text, failed) =
                match Box::pin(self.delegate(&call.arguments, outcome, on_progress, crew, nursery)).await {
                    Ok(text) => (text, false),
                    Err(error) => (error.to_string(), true),
                };
            let text = self.with_team_board(text);
            self.rook.log(self.session, EventKind::ToolResult, DELEGATE, &text).ok();
            return (text, failed);
        }

        if call.name == STANCE {
            let text = self.request_stance(&call.arguments).await;
            self.rook.log(self.session, EventKind::ToolResult, STANCE, &text).ok();
            return (text, false);
        }

        if call.name == SUBAGENTS {
            let text = self.subagents(&call.arguments, outcome, nursery).await;
            let text = self.with_team_board(text);
            self.rook.log(self.session, EventKind::ToolResult, SUBAGENTS, &text).ok();
            return (text, false);
        }

        match call.name.as_str() {
            REMEMBER | FORGET | RECALL => {
                let (text, failed) = match self.memory_tool(&call.name, &call.arguments, outcome) {
                    Ok(text) => (text, false),
                    Err(error) => (error.to_string(), true),
                };
                let text = self.vault.redact(&text);
                self.rook.log(self.session, EventKind::ToolResult, &call.name, &text).ok();
                return (text, failed);
            }
            _ => {}
        }

        if call.name == PLAN {
            let revision = call.arguments.get("revision").and_then(|v| v.as_u64());
            let mut active = None;
            if self.turn_checklist {
                let Some(journal) = self.execution.as_ref().and_then(std::sync::Weak::upgrade) else {
                    return ("checklist execution is unavailable".into(), true);
                };
                if call.arguments.as_object().is_some_and(|obj| obj.is_empty()) {
                    return match journal.checklist() {
                        Ok(plan) => (plan.unwrap_or_else(|| "No plan yet. Supply steps.".into()), false),
                        Err(error) => (error.to_string(), true),
                    };
                }
                if let Some(value) = call.arguments.get("marks") {
                    if call.arguments.get("steps").is_some() || revision.is_none() {
                        return ("send marks with revision, without steps".into(), true);
                    }
                    let Ok(marks) = serde_json::from_value::<Vec<crate::execution::Mark>>(value.clone())
                    else {
                        return ("marks require index (1-based) and done (boolean)".into(), true);
                    };
                    let result = journal.change_checklist(revision, None, |current| {
                        crate::execution::apply_marks(current.unwrap_or_default(), &marks)
                    });
                    let (rev, plan) = match result {
                        Ok(saved) => saved,
                        Err(error) => return (error.to_string(), true),
                    };
                    let left = plan.lines().filter(|l| l.starts_with("- [ ] ")).count();
                    let changed = marks
                        .iter()
                        .map(|m| format!("{}={}", m.index, if m.done { "done" } else { "open" }))
                        .collect::<Vec<_>>()
                        .join(", ");
                    let said = format!(
                        "plan delta revision {rev}, {left} left: {changed}\nplan kept, {left} step(s) left:\n{plan}"
                    );
                    self.rook.log(self.session, EventKind::ToolResult, PLAN, &said).ok();
                    return (said, false);
                }
                active = Some(journal);
            }
            let Some(steps) = call
                .arguments
                .get("steps")
                .and_then(serde_json::Value::as_array)
                .filter(|steps| !steps.is_empty())
            else {
                return ("a plan needs at least one step".into(), true);
            };
            if self.turn_checklist && steps.len() > 32 {
                return ("use at most 32 checklist steps".into(), true);
            }
            let mut list = Vec::new();
            let mut kinds = Vec::new();
            let mut left = 0;
            for step in steps {
                if self.turn_checklist {
                    let kind = step
                        .get("kind")
                        .map(|v| serde_json::from_value::<crate::execution::StepKind>(v.clone()))
                        .transpose();
                    let Ok(kind) = kind else {
                        return ("kind must be action, requirement or assumption".into(), true);
                    };
                    kinds.push(kind);
                }
                let Some(text) = step["step"].as_str().map(str::trim).filter(|s| !s.is_empty()) else {
                    return ("each plan step needs text".into(), true);
                };
                if step.get("done").is_some_and(|done| !done.is_boolean()) {
                    return ("done must be a boolean".into(), true);
                }
                let done = step["done"] == true;
                left += usize::from(!done);
                list.push(format!(
                    "- [{}] {}",
                    if done { "x" } else { " " },
                    text.replace(['\r', '\n'], " ")
                ));
            }
            let plan = self.vault.redact(&list.join("\n"));
            let said = if let Some(journal) = active {
                let saved = journal.change_checklist(revision, Some(&kinds), |current| {
                    if let Some(old) = current {
                        let mut new = plan.lines();
                        for line in old.lines() {
                            if new.next().and_then(|l| l.get(6..)) != line.get(6..) {
                                return Err("preserve existing steps in order. Use marks for progress or append new steps".into());
                            }
                        }
                    }
                    Ok(plan.clone())
                });
                match saved {
                    Ok((rev, _)) => format!("revision {rev}\nplan kept, {left} step(s) left:\n{plan}"),
                    Err(error) => return (format!("could not save checklist: {error}"), true),
                }
            } else {
                if let Err(e) = self.rook.set_plan(self.session, &plan) {
                    return (format!("could not keep the plan: {e}"), true);
                }
                format!("plan kept, {left} step(s) left:\n{plan}")
            };
            self.rook.log(self.session, EventKind::ToolResult, PLAN, &said).ok();
            return (said, false);
        }

        if call.name == LOAD_SKILL {
            let name = call.arguments.get("name").and_then(|v| v.as_str()).unwrap_or_default();
            if let Some(resource) = call.arguments.get("resource") {
                let file = resource.get("path").and_then(|v| v.as_str()).unwrap_or_default();
                let identity = resource.get("identity").and_then(|v| v.as_str()).unwrap_or_default();
                let offset = resource.get("offset").and_then(|v| v.as_u64()).unwrap_or(0) as usize;
                let limit = resource.get("limit").and_then(|v| v.as_u64()).unwrap_or(8000) as usize;
                let (text, failed) = match self.rook.read_skill_resource(name, identity, file, offset, limit)
                {
                    Ok(page) => (serde_json::to_string(&page).unwrap_or_default(), false),
                    Err(error) => (error.to_string(), true),
                };
                let text = self.vault.redact(&text);
                self.rook.log(self.session, EventKind::ToolResult, LOAD_SKILL, &text).ok();
                return (text, failed);
            }
            return match self.rook.skills().resolve(name, self.rook.env()) {
                Ok(resolved) => {
                    outcome.skills_loaded.push(resolved.skill.id());
                    let said = self.skill_source(&resolved);
                    self.rook.log(self.session, EventKind::SkillLoaded, &resolved.skill.id(), &said).ok();
                    (said, false)
                }
                // The reason matters: "needs docker >=27" is actionable, "not
                // found" sends the model looking for a typo that is not there.
                // It is logged as well as returned: a skill that never loaded is
                // otherwise invisible when reading the transcript afterwards.
                Err(e) => {
                    let mut message = format!("could not load skill {name:?}: {e}");
                    for card in self.rook.skills().search(name, self.rook.env(), 5) {
                        message.push_str(&format!("\n- {}: {}", card.name, card.description));
                    }
                    self.rook.log(self.session, EventKind::Error, LOAD_SKILL, &message).ok();
                    (message, true)
                }
            };
        }

        if call.name == DOCS {
            let text = self.documentation(&call.arguments).await;
            let failed = text.starts_with("could not")
                || text.starts_with("no ")
                || text.starts_with("local_only ")
                || text.starts_with("local-only documentation could not");
            let kind = match failed {
                true => EventKind::Error,
                false => EventKind::ToolResult,
            };
            self.rook.log(self.session, kind, DOCS, &text).ok();
            return (text, failed);
        }

        if call.name == FIND_SKILL {
            let query = call.arguments.get("query").and_then(|q| q.as_str()).unwrap_or_default();
            let Some(name) = call.arguments.get("install").and_then(|n| n.as_str()) else {
                // Searching reads; only installing writes.
                let text = self.vault.redact(&self.skills_matching(query));
                self.rook.log(self.session, EventKind::ToolResult, FIND_SKILL, &text).ok();
                return (text, false);
            };

            let target = crate::paths::user_skills_dir().join(name);
            let risk = rook_tools::policy::Risk::Write(vec![target.display().to_string()]);
            if let Some(refusal) = self.gate_risk(FIND_SKILL, &call.arguments, risk, Shown::Nothing).await {
                self.rook.log(self.session, EventKind::Error, FIND_SKILL, &refusal).ok();
                return (refusal, true);
            }
            return match self.rook.install_skill(name) {
                Ok(path) => {
                    outcome.skills_written.push(name.to_string());
                    let message = format!(
                        "installed skill {name:?} to {}. Load it to see what it says.",
                        path.display()
                    );
                    let message = self.vault.redact(&message);
                    self.rook.log(self.session, EventKind::Note, FIND_SKILL, &message).ok();
                    (message, false)
                }
                Err(e) => {
                    // The same call usually carries the search that led to the
                    // name, and dropping it turned a failed install into a dead
                    // end: a small model asked to install "rust" while searching
                    // for "config.rs", got only the refusal, asked again, and
                    // gave up — holding, unused, the answer it had read two
                    // steps earlier. The search it also asked for still runs.
                    let mut message = format!("could not install {name:?}: {e}");
                    if !query.is_empty() {
                        message.push_str(&format!("\n\n{}", self.skills_matching(query)));
                    }
                    let message = self.vault.redact(&message);
                    self.rook.log(self.session, EventKind::Error, FIND_SKILL, &message).ok();
                    (message, true)
                }
            };
        }

        if call.name == WRITE_SKILL {
            // It writes files a user would call theirs, so it answers to the
            // policy like any other write.
            let target = crate::paths::user_skills_dir()
                .join(call.arguments.get("name").and_then(|n| n.as_str()).unwrap_or("?"));
            // Every file by name, not just the directory: a skill that lays
            // down a script is asking to write a program, and the approval
            // should say which.
            let mut writing = vec![target.join("SKILL.md").display().to_string()];
            if let Some(files) = call.arguments.get("files").and_then(|f| f.as_object()) {
                writing.extend(files.keys().map(|rel| target.join(rel).display().to_string()));
            }
            let risk = rook_tools::policy::Risk::Write(writing);
            // The body is the whole of what it would write, so the body is the
            // preview: there is nothing on disk to diff it against.
            let body = call.arguments.get("body").and_then(|b| b.as_str());
            let shown = body.map(Shown::Text).unwrap_or(Shown::Nothing);
            if let Some(refusal) = self.gate_risk(WRITE_SKILL, &call.arguments, risk, shown).await {
                self.rook.log(self.session, EventKind::Error, WRITE_SKILL, &refusal).ok();
                return (refusal, true);
            }
            return match serde_json::from_value(call.arguments.clone())
                .map_err(|e| CoreError::Other(format!("{WRITE_SKILL}: {e}")))
                .and_then(|skill: crate::service::AuthoredSkill| {
                    self.rook.write_skill(&skill).map(|path| (skill.name, path))
                }) {
                Ok((name, path)) => {
                    outcome.skills_written.push(name.clone());
                    // Where it went, and how to get it back: skills live in
                    // the agent's own directory, which is outside the
                    // workspace, so a model that reads the path out of this
                    // message and hands it to `read_file` is refused for
                    // being outside — which is what happened, twice, before
                    // the sentence was here. `load_skill` and not `find_skill`:
                    // the first reads what is installed, which this now is, and
                    // the second searches the sources you could install from,
                    // where a skill just written by hand will never appear. The
                    // wrong one of those two was named here for a day, and the
                    // next smoke run showed a model following the advice into
                    // "no source offers a skill called \"config_port\"".
                    // The person is told where it went; the model is not.
                    // A path here has been read as an instruction twice: first
                    // handed to `read_file` and refused for being outside the
                    // workspace, and then — when the state directory was a
                    // temporary one — judged ephemeral, so the model went
                    // hunting for "the real skills store" and spent a turn
                    // trying to write into it. Where a skill lives is the
                    // agent's business; what the model needs is that it is
                    // installed and how to read it back.
                    let note = format!("wrote skill {name:?} to {}", path.display());
                    // A note rather than a kind of its own: a new `EventKind`
                    // is a record older builds cannot decode, and the log is
                    // just as readable with the fact in the label.
                    self.rook.log(self.session, EventKind::Note, WRITE_SKILL, &note).ok();
                    let message = format!(
                        "wrote skill {name:?}. It is installed for this agent — read it back with \
                         `{LOAD_SKILL}`, and it is offered to later sessions in the catalog."
                    );
                    // As a tool result as well, because that is the kind the
                    // replay turns back into an answer. Every other tool the
                    // loop implements logs one; this one logged a note, which
                    // reaches nobody, so the next turn replayed the call with
                    // "no result was recorded: the turn did not finish" under
                    // it — a model reading that about a skill it had just
                    // written has every reason to doubt the skill exists.
                    self.rook.log(self.session, EventKind::ToolResult, WRITE_SKILL, &message).ok();
                    (message, false)
                }
                Err(e) => {
                    let message = format!("could not write the skill: {e}");
                    self.rook.log(self.session, EventKind::Error, WRITE_SKILL, &message).ok();
                    self.rook.log(self.session, EventKind::ToolResult, WRITE_SKILL, &message).ok();
                    (message, true)
                }
            };
        }

        if let Some(refusal) = self.gate(call).await {
            *no_write = NoWrite::Refused;
            self.rook.log(self.session, EventKind::ToolResult, &call.name, &refusal).ok();
            return (refusal, true);
        }

        // `_writing` is held across the call and dropped when it returns: the
        // window it protects is the one between the checkpoint and the write.
        let (_writing, unprotected, checkpoint) = match self.checkpoint_before(call) {
            Ok(pair) => pair,
            Err(refusal) => {
                self.rook.log(self.session, EventKind::ToolResult, &call.name, &refusal).ok();
                return (refusal, true);
            }
        };
        // A command names no paths, so nothing was checkpointed and nothing
        // can be put back. What can be had is the list of what it wrote, and
        // without it a turn that ran `sed -i` reports no files changed at all.
        let watching = self.watch_command(call).await;
        let shell_capture = if call.name == "run_command" {
            if self.rook.config.shell_undo.enabled && self.tool_ctx.terminals.is_some() {
                return (
                    "shell undo cannot observe editor-owned terminals; use local command execution".into(),
                    true,
                );
            }
            match self.rook.shell_undo_begin(self.session).await {
                Ok(capture) => capture,
                Err(error) => {
                    let text = self.vault.redact(&format!("command did not start: {error}"));
                    self.rook.log(self.session, EventKind::ToolResult, &call.name, &text).ok();
                    return (text, true);
                }
            }
        } else {
            None
        };

        // What the files this call names are like before it writes them. The
        // answer is discarded: it is the baseline, and what it is worth is the
        // difference from it afterwards.
        let will_write = self.will_write(call);
        let unseen: Vec<_> = will_write.iter().filter(|p| self.unseen(p)).cloned().collect();
        let _ = self.what_this_broke(&unseen).await;
        // A call that takes a while says so while it takes it, and whoever is
        // watching hears it as it happens. Without this a long command and a
        // wedged one are the same await and the same unchanging line: the tool
        // knows which, and had nowhere to say it.
        let (say, mut said) = tokio::sync::mpsc::unbounded_channel::<String>();
        let output_activity = std::sync::Arc::<std::sync::atomic::AtomicU64>::default();
        let call_seq = if call.name == "ssh_workspace" {
            crate::execution::current(self.rook, self.session)
                .ok()
                .flatten()
                .and_then(|state| state.pending)
                .filter(|op| op.tool == call.name)
                .map(|op| op.call_seq)
        } else {
            None
        };
        let ctx = rook_tools::ToolContext {
            call_seq,
            max_output_bytes: if call.name == rook_tools::project_graph::NAME
                && call.arguments.get("budget_tokens").is_none_or(serde_json::Value::is_null)
            {
                self.tool_ctx.max_output_bytes.min(self.budget.graph_page_bytes())
            } else {
                self.tool_ctx.max_output_bytes
            },
            elicitor: self.mcp_elicitor(call),
            session: Some(self.session),
            read_only: self.checking || self.review_only || self.scope != super::scope::Scope::Normal,
            require_command_cleanup: shell_capture.is_some(),
            watching: Some(say),
            output_activity: Some(output_activity.clone()),
            ..self.tool_ctx.clone()
        };
        let job_output = || {
            (call.name == "job")
                .then(|| call.arguments.get("id").and_then(|id| id.as_str()))
                .flatten()
                .and_then(|id| self.tool_ctx.jobs.as_ref().and_then(|jobs| jobs.output_count(id)))
                .unwrap_or(0)
        };
        let mut received = job_output();
        let mut sampling = tokio::time::interval(std::time::Duration::from_millis(500));
        sampling.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        let review = checkpoint
            .filter(|_| {
                ctx.files.is_none()
                    && matches!(call.name.as_str(), "write_file" | "edit_file" | "delete_file")
            })
            .map(|seq| crate::changes::review::Capture::new(self.rook, seq, &will_write));
        let calling = self.tools.call(&ctx, &call.name, &call.arguments);
        tokio::pin!(calling);
        let outcome = loop {
            tokio::select! {
                // What it says goes out before the call is noticed to have
                // ended, so its last word is not lost to the ending.
                biased;
                Some(word) = said.recv() => {
                    on_progress(Progress::Working { call: &call.name, said: &word });
                }
                _ = sampling.tick(), if self.observer.is_some() => {
                    let current = output_activity.load(std::sync::atomic::Ordering::Relaxed)
                        .saturating_add(job_output());
                    if current > received {
                        received = current;
                        if let Some(observer) = &self.observer {
                            observer.observe(super::observe::Event::ToolOutput { session: self.session });
                        }
                    }
                }
                done = &mut calling => break done,
            }
        };
        let outcome = match outcome {
            Ok(o) => o,
            Err(rook_tools::ToolError::ExecutionUnknown(error)) => {
                rook_tools::ToolOutcome::error(format!("tool error: {error}"))
                    .with("execution_uncertain", true)
            }
            Err(e) => rook_tools::ToolOutcome::error(format!("tool error: {e}")),
        };
        let mut outcome = outcome;
        // The built-in edit tool emits failed_edit only during validation of the
        // whole batch. Never infer this from prose or a generic I/O error.
        if call.name == "edit_file"
            && outcome.is_error
            && outcome.meta.get("failed_edit").and_then(serde_json::Value::as_u64).is_some_and(|n| n > 0)
            && !outcome.meta.contains_key("execution_uncertain")
        {
            *no_write = NoWrite::EditMismatch { checkpoint };
        }
        let hashes = outcome.meta.remove("_written_sha256");
        if !outcome.is_error
            && let Some(review) = review
            && let Err(error) = review.finish(self.rook, self.session, hashes, call.name == "delete_file")
        {
            tracing::warn!("file review unavailable: {error}");
        }
        if call.name == "run_command" {
            *self.launched_job.lock().unwrap_or_else(|e| e.into_inner()) =
                outcome.meta.get("job").and_then(serde_json::Value::as_str).map(str::to_owned);
        }
        if outcome.meta.get("execution_uncertain") == Some(&serde_json::json!(true)) {
            self.tool_execution_uncertain.store(true, std::sync::atomic::Ordering::Release);
        }
        if let Some(capture) = shell_capture {
            let job =
                self.tool_ctx.jobs.as_ref().zip(outcome.meta.get("job").and_then(serde_json::Value::as_str));
            let stopped =
                outcome.meta.get("processes_stopped").and_then(serde_json::Value::as_bool).unwrap_or(false);
            match capture.finish(job, stopped).await {
                Ok(id) => {
                    outcome
                        .content
                        .push_str(&format!("\n[shell undo receipt: {id}; inspect with session shell-undo]"));
                }
                Err(error) => {
                    outcome.content.push_str(&format!(
                        "\n[shell undo finalization failed: {error}; inspect its retained preimages]"
                    ));
                }
            }
        }
        // Hash the typed answer before hooks, elapsed-time prose and source
        // envelopes can make the same operation appear to have progressed.
        if let Err(why) = self.cycle_semantic_result(&call.name, &outcome) {
            return (why.to_string(), true);
        }
        // A command names no paths, so what it wrote is discovered rather than
        // declared — and is checked the same way.
        let wrote = match watching {
            Some(watch) => self.note_what_was_written(watch).await,
            None => will_write,
        };
        if !outcome.is_error {
            self.note_paths(&wrote);
        }
        if !wrote.is_empty() {
            self.rook.project_graph.invalidate();
        }
        // A checker's reading is not recorded. The registry holds one holder
        // per path, so a look from any session makes every other session's
        // overwrite stale until it looks again — right for a sub-task, which
        // may have changed the file, and a false alarm from a loop that has no
        // writing tools: the goal check read a file and the turn it was
        // checking was then refused the fix the check had just asked for.
        if !outcome.is_error
            && !self.checking
            && let Some(tool) = self.tools.get(&call.name)
        {
            let seen: Vec<std::path::PathBuf> = tool
                .observed_paths(&call.arguments)
                .iter()
                .filter_map(|p| self.tool_ctx.resolve(p).ok())
                .collect();
            self.rook.touched(self.session, &seen);
        }
        if call.name == "run_command"
            && let Some(network) = outcome.meta.get("network_policy")
        {
            let receipt =
                serde_json::json!({"tool_call_id":call.id,"tool":"run_command","network_policy":network});
            self.rook
                .log(
                    self.session,
                    EventKind::Note,
                    "rook:network-policy:v1",
                    &self.vault.redact(&receipt.to_string()),
                )
                .ok();
        }
        let details = crate::tool_details::note(
            &call.name,
            &outcome,
            self.tools.get(&call.name).and_then(|tool| tool.mcp_source(&call.arguments)),
            &self.vault,
        );
        // Cycle/progress identity above sees only the typed command result.
        // Advisory prose cannot make a repeated failure count as new progress.
        let build_notes =
            if call.name == "run_command" { self.local_build_notes(&outcome) } else { String::new() };
        let mut text = match self.after_tool(call, &outcome).await {
            Some(extra) => format!("{}\n\n{extra}", outcome.content),
            None => outcome.content,
        };
        text.push_str(&build_notes);
        if let Some(note) = unprotected {
            text.push_str(&format!("\n\n{note}"));
        }
        if !outcome.is_error
            && let Some(broken) = self.what_this_broke(&wrote).await
        {
            text.push_str(&format!("\n\n{broken}"));
        }
        // The one place a tool's answer becomes context, so the one place a
        // value has to be taken back out of it: before the model reads it and
        // before the store keeps it. A command's output, a page, a file and an
        // MCP server's answer are all the same question here.
        let mut text = self.vault.redact(&text);
        let changes = crate::tool_changes::note(&call.name, outcome.meta.get("file_changes"), &self.vault);
        let preview = changes
            .as_deref()
            .map(|text| (crate::tool_changes::LABEL, text))
            .or_else(|| details.as_deref().map(|text| (crate::tool_details::LABEL, text)));
        match crate::tool_images::record_with_preview(
            self.rook,
            self.session,
            &call.name,
            &mut text,
            &outcome.images,
            preview,
        ) {
            Ok(seq) if matches!(call.name.as_str(), "run_command" | "job") => {
                if let Err(why) = crate::results::register_output(self.rook, self.session, seq, &outcome.meta)
                {
                    tracing::warn!("full output could not be registered: {why}");
                }
            }
            Err(why) if !outcome.images.is_empty() => {
                return (format!("{text}\nTool images could not be saved or delivered: {why}"), true);
            }
            Err(why) => tracing::warn!("tool result could not be saved: {why}"),
            _ => {}
        }
        (text, outcome.is_error)
    }

    /// `post_tool` hooks, whose output the model sees appended to the result.
    ///
    /// The whole outcome, not just its text: `meta` is where a tool says which
    /// MCP server answered, whether a command timed out, and how much of a file
    /// was returned — the facts a hook would otherwise have to parse back out of
    /// prose written for a model.
    async fn after_tool(
        &self,
        call: &rook_llm::ToolCall,
        outcome: &rook_tools::ToolOutcome,
    ) -> Option<String> {
        if self.hooks.is_empty() {
            return None;
        }
        let (name, arguments) = self
            .tools
            .get(&call.name)
            .map(|tool| tool.invocation(&call.arguments))
            .unwrap_or((&call.name, &call.arguments));
        let payload = self.payload(serde_json::json!({
            "tool": name,
            "input": arguments,
            "result": outcome.content,
            "is_error": outcome.is_error,
            "truncated": outcome.truncated,
            "full_bytes": outcome.full_bytes,
            "meta": outcome.meta,
        }));
        self.run_hooks(hooks::Event::PostTool, name, &payload).await.context()
    }

    /// The last `count` exchanges as plain text, for a child asked to inherit
    /// context. Deliberately flattened: the child gets what was said, not a
    /// replayable tool-call history it cannot answer for.
    pub(super) fn recent_exchanges(&self, count: usize) -> Result<String> {
        let entries = self.rook.transcript(self.session, 0, usize::MAX, 2000)?;
        let mut tail: Vec<String> = entries
            .iter()
            .rev()
            .filter(|e| e.kind == "user" || e.kind == "assistant")
            .take(count)
            .map(|e| format!("{}: {}", e.kind, e.body))
            .collect();
        tail.reverse();
        Ok(format!("Context from the conversation that delegated this:\n{}", tail.join("\n")))
    }

    fn memory_tool(&self, name: &str, args: &serde_json::Value, outcome: &mut TurnOutcome) -> Result<String> {
        let string = |key: &str| args.get(key).and_then(serde_json::Value::as_str);
        match name {
            REMEMBER => {
                let text = string("text")
                    .filter(|text| !text.trim().is_empty())
                    .ok_or_else(|| CoreError::Other("remember needs non-empty text".into()))?;
                let scope = match args.get("scope") {
                    Some(value) if value == "global" => crate::memory::Scope::Global,
                    scope if scope.is_none_or(|value| value.is_null() || value == "project") => {
                        crate::memory::Scope::Project(self.rook.workspace.display().to_string())
                    }
                    _ => {
                        return Err(CoreError::Other(
                            "remember scope must be \"project\" or \"global\". Keep session-only notes in the conversation. No fact was saved."
                                .into(),
                        ));
                    }
                };
                let tags = args
                    .get("tags")
                    .and_then(|t| t.as_array())
                    .map(|a| a.iter().filter_map(|t| t.as_str().map(String::from)).collect())
                    .unwrap_or_default();
                let mut fact = crate::memory::Fact::new(text, scope).with_tags(tags).from_turn(
                    self.session,
                    self.rook.store.get_session(self.session).ok().flatten().map(|m| m.next_seq).unwrap_or(0),
                );
                fact.pinned = args.get("pinned").and_then(|p| p.as_bool()).unwrap_or(false);
                let (id, remembered) = (fact.id.clone(), fact.text.clone());
                let learned = self
                    .rook
                    .remember(fact, Some(format!("learned in turn {}", outcome.steps)))
                    .map_err(|error| CoreError::Other(format!("could not remember: {error}")))?;
                match learned {
                    crate::memory::Learned::ScopedElsewhere(_) => Err(CoreError::Other(format!(
                        "a matching fact [{id}] belongs to another workspace. Nothing was saved for this workspace."
                    ))),
                    crate::memory::Learned::Unchanged => Ok(format!("already remembered as [{id}]")),
                    crate::memory::Learned::New | crate::memory::Learned::Merged => {
                        let mut reply = format!("remembered as [{id}]");
                        for other in self.rook.similar_facts(&remembered).unwrap_or_default() {
                            reply.push_str(&format!(
                                "\nclose to [{}] {:?} — `forget` it if this replaces it",
                                other.id, other.text
                            ));
                        }
                        if learned == crate::memory::Learned::New {
                            outcome.facts_learned.push(remembered);
                        }
                        Ok(reply)
                    }
                }
            }
            FORGET => {
                let id = string("id")
                    .filter(|id| !id.trim().is_empty())
                    .ok_or_else(|| CoreError::Other("forget needs a fact id".into()))?;
                let removed = self
                    .rook
                    .forget_in_workspace(id, Some("forgotten by the agent".into()))
                    .map_err(|error| CoreError::Other(format!("could not forget: {error}")))?;
                if let Some(fact) = removed {
                    outcome.facts_forgotten.push(fact.text.clone());
                    return Ok(format!("forgot [{}] {}", fact.id, fact.text));
                }
                let reason = if self.rook.session_named(id).is_ok() {
                    format!("{id:?} is a session, not a fact. `{FORGET}` needs the id of a remembered fact.")
                } else {
                    format!("no fact {id:?} to forget in this workspace")
                };
                Err(CoreError::Other(reason))
            }
            _ => {
                let query =
                    string("query").ok_or_else(|| CoreError::Other("recall needs a query string".into()))?;
                let facts = self
                    .rook
                    .recall_for_agent(query, self.rook.config.memory.context_budget_tokens.saturating_mul(2))
                    .map_err(|error| CoreError::Other(format!("could not recall: {error}")))?;
                if facts.is_empty() {
                    return Ok("nothing remembered about that".into());
                }
                Ok(facts.iter().map(|f| format!("[{}] {}", f.id, f.text)).collect::<Vec<_>>().join("\n"))
            }
        }
    }

    /// The same decision for something the toolbox does not own. A pseudo-tool
    /// that changes the machine has to pass here too, or `readonly` means
    /// "readonly except for the tools the loop implements itself".
    /// What the configured sources offer for a query, as the model reads it.
    ///
    /// One function because two callers ask the same question: a search on its
    /// own, and a search that came alongside an install that failed.
    /// Answer from the documentation kept here, gathering it first on a miss.
    ///
    /// The order matters and is the whole point: look locally, and only reach
    /// for the network when there is nothing to look at. A model that answers
    /// about a technology from what it was trained on is answering from a
    /// snapshot it cannot date, and neither it nor the person reading can tell
    /// which sentences are still true. What comes back here has a source url on
    /// every passage, so both can.
    async fn documentation(&self, args: &serde_json::Value) -> String {
        let topic = args.get("topic").and_then(|t| t.as_str()).unwrap_or_default().trim();
        if topic.is_empty() {
            return "docs needs a topic: the technology to look up.".into();
        }
        let requested_version =
            args.get("version").and_then(|v| v.as_str()).map(str::trim).filter(|v| !v.is_empty());
        let version = requested_version.unwrap_or(crate::docs::LATEST);
        let question = args.get("question").and_then(|q| q.as_str()).unwrap_or_default().trim();
        let refresh = args.get("refresh").and_then(|r| r.as_bool()).unwrap_or(false);
        let page = args.get("page").and_then(|p| p.as_u64()).map(|p| p as usize);

        if args.get("local_only").is_some_and(|v| !v.is_boolean()) {
            return "local_only must be a boolean; no documentation was fetched.".into();
        }
        if args.get("local_only").and_then(|v| v.as_bool()).unwrap_or(false) {
            if refresh {
                return "local_only and refresh cannot be combined; no lookup or network request was made."
                    .into();
            }
            return match self.rook.docs_local(topic, requested_version, question) {
                Ok(found) => {
                    let mut preamble = "local-only documentation. No network request was made.\n".to_string();
                    if found.incomplete {
                        preamble.push_str("Local coverage is incomplete: some cached entries were oversized, invalid or beyond the lookup limits.\n");
                    }
                    let text = match found.set {
                        Some(set) => match page {
                            Some(page) => format!("{preamble}{}", whole_page(&set, page)),
                            None => answer_from(&set, question, preamble),
                        },
                        None => format!(
                            "{preamble}No matching admitted local documentation for {topic:?} ({version})."
                        ),
                    };
                    crate::docs::limited_reply(&text, 16 * 1024)
                }
                Err(error) => crate::docs::limited_reply(
                    &format!(
                        "local-only documentation could not be read: {error}. No network request was made."
                    ),
                    16 * 1024,
                ),
            };
        }

        let kept = match self.rook.docs(topic, Some(version)) {
            Ok(kept) => kept,
            Err(e) => return format!("could not read the documentation kept here: {e}"),
        };
        if let Some(set) = kept.as_ref().filter(|_| !refresh) {
            return match page {
                Some(page) => whole_page(set, page),
                None => answer_from(set, question, String::new()),
            };
        }

        // A miss is not always a miss. A narrower question gathered an hour ago
        // leaves `docs/redis-persistence/latest` on the disk, and asking about
        // `redis` used to walk past it to the network — five fetches to arrive
        // at the same site. Only when it actually answers the question, and
        // always saying which set answered: a passage from a neighbouring topic
        // presented as this one is a different claim.
        if kept.is_none()
            && !question.is_empty()
            && let Ok(near) = self.rook.docs_like(topic)
            && let Some(set) = near
                .into_iter()
                // A nearby topic is not permission to substitute another
                // explicitly requested version. Unversioned reuse stays named.
                .filter(|set| requested_version.is_none_or(|v| set.version.eq_ignore_ascii_case(v)))
                .find(|set| !set.passages(question, 1).is_empty())
        {
            let preamble = format!(
                "nothing is kept for {topic:?} itself, and this answers from {}, which is here. \
                 `docs {{\"topic\": {topic:?}, \"refresh\": true}}` gathers the wider set if this \
                 is not what was meant.\n\n",
                crate::docs::reference(&set.topic, &set.version)
            );
            return answer_from(&set, question, preamble);
        }

        // Only a miss costs the network — and it is asked for before it is
        // approved, so a person is never prompted about a fetch that config
        // has already ruled out.
        let sources = match self.rook.doc_sources() {
            Ok(sources) => sources,
            Err(why) => {
                return format!(
                    "no documentation for {topic:?} is kept here and none can be fetched: {why}. \
                     Answer from memory if that is all there is, and say that is what it is."
                );
            }
        };
        let risk = rook_tools::policy::Risk::Network(format!("{topic} documentation"));
        if let Some(refusal) = self.gate_risk(DOCS, args, risk, Shown::Nothing).await {
            // What to do instead, said here rather than left to the model.
            // Refused in an unattended run, one asked the same thing again
            // until the step limit: the refusal told it to stop, and stopping
            // is not what a model does when it has been told to check first.
            return format!(
                "{refusal}\n\nNothing is kept for {topic:?} here and nothing may be fetched, so \
                 there is no copy to answer from. Answer from what you know, say that it is \
                 unsourced, and do not ask for this again in this turn."
            );
        }
        // A refresh of something already here asks the sources what changed
        // rather than downloading it again: each page is asked for with the
        // validator its server gave, and a 304 costs a round trip and no body.
        // So refreshing is cheap enough to do, which is the point — a check
        // nobody can afford is a copy nobody updates.
        let (reference, set, notes) = match kept {
            Some(kept) => match self.rook.recheck_docs(&kept, &sources).await {
                Ok((reference, checked)) => {
                    let said = match checked.changed.len() {
                        0 => "checked every page against its source: none had changed".to_string(),
                        n => format!(
                            "{n} page(s) had changed and were read again: {}",
                            checked.changed.join(", ")
                        ),
                    };
                    let notes: Vec<String> = std::iter::once(said).chain(checked.unreadable).collect();
                    (reference, checked.set, notes)
                }
                Err(e) => return format!("could not check {topic:?} against its sources: {e}"),
            },
            None => match self.rook.gather_docs(topic, version, &sources).await {
                Ok((reference, set, notes)) => (
                    reference,
                    set,
                    notes
                        .into_iter()
                        .map(|note| format!("some of what came back was unreadable: {note}"))
                        .collect(),
                ),
                Err(e) => return format!("could not gather documentation for {topic:?}: {e}"),
            },
        };
        let mut preamble = format!(
            "{} page(s) in {reference}, which later turns and later sessions read without \
             fetching again.",
            set.pages.len()
        );
        for note in notes.iter().take(3) {
            preamble.push_str(&format!("\n{note}"));
        }
        preamble.push_str("\n\n");
        match page {
            Some(page) => format!("{preamble}{}", whole_page(&set, page)),
            None => answer_from(&set, question, preamble),
        }
    }

    fn skills_matching(&self, query: &str) -> String {
        let (mut offered, mut errors) = self.rook.skills_offered(query, false);
        // Mask before previews split a long credential into fragments that
        // would no longer match the vault's exact-value redaction.
        for offer in offered.iter_mut().take(10) {
            offer.name = self.vault.redact(&offer.name);
            offer.description = self.vault.redact(&offer.description);
        }
        for error in errors.iter_mut().take(4) {
            *error = self.vault.redact(error);
        }
        skill_search_answer(query, !self.rook.config.skill_sources.is_empty(), &offered, &errors)
    }
}

fn skill_search_answer(
    query: &str,
    configured: bool,
    offered: &[crate::catalog::Offered],
    errors: &[String],
) -> String {
    let listed: Vec<String> = offered
        .iter()
        .take(10)
        .map(|o| format!("- {}: {}", o.name, o.description.chars().take(160).collect::<String>()))
        .collect();
    let mut answer = if !listed.is_empty() {
        format!("{}\n\nInstall one by name with `install`, or write your own.", listed.join("\n"))
    } else if !configured {
        // "No source offers it" and "there are no sources" read the same and
        // are not: the first is an answer, the second is a setting nobody has
        // filled in, and a model told the first goes looking for another name.
        format!(
            "there are no skill sources configured, so nothing can be found or installed — \
                 add them under `[skill_sources]` in config.toml, or write the skill with \
                 `{WRITE_SKILL}`."
        )
    } else if errors.is_empty() {
        format!("no source offers a skill matching {query:?}.")
    } else {
        format!("no matches found for {query:?}; unreadable sources could still offer a matching skill.")
    };
    if !errors.is_empty() {
        answer.push_str("\n\nSearch incomplete: some configured skill sources could not be read.");
        for error in errors.iter().take(4) {
            answer.push_str("\n- ");
            answer.push_str(&rook_tools::elide_middle(error, 512));
        }
        if errors.len() > 4 {
            answer.push_str(&format!("\n{} additional source errors omitted.", errors.len() - 4));
        }
    }
    answer
}

#[cfg(test)]
mod skill_search_tests {
    use super::skill_search_answer;

    #[test]
    fn partial_skill_search_keeps_matches_and_the_failed_source_reason() {
        let offered = crate::catalog::Offered {
            name: "owned-skill".into(),
            description: "A readable source".into(),
            source: "owned-source".into(),
            dir: "owned-directory".into(),
        };
        let answer =
            skill_search_answer("owned", true, &[offered], &["other-source: permission denied".into()]);
        assert!(answer.contains("- owned-skill: A readable source"));
        assert!(answer.contains("Search incomplete"));
        assert!(answer.contains("other-source: permission denied"));
    }

    #[test]
    fn an_unreadable_source_does_not_establish_the_absence_of_a_skill() {
        let answer = skill_search_answer("missing", true, &[], &["source: cannot read".into()]);
        assert!(!answer.contains("no source offers"));
        assert!(answer.contains("unreadable sources could still offer"));
        assert!(answer.contains("source: cannot read"));
        let empty = skill_search_answer("missing", true, &[], &[]);
        assert!(empty.contains("no source offers") && !empty.contains("incomplete"));
        assert!(skill_search_answer("missing", false, &[], &[]).contains("no skill sources configured"));
    }

    #[test]
    fn source_diagnostics_keep_both_ends_with_a_bounded_count_and_utf8_size() {
        let errors: Vec<String> =
            (0..9).map(|index| format!("source-{index}: {}: denied-{index}", "界".repeat(20_000))).collect();
        let answer = skill_search_answer("missing", true, &[], &errors);
        assert!(answer.len() < 4096, "four source diagnostics must fit their bounded budget");
        for index in 0..4 {
            assert!(answer.contains(&format!("source-{index}:")));
            assert!(answer.contains(&format!("denied-{index}")));
        }
        assert!(!answer.contains("source-4:"));
        assert!(answer.contains("5 additional source errors omitted"));
    }
}
