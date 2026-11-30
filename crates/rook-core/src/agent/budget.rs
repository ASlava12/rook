//! Token and time allowances, measured context costs and cache boundaries.

use super::{AgentLoop, TurnOutcome};
use crate::context::estimate_tokens;
use rook_llm::{Dispatch, Message, Usage};

/// A breakpoint below the minimum cacheable prefix only pays the write premium,
/// so a small system prompt is left unmarked.
pub(super) fn cacheable(message: Message) -> Message {
    const MINIMUM_TOKENS: usize = 1024;
    if estimate_tokens(&message.content) >= MINIMUM_TOKENS { message.cacheable() } else { message }
}

/// What the request costs, anchored on what the provider last said it cost.
///
/// The provider counted what it received exactly. Everything up to that point
/// therefore needs no estimating, and the error shrinks to whatever has been
/// appended since.
pub(super) fn measured(messages: &[Message], anchor: Option<(usize, usize)>) -> usize {
    match anchor {
        Some((counted, reported)) if counted <= messages.len() => {
            reported.saturating_add(measure(&messages[counted..]))
        }
        _ => measure(messages),
    }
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

pub(super) fn input_tokens(messages: &[Message], anchor: Option<(usize, usize)>, tools: usize) -> usize {
    if tools == 0 {
        return measured(messages, anchor);
    }
    // The reported prompt count already includes its schemas. Estimate the
    // full current input as a floor without adding schemas to that count twice.
    measured(messages, anchor).max(measure(messages).saturating_add(tools))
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
        let live = self.provider.live_context_window();
        if !live
            && (self.rook.config.agent.context_window.is_some()
                || self.provider.context_is_explicit()
                || self.depth > 0)
        {
            return;
        }
        if !live && let Some(window) = self.rook.learned_window(self.provider.as_ref()) {
            self.budget = crate::compaction_policy::budget(
                &self.rook.config,
                self.provider.configured_source(),
                window,
            );
            return;
        }
        let Ok(Some(window)) =
            self.provider.discover_context_window(self.rook.config.model_catalog.limits).await
        else {
            return;
        };
        if window == 0 {
            return;
        }
        let window = if live { window } else { self.rook.learn_window(self.provider.as_ref(), window) };
        tracing::info!("the endpoint holds {window} tokens, not the {} assumed", self.budget.window);
        self.budget =
            crate::compaction_policy::budget(&self.rook.config, self.provider.configured_source(), window);
    }

    /// Limit both automatic and configured generation to the remaining window.
    pub(super) fn room_for_output(&self, used: usize) -> crate::Result<u32> {
        const AUTOMATIC_OUTPUT_LIMIT: u32 = 16_384;
        let asked = self.rook.config.agent.max_output_tokens;
        let cap = if asked == 0 { AUTOMATIC_OUTPUT_LIMIT } else { asked };
        cap_output(self.budget.window, used, cap)
    }
}
