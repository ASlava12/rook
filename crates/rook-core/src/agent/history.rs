//! Session replay, interrupted tool calls and conversation gaps.

use super::{AgentLoop, LOAD_SKILL};
use crate::error::Result;
use crate::provider_history::Batch;
use rook_llm::{Message, Role};
use rook_store::EventKind;

/// How long a pause was, when it was long enough to matter.
///
/// An hour is the shortest gap worth a line: below it a conversation reads as
/// one sitting, and above it the answer to "have you already done that" starts
/// to depend on when.
fn gap_before(last: i64, now: i64) -> Option<String> {
    const HOUR: i64 = 3600;
    let seconds = now.saturating_sub(last);
    if last == 0 || seconds < HOUR {
        return None;
    }
    Some(match seconds / HOUR {
        hours @ ..24 => format!("{hours} hour{}", plural(hours)),
        hours => {
            let days = hours / 24;
            format!("{days} day{}", plural(days))
        }
    })
}

fn plural(n: i64) -> &'static str {
    match n {
        1 => "",
        _ => "s",
    }
}

/// A thought and what it led to, in one assistant message.
///
/// Marked, because the model is reading its own working and not its own
/// answer, and the two mean different things to it.
pub(super) fn with_thinking(thought: Option<String>, said: &str) -> String {
    match thought {
        None => said.to_string(),
        Some(thought) if said.is_empty() => format!("[thinking]\n{thought}\n[/thinking]"),
        Some(thought) => format!("[thinking]\n{thought}\n[/thinking]\n\n{said}"),
    }
}

pub(super) fn reasoning_identity(
    rook: &crate::Rook,
    selected: &str,
    dispatch: Option<&rook_llm::Dispatch>,
) -> String {
    use sha2::{Digest, Sha256};
    let vault = crate::Vault::empty();
    let scope =
        crate::models::catalog_scope(&rook.config, &vault, selected).unwrap_or_else(|_| selected.into());
    let bytes = serde_json::to_vec(&(scope, dispatch.map(|d| (&d.provider, &d.model)))).unwrap_or_default();
    format!("rook:reasoning:v1:{}", hex::encode(Sha256::digest(bytes)))
}

pub(crate) struct ReplayMessage {
    pub(crate) seq: Option<u64>,
    pub(crate) message: Message,
}

impl ReplayMessage {
    pub(crate) fn at(seq: u64, message: Message) -> Self {
        Self { seq: Some(seq), message }
    }
}

fn into_messages(replay: Vec<ReplayMessage>) -> Vec<Message> {
    replay.into_iter().map(|entry| entry.message).collect()
}

struct OpenCall {
    seq: u64,
    id: String,
    name: String,
    auxiliary: Vec<ReplayMessage>,
}

impl OpenCall {
    fn finish(self, messages: &mut Vec<ReplayMessage>, result: Option<ReplayMessage>) {
        messages.push(result.unwrap_or_else(|| {
            ReplayMessage::at(
                self.seq,
                Message::tool_result(self.id, "no result was recorded: the turn did not finish"),
            )
        }));
        messages.extend(self.auxiliary);
    }
}

fn close_open_call(messages: &mut Vec<ReplayMessage>, open: &mut Option<OpenCall>) {
    if let Some(call) = open.take() {
        call.finish(messages, None);
    }
}

fn push_source(
    messages: &mut Vec<ReplayMessage>,
    batch: &mut Option<Batch>,
    open: &mut Option<OpenCall>,
    source: ReplayMessage,
) {
    // Providers expect complete tool exchanges before the next user-shaped source.
    if let Some(batch) = batch {
        batch.auxiliary.push(source);
    } else if let Some(call) = open {
        call.auxiliary.push(source);
    } else {
        messages.push(source);
    }
}

fn user_message(label: &str, body: String) -> Result<Message> {
    if label == crate::attachments::LABEL {
        crate::attachments::decode(&body)
    } else if body == super::CARRY_ON || super::carrying_on(&body) {
        Ok(Message::user(crate::completion::RESUME))
    } else {
        Ok(Message::user(body))
    }
}

impl<'a> AgentLoop<'a> {
    /// Inspect the actual replacement replay without beginning another turn.
    #[doc(hidden)]
    pub fn history_for_test(&self) -> Result<Vec<Message>> {
        self.history()
    }

    /// Rebuild the conversation from the session log, starting after the most
    /// recent compaction.
    ///
    /// A compaction is a durable checkpoint, not a per-turn trim: once the log
    /// records one, every later turn — and every later process — starts from its
    /// summary instead of replaying the span again.
    ///
    /// The log is the only record of a turn; without replaying it every call
    /// would start from nothing, and `--session` would continue a session in
    /// name only. A call interrupted before its result gets an explicit
    /// placeholder so the exchange can still be submitted to the model.
    pub(super) fn history(&self) -> Result<Vec<Message>> {
        self.replay_history().map(into_messages)
    }

    pub(super) fn replay_history(&self) -> Result<Vec<ReplayMessage>> {
        replay_inner(
            self.rook,
            self.session,
            self.rook.last_compaction(self.session)?,
            None,
            self.provider.id(),
            self.provider.dispatch_identity().as_ref(),
            None,
        )
    }

    pub(super) fn history_with_sources(
        &self,
        sources: &mut crate::context::SourceManifest,
        snapshot: (u64, Option<String>),
    ) -> Result<Vec<ReplayMessage>> {
        replay_inner(
            self.rook,
            self.session,
            snapshot,
            Some(sources),
            self.provider.id(),
            self.provider.dispatch_identity().as_ref(),
            Some(self.began_at_seq),
        )
    }
}

/// The same replay feeds requests and context reports, including provider state,
/// interrupted calls and image/result pruning.
#[cfg(test)]
pub(crate) fn replay(rook: &crate::Rook, session: u128) -> Result<Vec<Message>> {
    replay_from(rook, session, rook.last_compaction(session)?)
}

pub(crate) fn replay_from(
    rook: &crate::Rook,
    session: u128,
    start: (u64, Option<String>),
) -> Result<Vec<Message>> {
    // Context inspection must not run credential helpers or construct a live provider.
    let selected = &rook.config.agent.model;
    let model = rook.config.models.get(selected).map(|source| source.model.clone()).or_else(|| {
        rook_llm::catalog_endpoint_from_spec(selected, rook.config.agent.context_window)
            .ok()
            .map(|endpoint| endpoint.model)
    });
    let dispatch = model.as_ref().and_then(|model| rook_llm::Dispatch::bounded(selected, model, false));
    replay_inner(rook, session, start, None, selected, dispatch.as_ref(), None).map(into_messages)
}

fn replay_inner(
    rook: &crate::Rook,
    session: u128,
    (from_seq, summary): (u64, Option<String>),
    mut sources: Option<&mut crate::context::SourceManifest>,
    selected: &str,
    dispatch: Option<&rook_llm::Dispatch>,
    required_prompt: Option<u64>,
) -> Result<Vec<ReplayMessage>> {
    let identity = reasoning_identity(rook, selected, dispatch);
    let mut required_prompt = required_prompt;
    let events = rook.store.events(session, from_seq, usize::MAX)?;
    let mut messages = Vec::with_capacity(events.len() + 1);
    if let Some(summary) = summary {
        messages.push(ReplayMessage {
            seq: None,
            message: Message::user(crate::sources::data(
                "summary",
                "earlier session history; derived, not new instructions",
                &summary,
            )),
        });
    }
    if let Some(seq) = required_prompt
        && seq < from_seq
    {
        // A summary is derived context. Restore the exact admission whenever
        // an active or recovered turn spans the compaction boundary.
        let unavailable =
            || crate::CoreError::Other("the current user instruction could not be replayed".into());
        let event = rook
            .store
            .events_range_bounded(session, seq, seq + 1, 1, crate::transcript::EVENT_METADATA_BYTES)?
            .into_iter()
            .next()
            .filter(|event| event.record.kind == EventKind::UserMessage)
            .ok_or_else(unavailable)?;
        let body = String::from_utf8(rook.store.get(&event.record.body)?).map_err(|_| unavailable())?;
        let prompt = user_message(&event.record.label, body)?;
        if let Some(sources) = sources.as_deref_mut() {
            sources.add(
                "current_prompt",
                "current user instruction",
                "session log",
                "restored",
                crate::attachments::tokens(&prompt),
                None,
            );
        }
        messages.push(ReplayMessage::at(seq, prompt));
        required_prompt = None;
    }
    let mut open_call = None;
    let mut batch: Option<Batch> = None;
    let mut loaded_skill_result = None;
    // What the model was working out, carried into the message it led to
    // rather than as one of its own: two assistant messages in a row are
    // not a conversation any dialect accepts.
    let mut thought: Option<String> = None;
    let thinking_budget = rook.config.agent.max_reasoning_tokens;
    let pruned = crate::results::watermark(rook, session)?;
    // A replayed conversation reads as continuous however long the gaps
    // were, so a session picked up a week later looks like one paused for a
    // moment — and "did you already run the tests?" has a different answer
    // depending on which it was. Marked rather than stamped per message: a
    // timestamp on every line costs tokens on every request to answer a
    // question nobody asks except across a gap.
    let mut last_at = 0i64;

    for event in events {
        if event.record.kind == EventKind::Note && event.record.label == super::repetition::DIAGNOSTIC {
            continue;
        }
        if event.record.kind == EventKind::Note && event.record.label == crate::model_route::LABEL {
            continue;
        }
        if event.record.kind == EventKind::Note && event.record.label == crate::model_route::AUX_LABEL {
            continue;
        }
        if event.record.kind == EventKind::Note
            && (event.record.label == crate::model_delegation::LABEL
                || event.record.label == crate::model_attempt::LABEL
                || event.record.label == "branch summary usage")
        {
            continue;
        }
        if event.record.kind == EventKind::Note && event.record.label == crate::phase_routing::LABEL {
            continue;
        }
        if event.record.kind == EventKind::Note && event.record.label == crate::context::REQUEST_CATALOG_LABEL
        {
            continue;
        }
        if event.record.kind == EventKind::Note && event.record.label == crate::tool_images::LABEL {
            continue;
        }
        if event.record.kind == EventKind::Note && event.record.label == crate::provider_history::LABEL {
            close_open_call(&mut messages, &mut open_call);
            if let Some(old) = batch.take() {
                old.finish(&mut messages);
            }
            let saved = crate::provider_history::load(rook, &event)?;
            let mut message = saved.message;
            if saved.carry_text_reasoning {
                message.content = with_thinking(thought.take(), &message.content);
            }
            batch = Some(Batch::new(event.seq, &message));
            messages.push(ReplayMessage::at(event.seq, message));
            thought = None;
            continue;
        }
        if event.record.kind == EventKind::Note && event.record.label == crate::provider_history::CALL {
            if let Some(batch) = &mut batch {
                batch.bind(rook, &event)?;
            }
            continue;
        }
        if event.record.kind == EventKind::AssistantMessage
            && batch.as_ref().is_some_and(|batch| event.seq == batch.seq + 1)
        {
            continue;
        }
        if batch.as_ref().is_some_and(|batch| crate::provider_history::ends_batch(&event, batch.seq))
            && let Some(old) = batch.take()
        {
            old.finish(&mut messages);
        }
        if event.record.kind == EventKind::Note
            && event.record.label == crate::branches::SUMMARY_LABEL
            && rook
                .store
                .stat_object(&event.record.body)?
                .is_some_and(|size| size.size_raw > (crate::branches::SUMMARY_BYTES + 1024) as u64)
        {
            return Err(crate::CoreError::Other("branch summary record exceeds its byte limit".into()));
        }
        if event.record.kind == EventKind::Note
            && event.record.label == crate::inbound::SOURCE
            && rook
                .store
                .stat_object(&event.record.body)?
                .is_none_or(|m| m.size_raw > crate::inbound::SOURCE_BYTES as u64)
        {
            return Err(crate::CoreError::Other(
                "inbound source note exceeds its byte limit or is missing".into(),
            ));
        }
        if event.record.kind == EventKind::Note
            && event.record.label == super::messaging::LABEL
            && rook
                .store
                .stat_object(&event.record.body)?
                .is_none_or(|m| m.size_raw > super::messaging::RECORD_BYTES as u64)
        {
            return Err(crate::CoreError::Other(
                "agent message record exceeds its byte limit or is missing".into(),
            ));
        }
        let (body, body_readable) = match rook.store.get(&event.record.body) {
            Ok(bytes) => (String::from_utf8_lossy(&bytes).into_owned(), true),
            // Preserve a visible gap: dropping an unreadable instruction
            // silently makes the model continue a different conversation.
            Err(why) => {
                tracing::warn!(
                    session = %rook_store::format_session_id(session),
                    at = event.record.ts,
                    "an event could not be read back and is a hole in this request: {why}"
                );
                (
                    format!(
                        "[this {} was recorded but cannot be read back from the store: {why}. \
                         Its content is currently unavailable. If it mattered, say so and ask for it \
                         again rather than guessing what it said.]",
                        match event.record.kind {
                            EventKind::UserMessage => "message from the user",
                            EventKind::ToolResult => "tool result",
                            _ => "part of the conversation",
                        }
                    ),
                    false,
                )
            }
        };
        if let Some(gap) = gap_before(last_at, event.record.ts) {
            let message = ReplayMessage { seq: None, message: Message::user(format!("[{gap} later]")) };
            push_source(&mut messages, &mut batch, &mut open_call, message);
        }
        last_at = event.record.ts;

        match event.record.kind {
            EventKind::Note if event.record.label == crate::completion::PROGRESS_DRAFT => {
                if let Ok(seq) = body.parse::<u64>()
                    && let Some(index) = messages.iter().rposition(|entry| {
                        entry.seq == Some(seq)
                            && entry.message.role == Role::Assistant
                            && entry.message.tool_calls.is_empty()
                    })
                {
                    messages.remove(index);
                }
            }
            EventKind::Note if event.record.label == super::messaging::LABEL => {
                let message = Message::user(super::messaging::replay(&body));
                push_source(&mut messages, &mut batch, &mut open_call, ReplayMessage::at(event.seq, message));
            }
            EventKind::Note if event.record.label == crate::inbound::SOURCE => {
                let message = Message::user(crate::inbound::replay_source(&body));
                push_source(&mut messages, &mut batch, &mut open_call, ReplayMessage::at(event.seq, message));
            }
            EventKind::Note if event.record.label == crate::branches::SUMMARY_LABEL => {
                let message = Message::user(crate::branches::replay_summary(&body)?);
                push_source(&mut messages, &mut batch, &mut open_call, ReplayMessage::at(event.seq, message));
            }
            EventKind::UserMessage => {
                if required_prompt == Some(event.seq) && body_readable {
                    required_prompt = None;
                }
                close_open_call(&mut messages, &mut open_call);
                messages.push(ReplayMessage::at(event.seq, user_message(&event.record.label, body)?));
            }
            EventKind::Reasoning => {
                thought = if event.record.label == identity {
                    let kept = crate::context::shorten_thinking(&body, thinking_budget);
                    (!kept.is_empty()).then_some(kept)
                } else {
                    None
                };
            }
            EventKind::AssistantMessage => {
                close_open_call(&mut messages, &mut open_call);
                messages.push(ReplayMessage::at(
                    event.seq,
                    Message::assistant(with_thinking(thought.take(), &body)),
                ));
            }
            EventKind::SkillLoaded => {
                let body =
                    crate::sources::replay_skill(&body, &rook.workspace, &rook.config.agent.trusted_sources);
                if body_readable && let Some(sources) = sources.as_deref_mut() {
                    sources.add_loaded_skill(&event.record.label, &body);
                }
                if let Some(batch) = &mut batch
                    && let Some(id) = batch.selected(LOAD_SKILL)
                {
                    batch.result(ReplayMessage::at(event.seq, Message::tool_result(id, body)));
                    loaded_skill_result = Some(event.record.body);
                } else if open_call.as_ref().is_some_and(|call| call.name == LOAD_SKILL)
                    && let Some(call) = open_call.take()
                {
                    let result = ReplayMessage::at(event.seq, Message::tool_result(&call.id, body));
                    call.finish(&mut messages, Some(result));
                    loaded_skill_result = Some(event.record.body);
                } else {
                    let source = ReplayMessage::at(event.seq, Message::user(body));
                    push_source(&mut messages, &mut batch, &mut open_call, source);
                }
            }
            EventKind::ToolCall => {
                loaded_skill_result = None;
                if batch.as_ref().is_some_and(|batch| batch.selected(&event.record.label).is_some()) {
                    continue;
                }
                if let Some(old) = batch.take() {
                    old.finish(&mut messages);
                }
                close_open_call(&mut messages, &mut open_call);
                let id = format!("call_{}", event.seq);
                let message = Message {
                    role: Role::Assistant,
                    // The thinking that led to this call, shortened, on the
                    // message that carries it: a model that cannot see what
                    // it worked out two steps ago works it out again.
                    content: with_thinking(thought.take(), ""),
                    tool_calls: vec![rook_llm::ToolCall {
                        id: id.clone(),
                        name: event.record.label.clone(),
                        arguments: serde_json::from_str(&body).unwrap_or(serde_json::Value::Null),
                    }],
                    tool_call_id: None,
                    cache: false,
                    images: Vec::new(),
                    // Not as blocks: a provider that signs them refuses one
                    // it did not sign, and these are text from the log.
                    reasoning: Vec::new(),
                };
                messages.push(ReplayMessage::at(event.seq, message));
                open_call =
                    Some(OpenCall { seq: event.seq, id, name: event.record.label, auxiliary: Vec::new() });
            }
            EventKind::ToolResult => {
                // The journal retains the same skill body for transcript links.
                // Replay has already attached the revalidated source to its call.
                if event.record.label == LOAD_SKILL && loaded_skill_result.take() == Some(event.record.body) {
                    continue;
                }
                if let Some(batch) = &mut batch
                    && let Some(id) = batch.selected(&event.record.label)
                {
                    let mut message =
                        Message::tool_result(id, crate::results::render(rook, &event, &body, pruned));
                    if !pruned.is_some_and(|seq| event.seq <= seq) {
                        crate::tool_images::for_request(rook, &event, &mut message)?;
                    }
                    batch.result(ReplayMessage::at(event.seq, message));
                    continue;
                }
                // A result with no preceding call would make the message
                // list invalid for the provider, so drop it rather than
                // send something that will be rejected.
                if let Some(call) = open_call.take() {
                    let mut message =
                        Message::tool_result(&call.id, crate::results::render(rook, &event, &body, pruned));
                    if !pruned.is_some_and(|seq| event.seq <= seq) {
                        crate::tool_images::for_request(rook, &event, &mut message)?;
                    }
                    let has_images = !message.images.is_empty();
                    call.finish(&mut messages, Some(ReplayMessage::at(event.seq, message)));
                    if has_images {
                        crate::tool_images::bound_in(messages.iter_mut().map(|entry| &mut entry.message));
                    }
                }
            }
            _ => {}
        }
    }
    close_open_call(&mut messages, &mut open_call);
    if let Some(old) = batch {
        old.finish(&mut messages);
    }
    if required_prompt.is_some() {
        return Err(crate::CoreError::Other("the current user instruction could not be replayed".into()));
    }
    Ok(messages)
}

#[cfg(test)]
mod gap_tests {
    use super::gap_before;

    /// A conversation replayed without them reads as one sitting, and "have you
    /// already run the tests?" has a different answer if the last exchange was
    /// last week.
    #[test]
    fn only_a_pause_long_enough_to_change_an_answer_is_marked() {
        const HOUR: i64 = 3600;
        assert_eq!(gap_before(0, 10 * HOUR), None, "nothing precedes the first event");
        assert_eq!(gap_before(100, 100 + HOUR - 1), None, "a conversation is one sitting");
        assert_eq!(gap_before(100, 100 + HOUR).as_deref(), Some("1 hour"));
        assert_eq!(gap_before(100, 100 + 5 * HOUR).as_deref(), Some("5 hours"));
        assert_eq!(gap_before(100, 100 + 24 * HOUR).as_deref(), Some("1 day"));
        assert_eq!(gap_before(100, 100 + 90 * HOUR).as_deref(), Some("3 days"));
        // A clock that went backwards is not a gap.
        assert_eq!(gap_before(10 * HOUR, HOUR), None);
    }
}
