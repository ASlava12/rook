//! The agent loop.
//!
//! This module owns the public turn API and step ordering. Private modules own
//! admission and closing (`lifecycle`), provider streaming (`stream`), context
//! construction (`prompt`, `history`, `budget`, `compaction`), tool execution
//! (`tools`, `effects`, `tool_catalog`), delegation, checks, setup and output.
//! All front ends still drive the same loop; splitting its responsibilities
//! does not introduce another execution path.
//!
//! Deliberately small, across all of them. Everything that varies — the model,
//! the tools, the skills — is behind a trait or a data structure, so the loop
//! itself stays something a person can read in one sitting and reason about.
//!
//! Two behaviours are built in rather than bolted on:
//!
//! * **Progressive disclosure.** The system prompt carries skill *cards* and
//!   tool *stubs*. A skill's body arrives only when the model asks for it via
//!   `load_skill`, so a library of a hundred skills costs a few hundred tokens
//!   a turn instead of tens of thousands. A tool stub keeps every argument's
//!   name and type and drops only the prose around them — a tool advertised
//!   without its shape cannot be called at all.
//! * **Compaction before overflow.** The budget is checked before each request.
//!   An agent that discovers the limit by being rejected has already lost the
//!   turn, and usually the task with it.

mod acp;
mod acp_tools;
mod budget;
mod build_notes;
mod capabilities;
mod checker_history;
mod checks;
pub(crate) use checks::verdict_in as evidence_verdict;
mod compaction;
mod composite;
mod defer;
mod delegation;
mod delegation_progress;
mod effects;
mod followups;
pub(crate) mod history;
mod lifecycle;
mod mcp_input;
pub(crate) mod messaging;
pub use messaging::TeamMonitor;
mod local_coder;
pub mod observe;
mod output;
mod private_input;
mod prompt;
mod remote;
mod repetition;
pub(crate) mod request_reader;
mod review;
mod routing;
mod scope;
mod setup;
mod stream;
mod team;
mod tool_catalog;
mod tool_cycles;
mod tools;

pub use budget::stateless_output_limit;
use budget::{cacheable, fit_tool_results, images_in, measure, prepare_request};
use compaction::TOO_MUCH_COMPACTION;
use delegation::{Nursery, drain_uncollected};
use effects::CHANGES_FILES;
use history::with_thinking;
use setup::Fetching;

use futures_util::StreamExt;
use rook_llm::{Assembler, Delta, Message, Provider, Role};
use rook_store::EventKind;
use rook_tools::policy::{Approver, Policy, Stance, Unattended};
use rook_tools::{ToolBox, ToolContext};
use serde::{Deserialize, Serialize};
use std::borrow::Cow;

use std::path::Path;

use crate::config::Config;
use crate::context::ContextBudget;
use crate::error::{CoreError, Result};
use crate::hooks::Hooks;
use crate::service::Rook;

/// Hand a loop the long-lived parts the front end owns.
///
/// A new `AgentLoop` is built for every turn and these are not, so what a turn
/// inherits is one question — and it was being answered separately by the CLI,
/// the TUI, the daemon and the editor bridge. Whatever is added here reaches all
/// four; three of four is how a capability quietly goes missing from one.
pub fn equip(
    agent: &mut AgentLoop<'_>,
    servers: std::sync::Arc<crate::lsp::Servers>,
    mcp: &crate::McpSession,
    jobs: std::sync::Arc<rook_tools::jobs::Jobs>,
) {
    agent.servers = servers.clone();
    crate::lsp::register(&mut agent.tools, servers);
    agent.tools.register_mcp_catalog(mcp.servers(), agent.rook.config.mcp_catalog);
    // Registered only where there is a registry behind it, the way `ask` is
    // registered only where somebody can answer.
    agent.tools.register(std::sync::Arc::new(rook_tools::jobs::JobTool));
    agent.tool_ctx.jobs = Some(jobs);
}

/// Build the registry of commands left running.
///
/// Exposed for the same reason as [`policy_for`]: it belongs to the front end,
/// and one built per turn would kill everything in it between one turn and the
/// next — which is every background command there is.
pub fn jobs_for(config: &Config) -> std::sync::Arc<rook_tools::jobs::Jobs> {
    std::sync::Arc::new(rook_tools::jobs::Jobs::new(
        config.sandbox.max_background_jobs,
        config.sandbox.max_output_bytes,
    ))
}

/// Build the language-server pool from configuration.
///
/// Exposed for the same reason as [`policy_for`], and more urgently: a pool
/// dropped at the end of a turn takes its running servers with it, and
/// rust-analyzer spends seconds indexing the workspace every time it starts.
pub fn servers_for(config: &Config, workspace: &Path) -> std::sync::Arc<crate::lsp::Servers> {
    if config.execution_environment.native_workspace || config.sandbox.network_policy.enabled {
        return crate::lsp::Servers::new(Vec::new(), workspace);
    }
    crate::lsp::Servers::new(crate::lsp::for_workspace(config, workspace), workspace)
}

/// What the file and command tools are bounded by, from configuration.
///
/// Exposed for the same reason as [`policy_for`]: a turn is not the only thing
/// that runs a tool. `rook mcp serve` runs them for somebody else's client, and
/// two places deciding separately what a tool may write to is how one of them
/// ends up with a boundary the other does not have.
///
/// Configuration and a directory rather than the engine, because that is all it
/// ever read — and `mcp serve` has the first two without opening the store,
/// which is what lets it run beside a daemon that is holding it.
pub fn tool_context(config: &Config, workspace: &Path, output_dir: &Path) -> ToolContext {
    let sandbox = &config.sandbox;
    let mut ctx = ToolContext::new(workspace.to_path_buf());
    ctx.max_output_bytes = sandbox.max_output_bytes;
    ctx.documents = config.documents.clone();
    ctx.command_timeout = std::time::Duration::from_secs(sandbox.command_timeout_secs);
    ctx.allow_outside_workspace = sandbox.allow_outside_workspace;
    ctx.isolate = sandbox.isolate;
    ctx.isolation.network = sandbox.network;
    ctx.isolation.network_policy = sandbox.network_policy.clone();
    // Every project's transcripts, checkpoints and memory live under here, so
    // a command run for one project has no business reading another's — and
    // with the network on, reading is the whole of what an exfiltration needs.
    ctx.isolation.unreadable = vec![crate::paths::home()];
    ctx.isolation.scratch.extend(sandbox.writable.iter().map(|dir| match dir.strip_prefix("~/") {
        Some(rest) => crate::paths::user_home().join(rest),
        None => std::path::PathBuf::from(dir),
    }));
    // Outside the workspace on purpose: it is the agent's record of a command,
    // not a file of the project's, and a checkpoint should not capture it.
    ctx.spill_dir = Some(output_dir.to_path_buf());
    ctx.max_spill_bytes = sandbox.max_spill_bytes;
    ctx.max_files_searched = sandbox.max_files_searched;
    ctx.execution = Some(std::sync::Arc::new(rook_tools::environments::Context {
        settings: config.execution_environment.clone(),
        pool: Default::default(),
        state_root: output_dir.to_path_buf(),
    }));
    ctx
}

/// What the user said while a turn was running.
///
/// A turn is not a wall: somebody watching one go the wrong way should be able
/// to say so without killing it and starting over. What they type is carried
/// here and given to the model at the next step, which is the one place it can
/// go — between an assistant's tool call and its result, no dialect accepts a
/// user message.
#[derive(Default)]
pub struct Interjections(std::sync::Mutex<Vec<String>>);

impl Interjections {
    pub fn say(&self, text: &str) {
        if !text.trim().is_empty() {
            self.0.lock().unwrap_or_else(|e| e.into_inner()).push(text.trim().to_string());
        }
    }

    pub fn take(&self) -> Vec<String> {
        std::mem::take(&mut *self.0.lock().unwrap_or_else(|e| e.into_inner()))
    }

    /// A short UI hint for input held before the first session ID arrives.
    /// The full pending text stays in the existing queue.
    pub fn preview(&self) -> Option<(usize, String)> {
        let pending = self.0.lock().unwrap_or_else(|e| e.into_inner());
        let first = pending.first()?;
        Some((
            pending.len(),
            first.chars().take(160).map(|ch| if ch.is_control() { ' ' } else { ch }).collect(),
        ))
    }
}

/// Whether a turn ended because it was done.
///
/// `max_steps` and `max_tokens` are a turn that stopped, not one that finished,
/// and the difference is the whole of what a parent needs to know about a
/// sub-task it did not watch.
pub fn finished(stopped: &str) -> bool {
    matches!(stopped, "end_turn" | "stop")
}

/// What to tell a person about a turn that stopped rather than finished, and
/// nothing when it finished.
///
/// One sentence for every front end: `rook run` said it and the windows said
/// only how many steps had run, which reads exactly like a turn that decided
/// it was done.
/// What a turn stopped at a limit is asked when somebody says to carry on.
///
/// A limit is not a verdict on the task, and everything the turn did is in the
/// session — so the useful thing is not to start again but to go on. Said
/// explicitly, because a model handed a fresh prompt in a session it has
/// already worked in will redo the reading it did in the first ten steps: what
/// it is told here is where it stands, not what to do.
/// Whether what was typed means "carry on" rather than being a prompt.
///
/// One function because three front ends ask it and a fourth spelling known to
/// only two of them is a command that works in some windows.
pub fn carrying_on(typed: &str) -> bool {
    matches!(typed.trim(), "/continue" | "/go on" | "/carry on")
}

// Keep this value stable for resumed chat submission receipts. History renders the current guidance.
pub const CARRY_ON: &str = "The previous turn stopped at a limit rather than because the work was \
    done. Everything it read, ran and changed is above, in this same session. Carry on from where \
    it stopped: do not start again, and do not redo what has already been done. If you are stopped \
    again, end by saying plainly what is left, so the next turn starts from there.";

pub fn why_it_stopped(stopped: &str) -> Option<String> {
    if finished(stopped) {
        return None;
    }
    Some(match stopped {
        // Every limit says the same third thing, because it is the answer more
        // often than either of the others: what ran out is a turn, not the
        // task, and what the turn did is still in the session.
        "max_steps" => carry_on("the step limit", "`[agent] max_steps`"),
        "budget" => carry_on("the spend limit", "`[agent] max_turn_tokens`"),
        "time" => carry_on("the time limit", "`[agent] max_turn_secs`"),
        "incomplete" => {
            "the model stopped before completing the next action; `/continue` resumes the task".into()
        }
        "completion_unchecked" => {
            "could not determine whether the model finished; `/continue` resumes the task".into()
        }
        "goal_unresolved" => "the goal check remains unresolved; `/continue` resumes the task".into(),
        "work_deferred" => "the managed checkpoint is saved; continuation is scheduled and remains subject to the goal budget and user controls".into(),
        "work_blocked" => "the managed checkpoint is saved and blocked until the user explicitly resumes it".into(),
        "work_queued" => "the goal is queued until executor capacity is available".into(),
        "recovery" => "an interrupted operation has an unknown result; inspect `/recovery` and record what you checked before changes resume".into(),
        "blocked" => "the model reported a refusal or blocker; the task remains incomplete".into(),
        other => format!("the turn ended as {other:?} rather than finishing"),
    })
}

fn carry_on(limit: &str, knob: &str) -> String {
    format!("stopped at {limit} — `/continue` carries on with a fresh one, or raise {knob}")
}

/// Build the approval policy from configuration.
///
/// Exposed because "allow this for the rest of the run" has to outlive a single
/// turn: an interactive front end builds one policy for the session and hands it
/// to every loop, or the user is asked again the moment they said not to be.
pub fn policy_for(config: &Config) -> std::sync::Arc<Policy> {
    let sandbox = &config.sandbox;
    let (policy, unusable) = Policy::compile(sandbox.stance, &sandbox.allow, &sandbox.ask, &sandbox.deny);
    for error in unusable {
        tracing::warn!("ignoring unusable sandbox rule: {error}");
    }
    std::sync::Arc::new(policy)
}

impl TurnOutcome {
    /// What a turn changed about what the agent believes, for the same line
    /// that reports what it changed on disk. Empty when it changed nothing.
    pub fn memory_note(&self) -> Option<String> {
        let mut said = Vec::new();
        for text in &self.facts_learned {
            said.push(format!("remembered: {text}"));
        }
        for text in &self.facts_forgotten {
            said.push(format!("forgot: {text}"));
        }
        (!said.is_empty()).then(|| said.join("\n"))
    }

    pub fn changed_note(&self) -> Option<String> {
        changed_note(&self.files_changed)
    }
}

/// What was written, for a person reading the end of a turn.
///
/// Bounded in the saying, not in the record: a refactor across forty files has
/// forty of them in `files_changed`, and one line about it here. A free
/// function as well as a method because a window watching a turn the daemon is
/// running has the list and not the outcome, and two renderings of one thing
/// are two answers waiting to differ.
pub fn changed_note(files: &[String]) -> Option<String> {
    const NAMED: usize = 5;
    let named: Vec<&str> = files.iter().take(NAMED).map(String::as_str).collect();
    let more = files.len().saturating_sub(NAMED);
    match (files.len(), more) {
        (0, _) => None,
        (1, _) => Some(format!("wrote {}", named[0])),
        (n, 0) => Some(format!("wrote {n} files: {}", named.join(", "))),
        (n, more) => Some(format!("wrote {n} files: {}, and {more} more", named.join(", "))),
    }
}

/// The loop's own tools that change something, and are therefore not offered to
/// a checker. `delegate` is here because a checker that can start an agent with
/// the writing tools has not been stopped from writing, only from doing it
/// itself.
const CHANGES_THINGS: &[&str] = &[
    REQUEST_SECRET,
    WRITE_SKILL,
    FIND_SKILL,
    REMEMBER,
    FORGET,
    DELEGATE,
    crate::composite_recipes::TOOL,
    SUBAGENTS,
    messaging::TOOL,
    team::TOOL,
    crate::remote_agents::TOOL,
    STANCE,
    VERIFY,
    crate::worktrees::TOOL,
    crate::review::TOOL,
    crate::work::managed::deferred::TOOL,
    crate::work::managed::blocked::TOOL,
];

/// What a turn reports as it goes.
///
/// Stream deltas, and what only the loop knows: the provider's stream ends when
/// the model stops asking for a tool, not when the tool has run. A front end
/// with only the deltas shows every call as still working.
#[derive(Clone, Copy)]
pub enum Progress<'a> {
    /// Attributed saved display state; never a model delta or permission.
    ExtensionUi(&'a rook_proto::ChatEvent),
    /// The execution receipt that owns this top-level ordinary turn.
    Turn {
        id: &'a str,
    },
    /// The caller's ordinary prompt is durable; leaving its observer is safe.
    PromptAdmitted {
        id: &'a str,
        turn: &'a str,
    },
    /// A new queued turn starts on the same live observer and control channel.
    FollowUp {
        id: &'a str,
    },
    Delta(&'a Delta),
    ToolDone {
        name: &'a str,
        failed: bool,
        /// Exact result in this session, available before observers are notified.
        result_seq: Option<u64>,
    },
    /// One delegated sub-task finished. They run concurrently and the parent
    /// waits for all of them, so without this a delegation is minutes of
    /// silence that cannot be told from a hang.
    Delegated {
        task: &'a str,
        done: usize,
        total: usize,
    },
    /// A sub-task called a tool. Several run at once, so which one is said
    /// alongside: without this a delegation that takes minutes shows a counter
    /// that does not move, which reads the same as a hang.
    ///
    /// A number rather than the task, and a phrase rather than a tool's name.
    /// It used to be `    {task}: {tool}`, with the task cut to forty-eight
    /// characters — `Find regressions and new defects in the veil-nod:
    /// write_file`, which reads as a sentence that has gone wrong rather than
    /// as a thing being done. The task each number stands for is in the
    /// transcript and in the calls pane; what a person watching four of these
    /// wants from this line is that they are moving, and on what.
    Delegating {
        at: usize,
        doing: &'a str,
    },
    /// A call that is taking a while, saying what is happening while it does.
    ///
    /// A long command and a wedged one are the same await from outside and drew
    /// the same unchanging line. The tool is the only thing that knows which —
    /// how long it has been running, and how long since it printed anything —
    /// and this is where it says so.
    Working {
        call: &'a str,
        said: &'a str,
    },
    /// A step of the turn, as it begins. What a person watching wants to know
    /// is not only that it is still going but how much of the budget is left:
    /// a turn at step 190 of 200 is about to stop whatever it is in the middle
    /// of, and that is worth knowing before it does.
    Step {
        at: u32,
        of: u32,
    },
    /// Current main conversation, independently of cumulative spend on this
    /// turn, delegates and completion checks. Uses the compaction estimator,
    /// anchored to trustworthy provider counts when available.
    Context {
        used: usize,
        size: usize,
    },
    /// What the turn has spent, after each reply from the model. A turn that
    /// runs for minutes across a dozen steps otherwise shows no cost at all
    /// until it is over and the number can no longer change a decision.
    Spent {
        input: u32,
        output: u32,
        cached: u32,
    },
    /// Something the person said while the turn ran, at the moment the turn
    /// takes it up.
    ///
    /// Said once it is in the request rather than when it was typed, because
    /// those are different moments and only the second one is news. A window
    /// that says "the turn will see this" and never says more leaves the person
    /// watching a queue they cannot see the end of — and a model's request is
    /// already sent when they type, so the wait is real and worth marking the
    /// end of.
    Heard {
        text: &'a str,
        receipt: Option<&'a rook_proto::queue::Notice>,
    },
    /// The model has been asked and has not begun to answer.
    ///
    /// The last silence in a turn with no account of itself. A tool that takes
    /// a while says so, a sub-agent says so, a step says which it is — and then
    /// the request goes out and nothing is heard until the first token, which
    /// on a local model reading a full context is a quarter of an hour by
    /// design. Watching that, a working agent and a dead tunnel are the same
    /// blank screen, and it was read as the second for weeks.
    ///
    /// `patience` is how long this wait may last, so the line answers the
    /// question that follows it: whether to keep waiting or go and look.
    Waiting {
        secs: u64,
        patience: u64,
    },
    ProviderWait {
        wait: Option<rook_proto::activity::ProviderWait>,
    },
}

/// How long a wait for the model may go unmentioned. An ordinary answer begins
/// before this and a line about it would be noise.
const SAY_IT_WAITS_AFTER: std::time::Duration = std::time::Duration::from_secs(20);
/// And how often after that — often enough to be a sign of life, rare enough
/// that a quarter of an hour of prefill is thirty lines and not seven hundred.
const SAY_IT_STILL_WAITS_EVERY: std::time::Duration = std::time::Duration::from_secs(30);

/// Wait for something, saying how long it has been waiting while it waits.
///
/// The same shape a long tool call already uses, for the one wait that had no
/// voice: the model's. First after twenty seconds, because an ordinary answer
/// begins before that and a line about it would be noise; then every half
/// minute, which is often enough to be a sign of life and rare enough to read.
async fn saying_it_waits<T>(
    working: impl std::future::Future<Output = T>,
    patience: std::time::Duration,
    mut on_progress: impl FnMut(Progress<'_>),
) -> T {
    // The runtime's clock rather than the system's: it is the one the timer
    // beside it runs on, so the two cannot disagree — and a test can hold it
    // still rather than waiting out half a minute to watch this work.
    let started = tokio::time::Instant::now();
    tokio::pin!(working);
    let mut saying =
        tokio::time::interval_at(tokio::time::Instant::now() + SAY_IT_WAITS_AFTER, SAY_IT_STILL_WAITS_EVERY);
    loop {
        tokio::select! {
            // So a wait that ends on the tick is reported as over rather than
            // as still going.
            biased;
            done = &mut working => return done,
            _ = saying.tick() => on_progress(Progress::Waiting {
                secs: started.elapsed().as_secs(),
                patience: patience.as_secs(),
            }),
        }
    }
}

/// Pseudo-tools: implemented by the loop rather than the toolbox, because they
/// need the agent's own state.
pub const LOAD_SKILL: &str = "load_skill";
pub const WRITE_SKILL: &str = "write_skill";
pub const FIND_SKILL: &str = "find_skill";
pub const REMEMBER: &str = "remember";
pub const FORGET: &str = "forget";
pub const RECALL: &str = "recall";
pub const DELEGATE: &str = "delegate";
/// Available for per-request and session plans. The default is a line in the
/// prompt and no bookkeeping (ADR-0010).
pub const PLAN: &str = "plan";
pub const STANCE: &str = "stance";
pub const SUBAGENTS: &str = "subagents";
pub const VERIFY: &str = "verify";
pub const DOCS: &str = "docs";
pub const REQUEST_SECRET: &str = "request_secret";

/// How deep delegation may nest. One level of sub-delegation is useful for
/// splitting a task; beyond that the token cost compounds faster than the work
/// gets done.
pub const MAX_DEPTH: u32 = 2;

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct TurnOutcome {
    pub steps: u32,
    pub stopped: String,
    pub reply: String,
    pub input_tokens: u32,
    pub output_tokens: u32,
    /// Input tokens served from the prompt cache instead of reprocessed.
    pub cached_tokens: u32,
    pub tools_called: Vec<String>,
    pub skills_loaded: Vec<String>,
    pub skills_written: Vec<String>,
    /// What the agent remembered, as text: the id is for `memory rm`, this is
    /// for a person reading what a turn did.
    pub facts_learned: Vec<String>,
    /// Facts the agent dropped. Reported beside what it learnt, because an
    /// agent quietly removing what it was told to remember is the same failure
    /// as one quietly remembering something nobody can see.
    pub facts_forgotten: Vec<String>,
    /// What this turn wrote, as workspace-relative paths. A turn that says it
    /// has done the work and a turn that has done it read the same from the
    /// outside — which is a question a person asked here, two and a half hours
    /// into one that had written nothing.
    #[serde(default)]
    pub files_changed: Vec<String>,
    /// Sessions of sub-agents this turn ran, for reading their detail later.
    pub delegated: Vec<String>,
    pub compactions: u32,
    /// Settled by somebody during the turn — a refusal, a stance granted.
    #[serde(default)]
    pub decisions: Vec<String>,
    /// Waiting for somebody: what nobody was there to approve, a goal check that
    /// could not settle. Told apart from decisions because they are different
    /// things to read at the end of a run one was not watching.
    #[serde(default)]
    pub open_questions: Vec<String>,
}

/// What a turn has to tell the person at the end, by what it is.
enum Reported {
    Decision(String),
    Open(String),
}

pub type FollowUpModel<'a> =
    dyn Fn() -> Result<(std::sync::Arc<dyn Provider>, rook_llm::Effort)> + Send + Sync + 'a;

pub struct AgentLoop<'a> {
    model_call_budget: std::sync::Arc<crate::model_calls::Budget>,
    retry_status: tokio::sync::watch::Sender<Option<rook_proto::activity::ProviderWait>>,
    execution: Option<std::sync::Weak<crate::execution::Journal>>,
    reserved_execution: Option<std::sync::Arc<crate::execution::Journal>>,
    /// Socket admission receipt for this top-level prompt only. Follow-ups
    /// build a fresh loop and never inherit its caller identity.
    pub submission_key: Option<String>,
    /// Request a fresh checklist for this loop only. Saved tool results remain
    /// available in history without replacing the session-wide plan.
    pub turn_checklist: bool,
    /// Enable a shared, ephemeral task board for this native turn family.
    pub team_tasks: bool,
    /// Optional session-local board name. Only the root selects the durable board.
    pub team_name: Option<String>,
    /// Route a single explicit user assignment to a native child on the named board.
    pub direct_role: Option<String>,
    role_context: Option<String>,
    pub team_monitor: Option<TeamMonitor>,
    /// Connection-scoped observation, inherited by children and follow-ups.
    /// Delivery must remain bounded and must not wait while an engine lock is held.
    pub observer: Option<std::sync::Arc<dyn observe::Observer>>,
    launched_job: std::sync::Mutex<Option<String>>,
    build_note_errors: std::sync::Mutex<std::collections::BTreeSet<String>>,
    tool_execution_uncertain: std::sync::atomic::AtomicBool,
    tool_cycles: std::sync::Mutex<Option<tool_cycles::Guard>>,
    tool_cycle_outcome: std::sync::Mutex<Option<[u8; 32]>>,
    pub(crate) managed_iteration: bool,
    pub(crate) recovered_effects: std::collections::BTreeMap<String, u64>,
    fresh_cycle_instruction: bool,
    pub options: rook_proto::TurnOptions,
    effective_options: Option<rook_proto::TurnOptions>,
    // Delegation validates only the bounded, redacted JSON delivered to its parent.
    delegated_result_contract: bool,
    recipe_skill: Option<String>,
    equipment: crate::recipes::Equipment,
    composite_cost_unknown: std::sync::Arc<std::sync::atomic::AtomicBool>,
    prepared_recipe: Option<crate::recipes::Prepared>,
    pub(crate) scheduled_log: Option<String>,
    pub(crate) model_log_path: Option<String>,
    external_executor: Option<String>,
    external_context: Option<String>,
    selected_recipe:
        Option<(std::sync::Arc<crate::recipes::Frozen>, std::collections::BTreeMap<String, String>)>,
    recipe_output: bool,
    pub rook: &'a Rook,
    /// Shared rather than owned so a delegated child can reuse the connection
    /// instead of building a second HTTP client per sub-task.
    pub provider: std::sync::Arc<dyn Provider>,
    routing: Option<(String, String)>,
    routed: bool,
    routing_target: Option<std::sync::Arc<dyn Provider>>,
    routing_guard_reported: bool,
    routing_invalid: bool,
    /// Resolve frontend settings at the next turn, never during a model request.
    pub followup_model: Option<std::sync::Arc<FollowUpModel<'a>>>,
    pub tools: ToolBox,
    pub tool_ctx: ToolContext,
    pub session: u128,
    pub policy: std::sync::Arc<Policy>,
    /// The secrets this machine holds, and what has been handed to a tool this
    /// turn. Per turn on purpose: a value resolved for one turn is not in
    /// memory for the next, and the loop is rebuilt for every turn.
    vault: std::sync::Arc<crate::secrets::Vault>,
    pub hooks: std::sync::Arc<Hooks>,
    pub servers: std::sync::Arc<crate::lsp::Servers>,
    /// Who condenses a span when the context fills. `None` builds it from
    /// `[agent] compaction_model`, or uses the provider doing the work when
    /// that is empty — a front end or a test can hand one in instead.
    pub summariser: Option<std::sync::Arc<dyn Provider>>,
    /// What the `session_start` hooks contributed, computed once.
    session_context: std::sync::Mutex<Option<String>>,
    prompt_context: Option<String>,
    /// Where this turn's events begin, so what the goal check is shown is this
    /// turn and not the session. Set when the prompt is logged; zero until
    /// then, which is a whole session and is what a loop that has not run yet
    /// should say.
    began_at_seq: u64,
    // None until a pre-dispatch file refusal. Count only refusals that
    // contributed a name to TurnOutcome::tools_called.
    denied_writes: std::sync::Mutex<Option<usize>>,
    // In-memory lineage of this live delegation only. Never infer ancestry
    // from a copied transcript, a session fork or an independent verifier.
    refusal_ancestors: Vec<u128>,
    unapplied_edits: std::sync::atomic::AtomicUsize,
    continued_request: Option<std::sync::Arc<crate::execution::ContinuedRequest>>,
    /// A language server being fetched while the turn runs. It is a minute of
    /// npm or a release download, it serves from the next session on, and it
    /// used to be paid for before the first request — a person's first turn in
    /// a new project sat silent while it downloaded something that turn could
    /// not use.
    installing: std::sync::Mutex<Option<Fetching>>,
    /// Every file this turn has written, workspace-relative. Collected here
    /// because the writing happens inside a call whose only answer is the
    /// text the model sees.
    wrote_paths: std::sync::Mutex<std::collections::BTreeSet<String>>,
    /// Claims this turn has already checked that failed, and what it had
    /// written when they did.
    ///
    /// So that a claim which fails, and then holds once the turn has rewritten
    /// the thing it was about, is not reported as verified. The instruction not
    /// to do that is already on a failing result and a three-billion-parameter
    /// model read it and did it anyway — twice, in the same recorded run — so
    /// what is needed here is a fact the loop holds rather than a sentence the
    /// model weighs.
    failed_claims: std::sync::Mutex<std::collections::HashMap<String, std::collections::BTreeSet<String>>>,
    /// What a language server said about a file before this turn last wrote
    /// to it. A write is answered with what it broke; everything already wrong
    /// in somebody's file is not this call's news, and on every write it is
    /// noise.
    problems_before: std::sync::Mutex<std::collections::HashMap<std::path::PathBuf, Vec<String>>>,
    /// Collected where refusals happen, which has no `outcome` in hand, and
    /// moved into it when the turn ends.
    reported: std::sync::Mutex<Vec<Reported>>,
    /// Whoever can answer a question, when somebody can. Kept as well as
    /// registered as a tool, because the loop has questions of its own.
    asker: Option<std::sync::Arc<dyn rook_tools::ask::Asker>>,
    /// Consulted whenever the policy says to ask. Refuses by default, so an
    /// unattended run cannot silently do something nobody reviewed.
    pub approver: std::sync::Arc<dyn Approver>,
    /// What the user said while the turn was running, if a front end can take
    /// it. Shared rather than owned because a loop is built per turn and this
    /// has to outlive one.
    pub interjections: std::sync::Arc<Interjections>,
    /// A durable run supplies corrections at the same safe boundaries as chat.
    pub managed_work: Option<rook_proto::work::RunIdentity>,
    pub(crate) managed_control_revision: Option<u64>,
    pub depth: u32,
    pub max_steps: u32,
    /// What is left of the turn's allowance, in tokens, its sub-agents
    /// included. A child is given the remainder rather than a fresh one, which
    /// is the whole point: `max_steps` is inherited whole, so nine errands are
    /// nine times the bound, and this is the bound that cannot be multiplied.
    /// 0 lifts it.
    pub max_turn_tokens: u64,
    /// How long this turn may run. 0 lifts it.
    pub max_turn_secs: u64,
    /// The moment this turn stops, set when it starts and inherited by every
    /// sub-agent unchanged.
    ///
    /// An instant rather than a duration, because sub-agents run at the same
    /// time: they finish by the moment the turn does, and a duration each would
    /// be the multiplication that made the step budget useless.
    by: Option<std::time::Instant>,
    pub effort: rook_llm::Effort,
    budget: ContextBudget,
    unconfirmed_live_window: bool,
    /// Sub-agents started so far, shared with every child so one that delegates
    /// again is charged to the turn that began it rather than being handed a
    /// fresh allowance at each level.
    spawned: std::sync::Arc<std::sync::atomic::AtomicUsize>,
    mailboxes: std::sync::Arc<messaging::Mailboxes>,
    mailbox_parent: Option<u128>,
    remote_tasks: std::sync::Arc<std::sync::Mutex<remote::Tasks>>,
    /// This loop is checking somebody else's claim, and may not change anything.
    ///
    /// Taking the writing tools out of the toolbox is not enough on its own: the
    /// loop adds six of its own that the toolbox never held, and two of them —
    /// writing a skill, and delegating to an agent that can write — are ways
    /// round the very restriction.
    scope: scope::Scope,
    checking: bool,
    checker_evidence: Option<checks::GoalEvidence>,
    review_only: bool,
}

impl<'a> AgentLoop<'a> {
    fn raise_output(&self, raised: &mut Option<u32>, output_budget: u32) -> crate::Result<()> {
        if self.rook.config.agent.auto_max_output_tokens && raised.is_none() {
            let cap = output_budget.saturating_mul(2).min(65536);
            if cap > self.room_for_output(usize::MAX, 0)? {
                *raised = Some(cap);
                let note = format!(
                    "Auto · max_output_tokens {output_budget} → {cap} for this turn, subject to available context"
                );
                self.rook.log(self.session, EventKind::Note, "auto", &note)?;
                self.report(Reported::Open(note));
            }
        }
        Ok(())
    }

    fn inherit_recording(&self, child: &mut AgentLoop<'a>) {
        child.model_call_budget = self.model_call_budget.clone();
        child.options.record_model_calls = Some(
            self.turn_options().record_model_calls.unwrap_or(self.rook.config.telemetry.model_calls.enabled),
        );
    }

    fn attempt_observer(
        &self,
        purpose: crate::model_route::Purpose,
    ) -> std::sync::Arc<dyn rook_llm::AttemptObserver> {
        self.observed_attempt(purpose).0
    }

    fn observed_attempt(
        &self,
        purpose: crate::model_route::Purpose,
    ) -> (std::sync::Arc<dyn rook_llm::AttemptObserver>, std::sync::Arc<crate::model_attempt::Observer>) {
        let receipt = crate::model_attempt::observer_with_capture(
            self.rook,
            self.session,
            self.vault.clone(),
            purpose,
            std::sync::Arc::new(crate::model_route::Prices::new(&self.rook.config)),
            Some(self.model_call_budget.clone()),
            self.turn_options().record_model_calls,
        );
        let observer =
            observe::model(receipt.clone(), self.observer.clone(), self.session, self.retry_status.clone());
        (observer, receipt)
    }

    pub fn new(rook: &'a Rook, provider: std::sync::Arc<dyn Provider>, session: u128) -> Self {
        let mut tool_ctx = tool_context(&rook.config, &rook.workspace, &rook.output_dir);
        tool_ctx.session = Some(session);

        // No language servers until a front end hands them over with `equip`.
        // A loop is rebuilt for every turn, so a pool built here is rebuilt with
        // it — and worse, the tools registered from it hold that pool, so what
        // `equip` set afterwards was never what answered. A workspace with no
        // Rust in it was offered rust-analyzer for exactly this reason.
        let servers = crate::lsp::Servers::new(Vec::new(), &rook.workspace);
        let mut tools = ToolBox::standard();
        if rook.config.execution_environment.native_workspace {
            tools = tools.without(&[
                "read_file",
                "write_file",
                "edit_file",
                "delete_file",
                "move_file",
                "list_dir",
                "search",
                rook_tools::project_graph::NAME,
                "run_command",
                "crate_api",
                "read_pdf",
            ]);
            tools.register(std::sync::Arc::new(rook_tools::environments::native::NativeWorkspace));
        } else {
            tools = tools.without(&[rook_tools::project_graph::NAME]);
            let sandbox = &rook.config.sandbox;
            tools.register(std::sync::Arc::new(rook_tools::project_graph::ProjectGraph::configured(
                rook.project_graph.clone(),
                &rook.config.project_graph,
                &rook.config.proxy.for_models(),
                sandbox.network && !sandbox.network_policy.enabled,
            )));
        }
        crate::browser::register(&mut tools, rook, session);
        // Registered rather than gated at the call: a tool the agent is never
        // shown is one it cannot decide to try, and off is the default because
        // this agent's point is that it runs here.
        if rook.config.web.enabled {
            let patience = std::time::Duration::from_secs(rook.config.web.timeout_secs);
            let through = rook.config.proxy.for_web();
            match rook_tools::web::Fetch::new(patience, &through) {
                Ok(fetch) => tools.register(std::sync::Arc::new(fetch)),
                Err(e) => tracing::warn!("web is enabled but unusable: {e}"),
            }
            // Only when an engine is named and usable. Offering a search that
            // fails on its first call teaches the model to stop asking, which is
            // worse than never having offered it.
            let engine = rook_tools::web::Engine::named(&rook.config.web.search, &rook.config.web.search_url);
            if let Some(engine) = engine
                && let Ok(search) = rook_tools::web::Search::new(engine, patience, &through)
            {
                tools.register(std::sync::Arc::new(search));
            }
        }

        // Read once per turn. A machine with no secrets file gets an empty one,
        // which answers every name with "no such secret" and costs nothing.
        let vault = std::sync::Arc::new(crate::secrets::Vault::load().unwrap_or_else(|e| {
            tracing::warn!("secrets are unreadable, so none are offered: {e}");
            crate::secrets::Vault::empty()
        }));
        provider.visit_connection_secrets(&mut |value| vault.also_hide(value));
        tool_ctx.secrets = Some(vault.clone());
        tool_ctx.execution = Some(std::sync::Arc::new(rook_tools::environments::Context {
            settings: rook.config.execution_environment.clone(),
            pool: rook.execution_environments.clone(),
            state_root: rook.output_dir.clone(),
        }));

        let (hooks, bad_hooks) = Hooks::compile(&rook.config.hooks);
        for error in bad_hooks {
            tracing::warn!("ignoring unusable hook matcher: {error}");
        }

        let window = rook.window_to_budget(provider.as_ref());
        let budget = crate::compaction_policy::budget(&rook.config, provider.configured_source(), window);
        let (routing, routing_invalid) = routing::settings(provider.as_ref());
        Self {
            model_call_budget: crate::model_calls::Budget::new(rook.config.telemetry.model_calls),
            execution: None,
            retry_status: tokio::sync::watch::channel(None).0,
            reserved_execution: None,
            submission_key: None,
            turn_checklist: false,
            team_tasks: false,
            team_name: None,
            direct_role: None,
            role_context: None,
            team_monitor: None,
            observer: None,
            launched_job: Default::default(),
            build_note_errors: Default::default(),
            tool_execution_uncertain: Default::default(),
            tool_cycles: Default::default(),
            tool_cycle_outcome: Default::default(),
            managed_iteration: false,
            recovered_effects: Default::default(),
            fresh_cycle_instruction: false,
            options: Default::default(),
            effective_options: None,
            delegated_result_contract: false,
            recipe_skill: None,
            equipment: Default::default(),
            composite_cost_unknown: Default::default(),
            scheduled_log: None,
            model_log_path: None,
            external_executor: None,
            external_context: None,
            prepared_recipe: None,
            selected_recipe: None,
            recipe_output: false,
            rook,
            routing,
            routed: false,
            routing_target: None,
            routing_guard_reported: false,
            routing_invalid,
            provider,
            followup_model: None,
            tools,
            tool_ctx,
            session,
            policy: policy_for(&rook.config),
            vault,
            hooks: std::sync::Arc::new(hooks),
            servers,
            summariser: None,
            session_context: std::sync::Mutex::new(None),
            prompt_context: None,
            began_at_seq: 0,
            denied_writes: Default::default(),
            refusal_ancestors: Vec::new(),
            unapplied_edits: Default::default(),
            continued_request: None,
            problems_before: Default::default(),
            installing: Default::default(),
            wrote_paths: Default::default(),
            failed_claims: Default::default(),
            reported: Default::default(),
            asker: None,
            approver: std::sync::Arc::new(Unattended),
            interjections: Default::default(),
            managed_work: None,
            managed_control_revision: None,
            depth: 0,
            max_steps: rook.config.agent.max_steps,
            max_turn_tokens: rook.config.agent.max_turn_tokens,
            max_turn_secs: rook.config.agent.max_turn_secs,
            by: None,
            effort: rook.config.agent.effort(),
            budget,
            unconfirmed_live_window: false,
            spawned: std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0)),
            mailboxes: messaging::Mailboxes::new(&rook.config.agent),
            mailbox_parent: None,
            remote_tasks: Default::default(),
            scope: scope::Scope::Normal,
            checking: false,
            checker_evidence: None,
            review_only: false,
        }
    }

    /// Give the model a way to put a question to the person, which registers
    /// the tool rather than storing a handle: a front end that cannot reach
    /// anyone never advertises it, and never pays for its schema.
    /// Frontends may supply transient connection credentials without writing
    /// the operator vault. Normal output/history redaction still owns them.
    pub fn hide_connection_secret(&self, value: &str) {
        self.vault.also_hide(value);
    }

    pub fn ask_via(&mut self, asker: std::sync::Arc<dyn rook_tools::ask::Asker>) {
        self.tools.register(std::sync::Arc::new(rook_tools::ask::AskUser(asker.clone())));
        self.asker = Some(asker);
    }

    /// Run one user turn to completion.
    pub async fn run(&mut self, prompt: &str) -> Result<TurnOutcome> {
        self.run_with(prompt, |_| {}).await
    }

    pub(crate) fn aside_display_question(&self, question: &str) -> String {
        self.vault
            .redact_bounded(question, rook_proto::aside::MAX_QUESTION_BYTES)
            .unwrap_or_else(|| "[question exceeds its display limit after masking]".into())
    }

    /// Answer a question about the conversation without joining it.
    ///
    /// One call, no tools, no loop. The exchange is recorded as a note, which
    /// the history replay skips — so asking what a piece of code does mid-task
    /// neither costs the agent a tool round trip nor leaves anything in the
    /// context it will carry for the rest of the session.
    pub async fn aside<F: FnMut(&Delta)>(&self, question: &str, mut on_delta: F) -> Result<String> {
        use rook_proto::aside::{MAX_ANSWER_BYTES, MAX_QUESTION_BYTES};
        if question.trim().is_empty() || question.len() > MAX_QUESTION_BYTES {
            return Err(CoreError::Other("a side question needs 1..8192 bytes of text".into()));
        }
        let mut system = cacheable(Message::system(self.system_prompt()));
        let mut history = Vec::new();
        let sources = self.source_context();
        if !sources.is_empty() {
            history.push(cacheable(Message::user(sources)));
        }
        history.extend(self.history()?);
        let mut question_message = Message::user(format!(
            "{question}\n\n(Answer from what you already know here. Do not act, and do not \
             offer to — this is an aside, not an instruction.)"
        ));

        for message in
            std::iter::once(&mut system).chain(&mut history).chain(std::iter::once(&mut question_message))
        {
            crate::provider_history::redact_message(message, &self.vault)?;
        }

        let window = if self.provider.live_context_window() {
            self.rook.live_window_to_budget(self.provider.as_ref(), self.budget.window).await
        } else {
            self.budget.window
        };
        let mut request =
            budget::prepare_aside(system, history, question_message, self.native_tools(), window)?;
        let output_budget = request.max_output_tokens;
        // An aside is a question about work already done, not the work.
        request.effort = Some(rook_llm::Effort::Low);

        let started = std::time::Instant::now();
        let (observer, receipt) = self.observed_attempt(crate::model_route::Purpose::Aside);
        let mut stream = self
            .provider
            .stream_observed(request, observer)
            .await
            .map_err(|e| CoreError::Other(self.vault.redact(&e.to_string())))?;
        let mut assembler = Assembler::default();
        let mut answer_bytes = 0;
        let mut tried_tool = false;
        let mut failure = None;
        let mut answer_over_limit = false;
        while let Some(delta) = stream.next().await {
            let delta = match delta {
                Ok(delta) => delta,
                Err(error) => {
                    failure = Some(self.vault.redact(&error.to_string()));
                    break;
                }
            };
            // A known credential can span model fragments. Keep the bounded
            // reply until it can be masked as a whole, before display or storage.
            match &delta {
                Delta::Text(text) => {
                    answer_bytes += text.len();
                    if answer_bytes > MAX_ANSWER_BYTES {
                        answer_over_limit = true;
                        failure = Some("side question answer exceeds 32 KiB".into());
                        break;
                    }
                }
                Delta::ToolCall(_) => {
                    tried_tool = true;
                    continue;
                }
                Delta::Reasoning(_) | Delta::ReasoningDone(_) => continue,
                _ => {}
            }
            if let Err(error) = assembler.push(delta) {
                failure = Some(self.vault.redact(&error.to_string()));
                break;
            }
        }
        drop(stream);

        let unconfirmed = self.unconfirmed_reason(
            &assembler,
            "The side-question stream ended without confirmed completion. Its partial answer is saved in the transcript.",
        );
        let mut completed = assembler.finish_with_metadata();
        let response = &completed.response;
        // A model that answers an aside with a tool call has nothing to say and
        // no way to act; an empty pane would leave that looking like a hang.
        let answer = if answer_over_limit {
            "[answer exceeds its display limit]".into()
        } else {
            match response.message.content.trim() {
                "" if tried_tool => {
                    "(the model tried to use a tool instead of answering; ask it as a normal message)".into()
                }
                "" => "(the model returned nothing)".into(),
                text => self.vault.redact_bounded(text, MAX_ANSWER_BYTES).unwrap_or_else(|| {
                    failure = Some("side question answer exceeds 32 KiB after masking".into());
                    "[answer exceeds its display limit after masking]".into()
                }),
            }
        };
        let hit_output_limit = failure.is_none()
            && completed.completion_confirmed
            && response.stop_reason == rook_llm::StopReason::MaxTokens;
        if hit_output_limit {
            let output_budget = receipt.completed_output_limit().unwrap_or(output_budget);
            failure = Some(format!("side question reached its {output_budget}-token output budget"));
        }
        completed.completion_confirmed &= failure.is_none();
        let confirmed = completed.completion_confirmed;
        let question = self.aside_display_question(question);
        let body = if confirmed {
            format!("Q: {question}\nA: {answer}")
        } else if hit_output_limit {
            format!("Q: {question}\nIncomplete answer (output limit): {answer}")
        } else {
            format!("Q: {question}\nIncomplete answer (stream completion unconfirmed): {answer}")
        };
        crate::model_route::Auxiliary::new(
            &self.rook.config,
            &self.vault,
            crate::model_route::Purpose::Aside,
            self.provider.id(),
            &completed,
            started,
        )
        .record(
            self.rook,
            self.session,
            rook_store::NewEvent::new(EventKind::Note, rook_store::Kind::Message, body.as_bytes())
                .label(if confirmed { "btw" } else { "btw incomplete" })
                .usage(response.usage.input_tokens, response.usage.output_tokens),
        )?;
        if let Some(reason) = failure.or(unconfirmed) {
            return Err(CoreError::Other(reason));
        }
        on_delta(&Delta::Text(answer.clone()));
        Ok(answer)
    }

    fn turn_options(&self) -> &rook_proto::TurnOptions {
        self.effective_options.as_ref().unwrap_or(&self.options)
    }

    /// Run a turn, reporting each fragment as it arrives.
    ///
    /// `on_progress` sees text as the model produces it and tool calls once the
    /// completed response admits them.
    pub async fn run_with<F: FnMut(Progress<'_>)>(
        &mut self,
        prompt: &str,
        on_progress: F,
    ) -> Result<TurnOutcome> {
        let rook = self.rook;
        if rook.config.sandbox.network_policy.enabled && !rook.config.hooks.is_empty() {
            return Err(crate::CoreError::Other("domain network policy cannot contain configured hooks; remove hooks for this execution profile".into()));
        }
        let session = self.session;
        let mut changed = rook.extension_changed.subscribe();
        let mut cursor = crate::extension_ui::live::Cursor::default();
        let observer = self.observer.clone();
        let mut retry_status = self.retry_status.subscribe();
        let _retry_status = observe::RetryStatus(self.retry_status.clone());
        let progress = std::sync::Mutex::new(on_progress);
        let emit = |cursor: &mut crate::extension_ui::live::Cursor, initial: bool| match cursor
            .advance(rook, session)
            .and_then(|changed| if changed { cursor.event(rook, session).map(Some) } else { Ok(None) })
        {
            Ok(Some(event)) => {
                if !initial || matches!(&event, rook_proto::ChatEvent::Agent { text, .. } if !text.is_empty())
                {
                    let p = Progress::ExtensionUi(&event);
                    if let Some(observer) = &observer {
                        observer.observe(observe::Event::Progress {
                            session,
                            workspace: &rook.workspace,
                            progress: &p,
                        });
                    }
                    (progress.lock().unwrap_or_else(|e| e.into_inner()))(p);
                }
            }
            Ok(None) => {}
            Err(why) => tracing::warn!("extension display refresh failed: {why}"),
        };
        emit(&mut cursor, true);
        let retry_view = self.retry_status.clone();
        let mut relay = |p: Progress<'_>| {
            let p = if matches!(p, Progress::Waiting { .. }) && retry_view.borrow().is_some() {
                Progress::ProviderWait { wait: *retry_view.borrow() }
            } else {
                p
            };
            if let Some(observer) = &observer {
                observer.observe(observe::Event::Progress {
                    session,
                    workspace: &rook.workspace,
                    progress: &p,
                });
            }
            (progress.lock().unwrap_or_else(|e| e.into_inner()))(p)
        };
        let mut running = Box::pin(self.run_with_inner(prompt, &mut relay));
        loop {
            tokio::select! {
                outcome = &mut running => {
                    emit(&mut cursor, false);
                    return outcome;
                }
                notification = changed.changed() => {
                    if notification.is_err() { return running.await; }
                    emit(&mut cursor, false);
                }
                notification = retry_status.changed() => {
                    if notification.is_ok() {
                        let wait = *retry_status.borrow_and_update();
                        (progress.lock().unwrap_or_else(|e| e.into_inner()))(Progress::ProviderWait { wait });
                    }
                }
            }
        }
    }

    async fn run_with_inner<F: FnMut(Progress<'_>)>(
        &mut self,
        prompt: &str,
        mut on_progress: F,
    ) -> Result<TurnOutcome> {
        // A new frontend can have broader defaults than the phone whose task
        // it is resuming. Use a separate loop so the local policy and equipment
        // remain intact for the caller's next independent instruction.
        let mut restricted;
        let agent = if !self.policy.is_fixed_read_only()
            && (carrying_on(prompt) || prompt == CARRY_ON || self.reserved_execution.is_some())
            && self.rook.store.replay_boundary(self.session)?.phone
        {
            restricted = Box::new(Self::new(self.rook, self.provider.clone(), self.session));
            restricted.policy = std::sync::Arc::new(Policy::fixed_read_only());
            restricted.submission_key = self.submission_key.clone();
            restricted.reserved_execution = self.reserved_execution.take();
            restricted.observer = self.observer.clone();
            restricted.equipment = self.equipment.clone();
            restricted.options = self.options.clone();
            restricted.effort = self.effort;
            restricted.max_steps = self.max_steps;
            restricted.max_turn_tokens = self.max_turn_tokens;
            restricted.max_turn_secs = self.max_turn_secs;
            restricted.as_mut()
        } else {
            self
        };
        let original_provider = agent.provider.clone();
        let original_limits = (agent.max_steps, agent.max_turn_tokens, agent.max_turn_secs);
        let ledger = if (agent.options.team.is_some() || (agent.team_tasks && agent.team_name.is_some()))
            && crate::team_budget::current().is_none()
        {
            agent.rook.config.agent.team_budget_usd.map(crate::team_budget::Ledger::new).transpose()?
        } else {
            None
        };
        let previous = if let Some(team) = &agent.options.team {
            team.validate().map_err(|why| CoreError::Other(why.into()))?;
            if agent.depth != 0
                || agent.checking
                || agent.review_only
                || agent.managed_work.is_some()
                || agent.policy.is_fixed_read_only()
                || agent.options.recipe.is_some()
                || (team.role.is_some()
                    && (agent.options.output.is_some() || agent.options.output_schema.is_some()))
            {
                return Err(CoreError::Other("team selection requires an ordinary local prompt without recipes or direct-role output contracts".into()));
            }
            if let Some(role) = &team.role
                && !agent.rook.config.agent.team_roles.is_empty()
                && !agent.rook.config.agent.team_roles.contains_key(role)
            {
                return Err(CoreError::Other(format!("unknown team role {role}")));
            }
            let old = (
                agent.team_tasks,
                agent.team_name.replace(team.name.clone()),
                std::mem::replace(&mut agent.direct_role, team.role.clone()),
            );
            agent.team_tasks = true;
            Some(old)
        } else {
            None
        };
        let board = agent.team_name.clone();
        let running = Box::pin(agent.run_once(prompt, &mut on_progress));
        let result = if let Some(budget) = &ledger { budget.scope(running).await } else { running.await };
        if let Some(old) = previous {
            (agent.team_tasks, agent.team_name, agent.direct_role) = old;
        }
        if let (Some(budget), Some(board)) = (ledger, board) {
            let summary = budget.report();
            agent.rook.log(
                agent.session,
                rook_store::EventKind::Note,
                "rook:team-budget:v1",
                &serde_json::json!({"team":board,"unit":"nano-USD","report":summary}).to_string(),
            )?;
            if let Err(why) = agent.mailboxes.save_budget(agent.rook, &board, summary) {
                tracing::warn!("could not cache team budget on board: {why}");
            }
        }
        let outcome = result?;
        if agent.depth == 0
            && !agent.checking
            && crate::agent::finished(&outcome.stopped)
            && agent.managed_work.is_none()
            && crate::message_queue::followups::ready(agent.rook, agent.session)?
        {
            let mut next = agent.continuation(original_provider);
            (next.max_steps, next.max_turn_tokens, next.max_turn_secs) = original_limits;
            if let Some(followed) = next.run_followups(&mut on_progress).await? {
                return Ok(followed);
            }
        }
        Ok(outcome)
    }

    // A read-only risk label alone is insufficient for a remote chat. External
    // servers and hooks can start processes even when answering a read request.
    // Apply this before recipe preparation on every turn, including checkers
    // and resumed follow-ups. Intersect with any narrower caller restrictions.
    fn restrict_phone_tools(&mut self, prompt: &str) -> Result<()> {
        let gates = Hooks::phone_gates(&self.rook.config.hooks, prompt)
            .ok_or_else(|| CoreError::Other("phone prompt requires local hook checks".into()))?;
        let mut allowed = crate::recipes::Equipment::default();
        allowed.tools = Some(
            ["read_file", "list_dir", "search", PLAN, request_reader::TOOL]
                .into_iter()
                .filter(|name| !gates.has_matching(crate::hooks::Event::PreTool, name))
                .map(str::to_owned)
                .collect(),
        );
        allowed.mcp = Some(Default::default());
        self.equipment = self.equipment.intersect(&allowed);
        self.hooks = std::sync::Arc::new(Hooks::compile(&[]).0);
        Ok(())
    }

    async fn run_once<F: FnMut(Progress<'_>)>(
        &mut self,
        prompt: &str,
        mut on_progress: F,
    ) -> Result<TurnOutcome> {
        self.build_note_errors.get_mut().unwrap_or_else(|e| e.into_inner()).clear();
        // Capture the admitted pair, never a newer queued selection. Frontend
        // defaults cannot overwrite an effort committed with this root model.
        if self.depth == 0
            && !self.checking
            && let Some(effort) = self.provider.turn_effort()
        {
            self.effort = effort;
        }
        let _workspace = crate::worktrees::Lease::acquire(&self.rook.workspace, false)?;
        if self.policy.is_fixed_read_only() {
            if self.options.recipe.is_some() || !self.options.attachments.is_empty() {
                return Err(CoreError::Other(
                    "Start a new local request to use recipes or attachments after a phone turn.".into(),
                ));
            }
            self.restrict_phone_tools(prompt)?;
        }
        let prepared_prompt = self.prepare_recipe(prompt)?;
        self.fresh_cycle_instruction = !self.managed_iteration
            && !(prepared_prompt.is_none() && (carrying_on(prompt) || prompt == CARRY_ON));
        let continuing = self.depth == 0
            && !self.checking
            && self.managed_work.is_none()
            && prepared_prompt.is_none()
            && (carrying_on(prompt) || prompt == CARRY_ON);
        let prompt = prepared_prompt.as_deref().unwrap_or(prompt);
        crate::attachments::prepare(prompt, &self.turn_options().attachments)?;
        let contract = crate::output::Contract::compile(self.turn_options(), &self.rook.workspace)?;
        if let Some(path) = &contract.path {
            let risk = rook_tools::policy::Risk::Write(vec![
                self.rook.workspace.join(path).to_string_lossy().into_owned(),
            ]);
            if let rook_tools::policy::Decision::Deny(why) = self.policy.decide(&risk) {
                return Err(CoreError::Other(format!("output write refused: {why}")));
            }
        }
        // Keep the top-level turn marked through final validation and file I/O too.
        let journal = match self.reserved_execution.take() {
            Some(journal) => journal,
            None => crate::execution::Journal::start_with_claim(
                self.rook,
                self.session,
                self.tool_ctx.jobs.as_deref(),
                continuing,
                self.submission_key.as_deref(),
            )?,
        };
        if let Some(outcome) = journal.recovered_outcome()? {
            journal.finish(&outcome.stopped, self.tool_ctx.jobs.as_deref())?;
            return Ok(outcome);
        }
        if self.depth == 0 && !self.checking {
            on_progress(Progress::Turn { id: journal.turn() });
        }
        self.execution = Some(std::sync::Arc::downgrade(&journal));
        self.denied_writes = Default::default();
        self.unapplied_edits = Default::default();
        if self.mailbox_parent.is_none() {
            self.mailboxes = messaging::Mailboxes::new(&self.rook.config.agent);
            if self.team_tasks
                && let Some(name) = self.team_name.as_deref()
            {
                self.mailboxes.open_board(self.rook, self.session, name)?;
                if let Some(monitor) = &self.team_monitor {
                    monitor.observe(&self.mailboxes);
                }
            }
            self.remote_tasks = Default::default();
        }
        let _membership = if !self.checking && !self.review_only && self.external_executor.is_none() {
            Some(self.mailboxes.join(self.session, self.mailbox_parent, &self.vault.redact(prompt))?)
        } else {
            None
        };
        // From here until the turn ends, this session is marked as having one in
        // flight. Only the turn a person asked for: a sub-agent's session ends
        // with its parent's, and two explanations of one death read as two.
        let _running = (self.depth == 0).then(|| crate::service::Running::marked(self.session));
        // The nested model/tool future is large in debug builds. Keep it off
        // the caller's future so a native delegated turn fits Windows' stack.
        let run = async {
            if self.scheduled_log.is_some() && self.external_executor.is_some() {
                return Err(CoreError::Other("Scheduled log summaries require local execution".into()));
            }
            if self.external_executor.is_some() {
                Box::pin(self.run_acp(prompt, &mut on_progress)).await.map(|outcome| (outcome, false))
            } else {
                Box::pin(self.run_inner(prompt, &mut on_progress)).await
            }
        };
        let (mut outcome, rejected_final_answer) = match Box::pin(run).await {
            Ok(outcome) => outcome,
            Err(error) => {
                journal.finish("failed", self.tool_ctx.jobs.as_deref())?;
                return Err(error);
            }
        };
        let unpriced = self.composite_cost_unknown.load(std::sync::atomic::Ordering::Acquire);
        // Keep the diagnostic reply visible without publishing it as the requested file.
        let finalised = if rejected_final_answer
            || (contract.path.is_some() && !finished(&outcome.stopped))
            || unpriced
            || matches!(outcome.stopped.as_str(), "work_deferred" | "work_blocked")
        {
            Ok(())
        } else {
            self.apply_output(&contract, &mut outcome, &mut on_progress).await
        };
        if let Err(error) = &finalised {
            outcome.stopped = "output_error".into();
            outcome.open_questions.push(error.to_string());
            self.rook.log(self.session, EventKind::Error, "output", &error.to_string()).ok();
        }
        let closing = if unpriced { Ok(()) } else { self.end_of_turn(&mut outcome).await };
        if finalised.is_ok() && closing.is_ok() {
            journal.record_outcome(&outcome)?;
        }
        let needs_review = journal.finish(
            if finalised.is_ok() && closing.is_ok() { &outcome.stopped } else { "failed" },
            self.tool_ctx.jobs.as_deref(),
        )?;
        finalised?;
        closing?;
        if needs_review || self.rook.recovery_block(self.session)?.is_some() {
            outcome.stopped = "recovery".into();
            outcome.open_questions.push("An interrupted operation has an unknown result. Inspect `/recovery` before acknowledging it; no side effects will be retried automatically.".into());
        }
        if self.depth == 0
            && !self.checking
            && self.managed_work.is_none()
            && crate::agent::finished(&outcome.stopped)
            && outcome.open_questions.is_empty()
            && !self.policy.is_fixed_read_only()
            && self.rook.config.learning.automatic
            && let Err(error) = self
                .rook
                .learn_after_task(self.session, journal.turn(), self.vault.clone(), self.provider.as_ref())
                .await
        {
            self.rook
                .log(
                    self.session,
                    EventKind::Note,
                    "learning deferred",
                    &self.vault.redact(&error.to_string()),
                )
                .ok();
        }
        Ok(outcome)
    }

    async fn run_inner<F: FnMut(Progress<'_>)>(
        &mut self,
        prompt: &str,
        mut on_progress: F,
    ) -> Result<(TurnOutcome, bool)> {
        self.unconfirmed_live_window = false;
        self.turn_checklist = (self.turn_checklist || self.rook.config.agent.turn_checklist)
            && self.depth == 0
            && !self.checking
            && !self.review_only
            && self.equipment.allows(PLAN);
        let loaded_recipe_skill = self.begin_turn(prompt, &mut on_progress).await?;
        self.continued_request = if carrying_on(prompt) || prompt == CARRY_ON {
            self.execution
                .as_ref()
                .and_then(std::sync::Weak::upgrade)
                .map(|journal| journal.original_request(None))
                .transpose()?
                .flatten()
                .map(std::sync::Arc::new)
        } else {
            None
        };
        let original = self.continued_request.clone();
        let task = original.as_ref().map_or(prompt, |request| request.task.as_str());
        if self.depth == 0 && !self.checking && !self.review_only {
            self.scope = scope::Scope::detect(task);
            if self.scope == scope::Scope::Normal && self.small_local_coder() && scope::Scope::lookup(task) {
                self.scope = scope::Scope::Lookup;
            }
        }
        self.init_tool_cycles()?;
        let (mut messages, mut source_manifest, mut layout) = self.request_messages(prompt)?;
        let mut saved_checker_evidence = None;
        let mut outcome = TurnOutcome {
            steps: 0,
            stopped: "end_turn".into(),
            reply: String::new(),
            input_tokens: 0,
            output_tokens: 0,
            cached_tokens: 0,
            tools_called: Vec::new(),
            skills_loaded: loaded_recipe_skill.into_iter().collect(),
            skills_written: Vec::new(),
            facts_learned: Vec::new(),
            facts_forgotten: Vec::new(),
            files_changed: Vec::new(),
            delegated: Vec::new(),
            compactions: 0,
            decisions: Vec::new(),
            open_questions: Vec::new(),
        };

        // Built once, before the loop borrows `self` mutably: a child's future
        // takes the crew rather than the parent, which is what lets the parent
        // go on stepping while it runs. The allowance it carries is what the
        // turn had at the start, since the crew outlives every step: a child
        // started late is bounded by its share of that rather than by nothing.
        let crew = self.crew(self.max_turn_tokens);
        let (mut nursery, mut nursery_steps) = Nursery::new(
            self.rook.config.agent.max_parallel_subagents,
            self.rook.config.agent.delegation_progress_entries,
        );
        let mut carrying = tokio::time::interval(std::time::Duration::from_millis(200));

        // A fixed report is itself the requested deliverable. Dispatch the
        // read through the normal permission, hook and journal boundaries.
        if let Some(path) = self.scheduled_log.as_ref() {
            if !self.policy.is_scheduled()
                || self.policy.stance() != rook_tools::policy::Stance::ReadOnly
                || self.managed_work.is_none()
                || self.depth != 0
                || self.checking
                || self.review_only
                || self.direct_role.is_some()
                || !self.tool_specs().iter().any(|t| t.name == "read_file")
                || self.managed_stopped()?
            {
                return Err(CoreError::Other("Scheduled log summary is unavailable in this turn".into()));
            }
            let call = rook_llm::ToolCall {
                id: format!("log-{}", rook_store::format_session_id(rook_store::new_session_id())),
                name: "read_file".into(),
                arguments: serde_json::json!({"path":path,"summary":"errors_24h"}),
            };
            let mut shown = call.clone();
            shown.arguments["path"] = self.vault.redact(path).into();
            on_progress(Progress::Delta(&Delta::ToolCall(shown)));
            let (result, failed, result_seq) =
                self.dispatch_recorded(&call, &mut outcome, &mut on_progress, &crew, &mut nursery).await?;
            let failed = failed || result_seq.is_none() || result.is_empty() || result.len() > 16384;
            on_progress(Progress::ToolDone { name: "read_file", failed, result_seq });
            outcome.steps = 1;
            outcome.reply = self.vault.redact(&result);
            outcome.stopped = if failed { "blocked" } else { "scheduled_log_ready" }.into();
            self.rook.log(self.session, EventKind::AssistantMessage, "log summary", &outcome.reply)?;
            on_progress(Progress::Delta(&Delta::Text(outcome.reply.clone())));
            return Ok((outcome, failed));
        }

        // A user-selected worker gets the actual request. Keep dispatch, hooks,
        // policy, journal, progress and child accounting on the normal tool path.
        // No coordinator inference and no fallback to another worker on failure.
        if let Some(role) = self.direct_role.as_deref() {
            if self.depth != 0
                || !self.team_tasks
                || self.team_name.is_none()
                || !team::valid_role(role)
                || self.checking
                || self.review_only
                || !self.tool_specs().iter().any(|t| t.name == DELEGATE)
            {
                return Err(CoreError::Other("direct role unavailable for this turn".into()));
            }
            let mut call = rook_llm::ToolCall {
                id: format!("direct-{}", rook_store::format_session_id(rook_store::new_session_id())),
                name: DELEGATE.into(),
                arguments: serde_json::json!({"tasks":[{"role":role,"task":prompt}],"context":"none","care":"careful"}),
            };
            if self.rook.config.agent.team_roles.get(role).is_some_and(|p| p.worktree) {
                call.arguments["isolation"] = "worktree".into();
            }
            let mut shown = call.clone();
            shown.arguments["tasks"][0]["task"] = self.vault.redact(prompt).into();
            on_progress(Progress::Delta(&Delta::ToolCall(shown)));
            let (result, failed, result_seq) =
                self.dispatch_recorded(&call, &mut outcome, &mut on_progress, &crew, &mut nursery).await?;
            on_progress(Progress::ToolDone { name: DELEGATE, failed, result_seq });
            if failed || outcome.delegated.is_empty() {
                outcome.stopped = "incomplete".into();
                outcome.reply = result
                    .strip_prefix("rook-team-v1 ")
                    .and_then(|body| body.split_once('\n'))
                    .map_or_else(|| result.clone(), |(_, error)| error.to_owned());
            }
            outcome.reply = format!("**{role}**\n\n{}", self.vault.redact(&outcome.reply));
            self.rook.log(self.session, EventKind::AssistantMessage, "direct role", &outcome.reply)?;
            on_progress(Progress::Delta(&Delta::Text(outcome.reply.clone())));
            return Ok((outcome, failed));
        }

        let mut asked_for_one_script = false;
        let mut asked_to_say = false;
        let mut reminded_missing_plan = false;
        let mut reminded_checklist = false;
        let mut asked_to_go_on = false;
        let mut handed_left = false;
        let mut cycle_warning_reported = false;
        let mut vary_reads = false;
        let mut reads = crate::results::ReadWindow::default();
        let mut stuck = false;
        let mut checked_goal = false;
        let mut open_goal_check: Option<checks::GoalRejection> = None;
        let mut corrections = crate::completion::Corrections::default();
        if let Some(request) = &original {
            for text in &request.corrections {
                corrections.accept(text);
            }
        }
        let mut completion_retries = 0;
        let mut reminder = crate::completion::CONTINUE.to_owned();
        let mut worth_compacting = true;
        // Once per turn: an endpoint that refuses the length twice is not
        // refusing an assumption, and summarising again would spend a call to
        // meet the same wall.
        let mut shrunk = false;
        let mut retried_output = false;
        let mut confirm_completion = false;
        let mut revise_echo = false;
        let mut echo_seen = false;
        let limits = &self.rook.config.agent;
        let mut step_limit = self.max_steps;
        let auto_steps = limits.auto_max_steps
            && step_limit == limits.max_steps
            && self.depth == 0
            && !self.checking
            && self.selected_recipe.is_none()
            && self.managed_work.is_none();
        let auto_output = limits.auto_max_output_tokens;
        let mut raised_output = None;
        let mut checked_window = false;
        let mut needs_live_window_refresh = false;
        // How much the last trustworthy provider count exceeded our estimate
        // of the same request. Calibrate until the request prefix changes.
        let mut input_overhead = 0;
        'turn: while outcome.steps < step_limit {
            if self.composite_cost_unknown.load(std::sync::atomic::Ordering::Acquire) {
                let reason = "A delegated executor returned without a complete cost report; no further model allowance can be proven. Inspect its original child session before a new request.";
                self.rook.log(self.session, EventKind::Note, "subrecipe cost", reason)?;
                outcome.stopped = "subrecipe_cost_unknown".into();
                let reports = messages.iter().rev().find(|m| m.role == rook_llm::Role::Tool).map(|m| {
                    rook_tools::elide_middle(&m.content, self.rook.config.acp_executor.result_bytes)
                });
                outcome.reply =
                    reports.map_or_else(|| reason.to_owned(), |reports| format!("{reason}\n\n{reports}"));
                outcome.open_questions.push(reason.into());
                break;
            }
            self.refresh_managed_work()?;
            if self.managed_stopped()? {
                outcome.stopped = "work_paused".into();
                break;
            }
            // Before the request, because the request is what costs. A turn
            // that has reached its allowance has stopped converging, and the
            // step count says nothing about that: a step is worth whatever the
            // context happened to be.
            if self.overspent(&outcome) {
                let said = self.spend_note();
                self.rook.log(self.session, EventKind::Note, "budget", &said).ok();
                self.report(Reported::Open(said));
                outcome.stopped = "budget".into();
                break;
            }
            // And the other ceiling, which on a local model is the only one
            // that costs: tokens are free there and an afternoon is not.
            if self.out_of_time() {
                let said = self.time_note();
                self.rook.log(self.session, EventKind::Note, "time", &said).ok();
                self.report(Reported::Open(said));
                outcome.stopped = "time".into();
                break;
            }
            outcome.steps += 1;
            on_progress(Progress::Step { at: outcome.steps, of: step_limit });

            // Before the request rather than after the tool results: this is the
            // one place a user message may go, and it is what makes a turn
            // steerable instead of only stoppable.
            let incoming = self.incoming()?;
            if self.hear_all(incoming, &mut messages, &mut on_progress, &mut corrections)? {
                reads = crate::results::ReadWindow::default();
                vary_reads = false;
                checked_goal = false;
                open_goal_check = None;
                completion_retries = 0;
                outcome.reply.clear();
            }
            self.hear_agents(&mut messages)?;
            if self.managed_stopped()? {
                outcome.stopped = "work_paused".into();
                break;
            }

            if self.tools.mcp_catalog_changed() {
                let changed = self.refresh_mcp_catalog(&mut on_progress).await;
                if self.out_of_time() {
                    let said = self.time_note();
                    self.report(Reported::Open(said));
                    outcome.stopped = "time".into();
                    break;
                }
                if changed {
                    (messages, source_manifest, layout) = self.request_messages(prompt)?;
                    input_overhead = 0;
                    worth_compacting = true;
                }
            }

            if crate::results::prune(self.rook, self.session, &mut messages)? > 0 {
                input_overhead = 0;
                worth_compacting = true;
            }

            if self.apply_phase_route(&messages, &mut on_progress)? {
                self.unconfirmed_live_window = false;
                input_overhead = 0;
                worth_compacting = true;
                checked_window = false;
                // Tool mode, context sources and cache marks belong to the
                // selected physical model, so rebuild before budgeting it.
                (messages, source_manifest, layout) = self.request_messages(prompt)?;
            }

            let native_tools = self.native_tools();
            let (mut advertised, mut focused) =
                self.step_catalog(corrections.history.as_deref().unwrap_or(prompt), &outcome);
            // Offer a single decision without read_file after a repeated
            // lookup. Rebuilding the catalog after compaction restores it
            // immediately because earlier evidence may no longer be present.
            if std::mem::take(&mut vary_reads) && native_tools && advertised.len() > 1 {
                advertised.retain(|spec| spec.name != "read_file");
            }
            if confirm_completion || revise_echo {
                advertised.clear();
            }
            let live_window = self.provider.live_context_window();
            // Prompt-encoded schemas are already part of the messages above.
            let schema_cost = |tools: &Vec<_>| {
                if native_tools && !tools.is_empty() {
                    crate::context::json_bytes(tools).div_ceil(4)
                } else {
                    0
                }
            };
            let mut tool_tokens = schema_cost(&advertised);
            if live_window && !checked_window {
                self.ask_the_window().await;
                checked_window = true;
            } else if live_window && needs_live_window_refresh {
                worth_compacting |= self.refresh_live_budget().await;
            }
            needs_live_window_refresh = false;
            if completion_retries > 0 {
                crate::completion::remind(&mut messages, &reminder);
            }
            // Prompted tools wrap calls and observations as JSON. Measure the
            // finished messages and reuse them unless the history changes.
            let request = prepare_request(Cow::Borrowed(&messages), native_tools);
            let estimated = measure(&request.messages).saturating_add(tool_tokens);
            let mut prepared = Some(request);
            let used_before_compaction = estimated.saturating_add(input_overhead);
            let too_many_images = images_in(&messages) > crate::attachments::MAX_ATTACHMENTS;

            // Once per turn that it achieves something. A span too small to
            // summarise leaves the context where it was, so the next step would
            // ask again, and the step after that — spending a summarisation
            // call each time to stay exactly as full as it already is.
            if worth_compacting
                && !checked_window
                && (self.budget.needs_compaction(used_before_compaction) || too_many_images)
            {
                // Before summarising anything: the window is a guess for
                // anything self-hosted, and this is the first moment it
                // matters. Asked here rather than at the start of every turn,
                // where it is a round trip most turns never need — and where
                // it changed the shape of every conversation a fixture had to
                // answer, which is how the cost became visible.
                self.ask_the_window().await;
            }
            let compacted = worth_compacting
                && (self.budget.needs_compaction(used_before_compaction) || too_many_images)
                && self
                    .compact(
                        Some(self.began_at_seq),
                        tool_tokens,
                        layout.fixed_tokens.saturating_add(input_overhead),
                    )
                    .await;
            if compacted {
                outcome.compactions += 1;
                // Rebuilt the same way it was built, not a shorter way: this
                // used to assemble the prefix and the history and stop there,
                // so what sits beside the prompt — the date, and whatever was
                // recalled — vanished at the first compaction. It also made the
                // guard below believe the summary had shrunk something.
                (messages, source_manifest, layout) = self.request_messages(prompt)?;
                // Compaction can make the read_request paging tool available.
                (advertised, focused) =
                    self.step_catalog(corrections.history.as_deref().unwrap_or(prompt), &outcome);
                tool_tokens = schema_cost(&advertised);
                if completion_retries > 0 {
                    crate::completion::remind(&mut messages, &reminder);
                }
                input_overhead = 0;
                prepared = None;
                // Said once, when it stops being incidental. Each compaction is
                // a summarisation call, so a turn compacting every few steps is
                // spending most of itself on bookkeeping — which is visible as
                // an hour of nothing and, until this, was reported only in the
                // count at the end.
                if outcome.compactions == TOO_MUCH_COMPACTION {
                    let said = format!(
                        "compacted {} times in {} steps: the context window ({} tokens) is small \
                         for this work, and most of the turn is going into summarising it. \
                         `[agent] context_window` sets it; a model with a larger one costs less \
                         than this.",
                        outcome.compactions, outcome.steps, self.budget.window
                    );
                    self.rook.log(self.session, EventKind::Note, "compaction", &said).ok();
                    self.report_adjustment(said);
                }
            }

            if images_in(&messages) > crate::attachments::MAX_ATTACHMENTS
                && messages.iter().any(|message| message.role == Role::Tool && !message.images.is_empty())
                && crate::tool_images::bound(&mut messages) > 0
            {
                input_overhead = 0;
                prepared = None;
            }
            // Context sources and newly resolved credentials can change during
            // a turn. Mask the live model copy as well as the saved journal,
            // before budgeting or sending it. Execution arguments stay separate.
            for message in &mut messages {
                if crate::provider_history::redact_message(message, &self.vault)? {
                    input_overhead = 0;
                    prepared = None;
                }
            }
            let (mut request, estimated) = match prepared {
                Some(request) => (request, estimated),
                None => {
                    let request = prepare_request(Cow::Borrowed(&messages), native_tools);
                    let estimated = measure(&request.messages).saturating_add(tool_tokens);
                    (request, estimated)
                }
            };
            let usable = self.budget.usable();
            let fixed = tool_tokens.saturating_add(input_overhead);
            let estimated = if fixed < usable {
                // Only stored tool output can give up room here. Keep the
                // user's instructions, schemas and reserved generation space.
                fit_tool_results(
                    &mut messages,
                    &mut request,
                    native_tools,
                    usable - fixed,
                    estimated - tool_tokens,
                    input_overhead,
                )
                .saturating_add(tool_tokens)
            } else {
                estimated
            };
            let base_used = estimated.saturating_add(input_overhead);
            let mut used = base_used;
            let mut distribution = layout.allocation(&messages, &request, tool_tokens, used);
            if compacted {
                worth_compacting = used < used_before_compaction;
            }
            let mut request_sources = source_manifest.clone();
            // The core request takes priority. Optional recall cannot force
            // compaction, shorten a result or displace checker evidence.
            let mut recall_budget = None;
            let memory = &self.rook.config.memory;
            if memory.enabled
                && memory.context_budget_tokens > 0
                && !self.policy.is_fixed_read_only()
                && self.checker_evidence.is_none()
                && !confirm_completion
                && !revise_echo
            {
                let overhead = input_overhead.max(budget::quoting_cost(&request));
                let occupied = estimated.saturating_add(overhead);
                distribution.plan(&self.budget, memory.context_budget_tokens);
                let mut allocation = crate::context::RecallBudget {
                    window: self.budget.window,
                    reserve_output: self.budget.reserve_output,
                    threshold: self.budget.threshold(),
                    messages: estimated.saturating_sub(tool_tokens),
                    native_schemas: tool_tokens,
                    overhead,
                    allowance: self.budget.memory_allowance(distribution.targets.memory, occupied),
                    included: 0,
                };
                if let Some((with_memory, tokens)) =
                    layout.fit_memory(self, prompt, &mut messages, &mut allocation)
                {
                    request_sources.add("memory", "recalled facts", "local memory", "included", tokens, None);
                    request = with_memory;
                    used = measure(&request.messages).saturating_add(fixed);
                }
                recall_budget = Some(allocation);
            }
            distribution.memory = used.saturating_sub(base_used);
            let after_recall = used;
            // Fit optional parent evidence after the checker's own history.
            let used = if let Some(evidence) = &self.checker_evidence {
                if let Some((fitted, source)) = evidence.fit(
                    &messages,
                    native_tools,
                    usable.saturating_sub(fixed),
                    measure(&request.messages),
                ) {
                    if saved_checker_evidence.as_ref() != Some(&source) {
                        self.rook.log(self.session, EventKind::Note, checks::EVIDENCE_LABEL, &source)?;
                    }
                    request_sources.add(
                        "checker_evidence",
                        "parent turn",
                        "session log",
                        "included",
                        crate::context::estimate_tokens(&source),
                        None,
                    );
                    saved_checker_evidence = Some(source);
                    request = fitted;
                    measure(&request.messages).saturating_add(fixed)
                } else {
                    request_sources.add(
                        "checker_evidence",
                        "parent turn",
                        "session log",
                        "omitted",
                        0,
                        Some(false),
                    );
                    used
                }
            } else {
                used
            };
            distribution.results += used.saturating_sub(after_recall);
            let after_evidence = used;
            let used = if revise_echo {
                request.messages.push(Message::user(
                    "Your previous reply copied a tool result. Return only the requested findings in the user's language, using the evidence already supplied. Do not copy raw records, secrets, tool wrappers or call tools. If evidence is insufficient, say what is missing."
                ));
                measure(&request.messages).saturating_add(tool_tokens).saturating_add(input_overhead)
            } else if confirm_completion {
                request.messages.push(Message::user(
                    "Your previous response ended inside [thinking]. Is the user's task complete? Based on the existing evidence, give the requested final answer in the requested format if complete. Otherwise say what remains unverified or unfinished. Do not repeat actions, call tools or include a thinking block."
                ));
                measure(&request.messages).saturating_add(tool_tokens).saturating_add(input_overhead)
            } else {
                used
            };
            distribution.task += used.saturating_sub(after_evidence);
            if recall_budget.is_none() {
                distribution.plan(&self.budget, 0);
            }
            // Calibrate against the request actually sent. Otherwise memory
            // and checker evidence would be charged again on the next step.
            let estimated = used.saturating_sub(input_overhead);
            on_progress(Progress::Context { used, size: self.budget.window });
            // The default reserve guides compaction. If the remaining prompt fits,
            // spend only the actual space left for output.
            let output_budget = match raised_output {
                Some(cap) => budget::cap_output(self.budget.window, used, cap)?,
                None => self.room_for_output(self.budget.window, used)?,
            };
            if used > usable
                && self
                    .provider
                    .configured_source()
                    .and_then(|name| self.rook.config.models.get(name))
                    .is_some_and(|model| model.compaction.reserve_output.is_some())
            {
                return Err(CoreError::Other(format!(
                    "this turn needs about {used} input tokens. The model's {}-token context window leaves \
                     {usable} tokens for input with the configured output reserve of {} tokens.",
                    self.budget.window, self.budget.reserve_output
                )));
            }

            if images_in(&messages) > crate::attachments::MAX_ATTACHMENTS {
                return Err(CoreError::Other("too many images remain in context after compaction; start a new session or compact older turns".into()));
            }
            let message_counts = crate::context::RequestMessages::count(&request.messages);
            if message_counts.user == 0
                || !request
                    .messages
                    .iter()
                    .any(|message| message.role == Role::System && !message.content.is_empty())
            {
                return Err(CoreError::Other(
                    "model request is missing its system prompt or user context".into(),
                ));
            }
            let format_revision = open_goal_check.as_ref().is_some_and(checks::GoalRejection::format_only);
            if format_revision || confirm_completion || revise_echo {
                advertised.clear();
            }
            if native_tools {
                request.tools = std::mem::take(&mut advertised);
            }
            if self.small_local_coder() && request.temperature.is_none() {
                request.temperature = Some(0.0);
            }
            request.effort = Some(self.effort);
            request.context_limit = Some(self.budget.window);
            request.max_output_tokens = output_budget;
            request.cache_ttl = self.rook.config.agent.cache_ttl();
            // How long this endpoint may be silent before it is given up on —
            // the configured patience plus what reading this prompt should
            // take. Carried into the waiting line so that it answers the
            // question it raises: whether to keep waiting or go and look.
            let patience =
                rook_llm::first_token_patience(self.rook.config.agent.stream_idle(), request.prompt_bytes());
            // Compaction and context callbacks can outlive the goal this loop
            // attached to. Recheck immediately before asking the work model.
            self.refresh_managed_work()?;
            if self.managed_stopped()? {
                outcome.stopped = "work_paused".into();
                break;
            }
            // This describes this request attempt, not a future reconstruction
            // from whatever skills or tools happen to be installed later. Notes
            // with this label are excluded from model history.
            let specs = if native_tools { &request.tools } else { &advertised };
            let focus = focused.then(|| specs.iter().map(|t| t.name.clone()).collect::<Vec<_>>());
            let mut catalog = crate::context::RequestCatalog::capture(
                self.provider.id(),
                native_tools,
                self.rook.config.agent.lazy_tools,
                used,
                specs,
                self.tools.mcp_catalog_summary(),
                request_sources,
            );
            catalog.messages = Some(message_counts);
            catalog.recall_budget = recall_budget;
            catalog.allocation = Some(distribution);
            let mut body = serde_json::to_string(&catalog)?;
            while body.len() > crate::context::REQUEST_CATALOG_MAX_BYTES {
                if catalog.tools.pop().is_some() {
                    catalog.omitted_tools = catalog.tool_count - catalog.tools.len();
                } else if catalog.sources.sources.pop().is_some() {
                    catalog.sources.omitted_sources += 1;
                } else if catalog.mcp.deferred_names.pop().is_some() {
                    catalog.mcp.omitted_deferred += 1;
                } else {
                    break;
                }
                body = serde_json::to_string(&catalog)?;
            }
            self.rook.log(self.session, EventKind::Note, crate::context::REQUEST_CATALOG_LABEL, &body)?;
            let route_started = std::time::Instant::now();
            let mut timing = crate::diagnostics::Timer::start(
                self.rook,
                self.session,
                if self.checking {
                    crate::diagnostics::Phase::CheckRequest
                } else {
                    crate::diagnostics::Phase::ModelRequest
                },
            );
            let purpose = if self.checking {
                crate::model_route::Purpose::Checking
            } else {
                crate::model_route::Purpose::Main
            };
            let (observer, receipt) = self.observed_attempt(purpose);
            let answering =
                saying_it_waits(self.provider.stream_observed(request, observer), patience, &mut on_progress);
            // A child can own the endpoint's next request slot. Keep driving
            // it while opening the parent's stream, rather than waiting for
            // receive() to poll it after the parent has acquired that slot.
            let asked = {
                tokio::pin!(answering);
                loop {
                    tokio::select! {
                        result = &mut answering => break result,
                        Some(()) = nursery.collect_next(), if nursery.busy() => {}
                    }
                }
            };
            let assembled = match asked {
                Ok(stream) => {
                    self.receive(
                        stream,
                        &mut nursery,
                        &mut nursery_steps,
                        &mut carrying,
                        patience,
                        &mut on_progress,
                    )
                    .await
                }
                Err(error) => Err(CoreError::Llm(error)),
            };
            timing.finish(
                if assembled.is_ok() {
                    crate::diagnostics::Status::Completed
                } else {
                    crate::diagnostics::Status::Failed
                },
                None,
            );
            if let Err(CoreError::Llm(e)) = &assembled
                && let Some((usage, length_stop)) = rook_llm::openai::unfinished_answer(e)
            {
                outcome.input_tokens += usage.input_tokens;
                outcome.output_tokens += usage.output_tokens;
                outcome.cached_tokens += usage.cache_read_tokens;
                on_progress(Progress::Spent {
                    input: outcome.input_tokens,
                    output: outcome.output_tokens,
                    cached: outcome.cached_tokens,
                });
                let reason = self.vault.redact(&format!(
                    "{e} (stop={}, tool_calls=false, input={}, output={}, attempt={})",
                    if length_stop { "max_tokens" } else { "end_turn" },
                    usage.input_tokens,
                    usage.output_tokens,
                    if retried_output { 2 } else { 1 }
                ));
                if retried_output
                    || (length_stop && !auto_output)
                    || outcome.steps >= step_limit
                    || self.overspent(&outcome)
                    || self.out_of_time()
                {
                    self.rook.log(self.session, EventKind::Note, "failed", &reason).ok();
                    return Err(CoreError::Other(reason));
                }
                if length_stop {
                    self.raise_output(&mut raised_output, output_budget)?;
                }
                retried_output = true;
                confirm_completion = true;
                let note = format!("{reason}. Asking once whether the task is complete.");
                self.rook.log(self.session, EventKind::Note, "output retry", &note)?;
                self.report_adjustment(note);
                continue;
            }
            let assembler = match assembled {
                Ok(assembler) => assembler,
                // The window was an assumption and the endpoint has just
                // disagreed with it. Believing the refusal costs a
                // summarisation; not believing it ends the turn on a number
                // nobody chose, which is what a wrong guess used to do.
                Err(CoreError::Llm(e)) if rook_llm::retry::names_the_context(&e) && !shrunk => {
                    shrunk = true;
                    self.unconfirmed_live_window = false;
                    // Catalog metadata cannot undo the smaller budget for this route's retry.
                    checked_window = true;
                    let assumed = self.budget.window;
                    let (smaller, reason) = match rook_llm::retry::reported_context_window(&e) {
                        Some(window) => (
                            self.rook.learn_window(self.provider.as_ref(), window.min(assumed)),
                            format!("The endpoint reported a context window of {window} tokens."),
                        ),
                        None => (
                            (used.saturating_mul(3) / 4).max(4096).min(assumed),
                            format!("The endpoint refused a request with about {used} input tokens."),
                        ),
                    };
                    self.budget = crate::compaction_policy::budget(
                        &self.rook.config,
                        self.provider.configured_source(),
                        smaller,
                    );
                    let said = format!(
                        "{reason} Budgeting {smaller} tokens for this turn and retrying against the smaller window. \
                         `[agent] context_window` can set the initial budget."
                    );
                    let refusal = rook_llm::truncate(&self.vault.redact(&e.to_string()), 8192);
                    self.rook
                        .log(self.session, EventKind::Note, "window", &format!("{said}\n{refusal}"))
                        .ok();
                    self.report_adjustment(said);
                    if self
                        .compact(
                            Some(self.began_at_seq),
                            tool_tokens,
                            layout.fixed_tokens.saturating_add(input_overhead),
                        )
                        .await
                    {
                        outcome.compactions += 1;
                        (messages, source_manifest, layout) = self.request_messages(prompt)?;
                    }
                    input_overhead = 0;
                    continue;
                }
                Err(CoreError::Llm(e))
                    if matches!(e.terminal_cause(), rook_llm::LlmError::Status { status: 400 | 422, .. })
                        && images_in(&messages) > 0 =>
                {
                    return Err(CoreError::Other(format!(
                        "The model rejected a request containing images. Check that the selected model supports image input and these file formats. Images were not removed: {}",
                        self.vault.redact(&e.to_string()),
                    )));
                }
                Err(CoreError::Llm(e)) => return Err(CoreError::Other(self.vault.redact(&e.to_string()))),
                Err(e) => return Err(e),
            };
            let thinking = assembler.reasoning().to_string();
            if !thinking.is_empty() {
                self.rook
                    .log(
                        self.session,
                        EventKind::Reasoning,
                        &history::reasoning_identity(
                            self.rook,
                            self.provider.id(),
                            assembler.dispatch().or(self.provider.dispatch_identity().as_ref()),
                        ),
                        &self.vault.redact(&thinking),
                    )
                    .ok();
            }
            let dispatch = assembler.dispatch().cloned();
            let unconfirmed = self.unconfirmed_reason(
                &assembler,
                "The model stream ended without confirmed completion. Its partial text and reported usage were retained.",
            );
            let route_complete = unconfirmed.is_none();
            let route_usage_reported = assembler.usage_reported();
            let mut response = assembler.finish();
            let echoed = self.screen_report() && crate::sources::tool_result_echo(&response.message.content);
            if echoed {
                // Preserve billing and route metadata, never replay the envelope
                // as assistant speech or adopt calls embedded in the observation.
                response.message.content.clear();
                response.message.reasoning.clear();
                response.message.tool_calls.clear();
            }
            // Read back either way. Without native tools the object is the
            // only way a call arrives; with them, a small model still writes
            // one as text some of the time, and the turn ended with nothing
            // called. Only a tool that was offered is taken as called.
            let offered = |name: &str| {
                focus.as_ref().map_or_else(
                    || self.tool_specs().iter().any(|t| t.name == name),
                    |tools| tools.iter().any(|t| t == name),
                )
            };
            if !echoed && route_complete && response.stop_reason.allows_tool_calls() {
                rook_llm::prompted::adopt(&mut response, offered);
                // And in the thinking, where one arrived: a model that writes its
                // call in `reasoning_content` and nothing in `content` ended the
                // turn mid-task, with the call written out in the transcript.
                rook_llm::prompted::adopt_thought(&mut response, &thinking, offered);
            } else {
                // Preserve visible text and usage while dropping calls and
                // opaque replay state from incomplete or refused generations.
                response.message.tool_calls.clear();
                response.message.reasoning.clear();
            }

            let revision_call = revise_echo && !response.message.tool_calls.is_empty();
            if revision_call {
                response.message.tool_calls.clear();
                response.message.reasoning.clear();
                response.message.content.clear();
            }
            if self.screen_report() && response.message.has_visible_text() {
                on_progress(Progress::Delta(&Delta::Text(response.message.content.clone())));
            }
            if confirm_completion && !response.message.tool_calls.is_empty() {
                return Err(CoreError::Other(
                    "Expected a completion report. No tools were run for the confirmation.".into(),
                ));
            }
            confirm_completion = false;
            if auto_steps
                && step_limit == self.max_steps
                && outcome.steps == step_limit
                && !response.message.tool_calls.is_empty()
                && !format_revision
            {
                step_limit = step_limit.saturating_add(step_limit.min(100));
                let note = format!("Auto · max_steps {} → {step_limit} for this turn", self.max_steps);
                self.rook.log(self.session, EventKind::Note, "auto", &note)?;
                self.report_adjustment(note);
            }
            // A format-only retry must never replay a side effect, even if a
            // provider emits a call that was not offered.
            if format_revision && !response.message.tool_calls.is_empty() {
                outcome.stopped = "goal_unresolved".into();
                if let Some(rejection) = open_goal_check {
                    rejection.explain(&mut outcome);
                }
                return Ok((outcome, true));
            }
            // Unsigned calls with a duplicate ID are executed once. Use that
            // same batch for persistence and execution. Provider-owned state
            // requires the original envelope, which record() validates.
            let mut dropped = Vec::new();
            if response.message.reasoning.is_empty() {
                let mut seen = std::collections::BTreeSet::new();
                response.message.tool_calls.retain(|call| {
                    let first = seen.insert(call.id.clone());
                    if !first {
                        dropped.push((call.id.clone(), call.name.clone()));
                    }
                    first
                });
            }

            // Only when it is at least what the text plainly weighs. A provider
            // reporting less than that is not counting what this needs counted —
            // several local servers report a constant — and under-counting is
            // the direction that ends a turn with a limit error.
            let reported = budget::reported_input(
                &response.usage,
                dispatch.as_ref().or(self.provider.dispatch_identity().as_ref()),
            );
            if let Some(overhead) = reported.checked_sub(estimated) {
                input_overhead = overhead;
            }

            let reply = std::slice::from_ref(&response.message);
            let reply_tokens =
                if native_tools { measure(reply) } else { measure(&rook_llm::prompted::history(reply)) };
            on_progress(Progress::Context {
                used: estimated.saturating_add(input_overhead).saturating_add(reply_tokens),
                size: self.budget.window,
            });

            outcome.input_tokens += response.usage.input_tokens;
            outcome.output_tokens += response.usage.output_tokens;
            outcome.cached_tokens += response.usage.cache_read_tokens;
            on_progress(Progress::Spent {
                input: outcome.input_tokens,
                output: outcome.output_tokens,
                cached: outcome.cached_tokens,
            });

            let (selected, phase) = match &self.routing {
                Some((selected, target)) => (
                    selected.as_str(),
                    if self.routed {
                        "implementation"
                    } else if crate::phase_routing::implementing(self.rook, self.session, selected, target)? {
                        "implementation_held"
                    } else {
                        "analysis"
                    },
                ),
                None => (self.provider.id(), "ordinary"),
            };
            let mut route =
                crate::model_route::Receipt::new(selected, phase, dispatch, &response, &self.vault);
            route.complete = route_complete;
            route.usage_reported = route_usage_reported;
            route.elapsed_ms = route_started.elapsed().as_millis().min(u128::from(u64::MAX)) as u64;
            route.price(&self.rook.config);
            let recorded = match crate::provider_history::record(
                self.rook,
                self.session,
                &response,
                &self.vault,
                Some(&route),
            ) {
                Ok(seq) => seq,
                Err(error) => {
                    // A response too large to retain was still billed. Stopping
                    // before effects must not erase that cost on goal resume.
                    self.rook
                        .store
                        .append_event(
                            self.session,
                            rook_store::NewEvent::new(
                                EventKind::Note,
                                rook_store::Kind::Message,
                                b"response could not be retained",
                            )
                            .label("usage")
                            .usage(response.usage.input_tokens, response.usage.output_tokens),
                        )
                        .ok();
                    return Err(error);
                }
            };
            let has_answer = response.message.has_visible_text();
            if has_answer {
                outcome.reply = response.message.content.clone();
            }

            self.refresh_managed_work()?;
            if self.managed_stopped()? {
                outcome.stopped = "work_paused".into();
                break;
            }

            if let Some(note) = unconfirmed {
                self.rook.log(self.session, EventKind::Note, "model incomplete", &note)?;
                return Err(CoreError::Other(note));
            }

            // The provider may report the full cost only at the end of the
            // stream. Record the charge above, then stop before any new effects,
            // classifier request or other inference on an exhausted run.
            if let Some(reason) = self.managed_limit(&outcome) {
                outcome.stopped = reason.into();
                outcome.reply =
                    format!("Managed task reached its {reason} limit. No further actions were started.");
                self.rook.log(self.session, EventKind::Note, reason, &outcome.reply)?;
                break;
            }
            if echoed || revision_call {
                outcome.reply.clear();
                if echoed
                    && !echo_seen
                    && response.stop_reason.allows_tool_calls()
                    && outcome.steps < step_limit
                    && !self.overspent(&outcome)
                    && !self.out_of_time()
                {
                    echo_seen = true;
                    revise_echo = true;
                    self.rook.log(
                        self.session,
                        EventKind::Note,
                        "report retry",
                        "Tool result echoed. Requesting findings without tools.",
                    )?;
                    continue;
                }
                outcome.stopped = "blocked".into();
                outcome.reply = "The model did not provide a report after reading the evidence. No tool output was published as a report.".into();
                self.rook.log(self.session, EventKind::Note, "report incomplete", &outcome.reply)?;
                return Ok((outcome, true));
            }
            revise_echo = false;

            // What goes back to the model at the next step, thinking and all.
            // A provider with a place of its own for it — Anthropic signs
            // blocks and they ride on the message already — needs no second
            // copy as text; every other one hands the model back its answer
            // and its calls and nothing it worked out, so it works it out
            // again, every step.
            let carried = match response.message.reasoning.is_empty() {
                false => response.message.clone(),
                true => Message {
                    content: with_thinking(
                        Some(crate::context::shorten_thinking(
                            &thinking,
                            self.rook.config.agent.max_reasoning_tokens,
                        ))
                        .filter(|kept| !kept.is_empty()),
                        &response.message.content,
                    ),
                    ..response.message.clone()
                },
            };
            let (carried, _) = crate::provider_history::redacted_message(&carried, &self.vault)?;
            for call in &carried.tool_calls {
                on_progress(Progress::Delta(&Delta::ToolCall(call.clone())));
            }

            // Some compatible servers use a normal stop reason for tool calls.
            if response.message.tool_calls.is_empty() {
                // Said while this was answering, and the answer is now in front
                // of it: the turn is not over, whatever the model thinks. Left
                // in the queue it would reach the next prompt instead, folded
                // into it, which is not where the person put it.
                let said = self.incoming()?;
                if self.managed_stopped()? {
                    outcome.stopped = "work_paused".into();
                    break;
                }
                if said.is_empty() {
                    // Handed to the model once, so it can answer from them: a
                    // parent that started three readers and ended the turn was
                    // asked what it found and made a number up, with the
                    // readers' answers appended below where it never looked.
                    // A second time they go to the reply, or a model that
                    // keeps starting readers keeps the turn open.
                    if let Some(left) = drain_uncollected(&mut nursery, &mut outcome).await {
                        if !handed_left {
                            handed_left = true;
                            self.rook.log(self.session, EventKind::Note, "sub-agents", &left).ok();
                            messages.push(carried.clone());
                            messages.push(Message::user(crate::sources::data(
                                "subagent_report",
                                "collected child turns",
                                &left,
                            )));
                            continue;
                        }
                        outcome.reply.push_str(&format!("\n\n{left}"));
                    }
                    // Once. A model that slips twice is one that cannot write
                    // the answer any other way, and a second ask spends a turn
                    // to be told so again.
                    if self.rook.config.agent.one_script
                        && !asked_for_one_script
                        && response.stop_reason.allows_tool_calls()
                    {
                        let known: std::collections::BTreeSet<_> =
                            messages.iter().flat_map(|m| crate::script::scripts(&m.content)).collect();
                        let mine = crate::script::scripts(&response.message.content);
                        if let Some(slip) = crate::script::slipped(&mine, &known) {
                            asked_for_one_script = true;
                            let note = crate::script::say_again(slip, &known);
                            self.rook.log(self.session, EventKind::Note, "one script", &note).ok();
                            messages.push(carried.clone());
                            messages.push(Message::user(&note));
                            continue;
                        }
                    }
                    // Once. A reply cut at the output limit is not an answer
                    // and not a call — a delegation ended inside a fenced JSON
                    // object, with nothing called. Asked to go on, a call gets
                    // written whole and an answer gets finished.
                    //
                    // The stop reason alone was not enough to tell: Ollama says
                    // `stop` for a reply it truncated, so a call cut in half
                    // arrived looking like an ordinary answer, and the model
                    // wrote its previous call again. A half-written object
                    // naming a tool that was offered is the same cut, read off
                    // the text.
                    let incomplete_call = if response.stop_reason.allows_tool_calls() {
                        rook_llm::prompted::incomplete_call_name(&response.message.content, |name| {
                            self.tool_specs().iter().any(|t| t.name == name)
                        })
                    } else {
                        None
                    };
                    let cut =
                        response.stop_reason == rook_llm::StopReason::MaxTokens || incomplete_call.is_some();
                    if cut && !asked_to_go_on && outcome.steps < step_limit {
                        if response.stop_reason == rook_llm::StopReason::MaxTokens && route_complete {
                            self.raise_output(&mut raised_output, output_budget)?;
                        }
                        asked_to_go_on = true;
                        let instruction = if let Some(name) = &incomplete_call {
                            format!(
                                "The `{name}` call was incomplete and did not run. Reissue it as one \
                                 complete tool call using the advertised arguments, or explain what is missing."
                            )
                        } else {
                            messages.push(carried.clone());
                            GO_ON.into()
                        };
                        self.rook.log(self.session, EventKind::Note, "cut off", &instruction).ok();
                        messages.push(Message::user(&instruction));
                        continue;
                    }
                    let did_something = !outcome.tools_called.is_empty() || !outcome.delegated.is_empty();
                    // Once. A small model does the work and stops without a
                    // word — read the file, found the number, said nothing —
                    // and every front end renders that as a hang. Asked, it
                    // says what it found; asked twice, it had nothing to say.
                    if !cut
                        && response.stop_reason.allows_tool_calls()
                        && (did_something || (self.depth == 0 && !self.checking))
                        && outcome.steps < step_limit
                        && !self.overspent(&outcome)
                        && !self.out_of_time()
                        && completion_retries == 0
                        && !has_answer
                        && !asked_to_say
                    {
                        asked_to_say = true;
                        self.rook.log(self.session, EventKind::Note, "say it", SAY_IT).ok();
                        if did_something {
                            messages.push(carried.clone());
                        }
                        messages.push(Message::user(SAY_IT));
                        continue;
                    }
                    let unfinished_goal_reply = open_goal_check.as_ref().is_some_and(|rejection| {
                        cut || !finished(response.stop_reason.as_str())
                            || rejection.needs_revision(&response.message.content)
                    });
                    // Take this from the same execution that produced the candidate.
                    // A later managed-work retry must not certify a different plan.
                    let checklist_gap = if self.turn_checklist
                        && !cut
                        && !unfinished_goal_reply
                        && response.stop_reason == rook_llm::StopReason::EndTurn
                        && has_answer
                    {
                        checks::ChecklistGap::from_plan(self.active_checklist()?)
                    } else {
                        None
                    };
                    // EndTurn closes a model message, including a progress-only
                    // "Let me delegate three sweeps". Check its intent before
                    // treating it as the end of the user's task. Checkers already
                    // have their own verdict protocol and must not check themselves.
                    if !self.checking
                        && !cut
                        && !unfinished_goal_reply
                        && response.stop_reason == rook_llm::StopReason::EndTurn
                        && has_answer
                    {
                        let window = self.budget.window;
                        let decision = self
                            .completion_check(
                                task,
                                corrections.history.as_deref().unwrap_or(task),
                                &response.message.content,
                                &mut outcome,
                                did_something,
                                &mut on_progress,
                            )
                            .await;
                        worth_compacting |= self.budget.window < window;
                        // A new instruction can arrive during the check too.
                        let said = self.incoming()?;
                        if self.managed_stopped()? {
                            outcome.stopped = "work_paused".into();
                            break;
                        }
                        if !said.is_empty() {
                            messages.push(carried.clone());
                            if self.hear_all(said, &mut messages, &mut on_progress, &mut corrections)? {
                                checked_goal = false;
                                open_goal_check = None;
                                completion_retries = 0;
                                outcome.reply.clear();
                            }
                            continue;
                        }
                        // A successful dispatch, including delegation into a worktree,
                        // does not establish that the parent received all outputs.
                        // Managed runs review their original goal separately. A turn
                        // output contract writes its own file after classification.
                        let missing = if matches!(decision, Ok(crate::completion::Action::Finish))
                            && self.managed_work.is_none()
                            && self.options.output.is_none()
                            && original.as_ref().is_none_or(|request| !request.excerpt)
                        {
                            corrections.output_request(task).and_then(|request| {
                                crate::completion::missing_local_file(&self.tool_ctx, request)
                            })
                        } else {
                            None
                        };
                        let decision = if missing.is_some() {
                            if original.as_ref().is_some_and(|request| request.refused_change)
                                || crate::completion::write_refused_since(
                                    self.rook,
                                    self.session,
                                    self.began_at_seq,
                                )?
                            {
                                Ok(crate::completion::Action::DeniedWrite)
                            } else {
                                Ok(crate::completion::Action::UnsupportedWrite)
                            }
                        } else {
                            decision
                        };
                        // A failed or blocked classifier must stop the turn, but
                        // it cannot make a contradicted file claim publishable.
                        // Preserve the original stop reason and never retry here.
                        let unverified = matches!(decision, Err(_) | Ok(crate::completion::Action::Blocked))
                            && self.completion_activity(task, &outcome).contradicts_write(
                                task,
                                corrections.history.as_deref().unwrap_or(task),
                                &response.message.content,
                            );
                        let hide_draft = unverified
                            || matches!(
                                decision,
                                Ok(crate::completion::Action::Continue
                                    | crate::completion::Action::UnsupportedWrite
                                    | crate::completion::Action::DeniedWrite)
                            );
                        if hide_draft {
                            self.rook.log(
                                self.session,
                                EventKind::Note,
                                crate::completion::PROGRESS_DRAFT,
                                &recorded.seq.to_string(),
                            )?;
                        }
                        match decision {
                            Ok(crate::completion::Action::Finish) => {}
                            Ok(
                                action @ (crate::completion::Action::Continue
                                | crate::completion::Action::UnsupportedWrite),
                            ) if completion_retries < 2 => {
                                reminder = if action == crate::completion::Action::UnsupportedWrite {
                                    missing.unwrap_or_else(|| crate::completion::CHECK_WRITE.to_owned())
                                } else {
                                    crate::completion::CONTINUE.to_owned()
                                };
                                completion_retries += 1;
                                self.rook.log(self.session, EventKind::Note, "completion", &reminder)?;
                                // Keep completed tool exchanges in context. Replaying a progress
                                // draft and its reasoning steers the retry toward another promise.
                                outcome.reply.clear();
                                continue;
                            }
                            decision => {
                                let (stopped, note) = match decision {
                                    Ok(crate::completion::Action::DeniedWrite) => (
                                        "blocked", missing.map_or_else(|| crate::completion::DENIED_WRITE.to_owned(), |note| format!("{} {note}", crate::completion::REFUSAL_REVIEW)),
                                    ),
                                    Ok(crate::completion::Action::UnsupportedWrite) => (
                                        "incomplete", missing.unwrap_or_else(|| crate::completion::WRITE_UNVERIFIED.to_owned()),
                                    ),
                                    Ok(crate::completion::Action::Blocked) => (
                                        "blocked",
                                        "the model reported a refusal or blocker; requested work remains unchecked or incomplete".to_owned(),
                                    ),
                                    Ok(_) => (
                                        "incomplete",
                                        "the model repeatedly announced further work without performing it"
                                            .to_owned(),
                                    ),
                                    Err(note) => (
                                        if self.out_of_time() {
                                            "time"
                                        } else if self.overspent(&outcome) {
                                            "budget"
                                        } else {
                                            "completion_unchecked"
                                        },
                                        note,
                                    ),
                                };
                                outcome.stopped = stopped.into();
                                if stopped == "completion_unchecked" && checklist_gap.is_some() {
                                    outcome.open_questions.push(checks::UNCHECKED_PLAN.into());
                                }
                                self.rook.log(self.session, EventKind::Note, stopped, &note)?;
                                if unverified {
                                    outcome.reply = crate::completion::WRITE_UNVERIFIED.into();
                                } else if hide_draft {
                                    outcome.reply.clone_from(&note);
                                }
                                self.report(Reported::Open(note));
                                if let Some(rejection) = open_goal_check {
                                    rejection.explain(&mut outcome);
                                    return Ok((outcome, true));
                                }
                                return Ok((outcome, hide_draft));
                            }
                        }
                    }
                    // Skip the rejected draft when replaying the session. Planning
                    // and finishing an existing list each get one bounded reminder.
                    if let Some(gap) = checklist_gap {
                        let reminded =
                            if gap.missing { &mut reminded_missing_plan } else { &mut reminded_checklist };
                        self.rook.log(
                            self.session,
                            EventKind::Note,
                            crate::completion::PROGRESS_DRAFT,
                            &recorded.seq.to_string(),
                        )?;
                        self.rook.log(self.session, EventKind::Note, "open checklist", &gap.open)?;
                        if !*reminded
                            && outcome.steps < step_limit
                            && !self.overspent(&outcome)
                            && !self.out_of_time()
                        {
                            *reminded = true;
                            completion_retries = 0;
                            outcome.reply.clear();
                            messages.push(Message::user(gap.reminder));
                            continue;
                        }
                        outcome.stopped = "incomplete".into();
                        outcome.open_questions.push(gap.open.clone());
                        outcome.reply = format!("Task incomplete. Use /continue to resume.\n\n{}", gap.open);
                        return Ok((outcome, true));
                    }
                    // Review the candidate only after completion classification.
                    // A progress update may precede the action the checker needs
                    // to inspect. Review once per user instruction and only
                    // after the turn has attempted work.
                    // The front end's turn only: a checker checking itself
                    // against the claim it was handed, or a sub-task checked
                    // against its errand, is a checker per step at every depth.
                    if !cut
                        && !unfinished_goal_reply
                        && response.stop_reason.allows_tool_calls()
                        && self.policy.stance() == Stance::Autonomous
                        && self.managed_work.is_none()
                        && self.depth == 0
                        && !self.checking
                        && (!checked_goal || format_revision)
                        // A continuation can report earlier work without a new
                        // tool call. An excerpt can also hide earlier results.
                        && (did_something || original.as_ref().is_some_and(|request| {
                            request.last_tool_result.is_some() || request.excerpt
                        }))
                    {
                        checked_goal = true;
                        // Autonomy is a task and its boundaries; with no goal
                        // set for the session, the task is what this turn was
                        // asked. Without that, `rook run` at autonomous checked
                        // nothing, which is the stance with nobody else to.
                        let goal = self.rook.goal(self.session).ok().flatten();
                        let review = checks::GoalReview {
                            goal: goal.as_deref().unwrap_or(task),
                            turn: goal.as_ref().map(|_| task),
                            latest: corrections.history.as_deref(),
                            reply: Some(&response.message.content),
                        };
                        let (report, verdict, stopped_remote) =
                            self.goal_check(review, &mut outcome, &mut on_progress).await;
                        let said = self.incoming()?;
                        if !said.is_empty() {
                            messages.push(carried.clone());
                            if self.hear_all(said, &mut messages, &mut on_progress, &mut corrections)? {
                                self.rook
                                    .log(self.session, EventKind::Note, "goal check superseded", &report)
                                    .ok();
                                checked_goal = false;
                                open_goal_check = None;
                                completion_retries = 0;
                                outcome.reply.clear();
                                needs_live_window_refresh = true;
                                continue;
                            }
                            messages.pop();
                        }
                        self.rook.log(self.session, EventKind::Note, "goal check", &report).ok();
                        // A stopped worker may be expected (e.g. a status inquiry).
                        // Require an actual verdict before presenting the draft as
                        // final. Never repeat a peer action to resolve uncertainty.
                        if !matches!(verdict, Some("holds" | "fails"))
                            && let Some(summary) = stopped_remote
                        {
                            self.rook.log(
                                self.session,
                                EventKind::Note,
                                crate::completion::PROGRESS_DRAFT,
                                &recorded.seq.to_string(),
                            )?;
                            outcome.stopped = "goal_unresolved".into();
                            outcome.reply = format!(
                                "Remote work stopped and the parent goal could not be verified.\n{summary}"
                            );
                            outcome.open_questions.push(format!("{}\n{report}", outcome.reply));
                            return Ok((outcome, true));
                        }
                        if format_revision && verdict != Some("holds") {
                            outcome.stopped = "goal_unresolved".into();
                            checks::GoalRejection { draft: None, report }.explain(&mut outcome);
                            return Ok((outcome, true));
                        }
                        match verdict {
                            Some("fails") => {
                                // "Put it right" was the whole of this, and it
                                // presumes the goal is a state the workspace
                                // can be put into. Asked to *check* a claim, a
                                // turn reported truthfully that the claim was
                                // false, was told the check failed and to put
                                // it right, and edited the very function it had
                                // been asked to judge — writing in its own
                                // reasoning that the instruction had changed
                                // and it would follow the newer one. Two models
                                // did it, the larger one with its eyes open.
                                // A checker is a second opinion and not an
                                // order, so disagreeing with it is a move the
                                // turn is allowed to have.
                                let told = format!(
                                    "Checked against the goal before finishing, and the check \
                                     fails:\n\n{}\n\nContinue the user's task and give your own \
                                     answer. {} For a requested finding, preserve the \
                                     subject you were asked to check.",
                                    crate::sources::data("checker_report", "goal verification", &report),
                                    checks::correction(&report)
                                );
                                open_goal_check = Some(checks::GoalRejection {
                                    draft: Some(rook_store::ObjectId::of(
                                        response.message.content.trim().as_bytes(),
                                    )),
                                    report,
                                });
                                messages.push(carried.clone());
                                messages.push(Message::user(&told));
                                needs_live_window_refresh = true;
                                continue;
                            }
                            Some("holds") => {}
                            // Not a pass and not a fail: the one thing this exists
                            // to make visible to the person, rather than to bury.
                            _ => self.report(Reported::Open(format!(
                                "whether the goal was met could not be settled: {report}"
                            ))),
                        }
                    }
                    if let Some(name) = incomplete_call.as_deref() {
                        let note = format!(
                            "The turn stopped with an incomplete `{name}` call. That call did not run."
                        );
                        self.rook.log(self.session, EventKind::Note, "incomplete", &note)?;
                        outcome.stopped = "incomplete".into();
                        outcome.reply.clone_from(&note);
                        self.report(Reported::Open(note));
                    } else {
                        outcome.stopped = response.stop_reason.as_str().into();
                    }
                    // Ending on the output limit is the model having no room to
                    // finish, not a turn that finished: asked once to go on it
                    // was cut again, and a reply cut mid-call writes nothing.
                    // Three hours of reading and no edit was this, and nothing
                    // said which number to change.
                    if outcome.stopped == "max_tokens" {
                        let output_budget = receipt.completed_output_limit().unwrap_or(output_budget);
                        let detail = if has_answer {
                            "The model's answer ended at the output limit."
                        } else if !thinking.trim().is_empty() {
                            "The model reached its output limit after emitting reasoning and before returning an answer."
                        } else {
                            "The model reached its output limit before returning an answer."
                        };
                        self.report(Reported::Open(format!(
                            "{detail} Rook requested up to {output_budget} output tokens for this call. \
                             The configured `[agent] max_output_tokens` is {} (0 selects an automatic budget).",
                            self.rook.config.agent.max_output_tokens
                        )));
                    }
                    if unfinished_goal_reply && let Some(rejection) = open_goal_check {
                        if finished(&outcome.stopped) {
                            outcome.stopped = "goal_unresolved".into();
                        }
                        rejection.explain(&mut outcome);
                        return Ok((outcome, true));
                    }
                    let unfinished_progress =
                        completion_retries > 0 && (cut || !finished(&outcome.stopped) || !has_answer);
                    if unfinished_progress && finished(&outcome.stopped) {
                        outcome.stopped = "incomplete".into();
                        outcome.reply = if reminder != crate::completion::CONTINUE {
                            crate::completion::WRITE_UNVERIFIED
                        } else {
                            crate::completion::UNFINISHED
                        }
                        .into();
                        self.rook.log(self.session, EventKind::Note, "incomplete", &outcome.reply)?;
                        self.report(Reported::Open(outcome.reply.clone()));
                    }
                    if self.depth == 0 && !self.checking && finished(&outcome.stopped) && !has_answer {
                        outcome.stopped = "incomplete".into();
                        outcome.reply = "The model ended the turn without saying anything. The task is incomplete. Use /continue to resume.".into();
                        self.rook.log(self.session, EventKind::Note, "incomplete", &outcome.reply)?;
                        self.report(Reported::Open(outcome.reply.clone()));
                        return Ok((outcome, true));
                    }
                    // A turn that said nothing at any step ends in silence every
                    // front end renders as a hang. Set here rather than logged:
                    // the transcript records what the model said, and it said
                    // nothing.
                    if outcome.reply.is_empty() {
                        outcome.reply = format!(
                            "(the model ended the turn without saying anything — {})",
                            outcome.stopped
                        );
                    }
                    return Ok((outcome, incomplete_call.is_some() || unfinished_progress));
                }
                messages.push(carried.clone());
                if self.hear_all(said, &mut messages, &mut on_progress, &mut corrections)? {
                    checked_goal = false;
                    open_goal_check = None;
                    completion_retries = 0;
                    outcome.reply.clear();
                }
                continue;
            }

            completion_retries = 0;
            // The model-visible copy is masked. Tool execution still needs
            // the original paths/arguments supplied for this call.
            let asked = Message { tool_calls: response.message.tool_calls, ..carried };
            messages.push(crate::provider_history::redacted_message(&asked, &self.vault)?.0);

            let mut repeated_reads = false;
            for call in &asked.tool_calls {
                // Pausing during one call must not execute the rest of a batch
                // that the model requested before the user pressed pause.
                self.refresh_managed_work()?;
                if self.managed_stopped()? {
                    outcome.stopped = "work_paused".into();
                    break 'turn;
                }
                // Earlier calls in a batch can consume time or child tokens.
                if let Some(reason) = self.managed_limit(&outcome) {
                    outcome.stopped = reason.into();
                    outcome.reply = format!("Managed task reached its {reason} limit during tool execution.");
                    self.rook.log(self.session, EventKind::Note, reason, &outcome.reply)?;
                    break 'turn;
                }
                // The same call answered the same way twice is a loop, not a
                // question: a model verified one claim five times over, told
                // `fails` each time, until the sub-agent ceiling ended it. The
                // third is refused and pointed at the answer it has. Same
                // result is the test, so a command run again after an edit is
                // not caught by it.
                crate::provider_history::begin(self.rook, self.session, recorded.state, &call.id)?;
                let mut timing = crate::diagnostics::Timer::start(
                    self.rook,
                    self.session,
                    crate::diagnostics::Phase::ToolDispatch,
                );
                self.tool_ctx.literal_read = focused
                    && call.name == "read_file"
                    && local_coder::preparing_edit(corrections.history.as_deref().unwrap_or(prompt));
                self.tool_ctx.trace = timing.trace();
                self.tool_ctx.propagate_trace = self.rook.config.telemetry.propagate_trace;
                let (mut result, failed, recorded_seq) = if focus
                    .as_ref()
                    .is_some_and(|tools| !tools.contains(&call.name))
                {
                    let refusal =
                        "Not offered on this step. Call tool_status for the full catalog.".to_owned();
                    let seq = self.rook.log(self.session, EventKind::ToolResult, &call.name, &refusal)?;
                    (refusal, true, Some(seq))
                } else {
                    match self.cycle_refusal(call, nursery.live_poll(call))? {
                        Some((said, seq)) => {
                            repeated_reads |= call.name == "read_file";
                            (said, true, Some(seq))
                        }
                        _ => {
                            let done = self
                                .dispatch_recorded(call, &mut outcome, &mut on_progress, &crew, &mut nursery)
                                .await;
                            match done {
                                Ok(done) => done,
                                Err(error) => {
                                    timing.finish(crate::diagnostics::Status::Failed, None);
                                    return Err(error);
                                }
                            }
                        }
                    }
                };
                let first_log = self.depth == 0
                    && self.managed_work.is_some()
                    && self.policy.is_scheduled()
                    && self.policy.stance() == rook_tools::policy::Stance::ReadOnly
                    && corrections.history.is_none()
                    && asked.tool_calls.len() == 1
                    && dropped.is_empty()
                    && recorded_seq.is_some()
                    && outcome.tools_called == ["read_file"]
                    && call.name == "read_file"
                    && self.model_log_path.as_ref().is_some_and(|path| {
                        call.arguments == serde_json::json!({"path":path,"summary":"errors_24h"})
                    })
                    && !result.is_empty()
                    && result.len() <= 16384;
                let exact_log = first_log && !failed;
                let prose_log = first_log && failed && rook_tools::files::unsupported_log(&result);
                let receipt = if exact_log {
                    Some(result.clone())
                } else if !failed
                    && self.focus_allowed()
                    && self.depth == 0
                    && self.managed_work.is_none()
                    && self.options.output.is_none()
                    && corrections.history.is_none()
                    && open_goal_check.is_none()
                    && asked.tool_calls.len() == 1
                    && dropped.is_empty()
                    && recorded_seq.is_some()
                    && self.scope.same_subject(task, &call.arguments)
                    && !task.contains(['\n', ';'])
                    && !task
                        .to_lowercase()
                        .split_whitespace()
                        .any(|word| matches!(word, "and" | "then" | "also" | "и" | "затем" | "потом"))
                {
                    self.scope.receipt(&call.name, &result)
                } else {
                    None
                };
                let recorded_body = rook_store::ObjectId::of(result.as_bytes());
                for (_, name) in dropped.iter().filter(|(id, _)| *id == call.id) {
                    result.push_str(&format!(
                        "\n\n[`{name}` came with this same call id and was not made — one id per \
                         call, and it can be asked for again]"
                    ));
                }
                // The execution journal also retains answers from built-ins
                // that log SkillLoaded/Error instead of their own ToolResult.
                // Their live link is independent of the model's source envelope.
                let recorded = self
                    .rook
                    .store
                    .get_session(self.session)
                    .ok()
                    .flatten()
                    .and_then(|m| recorded_seq.or_else(|| m.next_seq.checked_sub(1)))
                    .and_then(|seq| self.rook.store.events(self.session, seq, 1).ok())
                    .and_then(|events| events.into_iter().next())
                    .filter(|e| {
                        e.record.kind == EventKind::ToolResult
                            && e.record.label == call.name
                            && e.record.body == recorded_body
                    });
                let result_seq = recorded.as_ref().map(|event| event.seq);
                // A delivered tool result can justify the same confirmation
                // after the underlying state has changed during the revision.
                if let Some(rejection) = &mut open_goal_check
                    && let Some(seq) = result_seq
                    && checks::observed_tool_result(self.rook, self.session, &call.name, failed, seq)
                {
                    rejection.draft = None;
                }
                let loaded_body =
                    call.name == LOAD_SKILL && call.arguments.get("resource").is_none() && !failed;
                if call.name == crate::work::managed::blocked::TOOL && !failed {
                    outcome.reply = result.clone();
                }
                let mut summary = None;
                if !failed && self.rook.config.agent.tool_cycle_guard {
                    if CHANGES_FILES.contains(&call.name.as_str()) {
                        reads = crate::results::ReadWindow::default();
                        repeated_reads = false;
                    } else if call.name == "read_file"
                        && let Some(path) = call.arguments.get("path").and_then(|v| v.as_str())
                        && let Some(seq) = result_seq
                    {
                        let (compact, warn) = reads.observe(&messages, path, &result, seq);
                        summary = compact;
                        repeated_reads |= warn;
                    }
                }
                let shown = if let Some(summary) = summary {
                    summary
                } else if loaded_body {
                    result
                } else {
                    match recorded.as_ref() {
                        Some(event) => crate::results::fresh(event, &result),
                        None => crate::sources::tool_result(&call.name, &result),
                    }
                };
                if loaded_body {
                    let name = outcome.skills_loaded.last().map(String::as_str).unwrap_or(LOAD_SKILL);
                    source_manifest.add_loaded_skill(name, &shown);
                }
                let mut message = Message::tool_result(&call.id, shown);
                if let Some(event) = recorded.as_ref() {
                    crate::tool_images::for_request(self.rook, event, &mut message)?;
                }
                let has_images = !message.images.is_empty();
                messages.push(message);
                if has_images && crate::tool_images::bound(&mut messages) > 0 {
                    input_overhead = 0;
                    worth_compacting = true;
                }
                // The journal supplies the exact result sequence even when a
                // phase note follows it. Bind images before adding diagnostics.
                timing.finish(
                    if failed {
                        crate::diagnostics::Status::Failed
                    } else {
                        crate::diagnostics::Status::Completed
                    },
                    result_seq,
                );
                on_progress(Progress::ToolDone { name: &call.name, failed, result_seq });
                // A small model can treat the parser diagnostic as a final
                // answer. Only retry this exact scheduled read, with a second
                // separately authorized and journaled projection of that file.
                if prose_log
                    && let Some(path) = self.model_log_path.clone()
                    && result_seq.is_some()
                    && self.managed_limit(&outcome).is_none()
                    && !self.managed_stopped()?
                {
                    let pending = self.incoming()?;
                    if self.hear_all(pending, &mut messages, &mut on_progress, &mut corrections)? {
                        checked_goal = false;
                        outcome.reply.clear();
                        continue 'turn;
                    }
                    if self.managed_stopped()? {
                        outcome.stopped = "work_paused".into();
                        break 'turn;
                    }
                    let read = rook_llm::ToolCall {
                        id: format!("events-{}", rook_store::format_session_id(rook_store::new_session_id())),
                        name: "read_file".into(),
                        arguments: serde_json::json!({"path":path,"projection":"log_events"}),
                    };
                    let mut shown = read.clone();
                    shown.arguments["path"] = self.vault.redact(&path).into();
                    on_progress(Progress::Delta(&Delta::ToolCall(shown)));
                    let (events, denied, seq) = self
                        .dispatch_recorded(&read, &mut outcome, &mut on_progress, &crew, &mut nursery)
                        .await?;
                    on_progress(Progress::ToolDone { name: "read_file", failed: denied, result_seq: seq });
                    let report = if denied || seq.is_none() {
                        None
                    } else {
                        rook_tools::files::summarize_log_events(&events)
                    };
                    let pending = self.incoming()?;
                    if self.hear_all(pending, &mut messages, &mut on_progress, &mut corrections)? {
                        checked_goal = false;
                        outcome.reply.clear();
                        continue 'turn;
                    }
                    if self.managed_stopped()? {
                        outcome.stopped = "work_paused".into();
                        break 'turn;
                    }
                    let unavailable = report.is_none();
                    outcome.stopped = if unavailable { "blocked" } else { "scheduled_events_ready" }.into();
                    outcome.reply = self.vault.redact(report.as_deref().unwrap_or(if denied {
                        &events
                    } else {
                        "Cannot verify the complete log evidence."
                    }));
                    self.rook.log(
                        self.session,
                        EventKind::AssistantMessage,
                        "log summary",
                        &outcome.reply,
                    )?;
                    on_progress(Progress::Delta(&Delta::Text(outcome.reply.clone())));
                    return Ok((outcome, unavailable));
                }
                if let Some(answer) = receipt.filter(|_| !exact_log || result_seq.is_some()) {
                    let incoming = self.incoming()?;
                    if incoming.is_empty() && !self.managed_stopped()? {
                        if exact_log {
                            outcome.stopped = "scheduled_log_ready".into();
                        }
                        outcome.reply = self.vault.redact(&answer);
                        self.rook.log(
                            self.session,
                            EventKind::AssistantMessage,
                            "tool receipt",
                            &outcome.reply,
                        )?;
                        on_progress(Progress::Delta(&Delta::Text(outcome.reply.clone())));
                        return Ok((outcome, false));
                    }
                    if self.hear_all(incoming, &mut messages, &mut on_progress, &mut corrections)? {
                        checked_goal = false;
                        outcome.reply.clear();
                    }
                }
                if call.name == crate::work::managed::deferred::TOOL && !failed {
                    outcome.stopped = "work_deferred".into();
                    break 'turn;
                }
                if call.name == crate::work::managed::blocked::TOOL && !failed {
                    outcome.stopped = "work_blocked".into();
                    break 'turn;
                }
            }
            needs_live_window_refresh = true;

            // Told three times that it is asking the same thing again, and
            // asking it again. The refusal was written for a model that would
            // then move on; one that does not spends the whole step budget on
            // it — a hundred and ninety-four steps and six hundred thousand
            // tokens to arrive at "stopped at the step limit", which says
            // nothing about what went wrong. Ending here says it.
            if let Some((reason, stop)) = self.cycle_status() {
                let said = format!(
                    "tool-cycle guard: {reason}; no verified progress. {} The task is not marked complete.",
                    if stop {
                        "The turn was stopped; a new instruction or verified file change can reset this guard."
                    } else if reason == "alternating_tools" {
                        "Two tools keep alternating with unchanged results. Stop this pair and use the recorded evidence or try a different method."
                    } else {
                        "Repeated results despite changing arguments; use the evidence already obtained."
                    }
                );
                if stop || !cycle_warning_reported {
                    self.rook.log(self.session, EventKind::Note, "looping", &said)?;
                    self.report(Reported::Open(said.clone()));
                    messages.push(Message::user(format!("[Rook tool-cycle guard]\n{said}")));
                    cycle_warning_reported = true;
                }
                if stop {
                    stuck = true;
                    // Out through the same door as the step limit, rather than
                    // returning here: a turn that looped has usually already found
                    // the answer — the live one had four passages of the
                    // documentation it was asked for — and ending on the loop
                    // leaves the person with the loop instead of the answer.
                    break;
                }
            } else {
                cycle_warning_reported = false;
            }
            if repeated_reads {
                vary_reads = true;
                let next = self.active_checklist()?.and_then(|plan| {
                    plan.lines()
                        .filter(|line| line.starts_with("- ["))
                        .position(|line| line.starts_with("- [ ] "))
                        .map(|i| i + 1)
                });
                let target = next.map_or_else(
                    || "the current request".to_owned(),
                    |index| format!("open checklist item #{index}"),
                );
                let said = format!(
                    "Repeated file reads made no progress. Change strategy for {target}. \
                     Use saved results to act or answer. If evidence is missing, identify the exact gap \
                     and use a targeted search. Do not bypass the guard with a shell or claim unverified work."
                );
                self.rook.log(self.session, EventKind::Note, "looping", &said)?;
                messages.push(Message::user(format!("[Rook tool-cycle guard]\n{said}")));
            }
        }

        // The two ceilings name themselves on the way out; the other two are
        // told apart here. All four leave through the same door below, which is
        // what asks the model for what it found rather than ending on a limit.
        if !matches!(
            outcome.stopped.as_str(),
            "budget" | "time" | "work_paused" | "work_deferred" | "work_blocked" | "subrecipe_cost_unknown"
        ) {
            outcome.stopped = if stuck { "looping" } else { "max_steps" }.into();
        }
        // The limit is the model's, not the children's: what they were still
        // doing is waited for here as it is at the end of a turn that finished.
        let left = drain_uncollected(&mut nursery, &mut outcome).await;
        let goal_check_pending = open_goal_check.is_some();
        if let Some(rejection) = open_goal_check {
            rejection.explain(&mut outcome);
        }
        let progress_draft_pending = completion_retries > 0;
        if progress_draft_pending && !goal_check_pending {
            outcome.reply = if reminder != crate::completion::CONTINUE {
                crate::completion::WRITE_UNVERIFIED
            } else {
                crate::completion::UNFINISHED
            }
            .into();
        }
        // A turn that ran out of steps with a call as its last word has done
        // work nobody was told about. One more call, with nothing to reach
        // for, so the turn ends on what it found rather than on the limit —
        // and with what its sub-agents brought back in front of it.
        // A looping turn asks even with a reply already in hand: what it has is
        // the sentence it kept repeating on the way into the loop — "I will
        // answer, first let me check" — which is an announcement and not an
        // answer, and it is what the person would otherwise be handed.
        if !goal_check_pending
            && self.managed_limit(&outcome).is_none()
            && !progress_draft_pending
            && !self.composite_cost_unknown.load(std::sync::atomic::Ordering::Acquire)
            && !matches!(outcome.stopped.as_str(), "work_paused" | "work_deferred" | "work_blocked")
            && (stuck || outcome.reply.trim().is_empty())
            && !outcome.tools_called.is_empty()
        {
            if let Some(left) = &left {
                self.rook.log(self.session, EventKind::Note, "sub-agents", left).ok();
                messages.push(Message::user(crate::sources::data(
                    "subagent_report",
                    "collected child turns",
                    left,
                )));
            }
            let told = if stuck { STOP_ASKING } else { OUT_OF_STEPS };
            messages.push(Message::user(told));
            let why = if stuck { "looping" } else { "out of steps" };
            self.rook.log(self.session, EventKind::Note, why, told).ok();
            let native_tools = self.native_tools();
            let mut request = prepare_request(Cow::Borrowed(&messages), native_tools);
            let estimate = measure(&request.messages);
            let mut window = self.budget.window;
            let live_window = self.provider.live_context_window();
            if live_window {
                window = self.refresh_live_ceiling().await;
            }
            let used = fit_tool_results(
                &mut messages,
                &mut request,
                native_tools,
                window.saturating_sub(1),
                estimate,
                0,
            );
            if live_window {
                on_progress(Progress::Context { used, size: window });
            }
            request.effort = Some(self.effort);
            request.context_limit = Some(window);
            request.max_output_tokens = self.room_for_output(window, used)?;
            request.cache_ttl = self.rook.config.agent.cache_ttl();
            let started = std::time::Instant::now();
            let stream = self
                .provider
                .stream_observed(request, self.attempt_observer(crate::model_route::Purpose::FinalAnswer))
                .await
                .map_err(|e| CoreError::Other(e.to_string()))?;
            let assembler = self
                .receive(
                    stream,
                    &mut nursery,
                    &mut nursery_steps,
                    &mut carrying,
                    self.rook.config.agent.stream_idle(),
                    &mut on_progress,
                )
                .await?;
            let unconfirmed = self.unconfirmed_reason(
                &assembler,
                "The final-answer stream ended without confirmed completion. Its partial text and reported usage were retained.",
            );
            let completed = assembler.finish_with_metadata();
            let response = &completed.response;
            outcome.input_tokens += response.usage.input_tokens;
            outcome.output_tokens += response.usage.output_tokens;
            outcome.cached_tokens += response.usage.cache_read_tokens;
            let echo = self.screen_report() && crate::sources::tool_result_echo(&response.message.content);
            let unsupported = !self.checking
                && self.completion_activity(task, &outcome).contradicts_write(
                    task,
                    corrections.history.as_deref().unwrap_or(task),
                    &response.message.content,
                );
            let carrier = if echo {
                rook_store::NewEvent::new(
                    EventKind::Note,
                    rook_store::Kind::Message,
                    b"Final report repeated a tool result",
                )
                .label("incomplete")
            } else if unsupported {
                rook_store::NewEvent::new(
                    EventKind::Note,
                    rook_store::Kind::Message,
                    crate::completion::WRITE_UNVERIFIED.as_bytes(),
                )
                .label("incomplete")
            } else if !response.message.has_visible_text() {
                rook_store::NewEvent::new(
                    EventKind::Note,
                    rook_store::Kind::Message,
                    b"empty final-answer response",
                )
                .label("usage")
            } else {
                rook_store::NewEvent::new(
                    EventKind::AssistantMessage,
                    rook_store::Kind::Message,
                    response.message.content.as_bytes(),
                )
                .label(&response.model)
            }
            .usage(response.usage.input_tokens, response.usage.output_tokens);
            crate::model_route::Auxiliary::new(
                &self.rook.config,
                &self.vault,
                crate::model_route::Purpose::FinalAnswer,
                self.provider.id(),
                &completed,
                started,
            )
            .record(self.rook, self.session, carrier)?;
            if let Some(note) = unconfirmed {
                self.rook.log(self.session, EventKind::Note, "model incomplete", &note)?;
                return Err(CoreError::Other(note));
            }
            if echo {
                outcome.reply = "The model repeated a tool result instead of a final report.".into();
            } else if unsupported {
                outcome.reply = crate::completion::WRITE_UNVERIFIED.into();
            } else if response.message.has_visible_text() {
                outcome.reply = completed.response.message.content;
                if self.screen_report() {
                    on_progress(Progress::Delta(&Delta::Text(outcome.reply.clone())));
                }
            }
        } else if let Some(left) = &left {
            outcome.reply.push_str(&format!("\n\n{left}"));
        }
        // For a front end, which renders silence as a hang. A child's silence
        // is the parent's to report, by what the child called.
        if self.depth == 0 && outcome.reply.is_empty() {
            outcome.reply =
                format!("(the model ended the turn without saying anything — {})", outcome.stopped);
        }
        Ok((outcome, goal_check_pending || progress_draft_pending))
    }

    /// Skip every prompt: run whatever the deny list does not forbid.
    pub fn allow_everything_not_denied(&mut self) {
        let sandbox = &self.rook.config.sandbox;
        let (policy, _) =
            Policy::compile(rook_tools::policy::Stance::Autonomous, &sandbox.allow, &[], &sandbox.deny);
        self.policy = std::sync::Arc::new(policy);
    }

    // A managed run uses open questions to decide whether verification
    // may start. Automatic adjustments are diagnostics, not human blockers.
    // Preserve the existing interactive CLI's end-of-turn notices.
    fn report_adjustment(&self, text: String) {
        self.report(if self.managed_iteration { Reported::Decision(text) } else { Reported::Open(text) });
    }

    fn report(&self, what: Reported) {
        if let Ok(mut list) = self.reported.lock() {
            list.push(what);
        }
    }

    /// Into the outcome, which is what every front end reads at the end.
    fn settle_reports(&self, outcome: &mut TurnOutcome) {
        if let Ok(mut wrote) = self.wrote_paths.lock() {
            outcome.files_changed = std::mem::take(&mut *wrote).into_iter().collect();
        }
        let Ok(mut list) = self.reported.lock() else { return };
        for what in list.drain(..) {
            match what {
                Reported::Decision(text) => outcome.decisions.push(text),
                Reported::Open(text) => outcome.open_questions.push(text),
            }
        }
    }
}

/// What a checker is told before the claim.
///
/// The shape of the answer is part of the instruction because a verdict that can
/// be hedged is one that will be: "looks reasonable" is what a model says when it
/// has read something and run nothing.
const OUT_OF_STEPS: &str = "\
You are out of steps for this turn. Say now, in words and without calling anything: what \
you found, what you did, and what is left.";

/// The same, for a turn that spent itself on one call rather than on all of
/// them. It has the answer already — the live one had four passages of the
/// documentation it was asked for — and asking again is what it was doing.
const STOP_ASKING: &str = "\
You have asked the same thing several times and been answered the same way each time; the \
answer is above. Say now, in words and without calling anything: what you found, and what is \
still missing.";

const GO_ON: &str = "\
Your reply was cut off at the output limit. Go on from where it stopped, briefly: a call you \
were writing, make it whole; an answer, finish it.";

/// The label on the note that says what a command wrote. Read by `changes`,
/// which is the other half of this: one function writes it and one reads it,
/// and a third spelling of the word would be a third answer.
pub const WROTE: &str = "wrote";

/// Whether a note is prose somebody reads, rather than a record a program does.
///
/// Almost all of them are prose, and they are where a session says what
/// happened to it: that the process running a turn died before the turn did,
/// why a turn stopped, what the goal check made of it, that the model was asked
/// to answer in words. The window showed none of them — it drew a recalled
/// session from `user`, `assistant` and `tool-call` and dropped the rest — so a
/// session that died read as a session that simply stopped, in the one place a
/// person would go to ask. The browser had been showing them all along, which
/// makes it the rule about three front ends and one engine as well.
///
/// `WROTE` is the exception and the reason this is a question rather than a
/// constant: it is JSON for `changes` to read, and it belongs on a screen no
/// more than a row of a database does.
pub fn note_is_for_a_person(label: &str) -> bool {
    !matches!(
        label,
        WROTE
            | "request-tool-catalog"
            | "rook:timing:v1"
            | crate::completion::DENIAL_NOTE
            | crate::completion::CHILD_DENIAL_NOTE
            | crate::remote_agents::OBSERVATION
            | crate::completion::UNAPPLIED_NOTE
            | "rook:extension-ui:v1"
            | crate::model_route::LABEL
            | crate::tool_details::LABEL
            | crate::model_route::AUX_LABEL
            | crate::model_attempt::LABEL
            | crate::model_delegation::LABEL
            | checks::EVIDENCE_LABEL
            | "compaction usage"
            | "branch summary usage"
    )
}

const SAY_IT: &str = "\
You ended the turn without saying anything. Answer now, in words: what you found, or what \
you did and what is left.";

#[cfg(test)]
mod remote_tests;

#[cfg(test)]
mod checker_tests {
    use super::CHANGES_FILES;

    /// Both lists a checker is held to are names, so a tool added later is
    /// handed to it by default — which is how `delete_file` was, for a while,
    /// something a read-only checker could call. A new tool fails this until
    /// somebody has put it on one side or the other.
    #[test]
    fn a_tool_a_checker_may_call_is_one_somebody_decided_it_may_call() {
        let checker = rook_tools::ToolBox::standard().without(CHANGES_FILES);
        let mut allowed = checker.names();
        allowed.sort_unstable();
        assert_eq!(
            allowed,
            // PDF helpers receive a snapshot and fixed arguments, so they can
            // inspect source evidence without editing the checked workspace.
            ["crate_api", "list_dir", "project_graph", "read_file", "read_pdf", "run_command", "search"],
            "a new toolbox tool reaches a checker unweighed; add it here or to CHANGES_FILES"
        );
    }
}
