//! Turn admission and closing: hooks, recipes, execution receipts and persistence.

use super::{AgentLoop, Progress, TurnOutcome};
use crate::error::{CoreError, Result};
use crate::hooks;
use rook_store::EventKind;

pub(super) enum Incoming {
    Live(String),
    Directed(u64, String),
    Session { id: String },
    Durable { run: rook_proto::work::RunIdentity, id: String },
}

impl AgentLoop<'_> {
    pub(super) async fn run_hooks(
        &self,
        event: hooks::Event,
        subject: &str,
        payload: &serde_json::Value,
    ) -> hooks::Outcome {
        if !self.hooks.has_ui() {
            return self.hooks.run(event, subject, payload).await;
        }
        self.hooks
            .run_with_ui(
                event,
                subject,
                payload,
                &self.rook.config.extension_ui,
                self.asker.as_deref(),
                |batch| {
                    if let Err(why) = batch.record(self.rook, self.session, |value| self.vault.redact(value))
                    {
                        tracing::warn!("extension display record failed: {why}");
                    }
                },
            )
            .await
    }
    fn report_prompt_admission(&self, turn: &str, progress: &mut impl FnMut(Progress<'_>)) {
        if self.depth == 0
            && let Some(key) = &self.submission_key
            && let Some((_, id)) = key.rsplit_once('/')
            && !id.is_empty()
            && id.len() <= 64
        {
            progress(Progress::PromptAdmitted { id, turn });
        }
    }

    pub(super) fn refresh_managed_work(&mut self) -> Result<()> {
        // /goal can promote a turn after its AgentLoop has been constructed.
        // Attach at every safe boundary so pause and steering apply to that
        // already-running turn too, before the supervisor starts its next stage.
        if self.managed_work.is_none() && self.depth == 0 {
            self.managed_work = crate::work::managed::for_session(self.rook, self.session)?
                .filter(|run| !run.status.terminal())
                .map(|run| run.identity());
        }
        Ok(())
    }

    pub(super) fn managed_stopped(&self) -> Result<bool> {
        self.managed_work.as_ref().map_or(Ok(false), |run| crate::work::managed::should_stop(self.rook, run))
    }

    pub(super) fn incoming(&mut self) -> Result<Vec<Incoming>> {
        self.refresh_managed_work()?;
        if self.managed_stopped()? {
            return Ok(Vec::new());
        }
        let mut messages: Vec<_> = self.interjections.take().into_iter().map(Incoming::Live).collect();
        // Keep directed input separate from the queue relayed to all descendants.
        if let Some((id, text)) = self.observer.as_ref().and_then(|o| o.take_instruction(self.session)) {
            messages.push(Incoming::Directed(id, text));
        }
        messages.extend(
            crate::message_queue::pending(self.rook, self.session)?
                .into_iter()
                .map(|id| Incoming::Session { id }),
        );
        if let Some(run) = &self.managed_work {
            messages.extend(
                crate::work::managed::pending(self.rook, run)?
                    .into_iter()
                    .map(|id| Incoming::Durable { run: run.clone(), id }),
            );
        }
        Ok(messages)
    }

    pub(super) fn hear(
        &self,
        incoming: &Incoming,
        messages: &mut Vec<rook_llm::Message>,
        progress: &mut impl FnMut(Progress<'_>),
    ) -> Result<()> {
        let (text, receipt) = match incoming {
            Incoming::Live(text) | Incoming::Directed(_, text) => {
                self.rook.log(self.session, EventKind::UserMessage, "while running", text)?;
                (text.clone(), None)
            }
            Incoming::Session { id } => {
                let Some(accepted) =
                    crate::message_queue::accept(self.rook, self.session, id, self.managed_work.as_ref())?
                else {
                    return Ok(());
                };
                (accepted.text, Some(accepted.receipt))
            }
            Incoming::Durable { run, id } => {
                let Some(accepted) = crate::work::managed::accept(self.rook, run, self.session, id)? else {
                    return Ok(());
                };
                (accepted.text, Some(accepted.receipt))
            }
        };
        self.reset_tool_cycles()?;
        progress(Progress::Heard { text: &text, receipt: receipt.as_ref() });
        messages.push(rook_llm::Message::user(text));
        if let Incoming::Directed(id, _) = incoming
            && let Some(observer) = &self.observer
        {
            observer.instruction_received(self.session, *id);
        }
        Ok(())
    }

    pub(super) fn hear_all(
        &self,
        incoming: Vec<Incoming>,
        messages: &mut Vec<rook_llm::Message>,
        progress: &mut impl FnMut(Progress<'_>),
        corrections: &mut crate::completion::Corrections,
    ) -> Result<bool> {
        let before = messages.len();
        for entry in incoming {
            self.hear(&entry, messages, progress)?;
        }
        for message in &messages[before..] {
            corrections.accept(&message.content);
        }
        Ok(messages.len() > before)
    }

    pub(super) fn prepare_recipe(&mut self, prompt: &str) -> Result<Option<String>> {
        self.effective_options = None;
        let prepared = match self.prepared_recipe.take() {
            Some(recipe) => Some(recipe),
            None => crate::recipes::prepare(self.rook, prompt, &self.options)?,
        };
        self.selected_recipe = None;
        let mut prepared_prompt = None;
        self.recipe_skill = None;
        self.recipe_output = false;
        if let Some(recipe) = prepared {
            self.equipment = self.equipment.intersect(&recipe.equipment);
            if self.external_executor.is_some() && self.equipment.restricted() {
                return Err(CoreError::Other(
                    "recipe equipment restrictions cannot be enforced by an external ACP executor".into(),
                ));
            }
            if let Some(allowed) = &self.equipment.mcp {
                self.tools.restrict_mcp(allowed, self.rook.config.mcp_catalog);
            }
            let available = self.tool_specs();
            self.equipment.preflight(&available, &self.tools.mcp_server_names())?;
            self.selected_recipe = Some((recipe.definition, recipe.values));
            self.effective_options = Some(recipe.options);
            self.recipe_skill = recipe.skill;
            self.recipe_output = recipe.output_needs_approval;
            if let Some(model) = recipe.model {
                self.provider = crate::models::provider_for(&self.rook.config, &self.vault, &model)?.into();
                self.reset_phase_route();
                self.budget = crate::compaction_policy::budget(
                    &self.rook.config,
                    self.provider.configured_source(),
                    self.rook.window_to_budget(self.provider.as_ref()),
                );
                self.rook.store.update_session(self.session, |meta| meta.model = model.clone())?;
            }
            if let Some(steps) = recipe.limits.steps {
                self.max_steps = self.max_steps.min(steps);
            }
            if let Some(tokens) = recipe.limits.tokens {
                self.max_turn_tokens =
                    if self.max_turn_tokens == 0 { tokens } else { self.max_turn_tokens.min(tokens) };
            }
            if let Some(seconds) = recipe.limits.seconds {
                self.max_turn_secs =
                    if self.max_turn_secs == 0 { seconds } else { self.max_turn_secs.min(seconds) };
            }
            if self.depth > 0 && self.max_turn_secs > 0 {
                let by = std::time::Instant::now()
                    .checked_add(std::time::Duration::from_secs(self.max_turn_secs))
                    .ok_or_else(|| {
                        CoreError::Other("Subrecipe deadline exceeds the supported clock".into())
                    })?;
                self.by = Some(self.by.map_or(by, |old| old.min(by)));
            }
            prepared_prompt = Some(recipe.prompt);
        }
        Ok(prepared_prompt)
    }

    pub(super) async fn begin_turn<F: FnMut(Progress<'_>)>(
        &mut self,
        prompt: &str,
        on_progress: &mut F,
    ) -> Result<Option<String>> {
        let journal = self
            .execution
            .as_ref()
            .and_then(std::sync::Weak::upgrade)
            .ok_or_else(|| CoreError::Other("execution receipt is missing".into()))?;
        if let Some(admitted) = journal.recovered_prompt(prompt)? {
            self.began_at_seq = admitted.seq;
            self.prompt_context = admitted.prompt_context;
            *self.session_context.lock().unwrap_or_else(|e| e.into_inner()) = admitted.context;
            self.report_prompt_admission(journal.turn(), on_progress);
            if self.depth == 0 && self.max_turn_secs > 0 {
                self.by =
                    Some(std::time::Instant::now() + std::time::Duration::from_secs(self.max_turn_secs));
            }
            return Ok(None);
        }
        self.rook.name_session_from(self.session, prompt).ok();
        let setup = if self.hooks.is_empty() {
            None
        } else {
            Some(self.record_background("harness:prompt hooks", "configured session_start and prompt hooks")?)
        };
        self.run_session_hooks().await;
        if !self.policy.is_fixed_read_only() && self.rook.recovery_block(self.session)?.is_none() {
            self.offer_language_server().await;
            self.offer_server_update().await;
        }
        let gate = self
            .run_hooks(hooks::Event::Prompt, prompt, &self.payload(serde_json::json!({ "prompt": prompt })))
            .await;
        if let Some(rook_tools::policy::Decision::Deny(ref why)) = gate.decision {
            if let Some(setup) = setup {
                setup.finish("prompt hooks refused admission")?;
            }
            return Err(CoreError::Other(format!("the turn was refused before it began: {why}")));
        }

        let journal = self
            .execution
            .as_ref()
            .and_then(std::sync::Weak::upgrade)
            .ok_or_else(|| CoreError::Other("execution receipt is missing".into()))?;
        self.prompt_context = gate.context();
        if let Some(context) = &self.prompt_context {
            self.rook.log(self.session, EventKind::Note, "hook", context)?;
        }
        // Borrow the hook context until admission checks its size; cloning here
        // would spend the memory before the recovery limit can reject it.
        let (sequence, receipt) = {
            let context = self.session_context.lock().unwrap_or_else(|e| e.into_inner());
            let context = context.as_deref().unwrap_or_default();
            // The actual sequence commits with admission even when another
            // writer appended a note while the hooks were running.
            let previous = self.rook.store.replay_boundary(self.session)?;
            let origin = if self.policy.is_fixed_read_only() {
                rook_store::replay::PHONE
            } else if previous.phone {
                if super::carrying_on(prompt) || prompt == super::CARRY_ON {
                    return Err(CoreError::Other(
                        "Phone session changed during admission. Retry /continue.".into(),
                    ));
                }
                rook_store::replay::LOCAL
            } else {
                ""
            };
            if self.turn_options().attachments.is_empty() {
                journal.admit_prompt(
                    self.rook,
                    &self.vault.redact(prompt),
                    prompt,
                    origin,
                    Some(context),
                    self.prompt_context.as_deref(),
                )?
            } else {
                let message = crate::attachments::encode(prompt, &self.turn_options().attachments)?;
                journal.admit_prompt(
                    self.rook,
                    &self.vault.redact(prompt),
                    &message,
                    crate::attachments::LABEL,
                    Some(context),
                    self.prompt_context.as_deref(),
                )?
            }
        };
        self.report_prompt_admission(journal.turn(), on_progress);
        if let Some(setup) = setup {
            setup.finish("prompt hooks returned and prompt admitted")?;
        }
        self.began_at_seq = sequence;
        if let Some(receipt) = receipt {
            on_progress(Progress::Heard { text: prompt, receipt: Some(&receipt) });
        }
        // Set here and not in `new`: a front end builds the loop and may hold
        // it before there is a prompt, and what is being bounded is the turn.
        // Only at the top, because a sub-agent is given the parent's and a
        // fresh one each would be the multiplication this exists to stop.
        if self.depth == 0 && self.by.is_none() && self.max_turn_secs > 0 {
            self.by = Some(std::time::Instant::now() + std::time::Duration::from_secs(self.max_turn_secs));
        }

        if let Some(recipe) = &self.options.recipe {
            let settings = serde_json::json!({
                "recipe":recipe.path,"model":self.provider.id(),"skill":self.recipe_skill,
                "max_steps":self.max_steps,"max_turn_tokens":self.max_turn_tokens,"max_turn_secs":self.max_turn_secs,
            });
            self.rook.log(
                self.session,
                EventKind::Note,
                "recipe settings",
                &self.vault.redact(&settings.to_string()),
            )?;
            let said =
                format!("{}; model {}; at most {} steps", recipe.path, self.provider.id(), self.max_steps);
            on_progress(Progress::Working { call: "recipe", said: &said });
        }
        let loaded_recipe_skill = if let Some(name) = &self.recipe_skill {
            let resolved = self
                .rook
                .skills()
                .resolve(name, self.rook.env())
                .map_err(|e| CoreError::Other(format!("recipe skill {name:?}: {e}")))?;
            let id = resolved.skill.id();
            let source = self.skill_source(&resolved);
            self.rook.log(self.session, EventKind::SkillLoaded, &id, &source)?;
            Some(id)
        } else {
            None
        };
        Ok(loaded_recipe_skill)
    }

    /// Record intent before harness-owned operations can have side effects.
    pub(super) fn record_background(
        &self,
        tool: &str,
        arguments: &str,
    ) -> Result<crate::execution::Background> {
        if let Some(reason) = self.rook.recovery_block(self.session)? {
            return Err(CoreError::Other(reason));
        }
        let journal = self
            .execution
            .as_ref()
            .and_then(std::sync::Weak::upgrade)
            .ok_or_else(|| CoreError::Other("execution receipt is missing".into()))?;
        journal.background(tool, &self.vault.redact(arguments))
    }

    async fn run_session_hooks(&self) {
        if self.hooks.is_empty() || self.session_context.lock().is_ok_and(|c| c.is_some()) {
            return;
        }
        let outcome =
            self.run_hooks(hooks::Event::SessionStart, "", &self.payload(serde_json::json!({}))).await;
        if let Ok(mut slot) = self.session_context.lock() {
            *slot = Some(outcome.context().unwrap_or_default());
        }
    }

    /// Everything that happens once the turn is over, in the order it has to
    /// happen in: what was fetched while it ran is collected first, because
    /// settling the reports is what copies them into the outcome and a line
    /// written after that is a line nobody reads.
    pub(super) async fn end_of_turn(&self, outcome: &mut TurnOutcome) -> Result<()> {
        self.collect_install().await;
        self.settle_reports(outcome);
        // A turn is the unit somebody would miss. Its events were written
        // without waiting for the disk — eight milliseconds each, which a
        // two-hundred-step turn paid four seconds for — and this is where they
        // are made to survive a power cut, once rather than four hundred times.
        // Operation boundaries already flush their intent and receipt; this
        // final barrier also keeps replies and housekeeping that ran no tools.
        //
        // Not fatal, and not silent: the turn is over and its work is on disk
        // in the workspace either way, but a store that cannot write is a
        // session about to be lost and the next thing to go wrong will be
        // stranger than this.
        if let Err(why) = self.rook.store.flush() {
            tracing::warn!("the session log is not on disk yet: {why}");
        }
        self.finish(outcome).await
    }

    pub(super) async fn finish(&self, outcome: &TurnOutcome) -> Result<()> {
        if self.hooks.is_empty() {
            return Ok(());
        }
        let receipt = self.record_background("harness:turn_end hooks", "configured turn_end hooks")?;
        let payload = self.payload(serde_json::json!({
            "steps": outcome.steps,
            "stopped": outcome.stopped,
            "reply": outcome.reply,
            "input_tokens": outcome.input_tokens,
            "output_tokens": outcome.output_tokens,
        }));
        self.run_hooks(hooks::Event::TurnEnd, &outcome.stopped, &payload).await;
        receipt.finish("turn_end hooks returned")
    }

    pub(super) fn payload(&self, mut extra: serde_json::Value) -> serde_json::Value {
        extra["session"] = rook_store::format_session_id(self.session).into();
        extra["cwd"] = self.rook.workspace.display().to_string().into();
        extra["model"] = self.rook.config.agent.model.clone().into();
        extra
    }
}
