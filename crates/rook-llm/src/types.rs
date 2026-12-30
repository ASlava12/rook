use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Role {
    System,
    User,
    Assistant,
    Tool,
}

/// Validated inline image from a user or tool; never a URL for a provider to fetch.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Image {
    pub mime_type: String,
    pub data: String,
    pub width: u32,
    pub height: u32,
}

impl Image {
    /// A conservative local estimate; actual provider usage replaces it later.
    pub fn estimated_tokens(&self) -> usize {
        (self.width as usize)
            .div_ceil(32)
            .saturating_mul((self.height as usize).div_ceil(32))
            .saturating_mul(3)
            .max(1536)
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Message {
    pub role: Role,
    pub content: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub images: Vec<Image>,
    /// Present on assistant messages that requested tools.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tool_calls: Vec<ToolCall>,
    /// Present on tool messages, matching the call being answered.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_call_id: Option<String>,
    /// A cache breakpoint may be placed at the end of this message. Providers
    /// without prompt caching ignore it.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub cache: bool,
    /// The model's own reasoning, as the provider gave it back and expects it
    /// returned: whole blocks, never read or rebuilt here.
    ///
    /// Anthropic signs them, and refuses the next request of a turn whose tool
    /// call arrives without the thinking that led to it. Kept verbatim because
    /// a signature covers bytes: anything reconstructed is a different block,
    /// and a field a later version adds would be dropped by anything that
    /// parsed rather than carried.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub reasoning: Vec<serde_json::Value>,
}

/// Whitespace, controls and common invisible formatting marks alone
/// cannot serve as a final answer. Preserve them inside real text.
pub fn has_visible_text(text: &str) -> bool {
    text.chars().any(|ch| {
            !ch.is_whitespace() && !ch.is_control()
                && !matches!(ch, '\u{feff}' | '\u{200b}'..='\u{200f}' | '\u{2060}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
        })
}

impl Message {
    pub fn has_visible_text(&self) -> bool {
        has_visible_text(&self.content)
    }

    pub fn system(text: impl Into<String>) -> Self {
        Self::of(Role::System, text)
    }
    pub fn user(text: impl Into<String>) -> Self {
        Self::of(Role::User, text)
    }
    pub fn assistant(text: impl Into<String>) -> Self {
        Self::of(Role::Assistant, text)
    }
    pub fn tool_result(id: impl Into<String>, text: impl Into<String>) -> Self {
        Self { tool_call_id: Some(id.into()), ..Self::of(Role::Tool, text) }
    }

    fn of(role: Role, text: impl Into<String>) -> Self {
        Self {
            role,
            content: text.into(),
            images: Vec::new(),
            tool_calls: vec![],
            tool_call_id: None,
            cache: false,
            reasoning: Vec::new(),
        }
    }

    /// Mark this as the end of a stable prefix worth caching.
    pub fn cacheable(mut self) -> Self {
        self.cache = true;
        self
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ToolCall {
    pub id: String,
    pub name: String,
    /// JSON arguments as the model produced them.
    pub arguments: serde_json::Value,
}

/// A tool as advertised to the model.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ToolSpec {
    pub name: String,
    pub description: String,
    /// JSON Schema for the arguments.
    pub parameters: serde_json::Value,
}

impl ToolSpec {
    /// The lean form used when tool schemas are loaded lazily: the first
    /// sentence, and each argument's name and type without its prose.
    ///
    /// Full schemas for a few dozen tools cost thousands of tokens on every
    /// single request, and on local models a tool-heavy prompt is an order of
    /// magnitude slower to process than plain text. Most of that weight is
    /// guidance — how to phrase a pattern, what a limit does — which only
    /// matters once the model has decided to use the tool.
    ///
    /// The argument *shape* stays, because a tool advertised without one cannot
    /// be called: the model would have to guess the names. This is why a tool
    /// description must open with a sentence that stands on its own.
    pub fn stub(&self) -> Self {
        self.stub_with_constraints(&[])
    }

    /// Keep constraints that the tool author chose to put on every request.
    pub fn stub_with_constraints(&self, arguments: &[&str]) -> Self {
        let properties = self
            .parameters
            .get("properties")
            .and_then(|p| p.as_object())
            .map(|props| {
                props
                    .iter()
                    .map(|(name, schema)| {
                        let kind = schema.get("type").cloned().unwrap_or(serde_json::json!("string"));
                        let mut shape = serde_json::json!({ "type": kind });
                        let keep = arguments.contains(&name.as_str());
                        if keep
                            && let Some(choices) = schema.get("enum").and_then(serde_json::Value::as_array)
                            && choices.len() <= 8
                            && choices
                                .iter()
                                .all(|choice| choice.as_str().is_some_and(|label| label.len() <= 32))
                        {
                            shape["enum"] = serde_json::json!(choices);
                        }
                        if keep && shape["type"] == "array" {
                            if let Some(item_type) = schema.pointer("/items/type") {
                                shape["items"] = serde_json::json!({ "type": item_type });
                            }
                            if let Some(minimum) = schema.get("minItems").and_then(serde_json::Value::as_u64)
                            {
                                shape["minItems"] = serde_json::json!(minimum);
                            }
                        }
                        (name.clone(), shape)
                    })
                    .collect::<serde_json::Map<_, _>>()
            })
            .unwrap_or_default();

        let mut parameters = serde_json::json!({ "type": "object", "properties": properties });
        if let Some(required) = self.parameters.get("required") {
            parameters["required"] = required.clone();
        }
        Self {
            name: self.name.clone(),
            description: first_sentence(&self.description).to_string(),
            parameters,
        }
    }
}

/// Up to and including the first full stop that ends a sentence, meaning the
/// text after it does not continue in lower case and the word it closes is not
/// a dotted abbreviation. Both conditions are needed: `e.g. cargo` fails the
/// first, `v1.2. Then` the second, while `.gitignore. Output` and
/// ``a file. `old` `` are real boundaries. Cutting in the wrong place truncates
/// a stub, so the rule keeps too much rather than too little.
/// Sliced by byte at `match_indices(". ")`, which is where a character starts,
/// and `i + 2` is past two ASCII bytes from there. Said out loud because a
/// computed byte index into a `&str` is what took the daemon down mid-turn.
#[allow(clippy::string_slice)]
fn first_sentence(description: &str) -> &str {
    let ends_sentence = |i: &usize| {
        let word = description[..*i].rsplit(char::is_whitespace).next().unwrap_or("");
        let abbreviation = word.len() <= 4 && word.contains('.');
        !abbreviation && !description[i + 2..].starts_with(char::is_lowercase)
    };
    description
        .match_indices(". ")
        .find(|(i, _)| ends_sentence(i))
        .map(|(i, _)| &description[..=i])
        .unwrap_or(description)
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Usage {
    pub input_tokens: u32,
    pub output_tokens: u32,
    /// Read from the prompt cache instead of being processed again.
    #[serde(default)]
    pub cache_read_tokens: u32,
    #[serde(default)]
    pub cache_write_tokens: u32,
}

/// The physical candidate that opened this response, distinct from a selected
/// policy and from a model name reported by the remote server. No URL or key.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Dispatch {
    pub provider: String,
    pub model: String,
    /// Whether the provider's input count already includes cache read/write.
    pub input_includes_cache: bool,
}

impl Dispatch {
    /// Oversized legacy/custom identities stay unknown rather than being copied
    /// into a new metadata channel or truncated into a different model name.
    pub fn bounded(provider: &str, model: &str, input_includes_cache: bool) -> Option<Self> {
        if [provider, model]
            .into_iter()
            .any(|s| s.is_empty() || s.len() > 256 || s.chars().any(char::is_control))
        {
            return None;
        }
        Some(Self { provider: provider.into(), model: model.into(), input_includes_cache })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum StopReason {
    EndTurn,
    ToolUse,
    MaxTokens,
    Refusal,
    Other,
}

impl StopReason {
    /// An explicit generation limit or refusal cannot authorize a tool call.
    pub fn allows_tool_calls(self) -> bool {
        !matches!(self, Self::MaxTokens | Self::Refusal)
    }

    pub(crate) fn with_tool_calls(self, has_tools: bool) -> Self {
        if has_tools && self.allows_tool_calls() { Self::ToolUse } else { self }
    }

    /// One vocabulary for why a turn ended, reported by `session show`, by the
    /// delegation report and by `run --json`. The debug spelling reached all
    /// three as `EndTurn` beside a hand-written `end_turn`.
    pub fn as_str(self) -> &'static str {
        match self {
            StopReason::EndTurn => "end_turn",
            StopReason::ToolUse => "tool_use",
            StopReason::MaxTokens => "max_tokens",
            StopReason::Refusal => "refusal",
            StopReason::Other => "other",
        }
    }
}

/// How much thinking and overall token spend to allow.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Effort {
    Low,
    Medium,
    #[default]
    High,
    XHigh,
    Max,
}

/// Tool arguments as they arrive on the wire: a JSON string in two of the three
/// dialects.
///
/// Nothing here is fatal, because a model emitting invalid JSON is common — a
/// call cut off at the output limit produces it every time. But the three cases
/// are not the same, and collapsing them made the second read as the third: no
/// arguments is an empty object, and something that will not parse is `Null`, so
/// whoever dispatches can say which mistake was made instead of complaining
/// about the argument that is missing as a result.
pub fn parse_arguments(raw: &str) -> serde_json::Value {
    if raw.trim().is_empty() {
        return serde_json::json!({});
    }
    serde_json::from_str(raw).unwrap_or(serde_json::Value::Null)
}

impl Effort {
    pub const ALL: [Effort; 5] = [Effort::Low, Effort::Medium, Effort::High, Effort::XHigh, Effort::Max];

    pub fn as_str(self) -> &'static str {
        match self {
            Effort::Low => "low",
            Effort::Medium => "medium",
            Effort::High => "high",
            Effort::XHigh => "xhigh",
            Effort::Max => "max",
        }
    }

    pub fn parse(text: &str) -> Option<Self> {
        Some(match text.trim().to_lowercase().as_str() {
            "low" => Effort::Low,
            "medium" => Effort::Medium,
            "high" => Effort::High,
            "xhigh" => Effort::XHigh,
            "max" => Effort::Max,
            _ => return None,
        })
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Request {
    pub messages: Vec<Message>,
    #[serde(default)]
    pub tools: Vec<ToolSpec>,
    pub max_output_tokens: u32,
    /// Leave sampling to the server unless the caller explicitly overrides it.
    /// A forced zero can defeat model-specific defaults on local endpoints.
    #[serde(default)]
    pub temperature: Option<f32>,
    /// Providers that have no notion of effort ignore it.
    #[serde(default)]
    pub effort: Option<Effort>,
    /// How long the cached prefix should be kept, where the provider offers a
    /// choice. Ignored by the ones that do not.
    #[serde(default)]
    pub cache_ttl: CacheTtl,
    /// Route-local observations supplied by the host, never model output or a
    /// serialized request. Wire adapters use only facts for their dialect.
    #[serde(skip)]
    pub model_capabilities: crate::ModelCapabilities,
    /// Host-side window after discovery. Never accepted from replayed model data.
    #[serde(skip)]
    pub context_limit: Option<usize>,
    #[serde(skip)]
    pub trace: crate::RequestTrace,
}

/// How long a cached prompt prefix is kept.
///
/// The trade is which side of a pause you pay on. A write costs more for the
/// longer one and a hit costs a tenth either way, so an hour is the better deal
/// exactly when a conversation outlives five minutes — which a person thinking
/// does and a scripted `rook run` does not, since its one turn never reads the
/// cache it wrote.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum CacheTtl {
    #[default]
    #[serde(rename = "5m")]
    FiveMinutes,
    #[serde(rename = "1h")]
    OneHour,
}

impl CacheTtl {
    pub fn parse(text: &str) -> Option<Self> {
        Some(match text.trim().to_lowercase().as_str() {
            "5m" => CacheTtl::FiveMinutes,
            "1h" => CacheTtl::OneHour,
            _ => return None,
        })
    }
}

impl Request {
    /// Approximate input size for the first-token allowance. Tool definitions
    /// and calls count as JSON. Images use their estimated model cost.
    pub fn prompt_bytes(&self) -> usize {
        let history = self
            .messages
            .iter()
            .map(|message| {
                let images = message
                    .images
                    .iter()
                    .map(|image| image.estimated_tokens().saturating_mul(crate::BYTES_A_TOKEN_ROUGHLY))
                    .fold(0, usize::saturating_add);
                let calls = crate::json_bytes(&message.tool_calls, usize::MAX).unwrap_or_default();
                message
                    .content
                    .len()
                    .saturating_add(message.tool_call_id.as_ref().map_or(0, String::len))
                    .saturating_add(calls)
                    .saturating_add(images)
            })
            .fold(0, usize::saturating_add);
        history.saturating_add(crate::json_bytes(&self.tools, usize::MAX).unwrap_or_default())
    }

    pub fn new(messages: Vec<Message>) -> Self {
        Self {
            messages: joined_user_turns(messages),
            tools: Vec::new(),
            max_output_tokens: 4096,
            temperature: None,
            effort: None,
            cache_ttl: CacheTtl::default(),
            model_capabilities: Default::default(),
            context_limit: None,
            trace: Default::default(),
        }
    }
}

/// Fold consecutive user turns into one.
///
/// The agent produces them honestly: a compaction summary sits in front of the
/// first replayed message, and a loaded skill is announced beside the prompt
/// that caused it. Hosted APIs accept the pair, but a chat template on a
/// self-hosted server often does not — alternation is baked into the template
/// rather than checked at the edge, and this is aimed at local models. Two turns
/// with a blank line between them say the same thing to every one of them.
///
/// Tool results are left alone: the dialects have their own rules for those, and
/// merging a result into a prompt would lose the id it answers.
fn joined_user_turns(messages: Vec<Message>) -> Vec<Message> {
    let mut folded: Vec<Message> = Vec::with_capacity(messages.len());
    for message in messages {
        match folded.last_mut() {
            Some(last)
                if last.role == Role::User
                    && message.role == Role::User
                    && last.tool_call_id.is_none()
                    && message.tool_call_id.is_none() =>
            {
                last.content.push_str("\n\n");
                last.content.push_str(&message.content);
                last.images.extend(message.images);
                // The marker belongs to the end of what is cached, and the end
                // has just moved.
                last.cache = message.cache;
            }
            _ => folded.push(message),
        }
    }
    folded
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Response {
    pub message: Message,
    pub stop_reason: StopReason,
    pub usage: Usage,
    pub model: String,
}

/// Facts from a non-streaming generation, separate from the existing response
/// format. Absence of native usage or terminal metadata is never inferred from
/// nonzero counters or an adapter-synthesized stop reason.
#[derive(Clone, Debug)]
pub struct Completion {
    pub response: Response,
    pub dispatch: Option<crate::Dispatch>,
    pub usage_reported: bool,
    pub completion_confirmed: bool,
}

/// A model the provider says it can serve.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ModelInfo {
    #[serde(default)]
    pub capabilities: crate::ModelCapabilities,
    pub id: String,
    #[serde(default)]
    pub owned_by: Option<String>,
    /// Reported context length, where the endpoint gives one. Most do not.
    #[serde(default)]
    pub context_window: Option<usize>,
    /// Architectural maximum, distinct from a local instance's active window.
    #[serde(default)]
    pub max_context_window: Option<usize>,
    /// Advertised generation limit, independent of the context window.
    #[serde(
        default,
        deserialize_with = "crate::catalog::deserialize_output_limit",
        skip_serializing_if = "Option::is_none"
    )]
    pub max_output_tokens: Option<u32>,
    /// Whether the endpoint has it in memory, where it says.
    ///
    /// The difference between a model that answers in a second and one that
    /// answers in a minute, on a machine that holds one at a time — and the
    /// question `rook models` was most often being opened to answer without
    /// being able to.
    #[serde(default)]
    pub loaded: Option<bool>,
    /// How it is quantised, where the endpoint says: `Q4_K_M`.
    ///
    /// The difference between a model that fits on the card and one that runs
    /// from system memory at a tenth of the speed, which is not visible in a
    /// name and is the first thing to look at when a local model is slow.
    #[serde(default)]
    pub quantization: Option<String>,
}

impl ModelInfo {
    /// A ceiling on the initial assumption while llama.cpp has no slot to report.
    pub fn llama_cpp_initial_ceiling(&self, assumed: usize) -> Option<usize> {
        self.max_context_window
            .filter(|window| *window > 0 && self.owned_by.as_deref() == Some("llamacpp"))
            .map(|window| window.min(assumed))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn requests_distinguish_server_sampling_defaults_from_explicit_zero_and_older_numeric_values() {
        let request = Request::new(vec![Message::user("hi")]);
        let mut value = serde_json::to_value(request).unwrap();
        for temperature in [serde_json::Value::Null, serde_json::json!(0.0), serde_json::json!(0.6_f32)] {
            value["temperature"] = temperature.clone();
            let restored: Request = serde_json::from_value(value.clone()).unwrap();
            assert_eq!(serde_json::to_value(restored).unwrap()["temperature"], temperature);
        }
        value.as_object_mut().unwrap().remove("temperature");
        assert!(serde_json::from_value::<Request>(value).unwrap().temperature.is_none());
    }

    fn spec(description: &str) -> ToolSpec {
        ToolSpec {
            name: "t".into(),
            description: description.into(),
            parameters: serde_json::json!({
                "type": "object",
                "properties": {
                    "path": { "type": "string", "description": "absolute, and it must exist" },
                    "lines": { "type": "integer", "minimum": 1, "description": "how many" }
                },
                "required": ["path"]
            }),
        }
    }

    #[test]
    fn a_stub_keeps_the_first_sentence_and_drops_the_argument_guidance() {
        let s = spec("Read a text file. Pass an absolute path. Binary files are refused.").stub();
        assert_eq!(s.description, "Read a text file.");
        assert_eq!(
            s.parameters["properties"],
            serde_json::json!({ "path": { "type": "string" }, "lines": { "type": "integer" } }),
            "the prose goes, the shape stays"
        );
        assert_eq!(s.parameters["required"], serde_json::json!(["path"]));
    }

    #[test]
    fn a_stub_without_the_argument_names_could_not_be_called() {
        let s = spec("Read a text file.").stub();
        let properties = s.parameters["properties"].as_object().unwrap();
        assert!(properties.contains_key("path"), "the model would have to guess the name");
        assert!(
            properties["path"].as_object().unwrap().len() == 1,
            "and nothing but the type survives: {:?}",
            properties["path"]
        );
    }

    #[test]
    fn a_stub_keeps_short_choices_without_copying_large_enums() {
        let mut tool = spec("Choose a mode.");
        tool.parameters["properties"] = serde_json::json!({
            "mode": {"type":"string", "enum":["auto", "raw"]},
            "long": {"type":"string", "enum":["x".repeat(33)]},
            "many": {"type":"string", "enum":["a", "b", "c", "d", "e", "f", "g", "h", "i"]}
        });
        let stub = tool.stub_with_constraints(&["mode", "long", "many"]);
        let properties = &stub.parameters["properties"];
        assert_eq!(properties["mode"]["enum"], serde_json::json!(["auto", "raw"]));
        assert!(properties["long"].get("enum").is_none());
        assert!(properties["many"].get("enum").is_none());
    }

    #[test]
    fn a_one_sentence_description_survives_whole() {
        assert_eq!(spec("List a directory.").stub().description, "List a directory.");
        assert_eq!(spec("List a directory").stub().description, "List a directory");
    }

    #[test]
    fn an_abbreviation_does_not_cut_the_sentence_in_half() {
        let s = spec("Run a command, e.g. cargo test. Escapes are your own problem.").stub();
        assert_eq!(s.description, "Run a command, e.g. cargo test.");
        let s = spec("Pin v1.2. Then build.").stub();
        assert_eq!(s.description, "Pin v1.2. Then build.", "a version is not a sentence end either");
    }

    #[test]
    fn a_dotted_filename_and_a_code_span_are_still_sentence_boundaries() {
        let s = spec("List a directory, honouring .gitignore. Output is capped.").stub();
        assert_eq!(s.description, "List a directory, honouring .gitignore.");
        let s = spec("Replace an exact string. `old` must appear once.").stub();
        assert_eq!(s.description, "Replace an exact string.");
    }
}
