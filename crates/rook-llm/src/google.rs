//! Google's `generateContent` API.
//!
//! Gemini is reachable through the OpenAI dialect, but not fully: its own shape
//! differs in four ways that matter. There are two roles, `user` and `model`,
//! and no system one — the system prompt is a separate top-level field. Tool
//! calls and their results are `parts` of a message rather than a parallel
//! array. A result goes back inside a *user* message. Calls without native
//! IDs are matched by function name and order.

use std::collections::HashMap;
use std::time::Duration;

use async_trait::async_trait;
use serde::Deserialize;
use serde_json::{Value, json};

use crate::stream::{Delta, ResponseStream, StreamPatience};
use crate::{
    LlmError, Message, ModelInfo, Provider, Request, Response, Result, Role, StopReason, ToolCall, Usage,
    truncate,
};

mod schema;

const MAX_FRAME_BYTES: usize = 8 << 20;
const REPLAY: &str = "rook_google_parts_v1";
const STOP: &str = "STOP";
const MAX_TOKENS: &str = "MAX_TOKENS";
const CONTINUATION: &str = "CONTINUATION";

pub struct Config {
    pub base_url: String,
    pub api_key: String,
    pub context_window: usize,
    pub context_window_explicit: bool,
    pub stream_idle_timeout: Duration,
    /// How a request to this base leaves the machine — see [`crate::Proxy`].
    /// The default is whatever the environment says, which is what every
    /// provider did before an endpoint could say otherwise.
    pub proxy: crate::Proxy,
}

impl Config {
    pub fn new(base_url: String, api_key: String, model: &str) -> Self {
        Self {
            base_url,
            api_key,
            context_window: context_window_for(model),
            context_window_explicit: false,
            stream_idle_timeout: Duration::from_secs(90),
            proxy: Default::default(),
        }
    }
}

/// Anything unrecognised gets a small window rather than an optimistic guess:
/// budgeting against a window the model does not have fails the request,
/// budgeting low only wastes some of it.
fn context_window_for(model: &str) -> usize {
    match model {
        m if m.starts_with("gemini-1.5-pro") => 2_097_152,
        m if m.starts_with("gemini-") => 1_048_576,
        _ => 32_768,
    }
}

pub struct Google {
    id: String,
    model: String,
    config: Config,
    http: reqwest::Client,
    context_key: [u8; 32],
}

impl Google {
    pub fn new(id: &str, model: &str, config: Config) -> Result<Self> {
        let context_key = crate::catalog::context_key(
            &[
                "google",
                &config.base_url,
                &config.api_key,
                model,
                &config.context_window.to_string(),
                if config.context_window_explicit { "explicit" } else { "assumed" },
            ],
            &config.proxy,
        );
        let http = crate::client_for(&config.base_url, &config.proxy)?;
        Ok(Self { id: id.to_string(), model: model.to_string(), config, http, context_key })
    }

    fn endpoint(&self, path: &str) -> String {
        format!("{}/{path}", self.config.base_url.trim_end_matches('/'))
    }

    /// In a header rather than the `?key=` query parameter the docs lead with:
    /// a url carrying a credential ends up in logs and in error messages.
    fn authorized(&self, request: reqwest::RequestBuilder) -> reqwest::RequestBuilder {
        request.header("x-goog-api-key", &self.config.api_key)
    }

    async fn send(&self, request: &Request, stream: bool, bytes: usize) -> Result<reqwest::Response> {
        let path = match stream {
            true => format!("models/{}:streamGenerateContent?alt=sse", self.model),
            false => format!("models/{}:generateContent", self.model),
        };
        if !self.can_replay_reasoning(&request.messages) {
            return Err(LlmError::Decode(
                "Gemini cannot replay provider state for the current turn on this route".into(),
            ));
        }
        let req = request.checked_body(self, |request| {
            let body = wire_request(&self.model, request, &self.context_key)?;
            Ok(self.authorized(self.http.post(self.endpoint(&path)).json(&body)))
        })?;
        let patience = crate::first_token_patience(self.config.stream_idle_timeout, bytes);
        let base = self.config.base_url.clone();
        let response = crate::once_it_answers(patience, bytes, async move {
            request.trace.send(req, crate::Api::Google).await.map_err(|e| LlmError::unreachable(&base, e))
        })
        .await?;
        request.trace.response(response.headers(), Some(&self.config.api_key));
        Ok(response)
    }
}

#[async_trait]
impl Provider for Google {
    fn visit_connection_secrets(&self, visitor: &mut dyn FnMut(&str)) {
        visitor(&self.config.api_key);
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

    async fn discover_context_window(&self, limits: crate::CatalogLimits) -> Result<Option<usize>> {
        if self.context_is_explicit() {
            return Ok(Some(self.context_window()));
        }
        Ok(self
            .models_with(limits)
            .await?
            .into_iter()
            .find(|entry| entry.id == self.model)
            .and_then(|entry| entry.context_window)
            .filter(|window| *window > 0))
    }

    fn supports_streaming(&self) -> bool {
        true
    }

    fn can_replay_reasoning(&self, messages: &[Message]) -> bool {
        required_reasoning(messages).all(|(message, _)| replay_parts(message, &self.context_key).is_some())
    }

    fn takes_effort(&self) -> bool {
        thinking_parameter(&self.model, crate::Effort::High, None).is_some()
    }

    fn effort_use(&self, effort: crate::Effort) -> crate::EffortUse {
        thinking_effort_use(thinking_parameter(&self.model, effort, None))
    }

    fn effort_use_at_output_limit(&self, effort: crate::Effort, output: u32) -> crate::EffortUse {
        thinking_effort_use(thinking_parameter(&self.model, effort, Some(output)))
    }

    async fn models(&self) -> Result<Vec<ModelInfo>> {
        self.models_with(crate::CatalogLimits::default()).await
    }

    async fn models_with(&self, limits: crate::CatalogLimits) -> Result<Vec<ModelInfo>> {
        #[derive(Deserialize)]
        struct Entry {
            /// Fully qualified, as `models/gemini-2.5-pro`.
            name: String,
            #[serde(default, rename = "displayName")]
            display_name: Option<String>,
            #[serde(default, rename = "inputTokenLimit")]
            input_token_limit: Option<usize>,
            #[serde(
                default,
                rename = "outputTokenLimit",
                deserialize_with = "crate::catalog::deserialize_output_limit"
            )]
            output_token_limit: Option<u32>,
            #[serde(default)]
            thinking: Option<bool>,
        }

        let page_size = limits.bounded().max_models.min(1000);
        let endpoint = reqwest::Url::parse(&self.endpoint("models"))
            .map_err(|e| LlmError::Other(format!("invalid model catalog endpoint: {e}")))?;
        let mut budget = crate::catalog::Budget::new(limits);
        let entries: Vec<Entry> = budget
            .list(
                |cursor| {
                    let mut url = endpoint.clone();
                    url.query_pairs_mut().append_pair("pageSize", &page_size.to_string());
                    if let Some(cursor) = cursor {
                        url.query_pairs_mut().append_pair("pageToken", cursor);
                    }
                    self.authorized(self.http.get(url))
                },
                &self.config.base_url,
                crate::catalog::Paging::Google,
                |entry: &Entry| &entry.name,
            )
            .await?;
        Ok(entries
            .into_iter()
            .map(|e| ModelInfo {
                id: e.name.trim_start_matches("models/").to_string(),
                owned_by: e.display_name,
                context_window: e.input_token_limit,
                max_context_window: None,
                max_output_tokens: e.output_token_limit,
                loaded: None,
                quantization: None,
                capabilities: crate::ModelCapabilities { reasoning: e.thinking, ..Default::default() },
            })
            .collect())
    }

    async fn complete(&self, request: Request) -> Result<Response> {
        self.complete_with_metadata(request).await.map(|completed| completed.response)
    }

    async fn complete_with_metadata(&self, request: Request) -> Result<crate::Completion> {
        let response = self.send(&request, false, request.prompt_bytes()).await?;
        let status = response.status();
        if !status.is_success() {
            return Err(LlmError::Status {
                status: status.as_u16(),
                retry_after: crate::retry_after(response.headers()),
                body: crate::quoted_text(response, self.config.stream_idle_timeout).await,
            });
        }
        let text =
            crate::whole_text(response, &self.config.base_url, self.config.stream_idle_timeout).await?;

        let wire: WireResponse = serde_json::from_str(&text)
            .map_err(|e| LlmError::Decode(format!("{e}: {}", truncate(&text, 500))))?;
        if wire.error.is_some() {
            return Err(crate::provider_error_payload(&text));
        }
        let usage = wire.usage.unwrap_or_default();
        crate::meter::detail(usage.thoughts_token_count, usage.cached_content_token_count);
        if let Some(error) = wire.prompt_block(usage) {
            request.trace.observe_usage(usage.observed());
            return Err(error);
        }
        let usage_reported = usage.reported();
        let candidate = wire.candidates.into_iter().next();
        let finish = candidate.as_ref().and_then(|c| terminal_reason(c.finish_reason.as_deref()));
        let called = candidate.as_ref().is_some_and(|candidate| candidate.content.parts.iter().any(has_call));
        if let Some((reason, retryable)) = invalid_finish(finish, called) {
            return Err(LlmError::IncompleteResponse {
                provider: "google",
                reason,
                retryable,
                usage: usage_reported.then(|| usage.into()),
            });
        }

        let stop_reason = stop_reason(finish, called);
        let completion_confirmed = confirmed_finish(finish);
        let admit_state = finish == Some(STOP);
        let mut content = String::new();
        let mut tool_calls = Vec::new();
        let parts = candidate.map(|candidate| candidate.content.parts).unwrap_or_default();
        for part in &parts {
            if !admit_state && has_call(part) {
                continue;
            }
            match Part::project(part, tool_calls.len())? {
                Piece::Text(text) => content.push_str(&text),
                Piece::Thought(_) => {}
                Piece::Call(call) => {
                    if tool_calls.len() >= crate::stream::MAX_TOOL_CALLS {
                        return Err(LlmError::Decode("Gemini response exceeded the tool call limit".into()));
                    }
                    tool_calls.push(call);
                }
            }
        }

        Ok(crate::Completion {
            dispatch: self.dispatch_identity(),
            usage_reported,
            completion_confirmed,
            response: Response {
                stop_reason,
                message: Message {
                    role: Role::Assistant,
                    content,
                    tool_calls,
                    tool_call_id: None,
                    cache: false,
                    images: Vec::new(),
                    reasoning: if admit_state {
                        replay_block(parts, self.context_key).into_iter().collect()
                    } else {
                        Vec::new()
                    },
                },
                usage: usage.into(),
                model: wire.model_version.unwrap_or_else(|| self.model.clone()),
            },
        })
    }

    async fn stream(&self, request: Request) -> Result<ResponseStream> {
        let prompt_bytes = request.prompt_bytes();
        let response = self.send(&request, true, prompt_bytes).await?;
        let status = response.status();
        if !status.is_success() {
            return Err(LlmError::Status {
                status: status.as_u16(),
                retry_after: crate::retry_after(response.headers()),
                body: crate::quoted_text(response, self.config.stream_idle_timeout).await,
            });
        }

        let idle = self.config.stream_idle_timeout;
        let endpoint = self.config.base_url.clone();
        let fallback_model = self.model.clone();
        let scope = self.context_key;
        let trace = request.trace;

        Ok(Box::pin(async_stream::try_stream! {
            let mut bytes = response.bytes_stream();
            let mut frames = crate::Frames::new();
            let mut received = 0usize;
            let mut patience = StreamPatience::new(idle, prompt_bytes);
            let mut model = fallback_model;
            let mut usage = UsageMetadata::default();
            let mut finish = None;
            let mut call_count = 0;
            let mut parts = Vec::new();

            loop {
                let Some(chunk) = patience.next_chunk(&mut bytes, &endpoint).await
                    .map_err(|error| frames.structured_trailing_error()
                        .or_else(|| trailing_prompt_block(&frames, usage, &trace)).unwrap_or(error))?
                else { break };
                received = received.saturating_add(chunk.len());
                if received > crate::MOST_REPLY_BYTES { Err(LlmError::Decode("stream exceeded the response byte budget".into()))?; }
                frames.feed(&chunk);
                if frames.held() > MAX_FRAME_BYTES {
                    Err(LlmError::Decode("an event exceeded the frame cap".into()))?;
                }

                for frame in frames.ready() {
                    let (event, data) = crate::sse_event(&frame);
                    if event == "error" { Err(crate::provider_error_payload(&data))?; }
                    let Ok(wire) = serde_json::from_str::<WireResponse>(&data) else { continue };
                    if wire.error.is_some() {
                        Err(crate::provider_error_payload(&data))?;
                    }
                    if let Some(reported) = wire.usage {
                        usage.update(reported);
                        trace.observe_usage(usage.observed());
                    }
                    if let Some(error) = wire.prompt_block(usage) { Err(error)?; }
                    if let Some(m) = wire.model_version {
                        model = m;
                    }
                    for candidate in wire.candidates {
                        let called = call_count > 0 || candidate.content.parts.iter().any(has_call);
                        let reason = terminal_reason(candidate.finish_reason.as_deref());
                        if let Some((reason, retryable)) = invalid_finish(reason, called) {
                            Err(LlmError::IncompleteResponse {
                                provider: "google",
                                reason,
                                // A call in an earlier frame still prevents automatic replay.
                                retryable: retryable && call_count == 0,
                                usage: usage.reported().then(|| usage.into()),
                            })?;
                        }
                        if let Some(reason) = reason {
                            if finish.is_none() { patience.progress(); }
                            if !matches!(finish.as_deref(), Some(MAX_TOKENS | CONTINUATION)) {
                                finish = Some(reason.to_owned());
                            }
                        }
                        // A call can be incomplete until the finish reason arrives.
                        // Keep its raw part, including any signature, for validation then.
                        for part in candidate.content.parts {
                            if has_call(&part) {
                                if call_count >= crate::stream::MAX_TOOL_CALLS {
                                    Err(LlmError::Decode("Gemini stream exceeded the tool call limit".into()))?;
                                }
                                call_count += 1;
                                patience.progress();
                            } else {
                                match Part::project(&part, 0)? {
                                    Piece::Text(text) if !text.is_empty() => {
                                        yield Delta::Text(text);
                                        patience.progress();
                                    }
                                    Piece::Thought(text) if !text.is_empty() => {
                                        yield Delta::Reasoning(text);
                                        patience.progress();
                                    }
                                    _ => {}
                                }
                            }
                            retain_part(&mut parts, part);
                        }
                    }
                }
            }

            if let Some(error) = frames.trailing_error().or_else(|| trailing_prompt_block(&frames, usage, &trace)) {
                Err(error)?;
            }
            let finish = finish.as_deref();
            let stop_reason = stop_reason(finish, call_count > 0);
            if finish == Some(STOP) {
                let mut calls = Vec::with_capacity(call_count);
                for part in parts.iter().filter(|part| has_call(part)) {
                    if let Piece::Call(call) = Part::project(part, calls.len())? {
                        calls.push(call);
                    }
                }
                if let Some(state) = replay_block(parts, scope) {
                    yield Delta::ReasoningDone(state);
                }
                for call in calls {
                    yield Delta::ToolCall(call);
                }
            }
            if finish == Some(CONTINUATION) {
                yield Delta::IncompleteDetails("Gemini reported CONTINUATION and requires a continuation token to resume.".into());
            }
            yield Delta::ResponseMetadata { usage_reported: usage.reported(), completion_confirmed: confirmed_finish(finish) };
            yield Delta::Done {
                stop_reason,
                usage: usage.into(),
                model,
            };
        }))
    }
}

fn terminal_reason(raw: Option<&str>) -> Option<&str> {
    raw.map(str::trim).filter(|reason| !matches!(*reason, "" | "FINISH_REASON_UNSPECIFIED"))
}

fn confirmed_finish(reason: Option<&str>) -> bool {
    reason.is_some_and(|reason| reason != CONTINUATION)
}

/// A tool batch can be admitted only after the provider's normal stop.
fn stop_reason(raw: Option<&str>, called_tools: bool) -> StopReason {
    match raw {
        raw if refused(raw) => StopReason::Refusal,
        Some(MAX_TOKENS) => StopReason::MaxTokens,
        Some(STOP) => StopReason::EndTurn.with_tool_calls(called_tools),
        _ => StopReason::Other,
    }
}

fn refused(raw: Option<&str>) -> bool {
    matches!(
        raw,
        Some(
            "SAFETY"
                | "RECITATION"
                | "LANGUAGE"
                | "BLOCKLIST"
                | "PROHIBITED_CONTENT"
                | "SPII"
                | "IMAGE_SAFETY"
                | "IMAGE_PROHIBITED_CONTENT"
                | "IMAGE_RECITATION"
                | "ESCALATION"
                | "PUP_LIMITED_DISABLED"
        )
    )
}

fn invalid_finish(raw: Option<&str>, called_tools: bool) -> Option<(&'static str, bool)> {
    match raw {
        Some("MALFORMED_RESPONSE") => Some(("MALFORMED_RESPONSE", true)),
        Some("MALFORMED_FUNCTION_CALL") => Some(("MALFORMED_FUNCTION_CALL", false)),
        Some("UNEXPECTED_TOOL_CALL") => Some(("UNEXPECTED_TOOL_CALL", false)),
        Some("TOO_MANY_TOOL_CALLS") => Some(("TOO_MANY_TOOL_CALLS", false)),
        Some("MISSING_THOUGHT_SIGNATURE") => Some(("MISSING_THOUGHT_SIGNATURE", false)),
        raw if refused(raw) && called_tools => Some(("refused generation included tool calls", false)),
        _ => None,
    }
}

fn wire_request(model: &str, request: &Request, scope: &[u8; 32]) -> Result<Value> {
    let mut system = String::new();
    let mut contents: Vec<Value> = Vec::new();
    let mut called: HashMap<&str, (usize, &str, Option<&str>)> = HashMap::new();
    let mut results = Vec::new();
    let family = model.strip_prefix("models/").unwrap_or(model);
    let native_tool_images = family
        .strip_prefix("gemini-")
        .and_then(|version| version.split(['.', '-']).next()?.parse::<u32>().ok())
        .is_some_and(|generation| generation >= 3);

    let messages = crate::images::for_wire_with_tool_images(&request.messages, |image| {
        native_tool_images && matches!(image.mime_type.as_str(), "image/png" | "image/jpeg" | "image/webp")
    });
    let inline_image =
        |image: &crate::Image| json!({"inlineData":{"mimeType":image.mime_type,"data":image.data}});
    for message in &messages {
        if matches!(message.role, Role::User | Role::Assistant) {
            finish_tool_batch(&mut contents, &mut results);
            called.clear();
        }
        match message.role {
            Role::System => {
                if !system.is_empty() {
                    system.push_str("\n\n");
                }
                system.push_str(&message.content);
            }
            Role::User => {
                let mut parts = vec![json!({"text":message.content})];
                parts.extend(message.images.iter().map(inline_image));
                append_user_parts(&mut contents, parts);
            }
            Role::Assistant => {
                if let Some(parts) = replay_parts(message, scope) {
                    for (index, (part, call)) in
                        parts.iter().filter(|part| has_call(part)).zip(&message.tool_calls).enumerate()
                    {
                        called.insert(&call.id, (index, &call.name, native_call_id(part)));
                    }
                    contents.push(json!({"role":"model", "parts":parts}));
                    continue;
                }
                let mut parts: Vec<Value> = Vec::new();
                if !message.content.is_empty() {
                    parts.push(json!({ "text": message.content }));
                }
                for (index, call) in message.tool_calls.iter().enumerate() {
                    called.insert(&call.id, (index, &call.name, None));
                    parts.push(json!({
                        "functionCall": { "name": call.name, "args": call.arguments }
                    }));
                }
                if !parts.is_empty() {
                    contents.push(json!({ "role": "model", "parts": parts }));
                }
            }
            Role::Tool => {
                let (index, name, native_id) =
                    message.tool_call_id.as_deref().and_then(|id| called.remove(id)).ok_or_else(|| {
                        LlmError::Decode(
                            "Gemini tool result has no matching call in the current batch".into(),
                        )
                    })?;
                let mut response = json!({"name":name,"response":{"result":message.content}});
                if let Some(id) = native_id {
                    response["id"] = json!(id);
                }
                if !message.images.is_empty() {
                    response["parts"] = Value::Array(message.images.iter().map(inline_image).collect());
                }
                results.push((index, json!({"functionResponse":response})));
            }
        }
    }
    finish_tool_batch(&mut contents, &mut results);

    let mut body = json!({
        "contents": contents,
        "generationConfig": {
            "maxOutputTokens": request.max_output_tokens,
        },
    });
    if let Some(temperature) = request.temperature {
        body["generationConfig"]["temperature"] = json!(temperature);
    }
    if !system.is_empty() {
        body["systemInstruction"] = json!({ "parts": [{ "text": system }] });
    }
    if !request.tools.is_empty() {
        let declarations: Vec<Value> = request
            .tools
            .iter()
            // ToolSpec holds JSON Schema, including MCP declarations. `parameters`
            // is Google's narrower OpenAPI Schema message; these two fields are
            // mutually exclusive in FunctionDeclaration.
            .map(|t| json!({ "name": t.name, "description": t.description, "parametersJsonSchema": schema::parameters(&t.parameters) }))
            .collect();
        body["tools"] = json!([{ "functionDeclarations": declarations }]);
    }
    // Only when the caller asked: a model without a thinking budget rejects the
    // field outright, and most requests do not set an effort.
    if let Some((name, value)) = crate::reasoning::effort(request)
        .and_then(|effort| thinking_parameter(model, effort, Some(request.max_output_tokens)))
    {
        body["generationConfig"]["thinkingConfig"] = json!({ name: value });
    }
    if let Some((name, value)) = crate::reasoning::effort(request).and_then(|effort| {
        request
            .model_capabilities
            .reasoning_override
            .as_ref()?
            .parameter_for_output(effort, request.max_output_tokens)
    }) {
        let name = name.rsplit('.').next().unwrap_or(name);
        body["generationConfig"]["thinkingConfig"] = json!({name:value});
    }
    if let Some((path, value)) = crate::reasoning::custom_for(request, crate::Api::Google) {
        crate::reasoning::set_custom(&mut body, path, value);
    }
    Ok(body)
}

/// GenerateContent uses budgets for 2.5 and levels for 3.x. This is not
/// the Interactions API, whose 2.5 examples also use levels.
fn thinking_parameter(
    model: &str,
    effort: crate::Effort,
    output: Option<u32>,
) -> Option<(&'static str, Value)> {
    use crate::Effort::*;
    use crate::effort::model_family;
    let model = model.strip_prefix("models/").unwrap_or(model);
    if model_family(model, "gemini-3.1-flash-lite-image") {
        return Some(("thinkingLevel", json!(if effort == Low { "minimal" } else { "high" })));
    }
    if [
        "gemini-3",
        "gemini-3.1",
        "gemini-3.5",
        "gemini-3.6",
        "gemini-3.7",
        "gemini-3.8",
        "gemini-robotics-er-2",
    ]
    .iter()
    .any(|family| model_family(model, family))
    {
        let value = match effort {
            Low => "low",
            Medium if !model_family(model, "gemini-3-pro") => "medium",
            _ => "high",
        };
        return Some(("thinkingLevel", json!(value)));
    }
    // Image-only and TTS variants do not inherit the text model's controls.
    if (model_family(model, "gemini-2.5-pro")
        || model_family(model, "gemini-2.5-flash")
        || model_family(model, "gemini-robotics-er-1.6"))
        && !model.contains("image")
        && !model.contains("tts")
    {
        let mut budget = thinking_budget(model, effort);
        if let Some(output) = output {
            let minimum = if model_family(model, "gemini-2.5-flash-lite") {
                512
            } else if model_family(model, "gemini-2.5-pro") {
                128
            } else {
                1
            };
            if output <= minimum {
                // Flash can disable thinking. Other models can use the server
                // default when no explicit budget fits alongside an answer.
                return (output > 0 && model_family(model, "gemini-2.5-flash"))
                    .then(|| ("thinkingBudget", json!(0)));
            }
            budget = budget
                .min(output.saturating_sub(crate::reasoning::GOOGLE_VISIBLE_OUTPUT_RESERVE).max(minimum));
        }
        return Some(("thinkingBudget", json!(budget)));
    }
    None
}

fn thinking_effort_use(parameter: Option<(&'static str, Value)>) -> crate::EffortUse {
    match parameter {
        Some(("thinkingLevel", value)) => crate::EffortUse::parameter(
            "generationConfig.thinkingConfig.thinkingLevel",
            value.as_str().unwrap_or_default(),
        ),
        Some((_, value)) => {
            crate::EffortUse::parameter("generationConfig.thinkingConfig.thinkingBudget", value)
        }
        None => {
            crate::EffortUse::Omitted { reason: "no effort mapping fits this model and output allocation" }
        }
    }
}

/// Explicit upper levels use the model limit rather than switching back to
/// dynamic thinking (`-1`), which could spend less than the selected high level.
fn thinking_budget(model: &str, effort: crate::Effort) -> u32 {
    use crate::Effort::*;
    match effort {
        Low => 1_024,
        Medium => 8_192,
        High => 24_576,
        XHigh | Max if crate::effort::model_family(model, "gemini-2.5-pro") => 32_768,
        XHigh | Max => 24_576,
    }
}

#[derive(Deserialize)]
struct WireResponse {
    error: Option<Value>,
    #[serde(default, rename = "promptFeedback")]
    prompt_feedback: Option<Value>,
    #[serde(default)]
    candidates: Vec<Candidate>,
    #[serde(default, rename = "usageMetadata")]
    usage: Option<UsageMetadata>,
    #[serde(default, rename = "modelVersion")]
    model_version: Option<String>,
}

impl WireResponse {
    fn prompt_block(&self, usage: UsageMetadata) -> Option<LlmError> {
        let feedback = self.prompt_feedback.as_ref()?;
        let reason = feedback.get("blockReason")?.as_str()?.trim();
        if matches!(reason, "" | "BLOCK_REASON_UNSPECIFIED") {
            return None;
        }
        let mut reason = truncate(reason, 128);
        if let Some(detail) = feedback.get("blockReasonMessage").and_then(Value::as_str).map(str::trim)
            && !detail.is_empty()
        {
            reason.push_str(": ");
            reason.push_str(&truncate(detail, 1024));
        }
        Some(LlmError::PromptBlocked {
            provider: "google",
            reason,
            usage: usage.reported().then(|| usage.into()),
        })
    }
}

fn trailing_prompt_block(
    frames: &crate::Frames,
    mut usage: UsageMetadata,
    trace: &crate::RequestTrace,
) -> Option<LlmError> {
    let (_, payload) = crate::sse_event(frames.trailing_frame()?);
    let wire: WireResponse = serde_json::from_str(&payload).ok()?;
    if let Some(reported) = wire.usage {
        usage.update(reported);
    }
    let error = wire.prompt_block(usage)?;
    trace.observe_usage(usage.observed());
    Some(error)
}

#[derive(Deserialize)]
struct Candidate {
    #[serde(default)]
    content: Content,
    #[serde(default, rename = "finishReason")]
    finish_reason: Option<String>,
}

#[derive(Default, Deserialize)]
struct Content {
    #[serde(default)]
    parts: Vec<Value>,
}

#[derive(Deserialize)]
struct Part {
    #[serde(default)]
    text: Option<String>,
    /// Set on the parts that are the model's own reasoning.
    #[serde(default)]
    thought: bool,
    #[serde(default, rename = "functionCall")]
    function_call: Option<FunctionCall>,
}

#[derive(Deserialize)]
struct FunctionCall {
    name: String,
    #[serde(default)]
    args: Value,
    #[serde(default)]
    id: Option<String>,
}

enum Piece {
    Text(String),
    Thought(String),
    Call(ToolCall),
}

impl Part {
    fn project(part: &Value, index: usize) -> Result<Piece> {
        let part =
            Self::deserialize(part).map_err(|_| LlmError::Decode("invalid Gemini candidate part".into()))?;
        Ok(match (part.function_call, part.thought) {
            (Some(call), _) => Piece::Call(ToolCall {
                id: call.id.filter(|id| !id.is_empty()).unwrap_or_else(|| format!("{}-{index}", call.name)),
                name: call.name,
                arguments: call.args,
            }),
            (None, true) => Piece::Thought(part.text.unwrap_or_default()),
            (None, false) => Piece::Text(part.text.unwrap_or_default()),
        })
    }
}

fn has_call(part: &Value) -> bool {
    part.get("functionCall").is_some_and(|call| !call.is_null())
}

fn native_call_id(part: &Value) -> Option<&str> {
    part.pointer("/functionCall/id").and_then(Value::as_str).filter(|id| !id.is_empty())
}

fn retain_part(parts: &mut Vec<Value>, part: Value) {
    if let Some(fields) = part.as_object().filter(|fields| fields.len() == 1)
        && let Some(text) = fields.get("text").and_then(Value::as_str)
    {
        if text.is_empty() {
            return;
        }
        // Streaming can send many tiny text fragments. Signed parts and every
        // boundary adjacent to one retain their original JSON shape.
        if let Some(previous) =
            parts.last_mut().and_then(Value::as_object_mut).filter(|fields| fields.len() == 1)
            && let Some(Value::String(previous)) = previous.get_mut("text")
        {
            previous.push_str(text);
            return;
        }
    }
    parts.push(part);
}

fn replay_block(parts: Vec<Value>, scope: [u8; 32]) -> Option<Value> {
    if !parts.iter().any(|part| {
        part.get("thoughtSignature")
            .or_else(|| part.get("thought_signature"))
            .and_then(Value::as_str)
            .is_some_and(|signature| !signature.is_empty())
            || native_call_id(part).is_some()
    }) {
        return None;
    }
    let mut state = json!({"type":REPLAY, "scope":scope});
    state["parts"] = Value::Array(parts);
    Some(state)
}

fn is_google_replay(block: &Value) -> bool {
    block.get("type").and_then(Value::as_str) == Some(REPLAY)
}

/// A new user prompt closes the Gemini turn. A different provider can use
/// its canonical text and tool history without replaying the old signatures.
pub(crate) fn required_reasoning(messages: &[Message]) -> impl Iterator<Item = (&Message, &Value)> {
    let current_turn = messages.iter().rposition(|message| message.role == Role::User).unwrap_or(0);
    messages.iter().enumerate().flat_map(move |(at, message)| {
        message
            .reasoning
            .iter()
            .filter(move |block| at >= current_turn || !is_google_replay(block))
            .map(move |block| (message, block))
    })
}

fn replay_parts<'a>(message: &'a Message, scope: &[u8; 32]) -> Option<&'a Vec<Value>> {
    let [block] = message.reasoning.as_slice() else { return None };
    if message.role != Role::Assistant
        || !is_google_replay(block)
        || !crate::catalog::matches_scope(block.get("scope"), scope)
    {
        return None;
    }
    let parts = block.get("parts")?.as_array()?;
    let mut content = message.content.as_str();
    let mut index = 0;
    for part in parts {
        match Part::project(part, index).ok()? {
            Piece::Text(text) => content = content.strip_prefix(&text)?,
            Piece::Thought(_) => {}
            Piece::Call(call) => {
                let current = message.tool_calls.get(index)?;
                if call.id != current.id || call.name != current.name || call.arguments != current.arguments {
                    return None;
                }
                index += 1;
            }
        }
    }
    (content.is_empty() && index == message.tool_calls.len()).then_some(parts)
}

#[derive(Clone, Copy, Default, Deserialize)]
struct UsageMetadata {
    #[serde(default, rename = "promptTokenCount")]
    prompt_token_count: Option<u32>,
    #[serde(default, rename = "candidatesTokenCount")]
    candidates_token_count: Option<u32>,
    #[serde(default, rename = "thoughtsTokenCount")]
    thoughts_token_count: Option<u32>,
    #[serde(default, rename = "cachedContentTokenCount")]
    cached_content_token_count: Option<u32>,
}

impl UsageMetadata {
    fn update(&mut self, reported: Self) {
        // Streaming counters are cumulative and may arrive on separate frames.
        self.prompt_token_count = reported.prompt_token_count.or(self.prompt_token_count);
        self.candidates_token_count = reported.candidates_token_count.or(self.candidates_token_count);
        self.thoughts_token_count = reported.thoughts_token_count.or(self.thoughts_token_count);
        self.cached_content_token_count =
            reported.cached_content_token_count.or(self.cached_content_token_count);
    }

    fn output_tokens(&self) -> Option<u32> {
        match (self.candidates_token_count, self.thoughts_token_count) {
            (Some(candidate), Some(thought)) => Some(candidate.saturating_add(thought)),
            (candidate, thought) => candidate.or(thought),
        }
    }

    fn reported(&self) -> bool {
        self.prompt_token_count.is_some() && self.output_tokens().is_some()
    }

    fn observed(&self) -> crate::ObservedUsage {
        crate::ObservedUsage {
            input_tokens: self.prompt_token_count,
            output_tokens: self.output_tokens(),
            cache_read_tokens: self.cached_content_token_count,
            ..Default::default()
        }
    }
}

impl From<UsageMetadata> for Usage {
    fn from(m: UsageMetadata) -> Self {
        Usage {
            input_tokens: m.prompt_token_count.unwrap_or(0),
            output_tokens: m.output_tokens().unwrap_or(0),
            cache_read_tokens: m.cached_content_token_count.unwrap_or(0),
            cache_write_tokens: 0,
        }
    }
}

fn finish_tool_batch(contents: &mut Vec<Value>, results: &mut Vec<(usize, Value)>) {
    if results.is_empty() {
        return;
    }
    // Gemini can match by function name and position, so parallel results
    // follow the original call order even if the caller supplied them out of order.
    results.sort_by_key(|(index, _)| *index);
    let parts: Vec<_> = results.drain(..).map(|(_, response)| response).collect();
    contents.push(json!({"role":"user", "parts":parts}));
}

fn append_user_parts(contents: &mut Vec<Value>, parts: Vec<Value>) {
    if let Some(last) = contents.last_mut()
        && last["role"] == "user"
        && let Some(existing) = last["parts"].as_array_mut()
        && !existing.iter().any(|part| part.get("functionResponse").is_some())
    {
        existing.extend(parts);
    } else {
        contents.push(json!({"role":"user", "parts":parts}));
    }
}
