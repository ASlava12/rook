use std::pin::Pin;
use std::time::Duration;

use futures_util::Stream;
use futures_util::StreamExt;
use tokio::time::Instant;

use crate::{Message, Response, Result, StopReason, ToolCall, Usage};

pub(crate) const MAX_TOOL_CALLS: usize = 256;
const MAX_FAILURE_BATCH_BYTES: usize = 8192;

/// One piece of a response as it arrives.
///
/// Text arrives in fragments; tool calls do not. A half-parsed argument object
/// is useless to the caller and dangerous to act on, so a `ToolCall` is emitted
/// only after its arguments have been assembled. An actionable call also
/// needs a confirmed response with a stop reason that permits tools.
#[derive(Clone, Debug)]
pub enum Delta {
    /// Request metadata, never a model token or part of conversation history.
    Effort(crate::EffortReport),
    Dispatch(crate::Dispatch),
    /// Wire facts, distinct from the adapter's synthesized end-of-stream delta.
    ResponseMetadata {
        usage_reported: bool,
        completion_confirmed: bool,
    },
    /// Earlier failures associated with an unconfirmed ending. Diagnostics may contain secrets.
    IncompleteDetails(String),
    Text(String),
    Reasoning(String),
    /// A whole block of reasoning, as the provider will want it back. Text for
    /// a person is [`Delta::Reasoning`]; this is for the wire.
    ReasoningDone(serde_json::Value),
    ToolCall(ToolCall),
    Done {
        stop_reason: StopReason,
        usage: Usage,
        model: String,
    },
}

pub type ResponseStream = Pin<Box<dyn Stream<Item = Result<Delta>> + Send>>;

/// Time allowed to see progress, independent of how the transport splits frames.
pub(crate) struct StreamPatience {
    idle: Duration,
    allowance: Duration,
    since: Instant,
    reading_prompt: Option<usize>,
}

impl StreamPatience {
    pub(crate) fn new(idle: Duration, prompt_bytes: usize) -> Self {
        Self {
            idle,
            allowance: crate::first_token_patience(idle, prompt_bytes),
            since: Instant::now(),
            reading_prompt: Some(prompt_bytes / crate::BYTES_A_TOKEN_ROUGHLY),
        }
    }

    pub(crate) fn progress(&mut self) {
        self.allowance = self.idle;
        self.since = Instant::now();
        self.reading_prompt = None;
    }

    pub(crate) async fn next<S: Stream + Unpin>(&self, bytes: &mut S) -> Result<Option<S::Item>> {
        let left = self.allowance.saturating_sub(self.since.elapsed());
        // Check before polling the socket as well. A stream of ready keepalives
        // could otherwise win against its expired timer on every poll.
        if !left.is_zero()
            && let Ok(next) = tokio::time::timeout(left, bytes.next()).await
        {
            return Ok(next);
        }
        let secs = self.allowance.as_secs();
        Err(match self.reading_prompt {
            Some(tokens) => crate::LlmError::NeverAnswered { secs, tokens },
            None => crate::LlmError::Stalled { secs },
        })
    }
}

#[derive(Default)]
pub(crate) struct StreamCompletion {
    done: bool,
    confirmed: Option<bool>,
}

impl StreamCompletion {
    pub(crate) fn observe(&mut self, delta: &Delta) {
        match delta {
            Delta::ResponseMetadata { completion_confirmed, .. } => {
                self.confirmed = Some(*completion_confirmed)
            }
            Delta::Done { .. } => self.done = true,
            _ => {}
        }
    }

    pub(crate) fn confirmed(&self) -> bool {
        // Legacy/custom Done retains its contract; native adapters distinguish EOF.
        self.done && self.confirmed.unwrap_or(true)
    }
}

pub(crate) fn incomplete_details(heading: &str, earlier: &[String]) -> Delta {
    const INDENT: &str = "\n  ";
    const OMITTED: &str = "\n  Some earlier failures exceeded the diagnostic size limit.";
    let mut details = heading.to_owned();
    let mut omitted = false;
    for reason in earlier {
        // Keep complete entries so a credential can still be masked downstream.
        if details.len() + INDENT.len() + reason.len() + OMITTED.len() <= MAX_FAILURE_BATCH_BYTES {
            details.push_str(INDENT);
            details.push_str(reason);
        } else {
            omitted = true;
        }
    }
    if omitted {
        details.push_str(OMITTED);
    }
    Delta::IncompleteDetails(details)
}

/// Reassembles a [`ResponseStream`] into the same [`Response`] a non-streaming
/// call would have produced, so a caller that does not care about deltas does
/// not have to handle them.
#[derive(Default)]
pub struct Assembler {
    bytes: usize,
    text: String,
    reasoning: String,
    reasoning_blocks: Vec<serde_json::Value>,
    tool_calls: Vec<ToolCall>,
    finished: Option<(StopReason, Usage, String)>,
    dispatch: Option<crate::Dispatch>,
    usage_reported: bool,
    completion: StreamCompletion,
    incomplete_details: String,
}

impl Assembler {
    pub fn push(&mut self, delta: Delta) -> Result<()> {
        let bytes = match &delta {
            Delta::Effort(report) => report.describe().len(),
            Delta::ResponseMetadata { .. } | Delta::IncompleteDetails(_) => 0,
            Delta::Dispatch(report) => {
                if crate::Dispatch::bounded(&report.provider, &report.model, report.input_includes_cache)
                    .is_none()
                {
                    return Err(crate::LlmError::Decode(
                        "dispatch metadata exceeds its identity limit".into(),
                    ));
                }
                report.provider.len() + report.model.len()
            }
            Delta::Text(t) | Delta::Reasoning(t) => t.len(),
            Delta::ReasoningDone(block) => json_bytes(block)?,
            Delta::ToolCall(call) => {
                call.id.len().saturating_add(call.name.len()).saturating_add(json_bytes(&call.arguments)?)
            }
            Delta::Done { model, .. } => model.len(),
        };
        self.bytes = self.bytes.saturating_add(bytes);
        if self.bytes > crate::MOST_REPLY_BYTES
            || (matches!(&delta, Delta::ToolCall(_)) && self.tool_calls.len() >= MAX_TOOL_CALLS)
            || (matches!(&delta, Delta::ReasoningDone(_)) && self.reasoning_blocks.len() >= 1024)
        {
            return Err(crate::LlmError::Decode(
                "the reply passed its byte or block limit — the provider is not ending the stream".into(),
            ));
        }
        self.completion.observe(&delta);
        match delta {
            Delta::Effort(_) => {}
            Delta::Dispatch(report) => self.dispatch = Some(report),
            Delta::ResponseMetadata { usage_reported, .. } => self.usage_reported = usage_reported,
            Delta::IncompleteDetails(details) => {
                // Allow one batch from same-route retry and one from failover.
                if !details.is_empty()
                    && self.incomplete_details.len() + 1 + details.len() <= 2 * MAX_FAILURE_BATCH_BYTES + 1
                {
                    if !self.incomplete_details.is_empty() {
                        self.incomplete_details.push('\n');
                    }
                    self.incomplete_details.push_str(&details);
                }
            }
            Delta::Text(t) => self.text.push_str(&t),
            Delta::Reasoning(t) => self.reasoning.push_str(&t),
            Delta::ReasoningDone(block) => self.reasoning_blocks.push(block),
            Delta::ToolCall(c) => self.tool_calls.push(c),
            Delta::Done { stop_reason, usage, model } => self.finished = Some((stop_reason, usage, model)),
        }
        Ok(())
    }

    pub fn reasoning(&self) -> &str {
        &self.reasoning
    }

    pub fn dispatch(&self) -> Option<&crate::Dispatch> {
        self.dispatch.as_ref()
    }

    #[doc(hidden)]
    pub fn has_done(&self) -> bool {
        self.finished.is_some()
    }

    pub fn usage_reported(&self) -> bool {
        self.usage_reported
    }

    pub fn completion_confirmed(&self) -> bool {
        self.completion.confirmed()
    }

    pub fn incomplete_details(&self) -> &str {
        &self.incomplete_details
    }

    pub fn finish(mut self) -> Response {
        let (stop_reason, usage, model) =
            self.finished.unwrap_or((StopReason::EndTurn, Usage::default(), String::new()));
        if !self.completion.confirmed() || !stop_reason.allows_tool_calls() {
            self.tool_calls.clear();
            self.reasoning_blocks.clear();
        }
        Response {
            message: Message {
                role: crate::Role::Assistant,
                content: self.text,
                tool_calls: self.tool_calls,
                tool_call_id: None,
                cache: false,
                images: Vec::new(),
                reasoning: self.reasoning_blocks,
            },
            stop_reason,
            usage,
            model,
        }
    }

    pub fn finish_with_metadata(mut self) -> crate::Completion {
        let dispatch = self.dispatch.take();
        let usage_reported = self.usage_reported();
        let completion_confirmed = self.completion_confirmed();
        crate::Completion { response: self.finish(), dispatch, usage_reported, completion_confirmed }
    }
}

/// Accumulates OpenAI-style `tool_calls` deltas, which arrive as fragments
/// indexed by position, with the name in the first fragment and the arguments
/// spread across the rest.
#[derive(Default)]
pub struct ToolCallBuffer {
    bytes: usize,
    slots: Vec<Option<(String, String, String)>>,
}

impl ToolCallBuffer {
    pub fn push(&mut self, index: usize, id: Option<&str>, name: Option<&str>, args: &str) -> Result<()> {
        let added =
            args.len().saturating_add(id.map_or(0, str::len)).saturating_add(name.map_or(0, str::len));
        self.bytes = self.bytes.saturating_add(added);
        if index >= MAX_TOOL_CALLS || self.bytes > crate::MOST_REPLY_BYTES {
            return Err(crate::LlmError::Decode(
                "tool call index or arguments exceed the response limit".into(),
            ));
        }
        if self.slots.len() <= index {
            self.slots.resize_with(index + 1, Default::default);
        }
        let slot = self.slots[index].get_or_insert_with(Default::default);
        // Empty is not an update. Some gateways repeat the `id` and `name` keys
        // on every continuation chunk with nothing in them, and taking those at
        // face value wipes the name — after which `drain` discards the call as
        // nameless and the model's tool call has silently not happened.
        if let Some(id) = id.filter(|id| !id.is_empty()) {
            slot.0 = id.to_string();
        }
        // The other direction is real too: a name that arrives in a later chunk
        // than the index it belongs to has to be taken when it does.
        if let Some(name) = name.filter(|name| !name.is_empty()) {
            slot.1 = name.to_string();
        }
        slot.2.push_str(args);
        Ok(())
    }

    pub fn is_empty(&self) -> bool {
        self.slots.is_empty()
    }

    /// Emit the completed calls. Arguments that failed to parse become `null`
    /// rather than dropping the call: a tool that rejects bad input gives the
    /// model something to correct, while a silently missing call does not.
    pub fn drain(&mut self) -> Result<Vec<ToolCall>> {
        self.bytes = 0;
        self.slots
            .drain(..)
            .flatten()
            .map(|(id, name, args)| {
                if name.is_empty() {
                    return Err(crate::LlmError::Decode("provider returned a tool call with no name".into()));
                }
                static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
                let id = if id.is_empty() {
                    format!("streamed-{}", NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed))
                } else {
                    id
                };
                Ok(ToolCall {
                    id,
                    name,
                    arguments: serde_json::from_str(&args).unwrap_or(serde_json::Value::Null),
                })
            })
            .collect()
    }
}

pub(crate) fn json_bytes(value: &serde_json::Value) -> Result<usize> {
    struct Count(usize);
    impl std::io::Write for Count {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            self.0 = self.0.saturating_add(bytes.len());
            if self.0 > crate::MOST_REPLY_BYTES {
                return Err(std::io::Error::other("reply is too large"));
            }
            Ok(bytes.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    let mut count = Count(0);
    serde_json::to_writer(&mut count, value).map_err(|e| crate::LlmError::Decode(e.to_string()))?;
    Ok(count.0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn assembly_releases_calls_and_reasoning_only_after_confirmed_completion() {
        for (done, reported, expected) in
            [(false, Some(true), false), (true, Some(false), false), (true, None, true)]
        {
            let mut assembled = Assembler::default();
            assembled.push(Delta::Text("partial".into())).unwrap();
            assembled.push(Delta::ReasoningDone(serde_json::json!({"signature":"fixture"}))).unwrap();
            assembled
                .push(Delta::ToolCall(ToolCall {
                    id: "call".into(),
                    name: "read_file".into(),
                    arguments: serde_json::json!({}),
                }))
                .unwrap();
            if let Some(completion_confirmed) = reported {
                assembled
                    .push(Delta::ResponseMetadata { usage_reported: false, completion_confirmed })
                    .unwrap();
            }
            if done {
                assembled
                    .push(Delta::Done {
                        stop_reason: StopReason::ToolUse,
                        usage: Usage::default(),
                        model: "fixture".into(),
                    })
                    .unwrap();
            }
            let result = assembled.finish_with_metadata();
            assert_eq!(result.completion_confirmed, expected);
            assert_eq!(result.response.message.tool_calls.len(), usize::from(expected));
            assert_eq!(result.response.message.reasoning.len(), usize::from(expected));
            assert_eq!(result.response.message.content, "partial");
        }
    }
}
