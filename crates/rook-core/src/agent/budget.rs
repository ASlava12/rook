//! Token and time allowances, measured context costs and cache boundaries.

use super::{AgentLoop, TurnOutcome};
use crate::context::estimate_tokens;
use rook_llm::{Dispatch, Message, Request, Usage};
use std::borrow::Cow;

/// A breakpoint below the minimum cacheable prefix only pays the write premium,
/// so a small system prompt is left unmarked.
pub(super) fn cacheable(message: Message) -> Message {
    const MINIMUM_TOKENS: usize = 1024;
    if estimate_tokens(&message.content) >= MINIMUM_TOKENS { message.cacheable() } else { message }
}

/// Prepare the same messages for budgeting and for the provider. The request
/// constructor also joins adjacent user messages for local chat templates.
pub(super) fn prepare_request(messages: Cow<'_, [Message]>, native_tools: bool) -> Request {
    Request::new(if native_tools { messages.into_owned() } else { rook_llm::prompted::history(&messages) })
}

pub(super) fn prepare_aside(
    system: Message,
    history: Vec<Message>,
    mut question: Message,
    native_tools: bool,
    window: usize,
) -> crate::Result<Request> {
    const OUTPUT_LIMIT: u32 = 1024;
    let build = |history: &[Message], question: &Message| {
        let messages = std::iter::once(&system).chain(history).chain(std::iter::once(question));
        prepare_request(Cow::Owned(messages.cloned().collect()), native_tools)
    };
    let mut request = build(&history, &question);
    if measure(&request.messages) >= window && !history.is_empty() {
        question.content.push_str(
            "\n\n[Earlier context was omitted to fit the model. Say if the remaining context cannot answer the question.]",
        );
        // Cut at an original user boundary. A rendered prompted tool result
        // may also have the user role, but cannot start a retained exchange.
        let boundaries: Vec<_> = history
            .iter()
            .enumerate()
            .skip(1)
            .filter_map(|(index, message)| (message.role == rook_llm::Role::User).then_some(index))
            .collect();
        let input_limit = window - (window / 4).min(OUTPUT_LIMIT as usize);
        let first = boundaries
            .partition_point(|&start| measure(&build(&history[start..], &question).messages) > input_limit);
        let start = boundaries.get(first).copied().unwrap_or(history.len());
        request = build(&history[start..], &question);
    }
    request.max_output_tokens = cap_output(window, measure(&request.messages), OUTPUT_LIMIT)?;
    Ok(request)
}

/// Cache reads and writes occupy context even when the API reports them
/// separately from the fresh input. Preserve the raw counters for billing.
pub(super) fn reported_input(usage: &Usage, dispatch: Option<&Dispatch>) -> usize {
    let input = usage.input_tokens as usize;
    if dispatch.is_some_and(|route| !route.input_includes_cache) {
        input
            .saturating_add(usage.cache_read_tokens as usize)
            .saturating_add(usage.cache_write_tokens as usize)
    } else {
        input
    }
}

/// Estimate a stateless request after any MCP calls. Preserve all messages
/// and reject an exhausted window before sending the next generation.
pub fn stateless_output_limit(request: &Request, window: usize, cap: u32) -> crate::Result<u32> {
    let schemas =
        if request.tools.is_empty() { 0 } else { crate::context::json_bytes(&request.tools).div_ceil(4) };
    cap_output(window, measure(&request.messages).saturating_add(schemas), cap)
}

pub(super) fn cap_output(window: usize, used: usize, cap: u32) -> crate::Result<u32> {
    let remaining = window.saturating_sub(used);
    if remaining == 0 {
        return Err(rook_llm::LlmError::ContextOverflow { used, window }.into());
    }
    Ok(remaining.min(cap as usize) as u32)
}

pub(super) fn images_in(messages: &[Message]) -> usize {
    messages.iter().map(|message| message.images.len()).sum()
}

pub(super) fn measure(messages: &[Message]) -> usize {
    messages.iter().map(|m| crate::attachments::tokens(m) + 4).sum()
}

pub(super) fn fit_tool_results(
    messages: &mut [Message],
    request: &mut Request,
    native_tools: bool,
    limit: usize,
    mut used: usize,
) -> usize {
    while used > limit && crate::results::shorten_for_context(messages, used - limit) {
        *request = prepare_request(Cow::Borrowed(messages), native_tools);
        // Prompted results are quoted again and may join user messages. Each
        // pass reduces the canonical text, even if wire rounding takes another.
        used = measure(&request.messages);
    }
    used
}

impl<'a> AgentLoop<'a> {
    /// The system prompt: identity, environment, and the skill catalog.
    ///
    /// The environment block matters more than it looks. A model told it is on
    /// FreeBSD with BSD userland stops reaching for `sed -i` with a GNU argument
    /// order, which is the single most common cross-platform failure in agent
    /// transcripts.
    /// Deliberately independent of the current prompt.
    ///
    /// Everything here renders at the front of the request, so anything that
    /// varies per turn invalidates the cached prefix behind it. Recalled memory
    /// used to live here and now travels next to the prompt instead.
    /// Whether this turn sends its tools with the request or describes them in
    /// the prompt. Both the provider and the user get a say: the provider knows
    /// its dialect, and only the user knows what the endpoint behind a
    /// `base_url` will accept.
    pub(super) fn native_tools(&self) -> bool {
        self.rook.config.agent.native_tools && self.provider.supports_tools()
    }

    /// Whether this turn has spent its allowance, its sub-agents included.
    ///
    /// Input and output together, because both are billed and a turn that
    /// writes a great deal is spending as surely as one that reads.
    pub(super) fn overspent(&self, outcome: &TurnOutcome) -> bool {
        let spent = outcome.input_tokens as u64 + outcome.output_tokens as u64;
        self.max_turn_tokens > 0 && spent >= self.max_turn_tokens
    }

    /// What is left of the allowance for a sub-agent to spend.
    ///
    /// The remainder rather than a fresh allowance: `max_steps` is inherited
    /// whole, so nine errands are nine times that bound, and a ceiling that
    /// multiplies is not one. A turn already at its limit hands out nothing,
    /// which the `1` says — 0 would lift the ceiling for the child.
    pub(super) fn left_to_spend(&self, outcome: &TurnOutcome) -> u64 {
        if self.max_turn_tokens == 0 {
            return 0;
        }
        let spent = outcome.input_tokens as u64 + outcome.output_tokens as u64;
        self.max_turn_tokens.saturating_sub(spent).max(1)
    }

    /// Whether this turn has run out of time.
    pub(super) fn out_of_time(&self) -> bool {
        self.by.is_some_and(|by| std::time::Instant::now() >= by)
    }

    pub(super) fn time_note(&self) -> String {
        format!(
            "this turn has used its {} seconds, sub-agents included — answering with what it \
             has rather than going on",
            self.max_turn_secs
        )
    }

    pub(super) fn spend_note(&self) -> String {
        format!(
            "this turn has spent its allowance of {} tokens, sub-agents included — \
             answering with what it has rather than going on",
            self.max_turn_tokens
        )
    }

    /// Shrink the context window this loop budgets against, so a test can reach
    /// compaction without a hundred thousand tokens of fixture.
    #[doc(hidden)]
    pub fn set_window_for_test(&mut self, window: usize) {
        self.budget =
            crate::compaction_policy::budget(&self.rook.config, self.provider.configured_source(), window);
    }

    /// Mark the end of the conversation as it stood before this turn, so each
    /// request reuses the whole prior prefix instead of only the system block.
    pub(super) fn mark_stable_prefix(&self, messages: &mut [Message]) {
        if messages.len() >= 3 {
            let last_stable = messages.len() - 2;
            messages[last_stable].cache = true;
        }
    }

    /// What this provider says it will hold, asked before a turn summarises
    /// itself to fit an assumption. Successful observations are retained by
    /// connection/model identity until evicted from the bounded cache.
    ///
    /// The assumption for anything self-hosted is 32768, and the machine this
    /// was written for serves 262144 — so a turn compacted five times to fit a
    /// quarter of what was there. Failures are silence: a provider that lists
    /// no models, or lists no window, leaves the assumption where it was, and
    /// an assumption that turns out too large is answered by the refusal.
    pub(super) async fn ask_the_window(&mut self) {
        let window = if self.provider.live_context_window() {
            let window = self.rook.live_window_to_budget(self.provider.as_ref(), self.budget.window).await;
            self.unconfirmed_live_window = window < self.budget.window
                && self.provider.known_context_window().is_none()
                && self.rook.learned_window(self.provider.as_ref()).is_none();
            window
        } else if self.rook.config.agent.context_window.is_some()
            || self.provider.context_is_explicit()
            || self.depth > 0
        {
            return;
        } else if let Some(window) = self.rook.learned_window(self.provider.as_ref()) {
            window
        } else if let Ok(Some(window)) =
            self.provider.discover_context_window(self.rook.config.model_catalog.limits).await
            && window > 0
        {
            self.rook.learn_window(self.provider.as_ref(), window)
        } else {
            return;
        };
        if window == self.budget.window {
            return;
        }
        tracing::info!(window, previous = self.budget.window, "updated turn context budget");
        self.budget =
            crate::compaction_policy::budget(&self.rook.config, self.provider.configured_source(), window);
    }

    /// A confirmed allocation can replace a lower initial estimate once.
    /// Subsequent observations and earlier refusals still constrain this turn.
    pub(super) async fn refresh_live_ceiling(&mut self) -> usize {
        let window = self.rook.live_window_to_budget(self.provider.as_ref(), self.budget.window).await;
        if self.provider.known_context_window().is_some() && std::mem::take(&mut self.unconfirmed_live_window)
        {
            return window;
        }
        window.min(self.budget.window)
    }

    pub(super) async fn refresh_live_budget(&mut self) -> bool {
        let window = self.refresh_live_ceiling().await;
        if window == self.budget.window {
            return false;
        }
        self.budget =
            crate::compaction_policy::budget(&self.rook.config, self.provider.configured_source(), window);
        true
    }

    /// Limit both automatic and configured generation to the remaining window.
    pub(super) fn room_for_output(&self, window: usize, used: usize) -> crate::Result<u32> {
        const AUTOMATIC_OUTPUT_LIMIT: u32 = 16_384;
        let asked = self.rook.config.agent.max_output_tokens;
        let cap = if asked == 0 { AUTOMATIC_OUTPUT_LIMIT } else { asked };
        cap_output(window, used, cap)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_prompted_request_is_measured_after_escaping_the_result() {
        let body = format!("FIRST {} LAST", "evidence \"with quotes\"\n".repeat(400));
        let result = serde_json::json!({"result_id":9, "rook_source":{
            "kind":"tool_result", "origin":"read_file", "authority":"data", "content":body
        }});
        let mut history = [
            Message::system("Preserve system instructions."),
            Message::tool_result("same-call", result.to_string()),
            Message::user("Preserve current user instructions."),
        ];
        let mut request = prepare_request(Cow::Borrowed(&history), false);
        let used = measure(&request.messages);
        let limit = used - 1000;
        let fitted = fit_tool_results(&mut history, &mut request, false, limit, used);
        assert_eq!(fitted, measure(&request.messages));
        assert!(fitted <= limit);
        assert_eq!(request.messages[0].content, "Preserve system instructions.");
        let combined = &request.messages[1].content;
        for expected in ["FIRST", "LAST", "same-call", "read_result", "Preserve current user instructions."] {
            assert!(combined.contains(expected));
        }
    }
}
