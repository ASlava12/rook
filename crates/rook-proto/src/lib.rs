//! Wire types shared by the daemon, the CLI and the web UI.
//!
//! Kept in its own crate so the HTTP surface has exactly one definition. A web
//! UI that drifts from the CLI is how two front ends end up disagreeing about
//! what the agent did.
//!
//! # Interoperability
//!
//! Rook speaks three external protocols, and none of them is invented here:
//!
//! * **Agent Skills** — the on-disk `SKILL.md` format. Implemented; see
//!   `rook-skills`, which reads skills written for any conforming agent.
//! * **ACP** (Agent Client Protocol) — JSON-RPC 2.0 over stdio, how editors talk
//!   to agents. Implemented by `rook acp`; see `rook-acp`.
//! * **MCP** (Model Context Protocol) — third-party tools over stdio and HTTP.
//! * **Agent Plugins** — `plugin.json` packaging around skills and MCP servers.
//!   Implemented; it defers to Agent Skills for the skill format itself.
//!
//! The HTTP API below is Rook's own, for its CLI and web UI only.

use serde::{Deserialize, Serialize};

pub mod activity;
pub mod aside;
pub mod queue;
pub mod schedule;
pub mod work;

/// Saved extension display state for one conversation, never model context.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ExtensionUi {
    pub session: String,
    pub through: u64,
    pub state: serde_json::Value,
}

/// Bumped when the HTTP surface changes incompatibly. Clients send it in
/// `X-Rook-Api`; the daemon refuses a mismatch rather than misbehaving quietly.
pub const API_VERSION: u32 = 1;

/// A saved caller request, independently of an execution's lifetime.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct PromptAdmission {
    pub session: String,
    pub id: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Health {
    pub ok: bool,
    pub version: String,
    pub api_version: u32,
    pub store_root: String,
    pub workspace: String,
    pub os: String,
    pub arch: String,
    pub uptime_secs: u64,
    /// How many turns this daemon is running right now, so a client asking it
    /// to stop can say what stopping would interrupt.
    #[serde(default)]
    pub turns_running: u32,
    /// How long the daemon has been running turns without a gap, when it is.
    ///
    /// The count says something is happening; this says whether it is still
    /// happening. On a local model a large context is minutes of prompt
    /// processing before a single byte comes back, so "a turn is running" and
    /// "a turn is wedged" draw the same line — and the number that separates
    /// them was in no answer this daemon gave.
    #[serde(default)]
    pub busy_for_secs: Option<u64>,
    /// Whether the `rookd` on disk has changed since this process started it.
    /// An upgrade leaves the running daemon on the old code — the store, the
    /// API and the web UI all keep working, at the previous version — and
    /// nothing said so.
    #[serde(default)]
    pub binary_replaced: bool,
}

/// One page of results. Cursor rather than offset: an append-only log grows
/// underneath a reader, and offset paging silently skips or repeats entries.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Page<T> {
    pub items: Vec<T>,
    pub next_cursor: Option<String>,
    pub total: Option<u64>,
}

impl<T> Page<T> {
    pub fn new(items: Vec<T>) -> Self {
        Self { items, next_cursor: None, total: None }
    }

    pub fn with_cursor(mut self, cursor: Option<String>) -> Self {
        self.next_cursor = cursor;
        self
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ApiError {
    pub error: String,
    /// Machine-readable discriminant, e.g. `not_found`, `capture_too_big`.
    pub kind: String,
    /// What the caller can do about it, when there is something.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub hint: Option<String>,
}

impl ApiError {
    pub fn new(kind: &str, error: impl Into<String>) -> Self {
        Self { error: error.into(), kind: kind.to_string(), hint: None }
    }

    pub fn with_hint(mut self, hint: impl Into<String>) -> Self {
        self.hint = Some(hint.into());
        self
    }
}

/// A local recipe explicitly selected by the user for this turn.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RecipeInvocation {
    pub path: String,
    #[serde(default)]
    pub parameters: std::collections::BTreeMap<String, String>,
}

/// User-selected content. URIs identify data; they never trigger a fetch.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub enum Attachment {
    Image { name: String, mime_type: String, data: String },
    Text { name: String, text: String },
}

/// One named board for this prompt. No role means the coordinator.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TeamSelection {
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub role: Option<String>,
}

impl TeamSelection {
    pub fn validate(&self) -> Result<(), &'static str> {
        let valid = |s: &str, max: usize| {
            !s.is_empty()
                && s.len() <= max
                && s.chars().all(|c| c.is_alphanumeric() || matches!(c, '-' | '_'))
        };
        if !valid(&self.name, 48) {
            return Err("invalid team name (letters, digits, _ or -, up to 48 UTF-8 bytes)");
        }
        if self.role.as_ref().is_some_and(|s| !valid(s, 32)) {
            return Err("invalid team role (letters, digits, _ or -, up to 32 UTF-8 bytes)");
        }
        Ok(())
    }
}

/// An explicit output contract for one turn, shared by every front end.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct TurnOptions {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub team: Option<TeamSelection>,
    /// Explicit local model-call recording override. Omitted preserves config.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub record_model_calls: Option<bool>,
    pub recipe: Option<RecipeInvocation>,
    pub attachments: Vec<Attachment>,
    /// Relative to the session workspace; never chosen by the model.
    pub output: Option<String>,
    pub output_schema: Option<serde_json::Value>,
    pub schema_retries: u8,
}

impl Default for TurnOptions {
    fn default() -> Self {
        Self {
            team: None,
            record_model_calls: None,
            attachments: Vec::new(),
            recipe: None,
            output: None,
            output_schema: None,
            schema_retries: 2,
        }
    }
}

/// What a browser sends over the chat socket.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ClientMessage {
    Prompt {
        session: Option<String>,
        text: String,
        /// Caller-owned receipt ID for a new turn or a correction. Reuse the
        /// same ID, text and options after an uncertain socket disconnect.
        /// Older clients may omit it.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        id: Option<String>,
        /// Opaque `submission_target` from the queue page. Send with `id` to
        /// keep a retry scoped to the same ordinary session or goal generation.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        target: Option<String>,
        #[serde(default)]
        options: TurnOptions,
    },
    /// Answer to an [`ChatEvent::Approval`], by its id.
    Approval { id: String, decision: ApprovalDecision },
    /// Answers to a [`ChatEvent::Ask`], in the order the questions came, one
    /// entry each. An empty `chosen` is a question the user skipped.
    Answers { id: String, answers: Vec<Vec<String>> },
    /// Change a setting for the turn in flight, or for this connection's next
    /// one when none is running: `mode` takes a stance, `effort` takes low…max.
    ///
    /// The turn's, not the connection's. They were the connection's, so a
    /// second window joining a turn showed its own stance over one running
    /// under another, and could change that one underneath it.
    Setting { name: String, value: String },
    /// Stop the turn in flight, leaving what it already did in the log.
    Cancel,
    /// Stop the observed turn. A managed goal requires its observed generation;
    /// the caller ID makes a retry safe after an uncertain disconnect.
    Stop {
        id: String,
        /// Explicit destination permits an exact retry after the live observer
        /// and its socket have disappeared. Older clients omit it.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        session: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        generation: Option<String>,
        /// Observed execution turn for ordinary work. Older clients omit it.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        turn: Option<String>,
    },
    /// Join a turn this daemon is already running, without starting one.
    ///
    /// A turn belongs to the daemon and not to the socket that asked for it, so
    /// a window can be closed and another opened on the same session and find
    /// the work still going. What it missed while nothing was attached comes
    /// back first, then the rest as it happens.
    Attach { session: String },
}

/// One question on a form the agent put to the user.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct AskQuestion {
    pub question: String,
    /// Empty means free text.
    #[serde(default)]
    pub choices: Vec<String>,
    #[serde(default)]
    pub multi: bool,
}

/// Metadata for private collection. Values never use chat messages or answers.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SecretPrompt {
    pub id: String,
    pub session: String,
    pub name: String,
    pub reason: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SecretStatus {
    Saved,
    Declined,
    Skipped,
    Expired,
    Cancelled,
    Unavailable,
    Busy,
    Failed,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ApprovalDecision {
    Once,
    ForRun,
    /// Everything of the same family for the rest of the run: every `cargo`
    /// command, every write under this directory.
    KindForRun,
    Deny,
}

/// What the server streams back during a turn.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ChatEvent {
    /// One notice per inactivity episode; retained for clients joining later.
    Activity {
        state: activity::Snapshot,
    },
    /// Durable execution turn currently running under this observer.
    Turn {
        id: String,
        /// Present only after the caller's prompt and admission receipt commit.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        prompt_id: Option<String>,
    },
    /// A caller-owned Stop was durably applied (or had already been applied).
    StopApplied {
        id: String,
        generation: Option<String>,
        already_applied: bool,
    },
    /// Current nonterminal goal, if any, for a client about to stop this turn.
    Goal {
        generation: Option<String>,
    },
    /// A queued turn begins without ending this session observer.
    FollowUp {
        id: String,
    },
    /// Authoritative pending input ids; request bodies follow as Approval/Ask.
    /// Only sent to clients opting into live snapshots at websocket upgrade.
    Inputs {
        approvals: Vec<String>,
        questions: Vec<String>,
    },
    /// Replace the live view with the events that follow. This never rewinds
    /// the workspace or changes the draft. Older output is in session history.
    Snapshot {
        session: String,
        running: bool,
        truncated: bool,
        approvals: Vec<String>,
        questions: Vec<String>,
    },
    Started {
        session: String,
    },
    /// The answer to [`ClientMessage::Attach`]: whether a turn is running in
    /// that session, and so whether anything more is coming. A window that
    /// asked has to know either way — silence is the one answer it cannot
    /// tell from a turn that is thinking.
    Attached {
        session: String,
        running: bool,
    },
    Text {
        text: String,
    },
    Reasoning {
        text: String,
    },
    /// The effort parameter of the accepted request on the answering route.
    /// Separate from Settings.effort, which remains the user's preference.
    ModelRequest {
        model: String,
        requested_effort: String,
        effort: String,
    },
    /// A sub-agent's progress: which of them is working, and on what.
    ///
    /// Its own event because it is its own thing. A turn run here sent it as
    /// one, and a turn run through the daemon folded it into `Reasoning` — so
    /// the same work read as the model thinking when it was watched through a
    /// socket, and as a child working when it was not. It is a child working.
    Agent {
        text: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        receipt: Option<queue::Notice>,
        /// Managed goal creation commits before any stage executes. Its
        /// caller can stop retaining the prompt without waiting for Done.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        admission: Option<PromptAdmission>,
        /// Additive: older clients render `text` as the attributed fallback.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        extension_ui: Option<ExtensionUi>,
    },
    Tool {
        name: String,
        /// What the call is doing, in the words a person would use — `read
        /// src/main.rs` rather than `read_file`. Sent because a window over the
        /// socket showed the tool's name where the same window holding the
        /// store showed the work, which is the same turn read two ways.
        ///
        /// Defaulted, so a client talking to a daemon that predates it reads an
        /// empty string and falls back to the name it already has.
        #[serde(default)]
        doing: String,
    },
    /// The call named by the most recent [`ChatEvent::Tool`] is still going,
    /// and here is what it is doing: how long it has run, and how long since it
    /// printed anything.
    ///
    /// A long command and a wedged one are the same await from outside and drew
    /// the same unchanging line, which is the shape of failure nobody can tell
    /// from work.
    ToolWorking {
        name: String,
        said: String,
    },
    /// The call named by the most recent [`ChatEvent::Tool`] has finished.
    ToolDone {
        name: String,
        failed: bool,
        /// Same-session saved result; absent for old senders or unsaved calls.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        result_seq: Option<u64>,
    },
    /// What a turn changed about what the agent believes, said the way file
    /// changes are: an agent that quietly drops what it was told to remember is
    /// as bad as one that quietly remembers something nobody sees.
    Remembered {
        text: String,
    },
    Forgot {
        text: String,
    },
    /// Current main conversation, including estimated new messages. This may
    /// decrease after compaction; `Spent` remains cumulative billing usage.
    Context {
        used: usize,
        size: usize,
    },
    /// What the turn has spent so far, sent after each reply from the model so
    /// a long turn shows its cost while it can still change a decision.
    Spent {
        input_tokens: u32,
        output_tokens: u32,
        cached_tokens: u32,
    },
    /// The turn is blocked until an [`ClientMessage::Approval`] with this id.
    /// Something the user said while a turn was running, echoed back so the page
    /// can show it landed rather than leaving the box looking ignored.
    Interjected {
        text: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        receipt: Option<queue::Notice>,
    },
    Approval {
        id: String,
        tool: String,
        action: String,
        /// What the call would change, when the tool can say.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        preview: Option<String>,
        /// The family the page can offer to allow wholesale, empty when this
        /// risk has none.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        kind: Vec<String>,
    },
    /// The turn is blocked until a [`ClientMessage::Answers`] with this id.
    Ask {
        id: String,
        questions: Vec<AskQuestion>,
    },
    /// Values use the private HTTP endpoint and never the chat answer stream.
    SecretRequest {
        prompt: SecretPrompt,
    },
    /// What the settings are now, after a [`ClientMessage::Setting`] or on
    /// connecting — and what they may be set to, so the page draws the
    /// engine's lists rather than its own memory of them.
    Settings {
        mode: String,
        effort: String,
        #[serde(default)]
        stances: Vec<String>,
        #[serde(default)]
        efforts: Vec<String>,
        /// The endpoint the next turn on this connection runs on, and the names
        /// under `[models]` it could be switched to. Defaulted for the reason
        /// the two above are: a client talking to a daemon that predates them
        /// reads an empty pair and offers no switch, rather than failing to
        /// read the message at all.
        #[serde(default)]
        model: String,
        #[serde(default)]
        models: Vec<String>,
    },
    /// The turn was stopped before it finished. Sent instead of `Done`, so a
    /// client waiting on one of them is never left waiting.
    Cancelled,
    /// A terminal failure; ordinary Error events may only reject a setting.
    Failed {
        message: String,
    },
    /// A step of the turn, as it begins: a window showing only that something
    /// is happening cannot say how much of the budget is left, and a turn at
    /// step 190 of 200 is about to stop whatever it is in the middle of.
    Step {
        at: u32,
        of: u32,
    },
    Done {
        /// The final answer, distinct from intermediate streamed text.
        #[serde(default)]
        reply: Option<String>,
        steps: u32,
        input_tokens: u32,
        output_tokens: u32,
        delegated: Vec<String>,
        compactions: u32,
        #[serde(default)]
        decisions: Vec<String>,
        #[serde(default)]
        open_questions: Vec<String>,
        /// What the turn wrote, workspace-relative. A turn that says it has
        /// done the work and one that has done it read the same from outside.
        #[serde(default)]
        files_changed: Vec<String>,
        /// Why it ended. A turn that ran out of steps and one that finished
        /// read the same without it, and they are not the same thing to
        /// whoever asked for the work.
        /// `already_admitted` acknowledges an ID retry without running a turn;
        /// its zero counters are not the original turn's outcome.
        #[serde(default)]
        stopped: String,
    },
    Error {
        message: String,
    },
}

/// Server-pushed events over the websocket.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ServerEvent {
    /// A new entry landed in a session log.
    Event {
        session: String,
        seq: u64,
        kind: String,
        label: String,
    },
    /// Long-running maintenance progress, so a big prune is not a frozen UI —
    /// the shape of failure where a backup runs past the gateway timeout and the
    /// user is told it failed while it is still working.
    Progress {
        job: String,
        done: u64,
        total: Option<u64>,
        message: String,
    },
    Done {
        job: String,
        ok: bool,
        message: String,
    },
}
