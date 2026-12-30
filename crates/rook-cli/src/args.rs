//! Command-line grammar; execution lives in `commands`.

use crate::turn_options::TurnArgs;
use clap::{Parser, Subcommand};
use rook_core::AGENT_VERSION;
use std::path::PathBuf;

#[derive(Parser)]
#[command(
    name = "rook",
    version = AGENT_VERSION,
    about = "A compact autonomous agent with an inspectable memory",
    long_about = "Rook keeps everything it does in a content-addressed local store.\n\
                  Every subcommand under `store`, `session` and `skills` exists so that\n\
                  memory is something you can read, diff and roll back — not a black box."
)]
pub(crate) struct Cli {
    /// Workspace root. Defaults to the current directory.
    #[arg(long, short = 'C', global = true)]
    pub(crate) workspace: Option<PathBuf>,
    /// Emit JSON instead of tables.
    #[arg(long, global = true)]
    pub(crate) json: bool,
    /// Approve everything the deny list does not forbid, without asking.
    #[arg(long, short = 'y', global = true)]
    pub(crate) yes: bool,
    #[command(subcommand)]
    pub(crate) command: Option<Command>,
}

#[derive(Subcommand)]
pub(crate) enum Command {
    /// Evaluate a command from stdin against the local policy without running it.
    #[command(name = "check-command")]
    CheckShell {
        /// Select the stance for this check. A read-only configuration remains read-only.
        #[arg(long)]
        stance: Option<String>,
    },
    /// Ask the configured model without session storage. Tools are off by default.
    Ask {
        #[command(flatten)]
        wait: crate::ask::Wait,
        /// Use the parent as an MCP server over paired pipes. Read the prompt
        /// as the first JSON line and emit a final JSON answer.
        #[arg(long)]
        mcp_stdio: bool,
        /// System instruction for this request.
        #[arg(long)]
        instruction: Option<String>,
        /// Model alias for this request only; defaults to agent.model.
        #[arg(long)]
        model: Option<String>,
        /// Maximum output tokens per request, including reasoning. Limited by available context.
        #[arg(long, value_parser = clap::value_parser!(u32).range(1..))]
        max_output_tokens: Option<u32>,
        /// Question (reads stdin when omitted).
        prompt: Vec<String>,
    },
    /// Inspect optional MCP Apps; interactive views are available in the browser.
    McpApps {
        session: String,
        #[arg(default_value = "")]
        request: String,
    },
    /// List, save, inspect or delete reusable prompts; accepts a bounded JSON action.
    Presets {
        #[arg(default_value = "")]
        request: String,
    },
    /// Create the store and the config file, and say where skills go.
    Init,
    /// Report what Rook detected about this machine and what it means for skills.
    Doctor,
    /// Inspect or revoke local controller registrations.
    #[command(subcommand)]
    Devices(DevicesCmd),
    /// Show configured Mainline bootstrap addresses offline. Never publishes a task.
    Discovery {
        /// Send one UDP ping per configured bootstrap host, exposing your IP to it.
        #[arg(long)]
        probe: bool,
        /// Run a bounded Mainline find_node walk. Contacted peers see your IP.
        #[arg(long, conflicts_with = "probe")]
        lookup: bool,
    },
    /// Inspect durable inbound delivery receipts; empty lists the newest page.
    Events {
        #[arg(default_value = "")]
        request: String,
    },
    /// Inspect Telegram routing and outbound delivery decisions.
    Telegram {
        #[arg(default_value = "")]
        request: String,
    },
    /// Check GitHub for a newer rook, and fetch it.
    ///
    /// The previous version is kept beside the new one as `rook.previous`, so
    /// going back is a rename. `--check` only asks.
    Update {
        /// Say what is published and stop, without fetching anything.
        #[arg(long, conflicts_with_all = ["force", "rollback"])]
        check: bool,
        /// Fetch and replace even where the published version is not newer,
        /// which is how a broken install is repaired or a version undone.
        #[arg(long, conflicts_with = "rollback")]
        force: bool,
        /// Put back what the last update replaced, without asking GitHub
        /// anything. Running it again undoes it.
        #[arg(long)]
        rollback: bool,
        /// As JSON.
        #[arg(long)]
        json: bool,
    },
    /// Talk to the agent interactively.
    Chat {
        /// Continue an existing session instead of starting one. `last` is the
        /// most recent in this workspace.
        #[arg(long)]
        session: Option<String>,
    },
    /// Run a single turn against the configured model.
    Run {
        prompt: Vec<String>,
        #[command(flatten)]
        output: TurnArgs,
        /// Continue an existing session instead of starting one. `last` is the
        /// most recent in this workspace.
        #[arg(long)]
        session: Option<String>,
    },
    /// Chat, and browse the store, sessions and skills, in the terminal.
    Tui {
        /// Open an existing session. `last` selects the latest conversation in
        /// this workspace. Without -C, an explicit session follows its project.
        #[arg(long)]
        session: Option<String>,
        /// Take the store for this window alone rather than sharing it through
        /// `rookd`. One process, and no second window while it runs.
        #[arg(long)]
        alone: bool,
    },
    /// Read the configuration, fill in what it does not say, and check it.
    #[command(subcommand)]
    Config(ConfigCmd),
    /// Inspect public price references offline; explicitly refresh or apply missing rates.
    Prices {
        #[arg(long)]
        source: Option<String>,
        #[arg(long, conflicts_with_all = ["apply", "interactive"])]
        refresh: bool,
        /// Token from a reviewed listing. Requires an exact named source.
        #[arg(long, requires = "source", conflicts_with = "interactive")]
        apply: Option<String>,
        /// Open the terminal price form.
        #[arg(long)]
        interactive: bool,
    },
    /// Scheduled tasks: create schedules and inspect their sessions.
    #[command(subcommand)]
    Task(TaskCmd),
    /// Work at one goal across many turns, with the checks run between them.
    ///
    /// A turn ends and something has to decide whether there is another one.
    /// Here that decision reads what the harness measured and what the
    /// filesystem says changed — never the turn's account of itself.
    Work {
        /// The standing goal, carried into every iteration; --resume uses the saved goal.
        #[arg(required_unless_present = "resume")]
        goal: Vec<String>,
        /// Iterations at most. Zero lifts it, and then the other two bound it.
        #[arg(long, default_value_t = 10)]
        most: u32,
        /// Stop once the run has spent this many tokens, counted between
        /// iterations — so the one that crosses the line finishes first. Zero
        /// lifts it.
        #[arg(long, default_value_t = 0)]
        tokens: u64,
        /// Keep going after the checks pass, looking for more to do, rather
        /// than stopping at the first clean evaluation.
        #[arg(long)]
        keep_going: bool,
        /// Approve everything the deny list does not forbid, for a run nobody
        /// is watching. Without it an unattended run refuses what it cannot get
        /// approved, which is the safe end of the wait and also a short run.
        #[arg(long)]
        yes: bool,
        /// Carry on the last run in this workspace rather than starting one.
        ///
        /// A run measured in days is one a machine reboots in the middle of,
        /// and what it has done by then — the iterations, what the checks said,
        /// what it spent — is worth more than starting over.
        #[arg(long)]
        resume: bool,
    },
    /// Run the checks this project is judged by, from `.rook/evaluation.toml`.
    ///
    /// The harness runs them, not the model — an agent that could run its own
    /// evaluation could run it until it passed.
    Eval {
        /// Print the report as JSON, for something else to read.
        #[arg(long)]
        json: bool,
    },
    /// List the models the configured provider says it can serve.
    Models {
        /// Put every configured endpoint back in the rotation and ask each one.
        /// For after topping up an account or starting a server, when the
        /// answer wanted is "does it work now" rather than "in a minute".
        #[arg(long)]
        recheck: bool,
        /// One endpoint from `[models]` rather than the configured one. For
        /// seeing what a machine serves before pointing anything at it.
        #[arg(long)]
        source: Option<String>,
        /// Read cached observations, or the configured model if none exist. No network or credential helpers.
        #[arg(long, conflicts_with_all = ["refresh", "recheck"])]
        offline: bool,
        /// Contact the endpoint now; do not fall back to cached observations.
        #[arg(long, conflicts_with = "recheck")]
        refresh: bool,
        /// Include cache origin, age and notices in the JSON object.
        #[arg(long, requires = "json", conflicts_with = "recheck")]
        metadata: bool,
    },
    /// Speak the Agent Client Protocol on stdio, for editors.
    Acp {
        /// List trusted SSH workspaces as JSON without connecting.
        #[arg(long, conflicts_with_all = ["ssh_profile", "local_workspace"])]
        ssh_profiles: bool,
        /// Run this server against one trusted native SSH workspace.
        #[arg(long, requires = "profile_id", conflicts_with = "local_workspace")]
        ssh_profile: Option<String>,
        /// Expected identity from --ssh-profiles.
        #[arg(long, requires = "ssh_profile")]
        profile_id: Option<String>,
        /// Refuse a globally configured native SSH workspace.
        #[arg(long)]
        local_workspace: bool,
        /// Share one local rookd store across independent editor connections.
        #[arg(long, conflicts_with = "ssh_profiles")]
        shared: bool,
    },
    /// Start the HTTP, WebSocket and MCP backend. Run web/serve.mjs for the UI.
    Serve {
        #[arg(long)]
        port: Option<u16>,
    },
    /// Look after the `rookd` that holds the store for every window.
    #[command(subcommand)]
    Daemon(DaemonCmd),
    /// Inspect and maintain the object store.
    #[command(subcommand)]
    Store(StoreCmd),
    /// Inspect session transcripts.
    #[command(subcommand)]
    Session(SessionCmd),
    /// List, author and version skills.
    #[command(subcommand)]
    Skills(SkillCmd),
    /// Snapshot and restore parts of the workspace.
    #[command(subcommand)]
    Checkpoint(CheckpointCmd),
    /// Inspect the external tool servers from `[[mcp]]` in config.toml.
    #[command(subcommand)]
    Mcp(McpCmd),
    /// Read, edit and audit what the agent remembers.
    #[command(subcommand)]
    Memory(MemoryCmd),
    /// The documentation the agent has gathered and reads from.
    #[command(subcommand)]
    Docs(DocsCmd),
    /// Secrets the agent can use by name, and never see the value of.
    #[command(subcommand)]
    Secrets(SecretsCmd),
    /// Print a secret to whatever asked for a password. Set as `SSH_ASKPASS`
    /// for a command that names one; not useful by hand.
    #[command(hide = true)]
    Askpass { name: String },
    /// Ask the language servers what the agent would ask them.
    #[command(subcommand)]
    Lsp(LspCmd),
    /// Search everything the agent has said, read and run.
    Search {
        query: Vec<String>,
        /// Only this session.
        #[arg(long)]
        session: Option<String>,
        /// Skip file contents, which are most of a store by size.
        #[arg(long)]
        conversation: bool,
        #[arg(long, default_value_t = 40)]
        limit: usize,
    },
}

#[derive(Subcommand)]
pub(crate) enum DaemonCmd {
    /// Where it is, how long it has been up, and whether it is the build that
    /// is installed.
    Status,
    /// Start one, if none is answering.
    Start,
    /// Stop it. A turn in flight is named rather than dropped.
    Stop {
        /// End the turns that are running.
        #[arg(long)]
        force: bool,
    },
    /// Close admission and wait for current owners; pending questions remain reachable.
    Drain {
        #[arg(long, default_value = "300")]
        timeout_secs: u64,
        #[arg(long)]
        restart: bool,
        #[arg(long, conflicts_with_all = ["restart", "cancel", "id"])]
        status: bool,
        #[arg(long, conflicts_with_all = ["restart", "id"])]
        cancel: Option<String>,
        /// Retain this caller ID for an exact retry after uncertain delivery.
        #[arg(long)]
        id: Option<String>,
    },
    /// Stop it and start the installed build in its place.
    Restart {
        /// End the turns that are running.
        #[arg(long)]
        force: bool,
        #[arg(long, hide = true)]
        drain_receipt: Option<String>,
    },
}

#[derive(Subcommand)]
pub(crate) enum LspCmd {
    /// Which language servers apply here.
    Servers,
    /// What the type checker thinks is wrong with a file.
    Diagnostics { path: String },
    /// Where a name used in a file is defined.
    Definition { path: String, symbol: String },
    /// What refers to a name, as the type checker sees it.
    References { path: String, symbol: String },
    /// Find a symbol anywhere in the workspace.
    Symbol { query: String },
    /// Fetch a language server this machine does not have, checked against the
    /// digest its publisher lists, into the state directory.
    Install { name: String },
    /// Fetch again every server `install` put in place, and say which moved.
    Update,
}

#[derive(Subcommand)]
pub(crate) enum MemoryCmd {
    /// Everything remembered that applies here.
    Ls {
        /// Include facts scoped to other workspaces.
        #[arg(long)]
        all: bool,
    },
    /// Rank memory against a query, showing why each result matched.
    Search { query: Vec<String> },
    /// Teach it something.
    Add {
        text: Vec<String>,
        #[arg(long)]
        tag: Vec<String>,
        /// Applies everywhere, not just this workspace.
        #[arg(long)]
        global: bool,
        /// Always keep in context, regardless of relevance.
        #[arg(long)]
        pin: bool,
    },
    /// Drop a fact by id or exact text.
    Rm { id: String },
    /// Every recorded state of memory.
    History,
    /// What changed between two recorded states.
    Diff { a: String, b: String },
    /// What has been learned or forgotten since a number of days ago.
    Since {
        #[arg(default_value_t = 1)]
        days: i64,
    },
}

#[derive(Subcommand)]
pub(crate) enum DocsCmd {
    /// What is kept, newest first.
    Ls,
    /// Read a kept set: the passages that answer a question, or the pages it
    /// was made from.
    Show {
        topic: String,
        /// Which version. The current one when not said.
        #[arg(long)]
        version: Option<String>,
        /// Show the passages that answer this rather than the page list.
        #[arg(long)]
        question: Option<String>,
        /// Print a page whole, by its number in the list.
        #[arg(long)]
        page: Option<usize>,
    },
    /// Search the web for a topic's documentation, read it, and keep it here.
    Add {
        topic: String,
        #[arg(long)]
        version: Option<String>,
        /// Ask the sources what has changed and re-read only that. Age says
        /// nothing on its own — a pinned version does not go stale by getting
        /// older, and `latest` can be wrong the day after it was read.
        #[arg(long)]
        refresh: bool,
    },
    /// Drop a set, or every version of a topic.
    Rm {
        topic: String,
        #[arg(long)]
        version: Option<String>,
    },
}

#[derive(Subcommand)]
pub(crate) enum ConfigCmd {
    #[command(hide = true)]
    DesktopForm,
    /// Inspect user MCP and hook settings without exposing commands or credentials.
    Extensions {
        /// Update one field, e.g. mcp.0.enabled=false or hooks.1.timeout_secs=30.
        #[arg(long, requires = "revision")]
        set: Option<String>,
        /// Revision returned by the listing. Reject stale index-based changes.
        #[arg(long, requires = "set")]
        revision: Option<String>,
    },
    /// Edit settings interactively, with descriptions, defaults and add/remove forms.
    Edit,
    /// Every setting in force, with the ones the file does not name filled in
    /// from the defaults. What the agent reads, rather than what was written.
    Show,
    /// Read the file, name what is wrong in it, and ask every endpoint whether
    /// it is there.
    Check {
        /// Validate the file without contacting endpoints or resolving secrets.
        #[arg(long)]
        offline: bool,
    },
    /// Change one setting, leaving the rest of the file — comments included —
    /// exactly as it was.
    Set {
        /// Dotted, as `config show` prints it: `agent.model`, `agent.effort`,
        /// `models.home-llama.priority`.
        key: String,
        value: String,
    },
}

#[derive(Subcommand)]
pub(crate) enum SecretsCmd {
    /// What is set, where each comes from, and whether it answers. Never a
    /// value: there is no command here that prints one.
    Ls,
    /// Keep a value on this machine, typed rather than passed — an argument
    /// would be in the shell's history before the agent ever saw it.
    Add {
        name: String,
        /// Where the value lives instead of here: `env:NAME`, `cmd:op read …`,
        /// `keychain:service/account`. Without it, the value is asked for.
        #[arg(long)]
        source: Option<String>,
    },
    /// Drop one.
    Rm { name: String },
}

#[derive(Subcommand)]
pub(crate) enum McpCmd {
    /// Sign in to an HTTP server using OAuth and a native browser callback.
    Login { server: String },
    /// Forget stored OAuth access/refresh tokens for this server.
    Logout { server: String },
    /// Show the running daemon's installed MCP connections for this workspace.
    Status,
    /// Replace one daemon connection using current config, preserving active turns.
    Reconnect { server: String },
    /// Offer Rook's own tools over stdio, so any MCP client can use them.
    Serve {
        /// Allow anything the deny list does not forbid. Without it a client
        /// reaching a tool that changes the machine is refused, because there
        /// is nobody at this end to ask.
        #[arg(long)]
        yes: bool,
        /// Offer only task tools for this exact rookd session. Read-only by default.
        #[arg(long, value_name = "SESSION", conflicts_with = "yes")]
        tasks: Option<String>,
        /// Allow bounded Rhai queries and mark previews on that session.
        #[arg(long, requires = "tasks")]
        task_code: bool,
        /// Allow task_apply to change checkmarks on idle incomplete turns.
        #[arg(long, requires = "tasks")]
        task_write: bool,
    },
    /// Connect every configured server and report what it offers.
    Ls,
    /// List one server's tools with their schemas.
    Tools { server: String },
    /// Call a tool directly, without a model in the loop.
    Call {
        server: String,
        tool: String,
        /// Arguments as JSON.
        #[arg(default_value = "{}")]
        args: String,
    },
}

#[derive(Subcommand)]
pub(crate) enum StoreCmd {
    /// Size, compression ratio and per-kind breakdown.
    Stat,
    /// List objects.
    Ls {
        #[arg(long)]
        kind: Option<String>,
        #[arg(long, default_value_t = 50)]
        limit: usize,
    },
    /// Print one object by hash prefix.
    Cat { id: String },
    /// List refs, optionally under a prefix.
    Refs { prefix: Option<String> },
    /// Collect unreachable objects.
    Gc {
        #[arg(long)]
        dry_run: bool,
    },
    /// Apply the retention policy.
    Prune {
        #[arg(long)]
        dry_run: bool,
    },
    /// Prune, collect, enforce the size budget and retrain dictionaries.
    Maintain {
        #[arg(long)]
        dry_run: bool,
    },
    /// Re-read and re-hash every object.
    Verify,
    /// Train compression dictionaries from what is already stored.
    Train,
}

#[derive(Subcommand)]
pub(crate) enum SessionCmd {
    /// Read typed delegated result receipts and saved-source availability.
    Results {
        id: String,
    },
    /// Read the last saved assistant answer on this branch (never touches the clipboard).
    LastAnswer {
        id: String,
        /// Explicitly select the last internal compaction summary instead.
        #[arg(long)]
        summary: bool,
    },
    /// Inspect or durably queue a session model for its next turn.
    Model {
        id: String,
        model: Option<String>,
        /// Commit this reasoning effort in the same durable selection.
        #[arg(long, requires = "model", value_parser = ["low", "medium", "high", "xhigh", "max"])]
        effort: Option<String>,
        /// Reuse this ID and revision for an exact retry after an uncertain response.
        #[arg(long)]
        request_id: Option<String>,
        #[arg(long, requires = "request_id")]
        revision: Option<u64>,
    },
    /// List sessions needing an answer; saved observations are marked as unverified.
    Attention {
        #[arg(long)]
        after: Option<String>,
        #[arg(long)]
        limit: Option<usize>,
    },
    /// Diagnose a delegated checkout; restore only with a reviewed source token.
    Worktree {
        parent: String,
        child: String,
        #[arg(long)]
        restore: Option<String>,
    },
    /// Show bounded source excerpts to review before carrying a branch summary.
    SummaryDraft {
        source: String,
        target: String,
        /// Ask the configured model to condense the excerpts into an editable draft.
        #[arg(long)]
        suggest: bool,
    },
    /// Carry a reviewed summary from one branch into another as attributed history.
    Summary {
        source: String,
        target: String,
        text: String,
        /// Reject saving if the source gained events after the draft was read.
        #[arg(long)]
        source_through: Option<u64>,
    },
    /// Give a conversation branch a name.
    Rename {
        id: String,
        title: String,
    },
    /// List labelled event positions in a conversation.
    Bookmarks {
        id: String,
    },
    /// Label one saved event for later navigation.
    Bookmark {
        id: String,
        event: u64,
        label: String,
    },
    /// Remove an event's bookmark.
    Unbookmark {
        id: String,
        event: u64,
    },
    /// Fork from an event; user messages are returned as an editable draft.
    Branch {
        id: String,
        event: u64,
    },
    /// Inspect ancestors and direct conversation branches without restoring files.
    Tree {
        id: String,
        #[arg(long)]
        after: Option<String>,
    },
    /// Inspect background work across ancestors and direct children, without switching sessions.
    Background {
        id: String,
        #[arg(long)]
        after: Option<String>,
    },
    /// Recorded turn results and cumulative token usage; newest page first.
    Turns {
        id: String,
        #[arg(long)]
        before: Option<u64>,
    },
    /// Inspect, edit or withdraw queued messages without starting a turn.
    Queue {
        id: String,
        #[command(subcommand)]
        action: Option<QueueCmd>,
    },
    /// Export bounded diagnostics; conversation content is excluded by default.
    Diagnostics {
        id: String,
        /// Save a new file instead of printing JSON. Existing files are preserved.
        #[arg(long)]
        output: Option<std::path::PathBuf>,
        /// Include redacted log tails, which may still contain private application text.
        #[arg(long)]
        logs: bool,
    },
    /// Inspect interrupted execution, or acknowledge one reviewed operation.
    Recovery {
        id: String,
        /// Inspect the delegation root and its descendants. Acknowledgements require the owning session.
        #[arg(long, conflicts_with = "acknowledge")]
        family: bool,
        #[arg(long, requires = "note")]
        acknowledge: Option<String>,
        /// What was checked and what happened; acknowledgement never retries it.
        #[arg(long, requires = "acknowledge")]
        note: Option<String>,
    },
    Ls {
        /// Every workspace, not just this one.
        #[arg(long)]
        all: bool,
    },
    /// Find previous conversations in the current workspace, or read a hit.
    Recall {
        /// Literal search text, or a JSON request with session/around/cursor.
        request: String,
    },
    /// Inspect composite recipe stages, bounded sources and reviewed interruptions.
    Recipes {
        id: String,
        #[arg(default_value = "")]
        request: String,
    },
    /// Inspect the selected execution environment or explicitly release a retained resource.
    Environment {
        id: String,
        #[arg(default_value = "")]
        request: String,
    },
    /// Review, revise, apply and undo task-grounded knowledge proposals.
    Learning {
        id: String,
        /// JSON action; empty lists reviewable knowledge proposals.
        #[arg(default_value = "")]
        request: String,
    },
    /// Create, run, compare and inspect a retained experiment tree.
    Experiment {
        id: String,
        /// JSON action; empty lists the experiment tree.
        #[arg(default_value = "")]
        request: String,
    },
    /// Inspect shell preimages, prepare selected restore, or recover interrupted captures.
    ShellUndo {
        id: String,
        #[arg(default_value = "")]
        request: String,
    },
    /// Capture/inspect a frozen review, read its source, or add line comments.
    Review {
        id: String,
        /// JSON action; empty captures current working changes.
        #[arg(default_value = "")]
        request: String,
    },
    /// Browse a bounded page (newest by default), or jump to one event.
    History {
        id: String,
        #[arg(long, conflicts_with = "before")]
        from: Option<u64>,
        #[arg(long)]
        before: Option<u64>,
        #[arg(long)]
        limit: Option<usize>,
    },
    /// Inspect recorded model calls, or export them to a new local JSON file.
    ModelCalls {
        id: String,
        #[arg(long, default_value_t = 0)]
        from: u64,
        /// Inclusive saved event boundary; the current prefix is frozen by default.
        #[arg(long)]
        through: Option<u64>,
        #[arg(long, value_parser = ["main", "checking", "completion_check", "output_repair", "compaction", "aside", "final_answer", "branch_summary", "learning"])]
        purpose: Option<String>,
        /// Preview prints metadata; records includes payloads; dataset selects complete visible pairs for review.
        #[arg(long, default_value = "preview", value_parser = ["preview", "records", "dataset"])]
        format: String,
        /// Required for records/dataset. Existing files are never replaced.
        #[arg(long)]
        output: Option<std::path::PathBuf>,
    },
    /// Save selected conversation events as a standalone local HTML review file.
    ExportHtml {
        id: String,
        /// First event number (inclusive).
        #[arg(long, default_value_t = 0)]
        from: u64,
        /// Last event number (inclusive); defaults to the current history end.
        #[arg(long)]
        through: Option<u64>,
        /// New file to create; an existing file is never replaced.
        #[arg(long, required_unless_present = "preview")]
        output: Option<std::path::PathBuf>,
        /// share omits internal events; share-tools includes tools; archive includes readable internals.
        #[arg(long, default_value = "share", value_parser = ["share", "share-tools", "archive"])]
        profile: String,
        /// Print the omission manifest and bounded HTML preview without creating a file.
        #[arg(long)]
        preview: bool,
    },
    /// Search literal text within one transcript; follow the returned cursor.
    Find {
        id: String,
        query: String,
        #[arg(long, default_value_t = 0)]
        from: u64,
        #[arg(long, default_value_t = 0)]
        offset: u64,
        #[arg(long)]
        through: Option<u64>,
    },
    /// Read an event body in byte pages without loading its whole payload.
    Entry {
        id: String,
        seq: u64,
        #[arg(long, default_value_t = 0)]
        offset: u64,
    },
    /// Save one retained tool image to a new local file (zero-based index).
    Image {
        id: String,
        seq: u64,
        #[arg(long, default_value_t = 0)]
        index: usize,
        #[arg(long)]
        output: std::path::PathBuf,
    },
    /// Produce a bounded, attributed data quote for a new prompt.
    Quote {
        id: String,
        seq: u64,
        #[arg(long, default_value_t = 0)]
        offset: u64,
    },
    /// Print a session transcript.
    Show {
        id: String,
        #[arg(long, default_value_t = 0)]
        from: u64,
        #[arg(long, default_value_t = 200)]
        limit: usize,
        /// Bytes of each payload to show before eliding.
        #[arg(long, default_value_t = 4096)]
        max_body: usize,
    },
    Rm {
        id: String,
    },
    /// Show what a session is costing in context, and of what.
    Context {
        id: String,
        /// Model context window to measure against. Defaults to the configured
        /// model's own, which is the number the agent budgets against.
        #[arg(long)]
        window: Option<usize>,
    },
    /// What a session changed on disk, from its own checkpoints.
    Diff {
        id: String,
        /// Names and counts only.
        #[arg(long)]
        stat: bool,
    },
    /// Show or set what a session is for.
    Goal {
        id: String,
        /// Leave empty to show the current goal.
        goal: Vec<String>,
    },
    /// Move a session to another workspace, so its next turn runs there.
    ///
    /// A session's turns run where it was started, on purpose. This is the way
    /// to change that when the directory was the wrong one — one project deep
    /// for work that spans the projects beside it — rather than losing the
    /// transcript and beginning again.
    Move {
        id: String,
        /// The workspace its turns should run in from now on.
        to: std::path::PathBuf,
    },
    /// Fork a session at a sequence number, keeping the original intact.
    Fork {
        id: String,
        #[arg(long)]
        at: u64,
    },
    /// Fork at a sequence number and put the workspace files back with it.
    Rewind {
        id: String,
        #[arg(long)]
        to: u64,
        /// Rewind the conversation only, leaving files as they are.
        #[arg(long)]
        keep_files: bool,
    },
}

#[derive(Subcommand)]
pub(crate) enum QueueCmd {
    /// Queue steering without starting a turn. Keep both ID and target for retry.
    Submit {
        /// Start a new turn after the current turn or whole goal completes.
        #[arg(long)]
        follow_up: bool,
        #[arg(long, requires = "target")]
        id: Option<String>,
        #[arg(long, requires = "id")]
        target: Option<String>,
        #[arg(required = true, trailing_var_arg = true)]
        text: Vec<String>,
    },
    /// Read a bounded page. Pending messages are shown by default.
    List {
        #[arg(long)]
        all: bool,
        #[arg(long)]
        after: Option<String>,
    },
    /// Read the complete text of one receipt.
    Show { reference: String },
    /// Replace pending text using the revision shown in the queue.
    Edit {
        reference: String,
        #[arg(long)]
        revision: u64,
        #[arg(required = true, trailing_var_arg = true)]
        text: Vec<String>,
    },
    /// Withdraw pending text; accepted messages cannot be recalled.
    Withdraw {
        reference: String,
        #[arg(long)]
        revision: u64,
    },
}

#[derive(Subcommand)]
pub(crate) enum SkillCmd {
    /// List skills that apply here.
    Ls {
        /// Include skills whose requirements do not match this machine.
        #[arg(long)]
        all: bool,
    },
    /// Print a skill's resolved body for this environment.
    Show { name: String },
    /// Read a page of a bundled text resource without broadening workspace access.
    Resource {
        name: String,
        path: String,
        #[arg(long, default_value_t = 0)]
        offset: usize,
        #[arg(long)]
        identity: Option<String>,
    },
    /// Explain which version was chosen and why the others were not.
    Why { name: String },
    /// What the configured sources offer, best match first.
    Search {
        /// Words to match against a name or description. Empty lists everything.
        #[arg(default_value = "")]
        query: String,
        /// Fetch the sources again before looking.
        #[arg(long)]
        refresh: bool,
        /// Include source failures with JSON results as {items, errors}.
        #[arg(long, requires = "json")]
        diagnostics: bool,
    },
    /// List a local skills snapshot. Install only the exact bundle named by --select.
    Import {
        /// Directory containing manifest.json and optional skipped.json.
        root: PathBuf,
        /// Match a name or relative path without installing.
        #[arg(long, conflicts_with = "select")]
        filter: Option<String>,
        /// Exact bucket/path from the listing. Existing skills are never replaced.
        #[arg(long)]
        select: Option<String>,
    },
    /// Install a skill a source offers, by name.
    Install {
        name: String,
        #[arg(long)]
        source: Option<String>,
    },
    /// Where `search` and `install` look.
    Sources,
    /// Bring skills installed from a source up to what it offers now. Skills
    /// written here, and installed ones edited since, are left alone and said.
    Update,
    /// Scaffold a new skill.
    New {
        name: String,
        #[arg(long, short)]
        description: String,
    },
    /// Record the skill's current content as a new version in the store.
    Capture {
        name: String,
        #[arg(long, short)]
        message: Option<String>,
    },
    /// Show a skill's captured versions.
    History { name: String },
    /// Diff two captures by object id.
    Diff { a: String, b: String },
    /// Restore a captured version over the skill's directory.
    Rollback { name: String, object: String },
}

#[derive(Subcommand)]
pub(crate) enum CheckpointCmd {
    Create {
        name: String,
        #[arg(long)]
        path: Option<PathBuf>,
    },
    Ls,
    Restore {
        object: String,
        #[arg(long)]
        to: PathBuf,
    },
}

#[derive(Subcommand)]
pub(crate) enum TaskCmd {
    /// Create a scheduled task. Prefer F4 in rook tui for an interactive form.
    Schedule {
        #[arg(required = true)]
        goal: Vec<String>,
        #[arg(long)]
        when: String,
        #[arg(long, default_value = "UTC")]
        timezone: String,
        #[arg(long, default_value = "assist")]
        stance: String,
        #[arg(long, default_value_t = 3600)]
        seconds: u64,
        #[arg(long, default_value_t = 100000)]
        tokens: u64,
        #[arg(long, default_value_t = 100)]
        max_iterations: u32,
        /// Reuse this id when retrying a submission after a lost response.
        #[arg(long)]
        id: Option<String>,
    },
    Enable {
        id: String,
    },
    Disable {
        id: String,
    },
    Run {
        id: String,
    },
    Delete {
        id: String,
    },
    CancelRun {
        id: String,
    },
    /// Legacy immediate run; use /goal in a conversation.
    #[command(hide = true)]
    Start {
        #[arg(required = true)]
        goal: Vec<String>,
        #[arg(long)]
        max_iterations: Option<u32>,
        #[arg(long)]
        tokens: Option<u64>,
        #[arg(long)]
        seconds: Option<u64>,
    },
    List,
    Show {
        id: String,
    },
    /// Save a correction; report separately when it enters the agent's context.
    #[command(hide = true)]
    Steer {
        id: String,
        #[arg(required = true)]
        text: Vec<String>,
        /// Reuse this id after an uncertain network response to prevent duplicates.
        #[arg(long)]
        message_id: Option<String>,
        /// Wait this long for acknowledgement. Zero just saves and returns.
        #[arg(long, default_value_t = 30)]
        wait_secs: u64,
    },
    #[command(hide = true)]
    Pause {
        id: String,
        #[arg(long, requires = "generation")]
        control_id: Option<String>,
        #[arg(long, requires = "control_id")]
        generation: Option<String>,
    },
    #[command(hide = true)]
    Resume {
        id: String,
        #[arg(long, requires = "generation")]
        control_id: Option<String>,
        #[arg(long, requires = "control_id")]
        generation: Option<String>,
    },
    #[command(hide = true)]
    Cancel {
        id: String,
        #[arg(long, requires = "generation")]
        control_id: Option<String>,
        #[arg(long, requires = "control_id")]
        generation: Option<String>,
    },
    #[command(hide = true)]
    Forget {
        id: String,
    },
}

#[derive(Subcommand)]
pub(crate) enum DevicesCmd {
    /// Trust this PC only for phone revocations. Verify its SHA-256 pin independently.
    #[cfg(any(windows, target_os = "linux"))]
    TrustRevoker {
        #[arg(long)]
        cert: PathBuf,
        #[arg(long)]
        pin: String,
        /// Controller IP:port, iroh:ID (public discovery), or iroh:ID@https://relay (private).
        #[arg(long)]
        address: String,
    },
    /// List revocation peers and pending delivery counts.
    Revokers,
    /// Remove trust immediately and discard undelivered notices for this peer.
    ForgetRevoker { pin: String },
    /// Try delivering queued phone revocations now. Offline peers stay pending.
    #[cfg(any(windows, target_os = "linux"))]
    SyncRevocations,
    /// Local controller activity, newest first. Excludes automatic status polling.
    Activity {
        #[arg(long, default_value_t=50, value_parser=clap::value_parser!(u16).range(1..=256))]
        limit: u16,
    },
    /// Show the local controller certificate fingerprint.
    #[cfg(any(windows, target_os = "linux"))]
    Identity {
        /// Create the identity if absent. Never replaces an existing identity.
        #[arg(long)]
        init: bool,
        /// Write only the public DER certificate to a new file.
        #[arg(long)]
        export_cert: Option<PathBuf>,
    },
    /// Accept a private invitation on the controlling computer.
    #[cfg(windows)]
    Join {
        /// One-time pairing address printed by the host.
        #[arg(long)]
        connect: std::net::SocketAddr,
    },
    /// Publish an encrypted controller endpoint for one paired device.
    #[cfg(windows)]
    Publish {
        /// Full controller registration ID from devices list.
        #[arg(long)]
        id: String,
        /// Reachable controller IP:port (never the administrative HTTP address).
        #[arg(long)]
        address: std::net::SocketAddr,
        /// Refresh every two minutes, retrying missing DHT tokens or acknowledgements after 5–60 seconds.
        #[arg(long)]
        refresh: bool,
    },
    /// Use a paired host through its dedicated controller listener.
    #[cfg(windows)]
    Control {
        /// Controller listener address, distinct from the pairing and HTTP ports.
        #[arg(long, required_unless_present = "discover", conflicts_with = "discover")]
        connect: Option<std::net::SocketAddr>,
        /// Locate this paired host via the configured DHT.
        #[arg(long)]
        discover: bool,
        /// Full host handle printed by join.
        #[arg(long)]
        host: String,
        #[command(subcommand)]
        action: DeviceAction,
    },
    /// Pair one controller interactively using its public DER certificate.
    #[cfg(any(windows, target_os = "linux"))]
    Pair {
        /// Approved inbound route.
        #[arg(long)]
        route: String,
        /// Specific local IP:port, separate from the daemon. Port zero selects a free port.
        #[arg(long)]
        bind: std::net::SocketAddr,
        /// Public certificate exported directly from the controller.
        #[arg(long)]
        phone_cert: PathBuf,
        /// Allow submitting, tracking, reading and cancelling this phone's route tasks.
        #[arg(long)]
        tasks: bool,
    },
    /// Enable or disable tasks for one registration without changing chat access.
    Tasks {
        id: String,
        #[arg(value_parser = ["on", "off"])]
        state: String,
    },
    /// List registered controllers and their local routes.
    List,
    /// Revoke one registration by its complete ID.
    Revoke { id: String },
}

#[cfg(windows)]
#[derive(Subcommand)]
pub(crate) enum DeviceAction {
    /// Fetch the discovery reader key from this host over a direct connection.
    Provision,
    /// Verify the connection and registration.
    Probe,
    /// Send UTF-8 task text from stdin (up to 16384 bytes).
    Submit,
    /// Show progress for this registration.
    Status { receipt: String },
    /// Download the completed answer (up to 8 MiB).
    Result { receipt: String },
    /// Request cancellation of a task on this registration.
    Cancel { receipt: String },
}
