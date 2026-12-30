//! The OpenAI chat-completions dialect.
//!
//! Implemented once and pointed at whichever base URL the user configured, which
//! is what makes "works with local models" true rather than aspirational: Ollama,
//! LM Studio, llama.cpp and vLLM all serve this shape.

mod native;
pub mod responses;
mod visible;

use std::time::Duration;

use async_trait::async_trait;
use serde::{Deserialize, Serialize};

use crate::stream::{Delta, ResponseStream, StreamPatience, ToolCallBuffer};
use crate::{
    LlmError, Message, Provider, Request, Response, Result, Role, StopReason, ToolCall, Usage, truncate,
};

/// A frame this large is a broken or hostile endpoint, not a long answer: the
/// dialect sends one small JSON object per frame.
const MAX_FRAME_BYTES: usize = 8 << 20;

const UNCLOSED: &str = "unterminated [thinking] block in model content";

/// A malformed leading replay block can only be discarded when the wire
/// explicitly finished a separate native call batch. Never infer this from
/// [DONE], an ordinary stop promoted by with_tool_calls, or inline text.
fn visible_or_native(result: Result<String>, stop: Option<StopReason>, calls: &[ToolCall]) -> Result<String> {
    match result {
        Err(LlmError::Decode(message))
            if message == UNCLOSED
                && stop == Some(StopReason::ToolUse)
                && !calls.is_empty()
                && calls.iter().all(|c| !c.name.trim().is_empty() && c.arguments.is_object()) =>
        {
            Ok(String::new())
        }
        other => other,
    }
}

const CUT_THINKING: &str = "unterminated [thinking] block in model content (stop=max_tokens)";

/// Only an explicit stop before any answer or native call can qualify.
/// The boolean marks a confirmed length stop.
/// The turn owner decides whether it can pay for another generation.
pub fn unfinished_answer(error: &LlmError) -> Option<(&Usage, bool)> {
    match error.terminal_cause() {
        LlmError::IncompleteResponse {
            provider: "chat completions",
            reason: reason @ (UNCLOSED | CUT_THINKING),
            usage: Some(usage),
            ..
        } => Some((usage, *reason == CUT_THINKING)),
        _ => None,
    }
}

pub struct Config {
    pub base_url: String,
    pub api_key: Option<String>,
    pub context_window: usize,
    pub context_window_explicit: bool,
    pub metadata_api: crate::MetadataApi,
    /// How long the model may go silent mid-stream before the stream is
    /// abandoned. Without this a dropped connection looks like a model that is
    /// merely thinking, and the turn hangs until the overall timeout.
    pub stream_idle_timeout: Duration,
    /// How a request to this base leaves the machine — see [`crate::Proxy`].
    /// The default is whatever the environment says, which is what every
    /// provider did before an endpoint could say otherwise.
    pub proxy: crate::Proxy,
}

impl Config {
    pub fn new(base_url: String, api_key: Option<String>, context_window: usize) -> Self {
        Self {
            base_url,
            api_key,
            context_window,
            context_window_explicit: false,
            metadata_api: crate::MetadataApi::Auto,
            stream_idle_timeout: Duration::from_secs(90),
            proxy: Default::default(),
        }
    }
}

pub struct OpenAiCompatible {
    id: String,
    model: String,
    config: Config,
    http: reqwest::Client,
    context_key: [u8; 32],
}

impl OpenAiCompatible {
    pub fn new(id: &str, model: &str, mut config: Config) -> Result<Self> {
        config.metadata_api = config.metadata_api.resolved(id);
        let context_key = crate::catalog::context_key(
            &[
                "openai",
                config.metadata_api.as_str(),
                &config.base_url,
                config.api_key.as_deref().unwrap_or_default(),
                if config.api_key.is_some() { "credential" } else { "anonymous" },
                model,
                &config.context_window.to_string(),
                if config.context_window_explicit { "explicit" } else { "assumed" },
            ],
            &config.proxy,
        );
        let http = crate::client_for(&config.base_url, &config.proxy)?;
        Ok(Self { id: id.to_string(), model: model.to_string(), config, http, context_key })
    }
}

#[async_trait]
impl Provider for OpenAiCompatible {
    fn visit_connection_secrets(&self, visitor: &mut dyn FnMut(&str)) {
        if let Some(key) = &self.config.api_key {
            visitor(key);
        }
    }

    fn id(&self) -> &str {
        &self.id
    }

    fn dispatch_identity(&self) -> Option<crate::Dispatch> {
        crate::Dispatch::bounded(self.id(), &self.model, true)
    }

    fn context_window(&self) -> usize {
        self.config.context_window
    }

    fn context_key(&self) -> Option<[u8; 32]> {
        Some(self.context_key)
    }

    fn context_is_explicit(&self) -> bool {
        self.config.context_window_explicit
    }

    fn live_context_window(&self) -> bool {
        matches!(
            self.config.metadata_api,
            crate::MetadataApi::LmStudio | crate::MetadataApi::Ollama | crate::MetadataApi::LlamaCpp
        )
    }

    async fn discover_context_window(&self, limits: crate::CatalogLimits) -> Result<Option<usize>> {
        if self.context_is_explicit() && !self.live_context_window() {
            return Ok(Some(self.context_window()));
        }
        if self.config.metadata_api == crate::MetadataApi::Ollama {
            return Ok(self.probe_local_context(limits).await?.map(|observation| {
                let window = match observation {
                    crate::LocalContext::Loaded(window) | crate::LocalContext::Configured(window) => window,
                    crate::LocalContext::Estimated(window) => {
                        let assumed = self.context_window();
                        return if self.context_is_explicit() { assumed } else { window.min(assumed) };
                    }
                };
                if self.context_is_explicit() { window.min(self.context_window()) } else { window }
            }));
        }
        Ok(self
            .models_with(limits)
            .await?
            .into_iter()
            .find(|entry| native::matches(self.config.metadata_api, &entry.id, &self.model))
            .and_then(|entry| {
                entry.context_window.or_else(|| {
                    if !self.live_context_window() || self.config.metadata_api == crate::MetadataApi::LlamaCpp
                    {
                        entry.llama_cpp_initial_ceiling(self.context_window())
                    } else {
                        None
                    }
                })
            })
            .filter(|window| *window > 0)
            .map(
                |window| if self.context_is_explicit() { window.min(self.context_window()) } else { window },
            ))
    }

    async fn probe_local_context(&self, limits: crate::CatalogLimits) -> Result<Option<crate::LocalContext>> {
        if self.config.metadata_api == crate::MetadataApi::Ollama {
            native::ollama_context(self, limits).await
        } else {
            Ok(None)
        }
    }

    fn supports_streaming(&self) -> bool {
        true
    }

    fn takes_effort(&self) -> bool {
        chat_effort(&self.model, crate::Effort::High).is_some()
    }

    fn effort_use(&self, effort: crate::Effort) -> crate::EffortUse {
        match chat_effort(&self.model, effort) {
            Some(value) => crate::EffortUse::parameter("reasoning_effort", value),
            None => crate::EffortUse::Omitted { reason: "no effort mapping for this model" },
        }
    }

    async fn complete(&self, request: Request) -> Result<Response> {
        self.complete_with_metadata(request).await.map(|completed| completed.response)
    }

    async fn complete_with_metadata(&self, request: Request) -> Result<crate::Completion> {
        let resp = self.send(&request, false, request.prompt_bytes()).await?;
        let status = resp.status();
        if !status.is_success() {
            let asked = crate::retry_after(resp.headers());
            return Err(self
                .refused(status, asked, &crate::quoted_text(resp, self.config.stream_idle_timeout).await)
                .await);
        }
        let text = crate::whole_text(resp, &self.config.base_url, self.config.stream_idle_timeout).await?;

        let wire: WireResponse = serde_json::from_str(&text)
            .map_err(|e| LlmError::Decode(format!("{e}: {}", truncate(&text, 500))))?;
        if wire.error.is_some() {
            return Err(crate::provider_error_payload(&text));
        }
        let choice = wire
            .choices
            .into_iter()
            .next()
            .ok_or_else(|| LlmError::Decode("provider returned no choices".into()))?;

        let completion_confirmed = choice.finish_reason.is_some();
        let wire_stop = choice.finish_reason.as_deref().map(finish_reason);
        let stop_reason = wire_stop.unwrap_or(StopReason::Other);
        let tool_calls: Vec<ToolCall> = choice
            .message
            .tool_calls
            .filter(|_| completion_confirmed && stop_reason.allows_tool_calls())
            .unwrap_or_default()
            .into_iter()
            .map(|c| ToolCall {
                id: c.id,
                name: c.function.name,
                arguments: crate::parse_arguments(&c.function.arguments),
            })
            .collect();

        // Ollama can finish a valid call with `stop`.
        let stop_reason = stop_reason.with_tool_calls(!tool_calls.is_empty());

        if let Some(u) = &wire.usage {
            crate::meter::detail(
                u.completion_tokens_details.as_ref().and_then(|d| d.reasoning_tokens),
                u.prompt_tokens_details.as_ref().and_then(|d| d.cached_tokens),
            );
        }
        let usage_reported =
            wire.usage.as_ref().is_some_and(|u| u.prompt_tokens.is_some() && u.completion_tokens.is_some());
        let usage = Usage {
            input_tokens: wire.usage.as_ref().and_then(|u| u.prompt_tokens).unwrap_or(0),
            output_tokens: wire.usage.as_ref().and_then(|u| u.completion_tokens).unwrap_or(0),
            cache_read_tokens: wire.usage.as_ref().map(WireUsage::cached).unwrap_or(0),
            ..Default::default()
        };
        Ok(crate::Completion {
            dispatch: self.dispatch_identity(),
            usage_reported,
            completion_confirmed,
            response: Response {
                message: Message {
                    role: Role::Assistant,
                    content: {
                        let visible = visible::answer(
                            choice.message.content.map(Text::into_string).unwrap_or_default(),
                        );
                        if stop_reason == StopReason::MaxTokens && crate::meter::active() {
                            visible.unwrap_or_default()
                        } else {
                            visible_or_native(visible, wire_stop, &tool_calls).map_err(|error| {
                                if wire_stop == Some(StopReason::EndTurn)
                                    && tool_calls.is_empty()
                                    && usage_reported
                                    && matches!(&error, LlmError::Decode(message) if message == UNCLOSED)
                                {
                                    LlmError::IncompleteResponse {
                                        provider: "chat completions",
                                        reason: UNCLOSED,
                                        retryable: false,
                                        usage: Some(usage.clone()),
                                    }
                                } else {
                                    error
                                }
                            })?
                        }
                    },
                    tool_calls,
                    tool_call_id: None,
                    cache: false,
                    images: Vec::new(),
                    reasoning: Vec::new(),
                },
                stop_reason,
                usage,
                model: wire.model.unwrap_or_else(|| self.model.clone()),
            },
        })
    }

    async fn models(&self) -> Result<Vec<crate::ModelInfo>> {
        self.models_with(crate::CatalogLimits::default()).await
    }

    async fn models_with(&self, limits: crate::CatalogLimits) -> Result<Vec<crate::ModelInfo>> {
        #[derive(Deserialize)]
        struct Entry {
            id: String,
            #[serde(default)]
            owned_by: Option<String>,
            context_window: Option<usize>,
            context_length: Option<usize>,
            max_model_len: Option<usize>,
            #[serde(default, deserialize_with = "crate::catalog::deserialize_output_limit")]
            max_output_tokens: Option<u32>,
            #[serde(default, deserialize_with = "crate::catalog::deserialize_output_limit")]
            max_completion_tokens: Option<u32>,
            #[serde(default)]
            top_provider: serde_json::Value,
            #[serde(default)]
            supported_parameters: Option<Vec<String>>,
            #[serde(default)]
            architecture: serde_json::Value,
            #[serde(default)]
            meta: serde_json::Value,
            #[serde(default)]
            status: serde_json::Value,
        }

        let mut budget = crate::catalog::Budget::new(limits);
        let entries = self.compatible_model_index(&mut budget, |entry: &Entry| &entry.id).await?;
        let mut models: Vec<crate::ModelInfo> = entries
            .into_iter()
            .map(|e| {
                let (context_window, max_context_window, loaded) = if e.owned_by.as_deref()
                    == Some("llamacpp")
                    && !matches!(
                        self.config.metadata_api,
                        crate::MetadataApi::Ollama | crate::MetadataApi::LmStudio
                    ) {
                    native::llama_cpp_context(&e.meta, &e.status, e.context_length)
                } else {
                    // Native enrichment sets the window for LM Studio and Ollama.
                    let window = if self.live_context_window() {
                        None
                    } else {
                        [e.context_window, e.context_length, e.max_model_len]
                            .into_iter()
                            .flatten()
                            .filter(|window| *window > 0)
                            .min()
                    };
                    (window, None, None)
                };
                crate::ModelInfo {
                    id: e.id,
                    owned_by: e.owned_by,
                    context_window,
                    max_context_window,
                    max_output_tokens: [
                        e.max_output_tokens,
                        e.max_completion_tokens,
                        e.top_provider
                            .get("max_completion_tokens")
                            .and_then(crate::catalog::output_token_limit),
                    ]
                    .into_iter()
                    .flatten()
                    .min(),
                    loaded,
                    quantization: None,
                    capabilities: crate::ModelCapabilities {
                        tools: e.supported_parameters.as_ref().map(|p| p.iter().any(|v| v == "tools")),
                        image_input: e
                            .architecture
                            .get("input_modalities")
                            .and_then(|m| m.as_array())
                            .map(|modalities| modalities.iter().any(|m| m.as_str() == Some("image"))),
                        reasoning: e.supported_parameters.as_ref().and_then(|p| {
                            p.iter().any(|v| v == "reasoning" || v == "reasoning_effort").then_some(true)
                        }),
                        ..Default::default()
                    },
                }
            })
            .collect();
        native::enrich(self, &mut models, limits, &mut budget).await;
        Ok(models)
    }

    async fn stream(&self, request: Request) -> Result<ResponseStream> {
        let prompt_bytes = request.prompt_bytes();
        let resp = self.send(&request, true, prompt_bytes).await?;
        let status = resp.status();
        if !status.is_success() {
            let asked = crate::retry_after(resp.headers());
            return Err(self
                .refused(status, asked, &crate::quoted_text(resp, self.config.stream_idle_timeout).await)
                .await);
        }

        let idle = self.config.stream_idle_timeout;
        let endpoint = self.config.base_url.clone();
        let fallback_model = self.model.clone();
        let trace = request.trace;

        Ok(Box::pin(async_stream::try_stream! {
            let mut bytes = resp.bytes_stream();
            let mut frames = crate::Frames::new();
            let mut received = 0usize;
            let mut patience = StreamPatience::new(idle, prompt_bytes);
            let mut tools = ToolCallBuffer::default();
            let mut visible = visible::Visible::default();
            let mut usage = Usage::default();
            let mut usage_reported = false;
            let mut completion_confirmed = false;
            let mut model = fallback_model;
            let mut stop = None;

            'outer: loop {
                let Some(chunk) = patience.next_chunk(&mut bytes, &endpoint).await
                    .map_err(|error| frames.structured_trailing_error().unwrap_or(error))?
                else { break };
                received = received.saturating_add(chunk.len());
                if received > crate::MOST_REPLY_BYTES { Err(LlmError::Decode("stream exceeded the response byte budget".into()))?; }
                frames.feed(&chunk);
                if frames.held() > MAX_FRAME_BYTES {
                    Err(LlmError::Decode(format!(
                        "a single SSE frame passed {MAX_FRAME_BYTES} bytes with no separator"
                    )))?;
                }

                // SSE frames are separated by a blank line; a frame can span
                // several transport chunks, and a chunk can hold several frames.
                for frame in frames.ready() {
                    let (event, data) = crate::sse_event(&frame);
                    if event == "error" { Err(crate::provider_error_payload(&data))?; }
                    if chat_stream_done(event, &data) {
                        completion_confirmed = true;
                        break 'outer;
                    }
                    let Ok(parsed) = serde_json::from_str::<WireChunk>(&data) else { continue };
                    if parsed.error.is_some() {
                        Err(crate::provider_error_payload(&data))?;
                    }
                    if let Some(m) = parsed.model {
                        model = m;
                    }
                    if let Some(u) = parsed.usage {
                        trace.observe_usage(crate::ObservedUsage {
                            input_tokens: u.prompt_tokens,
                            output_tokens: u.completion_tokens,
                            cache_read_tokens: u.prompt_tokens_details.as_ref().and_then(|d| d.cached_tokens),
                            ..Default::default()
                        });
                        usage_reported = u.prompt_tokens.is_some() && u.completion_tokens.is_some();
                        usage = Usage {
                            input_tokens: u.prompt_tokens.unwrap_or(0),
                            output_tokens: u.completion_tokens.unwrap_or(0),
                            cache_read_tokens: u.cached(),
                            ..Default::default()
                        };
                    }
                    for choice in parsed.choices {
                        if let Some(text) = choice.delta.content.map(Text::into_string).filter(|t| !t.is_empty()) {
                            let text = visible.push(text);
                            if !text.is_empty() {
                                yield Delta::Text(text);
                            }
                            patience.progress();
                        }
                        if let Some(text) = choice.delta.reasoning_content.map(Text::into_string).filter(|t| !t.is_empty()) {
                            yield Delta::Reasoning(text);
                            patience.progress();
                        }
                        for call in choice.delta.tool_calls.unwrap_or_default() {
                            let function = call.function.unwrap_or_default();
                            let arguments = function.arguments.as_deref().unwrap_or_default();
                            tools.push(
                                call.index,
                                call.id.as_deref(),
                                function.name.as_deref(),
                                arguments,
                            )?;
                            if !arguments.is_empty()
                                || call.id.as_ref().is_some_and(|id| !id.is_empty())
                                || function.name.as_ref().is_some_and(|name| !name.is_empty())
                            {
                                patience.progress();
                            }
                        }
                        if let Some(reason) = choice.finish_reason {
                            if stop.is_none() { patience.progress(); }
                            stop = Some(finish_reason(&reason));
                        }
                    }
                }
            }

            if !completion_confirmed {
                if let Some(error) = frames.trailing_error() { Err(error)?; }
                // Some compatible servers close immediately after [DONE].
                // Only the literal terminal marker can finish a pending frame.
                completion_confirmed = frames.trailing_frame().is_some_and(|frame| {
                    let (event, data) = crate::sse_event(frame);
                    chat_stream_done(event, &data)
                });
            }
            let completion_confirmed = completion_confirmed || stop.is_some();
            let has_tools = !tools.is_empty();
            let stop_reason = stop.unwrap_or(StopReason::EndTurn)
                .with_tool_calls(completion_confirmed && has_tools);
            let calls = if completion_confirmed && stop_reason.allows_tool_calls() {
                tools.drain()?
            } else {
                Vec::new()
            };
            let tail = visible_or_native(visible.finish(), stop, &calls).map_err(|error| {
                if matches!(stop,Some(StopReason::EndTurn | StopReason::MaxTokens)) && !has_tools && usage_reported
                    && matches!(&error, LlmError::Decode(message) if message == UNCLOSED) {
                    LlmError::IncompleteResponse {
                        provider: "chat completions",
                        reason: if stop == Some(StopReason::MaxTokens) {CUT_THINKING} else {UNCLOSED},
                        retryable: false,
                        usage: Some(usage.clone()),
                    }
                } else {
                    // Report only parsed counters and terminal state. Neither
                    // the private block nor tool arguments belong in errors.
                    let reason = stop.map(|r| r.as_str()).unwrap_or("missing");
                    let counters = if usage_reported {
                        format!("input={}, output={}", usage.input_tokens, usage.output_tokens)
                    } else {
                        "usage=unavailable".into()
                    };
                    match error {
                        LlmError::Decode(message) => LlmError::Decode(format!(
                            "{message} (stop={reason}, tool_calls={has_tools}, {counters})"
                        )),
                        other => other,
                    }
                }
            })?;
            if !tail.is_empty() {
                yield Delta::Text(tail);
            }
            for call in calls {
                yield Delta::ToolCall(call);
            }
            yield Delta::ResponseMetadata { usage_reported, completion_confirmed };
            yield Delta::Done {
                stop_reason,
                usage,
                model,
            };
        }))
    }
}

impl OpenAiCompatible {
    async fn compatible_model_index<T: serde::de::DeserializeOwned>(
        &self,
        budget: &mut crate::catalog::Budget,
        id: impl Fn(&T) -> &str,
    ) -> Result<Vec<T>> {
        budget
            .list(
                |_| {
                    let mut request =
                        self.http.get(format!("{}/models", self.config.base_url.trim_end_matches('/')));
                    if let Some(key) = &self.config.api_key {
                        request = request.bearer_auth(key);
                    }
                    request
                },
                &self.config.base_url,
                crate::catalog::Paging::Single,
                id,
            )
            .await
    }

    fn reports_missing_model(&self, body: &str) -> bool {
        use serde_json::Value;

        let payload = serde_json::from_str::<Value>(body).ok();
        let error = payload.as_ref().map(|value| value.get("error").unwrap_or(value));
        if error.is_some_and(|error| {
            ["code", "type"]
                .into_iter()
                .any(|key| error.get(key).and_then(Value::as_str) == Some("model_not_found"))
        }) {
            return true;
        }
        let message = error.map_or(Some(body), |error| {
            error.as_str().or_else(|| error.get("message").and_then(Value::as_str))
        });
        message.is_some_and(|message| {
            let message = message.trim();
            message.eq_ignore_ascii_case("model not found")
                || message
                    .strip_prefix("model '")
                    .and_then(|name| name.strip_suffix("' not found"))
                    .is_some_and(|name| self.config.metadata_api.matches_model(&self.id, name, &self.model))
        })
    }

    async fn refused(
        &self,
        status: reqwest::StatusCode,
        retry_after: Option<std::time::Duration>,
        body: &str,
    ) -> LlmError {
        let error = LlmError::Status { status: status.as_u16(), body: truncate(body, 2000), retry_after };
        if status != reqwest::StatusCode::NOT_FOUND || !self.reports_missing_model(body) {
            return error;
        }
        // A missing model hint needs both the refusal and the model index.
        // Only IDs matter here, so don't probe native details or capabilities.
        #[derive(Deserialize)]
        struct ModelId {
            id: String,
        }
        let mut budget = crate::catalog::Budget::new(Default::default());
        let Ok(models) = self.compatible_model_index(&mut budget, |model: &ModelId| &model.id).await else {
            return error;
        };
        if models.iter().any(|model| self.config.metadata_api.matches_model(&self.id, &model.id, &self.model))
        {
            return error;
        }
        LlmError::NoSuchModel {
            model: self.model.clone(),
            endpoint: crate::origin(&self.config.base_url),
            available: models.into_iter().map(|m| m.id).collect(),
            error: Box::new(error),
        }
    }

    async fn send(&self, request: &Request, stream: bool, bytes: usize) -> Result<reqwest::Response> {
        let mut req = request.checked_body(self, |request| {
            let messages = crate::images::for_wire(&request.messages);
            let declared = crate::reasoning::effort(request)
                .and_then(|effort| request.model_capabilities.reasoning_override.as_ref()?.parameter(effort));
            let body = WireRequest {
                model: &self.model,
                messages: messages.iter().map(|message| WireMessage::from(message.as_ref())).collect(),
                tools: request
                    .tools
                    .iter()
                    .map(|t| WireTool {
                        r#type: "function",
                        function: WireFunction {
                            name: &t.name,
                            description: &t.description,
                            parameters: t.parameters.clone(),
                        },
                    })
                    .collect(),
                // Reasoning families reject the legacy token field and sampling
                // temperature. Omitting effort after a refusal does not change that.
                max_tokens: (!reasons(&self.model)).then_some(request.max_output_tokens),
                max_completion_tokens: reasons(&self.model).then_some(request.max_output_tokens),
                temperature: request.temperature.filter(|_| !reasons(&self.model)),
                stream,
                stream_options: stream.then_some(StreamOptions { include_usage: true }),
                reasoning_effort: declared
                    .as_ref()
                    .filter(|(name, _)| *name == "reasoning_effort")
                    .and_then(|(_, value)| value.as_str())
                    .or_else(|| crate::reasoning::effort(request).and_then(|e| chat_effort(&self.model, e))),
            };

            let req =
                self.http.post(format!("{}/chat/completions", self.config.base_url.trim_end_matches('/')));
            Ok(if let Some((path, value)) = crate::reasoning::custom_for(request, crate::Api::OpenAi) {
                let mut body =
                    serde_json::to_value(body).map_err(|error| LlmError::Other(error.to_string()))?;
                crate::reasoning::set_custom(&mut body, path, value);
                req.json(&body)
            } else {
                req.json(&body)
            })
        })?;
        if let Some(key) = &self.config.api_key {
            req = req.bearer_auth(key);
        }
        let patience = crate::first_token_patience(self.config.stream_idle_timeout, bytes);
        let base = self.config.base_url.clone();
        let response = crate::once_it_answers(patience, bytes, async move {
            request.trace.send(req, crate::Api::OpenAi).await.map_err(|e| LlmError::unreachable(&base, e))
        })
        .await?;
        request.trace.response(response.headers(), self.config.api_key.as_deref());
        Ok(response)
    }
}

fn chat_stream_done(event: &str, data: &str) -> bool {
    matches!(event, "" | "message") && data.trim() == "[DONE]"
}

fn finish_reason(raw: &str) -> StopReason {
    match raw {
        "tool_calls" | "function_call" => StopReason::ToolUse,
        "length" => StopReason::MaxTokens,
        "content_filter" => StopReason::Refusal,
        "stop" => StopReason::EndTurn,
        _ => StopReason::Other,
    }
}

#[derive(Serialize)]
struct WireRequest<'a> {
    model: &'a str,
    messages: Vec<WireMessage<'a>>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    tools: Vec<WireTool<'a>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    max_tokens: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    max_completion_tokens: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    temperature: Option<f32>,
    stream: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    stream_options: Option<StreamOptions>,
    #[serde(skip_serializing_if = "Option::is_none")]
    reasoning_effort: Option<&'a str>,
}

// Alibaba Token Plan's chat dialect accepts effort without GPT's sampling
// or token-field restrictions. Use its effective levels in receipts too.
// https://www.alibabacloud.com/help/en/model-studio/token-plan-faq
fn chat_effort(model: &str, effort: crate::Effort) -> Option<&'static str> {
    use crate::Effort::*;
    if model == "qwen4-max" {
        return Some(match effort {
            Low => "low",
            Medium | High => "high",
            XHigh | Max => "xhigh",
        });
    }
    reasoning_effort(model, effort)
}

/// The rung this dialect understands, or `None` for a model that has no
/// reasoning to spend.
///
/// Sent only to families that reason. A strict OpenAI-compatible server
/// rejects an unknown field outright rather than ignoring it, and most of what
/// speaks this dialect is not OpenAI — so the default is to say nothing, which
/// is also what the field did before it was mapped at all.
fn reasoning_effort(model: &str, effort: crate::Effort) -> Option<&'static str> {
    if !reasons(model) {
        return None;
    }
    use crate::Effort::*;
    use crate::effort::model_family;
    // Pro variants have a higher floor than the general-purpose model.
    if model_family(model, "gpt-5-pro") {
        return Some("high");
    }
    if effort == Low
        && ["gpt-5.2-pro", "gpt-5.4-pro", "gpt-5.5-pro"].iter().any(|family| model_family(model, family))
    {
        return Some("medium");
    }
    let max = ["gpt-5.6", "gpt-6", "gpt-6.1"].iter().any(|family| model_family(model, family));
    let xhigh = max
        || ["gpt-5.1-codex-max", "gpt-5.2", "gpt-5.3", "gpt-5.4", "gpt-5.5"]
            .iter()
            .any(|family| model_family(model, family));
    Some(match effort {
        Low => "low",
        Medium => "medium",
        Max if max => "max",
        XHigh | Max if xhigh => "xhigh",
        High | XHigh | Max => "high",
    })
}

/// Whether a model's name is one of the reasoning families: the `o` series, and
/// `gpt` from 5 up.
///
/// A shape rather than a list of names. A list ages the moment a family gains a
/// version — three references in one day were maintaining one: a table of new
/// model names, and two fixes for a version comparison that read `gpt-5.1` as
/// something other than `gpt-5`. And the two mistakes are not equal here.
/// Sending the field to something that will not take it costs one refusal,
/// which [`crate::retry`] answers by dropping it and asking again, and then
/// never sends it to that endpoint again. Not sending it is silent: the model
/// reasons at whatever the endpoint defaults to, forever, and nothing says so.
fn reasons(model: &str) -> bool {
    let mut name = model.chars();
    match (name.next(), name.next()) {
        // `o1`, `o3-mini`, `o4`, and whatever the next one is — but not `opus`
        // or `olmo`, where what follows the `o` is a letter.
        (Some('o'), Some(next)) if next.is_ascii_digit() => return true,
        _ => {}
    }
    let Some(version) = model.strip_prefix("gpt-") else { return false };
    let major: String = version.chars().take_while(char::is_ascii_digit).collect();
    major.parse::<u32>().is_ok_and(|n| n >= 5)
}

/// Without this, a streamed response carries no token counts at all, and the
/// context budget has nothing to work from.
#[derive(Serialize)]
struct StreamOptions {
    include_usage: bool,
}

#[derive(Serialize)]
struct WireMessage<'a> {
    role: &'static str,
    content: serde_json::Value,
    #[serde(skip_serializing_if = "Option::is_none")]
    tool_call_id: Option<&'a str>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    tool_calls: Vec<WireToolCall<'a>>,
}

impl<'a> From<&'a Message> for WireMessage<'a> {
    fn from(m: &'a Message) -> Self {
        Self {
            role: match m.role {
                Role::System => "system",
                Role::User => "user",
                Role::Assistant => "assistant",
                Role::Tool => "tool",
            },
            content: if m.images.is_empty() {
                serde_json::json!(m.content)
            } else {
                let mut parts = vec![serde_json::json!({"type":"text", "text":m.content})];
                parts.extend(m.images.iter().map(|image| serde_json::json!({
                    "type":"image_url", "image_url":{"url":format!("data:{};base64,{}", image.mime_type, image.data)}
                })));
                serde_json::json!(parts)
            },
            tool_call_id: m.tool_call_id.as_deref(),
            tool_calls: m
                .tool_calls
                .iter()
                .map(|c| WireToolCall {
                    id: &c.id,
                    r#type: "function",
                    function: WireCallFunction {
                        name: &c.name,
                        // Older sessions can store null for absent arguments. Strict
                        // Chat endpoints require an object in replayed history.
                        arguments: if c.arguments.is_null() {
                            "{}".to_owned()
                        } else {
                            c.arguments.to_string()
                        },
                    },
                })
                .collect(),
        }
    }
}

#[derive(Serialize)]
struct WireToolCall<'a> {
    id: &'a str,
    r#type: &'static str,
    function: WireCallFunction<'a>,
}

#[derive(Serialize)]
struct WireCallFunction<'a> {
    name: &'a str,
    arguments: String,
}

#[derive(Serialize)]
struct WireTool<'a> {
    r#type: &'static str,
    function: WireFunction<'a>,
}

#[derive(Serialize)]
struct WireFunction<'a> {
    name: &'a str,
    description: &'a str,
    parameters: serde_json::Value,
}

#[derive(Deserialize)]
struct WireResponse {
    #[serde(default)]
    model: Option<String>,
    #[serde(default)]
    choices: Vec<WireChoice>,
    error: Option<serde_json::Value>,
    #[serde(default)]
    usage: Option<WireUsage>,
}

#[derive(Deserialize)]
struct WireChoice {
    message: WireRespMessage,
    #[serde(default)]
    finish_reason: Option<String>,
}

#[derive(Deserialize)]
struct WireRespMessage {
    #[serde(default)]
    content: Option<Text>,
    #[serde(default)]
    tool_calls: Option<Vec<WireRespToolCall>>,
}

#[derive(Deserialize)]
struct WireRespToolCall {
    id: String,
    function: WireRespFunction,
}

#[derive(Deserialize)]
struct WireRespFunction {
    name: String,
    #[serde(default)]
    arguments: String,
}

#[derive(Deserialize)]
struct WireChunk {
    #[serde(default)]
    model: Option<String>,
    #[serde(default)]
    choices: Vec<WireChunkChoice>,
    error: Option<serde_json::Value>,
    #[serde(default)]
    usage: Option<WireUsage>,
}

#[derive(Deserialize)]
struct WireChunkChoice {
    #[serde(default)]
    delta: WireDelta,
    #[serde(default)]
    finish_reason: Option<String>,
}

#[derive(Default, Deserialize)]
struct WireDelta {
    #[serde(default)]
    content: Option<Text>,
    /// Non-standard but widely emitted by reasoning models.
    #[serde(default, alias = "reasoning")]
    reasoning_content: Option<Text>,
    #[serde(default)]
    tool_calls: Option<Vec<WireDeltaToolCall>>,
}

/// The text of a message, however the server spells it.
///
/// The dialect as written says a string. Several servers that implement it send
/// a list of parts instead — the Responses shape leaking into chat-completions —
/// and one field typed as a string makes the whole frame fail to parse. A frame
/// that fails to parse is skipped, so the reply arrives empty with nothing
/// anywhere saying why.
#[derive(Deserialize)]
#[serde(untagged)]
enum Text {
    One(String),
    Parts(Vec<Part>),
}

#[derive(Deserialize)]
struct Part {
    #[serde(default)]
    text: String,
}

impl Text {
    fn into_string(self) -> String {
        match self {
            Self::One(text) => text,
            Self::Parts(parts) => parts.into_iter().map(|p| p.text).collect(),
        }
    }
}

#[derive(Deserialize)]
struct WireDeltaToolCall {
    #[serde(default)]
    index: usize,
    #[serde(default)]
    id: Option<String>,
    #[serde(default)]
    function: Option<WireDeltaFunction>,
}

#[derive(Default, Deserialize)]
struct WireDeltaFunction {
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    arguments: Option<String>,
}

#[derive(Deserialize)]
struct WireOutputDetails {
    reasoning_tokens: Option<u32>,
}
#[derive(Deserialize)]
struct WireUsage {
    completion_tokens_details: Option<WireOutputDetails>,
    #[serde(default)]
    prompt_tokens: Option<u32>,
    #[serde(default)]
    completion_tokens: Option<u32>,
    /// What the provider served from its cache rather than reading again.
    ///
    /// Never read here before, so every turn over this route reported nothing
    /// cached whether or not anything was — and the one number that says
    /// whether a long turn is costing what it looks like was the one nobody
    /// had. Anthropic's route has always carried it; this one is the dialect
    /// most endpoints speak, so it is where most of the bill is.
    #[serde(default)]
    prompt_tokens_details: Option<WireCached>,
}

#[derive(Deserialize)]
struct WireCached {
    cached_tokens: Option<u32>,
}

impl WireUsage {
    fn cached(&self) -> u32 {
        self.prompt_tokens_details.as_ref().and_then(|d| d.cached_tokens).unwrap_or(0)
    }
}

#[cfg(test)]
mod history_replay_tests {
    use super::{Message, WireMessage};
    use serde_json::json;

    #[test]
    fn null_arguments_become_empty_object_only_on_the_wire() {
        let mut message = Message::assistant("");
        for arguments in [json!(null), json!({"path":"x","option":null})] {
            message.tool_calls.push(crate::ToolCall {
                id: format!("call_{}", message.tool_calls.len()),
                name: "sample".into(),
                arguments,
            });
        }
        let wire = serde_json::to_value(WireMessage::from(&message)).unwrap();
        let calls = &wire["tool_calls"];
        assert_eq!(calls[0]["function"]["arguments"], "{}");
        assert_eq!(calls[1]["function"]["arguments"], message.tool_calls[1].arguments.to_string());
        assert!(message.tool_calls[0].arguments.is_null());
    }
}
