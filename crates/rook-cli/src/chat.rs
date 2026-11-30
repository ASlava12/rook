//! The interactive session.
//!
//! Everything here is a thin front end over `rook-core`: slash commands call the
//! same methods the non-interactive subcommands do, so the two cannot disagree
//! about what the agent did.

use std::io::Write;

use anyhow::{Context, Result};
use rook_core::agent::{AgentLoop, Progress};
use rook_core::{Rook, TranscriptEntry};
use rook_llm::Delta;
use rook_store::EventKind;
use rustyline::error::ReadlineError;
use rustyline::validate::{ValidationContext, ValidationResult, Validator};

use crate::fmt;

/// The line editor's one opinion about a line: whether the Enter that ended it
/// was pressed or pasted.
///
/// rustyline brackets a paste on unix and reads the bracket itself, so a pasted
/// paragraph arrives there whole. On Windows it reads console records, where
/// the bracket is not a thing, and a paste arrived as keystrokes: the first
/// newline in it accepted the line, so the first line went to the model as a
/// prompt and every line after it chased it as one of its own. What tells the
/// two apart is what is queued behind the Enter — a hand has nothing there and
/// a paste has the rest of itself — and an Enter with typing behind it is a
/// newline in the line, not the end of it. The last newline of a paste has
/// nothing behind it and does send, which is what a shell does with one.
struct Pasting;

impl Validator for Pasting {
    fn validate(&self, _: &mut ValidationContext<'_>) -> rustyline::Result<ValidationResult> {
        Ok(match rook_contain::typing_is_already_queued() {
            true => ValidationResult::Incomplete,
            false => ValidationResult::Valid(None),
        })
    }
}

// The rest of what a helper is, and nothing of it: no completion here, no
// hints, no colouring.
impl rustyline::completion::Completer for Pasting {
    type Candidate = String;
}
impl rustyline::hint::Hinter for Pasting {
    type Hint = String;
}
impl rustyline::highlight::Highlighter for Pasting {}
impl rustyline::Helper for Pasting {}

/// The editor both sessions read from: rustyline, with the opinion above.
fn editor() -> Result<rustyline::Editor<Pasting, rustyline::history::DefaultHistory>> {
    let mut editor = rustyline::Editor::new()?;
    editor.set_helper(Some(Pasting));
    Ok(editor)
}

pub(crate) fn side_question(input: &str) -> Option<&str> {
    let tail = input.trim_start().strip_prefix("/btw")?;
    (tail.is_empty() || tail.starts_with(char::is_whitespace)).then(|| tail.trim())
}

/// Every command, its argument shape and what it does — one list, because the
/// help text and the TUI's completion both answer "what can I type here" and a
/// second hand-written copy of the answer is one that drifts.
pub const COMMANDS: &[(&str, &str, &str)] = &[
    ("recall", "<literal text|JSON request>", "find previous conversations in this workspace"),
    (
        "shell-undo",
        "[JSON action]",
        "inspect shell changes, prepare selected restore, or recover an interrupted capture",
    ),
    ("mcp-apps", "[JSON action]", "inspect optional apps; interactive views are in the browser"),
    ("presets", "[JSON action]", "list/save/delete reusable prompts with revision checks"),
    ("preset", "<name>", "inspect a saved prompt and its settings"),
    ("recipes", "[JSON action]", "inspect composite recipe stages and sources"),
    ("telegram", "[JSON action]", "inspect bot routing and outbound deliveries"),
    ("events", "[JSON action]", "inspect durable inbound deliveries and their task sources"),
    ("environment", "[JSON action]", "inspect or release the selected execution resource"),
    ("learning", "[JSON action]", "review, apply or roll back task-grounded knowledge proposals"),
    ("experiment", "[JSON action]", "create, run, compare and inspect an experiment tree"),
    ("review", "[JSON action]", "capture/inspect a frozen review or add source-bound comments"),
    ("diagnostics", "[--logs] [new-file-path]", "export local diagnostics; logs are opt-in"),
    (
        "daemon",
        "status|drain [seconds]|restart [seconds]|cancel ID",
        "inspect or plan a daemon drain; pending inputs stay reachable",
    ),
    ("results", "", "read typed delegated result receipts and their saved sources"),
    ("copy", "[--summary]", "copy the last saved answer; internal summaries are opt-in"),
    ("worktree", "CHILD [restore REVIEW_TOKEN]", "diagnose/restore a missing registered child checkout"),
    (
        "export-html",
        "[share|share-tools|archive] [FROM..THROUGH] NEW_FILE",
        "download bounded saved history as local HTML",
    ),
    (
        "recovery",
        "[operation-id inspection note]",
        "inspect execution or acknowledge a reviewed unknown result",
    ),
    ("attach-image", "<path>", "attach an image to the next turn"),
    ("attach-context", "<path>", "embed a UTF-8 file in the next turn"),
    ("attachments", "[clear]", "count or clear pending attachments"),
    ("recipe", "[name [JSON parameters]|off]", "select a run recipe for subsequent turns"),
    ("output", "[path|off]", "save the final answer inside the workspace"),
    ("schema", "[file|off]", "validate the final answer against JSON Schema"),
    ("schema-retries", "[0..3]", "format-only correction attempts"),
    ("record-model-calls", "on|off|config", "local model-call recording for next turns"),
    ("followup", "<text>", "queue a new turn after the current turn or goal finishes"),
    ("queue", "", "inspect pending messages; the TUI opens an editable queue"),
    ("retry", "", "resend a saved daemon prompt with its original ID (daemon mode)"),
    ("discard", "", "forget a saved daemon prompt that may already have arrived (daemon mode)"),
    ("turns", "[before]", "recorded turn results and cumulative token usage"),
    (
        "background",
        "[session-id] [--after CURSOR]",
        "inspect family background work without changing sessions",
    ),
    ("tree", "[session-id]", "browse conversation branches; switching leaves files unchanged"),
    ("summary-draft", "<target-session>", "show bounded excerpts from this branch for review"),
    ("summary-suggest", "<target-session>", "ask the model for a historical summary draft"),
    ("summary", "<target-session> <text>", "carry a reviewed, attributed summary"),
    ("summary-at", "<target-session> <event> <text>", "carry only if the source still ends at this event"),
    ("context", "[window]", "what this conversation costs, and of what"),
    ("skills", "[name]", "skills that apply here, or one skill's body"),
    ("session", "[id|last]", "inspect this conversation or review a transfer before switching"),
    (
        "task",
        "[list|show|run|enable|disable|cancel-run|delete]",
        "scheduled tasks; F4 opens the form in the shared TUI",
    ),
    ("goal", "[text]", "start a lasting goal in this session (shared daemon), or show its goal"),
    ("stance", "[name]", "how much latitude: readonly, assist or autonomous"),
    ("effort", "[name]", "how much the model may think: low … max"),
    (
        "export-preview",
        "[JSON request]",
        "preview selected export content and omissions without creating a file",
    ),
    ("attention", "[cursor]", "sessions with live waiting requests; saved observations are marked"),
    ("model", "[name]", "which endpoint from `[models]` the next turn runs on"),
    ("memory", "[query]", "what it remembers, or what matches"),
    ("docs", "[topic]", "documentation kept here, or gather a topic's"),
    ("secrets", "", "what the agent can use by name, never the values"),
    ("search", "<query>", "find it in everything said, read and run"),
    ("diff", "", "what this session has changed on disk"),
    ("btw", "<question>", "ask about this conversation without joining it"),
    ("continue", "", "carry on a turn that stopped at a limit, with a fresh one"),
    ("mcp", "[reconnect <name>]", "tool server status or reconnect using current config"),
    ("jobs", "[id]", "commands left running, or what one has printed"),
    ("undo", "", "rewind past the last exchange, files included"),
    ("rewind", "<seq>", "rewind to a specific point in the transcript"),
    ("new", "[title]", "start a fresh session"),
    ("help", "", "this list"),
    ("quit", "", "leave"),
];

/// The ones that could follow what has been typed so far, for completion and
/// for showing while it is typed.
pub fn commands_matching(typed: &str) -> Vec<&'static (&'static str, &'static str, &'static str)> {
    let typed = typed.trim_start_matches('/');
    // Up to the first space: past that the word being typed is an argument,
    // and offering command names there is offering the wrong thing.
    match typed.split_once(' ') {
        Some((name, _)) => COMMANDS.iter().filter(|(c, ..)| *c == name).collect(),
        None => COMMANDS.iter().filter(|(c, ..)| c.starts_with(typed)).collect(),
    }
}

fn help_text() -> String {
    let mut out = String::new();
    for (name, args, what) in COMMANDS {
        out.push_str(&format!("  /{name} {args:<12} {what}\n"));
    }
    out.push_str("\nCtrl-C stops the turn in flight. Ctrl-D leaves.");
    out
}

#[derive(Default)]
struct BranchSwitchOffer {
    pair: Option<(u128, u128)>,
}

impl BranchSwitchOffer {
    /// The first choice offers a review; repeating the same choice continues.
    fn offer(&mut self, source: Option<u128>, target: u128) -> bool {
        let Some(source) = source.filter(|source| *source != target) else {
            self.pair = None;
            return false;
        };
        let pair = (source, target);
        if self.pair == Some(pair) {
            self.pair = None;
            false
        } else {
            self.pair = Some(pair);
            true
        }
    }

    fn retain_for(&mut self, command: &str) {
        if !matches!(
            command,
            "tree" | "session" | "summary-draft" | "summary-suggest" | "summary" | "summary-at"
        ) {
            self.pair = None;
        }
    }
}

fn describe_branch_switch(source: u128, target: u128) -> String {
    let source = rook_store::format_session_id(source);
    let target = rook_store::format_session_id(target);
    format!(
        "Carry a reviewed summary of {source} into {target}?\n\
         /summary-draft {target} loads recorded excerpts; /summary-suggest {target} asks the model.\n\
         Review and save with /summary {target} <text>, or skip it.\n\
         Repeat /session {target} to continue; workspace files stay as they are."
    )
}

pub fn run(workspace: Option<std::path::PathBuf>, resume: Option<String>, yes: bool) -> Result<()> {
    let runtime = tokio::runtime::Builder::new_multi_thread().enable_all().build()?;
    let asked_for_a_workspace = workspace.is_some();
    // The store takes one writer, and where `rookd` holds it the daemon is the
    // same engine: its chat socket is this conversation from the other side.
    // Both of these outside the runtime, because `Rook::open` is synchronous
    // and `Daemon::running` blocks — blocking a thread that is driving the
    // runtime it blocks on is a panic rather than a wait.
    let opened = Rook::open(workspace.clone());
    if let Err(locked) = &opened
        && crate::source::is_locked(locked)
        && let Some(daemon) = crate::source::Daemon::running()
    {
        let here = crate::source::asked_about(workspace);
        return runtime.block_on(through_the_daemon(&daemon, &here, resume, yes));
    }
    let rook = opened?;
    let provider = rook_core::models::configured(&rook.config)
        .with_context(|| format!("configuring model {:?}", rook.config.agent.model))?;

    let mut session = match resume {
        Some(id) => rook.session_named(&id)?,
        None => rook.start_session("")?,
    };
    // `-C` is the user deciding; without it, the session decides.
    let elsewhere = if asked_for_a_workspace { None } else { rook.following(session)? };
    let rook = match elsewhere {
        Some(theirs) => {
            println!("continuing in {}, where this session belongs", theirs.workspace.display());
            theirs
        }
        None => rook,
    };

    let mcp = runtime.block_on(rook.connect_mcp());
    for (name, error) in &mcp.failures() {
        eprintln!("mcp {name}: {error}");
    }

    println!(
        "rook {} · {} · {}",
        rook_core::AGENT_VERSION,
        rook.config.agent.model,
        rook.workspace.display()
    );
    let skills = rook.catalog().iter().filter(|c| c.applicable).count();
    println!(
        "{skills} skill(s), {} tool server(s) offering {} tool(s), session {}",
        mcp.servers().len(),
        mcp.tool_count(),
        rook_store::format_session_id(session)
    );
    println!("/help for commands\n");

    // One policy for the whole session, so "always this run" means the session
    // and not the single turn it was granted in.
    let shared = Session {
        output: Default::default(),
        mcp: std::sync::Arc::new(mcp),
        policy: rook_core::agent::policy_for(&rook.config),
        // Likewise the language servers: a pool dropped per turn restarts
        // rust-analyzer, and it indexes the workspace every time it starts.
        servers: rook_core::agent::servers_for(&rook.config, &rook.workspace),
        jobs: rook_core::agent::jobs_for(&rook.config),
        interjections: Default::default(),
        effort: std::cell::Cell::new(rook.config.agent.effort()),
        model: std::cell::RefCell::new(None),
        yes,
    };

    // Where nobody has chosen a model, `[agent] model` is a guess at a local
    // Ollama rather than a decision, and the first turn fails against a machine
    // that was never there. Said here, once, because which of somebody's own
    // machines to work on is theirs to pick.
    if let Some(named) = rook_core::models::unchosen(&rook.config, &rook_core::paths::config_file()) {
        println!("no model is chosen. `/model <name>` picks one: {}", named.join(", "));
    }

    let mut editor = editor()?;
    let history = rook_core::paths::home().join("history");
    let _ = editor.load_history(&history);
    let mut branch_offer = BranchSwitchOffer::default();

    loop {
        match editor.readline("› ") {
            Ok(line) if line.trim().is_empty() => continue,
            Ok(line) => {
                if let Some(question) = side_question(&line) {
                    if question.is_empty() {
                        println!("Usage: /btw <question>");
                    } else {
                        let named = shared.model.borrow().clone();
                        let provider = rook_core::models::chosen(&rook.config, named.as_deref())?;
                        runtime.block_on(aside(&rook, provider, session, question));
                    }
                    continue;
                }
                let _ = editor.add_history_entry(line.as_str());
                // A prompt rather than a command: it starts a turn in the
                // session already open, with a fresh allowance.
                let line = match rook_core::agent::carrying_on(&line) {
                    true => rook_core::agent::CARRY_ON.to_string(),
                    false => line.trim().to_string(),
                };
                if let Some(command) = line.strip_prefix('/') {
                    let (name, rest) = command.split_once(' ').unwrap_or((command, ""));
                    if matches!(name, "retry" | "discard") {
                        println!("No daemon prompt is saved in local mode.");
                        continue;
                    }
                    if name == "session" && !rest.trim().is_empty() {
                        match rook.session_named(rest.trim()) {
                            Ok(target) if branch_offer.offer(Some(session), target) => {
                                println!("{}", describe_branch_switch(session, target));
                                continue;
                            }
                            Err(error) => {
                                println!("{error}");
                                continue;
                            }
                            Ok(_) => {}
                        }
                    } else {
                        branch_offer.retain_for(name);
                    }
                    if let Some(result) =
                        crate::turn_options::configure(command, &mut shared.output.borrow_mut())
                    {
                        match result {
                            Ok(said) => print!("{said}"),
                            Err(e) => println!("{e}"),
                        }
                        continue;
                    }
                    match runtime.block_on(dispatch(&rook, &mut session, &shared, command)) {
                        Ok(said) => {
                            print!("{}", said.text);
                            if said.quit {
                                break;
                            }
                        }
                        Err(e) => println!("{e}"),
                    }
                    continue;
                }
                branch_offer.pair = None;
                let named = shared.model.borrow().clone();
                let provider = rook.provider_for_turn(session, named.as_deref())?;
                runtime.block_on(turn(&rook, provider, session, &shared, &line));
            }
            // Ctrl-C at the prompt clears the line rather than leaving; the
            // reflex from every other REPL is to press it to abandon input.
            Err(ReadlineError::Interrupted) => {
                branch_offer.pair = None;
                continue;
            }
            Err(ReadlineError::Eof) => break,
            Err(e) => return Err(e.into()),
        }
    }

    let _ = editor.save_history(&history);
    runtime.block_on(shared.mcp.shutdown());
    runtime.block_on(shared.servers.shutdown());
    drop(provider);
    println!("session {}", rook_store::format_session_id(session));
    Ok(())
}

/// The REPL, with the daemon running the turns.
///
/// One socket for the whole session rather than one per line: the daemon keeps
/// what a connection has set — the stance, the effort, the endpoint — and a
/// connection per prompt would forget all three between one line and the next.
///
/// Commands with routed reads and writes work here too. The remaining local
/// commands explain why they need a direct store, while turn settings stay on
/// this connection and carry into the selected session.
struct DaemonLink {
    base: String,
    to: tokio::sync::mpsc::UnboundedSender<rook_proto::ClientMessage>,
    events: rook_core::delivery::Receiver,
    socket: tokio::task::JoinHandle<Result<()>>,
    view_bytes: usize,
}

impl DaemonLink {
    fn open(base: &str, workspace: &std::path::Path) -> Result<Self> {
        let (to, mut outgoing) = tokio::sync::mpsc::unbounded_channel();
        let (incoming, events) = crate::remote::channel(workspace)?;
        let view_bytes = incoming.byte_limit();
        let (base, here) = (base.to_owned(), workspace.to_path_buf());
        let socket_base = base.clone();
        let socket =
            tokio::spawn(
                async move { crate::remote::hold(&socket_base, &here, &mut outgoing, incoming).await },
            );
        Ok(Self { base, to, events, socket, view_bytes })
    }

    fn closed(&self) -> bool {
        self.to.is_closed() || self.socket.is_finished()
    }

    async fn reconnect(
        &mut self,
        workspace: &std::path::Path,
        settings: &std::collections::BTreeMap<String, String>,
    ) -> Result<()> {
        // A restarted daemon can bind a new port. Resolve its live address off
        // the async executor before sending the retained frame.
        let base = tokio::task::spawn_blocking(|| crate::source::Daemon::running().map(|d| d.base))
            .await?
            .ok_or_else(|| anyhow::anyhow!("no running rookd found"))?;
        let fresh = Self::open(&base, workspace)?;
        for (name, value) in settings {
            fresh.to.send(rook_proto::ClientMessage::Setting { name: name.clone(), value: value.clone() })?;
        }
        self.socket.abort();
        *self = fresh;
        eprintln!("reconnected to rookd at {base}");
        Ok(())
    }

    async fn watch(
        &mut self,
        watching: &mut crate::remote::Watching,
        retry: &mut crate::remote::PromptRetry,
        session: &mut Option<String>,
    ) -> bool {
        use rook_proto::ChatEvent;
        let mut private = crate::private_input::RemoteRequests::new(&self.base, true);
        while let Some(frame) = self.events.recv().await {
            let Ok(event) = serde_json::from_str::<ChatEvent>(&frame.text) else { continue };
            if private.observe(&event) {
                continue;
            }
            if let ChatEvent::Started { session: started } = &event
                && retry.started(started)
            {
                *session = Some(started.clone());
            }
            if let ChatEvent::Turn { prompt_id: Some(id), .. } = &event {
                retry.admitted(id, session.as_deref());
            }
            if let ChatEvent::Agent { admission: Some(admission), .. } = &event
                && retry.saved(admission)
            {
                *session = Some(admission.session.clone());
            }
            if let Some(over) = watching.saw(event, &self.to) {
                crate::notify::attention();
                match over.done {
                    ChatEvent::Done { steps, input_tokens, output_tokens, compactions, stopped, .. } => {
                        if !over.session.is_empty() {
                            *session = Some(over.session.clone());
                        }
                        if stopped == "already_admitted" {
                            retry.acknowledged();
                            return false;
                        }
                        retry.completed(Some(&over.session));
                        println!();
                        eprintln!(
                            "[session {} · {steps} steps · {input_tokens} in / {output_tokens} out tokens · {} tool calls{}]",
                            over.session,
                            over.tools,
                            match compactions {
                                0 => String::new(),
                                n => format!(" · {n} compactions"),
                            }
                        );
                    }
                    ChatEvent::Cancelled => retry.completed(Some(&over.session)),
                    ChatEvent::Failed { message } => {
                        eprintln!("{message}");
                        retry.disconnected();
                    }
                    _ => {}
                }
                if retry.pending() {
                    eprintln!(
                        "Prompt saved; /retry resends its original ID and options, /discard clears it."
                    );
                }
                return false;
            }
        }
        retry.disconnected();
        eprintln!("Daemon connection closed. Saved prompt can be resent with /retry.");
        true
    }
}

async fn through_the_daemon(
    daemon: &crate::source::Daemon,
    workspace: &std::path::Path,
    resume: Option<String>,
    yes: bool,
) -> Result<()> {
    use rook_proto::ClientMessage;

    eprintln!("using the running rookd at {}", daemon.base);
    let mut link = DaemonLink::open(&daemon.base, workspace)?;

    let mut editor = editor()?;
    let history = rook_core::paths::home().join("history");
    let _ = editor.load_history(&history);
    let mut watching = crate::remote::Watching::new(yes, false, link.view_bytes);
    let mut retry = crate::remote::PromptRetry::default();
    let mut disconnected = false;
    let mut settings = std::collections::BTreeMap::<String, String>::new();
    let mut prompt_settings = std::collections::BTreeMap::<String, String>::new();
    let mut session = match resume {
        Some(spec) => {
            let here = workspace.to_path_buf();
            let id = tokio::task::spawn_blocking(move || {
                crate::source::Source::open(Some(here.clone()))?.session_named(&spec, &here)
            })
            .await??;
            Some(rook_store::format_session_id(id))
        }
        None => None,
    };
    let mut output = rook_proto::TurnOptions::default();
    let mut summary_boundary: Option<(u128, u128, u64)> = None;
    let mut branch_offer = BranchSwitchOffer::default();

    loop {
        // Blocking on stdin inside an async function, which is what a REPL is:
        // nothing else here is waiting on anything, and the socket's own task
        // is the thing that has to keep running.
        let line = match editor.readline("› ") {
            Ok(line) if line.trim().is_empty() => continue,
            Ok(line) => line,
            Err(ReadlineError::Interrupted) => {
                branch_offer.pair = None;
                continue;
            }
            Err(ReadlineError::Eof) => break,
            Err(e) => return Err(e.into()),
        };
        if side_question(&line).is_some() {
            println!("Use /btw in the terminal UI for a conversation served by rookd.");
            continue;
        }
        let _ = editor.add_history_entry(line.as_str());
        let line = match rook_core::agent::carrying_on(&line) {
            true => rook_core::agent::CARRY_ON.to_string(),
            false => line.trim().to_string(),
        };
        if line == "/retry" {
            let Some(frame) = retry.retry() else {
                eprintln!("No saved prompt to retry.");
                continue;
            };
            if let Err(error) = link.reconnect(workspace, &prompt_settings).await {
                retry.disconnected();
                eprintln!("Cannot reconnect: {error}. Prompt remains saved for /retry.");
                continue;
            }
            watching = crate::remote::Watching::new(yes, false, link.view_bytes);
            if link.to.send(frame).is_err() {
                retry.disconnected();
                disconnected = true;
                eprintln!("Daemon connection closed. Prompt remains saved for /retry.");
                continue;
            }
            disconnected = link.watch(&mut watching, &mut retry, &mut session).await;
            continue;
        }
        if line == "/discard" {
            retry.discard();
            prompt_settings.clear();
            println!("Saved prompt discarded; it may already have reached the daemon.");
            continue;
        }
        if let Some(command) = line.strip_prefix('/')
            && !line.starts_with("/goal ")
        {
            if let Some(result) = crate::turn_options::configure(command, &mut output) {
                match result {
                    Ok(said) => print!("{said}"),
                    Err(e) => println!("{e}"),
                }
                continue;
            }
            let (name, rest) = command.split_once(' ').unwrap_or((command, ""));
            if retry.pending() && matches!(name, "session" | "model" | "stance" | "mode" | "effort") {
                eprintln!(
                    "Resolve the saved prompt with /retry or /discard before changing its session or settings."
                );
                continue;
            }
            branch_offer.retain_for(name);
            match name {
                "quit" | "exit" => break,
                "session" => {
                    if rest.trim().is_empty() {
                        println!("{}", session.as_deref().unwrap_or("no session open"));
                        continue;
                    }
                    let here = workspace.to_path_buf();
                    let spec = rest.trim().to_string();
                    let target = tokio::task::spawn_blocking(move || {
                        crate::source::Source::open(Some(here.clone()))?.session_named(&spec, &here)
                    })
                    .await?;
                    match target {
                        Ok(target) => {
                            let source = session.as_deref().and_then(rook_store::parse_session_id);
                            if branch_offer.offer(source, target) {
                                println!("{}", describe_branch_switch(source.unwrap_or(target), target));
                            } else {
                                let id = rook_store::format_session_id(target);
                                session = Some(id.clone());
                                summary_boundary = None;
                                if disconnected || link.closed() {
                                    link.reconnect(workspace, &settings).await?;
                                    watching = crate::remote::Watching::new(yes, false, link.view_bytes);
                                    disconnected = false;
                                }
                                link.to.send(ClientMessage::Attach { session: id.clone() })?;
                                println!("continuing {id}; workspace files stay as they are");
                            }
                        }
                        Err(error) => eprintln!("{error}"),
                    }
                }
                "summary-suggest" => {
                    let Some(from) = session.as_deref().and_then(rook_store::parse_session_id) else {
                        eprintln!("open a source conversation first");
                        continue;
                    };
                    let Some(target) = rook_store::parse_session_id(rest.trim()) else {
                        eprintln!("use /summary-suggest TARGET_SESSION");
                        continue;
                    };
                    let here = workspace.to_path_buf();
                    let result = tokio::task::spawn_blocking(move || {
                        crate::source::Source::open(Some(here))?.branch_summary_suggest(from, target)
                    })
                    .await?;
                    match result {
                        Ok(draft) => {
                            summary_boundary = Some((from, target, draft.source_through));
                            print!(
                                "{}\nReview, then /summary {} <reviewed text>; source boundary #{} is pinned.\n",
                                draft.text,
                                rook_store::format_session_id(target),
                                draft.source_through
                            );
                        }
                        Err(error) => eprintln!("{error}"),
                    }
                }
                "summary-draft" => {
                    let Some(from) = session.as_deref().and_then(rook_store::parse_session_id) else {
                        eprintln!("open a source conversation first");
                        continue;
                    };
                    let Some(target) = rook_store::parse_session_id(rest.trim()) else {
                        eprintln!("use /summary-draft TARGET_SESSION");
                        continue;
                    };
                    let here = workspace.to_path_buf();
                    let result = tokio::task::spawn_blocking(move || {
                        crate::source::Source::open(Some(here))?.branch_summary_draft(from, target)
                    })
                    .await?;
                    match result {
                        Ok(draft) => {
                            summary_boundary = Some((from, target, draft.source_through));
                            print!(
                                "{}\nReview, then /summary {} <reviewed text>; source boundary #{} is pinned.\n",
                                draft.text,
                                rook_store::format_session_id(target),
                                draft.source_through
                            );
                        }
                        Err(error) => eprintln!("{error}"),
                    }
                }
                "summary" | "summary-at" => {
                    let Some(from) = session.as_deref().and_then(rook_store::parse_session_id) else {
                        eprintln!("open a source conversation first");
                        continue;
                    };
                    let Some((target, remaining)) = rest.trim().split_once(' ') else {
                        eprintln!("use /{name} TARGET_SESSION [SOURCE_EVENT] reviewed text");
                        continue;
                    };
                    let Some(target) = rook_store::parse_session_id(target) else {
                        eprintln!("invalid target session ID");
                        continue;
                    };
                    let (through, text) = if name == "summary-at" {
                        let Some((seq, text)) = remaining.split_once(' ') else {
                            eprintln!("use /summary-at TARGET_SESSION SOURCE_EVENT reviewed text");
                            continue;
                        };
                        let Ok(seq) = seq.parse::<u64>() else {
                            eprintln!("invalid source event number");
                            continue;
                        };
                        (Some(seq), text)
                    } else {
                        (
                            summary_boundary.and_then(|(source, to, through)| {
                                (source == from && to == target).then_some(through)
                            }),
                            remaining,
                        )
                    };
                    let text = text.to_string();
                    let here = workspace.to_path_buf();
                    let result = tokio::task::spawn_blocking(move || {
                        crate::source::Source::open(Some(here))?
                            .transfer_branch_summary_at(from, target, through, &text)
                    })
                    .await?;
                    let saved = result.is_ok();
                    match result {
                        Ok(event) => println!(
                            "saved attributed summary at event #{event} in {}",
                            rook_store::format_session_id(target)
                        ),
                        Err(error) => eprintln!("{error}"),
                    }
                    if saved {
                        summary_boundary = None;
                    }
                }
                "mcp-apps" => {
                    let Some(owner) = session.as_deref().and_then(rook_store::parse_session_id) else {
                        eprintln!("open a conversation first");
                        continue;
                    };
                    let text = rest.to_owned();
                    let workspace = workspace.to_path_buf();
                    match tokio::task::spawn_blocking(move || {
                        crate::source::Source::open(Some(workspace))?.mcp_apps_command(owner, &text)
                    })
                    .await
                    {
                        Ok(Ok(reply)) => println!("{reply}"),
                        Ok(Err(error)) => eprintln!("{error}"),
                        Err(error) => eprintln!("MCP Apps operation failed: {error}"),
                    }
                }
                "presets" | "preset" => {
                    let text = if name == "preset" {
                        serde_json::json!({"action":"get","name":rest.trim()}).to_string()
                    } else {
                        rest.into()
                    };
                    let workspace = workspace.to_path_buf();
                    match tokio::task::spawn_blocking(move || {
                        crate::source::Source::open(Some(workspace))?.presets_command(&text)
                    })
                    .await
                    {
                        Ok(Ok(reply)) => println!("{reply}"),
                        Ok(Err(e)) => eprintln!("{e}"),
                        Err(e) => eprintln!("preset operation failed: {e}"),
                    }
                }
                "telegram" => {
                    let text = rest.to_owned();
                    let workspace = workspace.to_path_buf();
                    let result = tokio::task::spawn_blocking(move || -> Result<String> {
                        crate::source::Source::open(Some(workspace))?.telegram_command(&text)
                    })
                    .await;
                    match result {
                        Ok(Ok(text)) => println!("{text}"),
                        Ok(Err(e)) => eprintln!("{e}"),
                        Err(e) => eprintln!("Telegram inspection failed: {e}"),
                    }
                }
                "events" => {
                    let text = rest.to_owned();
                    let workspace = workspace.to_path_buf();
                    let result = tokio::task::spawn_blocking(move || -> Result<String> {
                        crate::source::Source::open(Some(workspace))?.events_command(&text)
                    })
                    .await;
                    match result {
                        Ok(Ok(text)) => println!("{text}"),
                        Ok(Err(e)) => eprintln!("{e}"),
                        Err(e) => eprintln!("event inspection failed: {e}"),
                    }
                }
                "recall" => {
                    let text = rest.to_owned();
                    let workspace = workspace.to_path_buf();
                    let result = tokio::task::spawn_blocking(move || -> Result<String> {
                        let source = crate::source::Source::open(Some(workspace))?;
                        let request = rook_core::session_recall::arguments(&text)?;
                        Ok(rook_core::session_recall::describe(&source.session_recall(&request)?))
                    })
                    .await;
                    match result {
                        Ok(Ok(text)) => println!("{text}"),
                        Ok(Err(error)) => eprintln!("{error}"),
                        Err(error) => eprintln!("recall failed: {error}"),
                    }
                }
                "review" | "shell-undo" | "experiment" | "learning" | "environment" | "recipes" => {
                    let recipes = name == "recipes";
                    let environment = name == "environment";
                    let learning = name == "learning";
                    let experiment = name == "experiment";
                    let shell_undo = name == "shell-undo";
                    let text = rest.to_owned();
                    let workspace = workspace.to_path_buf();
                    let owner = session.clone();
                    let result = tokio::task::spawn_blocking(move || -> Result<String> {
                        let source = crate::source::Source::open(Some(workspace))?;
                        let owner =
                            owner.as_deref().and_then(rook_store::parse_session_id).ok_or_else(|| {
                                anyhow::anyhow!("start or resume a session before this operation")
                            })?;
                        if recipes {
                            source.recipes_command(owner, &text)
                        } else if environment {
                            source.environment_command(owner, &text)
                        } else if learning {
                            source.learning_command(owner, &text)
                        } else if experiment {
                            source.experiment_command(owner, &text)
                        } else if shell_undo {
                            source.shell_undo_command(owner, &text)
                        } else {
                            source.review_command(owner, &text)
                        }
                    })
                    .await;
                    match result {
                        Ok(Ok(text)) => println!("{text}"),
                        Ok(Err(error)) => eprintln!("{error}"),
                        Err(error) => eprintln!("session operation failed: {error}"),
                    }
                }
                "followup" => {
                    if let Some(session) = session.as_deref().and_then(rook_store::parse_session_id) {
                        let text = rest.to_string();
                        let workspace = workspace.to_path_buf();
                        let result = tokio::task::spawn_blocking(move || -> Result<String> {
                            let source = crate::source::Source::open(Some(workspace))?;
                            let command = crate::args::QueueCmd::Submit {
                                id: None,
                                target: None,
                                text: vec![text],
                                follow_up: true,
                            };
                            crate::commands::queue::describe(&crate::commands::queue::execute(
                                &source,
                                session,
                                Some(&command),
                            )?)
                        })
                        .await?;
                        match result {
                            Ok(text) => println!("{text}"),
                            Err(error) => eprintln!("{error}"),
                        }
                    } else {
                        eprintln!("start or resume a session first");
                    }
                }
                "background" => {
                    if let Some(id) = session.as_deref().and_then(rook_store::parse_session_id) {
                        let args = rest.to_owned();
                        let result = tokio::task::spawn_blocking(move || {
                            crate::source::Source::open(None)?.background_command(id, &args, None)
                        })
                        .await?;
                        match result {
                            Ok(text) => println!("{text}"),
                            Err(error) => eprintln!("{error}"),
                        }
                    } else {
                        eprintln!("start or resume a session first");
                    }
                }
                "queue" | "turns" | "tree" => {
                    let selected = if name == "tree" && !rest.trim().is_empty() {
                        match rook_store::parse_session_id(rest.trim()) {
                            Some(id) => Some(rook_store::format_session_id(id)),
                            None => {
                                eprintln!("use /tree [session-id]");
                                continue;
                            }
                        }
                    } else {
                        session.clone()
                    };
                    if let Some(session) = selected.as_deref() {
                        let cursor = if name == "turns" && !rest.trim().is_empty() {
                            match rest.trim().parse::<u64>() {
                                Ok(before) => format!("?before={before}"),
                                Err(_) => {
                                    eprintln!("use /turns [event-number]");
                                    continue;
                                }
                            }
                        } else {
                            String::new()
                        };
                        let client = reqwest::Client::builder()
                            .no_proxy()
                            .timeout(std::time::Duration::from_secs(30))
                            .build()?;
                        let mut response = client
                            .get(format!("{}/api/sessions/{session}/{name}{cursor}", link.base))
                            .send()
                            .await?
                            .error_for_status()?;
                        let mut bytes = Vec::new();
                        while let Some(chunk) = response.chunk().await? {
                            anyhow::ensure!(
                                chunk.len() <= (2 * 1024 * 1024usize).saturating_sub(bytes.len()),
                                "session response exceeds 2 MiB"
                            );
                            bytes.extend_from_slice(&chunk);
                        }
                        if name == "tree" {
                            println!("{}", rook_core::branches::describe(&serde_json::from_slice(&bytes)?));
                        } else if name == "turns" {
                            println!(
                                "{}",
                                crate::commands::sessions::describe_turns(&serde_json::from_slice(&bytes)?)
                            );
                        } else {
                            println!(
                                "{}",
                                crate::commands::queue::describe(&serde_json::from_slice(&bytes)?)?
                            );
                        }
                    } else {
                        eprintln!("start or resume a session first");
                    }
                }
                "diagnostics" => {
                    if let Some(session) = session.as_deref().and_then(rook_store::parse_session_id) {
                        let result: Result<String> = async {
                            let (logs, path) = crate::commands::sessions::diagnostic_arguments(rest)?;
                            let client = reqwest::Client::builder()
                                .no_proxy()
                                .timeout(std::time::Duration::from_secs(30))
                                .build()?;
                            let report: rook_core::diagnostics::Report = client
                                .get(format!(
                                    "{}/api/sessions/{}/diagnostics?logs={logs}",
                                    link.base,
                                    rook_store::format_session_id(session)
                                ))
                                .send()
                                .await?
                                .error_for_status()?
                                .json()
                                .await?;
                            Ok(format!("Diagnostics saved to {}", report.save(&path)?.display()))
                        }
                        .await;
                        match result {
                            Ok(said) => println!("{said}"),
                            Err(error) => eprintln!("{error}"),
                        }
                    } else {
                        eprintln!("start or resume a session first");
                    }
                }
                "attention" => {
                    let here = workspace.to_path_buf();
                    let query = rook_core::attention::Query {
                        after: (!rest.is_empty()).then(|| rest.into()),
                        limit: None,
                    };
                    let result = tokio::task::spawn_blocking(move || -> Result<String> {
                        let source = crate::source::Source::open(Some(here))?;
                        Ok(rook_core::attention::describe(&source.attention(&query)?))
                    })
                    .await?;
                    match result {
                        Ok(text) => println!("{text}"),
                        Err(error) => eprintln!("{error}"),
                    }
                }
                "daemon" => {
                    let here = workspace.to_path_buf();
                    let args = rest.to_owned();
                    let result = tokio::task::spawn_blocking(move || -> Result<String> {
                        let view = crate::source::Source::open(Some(here))?.drain_command(&args)?;
                        Ok(serde_json::to_string_pretty(&view)?)
                    })
                    .await?;
                    match result {
                        Ok(text) => println!("{text}"),
                        Err(error) => eprintln!("{error}"),
                    }
                }
                "results" => {
                    let Some(owner) = session.as_deref().and_then(rook_store::parse_session_id) else {
                        continue;
                    };
                    let here = workspace.to_path_buf();
                    let result = tokio::task::spawn_blocking(move || -> Result<String> {
                        Ok(serde_json::to_string_pretty(
                            &crate::source::Source::open(Some(here))?.delegated_results(owner)?,
                        )?)
                    })
                    .await?;
                    match result {
                        Ok(text) => println!("{text}"),
                        Err(error) => eprintln!("{error}"),
                    }
                }
                "copy" => {
                    let Some(owner) = session.as_deref().and_then(rook_store::parse_session_id) else {
                        continue;
                    };
                    let here = workspace.to_path_buf();
                    let args = rest.to_owned();
                    let result = tokio::task::spawn_blocking(move || -> Result<String> {
                        let summary = crate::clipboard::arguments(&args)?;
                        let answer = crate::source::Source::open(Some(here))?.last_answer(owner, summary)?;
                        Ok(crate::clipboard::copy(&answer))
                    })
                    .await?;
                    match result {
                        Ok(text) => println!("{text}"),
                        Err(error) => eprintln!("{error}"),
                    }
                }
                "export-preview" => {
                    let Some(owner) = session.as_deref().and_then(rook_store::parse_session_id) else {
                        continue;
                    };
                    let here = workspace.to_path_buf();
                    let text = rest.to_owned();
                    let result = tokio::task::spawn_blocking(move || -> Result<String> {
                        crate::source::Source::open(Some(here))?.export_preview(owner, &text)
                    })
                    .await?;
                    match result {
                        Ok(text) => println!("{text}"),
                        Err(error) => eprintln!("{error}"),
                    }
                }
                "export-html" => {
                    let Some(id) = session.as_deref().and_then(rook_store::parse_session_id) else {
                        eprintln!("start or resume a session first");
                        continue;
                    };
                    let (from, through, output, profile) =
                        match crate::commands::html_export::slash_arguments(rest) {
                            Ok(arguments) => arguments,
                            Err(error) => {
                                eprintln!("{error}");
                                continue;
                            }
                        };
                    let here = workspace.to_path_buf();
                    let result = tokio::task::spawn_blocking(move || -> Result<String> {
                        let source = crate::source::Source::open(Some(here))?;
                        let report =
                            crate::commands::html_export::save(&source, id, from, through, &output, profile)?;
                        Ok(format!(
                            "Saved {} event(s) to {} ({} shortened bodies).",
                            report.events,
                            output.display(),
                            report.shortened
                        ))
                    })
                    .await?;
                    match result {
                        Ok(said) => println!("{said}"),
                        Err(error) => eprintln!("{error}"),
                    }
                }
                "worktree" => {
                    if let Some(parent) = session.as_deref().and_then(rook_store::parse_session_id) {
                        let (child, token) = crate::commands::sessions::worktree_arguments(rest)?;
                        let client = reqwest::Client::builder()
                            .no_proxy()
                            .timeout(std::time::Duration::from_secs(90))
                            .build()?;
                        let url = format!(
                            "{}/api/sessions/{}/worktrees/{}",
                            link.base,
                            rook_store::format_session_id(parent),
                            rook_store::format_session_id(child)
                        );
                        let request = match token {
                            Some(token) => client.post(&url).json(&serde_json::json!({"review_token":token})),
                            None => client.get(&url),
                        };
                        let mut result = request.send().await?;
                        let status = result.status();
                        let mut bytes = Vec::new();
                        while let Some(chunk) = result.chunk().await? {
                            anyhow::ensure!(
                                chunk.len() <= (256usize * 1024).saturating_sub(bytes.len()),
                                "worktree response exceeds 262144 bytes"
                            );
                            bytes.extend_from_slice(&chunk);
                        }
                        let body: serde_json::Value = serde_json::from_slice(&bytes)?;
                        if status.is_success() {
                            println!("{}", serde_json::to_string_pretty(&body)?);
                        } else {
                            eprintln!("{body}");
                        }
                    } else {
                        eprintln!("start or resume the parent session first");
                    }
                }
                "recovery" => {
                    if let Some(session) = session.as_deref().and_then(rook_store::parse_session_id) {
                        let client = reqwest::Client::builder()
                            .no_proxy()
                            .timeout(std::time::Duration::from_secs(30))
                            .build()?;
                        let url = format!(
                            "{}/api/sessions/{}/recovery",
                            link.base,
                            rook_store::format_session_id(session)
                        );
                        let result: Result<String> = async {
                            if !rest.trim().is_empty() {
                                let (operation, note) = rest.trim().split_once(' ').ok_or_else(|| {
                                    anyhow::anyhow!("use /recovery <operation-id> <inspection note>")
                                })?;
                                client
                                    .post(&url)
                                    .json(&serde_json::json!({"operation":operation,"note":note}))
                                    .send()
                                    .await?
                                    .error_for_status()?;
                            }
                            let receipts: serde_json::Value =
                                client.get(&url).send().await?.error_for_status()?.json().await?;
                            Ok(serde_json::to_string_pretty(&receipts)?)
                        }
                        .await;
                        match result {
                            Ok(said) => println!("{said}"),
                            Err(error) => eprintln!("{error}"),
                        }
                    } else {
                        eprintln!("start or resume a session first");
                    }
                }
                // The three the engine keeps per connection. Sent rather than
                // set here: the turn runs there, and a setting kept on this
                // side would be one the turn never reads.
                "model" if session.is_some() => {
                    let Some(owner) = session.as_deref().and_then(rook_store::parse_session_id) else {
                        continue;
                    };
                    let here = workspace.to_path_buf();
                    let selection = rest.trim().to_owned();
                    let result = tokio::task::spawn_blocking(move || -> Result<String> {
                        let source = crate::source::Source::open(Some(here))?;
                        let view = source.model_selection(owner)?;
                        if selection.is_empty() {
                            return Ok(serde_json::to_string_pretty(&view)?);
                        }
                        let (model, effort) = crate::commands::sessions::selection_arguments(&selection)?;
                        let receipt = source.select_model(
                            owner,
                            &rook_core::model_selection::Request {
                                effort,
                                id: rook_store::format_session_id(rook_store::new_session_id()),
                                expected_revision: view.revision,
                                model,
                            },
                        )?;
                        Ok(serde_json::to_string_pretty(&receipt)?)
                    })
                    .await?;
                    match result {
                        Ok(text) => println!("{text}"),
                        Err(error) => eprintln!("{error}"),
                    }
                }
                "model" | "stance" | "mode" | "effort" if !rest.trim().is_empty() => {
                    let name = match name {
                        "stance" => "mode",
                        other => other,
                    };
                    let value = rest.trim();
                    if value.len() > 256 {
                        eprintln!("Setting value exceeds 256 bytes.");
                        continue;
                    }
                    settings.insert(name.into(), value.into());
                    if disconnected || link.closed() {
                        if let Err(error) = link.reconnect(workspace, &settings).await {
                            eprintln!("Cannot reconnect: {error}");
                            disconnected = true;
                            continue;
                        }
                        watching = crate::remote::Watching::new(yes, false, link.view_bytes);
                        disconnected = false;
                    } else {
                        let _ =
                            link.to.send(ClientMessage::Setting { name: name.into(), value: value.into() });
                    }
                }
                other => println!(
                    "`/{other}` reads this process's store, and the daemon at {} is holding it. \
                     `/model`, `/stance` and `/effort` work here; the rest work in `rook tui` or \
                     with the daemon stopped.",
                    link.base
                ),
            }
            continue;
        }
        branch_offer.pair = None;
        if retry.pending() {
            eprintln!("Resolve the saved prompt with /retry or /discard before sending another.");
            continue;
        }
        if line.len() > rook_core::attachments::MAX_FRAME_BYTES || !crate::remote::within_frame(&output) {
            eprintln!("Prompt or options exceed the 16 MiB socket frame limit.");
            continue;
        }
        let opening = ClientMessage::Prompt {
            session: session.clone(),
            text: line,
            id: Some(rook_store::format_session_id(rook_store::new_session_id())),
            target: None,
            options: crate::turn_options::for_turn(&mut output),
        };
        if let Err(error) = retry.remember(&opening) {
            if let ClientMessage::Prompt { options, .. } = opening {
                output.attachments = options.attachments;
            }
            eprintln!("{error}");
            continue;
        }
        prompt_settings = settings.clone();
        if disconnected || link.closed() {
            if let Err(error) = link.reconnect(workspace, &prompt_settings).await {
                retry.disconnected();
                eprintln!("Cannot reconnect: {error}. Prompt remains saved for /retry.");
                continue;
            }
            watching = crate::remote::Watching::new(yes, false, link.view_bytes);
        }
        if link.to.send(opening).is_err() {
            retry.disconnected();
            disconnected = true;
            eprintln!("Daemon connection closed. Prompt remains saved for /retry.");
            continue;
        }
        disconnected = link.watch(&mut watching, &mut retry, &mut session).await;
    }

    let _ = editor.save_history(&history);
    drop(link.to);
    let _ = link.socket.await;
    Ok(())
}

async fn aside(rook: &Rook, provider: Box<dyn rook_llm::Provider>, session: u128, question: &str) {
    let agent = AgentLoop::new(rook, provider.into(), session);
    let mut out = std::io::stdout();
    print!("\x1b[2m");
    let _ = out.flush();
    let result = agent
        .aside(question, |delta| {
            if let Delta::Text(text) = delta {
                print!("{text}");
                let _ = out.flush();
            }
        })
        .await;
    println!("\x1b[0m");
    if let Err(e) = result {
        println!("{e}");
    }
}

/// What a session keeps between turns, so a turn does not rebuild it.
pub struct Session {
    pub output: std::cell::RefCell<rook_proto::TurnOptions>,
    pub mcp: std::sync::Arc<rook_core::McpSession>,
    pub policy: std::sync::Arc<rook_tools::policy::Policy>,
    pub servers: std::sync::Arc<rook_core::lsp::Servers>,
    /// What the user says while a turn runs, for the front ends that can take
    /// it. Kept here because a loop is built per turn and this outlives one.
    pub interjections: std::sync::Arc<rook_core::agent::Interjections>,
    /// Commands left running, for the same reason: a registry per turn would
    /// kill them between one turn and the next.
    pub jobs: std::sync::Arc<rook_tools::jobs::Jobs>,
    /// The policy holds the mode; effort has nowhere else to live and is worth
    /// changing per task, so it sits beside it for the whole session.
    pub effort: std::cell::Cell<rook_llm::Effort>,
    /// The endpoint this session runs on, where it is not the configured one.
    ///
    /// Beside the effort for the same reason, and taking effect on the next
    /// turn rather than the one in flight: moving a turn between endpoints
    /// part-way throws away the cached prefix of everything it has sent and
    /// hands its next step to a model that did not write the last one.
    pub model: std::cell::RefCell<Option<String>>,
    pub yes: bool,
}

async fn turn(
    rook: &Rook,
    provider: Box<dyn rook_llm::Provider>,
    session: u128,
    shared: &Session,
    prompt: &str,
) {
    let _attention = crate::notify::OnEnd;
    let mut agent = AgentLoop::new(rook, provider.into(), session);
    agent.options = crate::turn_options::for_turn(&mut shared.output.borrow_mut());
    // Even under `--yes`: approving every command is not the same as never
    // wanting to be asked which one to run.
    agent.ask_via(std::sync::Arc::new(crate::approve::Terminal));
    if shared.yes {
        agent.allow_everything_not_denied();
    } else {
        agent.policy = shared.policy.clone();
        agent.approver = std::sync::Arc::new(crate::approve::Terminal);
    }
    rook_core::agent::equip(&mut agent, shared.servers.clone(), &shared.mcp, shared.jobs.clone());
    agent.effort = shared.effort.get();

    let mut out = std::io::stdout();
    let mut calls = crate::fmt::Calls::default();
    // Before the loop borrows the agent, for the phrase a call is named by.
    let here = rook.workspace.clone();
    let mut last_effort = None;
    crate::notify::status(crate::notify::Status::Working);
    let running = agent.run_with(prompt, |progress| match progress {
        Progress::Delta(Delta::Effort(report)) => {
            let report = report.describe();
            if last_effort.as_ref() != Some(&report) {
                let _ = writeln!(out, "\n  {report}");
                let _ = out.flush();
                last_effort = Some(report);
            }
        }
        Progress::Delta(Delta::Text(text)) => {
            print!("{text}");
            calls.said(text);
            let _ = out.flush();
        }
        Progress::Delta(Delta::ToolCall(call)) => {
            let said = rook_core::calls::doing(&call.name, Some(&call.arguments), &here);
            print!("{}", calls.started(&call.name, &said));
            let _ = out.flush();
        }
        Progress::Delegated { task, done, total } => {
            let _ = writeln!(out, "\n  [{done}/{total}] {task}");
            let _ = out.flush();
        }
        Progress::Delegating { at, doing } => {
            let _ = writeln!(out, "\n    {}", rook_core::calls::delegating(at, doing));
            let _ = out.flush();
        }
        Progress::ToolDone { name, failed, .. } => {
            print!("{}", calls.finished(name, failed));
            let _ = out.flush();
        }
        // The same line the TUI shows, in the front end that had none.
        Progress::FollowUp { id } => println!("\nStarting follow-up {id}"),
        Progress::Working { said, .. } => {
            print!("{}", calls.working(said));
            let _ = out.flush();
        }
        _ => {}
    });

    // Dropping the future cancels the turn. Whatever the loop already logged
    // stays in the session, so an interrupted turn is still readable afterwards.
    tokio::select! {
        result = running => match result {
            Ok(outcome) => {
                crate::notify::status(if rook_core::agent::finished(&outcome.stopped) { crate::notify::Status::Done } else { crate::notify::Status::Idle });
                if let Some(note) = outcome.memory_note() {
                    println!("\x1b[2m  {}\x1b[0m", note.replace('\n', "\n  "));
                }
                if let Ok(changes) = rook.changes(session, false)
                    && changes.touched() > 0
                {
                    println!("\n\x1b[2m  {} — /diff\x1b[0m", changes.summary());
                }
                for id in &outcome.delegated {
                    println!("\x1b[2m  sub-agent {id}\x1b[0m");
                }
                println!(
                "\n\x1b[2m[{} steps · {} in / {} out{}]\x1b[0m",
                outcome.steps,
                outcome.input_tokens,
                outcome.output_tokens,
                if outcome.compactions > 0 { format!(" · {} compactions", outcome.compactions) } else { String::new() }
                )
            }
            Err(e) => { crate::notify::status(crate::notify::Status::Error); println!("\n{e}"); },
        },
        _ = tokio::signal::ctrl_c() => {
            crate::notify::status(crate::notify::Status::Idle);
            rook.log(session, EventKind::Note, "interrupted", "the user stopped this turn").ok();
            println!("\n\x1b[2m[stopped]\x1b[0m");
        }
    }
}

/// What a slash command produced, and whether it ends the session.
///
/// Text rather than printing, so every front end renders it its own way instead
/// of growing a copy of the command set — which is how the TUI came to have one
/// of the fourteen.
#[derive(Default)]
pub struct Said {
    pub text: String,
    pub quit: bool,
}

/// Expected mapping for this session; the accepted request reports its own result.
fn effort_mapping(rook: &Rook, shared: &Session) -> String {
    match rook_core::models::chosen(&rook.config, shared.model.borrow().as_deref()) {
        Ok(provider) => format!(
            "requested {}; mapping: {}",
            shared.effort.get().as_str(),
            provider.effort_use(shared.effort.get()).describe()
        ),
        Err(_) => format!("requested {}; mapping unavailable", shared.effort.get().as_str()),
    }
}

/// Whether a word at the end of `/docs …` names a version rather than more of
/// the topic. A digit at the front, `v` and a digit, or the word for the
/// current one — anything else is a word of the subject.
fn looks_like_a_version(word: &str) -> bool {
    let word = word.trim();
    word == rook_core::docs::LATEST
        || word.starts_with(|c: char| c.is_ascii_digit())
        || word.strip_prefix('v').is_some_and(|rest| rest.starts_with(|c: char| c.is_ascii_digit()))
}

pub async fn dispatch(rook: &Rook, session: &mut u128, shared: &Session, command: &str) -> Result<Said> {
    let mcp = &shared.mcp;
    let out = &mut String::new();
    // Blocks, so they can stand where a match arm expects an expression.
    macro_rules! put {
        ($($arg:tt)*) => {{ out.push_str(&format!($($arg)*)) }};
    }
    macro_rules! say {
        ($($arg:tt)*) => {{ put!($($arg)*); out.push('\n') }};
    }
    let (name, rest) = command.split_once(' ').unwrap_or((command, ""));
    let rest = rest.trim();

    match name {
        "quit" | "exit" | "q" => return Ok(Said { text: String::new(), quit: true }),
        "help" | "?" => say!("{}", help_text()),
        "daemon" => {
            let daemon = crate::source::Daemon::running()
                .ok_or_else(|| anyhow::anyhow!("daemon is not running; use rook daemon start"))?;
            say!(
                "{}",
                serde_json::to_string_pretty(&crate::source::Source::Daemon(daemon).drain_command(rest)?)?
            );
        }
        "results" => {
            say!("{}", serde_json::to_string_pretty(&rook.delegated_results(*session)?)?);
        }
        "copy" => {
            let summary = crate::clipboard::arguments(rest)?;
            say!("{}", crate::clipboard::copy(&rook.last_answer(*session, summary)?));
        }
        "export-preview" => {
            let request = rook_core::conversation_export::arguments(rest)?;
            say!("{}", rook.conversation_export(*session, &request)?.preview_json()?);
        }
        "attention" => {
            let query =
                rook_core::attention::Query { after: (!rest.is_empty()).then(|| rest.into()), limit: None };
            say!("{}", rook_core::attention::describe(&rook.attention_page(&query, false, |_| None)?));
        }
        "followup" => {
            let page = rook_core::message_queue::view::page(rook, *session, &Default::default())?;
            let target =
                page.follow_up_target.ok_or_else(|| anyhow::anyhow!("start a turn or goal first"))?;
            let entry = rook_core::message_queue::view::change(
                rook,
                *session,
                rook_proto::queue::Change::FollowUp {
                    target,
                    id: rook_store::format_session_id(rook_store::new_session_id()),
                    text: rest.into(),
                },
            )?;
            say!("{}", crate::commands::queue::describe(&serde_json::to_value(entry)?)?);
        }
        "background" => {
            let (id, after) = crate::commands::sessions::background_arguments(*session, rest)?;
            say!(
                "{}",
                rook_core::background::describe(&rook_core::background::page(
                    rook,
                    id,
                    &rook_core::branches::Query { after },
                    Some(&shared.jobs)
                )?)
            );
        }
        "tree" => {
            let id = if rest.trim().is_empty() {
                *session
            } else {
                rook_store::parse_session_id(rest.trim())
                    .ok_or_else(|| anyhow::anyhow!("use /tree [session-id]"))?
            };
            say!(
                "{}",
                rook_core::branches::describe(&rook_core::branches::page(rook, id, &Default::default())?)
            );
        }
        "summary-draft" | "summary-suggest" => {
            let target = rook_store::parse_session_id(rest)
                .ok_or_else(|| anyhow::anyhow!("use /{name} TARGET_SESSION"))?;
            let draft = if name == "summary-suggest" {
                rook_core::branches::prepare_summary_suggestion(rook, *session, target)?.generate().await?
            } else {
                rook_core::branches::draft_summary(rook, *session, target)?
            };
            say!("{}", draft.text);
            say!(
                "Review before saving. Source ends at #{}; /summary-at {} {} <reviewed text> pins this boundary.",
                draft.source_through,
                rook_store::format_session_id(target),
                draft.source_through
            );
        }
        "summary" | "summary-at" => {
            let (target, remaining) = rest
                .split_once(' ')
                .ok_or_else(|| anyhow::anyhow!("use /{name} TARGET_SESSION [SOURCE_EVENT] reviewed text"))?;
            let target = rook_store::parse_session_id(target)
                .ok_or_else(|| anyhow::anyhow!("invalid target session ID"))?;
            let (through, text) = if name == "summary-at" {
                let (seq, text) = remaining.split_once(' ').ok_or_else(|| {
                    anyhow::anyhow!("use /summary-at TARGET_SESSION SOURCE_EVENT reviewed text")
                })?;
                (Some(seq.parse::<u64>()?), text)
            } else {
                (None, remaining)
            };
            let event = rook_core::branches::transfer_summary_at(rook, *session, target, through, text)?;
            say!("Saved attributed summary in {} at event #{event}.", rook_store::format_session_id(target));
        }
        "turns" => {
            let before = if rest.trim().is_empty() { None } else { Some(rest.trim().parse::<u64>()?) };
            let page = rook_core::turns::page(rook, *session, &rook_core::turns::Query { before })?;
            say!("{}", crate::commands::sessions::describe_turns(&page));
        }
        "queue" => {
            let page = rook_core::message_queue::view::page(rook, *session, &Default::default())?;
            say!("{}", crate::commands::queue::describe(&serde_json::to_value(page)?)?);
        }
        "task" => {
            say!("Use F4 in `rook tui` to manage scheduled tasks. /goal starts work in the current session.")
        }
        "diagnostics" => {
            let (logs, path) = crate::commands::sessions::diagnostic_arguments(rest)?;
            let report = rook.diagnostics(*session, logs)?;
            say!("Diagnostics saved to {}", report.save(&path)?.display());
        }
        "export-html" => {
            let (from, through, output, profile) = crate::commands::html_export::slash_arguments(rest)?;
            let report = crate::commands::html_export::save(rook, *session, from, through, &output, profile)?;
            say!(
                "Saved {} event(s) to {} ({} shortened bodies).",
                report.events,
                output.display(),
                report.shortened
            );
        }
        "recall" => {
            let request = rook_core::session_recall::arguments(rest)?;
            say!("{}", rook_core::session_recall::describe(&rook.session_recall(&request)?));
        }
        "mcp-apps" => {
            let request = rook_core::mcp_apps::arguments(rest)?;
            if !matches!(request, rook_core::mcp_apps::Request::List) {
                anyhow::bail!("Interactive MCP Apps require the daemon browser frontend");
            }
            let vault = rook_core::Vault::load()?;
            let report = rook.mcp_app_request(*session, mcp, &shared.policy, &vault, request).await?;
            say!("{}", serde_json::to_string_pretty(&report)?);
        }
        "presets" => {
            let report = rook.preset_request(rook_core::presets::arguments(rest)?)?;
            say!("{}", serde_json::to_string_pretty(&report)?);
        }
        "preset" => {
            let report =
                rook.preset_request(rook_core::presets::Request::Get { name: rest.trim().into() })?;
            say!("{}", serde_json::to_string_pretty(&report)?);
        }
        "telegram" => {
            let report = rook.telegram_request(rook_core::telegram::arguments(rest)?)?;
            say!("{}", serde_json::to_string_pretty(&report)?);
        }
        "events" => {
            let report = rook.event_request(rook_core::inbound::arguments(rest)?)?;
            say!("{}", serde_json::to_string_pretty(&report)?);
        }
        "recipes" => {
            let report = rook.composite_request(*session, rook_core::composite_recipes::arguments(rest)?)?;
            say!("{}", serde_json::to_string_pretty(&report)?);
        }
        "environment" => {
            let report =
                rook.environment_request(*session, rook_core::environments::arguments(rest)?).await?;
            say!("{}", serde_json::to_string_pretty(&report)?);
        }
        "learning" => {
            let request = rook_core::learning::arguments(rest)?;
            let report = rook
                .learning_request(*session, request, std::sync::Arc::new(rook_core::Vault::load()?))
                .await?;
            say!("{}", serde_json::to_string_pretty(&report)?);
        }
        "experiment" => {
            let request = rook_core::experiments::arguments(rest)?;
            let report = rook
                .experiment_request(*session, request, std::sync::Arc::new(rook_core::Vault::load()?))
                .await?;
            say!("{}", serde_json::to_string_pretty(&report)?);
        }
        "shell-undo" => {
            let report = rook.shell_undo_request(*session, rook_core::shell_undo::arguments(rest)?)?;
            say!("{}", serde_json::to_string_pretty(&report)?);
        }
        "review" => {
            let vault = rook_core::Vault::load()?;
            let report = rook.review_request(*session, rook_core::review::arguments(rest)?, &vault).await?;
            say!("{}", serde_json::to_string_pretty(&report)?);
        }
        "worktree" => {
            let (child, token) = crate::commands::sessions::worktree_arguments(rest)?;
            let request = rook_core::worktree_recovery::prepare(rook, *session, child)?;
            let report = match token {
                Some(token) => request.restore(&token).await?,
                None => request.inspect().await?,
            };
            say!("{}", serde_json::to_string_pretty(&report)?);
        }
        "recovery" => {
            if !rest.is_empty() {
                let (operation, note) = rest
                    .split_once(' ')
                    .ok_or_else(|| anyhow::anyhow!("use /recovery <operation-id> <inspection note>"))?;
                rook.acknowledge_operation(*session, operation, note)?;
            }
            say!("{}", serde_json::to_string_pretty(&rook.execution(*session)?)?);
        }

        // `mode` is what this was called; a habit is not worth breaking over a
        // rename, and both spell one setting.
        "stance" | "mode" if rest.is_empty() => say!("{}", shared.policy.stance().as_str()),
        "stance" | "mode" => match rook_tools::policy::Stance::parse(rest) {
            Some(stance) => shared.policy.set_stance(stance),
            None => say!("no stance {rest:?} — readonly, assist or autonomous"),
        },

        // A setting that reaches no request is worse than no setting: the
        // footer shows it beside the stance, and on a model with no reasoning
        // to spend it was being shown a knob connected to nothing.
        "effort" if rest.is_empty() => {
            say!("{}", effort_mapping(rook, shared));
        }
        // Says what it is running on and what else there is, because the
        // names are in a file and nobody keeps a file in their head.
        "model" if rest.is_empty() => {
            let now = rook.model_selection(*session)?.selected.or_else(|| shared.model.borrow().clone());
            say!("{}", now.as_deref().unwrap_or(&rook.config.agent.model));
            let named: Vec<&str> = rook.config.models.keys().map(String::as_str).collect();
            if !named.is_empty() {
                say!("configured: {}", named.join(", "));
            }
        }
        // Checked here rather than at the top of the next turn, and through the
        // same function that will build it — a name with a typo in it should
        // say so while somebody is still looking at what they typed.
        "model" => {
            let (model, effort) = crate::commands::sessions::selection_arguments(rest)?;
            match rook_core::models::usable(&rook.config, &model) {
                Ok(()) => {
                    let view = rook.model_selection(*session)?;
                    let receipt = rook.select_model(
                        *session,
                        &rook_core::model_selection::Request {
                            effort,
                            id: rook_store::format_session_id(rook_store::new_session_id()),
                            expected_revision: view.revision,
                            model,
                        },
                    )?;
                    *shared.model.borrow_mut() = Some(receipt.model.clone());
                    if let Some(effort) = receipt.effort {
                        shared.effort.set(effort);
                    }
                    say!(
                        "{} saved as revision {}; applies at the next turn boundary",
                        receipt.model,
                        receipt.revision
                    );
                }
                Err(why) => say!("{why}"),
            }
        }
        "effort" => match rook_llm::Effort::parse(rest) {
            Some(effort) => {
                let view = rook.model_selection(*session)?;
                rook.select_model(
                    *session,
                    &rook_core::model_selection::Request {
                        id: rook_store::format_session_id(rook_store::new_session_id()),
                        expected_revision: view.revision,
                        model: view
                            .selected
                            .or_else(|| shared.model.borrow().clone())
                            .unwrap_or_else(|| rook.config.agent.model.clone()),
                        effort: Some(effort),
                    },
                )?;
                shared.effort.set(effort);
                say!("{}", effort_mapping(rook, shared));
            }
            None => say!("no effort {rest:?} — low, medium, high, xhigh or max"),
        },

        "jobs" if rest.is_empty() => {
            let running = shared.jobs.list();
            if running.is_empty() {
                say!("nothing running in the background");
            }
            for job in running {
                match job.exit_code {
                    Some(code) => say!("{} [exit {code}] {}", job.id, job.command),
                    None => say!("{} [running] {}", job.id, job.command),
                }
            }
        }
        "jobs" => match shared.jobs.get(rest) {
            Some(job) => say!("{} {}\n{}", job.id, job.command, job.output),
            None => say!("no background command {rest}"),
        },

        "context" => {
            let usage = rook.context_usage(*session, rest.parse().ok())?;
            let pct = usage.live_tokens as f64 / usage.usable.max(1) as f64 * 100.0;
            say!("~{} of {} usable tokens ({pct:.0}%)", usage.live_tokens, usage.usable);
            if usage.needs_compaction {
                say!("over the compaction threshold — the next turn will compact");
            }
            let rows: Vec<Vec<String>> = usage
                .by_kind
                .iter()
                .map(|(kind, u)| vec![kind.clone(), u.events.to_string(), format!("~{}", u.tokens)])
                .collect();
            put!("{}", fmt::table(&["kind", "events", "tokens"], &rows));
        }

        "skills" if rest.is_empty() => {
            let rows: Vec<Vec<String>> = rook
                .catalog()
                .iter()
                .map(|c| {
                    vec![
                        if c.applicable { "✓".into() } else { "·".into() },
                        c.name.clone(),
                        c.version.clone(),
                        fmt::preview(&c.description, 60),
                    ]
                })
                .collect();
            put!("{}", fmt::table(&["", "name", "version", "description"], &rows));
        }
        "skills" => {
            let resolved = rook.skills().resolve(rest, rook.env())?;
            say!("{}", resolved.body);
        }

        "goal" if rest.is_empty() => match rook.goal(*session)? {
            Some(goal) => say!("{goal}"),
            None => say!("no goal set — /goal <text> to set one"),
        },
        "goal" => {
            rook.set_goal(*session, rest)?;
            say!("goal set");
        }

        "diff" => {
            let changes = rook.changes(*session, false)?;
            if changes.touched() == 0 {
                say!("nothing changed on disk yet");
            }
            for path in &changes.written_by_commands {
                say!("? {path} (written by a command; nothing was kept to diff or restore)");
            }
            for file in changes.files.iter().filter(|f| f.change != rook_core::changes::Change::Unchanged) {
                say!("{} {}  +{} -{}", file.change.sigil(), file.path, file.lines_added, file.lines_removed);
            }
        }

        "search" if !rest.is_empty() => {
            let found = rook.search(rest, &Default::default())?;
            if found.hits.is_empty() {
                say!("nothing matched in {} object(s)", found.objects_scanned);
            }
            for hit in found.hits.iter().take(10) {
                say!("\x1b[2m{} {}\x1b[0m", fmt::hit_where(hit), hit.kind);
                say!("  {}", hit.snippet);
            }
        }

        "memory" => {
            let book = rook.memory()?;
            let workspace = rook.workspace.display().to_string();
            let facts: Vec<_> = if rest.is_empty() {
                book.in_scope(&workspace).cloned().collect()
            } else {
                rook_core::memory::search(book.in_scope(&workspace), rest)
                    .into_iter()
                    .map(|h| h.fact)
                    .collect()
            };
            if facts.is_empty() {
                say!("nothing remembered yet");
            }
            for fact in facts {
                let pin = if fact.pinned { "* " } else { "  " };
                say!("{pin}[{}] {}", fact.id, fact.text);
            }
        }

        // Listing only. Keeping one means typing a value, and a value typed
        // into this box is a value in the session log, in the store and in the
        // next request to the model — which is the whole thing being prevented.
        "secrets" => {
            let vault = rook_core::Vault::load()?;
            let kept = vault.named();
            if kept.is_empty() {
                say!("nothing set — `rook secrets add <name>` in a terminal, or the browser's Secrets tab");
            }
            for secret in kept {
                let answers = match secret.resolves {
                    true => "",
                    false => "  — does not answer right now",
                };
                say!("{:<24} {}{answers}", secret.name, secret.source);
            }
            if !rest.is_empty() {
                say!(
                    "\nvalues are set where they can be typed without being logged: `rook secrets \
                     add {rest}` in a terminal, or the browser's Secrets tab"
                );
            }
        }

        "docs" if rest.is_empty() => {
            let kept = rook.docs_kept()?;
            if kept.is_empty() {
                say!("nothing gathered yet — `/docs <topic>` reads a technology's documentation");
            }
            for set in kept {
                say!(
                    "{} {} · {} page(s) · {} · read {}",
                    set.topic,
                    set.version,
                    set.pages,
                    crate::fmt::bytes(set.bytes as u64),
                    crate::fmt::ago(set.fetched_at)
                );
            }
        }

        // A topic, and optionally the version of it being asked about. Reading
        // is free and gathering is not, so a copy that is already here is
        // answered from rather than fetched again: `/docs redis` twice is one
        // trip to the web.
        "docs" => {
            // The last word is a version only when it looks like one: "redis
            // persistence" is two words of topic, and reading it as a version
            // gathers the wrong thing under a name nobody will find again.
            let (topic, version) = match rest.rsplit_once(' ') {
                Some((head, tail)) if looks_like_a_version(tail) => (head.trim(), tail.trim()),
                _ => (rest, rook_core::docs::LATEST),
            };
            let set = match rook.docs(topic, Some(version))? {
                Some(set) => set,
                None => {
                    let sources = rook.doc_sources()?;
                    let (reference, set, notes) = rook.gather_docs(topic, version, &sources).await?;
                    for note in notes {
                        say!("could not read one of the results: {note}");
                    }
                    say!("gathered {} page(s) into {reference}", set.pages.len());
                    set
                }
            };
            say!(
                "{} {} · kept as {} · read {}",
                set.topic,
                set.version,
                rook_core::docs::reference(&set.topic, &set.version),
                crate::fmt::ago(set.fetched_at)
            );
            for page in &set.pages {
                say!("  {} — {}", page.title, page.url);
            }
        }

        // Continuing an older conversation was a thing you could only choose
        // before starting: `rook chat --session last`. The browser has had a
        // picker since it had a chat, so a session found in the Sessions tab
        // could be read there and continued only by quitting and starting
        // again with its id.
        "session" if !rest.is_empty() => {
            let found = rook.session_named(rest)?;
            let meta = rook.store.get_session(found)?.context("no session there")?;
            *session = found;
            say!(
                "continuing {} — {} · {} events",
                rook_store::format_session_id(found),
                match meta.title.trim() {
                    "" => "(untitled)",
                    title => title,
                },
                meta.event_count
            );
        }

        "session" => {
            let meta = rook.store.get_session(*session)?.context("session vanished")?;
            say!("{}", rook_store::format_session_id(meta.id));
            say!("{} events · {} in / {} out tokens", meta.event_count, meta.tokens_in, meta.tokens_out);
            if let Some(goal) = rook.goal(*session)? {
                say!("goal: {goal}");
            }
            if let Some(parent) = meta.parent {
                say!("forked from {}", rook_store::format_session_id(parent));
            }
        }

        "mcp" => {
            let report = if rest.is_empty() {
                mcp.report()
            } else if let Some(name) =
                rest.strip_prefix("reconnect ").map(str::trim).filter(|s| !s.is_empty())
            {
                mcp.reconnect_in(&rook.workspace, name).await.map_err(anyhow::Error::msg)?
            } else {
                anyhow::bail!("usage: /mcp [reconnect <name>]");
            };
            say!("{}", crate::commands::mcp::describe(&report));
        }

        "undo" => {
            let seq = last_user_turn(rook, *session)?.context("nothing to undo yet")?;
            rewind_to(rook, session, seq)?;
        }
        "rewind" => {
            let seq = rest.parse().context("usage: /rewind <seq>, from `rook session show`")?;
            rewind_to(rook, session, seq)?;
        }

        "new" => {
            let title = if rest.is_empty() { "chat" } else { rest };
            *session = rook.start_session(title)?;
            say!("session {}", rook_store::format_session_id(*session));
        }

        other => say!("unknown command /{other} — /help lists them"),
    }
    Ok(Said { text: std::mem::take(out), quit: false })
}

fn rewind_to(rook: &Rook, session: &mut u128, seq: u64) -> Result<()> {
    let report = rook.rewind(*session, seq, true)?;
    *session = crate::session_id(&report.session)?;
    println!(
        "rewound to #{seq}: {} events kept, {} file(s) restored, {} removed",
        report.events_kept, report.files_restored, report.files_removed
    );
    Ok(())
}

/// The sequence number of the most recent user message, which is where an undo
/// should land: before the exchange the user is unhappy with, not inside it.
fn last_user_turn(rook: &Rook, session: u128) -> Result<Option<u64>> {
    let entries: Vec<TranscriptEntry> = rook.transcript(session, 0, usize::MAX, 1)?;
    Ok(entries.iter().rev().find(|e| e.kind == "user").map(|e| e.seq))
}
