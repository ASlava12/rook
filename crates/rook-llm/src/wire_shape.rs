//! Counts from the serialized HTTP envelope. Text, images, and tool arguments
//! are borrowed during inspection and never retained as diagnostic data.
use serde::{Deserialize, Serialize, de::IgnoredAny};
use serde_json::value::RawValue;

use crate::{Api, Request, Role};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RequestShape {
    /// System entries with nonempty text.
    pub system: usize,
    /// User entries with text or images, excluding result-only entries.
    pub user: usize,
    pub assistant: usize,
    pub tool_calls: usize,
    pub tool_results: usize,
    pub tools: usize,
    pub max_output_tokens: Option<u32>,
}

impl RequestShape {
    pub(crate) fn canonical(request: &Request) -> Self {
        let mut shape = Self {
            tools: request.tools.len(),
            max_output_tokens: Some(request.max_output_tokens),
            ..Self::default()
        };
        for message in &request.messages {
            match message.role {
                Role::System if !message.content.is_empty() => shape.system += 1,
                Role::User if !message.content.is_empty() || !message.images.is_empty() => shape.user += 1,
                Role::Assistant => shape.assistant += 1,
                Role::Tool => shape.tool_results += 1,
                Role::System | Role::User => {}
            }
            shape.tool_calls += message.tool_calls.len();
        }
        shape
    }

    fn encoded(api: Api, envelope: Envelope<'_>) -> serde_json::Result<Self> {
        let mut shape = Self {
            tools: envelope.tools.len(),
            max_output_tokens: match api {
                Api::OpenAi => envelope.max_completion_tokens.or(envelope.max_tokens),
                Api::Responses => envelope.max_output_tokens,
                Api::Anthropic => envelope.max_tokens,
                Api::Google => envelope.generation_config.max_output_tokens,
            },
            ..Self::default()
        };
        let entries = match api {
            Api::OpenAi | Api::Anthropic => envelope.messages,
            Api::Responses => envelope.input,
            Api::Google => envelope.contents,
        };
        if api == Api::Anthropic {
            shape.system +=
                usize::from(has_text(envelope.system) || parts(envelope.system)?.iter().any(Part::has_text));
        }
        if api == Api::Google {
            shape.system += usize::from(envelope.system_instruction.parts.iter().any(Part::has_text));
            shape.tools = envelope.tools.iter().map(|tool| tool.function_declarations.len()).sum();
        }
        for mut entry in entries {
            if entry.content.is_some() {
                entry.parts = parts(entry.content)?;
            }
            match entry.role {
                Some("system" | "developer")
                    if has_text(entry.content) || entry.parts.iter().any(Part::has_text) =>
                {
                    shape.system += 1;
                }
                Some("user") if has_text(entry.content) || entry.parts.iter().any(Part::has_user_content) => {
                    shape.user += 1;
                }
                Some("assistant" | "model") => shape.assistant += 1,
                Some("tool") => shape.tool_results += 1,
                _ => {}
            }
            shape.tool_calls += entry.tool_calls.len() + usize::from(entry.kind == Some("function_call"));
            shape.tool_results += usize::from(entry.kind == Some("function_call_output"));
            for part in entry.parts {
                shape.tool_calls +=
                    usize::from(part.kind == Some("tool_use") || part.function_call.is_some());
                shape.tool_results +=
                    usize::from(part.kind == Some("tool_result") || part.function_response.is_some());
            }
        }
        Ok(shape)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct WireRequestFacts {
    pub api: Api,
    /// Serialized JSON request-body bytes, without transport headers or framing.
    pub body_bytes: usize,
    /// None when the envelope cannot be inspected.
    pub shape: Option<RequestShape>,
}

impl WireRequestFacts {
    pub(crate) fn inspect(api: Api, bytes: &[u8]) -> Self {
        Self {
            api,
            body_bytes: bytes.len(),
            shape: serde_json::from_slice(bytes)
                .and_then(|envelope| RequestShape::encoded(api, envelope))
                .ok(),
        }
    }
}

fn has_text(raw: Option<&RawValue>) -> bool {
    raw.is_some_and(|raw| raw.get().starts_with('"') && raw.get().len() > 2)
}

fn parts(raw: Option<&RawValue>) -> serde_json::Result<Vec<Part<'_>>> {
    match raw {
        Some(raw) if raw.get().starts_with('[') => serde_json::from_str(raw.get()),
        _ => Ok(Vec::new()),
    }
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct Envelope<'a> {
    #[serde(borrow)]
    messages: Vec<Entry<'a>>,
    #[serde(borrow)]
    input: Vec<Entry<'a>>,
    #[serde(borrow)]
    contents: Vec<Entry<'a>>,
    #[serde(borrow)]
    system: Option<&'a RawValue>,
    #[serde(rename = "systemInstruction", borrow)]
    system_instruction: Entry<'a>,
    tools: Vec<Tool>,
    max_tokens: Option<u32>,
    max_completion_tokens: Option<u32>,
    max_output_tokens: Option<u32>,
    #[serde(rename = "generationConfig")]
    generation_config: Generation,
}

#[derive(Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
struct Generation {
    max_output_tokens: Option<u32>,
}

#[derive(Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
struct Tool {
    function_declarations: Vec<IgnoredAny>,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct Entry<'a> {
    role: Option<&'a str>,
    #[serde(rename = "type")]
    kind: Option<&'a str>,
    #[serde(borrow)]
    content: Option<&'a RawValue>,
    #[serde(borrow)]
    parts: Vec<Part<'a>>,
    tool_calls: Vec<IgnoredAny>,
}

#[derive(Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
struct Part<'a> {
    #[serde(rename = "type")]
    kind: Option<&'a str>,
    #[serde(borrow)]
    text: Option<&'a RawValue>,
    inline_data: Option<IgnoredAny>,
    function_call: Option<IgnoredAny>,
    function_response: Option<IgnoredAny>,
}

impl Part<'_> {
    fn has_text(&self) -> bool {
        has_text(self.text)
    }

    fn has_user_content(&self) -> bool {
        self.has_text()
            || self.inline_data.is_some()
            || matches!(self.kind, Some("image" | "input_image" | "image_url"))
    }
}

impl Request {
    /// Final preflight after provider-specific escaping, tools and replay encoding.
    /// Reqwest JSON bodies are buffered Bytes. Cloning the builder shares that
    /// buffer and leaves the exact inspected request available for transmission.
    pub(crate) fn checked_body(
        &self,
        provider: &dyn crate::Provider,
        encode: impl Fn(&Self) -> crate::Result<reqwest::RequestBuilder>,
    ) -> crate::Result<reqwest::RequestBuilder> {
        use crate::LlmError;
        // A raw adapter's built-in guess is not an authoritative ceiling.
        // The agent passes its active budget, even for an estimated window.
        let limit = self.context_limit.into_iter().chain(provider.known_context_window()).min();
        // Encode the automatic limit before measuring it. Replacing a literal
        // zero afterwards could grow the JSON and exceed a tight window.
        if self.max_output_tokens == 0 {
            let mut automatic = self.clone();
            automatic.max_output_tokens = 16_384;
            automatic.context_limit = Some(limit.unwrap_or_else(|| provider.context_window()));
            return automatic.checked_body(provider, encode);
        }
        let Some(window) = limit else { return encode(self) };
        let (encoded, visual) =
            self.messages.iter().flat_map(|m| &m.images).fold((0usize, 0usize), |(bytes, tokens), image| {
                (bytes.saturating_add(image.data.len()), tokens.saturating_add(image.estimated_tokens()))
            });
        let measure = |builder: &reqwest::RequestBuilder| -> crate::Result<usize> {
            let built = builder
                .try_clone()
                .and_then(|b| b.build().ok())
                .ok_or_else(|| LlmError::Other("cannot inspect model request before sending".into()))?;
            let body = built
                .body()
                .and_then(reqwest::Body::as_bytes)
                .ok_or_else(|| LlmError::Other("model request has no buffered JSON body".into()))?;
            Ok(body
                .len()
                .saturating_sub(encoded)
                .div_ceil(crate::BYTES_A_TOKEN_ROUGHLY)
                .saturating_add(visual))
        };
        let builder = encode(self)?;
        let used = measure(&builder)?;
        let room = window.saturating_sub(used);
        if room == 0 {
            return Err(LlmError::ContextOverflow { used, window });
        }
        if self.max_output_tokens as usize <= room {
            return Ok(builder);
        }
        drop(builder);
        // Re-run the encoder so derived fields (notably Gemini thinkingBudget)
        // follow the smaller ceiling. Never edit user JSON or discard history.
        let mut adjusted = self.clone();
        adjusted.max_output_tokens = room as u32;
        if self.effort.is_some()
            && let Some(control) = &self.model_capabilities.reasoning_override
            && control.control == Some(crate::reasoning::Control::GoogleBudget)
            && control
                .budget_min
                .unwrap_or(512)
                .saturating_add(crate::reasoning::GOOGLE_VISIBLE_OUTPUT_RESERVE)
                > adjusted.max_output_tokens
        {
            return Err(LlmError::Other(
                "serialized request leaves too little room for the configured thinking budget".into(),
            ));
        }
        let builder = encode(&adjusted)?;
        let used = measure(&builder)?.saturating_add(adjusted.max_output_tokens as usize);
        if used > window {
            return Err(LlmError::ContextOverflow { used, window });
        }
        Ok(builder)
    }
}
