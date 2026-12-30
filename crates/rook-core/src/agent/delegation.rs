//! Subagent execution, isolation, steering and result collection.

use super::SUBAGENTS;
use super::effects::Shown;
use super::{
    AgentLoop, DELEGATE, Interjections, Progress, Reported, TurnOutcome, finished, jobs_for, servers_for,
};
use crate::error::{CoreError, Result};
use crate::hooks::Hooks;
use crate::service::Rook;
use futures_util::StreamExt;
use rook_llm::{Delta, Provider};
use rook_store::EventKind;
use rook_tools::policy::{Approver, Policy, Stance};
use rook_tools::{ToolBox, ToolContext};

/// What an errand may spend: steps, and its share of the turn's allowance.
///
/// Together because they are one question — how far this may go — and apart
/// they were two arguments among eight, which is where a caller starts passing
/// them in the wrong order.
#[derive(Clone)]
pub(super) struct Bounds {
    pub(super) role: Option<String>,
    pub(super) isolated: bool,
    pub(super) handoff: Option<std::sync::Arc<crate::worktree_handoff::Snapshot>>,
    pub(super) steps: Option<u32>,
    /// The turn's deadline, passed down unchanged: every sub-agent of a turn
    /// finishes by the moment the turn does.
    pub(super) by: Option<std::time::Instant>,
    /// A share rather than the whole remainder: the errands of one call run at
    /// the same time, and each taking the remainder is the multiplication the
    /// ceiling exists to stop.
    pub(super) tokens: u64,
    /// What this errand runs on, and how hard it thinks.
    ///
    /// Not a bound, and here because this is what a child is handed: a second
    /// struct beside this one would be two things to keep in step at the same
    /// four call sites. `None` is the configured default either way.
    pub(super) provider: Option<std::sync::Arc<dyn Provider>>,
    pub(super) effort: Option<rook_llm::Effort>,
    pub(super) recipe: Option<crate::recipes::Prepared>,
    pub(super) executor: Option<String>,
    pub(super) result_schema: Option<serde_json::Value>,
    pub(super) equipment: Option<crate::recipes::Equipment>,
}

pub(super) struct Crew<'a> {
    refusal_ancestors: Vec<u128>,
    remote_tasks: std::sync::Arc<std::sync::Mutex<super::remote::Tasks>>,
    team_tasks: bool,
    direct_attachments: Vec<rook_proto::Attachment>,
    mailboxes: std::sync::Arc<super::messaging::Mailboxes>,
    model_call_budget: std::sync::Arc<crate::model_calls::Budget>,
    record_model_calls: Option<bool>,
    rook: &'a Rook,
    provider: std::sync::Arc<dyn Provider>,
    vault: std::sync::Arc<crate::secrets::Vault>,
    tools: ToolBox,
    equipment: crate::recipes::Equipment,
    tool_ctx: ToolContext,
    policy: std::sync::Arc<Policy>,
    approver: std::sync::Arc<dyn Approver>,
    hooks: std::sync::Arc<Hooks>,
    observer: Option<std::sync::Arc<dyn super::observe::Observer>>,
    servers: std::sync::Arc<crate::lsp::Servers>,
    spawned: std::sync::Arc<std::sync::atomic::AtomicUsize>,
    cost_unknown: std::sync::Arc<std::sync::atomic::AtomicBool>,
    parent: u128,
    depth: u32,
    max_steps: u32,
    /// What the turn had left to spend when the crew was assembled, shared out
    /// among the errands it is given. 0 lifts the ceiling, as everywhere else.
    left_to_spend: u64,
    /// The turn's deadline, which every child of it shares rather than divides.
    by: Option<std::time::Instant>,
}

/// Sub-tasks a turn has started and not yet collected.
///
/// Held across the parent's steps, which is the whole difference between this
/// and `delegate`: a parent blocked on its children can neither look at them,
/// nor say anything to them, nor do anything else while they run.
pub(super) struct Nursery<'f> {
    running: futures_util::stream::FuturesUnordered<Child<'f>>,
    tasks: Vec<String>,
    /// One queue each, so a remark reaches every child rather than whichever
    /// stepped first.
    said: Vec<std::sync::Arc<Interjections>>,
    landed: Vec<Option<Landed>>,
    /// Reported to the model already. A result handed over twice is a turn
    /// charged twice for the same tokens.
    taken: Vec<bool>,
    /// Shared with the blocking path for the same reason it has one: the
    /// sub-tasks share a provider and a token budget.
    limit: std::sync::Arc<tokio::sync::Semaphore>,
    parallel: usize,
    doing: super::delegation_progress::Sender,
}

/// What a sub-task came back with: the session it ran in and what it did, or
/// why it could not.
type Landed = Result<(String, TurnOutcome)>;

/// One sub-task, running. Boxed because this is the turn calling itself.
type Child<'f> = std::pin::Pin<Box<dyn std::future::Future<Output = (usize, Landed)> + Send + 'f>>;

/// Hand what the user said to every sub-task, and keep it for whoever is
/// waiting on them.
///
/// Said to the conversation while its work is out with the children: it reaches
/// each of them at their next step, and the parent still sees it afterwards —
/// otherwise the one place it lands is the sub-tasks, and the turn that started
/// them never learns anybody spoke. `carried` is what to give back, so a message
/// is broadcast once rather than at every poll.
fn relay(from: &Interjections, to: &[std::sync::Arc<Interjections>], carried: &mut Vec<String>) {
    for text in from.take() {
        for child in to {
            child.say(&text);
        }
        carried.push(text);
    }
}

/// A turn does not end with its work still out. What the model never collected
/// is waited for and handed back rather than dropped at the door: the children
/// have already spent the tokens, and their answers are the reason they ran.
/// The report, if there was anything to collect.
pub(super) async fn drain_uncollected(
    nursery: &mut Nursery<'_>,
    outcome: &mut TurnOutcome,
) -> Option<String> {
    if !nursery.busy() && nursery.taken.iter().all(|taken| *taken) {
        return None;
    }
    while nursery.collect_next().await.is_some() {}
    let mut left = Vec::new();
    for at in 0..nursery.tasks.len() {
        if nursery.taken[at] {
            continue;
        }
        nursery.taken[at] = true;
        if let Some(result) = &nursery.landed[at] {
            left.push(collected(&nursery.tasks[at], result, outcome));
        }
    }
    (!left.is_empty())
        .then(|| format!("(sub-agents this turn started and did not collect)\n\n{}", left.join("\n\n")))
}

/// What the model calls a sub-agent it started. Positional rather than the
/// session id, which is thirty characters of no meaning to it.
fn name_of(at: usize) -> String {
    format!("task{:02}", at + 1)
}

/// One sub-agent's block in a report, with its cost folded into the turn.
///
/// A child that ran out of steps, or was cut off mid-answer, used to read like
/// one that finished: the stop reason was in the line, and uniform blocks are
/// read uniformly. What it managed still follows, because it is usually most of
/// the work.
fn collected(task: &str, result: &Landed, outcome: &mut TurnOutcome) -> String {
    match result {
        Ok((id, child)) => {
            outcome.delegated.push(id.clone());
            outcome.input_tokens += child.input_tokens;
            outcome.output_tokens += child.output_tokens;
            // Or the turn reports the children's input against only its own
            // cache, and the ratio a person reads is wrong.
            outcome.cached_tokens += child.cached_tokens;
            let how = match finished(&child.stopped) {
                true => format!("sub-agent {id}, {} steps ({}):", child.steps, child.stopped),
                false => format!(
                    "sub-agent {id} did not finish — {} after {} steps. What it had done:",
                    child.stopped, child.steps
                ),
            };
            // A child whose last step was a call has no reply to show, and
            // "what it had done" followed by nothing reads as nothing done.
            let done = match child.reply.trim().is_empty() && !child.tools_called.is_empty() {
                true => format!(
                    "called {}, and the budget ended before it could answer",
                    child.tools_called.join(", ")
                ),
                false => child.reply.clone(),
            };
            format!("### {task}\n{how}\n{done}")
        }
        Err(e) => format!("### {task}\nfailed: {e}"),
    }
}

/// One task, or several. Accepting both keeps a single delegation from having to
/// be phrased as a list.
/// Accepts a bare `task` as well as `tasks`, so a model that learnt the
/// single-task shape elsewhere is not refused over a detail of framing.
///
/// One or the other, not both. A live model filled both fields of every call
/// with the same instruction — differing only in whether the function name wore
/// backticks — so every sub-task ran twice, for twice the tokens and twice the
/// wait, and one of each pair was thrown away. Nobody was told.
///
/// Sameness is not judged by meaning. `memory::overlap` answers that question
/// for facts, and measured here it scores those two spellings 1.00 and two
/// genuinely different sub-tasks — `a.py` against `b.py` — 0.94, against a
/// threshold of 0.95. A hundredth of a point between "one task said twice" and
/// "two files to check" is not a distinction to spend real work on.
/// What the model asked to delegate. A task is words — a sentence of what to
/// do — one as `task`, several as `tasks`. An entry that is an object with the
/// sentence under `task` is read for it; one that is anything else, a tool
/// call say, is refused by its shape: a child is handed a task it decides how
/// to do, not a call somebody else decided on.
fn requested_tasks(args: &serde_json::Value) -> std::result::Result<Vec<String>, String> {
    let mut listed: Vec<&str> = Vec::new();
    for item in args.get("tasks").and_then(|t| t.as_array()).into_iter().flatten() {
        let text = item.as_str().or_else(|| {
            ["task", "goal", "prompt", "description"].iter().find_map(|key| item.get(key)?.as_str())
        });
        match (text, item.as_object()) {
            (Some(text), _) => listed.push(text),
            (None, Some(object)) => {
                let keys: Vec<&str> = object.keys().map(String::as_str).collect();
                return Err(format!(
                    "each task is a sentence of what to do — words, not an object with {} — as in \
                     `tasks: [\"read notes/port.txt and report the port it names\"]`",
                    keys.join(", ")
                ));
            }
            (None, None) => return Err("each task is a sentence of what to do, as a string".into()),
        }
    }
    let single = args.get("task").and_then(|t| t.as_str());

    let mut tasks: Vec<String> = Vec::new();
    for task in listed.iter().copied().chain(single.filter(|_| listed.is_empty())) {
        let task = task.trim();
        if !task.is_empty() && !tasks.iter().any(|kept| kept == task) {
            tasks.push(task.to_string());
        }
    }
    if tasks.is_empty() {
        return Err("delegate needs a task, or a list of tasks".into());
    }
    Ok(tasks)
}

// Normalize the same task keys as requested_tasks before allocating any children.
fn roles_for(args: &serde_json::Value, enabled: bool) -> Result<std::collections::BTreeMap<String, String>> {
    let mut roles = std::collections::BTreeMap::new();
    for item in args["tasks"].as_array().into_iter().flatten() {
        let Some(value) = item.get("role") else { continue };
        if !enabled || args.get("executor").is_some() {
            return Err(CoreError::Other(
                "roles require native delegation by the lead of a named team".into(),
            ));
        }
        let role = value
            .as_str()
            .filter(|v| super::team::valid_role(v))
            .ok_or_else(|| CoreError::Other("invalid role name".into()))?;
        let task = ["task", "goal", "prompt", "description"]
            .iter()
            .find_map(|k| item.get(k)?.as_str())
            .unwrap_or_default()
            .trim();
        if task.is_empty()
            || roles.values().any(|r| r == role)
            || roles.insert(task.to_owned(), role.to_owned()).is_some()
        {
            return Err(CoreError::Other("use one distinct task per role".into()));
        }
    }
    Ok(roles)
}

fn validate_specialists(
    config: &crate::Config,
    tasks: &[String],
    roles: &std::collections::BTreeMap<String, String>,
    args: &serde_json::Value,
) -> Result<()> {
    let profiles = &config.agent.team_roles;
    if profiles.len() > 8 || profiles.keys().any(|key| !super::team::valid_role(key)) {
        return Err(CoreError::Other("configure up to eight valid team role names".into()));
    }
    if roles.len() != tasks.len()
        || args.get("tasks").and_then(|v| v.as_array()).map(Vec::len) != Some(tasks.len())
        || args.get("model").is_some()
        || args.get("executor").is_some()
        || args.get("context").is_some_and(|v| v != "none" && v != "")
    {
        return Err(CoreError::Other("named team requires distinct tasks with configured roles, no model, executor or inherited context".into()));
    }
    for task in tasks {
        let role = roles
            .get(task)
            .and_then(|r| profiles.get(r))
            .ok_or_else(|| CoreError::Other("unknown or missing configured team role".into()))?;
        if !config.models.contains_key(&role.model)
            || role.max_steps == 0
            || role.max_tokens == 0
            || role.tools.len() > 128
            || role
                .tools
                .iter()
                .any(|t| t.is_empty() || t.len() > 256 || t.chars().any(char::is_control) || t == DELEGATE)
        {
            return Err(CoreError::Other(
                "team role requires a configured model, positive limits and bounded tools without delegate"
                    .into(),
            ));
        }
        if role.worktree && args.get("isolation").is_none_or(|v| v != "worktree") {
            return Err(CoreError::Other("this team role requires isolation=worktree".into()));
        }
    }
    Ok(())
}

fn specialist_limits(
    profile: &crate::config::TeamRole,
    equipment: Option<crate::recipes::Equipment>,
    steps: u32,
    tokens: u64,
) -> (crate::recipes::Equipment, u32, u64) {
    let mut ceiling = crate::recipes::Equipment::default();
    ceiling.tools = Some(profile.tools.clone());
    ceiling.mcp = Some(Default::default());
    let tools = equipment.map_or_else(|| ceiling.clone(), |eq| eq.intersect(&ceiling));
    (
        tools,
        steps.min(profile.max_steps),
        if tokens == 0 { profile.max_tokens } else { tokens.min(profile.max_tokens) },
    )
}

// Like recipe equipment, a per-task allowlist intersects inherited authority.
// Validate every matching declaration before allocating sessions or worktrees.
fn equipment_for(args: &serde_json::Value, task: &str) -> Result<Option<crate::recipes::Equipment>> {
    let mut own = None;
    for item in args.get("tasks").and_then(serde_json::Value::as_array).into_iter().flatten() {
        let text = item.as_str().or_else(|| {
            ["task", "goal", "prompt", "description"].iter().find_map(|key| item.get(key)?.as_str())
        });
        if text.map(str::trim) == Some(task)
            && let Some(tools) = item.get("tools")
        {
            if own.as_ref().is_some_and(|previous| previous != tools) {
                return Err(CoreError::Other(
                    "duplicate delegated task has conflicting tool allowlists".into(),
                ));
            }
            let names =
                tools.as_array().ok_or_else(|| CoreError::Other("task tools must be an array".into()))?;
            if names.len() > 128
                || names.iter().any(|name| {
                    name.as_str().is_none_or(|name| {
                        name.is_empty() || name.len() > 256 || name.chars().any(char::is_control)
                    })
                })
            {
                return Err(CoreError::Other(
                    "task tools accepts at most 128 nonempty names of at most 256 bytes".into(),
                ));
            }
            own = Some(tools.clone());
        }
    }
    let mut equipment: Option<crate::recipes::Equipment> =
        own.map(|tools| serde_json::from_value(serde_json::json!({"tools":tools}))).transpose()?;
    if let Some(flag) = args.get("read_only")
        && flag.as_bool().ok_or_else(|| CoreError::Other("read_only must be boolean".into()))?
    {
        if args.get("executor").is_some() || args.get("isolation").is_some_and(|v| v != "shared") {
            return Err(CoreError::Other("read_only requires native shared delegation".into()));
        }
        let mut limits = crate::recipes::Equipment::default();
        limits.tools = Some(INSPECTION_TOOLS.iter().map(|name| name.to_string()).collect());
        limits.mcp = Some(Default::default());
        equipment = Some(match equipment {
            Some(existing) => existing.intersect(&limits),
            None => limits,
        });
    }
    Ok(equipment)
}

// Only native tools with no command or write capability. Use the same
// per-task validation and intersection as dispatch, never task wording.
const INSPECTION_TOOLS: &[&str] = &["read_file", "list_dir", "search", "project_graph", "read_pdf"];

pub(super) fn inspection_only(args: &serde_json::Value) -> bool {
    if args.get("isolation").is_some_and(|v| v != "shared") || args.get("executor").is_some() {
        return false;
    }
    let Ok(tasks) = requested_tasks(args) else { return false };
    tasks.iter().all(|task| {
        let Ok(Some(eq)) = equipment_for(args, task) else { return false };
        eq.tools.is_some_and(|tools| tools.iter().all(|name| INSPECTION_TOOLS.contains(&name.as_str())))
    })
}

/// The head of a sub-task, for a progress line. A task is a whole instruction —
/// a live one ran to two hundred characters — and repeating it on every step
/// buries what the step actually was.
pub(super) fn short(task: &str) -> &str {
    let line = task.lines().next().unwrap_or(task);
    match line.char_indices().nth(48) {
        Some((cut, _)) => &line[..cut],
        None => line,
    }
}

/// The fewest steps a sub-task is given whatever the model asked for: a call,
/// a look at what came back, and an answer.
const SUBTASK_STEPS_FLOOR: u32 = 3;

impl Crew<'_> {
    pub(super) async fn run_subtask(
        &self,
        task: &str,
        inherited: Option<&str>,
        bounds: Bounds,
        doing: super::delegation_progress::Sender,
        index: usize,
        said: std::sync::Arc<Interjections>,
    ) -> Result<(String, TurnOutcome)> {
        let session = self.rook.fork_for_subtask(self.parent, task)?;
        let mut observation = super::observe::Child::start(self.observer.clone(), self.parent, session, task);
        let running = Box::pin(self.run_subtask_in(session, task, inherited, bounds, doing, index, said));
        let result = if let Some(stop) = self.observer.as_ref().and_then(|o| o.child_cancellation(session)) {
            tokio::select! {
                biased;
                Ok(()) = stop => {
                    // Preserve an explicit user stop separately from a lost connection.
                    if let Err(error) = self.rook.log(session, EventKind::Note, "delegation.cancelled", "Stopped by user") {
                        tracing::warn!("could not save delegation stop: {error}");
                    }
                    observation.cancelled();
                    return Err(CoreError::Other(
                        "Delegation cancelled by user. Do not retry. Earlier actions may have taken effect.".into(),
                    ));
                }
                result = running => result,
            }
        } else {
            running.await
        };
        observation.finish(&result);
        result
    }

    // The explicit Send bound terminates recursive run_with/delegation proof
    // expansion without restricting callers' progress closures.
    #[allow(clippy::too_many_arguments, clippy::manual_async_fn)]
    pub(super) fn run_subtask_in<'b>(
        &'b self,
        session: u128,
        task: &'b str,
        inherited: Option<&'b str>,
        bounds: Bounds,
        doing: super::delegation_progress::Sender,
        index: usize,
        said: std::sync::Arc<Interjections>,
    ) -> impl std::future::Future<Output = Result<(String, TurnOutcome)>> + Send + 'b {
        async move {
            let mut accounting = crate::model_delegation::Guard::start(self.rook, self.parent, session)?;
            let mut typed_result = crate::delegated_results::Guard::new(
                self.rook,
                self.parent,
                session,
                bounds.result_schema.is_some(),
            );
            let mut tree = if bounds.isolated {
                Some(accounting.returned(crate::worktrees::create(self.rook, session).await)?)
            } else {
                None
            };
            let _finished = tree.as_ref().map(|_| crate::worktrees::Finished(self.rook, session));
            if let Some(snapshot) = &bounds.handoff {
                let target = tree
                    .as_ref()
                    .ok_or_else(|| CoreError::Other("handoff requires a new worktree".into()))?;
                accounting.returned(snapshot.install(self.rook,self.parent,session,target).await.map_err(|e|CoreError::Other(format!(
                    "handoff failed; no specialist ran. Inspect retained worktree {} for partial changes: {e}",rook_store::format_session_id(session)
                ))))?;
            }
            let isolated_rook = tree.as_ref().map(|tree| self.rook.for_workspace(tree.path.clone()));
            let rook = isolated_rook.as_ref().unwrap_or(self.rook);
            if let Some(context) = inherited {
                self.rook.log(session, EventKind::Note, "inherited", context).ok();
            }

            // What the call asked for, or what the turn is using.
            let chosen = bounds.provider.clone().unwrap_or_else(|| self.provider.clone());
            let mut child = AgentLoop::new(rook, chosen, session);
            child.team_tasks = self.team_tasks;
            child.options.attachments.clone_from(&self.direct_attachments);
            child.mailboxes = self.mailboxes.clone();
            child.mailbox_parent = Some(self.parent);
            child.refusal_ancestors.clone_from(&self.refusal_ancestors);
            child.refusal_ancestors.push(self.parent);
            child.remote_tasks = self.remote_tasks.clone();
            child.model_call_budget = self.model_call_budget.clone();
            child.options.record_model_calls = self.record_model_calls;
            for value in rook_tools::Secrets::redactions(self.vault.as_ref()) {
                child.vault.also_hide(&value);
            }
            child.tool_ctx.secrets = Some(self.vault.clone());
            child.depth = self.depth + 1;
            child.equipment = self.equipment.clone();
            if let Some(equipment) = &bounds.equipment {
                child.equipment = child.equipment.intersect(equipment);
            }
            if bounds.executor.is_some() && child.equipment.restricted() {
                return Err(CoreError::Other(
                    "recipe equipment cannot be delegated to an external ACP executor".into(),
                ));
            }
            if tree.is_none() {
                child.tools = self.tools.without(&["ask"]);
                child.tool_ctx = self.tool_ctx.clone();
                child.servers = self.servers.clone();
            } else {
                // MCP servers and editor bridges may be rooted in the parent. Local
                // tools, language servers and jobs must be constructed for this tree.
                child.tool_ctx.delegated = true;
                child.tool_ctx.allow_outside_workspace = false;
                child.servers = servers_for(&rook.config, &rook.workspace);
                crate::lsp::register(&mut child.tools, child.servers.clone());
                child.tool_ctx.jobs = Some(jobs_for(&rook.config));
                child.tools.register(std::sync::Arc::new(rook_tools::jobs::JobTool));
            }
            crate::browser::register(&mut child.tools, rook, session);
            child.policy = self.policy.clone();
            let child_id = rook_store::format_session_id(session);
            child.approver = self.approver.for_session(&child_id).unwrap_or_else(|| self.approver.clone());
            child.tool_ctx.files = child
                .tool_ctx
                .files
                .as_ref()
                .map(|files| files.for_session(&child_id).unwrap_or_else(|| files.clone()));
            child.tool_ctx.terminals = child
                .tool_ctx
                .terminals
                .as_ref()
                .map(|terminals| terminals.for_session(&child_id).unwrap_or_else(|| terminals.clone()));
            // Deliberately not `ask_via`: a subagent the user did not start should
            // not interrupt them, and its parent is the one holding the context to
            // judge the answer.
            child.hooks = self.hooks.clone();
            child.observer = self.observer.clone();
            child.spawned = self.spawned.clone();
            // Its own queue, not the parent's: what the user says while several of
            // these run has to reach all of them, and taking from one queue would
            // give it to whichever child stepped first.
            child.interjections = said;
            // A sub-task is a bounded errand, and lower effort means fewer and more
            // consolidated tool calls rather than a worse answer.
            child.effort = bounds.effort.unwrap_or(rook_llm::Effort::Low);
            child.max_steps = bounds.steps.unwrap_or(self.max_steps);
            child.max_turn_tokens = bounds.tokens;
            if let Some(profile) =
                bounds.role.as_ref().and_then(|role| rook.config.agent.team_roles.get(role))
            {
                let (tools, steps, tokens) = specialist_limits(
                    profile,
                    Some(child.equipment.clone()),
                    child.max_steps,
                    child.max_turn_tokens,
                );
                child.equipment = tools;
                child.max_steps = steps;
                child.max_turn_tokens = tokens;
            }
            child.by = bounds.by;
            child.prepared_recipe = bounds.recipe.map(|mut recipe| {
                // Frozen stages were prepared before this child inherited its
                // user's recording choice. Recipe defaults cannot replace it.
                recipe.options.record_model_calls = self.record_model_calls;
                recipe
            });
            if let Some(schema) = &bounds.result_schema {
                child.options.output_schema = Some(schema.clone());
                child.options.schema_retries = 0;
                child.delegated_result_contract = true;
            }
            child.external_executor = bounds.executor;
            if let Some(name) = &child.external_executor {
                if inherited.is_some_and(|context| context.len() > rook.config.acp_executor.frame_bytes) {
                    return Err(CoreError::Other(
                        "Delegated ACP context exceeds acp_executor.frame_bytes".into(),
                    ));
                }
                child.external_context = inherited.map(str::to_owned);
                rook.store.update_session(session, |meta| meta.model = format!("acp/{name}"))?;
            }
            child.composite_cost_unknown = self.cost_unknown.clone();

            let assignment = bounds
                .role
                .as_deref()
                .map(|role| self.mailboxes.assign(self.rook, role, session, &child.vault.redact(task)))
                .transpose()?;
            child.role_context = assignment.as_ref().map(|a| child.vault.redact(&a.context));
            // Boxed because this is `run` calling itself through a tool call. The
            // display channel coalesces hints; completed calls and results keep
            // their independent durable receipts.
            let where_it_runs = rook.workspace.clone();
            let result = Box::pin(child.run_with(task, move |progress| {
                if let Progress::Delta(Delta::ToolCall(call)) = progress {
                    doing
                        .send(index, &crate::calls::doing(&call.name, Some(&call.arguments), &where_it_runs));
                } else if let Progress::ProviderWait { wait } = progress {
                    doing.send(index, &wait.map_or("provider wait ended".into(), |wait| wait.describe()));
                }
            }))
            .await;
            let result = if let Some(schema) = &bounds.result_schema {
                let receipt = crate::delegated_results::Receipt::project(
                    rook,
                    session,
                    schema,
                    result.as_ref(),
                    &child.vault,
                )?;
                let record = receipt.record(rook, self.parent, session)?;
                typed_result.finish();
                match result {
                    Ok(mut outcome) => {
                        outcome.reply = record;
                        Ok(outcome)
                    }
                    Err(_) => Err(CoreError::Other(record)),
                }
            } else {
                result
            };
            let mut report = None;
            if let Some(tree) = tree.as_mut() {
                tree.finished = true;
                accounting.returned(tree.save(self.rook, session))?;
                report = Some(tree.report(session));
            }
            let mut outcome = accounting.returned(result.map_err(|why| {
                let source = if child.external_executor.is_some() {
                    format!("External child session: {}", rook_store::format_session_id(session))
                } else {
                    String::new()
                };
                CoreError::Other(format!("{why}\n{source}\n{}", report.as_deref().unwrap_or("")))
            }))?;
            if let Some(report) = report {
                outcome.reply.push_str(&format!("\n\n{report}"));
            }
            if let Some(assignment) = assignment {
                assignment.finish(
                    self.rook,
                    &child.vault.redact(&outcome.reply),
                    finished(&outcome.stopped),
                )?;
            }
            accounting.finish(crate::model_delegation::State::Completed)?;
            Ok((rook_store::format_session_id(session), outcome))
        }
    }
}

impl<'f> Nursery<'f> {
    pub(super) fn relay(&self, from: &Interjections, carried: &mut Vec<String>) {
        relay(from, &self.said, carried);
    }

    /// Polling remains cancellation-safe: a finished child's receipt is kept
    /// before yielding control back to the parent's select loop.
    pub(super) async fn collect_next(&mut self) -> Option<()> {
        let (at, result) = self.running.next().await?;
        self.landed[at] = Some(result);
        Some(())
    }

    pub(super) fn new(parallel: usize, entries: usize) -> (Self, super::delegation_progress::Receiver) {
        let (doing, steps) = super::delegation_progress::channel(entries);
        let nursery = Self {
            running: Default::default(),
            tasks: Vec::new(),
            said: Vec::new(),
            landed: Vec::new(),
            taken: Vec::new(),
            limit: std::sync::Arc::new(tokio::sync::Semaphore::new(parallel.max(1))),
            // How many can be running at once, which is how the turn's
            // remaining allowance is shared among errands started one by one.
            parallel: parallel.max(1),
            doing,
        };
        (nursery, steps)
    }

    /// Starts one, and answers with the name the model will call it by.
    fn start<'a: 'f>(
        &mut self,
        crew: &'f Crew<'a>,
        task: &str,
        inherited: Option<String>,
        mut bounds: Bounds,
    ) -> String {
        let at = self.tasks.len();
        let said: std::sync::Arc<Interjections> = Default::default();
        self.tasks.push(task.to_string());
        self.said.push(said.clone());
        self.landed.push(None);
        self.taken.push(false);
        let task = task.to_string();
        // The most that can be running at once is what the remainder is shared
        // among: started one at a time, each taking the whole of it would be
        // the multiplication the ceiling exists to stop.
        let share = match crew.left_to_spend {
            0 => 0,
            left => (left / self.parallel as u64).max(1),
        };
        let (limit, doing) = (self.limit.clone(), self.doing.clone());
        // Read before the move: every child of a turn shares its deadline.
        bounds.by = crew.by;
        bounds.tokens = share;
        self.running.push(Box::pin(async move {
            let _permit = limit.acquire().await;
            (at, crew.run_subtask(&task, inherited.as_deref(), bounds, doing, at, said).await)
        }));
        name_of(at)
    }

    pub(super) fn busy(&self) -> bool {
        !self.running.is_empty()
    }

    pub(super) fn live_poll(&self, call: &rook_llm::ToolCall) -> bool {
        if call.name != super::SUBAGENTS || call.arguments.get("say").is_some() {
            return false;
        }
        match call.arguments.get("id").and_then(|id| id.as_str()) {
            Some(id) => self.index_of(id).is_some_and(|at| self.landed[at].is_none()),
            None => self.busy(),
        }
    }

    fn index_of(&self, name: &str) -> Option<usize> {
        (0..self.tasks.len()).find(|at| name_of(*at) == name)
    }

    /// Whether there is anything left to wait for: one named child, or all.
    fn all_in(&self, at: Option<usize>) -> bool {
        match at {
            Some(at) => self.landed[at].is_some(),
            None => self.landed.iter().all(Option::is_some),
        }
    }

    pub(super) fn names(&self) -> Vec<String> {
        (0..self.tasks.len()).map(name_of).collect()
    }

    /// Where a child got to, as far as anyone here can see: a running one is
    /// known by its task and nothing else until it lands.
    fn how_it_is_going(&self, at: usize) -> String {
        if self.taken[at] {
            return format!("{}: already reported", name_of(at));
        }
        match &self.landed[at] {
            None => format!("{}: still running — {}", name_of(at), short(&self.tasks[at])),
            Some(Ok((id, child))) => {
                format!("{}: {} after {} steps — {}", name_of(at), child.stopped, child.steps, id)
            }
            Some(Err(e)) => format!("{}: failed — {e}", name_of(at)),
        }
    }
}

impl<'a> AgentLoop<'a> {
    pub(super) fn uses_specialists(&self) -> bool {
        self.team_tasks
            && self.team_name.is_some()
            && self.mailbox_parent.is_none()
            && !self.rook.config.agent.team_roles.is_empty()
    }

    /// Run a sub-task in its own session and return only what it concluded.
    ///
    /// The child's full transcript stays in the store, linked to this session by
    /// its parent, so the detail is recoverable without ever entering this
    /// conversation's context — which is the entire point.
    pub(super) async fn delegate<'f>(
        &self,
        args: &serde_json::Value,
        outcome: &mut TurnOutcome,
        on_progress: &mut impl FnMut(Progress<'_>),
        crew: &'f Crew<'a>,
        nursery: &mut Nursery<'f>,
    ) -> Result<String>
    where
        'a: 'f,
    {
        let tasks = requested_tasks(args).map_err(CoreError::Other)?;
        let roles =
            roles_for(args, self.team_tasks && self.team_name.is_some() && self.mailbox_parent.is_none())?;
        if tasks.len() > self.rook.config.agent.max_subagents_per_turn {
            return Err(CoreError::Other("delegation task count exceeds the configured turn ceiling".into()));
        }
        let specialists = self.uses_specialists();
        if specialists {
            validate_specialists(&self.rook.config, &tasks, &roles, args)?;
        }
        let result_schemas: std::collections::BTreeMap<_, _> = tasks
            .iter()
            .map(|task| {
                crate::delegated_results::schema_for(args, task, &self.rook.workspace)
                    .map(|schema| (task.clone(), schema))
            })
            .collect::<Result<_>>()?;
        let equipment: std::collections::BTreeMap<_, _> = tasks
            .iter()
            .map(|task| equipment_for(args, task).map(|equipment| (task.clone(), equipment)))
            .collect::<Result<_>>()?;
        let isolated = match args.get("isolation") {
            None => false,
            Some(value) if value.as_str() == Some("shared") => false,
            Some(value) if value.as_str() == Some("worktree") => true,
            _ => return Err(CoreError::Other("isolation must be shared or worktree".into())),
        };
        let handoff = if let Some(value) = args.get("handoff") {
            let request: crate::worktree_handoff::Request = serde_json::from_value(value.clone())?;
            if !isolated
                || roles.len() != tasks.len()
                || args.get("executor").is_some()
                || !super::team::completed(
                    self.rook,
                    self.session,
                    self.team_name.as_deref().unwrap_or_default(),
                    &request.session,
                )?
            {
                return Err(CoreError::Other("handoff needs named native roles, isolation=worktree and a finished assignment on this board".into()));
            }
            request.validate()?;
            Some(request)
        } else {
            None
        };
        if isolated {
            let retry = "No sub-agent was started. If the task permits the current workspace, retry delegate with isolation=shared or omit isolation.";
            if self.tool_ctx.files.is_some() || self.tool_ctx.terminals.is_some() {
                return Err(CoreError::Other(format!(
                    "Worktree isolation requires local disk tools and cannot use editor-owned files or terminals. {retry}"
                )));
            }
            let mut paths = crate::worktrees::allocation_paths(self.rook)
                .await
                .map_err(|error| CoreError::Other(format!("{}\n{retry}", error.to_string().trim_end())))?;
            let action = if let Some(request) = &handoff {
                paths.extend(request.paths.iter().cloned());
                format!(
                    "Create detached Git worktrees and copy the selected changes from {} into each before running the specialists. Files: {}",
                    request.session,
                    request.paths.join(", ")
                )
            } else {
                "Create detached Git worktrees for these tasks; keep their edits separately for review."
                    .into()
            };
            let risk = rook_tools::policy::Risk::Write(paths);
            if let Some(refusal) = self.gate_risk(DELEGATE, args, risk, Shown::Text(&action)).await {
                return Err(CoreError::Other(refusal));
            }
        }
        let handoff = match handoff {
            Some(request) => {
                Some(std::sync::Arc::new(Box::pin(request.capture(self.rook, self.session)).await?))
            }
            None => None,
        };

        // Anything that is not one of the two words is context the parent wrote
        // out for the child. A live model filled this with the file it had just
        // read, expecting it to arrive; the enum meant it was dropped and the
        // child read the file again.
        let inherited = match args.get("context").and_then(|c| c.as_str()).map(str::trim) {
            None | Some("") | Some("none") => None,
            Some("recent") => self.recent_exchanges(6).ok(),
            Some(given) => Some(given.to_string()),
        };
        // Only ever shortens: the ceiling is the parent's, and this argument was
        // written by the model, so taken at face value it is the model that
        // decides how long its own sub-agents may run. And never below what a
        // task needs — a call, a look at what came back, an answer: a model
        // wrote `max_steps: 1`, and its sub-agent read the file and had no
        // step left to say what it read.
        // What this call asked to run on, and how hard. The configuration sets
        // the default and a call may ask upward: `careful` is the turn's own
        // model, which is the way round that fails safely — a call that asks
        // for nothing gets what the operator chose, and a bad guess by the
        // model costs speed rather than the answer.
        if args.get("executor").is_some() && crate::remote_agents::worker::alias().is_some() {
            return Err(CoreError::Other("pinned workers cannot delegate to external executors".into()));
        }
        if args.get("executor").is_some() && crate::team_budget::current().is_some() {
            return Err(CoreError::Other("team budget cannot meter external ACP executors".into()));
        }
        let executor = match args.get("executor") {
            None => None,
            Some(value) => match value.as_str() {
                Some(name) if self.rook.config.acp_executor.profiles.get(name).is_some_and(|p| p.trusted) => {
                    Some(name.to_owned())
                }
                _ => {
                    return Err(CoreError::Other(
                        "executor must name a configured ACP profile with trusted = true".into(),
                    ));
                }
            },
        };
        if executor.is_some() && (args.get("model").is_some() || args.get("care").is_some()) {
            return Err(CoreError::Other("executor cannot be combined with model or care".into()));
        }
        if executor.is_some() && equipment.values().any(Option::is_some) {
            return Err(CoreError::Other(
                "per-task tools cannot be enforced by an external ACP executor".into(),
            ));
        }
        let careful = args.get("care").and_then(|m| m.as_str()).map(str::trim) == Some("careful");
        // An endpoint the call named, where the configuration offers a choice.
        // `careful` still wins: it asks for the turn's own model, which is a
        // statement about how much judgement the task needs rather than about
        // which machine is free.
        let named = args.get("model").and_then(|m| m.as_str()).map(str::trim).filter(|m| !m.is_empty());
        // Resolve every destination before spawning any child. Keep the existing
        // per-assignment consent path and the pinned provider's no-fallback rule.
        let mut routes = std::collections::BTreeMap::new();
        if specialists {
            for task in &tasks {
                let profile = &self.rook.config.agent.team_roles[&roles[task]];
                let selected =
                    self.errand_on(&profile.model, Some(&roles[task])).await.map_err(CoreError::Other)?;
                routes.insert(task.clone(), selected);
            }
        }
        let provider = if specialists {
            None
        } else {
            match (careful, named) {
                (true, _) => None,
                (false, None) => Some(self.errand_provider().map_err(CoreError::Other)?),
                (false, Some(named)) => Some(self.errand_on(named, None).await.map_err(CoreError::Other)?),
            }
        };
        let effort = careful.then_some(self.effort);
        let max_steps = args
            .get("max_steps")
            .and_then(|s| s.as_u64())
            .map(|s| (s as u32).max(SUBTASK_STEPS_FLOOR).min(self.max_steps));

        // The list of tasks is written by the model too, and nothing else bounds
        // its length: without this one tool call is tasks x max_steps model
        // calls, and a child that delegates again multiplies that.
        let ceiling = self.rook.config.agent.max_subagents_per_turn;
        // The renamed try_update is newer than our Rust 1.90 MSRV.
        #[allow(deprecated)]
        let claimed = self.spawned.fetch_update(
            std::sync::atomic::Ordering::Relaxed,
            std::sync::atomic::Ordering::Relaxed,
            |started| (started + tasks.len() <= ceiling).then_some(started + tasks.len()),
        );
        if let Err(started) = claimed {
            return Err(CoreError::Other(format!(
                "this turn has started {started} sub-agents already and {} more would pass the \
                 limit of {ceiling}. Do the rest here, delegate fewer at a time, or raise \
                 `[agent] max_subagents_per_turn`.",
                tasks.len()
            )));
        }

        // Started and left to run: the turn goes on, and `subagents` is how the
        // parent looks at them, redirects one, and takes their results.
        if !args.get("wait").and_then(|w| w.as_bool()).unwrap_or(true) {
            let names: Vec<String> = tasks
                .iter()
                .map(|task| {
                    nursery.start(
                        crew,
                        task,
                        inherited.clone(),
                        Bounds {
                            role: roles.get(task).cloned(),
                            handoff: handoff.clone(),
                            steps: max_steps,
                            by: crew.by,
                            tokens: 0,
                            provider: routes.get(task).cloned().or_else(|| provider.clone()),
                            effort,
                            isolated,
                            recipe: None,
                            executor: executor.clone(),
                            result_schema: result_schemas.get(task).cloned().flatten(),
                            equipment: equipment.get(task).cloned().flatten(),
                        },
                    )
                })
                .collect();
            return Ok(format!(
                "started: {}. `{SUBAGENTS}` says where they got to, passes one a remark, and \
                 hands back what they answer.",
                names.join(", ")
            ));
        }

        // Bounded rather than unbounded: the sub-tasks share one token budget and
        // one provider, and a model asked to check twenty things will ask for
        // twenty at once.
        let limit = std::sync::Arc::new(tokio::sync::Semaphore::new(
            self.rook.config.agent.max_parallel_subagents.max(1),
        ));
        let total = tasks.len();
        // One queue each, filled from the parent's while they run.
        let relayed: Vec<std::sync::Arc<Interjections>> = (0..total).map(|_| Default::default()).collect();
        let (doing, mut steps) =
            super::delegation_progress::channel(self.rook.config.agent.delegation_progress_entries);
        let crew = self.crew(0);
        let crew = &crew;
        // Shared out rather than handed to each: errands of one call run at the
        // same time, and each taking the whole remainder is the multiplication
        // the ceiling exists to stop.
        let each = match self.left_to_spend(outcome) {
            0 => 0,
            left => (left / total.max(1) as u64).max(1),
        };
        let running: futures_util::stream::FuturesUnordered<_> = tasks
            .iter()
            .enumerate()
            .map(|(i, task)| {
                let limit = limit.clone();
                let inherited = inherited.clone();
                let doing = doing.clone();
                let said = relayed[i].clone();
                let provider = routes.get(task).cloned().or_else(|| provider.clone());
                let executor = executor.clone();
                let result_schema = result_schemas.get(task).cloned().flatten();
                let equipment = equipment.get(task).cloned().flatten();
                let role = roles.get(task).cloned();
                let handoff = handoff.clone();
                async move {
                    let _permit = limit.acquire().await;
                    let bounds = Bounds {
                        role,
                        handoff,
                        steps: max_steps,
                        by: self.by,
                        tokens: each,
                        provider,
                        effort,
                        isolated,
                        recipe: None,
                        executor: executor.clone(),
                        result_schema,
                        equipment,
                    };
                    (i, crew.run_subtask(task, inherited.as_deref(), bounds, doing, i, said).await)
                }
            })
            .collect();
        // The senders the children hold are clones; this one would keep the
        // channel open after the last of them finished.
        drop(doing);

        // Unordered so each one is reported the moment it lands, then put back
        // in the order they were asked for: a report that shuffles itself by
        // finishing time is harder to read than the list that produced it.
        let mut results: Vec<Option<_>> = (0..total).map(|_| None).collect();
        let mut done = 0;
        let mut stream = running;
        let mut carried: Vec<String> = Vec::new();
        let mut carrying = tokio::time::interval(std::time::Duration::from_millis(200));
        loop {
            tokio::select! {
                // Biased so a step already waiting is reported before the branch
                // that can end the loop is even polled. Unbiased, `select!`
                // chooses at random among ready branches, and on the last round
                // both are: the children have finished and their last tool names
                // are still in the channel.
                biased;
                Some((i, doing)) = steps.recv() => {
                    on_progress(Progress::Delegating { at: i, doing: &doing });
                }
                // Said to the conversation while its work is out with the
                // children. It reaches each of them at their next step, and is
                // kept for the parent too — otherwise the one place it lands is
                // the sub-tasks, and the turn that started them never learns
                // anybody spoke.
                _ = carrying.tick() => relay(&self.interjections, &relayed, &mut carried),
                landed = stream.next() => match landed {
                    Some((i, result)) => {
                        done += 1;
                        on_progress(Progress::Delegated { task: &tasks[i], done, total });
                        results[i] = Some(result);
                    }
                    None => break,
                },
            }
        }
        // Bias orders the two branches; it does not stop the last child sending
        // between the final poll and the break. Every sender is dropped by now,
        // so this drains what is left and cannot block.
        while let Ok((i, doing)) = steps.try_recv() {
            on_progress(Progress::Delegating { at: i, doing: &doing });
        }
        for text in carried {
            self.interjections.say(&text);
        }

        if self.direct_role.is_some()
            && let [Some(Ok((_, child)))] = results.as_slice()
        {
            outcome.reply.clone_from(&child.reply);
            outcome.stopped.clone_from(&child.stopped);
            outcome.steps = child.steps;
            outcome.open_questions.clone_from(&child.open_questions);
            if !finished(&child.stopped) {
                outcome.reply = format!("Worker stopped ({}).\n\n{}", child.stopped, child.reply);
            }
        }
        let any_landed = results.iter().flatten().any(Result::is_ok);
        let report: Vec<String> = tasks
            .iter()
            .zip(results.into_iter().flatten())
            .map(|(task, result)| collected(task, &result, outcome))
            .collect();
        let report = report.join("\n\n");
        if any_landed { Ok(report) } else { Err(CoreError::Other(report)) }
    }

    /// Reading, steering and collecting the sub-agents this turn started.
    ///
    /// `delegate` waits, so by the time the parent could speak its children
    /// have finished. This is the other half: what they are doing, a remark to
    /// one of them, and their results when it wants them.
    pub(super) async fn subagents(
        &self,
        args: &serde_json::Value,
        outcome: &mut TurnOutcome,
        nursery: &mut Nursery<'_>,
    ) -> String {
        if nursery.tasks.is_empty() {
            return format!(
                "nothing was started this turn. `{DELEGATE}` with `wait: false` starts one and \
                 answers with its name."
            );
        }
        let at = match args.get("id").and_then(|i| i.as_str()) {
            None => None,
            Some(name) => match nursery.index_of(name) {
                Some(at) => Some(at),
                None => {
                    return format!("no sub-agent {name}. Started: {}", nursery.names().join(", "));
                }
            },
        };

        if let Some(text) = args.get("say").and_then(|s| s.as_str()).filter(|t| !t.trim().is_empty()) {
            let Some(at) = at else {
                return "say needs the id of the one to say it to".into();
            };
            if nursery.landed[at].is_some() {
                return format!("{} has finished; nothing is listening.", name_of(at));
            }
            nursery.said[at].say(text);
            return format!("{} sees it at its next step.", name_of(at));
        }

        // Bounded by what a command in the foreground would have been given,
        // for the same reason `job` is: a wait the model wrote is a wait the
        // model decides the length of.
        if let Some(secs) = args.get("wait_secs").and_then(|w| w.as_u64()) {
            let patience = std::time::Duration::from_secs(secs).min(self.tool_ctx.command_timeout);
            let deadline = tokio::time::Instant::now() + patience;
            while nursery.busy() && !nursery.all_in(at) {
                let Ok(Some(())) = tokio::time::timeout_at(deadline, nursery.collect_next()).await else {
                    break;
                };
            }
        }

        let wanted: Vec<usize> = match at {
            Some(at) => vec![at],
            None => (0..nursery.tasks.len()).collect(),
        };
        let mut lines = Vec::with_capacity(wanted.len());
        for at in wanted {
            match (&nursery.landed[at], nursery.taken[at]) {
                (Some(result), false) => {
                    lines.push(collected(&nursery.tasks[at], result, outcome));
                    nursery.taken[at] = true;
                }
                _ => lines.push(nursery.how_it_is_going(at)),
            }
        }
        lines.join("\n\n")
    }

    /// What a sub-task needs from the turn that started it, owned.
    ///
    /// Taken out of the loop rather than read from it so a child's future
    /// borrows the engine and not the parent: the parent has to keep stepping
    /// while they run, and a future holding `&self` freezes it.
    pub(super) fn crew(&self, left_to_spend: u64) -> Crew<'a> {
        Crew {
            remote_tasks: self.remote_tasks.clone(),
            team_tasks: self.team_tasks,
            direct_attachments: if self.direct_role.is_some() {
                self.turn_options().attachments.clone()
            } else {
                Vec::new()
            },
            mailboxes: self.mailboxes.clone(),
            model_call_budget: self.model_call_budget.clone(),
            record_model_calls: Some(
                self.turn_options()
                    .record_model_calls
                    .unwrap_or(self.rook.config.telemetry.model_calls.enabled),
            ),
            rook: self.rook,
            provider: self.provider.clone(),
            vault: self.vault.clone(),
            tools: self.tools.clone(),
            equipment: self.equipment.clone(),
            // What tells a child from the turn that started it, everywhere a
            // tool can see. The policy is shared on purpose — an approval given
            // for the run is given for the run — so this is where "and it is a
            // sub-agent" has to live.
            tool_ctx: rook_tools::ToolContext { delegated: true, ..self.tool_ctx.clone() },
            policy: self.policy.clone(),
            approver: self.approver.clone(),
            hooks: self.hooks.clone(),
            observer: self.observer.clone(),
            servers: self.servers.clone(),
            spawned: self.spawned.clone(),
            cost_unknown: self.composite_cost_unknown.clone(),
            parent: self.session,
            refusal_ancestors: self.refusal_ancestors.clone(),
            depth: self.depth,
            max_steps: self.max_steps,
            left_to_spend,
            by: self.by,
        }
    }

    /// A sub-task on the endpoint the call asked for by name.
    ///
    /// Refused rather than quietly given another: a model that named an
    /// endpoint and silently got a different one has been told its choice was
    /// honoured when it was not, and the answer it comes back with is about a
    /// model nobody thinks it used.
    ///
    /// Who decides is the stance, and the line it draws here is the one it
    /// draws everywhere else. Up to `assist` the person is asked, because
    /// running this workspace's work through a particular endpoint is a
    /// decision with a cost — somebody's tokens, or content leaving for a host
    /// they did not pick for this. Past it the agent decides alone and says
    /// which and why, rather than proceeding quietly.
    async fn errand_on(
        &self,
        named: &str,
        role: Option<&str>,
    ) -> std::result::Result<std::sync::Arc<dyn Provider>, String> {
        let config = &self.rook.config;
        if let Some(alias) = crate::remote_agents::worker::alias() {
            if alias != named {
                return Err("pinned workers cannot switch model".into());
            }
            return Ok(self.provider.clone());
        }
        if !config.models.contains_key(named) {
            return Err(match config.models.is_empty() {
                true => format!(
                    "{named:?} is not an endpoint: nothing is configured under `[models]`, so \
                     there is nothing to choose between. Leave `model` out."
                ),
                false => format!(
                    "{named:?} is not one of the configured endpoints. There is: {}.",
                    config.models.keys().cloned().collect::<Vec<_>>().join(", ")
                ),
            });
        }
        // The address rather than the name, because that is what a rule in the
        // policy can match and what a person reading the question needs: the
        // name says nothing about where the work would go.
        let going_to = crate::models::endpoint_for(config, &self.vault, named)
            .ok()
            .flatten()
            .map(|endpoint| endpoint.url)
            .unwrap_or_else(|| named.to_string());

        let source = role.map_or_else(|| "a sub-task".to_string(), |r| format!("configured team role {r}"));
        if self.policy.stance() <= Stance::Assist {
            let risk = rook_tools::policy::Risk::Network(going_to.clone());
            let asking = format!("{source} would run on {named}, at {going_to}");
            match self.approver.ask(DELEGATE, &risk, Some(&asking)).await {
                rook_tools::policy::Approval::Once => {}
                rook_tools::policy::Approval::ForRun => self.policy.grant_for_run(&risk.subject()),
                rook_tools::policy::Approval::KindForRun => self.policy.grant_kind_for_run(&risk),
                rook_tools::policy::Approval::Deny(why) => return Err(format!("refused: {why}")),
                rook_tools::policy::Approval::Unanswered(why) => {
                    return Err(rook_tools::policy::no_one_answered(&why));
                }
            }
        } else {
            self.report(Reported::Decision(format!("{source} on {named}, at {going_to}")));
        }

        match crate::models::pinned_errand(config, &self.vault, named) {
            Ok(chosen) => Ok(std::sync::Arc::from(chosen)),
            Err(why) => Err(format!("{named:?} cannot be used: {why}")),
        }
    }

    /// What a delegated errand runs on.
    ///
    /// The same shape as [`Self::summariser`], and the same reasoning: an
    /// errand is bounded work to get through rather than the judgement the turn
    /// was asked for, and a smaller model on the same endpoint gets through it
    /// faster. A call that says `careful` is given the turn's own instead —
    /// the configuration sets the default and the model may ask upward, which
    /// is the way round that fails safely.
    fn errand_provider(&self) -> std::result::Result<std::sync::Arc<dyn Provider>, String> {
        let config = &self.rook.config.agent;
        if crate::remote_agents::worker::alias().is_some() {
            return Ok(self.provider.clone());
        }
        let spec = config.errand_model.trim();
        let active = self.provider.configured_source().unwrap_or(&config.model);
        if config.fallbacks.reuse_primary(spec, active, config.fallbacks.errand.as_deref()) {
            return Ok(self.provider.clone());
        }
        let spec = if spec.is_empty() { active } else { spec };
        match crate::models::errand_provider_for(&self.rook.config, &self.vault, spec) {
            Ok(provider) => Ok(std::sync::Arc::from(provider)),
            Err(e)
                if config.fallbacks.explicit_only
                    || config.fallbacks.errand.is_some()
                    || config.fallbacks.main.is_some() =>
            {
                Err(format!("explicit errand route unavailable: {e}"))
            }
            Err(e) => {
                tracing::warn!(
                    "`[agent] errand_model` {spec:?} could not be built ({e}); using {}",
                    config.model
                );
                Ok(self.provider.clone())
            }
        }
    }
}

#[cfg(test)]
#[path = "delegation_audit.rs"]
mod audit;

#[cfg(test)]
mod relay_tests {
    use super::{Interjections, relay};
    use std::sync::Arc;

    #[test]
    fn inspection_requires_enforced_limits_on_every_child() {
        use super::{equipment_for, inspection_only};
        use serde_json::json;
        let args = json!({"read_only":true,"tasks":["inspect",{"task":"restricted","tools":["search","write_file"]}]});
        assert!(inspection_only(&args));
        let eq = equipment_for(&args, "inspect").unwrap().unwrap();
        assert!(eq.allows("read_file"));
        for tool in ["run_command", "write_file", "delegate", "remember", "stance"] {
            assert!(!eq.allows(tool));
        }
        let restricted = equipment_for(&args, "restricted").unwrap().unwrap();
        assert!(restricted.allows("search"));
        assert!(!restricted.allows("write_file") && !restricted.allows("read_file"));
        assert!(inspection_only(&json!({"tasks":[{"task":"a","tools":["read_file"]}]})));
        for unsafe_args in [
            json!({"tasks":["read only"]}),
            json!({"tasks":[{"task":"a","tools":[]}, "b"]}),
            json!({"tasks":[{"task":"a","tools":["run_command"]}]}),
            json!({"tasks":["a"],"read_only":true,"executor":"worker"}),
            json!({"tasks":["a"],"read_only":true,"isolation":"worktree"}),
            json!({"tasks":["a"],"read_only":"true"}),
        ] {
            assert!(!inspection_only(&unsafe_args));
        }
    }

    #[test]
    fn named_role_validation_precedes_dispatch() {
        use serde_json::json;
        let mut args = json!({"tasks":[{"role":"qa","task":"check"}]});
        assert!(super::roles_for(&args, false).is_err());
        assert_eq!(super::roles_for(&args, true).unwrap()["check"], "qa");
        args["executor"] = json!("external");
        assert!(super::roles_for(&args, true).is_err());
        assert!(
            super::roles_for(&json!({"tasks":[{"role":"qa","task":"a"},{"role":"qa","task":"b"}]}), true)
                .is_err()
        );
    }
    #[test]
    fn task_tool_allowlists_validate_before_spawn_and_intersect_parent_authority() {
        use serde_json::json;
        let args = json!({"tasks":[{"task":"inspect","tools":["read_file","write_file"]}]});
        let child = super::equipment_for(&args, "inspect").unwrap().unwrap();
        let parent: crate::recipes::Equipment =
            serde_json::from_value(json!({"tools":["read_file","delegate"]})).unwrap();
        let inherited = parent.intersect(&child);
        assert!(inherited.allows("read_file"));
        assert!(!inherited.allows("write_file"));
        assert!(!inherited.allows("delegate"));
        assert!(
            super::equipment_for(&json!({"tasks":[{"task":"inspect","tools":false}]}), "inspect").is_err()
        );
        assert!(
            super::equipment_for(
                &json!({"tasks":[{"task":"inspect","tools":["read_file"]},{"task":"inspect","tools":[]}]}),
                "inspect"
            )
            .is_err()
        );
        assert!(
            super::equipment_for(&json!({"tasks":[{"task":"inspect","tools":vec!["x";129]}]}), "inspect")
                .is_err()
        );
        let empty = super::equipment_for(&json!({"tasks":[{"task":"inspect","tools":[]}]}), "inspect")
            .unwrap()
            .unwrap();
        assert!(!empty.allows("read_file"), "an empty allowlist grants no tools");
    }

    /// One queue each, because taking from one shared queue would give the
    /// message to whichever child stepped first and to none of the others.
    #[test]
    fn what_is_said_mid_delegation_reaches_every_child_and_is_kept_for_the_parent() {
        let parent = Interjections::default();
        let children: Vec<Arc<Interjections>> = (0..3).map(|_| Default::default()).collect();
        let mut carried = Vec::new();

        parent.say("use serde, not a hand-rolled parser");
        relay(&parent, &children, &mut carried);

        for child in &children {
            assert_eq!(child.take(), ["use serde, not a hand-rolled parser"]);
        }
        assert_eq!(carried, ["use serde, not a hand-rolled parser"], "and the parent still hears it");

        // Polled many times a second: a message must go out once.
        relay(&parent, &children, &mut carried);
        assert!(children[0].take().is_empty());
        assert_eq!(carried.len(), 1);
    }
}
