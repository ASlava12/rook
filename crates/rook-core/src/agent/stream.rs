//! Provider stream consumption, progress and partial-answer preservation.

use super::delegation::Nursery;
use super::{AgentLoop, Progress, SAY_IT_STILL_WAITS_EVERY, SAY_IT_WAITS_AFTER};
use crate::error::{CoreError, Result};
use futures_util::StreamExt;
use rook_llm::{Assembler, ResponseStream};
use rook_store::EventKind;

impl AgentLoop<'_> {
    pub(super) fn screen_report(&self) -> bool {
        self.policy.is_scheduled()
            && self.policy.stance() == rook_tools::policy::Stance::ReadOnly
            && self.depth == 0
            && !self.checking
    }

    pub(super) fn unconfirmed_reason(&self, assembler: &Assembler, reason: &str) -> Option<String> {
        if assembler.completion_confirmed() {
            return None;
        }
        let details = assembler.incomplete_details();
        Some(if details.is_empty() {
            reason.into()
        } else {
            format!("{reason}\n{}", self.vault.redact(details))
        })
    }

    pub(super) async fn receive<F: FnMut(Progress<'_>)>(
        &self,
        mut stream: ResponseStream,
        nursery: &mut Nursery<'_>,
        nursery_steps: &mut super::delegation_progress::Receiver,
        carrying: &mut tokio::time::Interval,
        patience: std::time::Duration,
        on_progress: &mut F,
    ) -> Result<Assembler> {
        let mut assembler = Assembler::default();
        let mut guard = super::repetition::StreamGuard::new(&self.rook.config.agent);
        let mut repeating = None;
        // The model call is the long wait in a step, so it is where started
        // sub-agents get to run. Without this they would only advance while
        // the parent was blocked on them, which is the thing being undone.
        let mut carried: Vec<String> = Vec::new();
        // Kept rather than returned from inside the loop, so what the model
        // had already said is logged before the error goes up. `?` there
        // dropped it: a provider that died two paragraphs in left a session
        // whose prompt is followed by nothing, which reads as an agent that
        // said nothing rather than a connection that went away — and the
        // window had shown those two paragraphs.
        let mut broke: Option<CoreError> = None;
        // The other half of the same silence, and on a local server the
        // half that is long: the stream opens the moment the request lands
        // and says nothing at all while the prompt is read. Nothing below
        // fires once a first token has arrived — after that the stream's
        // own idle timeout is what watches it.
        let quiet_since = tokio::time::Instant::now();
        let mut nothing_yet = true;
        let mut saying = tokio::time::interval_at(
            tokio::time::Instant::now() + SAY_IT_WAITS_AFTER,
            SAY_IT_STILL_WAITS_EVERY,
        );
        loop {
            tokio::select! {
                biased;
                Some((at, doing)) = nursery_steps.recv() => {
                    on_progress(Progress::Delegating { at, doing: &doing });
                }
                _ = carrying.tick() => nursery.relay(&self.interjections, &mut carried),
                Some(()) = nursery.collect_next(), if nursery.busy() => {}
                delta = stream.next() => {
                    let Some(delta) = delta else { break };
                    match delta {
                        Ok(delta) => {
                            if let Some(channel) = guard.check(&delta) {
                                repeating = Some(channel);
                                broke = Some(CoreError::Other(format!(
                                    "Rook interrupted a long repetition loop in streamed {channel}; the reply did not finish the task. Inspect the saved diagnostic excerpts. Set agent.stream_repetition_guard=false for deliberately large repetitive output."
                                )));
                                break;
                            }
                            if !matches!(delta, rook_llm::Delta::Effort(_) | rook_llm::Delta::Dispatch(_) | rook_llm::Delta::ResponseMetadata { .. } | rook_llm::Delta::IncompleteDetails(_)) {
                                nothing_yet = false;
                            }
                            if !matches!(delta, rook_llm::Delta::ToolCall(_) | rook_llm::Delta::ReasoningDone(_) | rook_llm::Delta::IncompleteDetails(_)) {
                                // The assembled report is emitted once it has passed the envelope check.
                                if !self.screen_report() || !matches!(delta, rook_llm::Delta::Text(_)) {
                                    on_progress(Progress::Delta(&delta));
                                }
                            }
                            if let Err(e) = assembler.push(delta) {
                                broke = Some(CoreError::Other(e.to_string()));
                                break;
                            }
                        }
                        Err(e) => {
                            broke = Some(if rook_llm::openai::unfinished_answer(&e).is_some()
                                || (nothing_yet && rook_llm::retry::names_the_context(&e)) {
                                CoreError::Llm(e)
                            } else {
                                CoreError::Other(self.vault.redact(&e.to_string()))
                            });
                            break;
                        }
                    }
                }
                _ = saying.tick(), if nothing_yet => on_progress(Progress::Waiting {
                    secs: quiet_since.elapsed().as_secs(),
                    patience: patience.as_secs(),
                }),
            }
        }
        // The model has stopped talking, so the endpoint is free — but the
        // stream still holds its place in that endpoint's queue until it is
        // dropped, and everything below this line can want that place. A
        // turn on an endpoint allowing one request at a time deadlocked
        // here for four and a half hours: it finished its answer, took a
        // goal check, and the checker it spawned waited for a slot its own
        // parent was holding open. Every configured endpoint allows one
        // unless it says otherwise, and every autonomous turn takes a goal
        // check, so this was every such run.
        drop(stream);
        for text in carried {
            self.interjections.say(&text);
        }
        if let Some(e) = broke {
            // The output retry must not replay the discarded attempt's reasoning.
            if matches!(&e, CoreError::Llm(error) if rook_llm::openai::unfinished_answer(error).is_some()) {
                return Err(e);
            }
            if repeating.is_some() {
                // Loop bytes must not re-seed a reopened or compacted session.
                // Original bounded excerpts remain outside model replay,
                // atomically beside a neutral assistant interruption marker.
                let diagnostic = self.vault.redact(&guard.diagnostic());
                self.rook.store.append_event_pair_durable(
                    self.session,
                    rook_store::NewEvent::new(
                        EventKind::Note,
                        rook_store::Kind::Message,
                        diagnostic.as_bytes(),
                    )
                    .label(super::repetition::DIAGNOSTIC),
                    rook_store::NewEvent::new(
                        EventKind::AssistantMessage,
                        rook_store::Kind::Message,
                        super::repetition::INTERRUPTED.as_bytes(),
                    )
                    .label("repetition interrupted"),
                )?;
                self.rook.log(self.session, EventKind::Note, "failed", &e.to_string())?;
                return Err(e);
            }
            // Both halves, because either can be the whole of what a turn
            // managed: a model that thought for a page and was cut before
            // its first word said something, and it is not the error.
            let reasoning = assembler.reasoning().to_string();
            if !reasoning.is_empty() {
                self.rook
                    .log(
                        self.session,
                        EventKind::Reasoning,
                        &super::history::reasoning_identity(
                            self.rook,
                            self.provider.id(),
                            assembler.dispatch().or(self.provider.dispatch_identity().as_ref()),
                        ),
                        &self.vault.redact(&reasoning),
                    )
                    .ok();
            }
            let partial = assembler.finish();
            if !partial.message.content.is_empty()
                && !(self.screen_report() && crate::sources::tool_result_echo(&partial.message.content))
            {
                let said = partial.message.content;
                self.rook.log(self.session, EventKind::AssistantMessage, "cut off", &said).ok();
            }
            // Why it stops here, in the session rather than only on the
            // screen of whoever was watching.
            self.rook.log(self.session, EventKind::Note, "failed", &self.vault.redact(&e.to_string())).ok();
            return Err(e);
        }
        Ok(assembler)
    }
}
