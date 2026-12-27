//! Model providers.
//!
//! One trait, and one HTTP implementation that speaks the OpenAI chat-completions
//! dialect. That dialect is what Ollama, LM Studio, llama.cpp's server, vLLM,
//! OpenRouter, Together and OpenAI itself all accept, so a single implementation
//! covers local and hosted models alike. Providers with their own wire format
//! (Anthropic's Messages API, Google's generateContent) get their own impls of
//! the same trait.
//!
//! Everything here is provider-agnostic on purpose: the agent loop must never
//! contain a branch on which vendor is answering.

#![warn(clippy::string_slice)]

pub mod attempt;
pub use attempt::{Attempt, AttemptFacts, AttemptObserver, AttemptStatus, RetryWait};
mod trace;
pub use trace::{ObservedUsage, RequestTrace, TraceContext, valid_request_id};
mod wire_shape;
pub use wire_shape::{RequestShape, WireRequestFacts};
//
// Indexing a `&str` by a computed byte panics when the byte is inside a
// character, and under `panic = "abort"` that is the whole process. One did:
// `start byte index 8185 is not a char boundary; it is inside 'т'` ended a
// daemon and the half-hour turn it was holding. CLAUDE.md had the rule and
// nothing asked the compiler, which knows the types and can tell a `String`
// from a `Vec` where a guard reading the text never could.
//
// On here rather than for the whole workspace, because the workspace slices its
// own ASCII in eighty places and a warning allowed eighty times is decoration.
// This is where the text comes from outside — a model, a server, the web — and
// so where the characters wider than a byte actually arrive. A slice here
// either uses an index the code just found, and says so, or it is a crash
// waiting for somebody who does not write in English.

/// English prose and code both sit near this, and being out by half costs a
/// wait rather than a failure. Said once because four places estimate the same
/// thing from the same bytes, and a wait that allows for a prompt of one size
/// must not report having allowed for another.
pub(crate) const BYTES_A_TOKEN_ROUGHLY: usize = 4;

/// How long to wait for the first token of a reply, given how much was sent.
///
/// The first generation event needs extra time. A model reads the whole prompt
/// before it can generate, and the work scales with the size of the prompt.
/// A local model filling a two-hundred-thousand-token context is silent for
/// minutes by design — measured at about 290 tokens a second on the machine
/// this was written against — so ninety seconds of patience gave up on work
/// that would have finished, threw away the turn that had done it, and read
/// from outside as a hang.
///
/// The asymmetry decides the number. Giving up early destroys everything the
/// turn has done; waiting too long costs a wait that the window names to the
/// second and `^c` ends. So the floor is pessimistic — a third of what was
/// measured — and every step pays it, since a turn re-reads its whole context
/// after each tool call unless the provider cached it.
pub fn first_token_patience(idle: std::time::Duration, prompt_bytes: usize) -> std::time::Duration {
    /// Tokens a second, well under anything measured, because the cost of being
    /// wrong is not symmetric.
    const SLOWEST_PREFILL: u64 = 100;
    let tokens = (prompt_bytes / BYTES_A_TOKEN_ROUGHLY) as u64;
    idle.saturating_add(std::time::Duration::from_secs(tokens / SLOWEST_PREFILL))
}

/// The floor under the wait for a first byte.
///
/// Connecting, the request going out and a header coming back all happen inside
/// that wait, and none of them is the model being silent — which is the thing
/// the configured patience is about. A floor rather than a number of its own:
/// it can only lengthen a wait somebody set short, never shorten one they set
/// long, and the smallest patience anyone writes down is about a reply that
/// stops halfway.
const ENOUGH_TO_CONNECT: std::time::Duration = std::time::Duration::from_secs(5);

/// Wait for an endpoint to begin answering, and no longer.
///
/// The one part of a request nothing else can bound. Connecting has its own
/// timeout, and a stream that has begun is held to `stream_idle_timeout` as the
/// model generates. A server that takes the connection and then says nothing
/// has no clock of its own, and a half-open tunnel is exactly that shape: the
/// listener is still there, the far end is not. A total deadline on the client
/// used to cover this, at the price of also being a deadline on the answer;
/// this covers it without pricing the answer at all.
///
/// The patience is the one somebody configured, plus what reading this prompt
/// should take — so a cold model reading a full window is waited for, and the
/// error says the size of the context was already allowed for.
///
/// Never less than [`ENOUGH_TO_CONNECT`], because the connection being made is
/// in here too and is not the model being silent. A loaded FreeBSD runner took
/// longer than a hundred and fifty milliseconds to accept a connection on
/// loopback and write a header, and a test that had nothing to do with any of
/// that failed as if the model had gone silent.
pub(crate) async fn once_it_answers(
    patience: std::time::Duration,
    prompt_bytes: usize,
    sending: impl std::future::Future<Output = Result<reqwest::Response>>,
) -> Result<reqwest::Response> {
    let patience = patience.max(ENOUGH_TO_CONNECT);
    match tokio::time::timeout(patience, sending).await {
        Ok(answer) => answer,
        Err(_) => Err(LlmError::NeverAnswered {
            secs: patience.as_secs(),
            // Roughly, and said as such — it is here to rule the context out as
            // the explanation, not to be a number anybody bills from.
            tokens: prompt_bytes / BYTES_A_TOKEN_ROUGHLY,
        }),
    }
}

/// Server-sent event frames, reassembled from transport chunks.
///
/// One of these rather than four. Each provider had its own copy of the same
/// dozen lines, so each carried the same two bugs, and fixing one would have
/// left the other two to be found the same way this one was: a daemon gone,
/// half an hour of work with it, and a session that "stopped working".
#[derive(Default)]
pub struct Frames {
    /// Whole characters, waiting for their frame to end.
    text: String,
    /// The tail of a chunk that is not yet a whole character.
    partial: Vec<u8>,
    /// How far into `text` the search for a separator has already looked.
    scanned: usize,
    /// CR terminates a line immediately; swallow a following LF even when it
    /// arrives in the next transport chunk.
    after_cr: bool,
}

fn append_sse_text(target: &mut String, after_cr: &mut bool, text: &str) {
    for segment in text.split_inclusive('\r') {
        let segment = if *after_cr { segment.strip_prefix('\n').unwrap_or(segment) } else { segment };
        *after_cr = segment.ends_with('\r');
        if let Some(line) = segment.strip_suffix('\r') {
            target.push_str(line);
            target.push('\n');
        } else {
            target.push_str(segment);
        }
    }
}

impl Frames {
    pub fn new() -> Self {
        Self::default()
    }

    /// Takes one transport chunk.
    ///
    /// A character can straddle two chunks, and decoding each chunk on its own
    /// with `from_utf8_lossy` turned the two halves into two replacement
    /// characters — so a model streaming Russian lost a letter wherever the
    /// network happened to cut. Bytes are held until they are a whole
    /// character; at most three ever are, since a UTF-8 sequence is at most
    /// four long.
    pub fn feed(&mut self, chunk: &[u8]) {
        self.partial.extend_from_slice(chunk);
        // Until the end, not once: a chunk can hold a bad byte and then a
        // kilobyte of perfectly good text, and stopping at the bad byte left
        // the rest of it sitting in `partial` where nothing would ever read it.
        // Each turn of this either finishes or drops at least one byte.
        loop {
            let e = match std::str::from_utf8(&self.partial) {
                Ok(all) => {
                    append_sse_text(&mut self.text, &mut self.after_cr, all);
                    self.partial.clear();
                    return;
                }
                Err(e) => e,
            };
            let whole = e.valid_up_to();
            append_sse_text(
                &mut self.text,
                &mut self.after_cr,
                &String::from_utf8_lossy(&self.partial[..whole]),
            );
            match e.error_len() {
                // A truncated character: the next chunk finishes it.
                None => {
                    self.partial.drain(..whole);
                    return;
                }
                // Not UTF-8 at all. Held, it would stall the stream forever
                // waiting for a byte that cannot make it valid.
                Some(bad) => {
                    self.after_cr = false;
                    self.text.push(char::REPLACEMENT_CHARACTER);
                    self.partial.drain(..whole + bad);
                }
            }
        }
    }

    /// How much is being held, for the caller's frame cap.
    pub fn held(&self) -> usize {
        self.text.len()
    }

    /// The frames that are now complete, in order.
    ///
    /// The separator is searched for in bytes, because that is what it is. As
    /// text it panicked: the search resumes one byte back from the end of the
    /// last chunk, to catch a `\n\n` split across two of them, and one byte back
    /// from a Cyrillic letter is inside it — `start byte index 8185 is not a
    /// char boundary`. Release builds abort on a panic, so that took the whole
    /// daemon and the turn it was running.
    pub fn ready(&mut self) -> Vec<String> {
        let mut done = Vec::new();
        while let Some(offset) =
            self.text.as_bytes()[self.scanned..].windows(2).position(|pair| pair == b"\n\n")
        {
            let end = self.scanned + offset;
            self.scanned = 0;
            done.push(self.text.drain(..end + 2).collect());
        }
        self.scanned = self.text.len().saturating_sub(1);
        done
    }

    /// The decoded text left after the last complete frame.
    pub(crate) fn trailing_frame(&self) -> Option<&str> {
        self.partial.is_empty().then_some(self.text.as_str())
    }

    /// Some gateways return an ordinary JSON error or close before the final
    /// SSE separator. Recover errors at EOF without yielding partial JSON.
    pub(crate) fn trailing_error(&self) -> Option<LlmError> {
        let body = self.text.trim_start();
        let value: serde_json::Value = if body.starts_with('{') {
            serde_json::from_str(body).ok()?
        } else {
            let (event, data) = sse_event(&self.text);
            if event == "error" {
                return Some(provider_error_payload(&data));
            }
            if !data.trim_start().starts_with('{') {
                return None;
            }
            serde_json::from_str(&data).ok()?
        };
        (value.get("error").is_some_and(|error| !error.is_null())
            || value.get("type").and_then(serde_json::Value::as_str) == Some("error"))
        .then(|| provider_error(&value))
    }

    /// An interrupted read can still leave a complete structured error.
    pub(crate) fn structured_trailing_error(&self) -> Option<LlmError> {
        let (event, data) = sse_event(self.trailing_frame()?);
        if event != "error" {
            return self.trailing_error();
        }
        let value: serde_json::Value = serde_json::from_str(&data).ok()?;
        value.is_object().then(|| provider_error(&value))
    }
}

/// Interpret SSE fields after reassembly. The last event name wins and data
/// fields form a single payload, including when a JSON error spans lines.
pub(crate) fn sse_event(frame: &str) -> (&str, std::borrow::Cow<'_, str>) {
    use std::borrow::Cow;
    let mut name = "";
    let mut data = None;
    for (field, value) in frame.lines().map(|line| line.split_once(':').unwrap_or((line, ""))) {
        let value = value.strip_prefix(' ').unwrap_or(value);
        match field {
            "event" => name = value,
            "data" => match &mut data {
                None => data = Some(Cow::Borrowed(value)),
                Some(data) => {
                    data.to_mut().push('\n');
                    data.to_mut().push_str(value);
                }
            },
            _ => {}
        }
    }
    (name, data.unwrap_or_default())
}

pub(crate) fn provider_error_payload(data: &str) -> LlmError {
    match serde_json::from_str(data) {
        Ok(value) => provider_error(&value),
        Err(_) => provider_error(&serde_json::Value::String(data.trim().into())),
    }
}

/// Error payloads in otherwise successful HTTP responses use provider codes
/// instead of HTTP status. Map known codes to the usual retry/overflow path.
pub(crate) fn provider_error(value: &serde_json::Value) -> LlmError {
    use serde_json::Value;
    let error = value.get("error").filter(|v| !v.is_null()).unwrap_or(value);
    let status_number = |value: &Value| {
        value.as_u64().or_else(|| value.as_str()?.parse().ok()).filter(|n| (400..=599).contains(n))
    };
    let status = ["status", "status_code", "code"]
        .into_iter()
        .find_map(|key| error.get(key).and_then(status_number))
        .or_else(|| {
            ["status", "status_code"].into_iter().find_map(|key| value.get(key).and_then(status_number))
        })
        .map_or_else(
            || {
                ["code", "type", "status"]
                    .into_iter()
                    .filter_map(|key| error.get(key).and_then(Value::as_str))
                    .find_map(|code| match code {
                        "rate_limit_exceeded" | "rate_limit_error" | "slow_down" | "RESOURCE_EXHAUSTED" => {
                            Some(429)
                        }
                        "overloaded_error" => Some(529),
                        "server_error" | "server_is_overloaded" | "api_error" | "UNAVAILABLE" => Some(503),
                        _ => None,
                    })
                    .unwrap_or_else(|| {
                        let message = error.as_str().or_else(|| error.get("message").and_then(Value::as_str));
                        if message.is_some_and(|text| {
                            text.to_ascii_lowercase().contains("upstream sse stream failed")
                        }) {
                            502
                        } else {
                            400
                        }
                    })
            },
            |number| number as u16,
        );
    let retry_after = error.get("headers").and_then(Value::as_object).and_then(|headers| {
        let mut matching = headers.iter().filter(|(name, _)| name.eq_ignore_ascii_case("retry-after"));
        let (_, value) = matching.next()?;
        let said = value.as_str()?;
        if matching.next().is_some() || said.len() > 32 {
            return None;
        }
        let header = reqwest::header::HeaderValue::from_str(said).ok()?;
        let mut headers = reqwest::header::HeaderMap::new();
        headers.insert(reqwest::header::RETRY_AFTER, header);
        crate::retry_after(&headers)
    });
    let serialized;
    let body = if let Some(text) = value.as_str() {
        if text.is_empty() { "provider sent an empty error event" } else { text }
    } else {
        serialized = value.to_string();
        &serialized
    };
    LlmError::Status { status, retry_after, body: truncate(body, 2000) }
}

pub mod anthropic;
mod failover;
pub use failover::{Prefer, answering_again, not_answering};
pub mod google;
mod limit;
pub mod openai;
pub mod prompted;
pub mod proxy;
pub use proxy::Proxy;
pub mod catalog;
pub use catalog::{CatalogLimits, LocalContext, MetadataApi, ModelCapabilities};

pub mod effort;
pub mod images;
pub use effort::{EffortReport, EffortUse};

pub mod reasoning;
pub mod retry;
pub mod stream;
pub mod types;

pub use stream::{Assembler, Delta, ResponseStream};
pub use types::*;

use async_trait::async_trait;

#[derive(Debug, thiserror::Error)]
pub enum LlmError {
    #[error("cannot reach {endpoint}: {detail}\n{}", advice(.endpoint, .detail))]
    Unreachable { endpoint: String, detail: String },
    #[error("provider returned {status}: {body}{}", what_to_try(*.status, .body))]
    Status {
        status: u16,
        body: String,
        /// What the provider said about when to come back, if it said. A rate
        /// limiter that answers `Retry-After: 30` has given the only number
        /// worth waiting: guessing a shorter one spends the tries and ends the
        /// turn on a refusal the server had already told us how to avoid.
        #[allow(dead_code)]
        retry_after: Option<std::time::Duration>,
    },
    #[error("could not parse the provider's response: {0}")]
    Decode(String),
    /// An explicit generation failure, rather than malformed transport JSON.
    /// Reported counters still belong to the failed physical attempt.
    #[error("{provider} returned an incomplete response: {reason}")]
    IncompleteResponse { provider: &'static str, reason: &'static str, retryable: bool, usage: Option<Usage> },
    #[error("{provider} blocked the prompt: {reason}")]
    PromptBlocked { provider: &'static str, reason: String, usage: Option<Usage> },
    #[error(
        "this turn needs about {used} tokens and the model's window holds {window}.\n\
         Compacting cannot help when a single message is the problem — put the text in a file \
         and ask for it to be read, which is paged, or point `[agent] model` at a model with a \
         larger window."
    )]
    ContextOverflow { used: usize, window: usize },
    #[error(
        "no provider called {name:?}. `[agent] model` is `provider/model`, and provider is one of: {}",
        PROVIDERS.join(", ")
    )]
    UnknownProvider { name: String },
    #[error("the stream ended after {secs}s without further model progress")]
    Stalled { secs: u64 },
    /// Told apart from `Stalled` because they are different questions. A stream
    /// that broke halfway is a broken stream; one that never began may be a
    /// model still reading, and the wait for it already allows for that — so
    /// the size of the context is the one explanation this rules out, and
    /// saying so is what stops the next hour going into it. A turn spent two
    /// more attempts and twenty minutes proving an environment was fine, on a
    /// message that did not say which of the two had happened.
    #[error(
        "the model made no generation progress in {secs}s. The wait included time to read about \
         {tokens} prompt tokens"
    )]
    NeverAnswered { secs: u64, tokens: usize },
    #[error("no model {model:?} on the server at {endpoint} — {}\n{error}", offers(available))]
    NoSuchModel {
        model: String,
        endpoint: String,
        available: Vec<String>,
        #[source]
        error: Box<LlmError>,
    },
    #[error("Request failed on {endpoint}\n{error}\nEarlier failed or skipped endpoints\n  {earlier}")]
    Failover {
        endpoint: String,
        #[source]
        error: Box<LlmError>,
        earlier: String,
    },
    #[error("{error}\nEarlier failed attempts\n  {earlier}")]
    RetryFailed {
        #[source]
        error: Box<LlmError>,
        earlier: String,
    },
    #[error("{0}")]
    Other(String),
}

impl LlmError {
    /// The error that ended the request, for status-based recovery.
    pub fn terminal_cause(&self) -> &Self {
        match self {
            Self::Failover { error, .. }
            | Self::RetryFailed { error, .. }
            | Self::NoSuchModel { error, .. } => error.terminal_cause(),
            other => other,
        }
    }
}

/// How long the provider asked us to wait, as delay-seconds or an HTTP date.
/// Invalid or excessively distant values do not override ordinary backoff.
pub fn retry_after(headers: &reqwest::header::HeaderMap) -> Option<std::time::Duration> {
    retry_after_at(headers, std::time::SystemTime::now())
}

fn retry_after_at(
    headers: &reqwest::header::HeaderMap,
    now: std::time::SystemTime,
) -> Option<std::time::Duration> {
    let said = headers.get(reqwest::header::RETRY_AFTER)?.to_str().ok()?.trim();
    let wait = if said.bytes().all(|byte| byte.is_ascii_digit()) {
        std::time::Duration::from_secs(said.parse().ok()?)
    } else {
        httpdate::parse_http_date(said).ok()?.duration_since(now).unwrap_or_default()
    };
    // A provider that says to come back tomorrow is a provider to give up on
    // rather than to sleep through: a turn nobody is watching is still a turn
    // somebody is paying for.
    (wait <= std::time::Duration::from_secs(MOST_PATIENCE_SECS)).then_some(wait)
}

/// Beyond this, the answer is not "later" in any useful sense.
const MOST_PATIENCE_SECS: u64 = 120;

/// What a person can do about a request this endpoint will not take.
///
/// A 400 is usually the agent's request being wrong, and one shape of wrong is a
/// field the agent added rather than the user: the tool definitions, which some
/// OpenAI-compatible servers refuse outright. Dropping them here would leave an
/// agent that cannot act and does not say why, so the setting that puts them in
/// the prompt instead is named and the choice is left where it belongs.
///
/// The other shape is not the request at all. A local runtime loads a model when
/// it is first asked for one, and a model it cannot load is refused with the same
/// 400 as a malformed request — `Failed to load model "…". Error: Failed to load
/// model.` was the whole of it, printed as provider JSON, with nothing to say
/// whether the name, the machine or the file was at fault. It was the file: a
/// 9B refused to load on a machine that had just loaded a 27B, and the reason
/// was in the server's log and nowhere else.
/// Whether the endpoint said it could not load the model.
///
/// One place because two things read it. A person is told the fault is on the
/// server's side rather than in their configuration; and the failover is told
/// that this endpoint cannot serve this request, which is what it is — a model
/// that will not load is not a request that is wrong, and reading it as one
/// left a turn dead at an endpoint while the next in the list was answering.
pub(crate) fn could_not_load(body: &str) -> bool {
    body.to_ascii_lowercase().contains("failed to load")
}

fn what_to_try(status: u16, body: &str) -> &'static str {
    let said = body.to_ascii_lowercase();
    // Checked before the request is blamed, and at any status: LM Studio says
    // this with a 400 and llama.cpp's server with a 500, and it means the same
    // either way.
    if could_not_load(body) {
        return "\nThe server lists this model but could not load it, so the fault is on that side \
                rather than in `[agent] model`: the reason is in the server's own log and not in \
                this reply. A quantisation its build has no kernels for and a download that did \
                not finish are the usual two.";
    }
    let about_tools = ["tool", "function"].iter().any(|word| said.contains(word));
    match status == 400 && about_tools {
        true => {
            "\nThis endpoint may not take tool definitions. `[agent] native_tools = false` \
                 describes them in the prompt and reads the model's answer back instead."
        }
        false => "",
    }
}

/// The answer to "which model, then" is on the same server that just refused, so
/// it is fetched and named rather than left for the user to go and look up.
fn offers(available: &[String]) -> String {
    match available {
        [] => "it has none. Pull one, or point `[agent] model` somewhere else.".into(),
        have => format!("it has {}. Set `[agent] model` to one of them, or pull it.", have.join(", ")),
    }
}

impl LlmError {
    pub fn unreachable(endpoint: &str, source: impl std::error::Error) -> Self {
        Self::Unreachable { endpoint: origin(endpoint), detail: root_cause(&source) }
    }
}

/// What to try, which depends on where the endpoint is *and* on what happened.
///
/// It depended only on the address once, and told the smoke job twice in one
/// run that nothing was listening on a server that was answering every other
/// request — it was busy with a long generation and the connection timed out.
/// Refused, timed out and a name that does not resolve are three different
/// fixes, which is why `root_cause` digs the reason out of the chain; throwing
/// it away here and guessing from the address is how the guess came to
/// contradict the line above it.
fn advice(endpoint: &str, detail: &str) -> String {
    // The whole 127/8 range, not just the usual address: a local server moved
    // off 127.0.0.1 is exactly the case where the wrong advice costs most.
    let local = ["://127.", "localhost", "[::1]", "://0.0.0.0"].iter().any(|h| endpoint.contains(h));
    let said = detail.to_ascii_lowercase();
    if said.contains("connection reset")
        || said.contains("forcibly closed by the remote host")
        || said.contains("end of file before message length reached")
    {
        return "The connection closed before the request finished. Check the server or gateway log for that request."
            .to_string();
    }
    if said.contains("timed out") || said.contains("timeout") {
        return match local {
            // Something answered the address or the connection would have been
            // refused, so "start the server" is the opposite of the fix.
            true => "It is listening but did not answer in time — usually a model still \
                     loading, or a server working on another request. Give it a moment, or \
                     point `[agent] model` at something smaller."
                .to_string(),
            false => "It did not answer in time. Check the network — a provider that is \
                      overloaded looks the same from here."
                .to_string(),
        };
    }
    if ["dns", "failed to lookup", "name or service not known", "nodename nor servname"]
        .iter()
        .any(|d| said.contains(d))
    {
        return "That host does not resolve. Check the spelling of the endpoint, and DNS.".to_string();
    }
    // "No route to host" to a machine on this network is usually not a route.
    //
    // macOS hands out access to the local network per application, and refuses
    // an application that has not been allowed it with `EHOSTUNREACH` — the
    // same error as a missing route, immediately, with no packet sent and
    // nothing written to any log. It cost an evening: two servers on the same
    // subnet, a route to each, arp resolved, `curl` reaching both — `curl` is
    // Apple's own binary and is not subject to it — and a `rookd` that had
    // never reached either, answering in nought milliseconds. Restarting it did
    // not help, because the answer does not depend on the process. Every
    // message pointed at the network, and the network was fine.
    if cfg!(target_os = "macos") && said.contains("no route to host") && !local && beside_us(endpoint) {
        return "That address is on this network, so a missing route is the unlikely half of \
                this. macOS allows an application into the local network one at a time, and \
                refuses the rest with exactly this error — no packet, no log entry. Allow the \
                terminal you run this from, and `rookd`, under System Settings → Privacy & \
                Security → Local Network. `curl` reaching the same address proves nothing: it \
                is Apple's own binary and is not subject to it."
            .to_string();
    }
    match local {
        true => "Nothing is listening there. Start the server, or point `[agent] model` at one \
                 that is running — `rook models` lists what an endpoint offers."
            .to_string(),
        false => "Check the network, and that the provider's API key is set.".to_string(),
    }
}

/// The first of `names` that is set to something. Empty counts as unset: an
/// exported-but-blank variable is the usual way this goes wrong, and a 401 does
/// not say which.
fn required_key(names: &[&str]) -> Result<String> {
    names.iter().find_map(|name| std::env::var(name).ok().filter(|k| !k.trim().is_empty())).ok_or_else(|| {
        let (first, rest) = names.split_first().unwrap_or((&"", &[]));
        let alternatives = match rest {
            [] => String::new(),
            more => format!(" (or {})", more.join(", ")),
        };
        LlmError::Other(format!(
            "{first}{alternatives} is not set. Export it, or set `[agent] model` to a \
                 local provider such as `ollama/…`."
        ))
    })
}

/// What one reply may amount to, streamed or assembled in one piece.
///
/// A frame cap bounds a single SSE event and says nothing about how many of
/// them arrive; a provider that answers without stopping is held only by the
/// request timeout, which bounds the time and not the memory. Generous enough
/// that no real reply meets it — the largest context window in service is
/// smaller than this — so reaching it means the provider is broken.
pub(crate) const MOST_REPLY_BYTES: usize = 32 << 20;

/// Measure compact JSON without allocating a second copy of the value.
pub(crate) fn json_bytes(value: &impl serde::Serialize, limit: usize) -> Result<usize> {
    struct Count {
        bytes: usize,
        limit: usize,
    }

    impl std::io::Write for Count {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            self.bytes = self.bytes.saturating_add(bytes.len());
            if self.bytes > self.limit {
                return Err(std::io::Error::other("JSON value exceeds the byte limit"));
            }
            Ok(bytes.len())
        }

        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    let mut count = Count { bytes: 0, limit };
    serde_json::to_writer(&mut count, value).map_err(|error| LlmError::Decode(error.to_string()))?;
    Ok(count.bytes)
}

/// How much of a failing endpoint's body is worth repeating back.
const MOST_QUOTED_BYTES: usize = 2000;

pub mod meter;

tokio::task_local! {
    static RESPONSE_BYTES: std::sync::Arc<std::sync::atomic::AtomicU64>;
}

/// Count received HTTP body bytes in this future, including provider retries.
pub async fn with_response_meter<F: std::future::Future>(
    counter: std::sync::Arc<std::sync::atomic::AtomicU64>,
    operation: F,
) -> F::Output {
    RESPONSE_BYTES.scope(counter, operation).await
}

fn received(bytes: usize) {
    let _ =
        RESPONSE_BYTES.try_with(|count| count.fetch_add(bytes as u64, std::sync::atomic::Ordering::Relaxed));
    if bytes != 0 {
        meter::phase("body", bytes);
    }
}

/// The whole body, refused as it arrives rather than measured once it is here.
///
/// `base_url` is configuration and the body is whatever is on the other end of
/// it, so "read it all and then look at the length" is a cap that has already
/// been paid by the time it is checked.
pub(crate) async fn whole_text(
    mut response: reqwest::Response,
    url: &str,
    patience: std::time::Duration,
) -> Result<String> {
    let mut body = Vec::new();
    loop {
        // Bounded by silence, because nothing else bounds it any more: the
        // body of a reply that is not streamed arrives after the model has
        // finished, so a pause in it is a connection that has stopped rather
        // than a model still thinking, and there is no total deadline on the
        // client to end it.
        match tokio::time::timeout(patience, response.chunk()).await {
            Err(_) => return Err(LlmError::Stalled { secs: patience.as_secs() }),
            Ok(Ok(None)) => {
                meter::phase("complete", 0);
                return Ok(String::from_utf8_lossy(&body).into_owned());
            }
            Ok(Ok(Some(chunk))) => {
                received(chunk.len());
                body.extend_from_slice(&chunk);
                if body.len() > MOST_REPLY_BYTES {
                    return Err(LlmError::Decode(format!(
                        "{url} sent more than the {MOST_REPLY_BYTES} bytes one reply may be, and \
                         was still sending"
                    )));
                }
            }
            Ok(Err(e)) => {
                meter::failed(&e);
                return Err(LlmError::unreachable(url, e));
            }
        }
    }
}

/// As much of a failed request's body as goes in the message, and no more: an
/// endpoint that answers a 500 with a megabyte of HTML should not cost a
/// megabyte to say so.
pub(crate) async fn quoted_text(mut response: reqwest::Response, patience: std::time::Duration) -> String {
    let mut body = Vec::new();
    while body.len() <= MOST_QUOTED_BYTES {
        // Whatever arrives promptly. This is already an error being quoted
        // back, and a refusal whose body stops halfway is still a refusal —
        // waiting on it would turn a message into a hang.
        match tokio::time::timeout(patience, response.chunk()).await {
            Ok(Ok(Some(chunk))) => {
                received(chunk.len());
                body.extend_from_slice(&chunk);
            }
            _ => break,
        }
    }
    meter::phase("complete", 0);
    truncate(&String::from_utf8_lossy(&body), MOST_QUOTED_BYTES)
}

/// A prefix of `text`, cut on a character boundary.
///
/// Shared with `rook-mcp`, which had its own copy. An audit called the two
/// unavoidable — `rook-mcp` was said to have no internal dependencies — and
/// that was already untrue: it depends on this crate, and the same mistaken
/// premise left the server-sent-event reassembly duplicated here too, where it
/// grew a panic that ended a daemon mid-turn.
pub fn truncate(text: &str, max: usize) -> String {
    if text.len() <= max {
        return text.to_string();
    }
    let cut = (0..=max).rev().find(|i| text.is_char_boundary(*i)).unwrap_or(0);
    // The line above is the boundary search, which is the whole point of this
    // function: `cut` is a boundary because nothing else was accepted.
    #[allow(clippy::string_slice)]
    let head = &text[..cut];
    format!("{head}…")
}

/// The innermost cause. An HTTP client's own message is the url again and never
/// the reason; "Connection refused" and "dns error" are different problems with
/// different fixes, and only the bottom of the chain says which one happened.
fn root_cause(error: &dyn std::error::Error) -> String {
    let mut cause = error;
    while let Some(inner) = cause.source() {
        cause = inner;
    }
    cause.to_string()
}

/// Scheme and authority only: the path a request happened to use is noise, and
/// the same endpoint should read the same however it was reached.
pub(crate) fn origin(url: &str) -> String {
    let (scheme, rest) = url.split_once("://").unwrap_or(("", url));
    let authority = rest.split('/').next().unwrap_or(rest);
    match scheme.is_empty() {
        true => authority.to_string(),
        false => format!("{scheme}://{authority}"),
    }
}

pub type Result<T> = std::result::Result<T, LlmError>;

#[async_trait]
pub trait Provider: Send + Sync {
    /// `provider/model`, as written in config.
    fn id(&self) -> &str;

    /// Register credentials already held by the transport for host-side
    /// masking. This never resolves a source again or enters request/model
    /// metadata. Wrappers forward it, and routing providers visit every leaf.
    /// Custom providers may instead let their host register secrets directly.
    fn visit_connection_secrets(&self, _visitor: &mut dyn FnMut(&str)) {}

    /// The configured source selected by the host, independent of its display model ID.
    fn configured_source(&self) -> Option<&str> {
        None
    }

    /// Immutable effort accepted with the selected model at root admission.
    /// Child/auxiliary requests retain their own explicit effort policies.
    fn turn_effort(&self) -> Option<Effort> {
        None
    }

    /// An explicitly selected analysis source and its implementation source.
    /// The engine owns phase changes; transport adapters never infer them from
    /// prompt text. Ordinary providers and independent errands have no policy.
    fn phase_routing(&self) -> Option<(&str, &str)> {
        None
    }

    /// A physical leaf may identify its configured request model. Routing
    /// providers cannot promise one before choosing their successful candidate.
    fn dispatch_identity(&self) -> Option<Dispatch> {
        None
    }

    /// Total context window in tokens. Used for budgeting before a request is
    /// sent, rather than discovering the limit by being rejected.
    fn context_window(&self) -> usize;

    /// A configured or observed input-plus-output limit, excluding a guess.
    /// Live discovery can replace a cached observation for a reloaded model.
    fn known_context_window(&self) -> Option<usize> {
        self.context_is_explicit().then(|| self.context_window())
    }

    /// Recheck the known window from local observations only. A routing
    /// deadline can cancel network probes before they read shared metadata.
    fn refresh_cached_context_window(&self) -> Option<usize> {
        self.known_context_window()
    }

    /// Known generation ceiling of a single route, independent of input size.
    /// Multi-route providers apply the answering route's ceiling at dispatch.
    fn model_output_limit(&self) -> Option<u32> {
        None
    }

    /// Opaque identity of the actual endpoint, credential, model and window
    /// settings. None disables cross-turn learning for custom providers whose
    /// identity is unknown; a display name alone cannot identify a connection.
    fn context_key(&self) -> Option<[u8; 32]> {
        None
    }

    /// Explicit limits are decisions, not assumptions to replace by discovery.
    fn context_is_explicit(&self) -> bool {
        false
    }

    /// The serving instance can be reloaded with a different context window.
    fn live_context_window(&self) -> bool {
        false
    }

    /// Discover the window of the model this provider actually requests.
    /// A routing provider must account for every candidate, not whichever
    /// catalog happened to answer first.
    async fn discover_context_window(&self, _limits: CatalogLimits) -> Result<Option<usize>> {
        Ok(None)
    }

    /// Read native context information without enriching the model catalog.
    async fn probe_local_context(&self, _limits: CatalogLimits) -> Result<Option<LocalContext>> {
        Ok(None)
    }

    /// Whether the provider accepts tool definitions natively. When false the
    /// agent falls back to prompt-encoded tool calls.
    fn supports_tools(&self) -> bool {
        true
    }

    /// A fresh, credential-matched observation, not a guess from a model name.
    fn image_input_support(&self) -> Option<bool> {
        None
    }

    /// Whether this transport can replay every provider-owned block required by the history.
    fn can_replay_reasoning(&self, messages: &[Message]) -> bool {
        crate::google::required_reasoning(messages).next().is_none()
    }

    /// Replay on the configured primary, including legacy state without origin
    /// metadata. This never grants permission to hand that state to a fallback.
    fn can_resume_reasoning(&self, messages: &[Message]) -> bool {
        self.can_replay_reasoning(messages)
    }

    /// Whether `effort` reaches this model at all.
    ///
    /// Each dialect sends it only to the families documented to take it, which
    /// is right — an unknown field is rejected outright by a strict endpoint,
    /// and guessing fails every request rather than degrading. What was wrong
    /// is that the setting then did nothing and said nothing: a front end
    /// showing `assist/high` in its footer was reporting a knob connected to
    /// nothing. Asked here so a person can be told, rather than inferred twice
    /// by whoever writes the next front end.
    fn takes_effort(&self) -> bool {
        true
    }

    /// The dialect's wire mapping. This describes an attempted parameter, not
    /// a guarantee about how the model reasons or whether a gateway accepts it.
    fn effort_use(&self, _effort: Effort) -> EffortUse {
        EffortUse::Unknown
    }

    /// Native effort mapping fitted to a specific generation budget.
    fn effort_use_at_output_limit(&self, effort: Effort, _output: u32) -> EffortUse {
        self.effort_use(effort)
    }

    /// Accepted wire mapping for this attempt's actual output allocation.
    fn effort_use_for(&self, effort: Effort, request: &Request) -> EffortUse {
        if request.model_capabilities.reasoning == Some(false) {
            return EffortUse::Omitted { reason: "request capabilities disable reasoning" };
        }
        request
            .model_capabilities
            .reasoning_override
            .as_ref()
            .filter(|settings| settings.control.is_some() || settings.supported == Some(false))
            .map(|settings| settings.effort_use_for_output(effort, request.max_output_tokens))
            .unwrap_or_else(|| self.effort_use_at_output_limit(effort, request.max_output_tokens))
    }

    async fn complete(&self, request: Request) -> Result<Response>;

    /// Native wire facts for accounting. Existing custom providers keep their
    /// response contract and leave unverified facts explicitly unknown.
    async fn complete_with_metadata(&self, request: Request) -> Result<Completion> {
        Ok(Completion {
            response: self.complete(request).await?,
            dispatch: self.dispatch_identity(),
            usage_reported: false,
            completion_confirmed: false,
        })
    }

    /// Wrappers forward this to each physical leaf, including retries.
    async fn complete_observed(
        &self,
        request: Request,
        observer: std::sync::Arc<dyn AttemptObserver>,
    ) -> Result<Completion> {
        attempt::complete(self, request, observer).await
    }

    async fn stream_observed(
        &self,
        request: Request,
        observer: std::sync::Arc<dyn AttemptObserver>,
    ) -> Result<ResponseStream> {
        attempt::stream(self, request, observer).await
    }

    fn supports_streaming(&self) -> bool {
        false
    }

    /// What this endpoint says it can serve. Empty when it does not say.
    async fn models(&self) -> Result<Vec<ModelInfo>> {
        Ok(Vec::new())
    }

    /// Model listings with caller-controlled bounds. Custom providers that do
    /// no HTTP retain their existing implementation.
    async fn models_with(&self, _limits: CatalogLimits) -> Result<Vec<ModelInfo>> {
        self.models().await
    }

    /// Cheapest possible proof that the endpoint is there and answering.
    async fn reachable(&self) -> Result<()> {
        self.models().await.map(|_| ())
    }

    /// Falls back to a one-shot `complete` so every provider is streamable and
    /// callers never branch on whether this one really streams.
    async fn stream(&self, request: Request) -> Result<ResponseStream> {
        let response = self.complete(request).await?;
        let mut deltas = vec![Ok(Delta::Text(response.message.content.clone()))];
        deltas
            .extend(response.message.reasoning.iter().cloned().map(|block| Ok(Delta::ReasoningDone(block))));
        deltas.extend(response.message.tool_calls.iter().cloned().map(|c| Ok(Delta::ToolCall(c))));
        deltas.push(Ok(Delta::Done {
            stop_reason: response.stop_reason,
            usage: response.usage.clone(),
            model: response.model.clone(),
        }));
        Ok(Box::pin(futures_util::stream::iter(deltas)))
    }
}

/// Every dialect a spec can name, in the order they are tried. Beside the match
/// that dispatches on them, and checked against it by a test: a list that has
/// drifted from the code is worse than no list.
pub const PROVIDERS: &[&str] = &[
    "anthropic",
    "claude",
    "google",
    "gemini",
    "openai",
    "responses",
    "openai-responses",
    "openai-compatible",
    "ollama",
    "lmstudio",
];

/// Split a `provider/model` spec, e.g. `ollama/qwen3-coder:30b`.
pub fn split_spec(spec: &str) -> (&str, &str) {
    match spec.split_once('/') {
        Some((p, m)) => (p, m),
        None => ("openai-compatible", spec),
    }
}

/// The wire protocol an endpoint speaks.
///
/// Not the vendor. An Anthropic-shaped gateway in front of something else is
/// `anthropic` here, because what this decides is how a request is written and
/// how a reply is read — and that is the only question a client has to answer.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Api {
    OpenAi,
    Responses,
    Anthropic,
    Google,
}

impl Api {
    /// Every name a configuration may use, so an error can list them.
    pub const ALL: [Api; 4] = [Api::OpenAi, Api::Responses, Api::Anthropic, Api::Google];

    pub fn parse(name: &str) -> Option<Self> {
        match name.trim().to_ascii_lowercase().as_str() {
            "openai" | "openai-compatible" => Some(Api::OpenAi),
            "responses" | "openai-responses" => Some(Api::Responses),
            "anthropic" | "claude" => Some(Api::Anthropic),
            "google" | "gemini" => Some(Api::Google),
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Api::OpenAi => "openai",
            Api::Responses => "responses",
            Api::Anthropic => "anthropic",
            Api::Google => "google",
        }
    }
}

/// One endpoint to talk to, with nothing left to look up.
///
/// The environment fills this in for the provider names [`from_spec_with`]
/// knows; a `[models]` table in the configuration fills it in directly. Both
/// go through [`from_endpoints_with`], so a configured endpoint and one
/// assembled from variables are the same thing to everything past this point.
/// That is the whole reason this type exists rather than a second builder: two
/// ways to make a provider is two places for the retry wrapper, the proxy
/// decision and the clear-text check to drift apart, and the one built past
/// this function would quietly be the one that gives up.
#[derive(Clone, Debug)]
pub struct Endpoint {
    /// What this is called where a person reads it — the configured name, or
    /// the `provider/model` spec it was built from.
    pub name: String,
    pub api: Api,
    pub metadata_api: MetadataApi,
    /// Built-in estimate, separate from an explicit user override.
    pub assumed_context_window: Option<usize>,
    pub url: String,
    pub key: Option<String>,
    /// The model to ask for, as the endpoint spells it.
    pub model: String,
    /// Overrides what the api assumes, which is guesswork for anything
    /// self-hosted: a local model may serve 8k or a million.
    pub context_window: Option<usize>,
    /// How many requests this endpoint is asked for at a time, across every
    /// turn, sub-agent and compaction in the process. `None` is no limit, which
    /// is what the `provider/model` spelling has always had and keeps.
    pub parallel: Option<usize>,
    /// Send the key over plain http to this endpoint even though it is not on
    /// this machine. Only as far as this network — see [`in_the_clear`].
    pub key_in_the_clear: bool,
    /// How a request to this endpoint leaves the machine. An API reachable
    /// only through a proxy says so here; one on this network never takes one
    /// whatever this says.
    pub proxy: Proxy,
    /// The queue this waits in, where that is not a queue of its own.
    ///
    /// One server usually serves more than one model, and `parallel` is a fact
    /// about the server: llama.cpp holds one model and interleaves a second
    /// request with the first whether or not the two asked for the same thing.
    /// Two endpoints that differ only in `model` therefore have to share a
    /// queue, and `None` — a queue named after this endpoint — is the answer
    /// only when nothing else is pointed at the same place.
    pub queue: Option<String>,
}

/// Build a provider for several endpoints in preference order.
///
/// The first is what was configured. The rest are what to use when it cannot be
/// reached — see [`failover`] for why that is discovered at the request rather
/// than probed for, and why only "cannot be reached" counts.
///
/// A fallback that cannot even be built is a warning and not a failure: a
/// second endpoint whose key has gone missing must not stop the first one, and
/// the point of a list is that some of it may be unusable today. The preferred
/// one is different — it is what was asked for, and whoever asked wants to hear
/// why it cannot be had.
pub fn from_endpoints_with(
    endpoints: Vec<Endpoint>,
    stream_idle: std::time::Duration,
    prefer: Prefer,
) -> Result<Box<dyn Provider>> {
    from_endpoints_configured(endpoints, stream_idle, prefer, |_, provider| provider)
}

/// Decorate each validated route before retries/failover, keeping route-local
/// observations and accepted effort reports attached to the actual endpoint.
pub fn from_endpoints_configured(
    endpoints: Vec<Endpoint>,
    stream_idle: std::time::Duration,
    prefer: Prefer,
    mut configure: impl FnMut(&Endpoint, Box<dyn Provider>) -> Box<dyn Provider>,
) -> Result<Box<dyn Provider>> {
    let mut built: Vec<Box<dyn Provider>> = Vec::new();
    for (at, endpoint) in endpoints.into_iter().enumerate() {
        let name = endpoint.name.clone();
        match endpoint_provider(endpoint.clone(), stream_idle) {
            // Each candidate carries its own retries, so "later" is answered
            // where it was said: a 429 from the preferred endpoint is waited
            // out there, rather than becoming a reason to use a worse model,
            // and only an endpoint that has spent its attempts hands over.
            //
            // Outside the failover it did the opposite. It retried the whole
            // selection, so a 503 from the preferred endpoint was asked of the
            // preferred endpoint four more times and of the next one never.
            Ok(provider) => built.push(Box::new(retry::Retrying::new(configure(&endpoint, provider)))),
            Err(why) if at == 0 => return Err(why),
            Err(why) => tracing::warn!("{name} cannot be built, so it is not a fallback: {why}"),
        }
    }
    let provider: Box<dyn Provider> = match built.len() {
        0 => return Err(LlmError::Other("no endpoint was given to build a provider from".into())),
        // One is the ordinary case and goes straight through. Failing over
        // costs a copy of the request, which is a copy of the conversation, and
        // there is no reason to pay it where there is nowhere to fail over to.
        1 => match built.pop() {
            Some(only) => only,
            None => return Err(LlmError::Other("the one endpoint went missing".into())),
        },
        _ => Box::new(failover::Failover::new(built, prefer)),
    };
    Ok(provider)
}

/// The endpoint a `provider/model` spec names, so that a spec and a configured
/// source can sit in one list of things to try.
pub fn endpoint_from_spec(spec: &str, context_window: Option<usize>) -> Result<Endpoint> {
    from_environment(spec, context_window)
}

/// Construct one physical route without automatic generation retries or failover.
pub fn endpoint_provider(endpoint: Endpoint, stream_idle: std::time::Duration) -> Result<Box<dyn Provider>> {
    let Endpoint {
        name,
        api,
        metadata_api,
        assumed_context_window,
        url,
        key,
        model,
        context_window,
        parallel,
        key_in_the_clear,
        queue,
        proxy,
    } = endpoint;
    if !matches!(api, Api::OpenAi | Api::Responses)
        && !matches!(metadata_api, MetadataApi::Auto | MetadataApi::None)
    {
        return Err(LlmError::Other(
            "native metadata_api requires the openai or responses generation dialect".into(),
        ));
    }
    let queue = queue.unwrap_or_else(|| name.clone());
    in_the_clear(&url, key.as_deref(), key_in_the_clear)?;
    let built: Box<dyn Provider> = match api {
        Api::Anthropic => {
            let mut config = anthropic::Config::new(url, key.unwrap_or_default(), &model);
            config.stream_idle_timeout = stream_idle;
            config.proxy = proxy;
            config.context_window_explicit = context_window.is_some();
            if let Some(window) = context_window {
                config.context_window = window;
            }
            Box::new(anthropic::Anthropic::new(&name, &model, config)?)
        }
        Api::Google => {
            let mut config = google::Config::new(url, key.unwrap_or_default(), &model);
            config.stream_idle_timeout = stream_idle;
            config.proxy = proxy;
            config.context_window_explicit = context_window.is_some();
            if let Some(window) = context_window {
                config.context_window = window;
            }
            Box::new(google::Google::new(&name, &model, config)?)
        }
        // The smallest of the assumed windows where nothing said, for the
        // reason each api picks a small one: budgeting against a window the
        // model does not have fails the request, budgeting low wastes some of
        // it.
        Api::OpenAi | Api::Responses => {
            let mut config =
                openai::Config::new(url, key, context_window.or(assumed_context_window).unwrap_or(32_768));
            config.stream_idle_timeout = stream_idle;
            config.proxy = proxy;
            config.context_window_explicit = context_window.is_some();
            config.metadata_api = metadata_api;
            if api == Api::Responses {
                Box::new(openai::responses::Responses::new(&name, &model, config)?)
            } else {
                Box::new(openai::OpenAiCompatible::new(&name, &model, config)?)
            }
        }
    };
    // Inside the retry wrapper rather than outside it: a request waiting out a
    // 429 is not using the endpoint, and holding a turn through its backoff
    // would keep everything else queued behind work that is not happening.
    //
    // Zero lifts the limit, as it does everywhere else here.
    Ok(match parallel.filter(|at_once| *at_once > 0) {
        Some(at_once) => Box::new(limit::Limited::new(built, &queue, at_once)),
        None => built,
    })
}

/// Endpoints and keys come from environment variables, so neither the store nor
/// the config file ever holds a credential.
/// `context_window` overrides the provider's assumed default, which is guesswork
/// for anything self-hosted: a local model may serve 8k or a million.
///
/// Everything built here is wrapped in [`retry::Retrying`], so a rate limit or an
/// overloaded endpoint is waited out rather than ending the turn. Wrapped in one
/// place because every front end goes through here, and a provider built past
/// this function would quietly be the one that gives up.
pub fn from_spec_with(
    spec: &str,
    stream_idle: std::time::Duration,
    context_window: Option<usize>,
) -> Result<Box<dyn Provider>> {
    Ok(Box::new(retry::Retrying::new(build(spec, stream_idle, context_window)?)))
}

/// A key sent over plain http to another machine is a key on the wire.
///
/// Every base here can be pointed elsewhere — `OPENAI_BASE_URL`,
/// `ANTHROPIC_BASE_URL`, `ROOK_LLM_BASE_URL` — and a gateway on plain http is
/// an ordinary thing to run on this machine and not an ordinary thing to send
/// a bearer token to across a network. Loopback is exempt, because that is
/// what every local runtime is; anything else with a key set is refused at
/// startup rather than on the first request, where the key has already gone.
///
/// Traced from goose's "require HTTPS for Snowflake" — see
/// [references/PORTED.md](../../../references/PORTED.md).
/// Whether this host still needs saying — and after asking, it does not.
fn not_said_yet(host: &str) -> bool {
    static SAID: std::sync::OnceLock<std::sync::Mutex<std::collections::HashSet<String>>> =
        std::sync::OnceLock::new();
    let mut said = SAID.get_or_init(Default::default).lock().unwrap_or_else(|e| e.into_inner());
    said.insert(host.to_string())
}

fn in_the_clear(base: &str, key: Option<&str>, permitted: bool) -> Result<()> {
    if key.is_none() || !base.trim().to_ascii_lowercase().starts_with("http://") {
        return Ok(());
    }
    let host = host_of(base);
    let address = host.trim_matches(['[', ']']);
    let local = host == "localhost"
        || address.parse::<std::net::IpAddr>().is_ok_and(|ip| ip.is_loopback())
        || host.is_empty();
    if local {
        return Ok(());
    }
    // The one way past this, and only as far as our own network.
    //
    // Refusing outright reads as the safe answer and is not always: the endpoint
    // is usually on the same network the key would cross, so somebody able to
    // listen to that network can talk to the endpoint directly and the key
    // protects nothing against them. What the refusal then achieves is to push
    // people into turning the endpoint's own key off, which leaves it open to
    // everyone rather than to eavesdroppers — a rule that makes things worse by
    // firing is a rule with an escape hatch missing.
    //
    // The hatch stops at the network's edge. Whether a private address is a
    // model on the next desk or a proxy forwarding to a paid API with a key
    // worth stealing is not something this can tell, so it is a decision to be
    // written down per endpoint; a key crossing the public internet in clear
    // text is not a decision anybody should be offered.
    if permitted && beside_us(base) {
        // Once per host. It is a fact about the network between here and that
        // address rather than about any one model, and a server serving four of
        // them said it four times at startup — which is how a line worth
        // reading becomes one nobody reads.
        if not_said_yet(&host) {
            // What is configured, not what just happened: this is said when the
            // client is built, and every endpoint in the rotation gets one —
            // including the ones that are unreachable today and will carry
            // nothing at all. "sending" claimed an event that had not occurred.
            tracing::warn!(
                "a request to {host} would carry its API key over plain http, which \
                 `key_in_the_clear = true` beside that address allows"
            );
        }
        return Ok(());
    }
    Err(LlmError::Other(match permitted {
        true => format!(
            "{base} is http and an API key is set. `key_in_the_clear` reaches this machine and \
             this network, and {host} is on neither — so the key would cross the internet in \
             clear text. Use https."
        ),
        false => format!(
            "{base} is http and an API key is set, so the key would cross the network in clear \
             text. Use https, unset the key if {host} does not need one, or — where {host} is on \
             your own network and you have weighed it — set `key_in_the_clear = true` beside \
             the address."
        ),
    }))
}

/// The host an endpoint names. The brackets an IPv6 host is written in are not
/// part of the address, and `[::1]` parses as nothing at all with them left on,
/// so callers trim them.
fn host_of(base: &str) -> String {
    reqwest::Url::parse(base.trim())
        .ok()
        .and_then(|url| url.host_str().map(str::to_string))
        .unwrap_or_default()
}

/// Whether an endpoint is on this machine or on this network.
///
/// A proxy in the environment is a proxy to the internet — a VPN client's, a
/// company's — and a request to the next desk sent through one comes back as
/// whatever the tunnel makes of an address it cannot route to. Here that was an
/// empty 502 after eighty seconds from an `LMSTUDIO_HOST` two rooms away, which
/// rook reported as `cannot reach … operation timed out`: an answer that sends
/// you to look at the machine that was answering fine all along.
///
/// openclaw fixed this three times, each time wider — loopback, then localhost
/// by name, then "configured local origins" — see
/// [references/PORTED.md](../../../references/PORTED.md). A provider's base URL
/// *is* the configured origin: it is the only address this client ever talks to,
/// so there is no wider target to be careless about.
///
/// A different question from the one [`in_the_clear`] answers, and deliberately
/// broader: a key must not cross even a LAN in clear text, but a request to a
/// LAN has no business going through a proxy.
pub(crate) fn beside_us(base: &str) -> bool {
    let host = host_of(base);
    // Both resolve on this machine or this network, or not at all.
    if host == "localhost" || host.ends_with(".localhost") || host.ends_with(".local") {
        return true;
    }
    match host.trim_matches(['[', ']']).parse::<std::net::IpAddr>() {
        Ok(std::net::IpAddr::V4(ip)) => ip.is_loopback() || ip.is_private() || ip.is_link_local(),
        // `is_unique_local` and `is_unicast_link_local` are still unstable, and
        // the two prefixes they name are fixed: fc00::/7 and fe80::/10.
        Ok(std::net::IpAddr::V6(ip)) => {
            ip.is_loopback() || ip.segments()[0] & 0xfe00 == 0xfc00 || ip.segments()[0] & 0xffc0 == 0xfe80
        }
        // A name that is not an address is reached however the machine reaches
        // names, proxy included.
        Err(_) => false,
    }
}

/// The HTTP client every provider in this crate talks through.
///
/// One function because all three have to answer the same two questions the
/// same way, and three copies of a builder is three places for the answers to
/// drift apart.
fn client_for(base: &str, proxy: &Proxy) -> Result<reqwest::Client> {
    init_tls();
    let client = reqwest::Client::builder()
        .user_agent(concat!("rook/", env!("CARGO_PKG_VERSION")))
        // No total deadline, deliberately. reqwest's `timeout` runs from the
        // first connect until the body has finished, so on a streamed reply it
        // is a clock on the answer itself: one was set here at ten minutes, and
        // a stream delivering a token every few milliseconds was cut at exactly
        // ten minutes and reported as `operation timed out` — which reads as
        // the endpoint having gone away, and was read that way. A tunnel was
        // blamed for weeks.
        //
        // What that deadline was there for is bounded where each part of it can
        // actually be judged: connecting, here; waiting for the first byte, by
        // the patience each `send` applies, which knows how much prompt the
        // model has to read first; and a stream going quiet mid-answer, by
        // `stream_idle_timeout`, which resets as bytes arrive. A reply that is
        // still arriving is not late, however long it has been going.
        .connect_timeout(std::time::Duration::from_secs(u64::from(meter::connect_seconds())));
    // The address still decides first — a request to this network never takes
    // a proxy, which is what `beside_us` was written for and is now asked
    // inside [`Proxy::on`] so all four callers get the same answer.
    let client = proxy.on(client, Some(base)).map_err(LlmError::Other)?;
    client.build().map_err(|e| LlmError::unreachable(base, e))
}

fn build(
    spec: &str,
    stream_idle: std::time::Duration,
    context_window: Option<usize>,
) -> Result<Box<dyn Provider>> {
    endpoint_provider(from_environment(spec, context_window)?, stream_idle)
}

/// The endpoint a `provider/model` spec names, as the environment describes it.
///
/// The provider names are shorthands: each says which api to speak and where to
/// look for the address and the key. A `[models]` table says those three things
/// outright, which is why both end at the same builder.
fn from_environment(spec: &str, context_window: Option<usize>) -> Result<Endpoint> {
    environment_endpoint(spec, context_window, true)
}

/// Passive endpoint description for offline metadata lookup. Missing cloud
/// keys are allowed; constructing a live provider still uses the strict path.
pub fn catalog_endpoint_from_spec(spec: &str, context_window: Option<usize>) -> Result<Endpoint> {
    environment_endpoint(spec, context_window, false)
}

fn environment_endpoint(spec: &str, context_window: Option<usize>, require_keys: bool) -> Result<Endpoint> {
    let key = |names: &[&str]| -> Result<Option<String>> {
        if require_keys {
            required_key(names).map(Some)
        } else {
            Ok(names.iter().find_map(|name| std::env::var(name).ok().filter(|v| !v.trim().is_empty())))
        }
    };
    let (provider, model) = split_spec(spec);
    // The window each shorthand assumes when nothing overrides it. `None` where
    // the api reads it from the model's own name, which anthropic and google
    // both do.
    let (api, url, key, assumed) = match provider {
        "ollama" => (Api::OpenAi, local_endpoint("OLLAMA_HOST", 11434) + "/v1", None, Some(32_768)),
        "lmstudio" => (Api::OpenAi, local_endpoint("LMSTUDIO_HOST", 1234) + "/v1", None, Some(32_768)),
        "anthropic" | "claude" => (
            Api::Anthropic,
            env_or("ANTHROPIC_BASE_URL", "https://api.anthropic.com"),
            key(&["ANTHROPIC_API_KEY"])?,
            None,
        ),
        "google" | "gemini" => (
            Api::Google,
            env_or("GEMINI_BASE_URL", "https://generativelanguage.googleapis.com/v1beta"),
            key(&["GEMINI_API_KEY", "GOOGLE_API_KEY"])?,
            None,
        ),
        "openai" | "responses" | "openai-responses" => (
            if provider == "openai" { Api::OpenAi } else { Api::Responses },
            env_or("OPENAI_BASE_URL", "https://api.openai.com/v1"),
            std::env::var("OPENAI_API_KEY").ok(),
            Some(128_000),
        ),
        "openai-compatible" => (
            Api::OpenAi,
            std::env::var("ROOK_LLM_BASE_URL").ok().filter(|u| !u.trim().is_empty()).ok_or_else(|| {
                LlmError::Other(
                    "ROOK_LLM_BASE_URL is not set, and `openai-compatible` has no default \
                         endpoint to fall back to. Name an endpoint under `[models]` in \
                         config.toml instead, or set the variable."
                        .into(),
                )
            })?,
            std::env::var("ROOK_LLM_API_KEY").ok(),
            Some(32_768),
        ),
        other => return Err(LlmError::UnknownProvider { name: other.to_string() }),
    };
    Ok(Endpoint {
        name: spec.to_string(),
        api,
        url,
        key,
        model: model.to_string(),
        // The override first, because it is the one somebody set on purpose.
        context_window,
        assumed_context_window: assumed,
        metadata_api: MetadataApi::Auto.resolved(spec),
        // No variable spells any of these, so there is nothing to read and
        // nothing to change: a configuration written before `[models]` behaves
        // exactly as it did.
        parallel: None,
        key_in_the_clear: false,
        queue: None,
        // No variable spells one either, so the environment keeps deciding,
        // which is what it did before there was anywhere to say otherwise.
        proxy: Proxy::default(),
    })
}

fn env_or(key: &str, default: &str) -> String {
    std::env::var(key).ok().filter(|v| !v.is_empty()).unwrap_or_else(|| default.to_string())
}

/// Where a local provider is listening, from the variable its own instructions
/// tell people to set.
///
/// Ollama's answer to "let another machine reach it" is
/// `OLLAMA_HOST=0.0.0.0:11434`, and that value went straight into a request
/// with `/v1` on the end. `0.0.0.0:11434/v1` is not a URL, so every command
/// failed with `cannot reach 0.0.0.0:11434: relative URL without a base` — and
/// then advised checking the API key, because the test for "is this endpoint
/// local" looks for `://0.0.0.0` and there was no scheme for it to find. One
/// variable set the way its own documentation spells it, and the first thing a
/// new user runs says nothing they can act on.
fn local_endpoint(key: &str, port: u16) -> String {
    match std::env::var(key).ok().map(|v| v.trim().to_string()).filter(|v| !v.is_empty()) {
        Some(said) => dialled(&said, port),
        None => format!("http://127.0.0.1:{port}"),
    }
}

/// One host, however it was spelled, as a URL with nothing on the end.
///
/// Three things are being fixed and they are one question: what address does a
/// client dial. A scheme is optional because Ollama accepts it that way; a port
/// is optional for the same reason; and a wildcard is not an address to dial at
/// all. `0.0.0.0` and `::` say "bind to every interface", and Linux quietly
/// routes a connection to them to the loopback — which is why using them as a
/// destination reads as working on the machine this was written on. Windows
/// refuses outright: measured here, `http://0.0.0.0:1234` is unreachable on the
/// machine where `http://127.0.0.1:1234` answers.
fn dialled(said: &str, default_port: u16) -> String {
    let (scheme, rest) = match said.split_once("://") {
        Some((scheme, rest)) => (scheme, rest),
        None => ("http", said),
    };
    // Whatever came after the host is kept, without its trailing slash: the
    // caller appends `/v1`, and `http://host:11434//v1` is a different path.
    let (authority, path) = match rest.split_once('/') {
        Some((authority, path)) => (authority, path.trim_end_matches('/')),
        None => (rest, ""),
    };
    let (host, port) = match authority.rsplit_once(':') {
        // Not every last colon is a port: `[::1]` has two and neither is one.
        Some((host, port)) if !port.is_empty() && !port.contains(']') => (host, port.to_string()),
        _ => (authority, default_port.to_string()),
    };
    // The loopback of the same family, not just any loopback: a server bound to
    // `::` on Windows is v6-only unless it asked otherwise, so answering an IPv6
    // wildcard with an IPv4 address trades one unreachable address for another.
    let host = match host {
        "0.0.0.0" => "127.0.0.1",
        "::" | "[::]" => "[::1]",
        host => host,
    };
    match path {
        "" => format!("{scheme}://{host}:{port}"),
        path => format!("{scheme}://{host}:{port}/{path}"),
    }
}

/// `ring` rather than rustls' default `aws-lc-rs`: the latter needs cmake and a
/// full C toolchain, which is the usual blocker for the FreeBSD target.
pub fn init_tls() {
    let _ = rustls::crypto::ring::default_provider().install_default();
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;

    /// The spelling Ollama's own instructions give for letting another machine
    /// in. It went into a request whole, with `/v1` appended, and
    /// `0.0.0.0:11434/v1` is not a URL — so `rook models` on a machine that had
    /// followed those instructions failed with `relative URL without a base`,
    /// which names nothing the user can go and change.
    #[test]
    fn a_host_spelled_the_way_ollama_documents_it_is_a_url_that_can_be_dialled() {
        for said in ["0.0.0.0:11434", "0.0.0.0", "http://0.0.0.0:11434"] {
            let url = dialled(said, 11434);
            assert_eq!(url, "http://127.0.0.1:11434", "from {said}");
            assert!(reqwest::Url::parse(&url).is_ok(), "and parses: {url}");
        }
    }

    /// A wildcard is an address to bind to, not one to dial. Linux routes a
    /// connection to `0.0.0.0` to the loopback, so using it as a destination
    /// reads as working there; Windows refuses it, measured on the machine
    /// where the loopback answered the same port.
    #[test]
    fn a_wildcard_becomes_the_loopback_of_its_own_family() {
        assert_eq!(dialled("0.0.0.0:11434", 11434), "http://127.0.0.1:11434");
        assert_eq!(dialled("[::]:11434", 11434), "http://[::1]:11434");
        assert_eq!(dialled("::", 11434), "http://[::1]:11434");
    }

    /// And an address that was already an address is left alone — the point is
    /// to accept one more spelling, not to rewrite the ones that worked.
    #[test]
    fn an_endpoint_that_was_already_a_url_is_left_as_it_was() {
        for said in ["http://192.168.1.46:1234", "https://box.local:8443", "http://[::1]:11434"] {
            assert_eq!(dialled(said, 11434), said, "{said} was already dialable");
        }
        // A port that was not given comes from the provider's own default, and
        // a trailing slash is dropped because the caller appends `/v1` to this.
        assert_eq!(dialled("desk.local", 11434), "http://desk.local:11434");
        assert_eq!(dialled("http://desk.local:1234/", 11434), "http://desk.local:1234");
    }

    /// The advice depends on knowing the endpoint is a local one, and it asks
    /// the address in text. An endpoint that never became a URL failed that
    /// test and was answered with "check that the provider's API key is set" —
    /// about a server on the same machine, which has no key.
    #[test]
    fn a_local_endpoint_is_recognised_as_local_once_it_is_a_url() {
        let said = advice(&dialled("0.0.0.0:11434", 11434), "connection refused");
        assert!(said.contains("Start the server"), "{said}");
    }

    /// The smoke job said it twice in one run, against an ollama that was
    /// answering every other request and merely busy with a long one: `cannot
    /// reach http://127.0.0.1:11434: operation timed out` followed by "Nothing
    /// is listening there. Start the server." The line above it had the answer
    /// and the line below it contradicted it.
    #[test]
    fn what_went_wrong_decides_what_to_try_not_only_where_it_went_wrong() {
        let said = |detail: &str| {
            LlmError::Unreachable { endpoint: "http://127.0.0.1:11434".into(), detail: detail.into() }
                .to_string()
        };

        let busy = said("operation timed out");
        assert!(busy.contains("did not answer in time"), "a timeout is not silence: {busy}");
        assert!(!busy.contains("Nothing is listening"), "and it is running: {busy}");

        let refused = said("Connection refused (os error 61)");
        assert!(refused.contains("Nothing is listening"), "refused is the case that was right: {refused}");

        let remote = LlmError::Unreachable {
            endpoint: "https://api.example".into(),
            detail: "dns error: failed to lookup address information".into(),
        }
        .to_string();
        assert!(remote.contains("does not resolve"), "a name is a third fix again: {remote}");
        assert!(!remote.contains("API key"), "and not the one for a key: {remote}");
    }

    /// An evening went into this one. Two model servers on this subnet, a route
    /// to each, arp resolved, `curl` reaching both — and a `rookd` that had
    /// never reached either, refused in nought milliseconds with the error a
    /// missing route gives. macOS lets an application into the local network
    /// one at a time and refuses the rest exactly this way, with no packet sent
    /// and nothing in any log, so every message the agent printed pointed at
    /// the network and the network was fine.
    #[test]
    #[cfg(target_os = "macos")]
    fn no_route_to_a_machine_on_this_network_names_the_permission_rather_than_the_network() {
        let said = LlmError::Unreachable {
            endpoint: "http://192.168.1.46:1234".into(),
            detail: "No route to host (os error 65)".into(),
        }
        .to_string();
        assert!(said.contains("Local Network"), "it names where the switch is: {said}");
        assert!(said.contains("curl"), "and why curl proves nothing: {said}");
        assert!(!said.contains("Nothing is listening"), "and not the advice for a refusal: {said}");

        // A public address that really has no route keeps the older answer:
        // this is about addresses on our own network and nothing else.
        let far = LlmError::Unreachable {
            endpoint: "https://api.example.com".into(),
            detail: "No route to host (os error 65)".into(),
        }
        .to_string();
        assert!(!far.contains("Local Network"), "the permission is not the reason out there: {far}");
    }

    /// A gateway on plain http is an ordinary thing to run on this machine.
    /// Sending it a bearer token across a network is not, and the first
    /// request is too late to say so — by then the key has gone.
    #[test]
    fn a_key_is_refused_over_plain_http_to_another_machine() {
        assert!(
            in_the_clear("http://127.0.0.1:1234/v1", Some("sk-x"), false).is_ok(),
            "loopback is the local case"
        );
        assert!(in_the_clear("http://localhost:8080/v1", Some("sk-x"), false).is_ok(), "by name as well");
        assert!(in_the_clear("http://[::1]:8080/v1", Some("sk-x"), false).is_ok(), "and in the other family");
        assert!(
            in_the_clear("https://gateway.example/v1", Some("sk-x"), false).is_ok(),
            "https is what to do"
        );
        assert!(in_the_clear("http://gateway.example/v1", None, false).is_ok(), "no key, nothing to leak");

        let refused = in_the_clear("http://gateway.example/v1", Some("sk-x"), false).unwrap_err().to_string();
        assert!(refused.contains("clear text"), "it says what would happen: {refused}");
        assert!(refused.contains("https"), "and what to do instead: {refused}");
        assert!(refused.contains("gateway.example"), "and to whom: {refused}");

        // The hatch, and where it stops. A key to the machine on the next desk
        // is a decision somebody can weigh; a key to the public internet in
        // clear text is not one anybody should be offered.
        assert!(
            in_the_clear("http://192.168.1.100:8080/v1", Some("sk-x"), true).is_ok(),
            "an address on this network, said out loud"
        );
        assert!(
            in_the_clear("http://192.168.1.100:8080/v1", Some("sk-x"), false).is_err(),
            "and not without saying it"
        );
        let too_far = in_the_clear("http://gateway.example/v1", Some("sk-x"), true).unwrap_err();
        assert!(too_far.to_string().contains("neither"), "the hatch does not reach the internet: {too_far}");
    }

    /// The address that started this was `192.168.1.46` — a model two rooms
    /// away, reached through a VPN's proxy and reported as unreachable.
    #[test]
    fn an_endpoint_on_this_network_is_told_from_one_on_the_internet() {
        for local in [
            "http://192.168.1.46:1234",
            "http://10.0.0.5:11434/v1",
            "http://172.16.3.9:8080",
            "http://172.31.255.254:8080",
            "http://127.0.0.1:11434/v1",
            "http://localhost:1234/v1",
            "http://desk.local:1234/v1",
            "http://[::1]:8080/v1",
            "http://[fd00::1]:8080/v1",
            "http://[fe80::1]:8080/v1",
            "http://169.254.7.7:80",
        ] {
            assert!(beside_us(local), "{local} is on this network");
        }

        for away in [
            "https://api.anthropic.com",
            "https://api.proxyapi.ru/v1",
            // Adjacent to the private block on either side, and not in it.
            "http://172.15.0.1:8080",
            "http://172.32.0.1:8080",
            "http://8.8.8.8",
            // A name is reached however the machine reaches names.
            "http://gateway.example/v1",
            "",
        ] {
            assert!(!beside_us(away), "{away} is not");
        }
    }

    fn headers(pairs: &[(&str, &str)]) -> reqwest::header::HeaderMap {
        let mut map = reqwest::header::HeaderMap::new();
        for (name, value) in pairs {
            map.insert(
                reqwest::header::HeaderName::from_bytes(name.as_bytes()).unwrap(),
                value.parse().unwrap(),
            );
        }
        map
    }

    #[test]
    fn the_wait_a_provider_asks_for_is_read_when_it_is_a_number_it_means() {
        assert_eq!(retry_after(&headers(&[("retry-after", "30")])), Some(Duration::from_secs(30)));
        assert_eq!(retry_after(&headers(&[("retry-after", " 5 ")])), Some(Duration::from_secs(5)));
        assert_eq!(retry_after(&headers(&[])), None, "no header is no answer");

        // Past the ceiling is not "later" in any useful sense: a turn nobody
        // is watching is still one somebody is paying for.
        assert_eq!(retry_after(&headers(&[("retry-after", "86400")])), None);
        assert_eq!(
            retry_after(&headers(&[("retry-after", &MOST_PATIENCE_SECS.to_string())])),
            Some(Duration::from_secs(MOST_PATIENCE_SECS)),
            "the ceiling itself is still an answer"
        );
    }

    #[test]
    fn http_date_retry_waits_use_the_receipt_clock_and_the_existing_ceiling() {
        use std::time::{SystemTime, UNIX_EPOCH};
        let now = UNIX_EPOCH + Duration::from_secs(1_762_000_000);
        let at = |when: SystemTime, received: SystemTime| {
            retry_after_at(&headers(&[("retry-after", &httpdate::fmt_http_date(when))]), received)
        };
        assert_eq!(at(now + Duration::from_secs(30), now), Some(Duration::from_secs(30)));
        assert_eq!(at(now - Duration::from_secs(30), now), Some(Duration::ZERO));
        assert_eq!(at(now, now), Some(Duration::ZERO));
        assert_eq!(
            at(now + Duration::from_secs(MOST_PATIENCE_SECS), now),
            Some(Duration::from_secs(MOST_PATIENCE_SECS))
        );
        assert_eq!(at(now + Duration::from_secs(MOST_PATIENCE_SECS + 1), now), None);
        assert_eq!(
            at(now + Duration::from_secs(MOST_PATIENCE_SECS + 1), now + Duration::from_millis(500)),
            None,
            "a fractional second past the ceiling must not be rounded down into admission"
        );
        for value in
            ["", "-1", "+30", "1.5", "tomorrow", "9999999999999999999999999", "Wed, 99 Oct 2026 07:28:00 GMT"]
        {
            assert_eq!(retry_after_at(&headers(&[("retry-after", value)]), now), None, "{value}");
        }
    }

    #[test]
    fn retry_after_accepts_the_legacy_http_date_spellings() {
        let target = httpdate::parse_http_date("Sun, 06 Nov 1994 08:49:37 GMT").unwrap();
        for value in
            ["Sun, 06 Nov 1994 08:49:37 GMT", "Sunday, 06-Nov-94 08:49:37 GMT", "Sun Nov  6 08:49:37 1994"]
        {
            assert_eq!(
                retry_after_at(&headers(&[("retry-after", value)]), target - Duration::from_secs(30)),
                Some(Duration::from_secs(30))
            );
        }
    }
}

#[cfg(test)]
mod frames {
    use super::Frames;

    /// A character the network cut in half is neither lost nor fatal.
    ///
    /// Both halves of this happened at once, in production, in one panic:
    /// `start byte index 8185 is not a char boundary; it is inside 'т'`. The
    /// scan for the next separator resumed one byte back from the end of the
    /// last chunk, which is inside a two-byte letter; release builds abort on a
    /// panic, so the daemon went and the half-hour turn it was running went
    /// with it. Underneath that, each chunk was decoded on its own, so a letter
    /// split between two of them became two replacement characters.
    #[test]
    fn a_character_split_across_chunks_is_neither_lost_nor_fatal() {
        let mut frames = Frames::new();
        frames.feed("data: прив".as_bytes());
        // `е` is 0xD0 0xB5, and the network stopped between them.
        frames.feed(&[0xD0]);
        assert!(frames.ready().is_empty(), "no separator has arrived yet");

        frames.feed(&[0xB5]);
        frames.feed("т\n\n".as_bytes());
        assert_eq!(
            frames.ready(),
            vec!["data: привет\n\n".to_string()],
            "the letter cut in half came back wrong, or the frame did not close"
        );
    }

    /// A separator split across two chunks still ends the frame.
    ///
    /// Which is why the scan resumes a byte back at all, and so why the panic
    /// above was reachable. Kept as a claim so a fix for one does not quietly
    /// undo the other.
    #[test]
    fn a_separator_split_across_two_chunks_still_ends_the_frame() {
        let mut frames = Frames::new();
        frames.feed(b"data: one\n");
        assert!(frames.ready().is_empty(), "half a separator is not one");
        frames.feed(b"\ndata: two\n\n");
        assert_eq!(frames.ready(), vec!["data: one\n\n".to_string(), "data: two\n\n".to_string()]);
    }

    /// Bytes that are not UTF-8 at all are replaced rather than held.
    ///
    /// Held, they would stall the stream for good, waiting for a byte that
    /// cannot make them valid.
    #[test]
    fn bytes_that_are_not_a_truncated_character_do_not_stall_the_stream() {
        let mut frames = Frames::new();
        frames.feed(&[0xFF, 0xFE]);
        frames.feed(b"data: ok\n\n");
        let ready = frames.ready();
        assert_eq!(ready.len(), 1, "the stream carried on: {ready:?}");
        assert!(ready[0].ends_with("data: ok\n\n"), "{ready:?}");
    }
}
