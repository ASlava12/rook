//! The terminal UI: a conversation, and a browser over everything stored.
//!
//! The browsing tabs make the agent's memory legible — which sessions exist,
//! what a turn actually cost, which skills apply here and why — without needing
//! a database client. The chat tab runs turns against the same engine, with the
//! same permission policy, so nothing is reachable here that is not reachable
//! from the CLI or the web.

use std::sync::Arc;
use std::time::Duration;

use anyhow::Result;
use ratatui::crossterm::event::{self, Event, KeyCode, KeyEventKind, KeyModifiers, MouseEventKind};
use ratatui::crossterm::execute;
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::style::{Color, Modifier, Style, Stylize};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, BorderType, Borders, Clear, List, ListItem, ListState, Paragraph, Wrap};
use ratatui::{DefaultTerminal, Frame};

use rook_core::agent::{AgentLoop, Progress};
use rook_core::keybindings::{ACTIONS, Action, Bindings};
use rook_core::{SessionSummary, TranscriptEntry};
use rook_llm::Delta;
use rook_proto::{ApprovalDecision, ChatEvent, ClientMessage};
use rook_skills::SkillCard;
use rook_store::StoreStats;
use rook_tools::ask::{Answer, AskRequest, ChannelAsker, Question};
use rook_tools::policy::{Approval, ApprovalRequest, ChannelApprover};
use tokio::sync::mpsc;

use crate::fmt;

mod asides;
mod attention;
mod checklist;
mod context;
mod diff;
mod draft;
mod editor;
mod history;
mod keys;
mod mcp;
mod mcp_auth;
mod picker;
mod queue;
mod recall;
mod refresh;
mod scrollback;
mod stop_retry;
mod tasks;
mod wrapping;

/// What is over the conversation, when anything is.
///
/// Tabs were the shape before this, and their cost was constant: eight names
/// across the top of every screen, a Tab key that meant "leave the
/// conversation" where every other terminal means "complete this", and a
/// footer that had to say something different on each one. The conversation is
/// the window now, and everything else is summoned, used and dismissed — which
/// is how opencode reads, and how a tool that is mostly one thing should.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Overlay {
    /// Everything reachable, filtered as it is typed. `^P`, the key every
    /// editor has made mean this.
    Palette,
    /// Every call this conversation made, with what it was given and what came
    /// back. `^o`, from the conversation, for the call you are looking at.
    Calls,
    Context,
    Checklist,
    Tasks,
    Sessions,
    History,
    Mcp,
    Queue,
    Presets,
    Memory,
    Skills,
    Store,
    Checkpoints,
    Docs,
    Models,
    Help,
}

impl Overlay {
    /// The panes the palette offers, in the order somebody reaches for them.
    const PANES: [Overlay; 16] = [
        Overlay::Calls,
        Overlay::Context,
        Overlay::Checklist,
        Overlay::Tasks,
        Overlay::Sessions,
        Overlay::History,
        Overlay::Mcp,
        Overlay::Queue,
        Overlay::Presets,
        Overlay::Models,
        Overlay::Docs,
        Overlay::Memory,
        Overlay::Skills,
        Overlay::Checkpoints,
        Overlay::Store,
        Overlay::Help,
    ];

    fn name(self) -> &'static str {
        match self {
            Overlay::Palette => "commands",
            Overlay::Calls => "calls",
            Overlay::Context => "context",
            Overlay::Checklist => "checklist",
            Overlay::Tasks => "tasks",
            Overlay::Sessions => "sessions",
            Overlay::History => "history",
            Overlay::Mcp => "mcp connections",
            Overlay::Queue => "message queue",
            Overlay::Presets => "prompt presets",
            Overlay::Memory => "memory",
            Overlay::Skills => "skills",
            Overlay::Store => "store",
            Overlay::Checkpoints => "checkpoints",
            Overlay::Docs => "docs",
            Overlay::Models => "models",
            Overlay::Help => "help",
        }
    }

    /// What it is for, said where somebody is choosing between them.
    fn what(self) -> &'static str {
        match self {
            Overlay::Palette => "everything reachable from here",
            Overlay::Calls => "what each call was given and what came back",
            Overlay::Context => "current context cost and the last request's recorded sources and tools",
            Overlay::Checklist => "latest turn plan and remaining steps",
            Overlay::Tasks => "scheduled tasks and their session history",
            Overlay::Sessions => "past conversations — enter continues one here",
            Overlay::History => "find, jump and quote messages in this conversation",
            Overlay::Mcp => "tool server status and reconnect",
            Overlay::Queue => "edit or withdraw pending messages, or return one to the draft",
            Overlay::Presets => "load a reusable request and explicit model settings into the draft",
            Overlay::Memory => "what the agent believes, and how to correct it",
            Overlay::Skills => "what applies in this workspace, and why",
            Overlay::Store => "what memory costs, per kind of object",
            Overlay::Checkpoints => "snapshots of the workspace, and putting one back",
            Overlay::Docs => "documentation gathered here, with its sources",
            Overlay::Models => "the endpoints configured here, and which is answering",
            Overlay::Help => "the keys and the commands",
        }
    }

    /// The keys the footer promises while this one is up. Per overlay, because
    /// a hint that does nothing where it is shown reads as an application that
    /// has stopped responding.
    fn keys(self) -> &'static [(&'static str, &'static str)] {
        match self {
            Overlay::Presets => {
                &[("↑↓ ", "choose  "), ("Enter ", "load draft  "), ("r ", "refresh  "), ("Esc ", "close")]
            }
            Overlay::Palette => &[("↑↓ ", "choose  "), ("⏎ ", "open  "), ("esc ", "close  ")],
            Overlay::Calls => {
                &[("j/k ", "move  "), ("c ", "saved changes  "), ("r ", "reload  "), ("esc ", "close  ")]
            }
            Overlay::Context => {
                &[("j/k ", "scroll  "), ("PgUp/PgDn ", "page  "), ("r ", "refresh  "), ("Esc ", "close")]
            }
            Overlay::Checklist => {
                &[("j/k ", "scroll  "), ("o ", "open/all  "), ("r ", "refresh  "), ("Esc ", "close")]
            }
            Overlay::Tasks => &[
                ("n ", "new  "),
                ("Enter ", "session  "),
                ("p/e ", "disable/enable  "),
                ("r ", "run now  "),
                ("d ", "forget  "),
                ("Esc ", "back  "),
            ],
            Overlay::Sessions => &[
                ("j/k ", "move  "),
                ("⏎ ", "continue  "),
                ("f ", "history  "),
                ("b ", "branches  "),
                ("x ", "compact/tree  "),
                ("w ", "next waiting  "),
                ("r ", "reload  "),
            ],
            Overlay::Queue => &[
                ("e ", "edit  "),
                ("d ", "withdraw  "),
                ("q ", "to draft  "),
                ("r ", "refresh  "),
                ("Esc ", "close"),
            ],
            Overlay::Mcp => &[
                ("↑↓ ", "choose  "),
                ("r ", "reconnect  "),
                ("l/x ", "login/logout  "),
                ("o ", "browser  "),
                ("c ", "cancel  "),
                ("Esc ", "close"),
            ],
            Overlay::History => &[
                ("B ", "branch at event  "),
                ("m/l ", "mark/bookmarks  "),
                ("e ", "rename in tree  "),
                ("v ", "branches  "),
                ("t ", "turn results  "),
                ("/ ", "find  "),
                ("g ", "jump  "),
                ("n/p ", "page  "),
                ("q ", "quote  "),
                ("Esc ", "close"),
            ],
            Overlay::Memory => &[
                ("j/k ", "move  "),
                ("a ", "add  "),
                ("A ", "global  "),
                ("d ", "forget  "),
                ("u ", "undo  "),
            ],
            Overlay::Skills => &[("j/k ", "move  "), ("c ", "capture  "), ("u ", "roll back  ")],
            Overlay::Store => &[("r ", "reload  ")],
            Overlay::Checkpoints => &[("j/k ", "move  "), ("c ", "take one  "), ("R ", "restore  ")],
            Overlay::Docs => &[("j/k ", "move  "), ("d ", "drop  "), ("r ", "reload  ")],
            Overlay::Models => &[
                ("j/k ", "move  "),
                ("⏎ ", "run on it  "),
                ("r ", "refresh  "),
                ("o ", "offline  "),
                ("Tab ", "catalog  "),
                ("/ ", "search  "),
                ("←/→ ", "page  "),
                ("e ", "effort  "),
            ],
            Overlay::Help => &[("esc ", "close  ")],
        }
    }
}

// Preserve the exact selection when a refresh or a toggle lands on a child.
fn compact_rows(
    rows: &[rook_core::session_list::Row],
    selected: Option<usize>,
    waiting: impl Fn(usize) -> bool,
) -> Vec<(usize, usize)> {
    let mut visible = Vec::new();
    let mut root = 0;
    for (i, row) in rows.iter().enumerate() {
        if row.depth == 0 || visible.is_empty() {
            root = visible.len();
            visible.push((i, 0));
        } else if selected == Some(i) || waiting(i) {
            visible.push((i, 0));
        } else {
            visible[root].1 += 1;
        }
    }
    visible
}

/// What an endpoint that answered is serving, in the width a list has for it.
fn what_it_serves(said: &rook_core::models::Answered) -> String {
    match said.serving.len() {
        0 => "answers, lists no models".to_string(),
        1 => said.serving[0].clone(),
        n => format!("{n} models"),
    }
}

/// One call, as the pane that answers "what did that actually do" reads it.
///
/// Saved dispatch measurements come from timing notes linked to the result;
/// older and unmeasured results keep an unknown status.
#[derive(serde::Serialize)]
struct Call {
    seq: u64,
    doing: String,
    name: String,
    given: String,
    came_back: Option<String>,
    measurement: Option<rook_core::transcript::ToolMeasurement>,
    details: Option<rook_core::transcript::ToolDetails>,
    change_note: Option<u64>,
    image_note: Option<u64>,
    elided: bool,
}

/// A session's calls, newest first, each with the result that answers it.
///
/// Paired by order within a tool name, which is the rule every front end uses:
/// a result carries only the name, and a turn that reads two files at once logs
/// two `read_file` results told apart by nothing else. Pairing them the other
/// way would show a call returning another call's bytes, which is worse than
/// showing nothing.
fn paired(entries: Vec<TranscriptEntry>) -> Vec<Call> {
    let mut calls: Vec<Call> = Vec::new();
    let mut waiting: Vec<usize> = Vec::new();
    for entry in entries {
        match entry.kind.as_str() {
            "tool-call" => {
                waiting.push(calls.len());
                calls.push(Call {
                    seq: entry.seq,
                    doing: match entry.doing.is_empty() {
                        true => entry.label.clone(),
                        false => entry.doing,
                    },
                    name: entry.label,
                    given: entry.body,
                    came_back: None,
                    measurement: None,
                    details: None,
                    change_note: None,
                    image_note: None,
                    elided: entry.truncated,
                });
            }
            "tool-result" => {
                let waited = waiting.iter().position(|at| calls[*at].name == entry.label);
                if let Some(at) = waited.map(|at| waiting.remove(at)) {
                    calls[at].came_back = Some(entry.body);
                    calls[at].measurement = entry.tool_measurement;
                    calls[at].details = entry.tool_details;
                    calls[at].change_note = entry.change_note;
                    calls[at].image_note = entry.image_note;
                    calls[at].elided |= entry.truncated;
                }
            }
            _ => {}
        }
    }
    // Newest first: the question is almost always about what just happened.
    calls.reverse();
    calls
}

/// The call pane shows the newest bounded slice of history. Ask for its end
/// first, since a long session's first 2,000 events can predate the call the
/// person just watched. The history page reads only one bounded entry.
fn recent_calls(source: &crate::source::Source, session: u128) -> Result<(Vec<Call>, bool)> {
    const EVENTS: u64 = 2_000;
    let through = match source.transcript_page(
        session,
        &rook_core::transcript::PageRequest { limit: Some(1), ..Default::default() },
    ) {
        Ok(page) => page.through,
        Err(page_error) => {
            // An installed daemon can predate the bounded history route. Its
            // session list already carries the same next_seq boundary.
            source
                .sessions()?
                .into_iter()
                .find(|summary| summary.meta.id == session)
                .map(|summary| summary.meta.next_seq)
                .ok_or(page_error)?
        }
    };
    let from = through.saturating_sub(EVENTS);
    let mut entries = source.transcript(session, from, EVENTS as usize, 8_000)?;
    // A live turn can append after the end was observed. Keep one coherent
    // window and leave newer calls for the next reload.
    entries.retain(|entry| entry.seq < through);
    Ok((paired(entries), from > 0))
}

/// How often the loop wakes to drain turn events when no key is pressed.
const TICK: Duration = Duration::from_millis(60);

/// Said where a slash command would have run. Turns go to the daemon holding
/// the store and come back over its socket, but these read and write this
/// process's store directly — `/undo` rewinds files, `/new` starts a session —
/// and there is no endpoint behind most of them.
const NOT_HERE: &str = "`rookd` holds the store, so the slash commands are not available in this \
                        window. Turns are: they run there and stream back here.";

fn startup_session(
    source: crate::source::Source,
    requested: Option<&str>,
    explicit_workspace: bool,
) -> Result<(crate::source::Source, Option<rook_store::SessionMeta>)> {
    let Some(requested) = requested else { return Ok((source, None)) };
    let id = source.session_named(requested, source.workspace())?;
    let meta = source.session_metadata(id)?;
    let owner = std::path::PathBuf::from(&meta.workspace);
    anyhow::ensure!(
        owner.is_dir(),
        "session workspace {} is unavailable; use `rook session move` to move the conversation",
        owner.display()
    );
    let same = |path: &std::path::Path| path.canonicalize().unwrap_or_else(|_| path.to_path_buf());
    let source = if same(&owner) != same(source.workspace()) {
        anyhow::ensure!(
            !explicit_workspace,
            "this session belongs to {}; open the TUI there or use `rook session move` to move the conversation",
            owner.display()
        );
        source.in_workspace(owner)
    } else {
        source
    };
    Ok((source, Some(meta)))
}

pub fn run(
    source: crate::source::Source,
    yes: bool,
    started: Option<String>,
    requested: Option<&str>,
    explicit_workspace: bool,
) -> Result<()> {
    // Resolve and check before entering the alternate screen, so a missing
    // session leaves an ordinary error and cannot create a new conversation.
    let (source, resumed) = startup_session(source, requested, explicit_workspace)?;
    let runtime = tokio::runtime::Builder::new_multi_thread().enable_all().build()?;
    let mut terminal = ratatui::init();
    // The wheel is how a person scrolls back through what an agent said, and
    // without capture the terminal scrolls its own buffer instead — which under
    // the alternate screen is empty. The other half of that bargain is that the
    // terminal never sees the drag that selects a line, so `^s` hands the mouse
    // back; the comment that used to be here said the modifier for it was in
    // the help, and it was in neither.
    let mouse = execute!(std::io::stdout(), event::EnableMouseCapture).is_ok();
    // Without this a pasted newline arrives as the Enter key, so a paragraph
    // pasted into the box was sent one line at a time — the first as a prompt
    // and the rest chasing it. With it the terminal brackets the paste and the
    // whole of it arrives as one event, newlines included — on unix. Windows
    // crossterm reads console records and has never heard of the bracket, so
    // there the same paste still arrives as keystrokes, marker and all, and
    // `paste::gather` is what reads it; this still asks the terminal to mark
    // it, because a marker read as keys is a better tell than a stopwatch.
    let pasting = execute!(std::io::stdout(), event::EnableBracketedPaste).is_ok();
    // Shift+Enter is what a hand reaches for, and a unix terminal reading
    // escape sequences cannot tell it from Enter: the two send the same byte.
    // The keyboard protocol Kitty defined is the one that can, and iTerm2,
    // Ghostty, WezTerm, foot and Kitty itself all speak it — a terminal that
    // does not simply ignores the request, which is why it is asked for rather
    // than configured.
    //
    // `DISAMBIGUATE_ESCAPE_CODES` alone, and deliberately: it is the flag that
    // makes Enter, Tab and Esc carry their modifiers, and nothing else changes
    // shape. Asking for key releases or for every key as an escape code would
    // rewrite what the whole window reads for the sake of one binding.
    let shift_enter = crossterm::terminal::supports_keyboard_enhancement().unwrap_or(false)
        && execute!(
            std::io::stdout(),
            event::PushKeyboardEnhancementFlags(event::KeyboardEnhancementFlags::DISAMBIGUATE_ESCAPE_CODES)
        )
        .is_ok();
    let daemon = source.daemon_base().map(str::to_string);
    let mut app = App::new(source, runtime, yes);
    if let Some(meta) = resumed {
        app.continue_known(meta.id, meta.title, meta.next_seq);
    }
    app.mouse = mouse;
    app.shift_enter = shift_enter;
    let result = app.run(&mut terminal);
    if mouse {
        let _ = execute!(std::io::stdout(), event::DisableMouseCapture);
    }
    if pasting {
        let _ = execute!(std::io::stdout(), event::DisableBracketedPaste);
    }
    // Popped, or the shell that comes after this window keeps being told about
    // modifiers it never asked for.
    if shift_enter {
        let _ = execute!(std::io::stdout(), event::PopKeyboardEnhancementFlags);
    }
    ratatui::restore();
    // Written down, not only returned — and after the screen is restored, so it
    // does not land on top of the UI. A window that ends leaves nothing behind:
    // its stderr is a terminal that may already be closed, and the question
    // afterwards is always the same one — did it finish, or did it die? Today
    // that question was asked of a window that was simply gone, with no crash
    // report, no log line and no trace of any kind, while the turn it had been
    // drawing had finished perfectly well in the daemon. At `warn`, because a
    // window ending is the thing someone comes here to read about.
    match &result {
        Ok(()) => tracing::warn!("the window closed"),
        Err(e) => tracing::warn!("the window ended: {e}"),
    }
    // Said on the way out rather than on the way in, where it would scroll past
    // before the screen is drawn: a daemon this window started outlives it, on
    // purpose — the next window wants it — and a background process nobody was
    // told about is one nobody thinks to stop.
    if let (Some(from), Some(base)) = (started, daemon) {
        println!("`rookd` is still running at {base} — every window shares it.");
        println!("Started from {from}; stop it with `rook daemon stop` when you are done.");
    }
    result
}

/// Whether this window's settings are the ones the turn will run under.
///
/// They are when it is starting the turn, and they are not when it is joining
/// one: a turn already running has its own, and a window that announces its own
/// on the way in changes them. That happened — a turn made `autonomous`, left
/// to run, rejoined from a new window, and pulled back to `assist` by the
/// window's opening line, silently, while it was working.
fn this_window_decides(opening: &ClientMessage) -> bool {
    matches!(opening, ClientMessage::Prompt { .. })
}

fn start_local_chat(
    rook: &rook_core::Rook,
    title: &str,
    choice: Option<&(String, Option<rook_llm::Effort>)>,
) -> rook_core::Result<u128> {
    match choice {
        Some((alias, effort)) => rook.start_session_with_selection(title, alias, *effort),
        None => rook.start_session(title),
    }
}

/// What a running turn reports back to the drawing loop.
enum TurnEvent {
    Started(u128),
    NotSubmitted {
        message: String,
        prompt: String,
        attachments: Vec<rook_proto::Attachment>,
    },
    Effort(String),
    Text(String),
    FinalReply(String),
    Reasoning(String),
    /// A call the model has just made: the tool's own name, which is what
    /// pairs it with the finish, and what to show, which is the work.
    Tool {
        name: String,
        said: String,
    },
    ToolDone(String, bool, Option<u64>),
    /// Something typed while the turn ran, at the moment the turn took it up.
    ///
    /// The window said "the turn will see this at its next step" and then said
    /// nothing more, so the person was left watching a queue with no visible
    /// end: a request already sent cannot be added to, and how long that step
    /// has left is not something this side knows. This is the end of that wait.
    Heard(String, Option<rook_proto::queue::Notice>),
    /// A sub-agent's progress. Its own kind rather than more reasoning: work
    /// happening in another agent is not the model thinking out loud, and it
    /// was drawn in the same grey as the thoughts it was buried in.
    Agent(String),
    /// Which step of the budget the turn is on.
    Step(u32, u32),
    /// What the call in flight says about itself while it runs.
    Working(String),
    FollowUp(String),
    /// How long the turn will wait for a model that has not begun to answer.
    /// Said by the turn, because the size of the prompt it is waiting on is not
    /// something a window can see.
    Waiting(u64),
    Context {
        used: usize,
        size: usize,
    },
    Spent {
        input: u32,
        output: u32,
        cached: u32,
    },
    Approval(ApprovalRequest),
    Ask(AskRequest),
    Secret(rook_proto::SecretPrompt),
    PrivateResult(u64, Option<u128>, Option<rook_proto::SecretStatus>),
    Done(String),
    Error(String),
    /// A turn the daemon is running, verbatim. Translated where the rest are
    /// handled rather than at the socket, so the two paths meet in one place.
    FromDaemon(u64, Box<rook_core::delivery::Frame>),
    DaemonFailed(u64, String),
}

struct Selected {
    goal: Option<String>,
    forked_at: Option<u64>,
    changes: rook_core::changes::Changes,
}

/// The message being typed, and where in it the cursor is.
///
/// It was a `String` with `push` and `pop`, so the cursor was always at the
/// end: a typo in the middle of a long prompt cost everything after it, and
/// there was no way to run the last one again. Every terminal has had this
/// since the seventies.
#[derive(Default)]
struct Typing {
    text: String,
    geometry: std::cell::Cell<wrapping::Geometry>,
    edits: draft::History,
    /// A byte offset, always on a character boundary — the moves below are what
    /// keeps it there, and the text is whatever somebody typed, which includes
    /// their own language.
    at: usize,
}

impl Typing {
    fn replace(&mut self, start: usize, end: usize, value: &str, typing: bool) {
        if self.text[start..end] == *value {
            self.edits.boundary();
            self.at = start + value.len();
            return;
        }
        self.edits.record(&self.text, start, end, value, self.at, typing);
        self.text.replace_range(start..end, value);
        self.at = start + value.len();
    }

    fn undo(&mut self) {
        self.edits.undo(&mut self.text, &mut self.at);
    }
    fn redo(&mut self) {
        self.edits.redo(&mut self.text, &mut self.at);
    }

    fn insert(&mut self, c: char) {
        self.replace(self.at, self.at, c.encode_utf8(&mut [0; 4]), true);
    }

    fn backspace(&mut self) {
        if let Some(c) = self.text[..self.at].chars().next_back() {
            self.replace(self.at - c.len_utf8(), self.at, "", false);
        }
    }

    fn delete(&mut self) {
        if let Some(c) = self.text[self.at..].chars().next() {
            self.replace(self.at, self.at + c.len_utf8(), "", false);
        }
    }

    fn left(&mut self) {
        self.edits.boundary();
        if let Some(c) = self.text[..self.at].chars().next_back() {
            self.at -= c.len_utf8();
        }
    }

    fn right(&mut self) {
        self.edits.boundary();
        if let Some(c) = self.text[self.at..].chars().next() {
            self.at += c.len_utf8();
        }
    }

    fn home(&mut self) {
        self.edits.boundary();
        self.at = 0;
    }

    /// Only the first/last visual row falls through to prompt history.
    fn up(&mut self) -> bool {
        self.vertical(false)
    }

    fn down(&mut self) -> bool {
        self.vertical(true)
    }

    fn vertical(&mut self, down: bool) -> bool {
        self.edits.boundary();
        if let Some(at) = self.geometry.get().vertical(&self.text, self.at, down) {
            self.at = at;
            true
        } else {
            false
        }
    }

    fn end(&mut self) {
        self.edits.boundary();
        self.at = self.text.len();
    }

    /// Back over the run of spaces before the cursor and then over the word,
    /// which is what every shell does with ctrl-w.
    fn kill_word(&mut self) {
        let before = &self.text[..self.at];
        let trimmed = before.trim_end();
        let cut = trimmed.rfind(char::is_whitespace).map_or(0, |at| at + 1);
        self.replace(cut, self.at, "", false);
    }

    fn kill_to_start(&mut self) {
        self.replace(0, self.at, "", false);
    }

    fn kill_to_end(&mut self) {
        self.replace(self.at, self.text.len(), "", false);
    }

    fn set(&mut self, text: &str) {
        self.replace(0, self.text.len(), text, false);
    }

    fn clear(&mut self) {
        self.set("");
    }

    fn take(&mut self) -> String {
        self.edits.clear();
        let taken = std::mem::take(&mut self.text);
        self.at = 0;
        taken
    }

    fn is_empty(&self) -> bool {
        self.text.is_empty()
    }

    fn as_str(&self) -> &str {
        &self.text
    }

    /// How far along its one line the cursor is: characters, not bytes. For the
    /// boxes that hold one line — the palette, a fact being added, a topic.
    #[cfg(test)]
    fn column(&self) -> u16 {
        self.text[..self.at].chars().count() as u16
    }

    fn caret(&self) -> (usize, usize) {
        self.geometry.get().measure(&self.text, self.at).1
    }

    fn rows(&self) -> u16 {
        self.geometry.get().measure(&self.text, self.at).0.min(u16::MAX as usize) as u16
    }

    fn box_height(&self, prompt: &str, width: u16, maximum_rows: u16) -> u16 {
        self.geometry.set(wrapping::Geometry::new(prompt, width.saturating_sub(2)));
        self.rows().clamp(1, maximum_rows) + 2
    }

    fn hidden_rows(&self, height: u16) -> (usize, usize) {
        if height == 0 {
            return (0, 0);
        }
        let total = usize::from(self.rows());
        let first = self.caret().0.saturating_sub(usize::from(height - 1));
        (first, total.saturating_sub(first + usize::from(height)))
    }

    fn draw_box(&self, f: &mut Frame, area: Rect, prompt: &str, title: &str) {
        let inner = area.inner(ratatui::layout::Margin { horizontal: 1, vertical: 1 });
        let (lines, (row, column)) = self.view(prompt, inner.width, inner.height);
        let (above, below) = self.hidden_rows(inner.height);
        let title = match (above, below) {
            (0, 0) => title.to_owned(),
            _ => format!("{title} · ↑{above} ↓{below} rows"),
        };
        f.render_widget(Paragraph::new(lines).block(bordered(&title)), area);
        if inner.width > 0 && inner.height > 0 {
            f.set_cursor_position((inner.x + column, inner.y + row));
        }
    }

    fn view(&self, prompt: &str, width: u16, height: u16) -> (Vec<Line<'static>>, (u16, u16)) {
        self.geometry.set(wrapping::Geometry::new(prompt, width));
        self.geometry.get().view(&self.text, self.caret(), prompt, height)
    }

    /// Text arriving from the terminal in one piece, newlines and all.
    ///
    /// A terminal delivers a pasted newline as the Enter key, so a paragraph
    /// pasted in was sent a line at a time: the first line went as a prompt and
    /// the rest chased it as prompts of their own. Bracketed paste is what tells
    /// a paste from typing — or `paste::gather`, where the reader of the
    /// terminal cannot see the bracket — and this is the half that keeps the
    /// newlines.
    fn paste(&mut self, text: &str) {
        // `\r\n` and a bare `\r` both mean a new line here. A `\r` left in
        // would move the cursor back over what was already drawn.
        let text = text.replace("\r\n", "\n").replace('\r', "\n");
        self.replace(self.at, self.at, &text, false);
    }

    /// Queue restore appends even if the user moved the cursor during the
    /// request. Undo restores the original cursor and removes the separator.
    fn append_withdrawn(&mut self, text: &str) {
        let end = self.text.len();
        let separator = if end == 0 { "" } else { "\n\n" };
        let text = text.replace("\r\n", "\n").replace('\r', "\n");
        self.replace(end, end, &format!("{separator}{text}"), false);
    }

    /// The file being named at the cursor: what follows the last `@` of the
    /// word the cursor is in, or nothing.
    ///
    /// The word rather than the line, because a prompt is a sentence and `@`
    /// belongs to one file in it — and behind the cursor rather than the whole
    /// text, because going back to fix an earlier mention should offer that
    /// mention, not the last one typed. An email address is the reason a `@`
    /// with a character before it is not one of these.
    fn mentioning(&self) -> Option<&str> {
        let before = &self.text[..self.at];
        let word = before.rsplit([' ', '\t', '\n']).next()?;
        let fragment = word.strip_prefix('@')?;
        match fragment.contains('@') {
            true => None,
            false => Some(fragment),
        }
    }

    /// Grow the mention being typed to `common` without finishing it: several
    /// files share this much, so the cursor stays where more can be typed.
    fn narrow(&mut self, common: &str) {
        let Some(fragment) = self.mentioning() else { return };
        if common.len() <= fragment.len() {
            return;
        }
        let start = self.at - fragment.len();
        self.replace(start, self.at, common, false);
    }

    /// Put `path` where the mention being typed is, and a space after it: the
    /// name is finished and the sentence goes on.
    fn mention(&mut self, path: &str) {
        let Some(fragment) = self.mentioning() else { return };
        let start = self.at - fragment.len() - '@'.len_utf8();
        // A space after it unless there is one already, which is what
        // completing a mention in the middle of a line runs into.
        let gap = match self.text[self.at..].starts_with(' ') {
            true => "",
            false => " ",
        };
        self.replace(start, self.at, &format!("@{path}{gap}"), false);
    }
}

/// A fact being typed on the Memory tab, and how far it will reach. Scope is
/// chosen by the key that starts the line — `a` files it against this
/// workspace, `A` everywhere — because it is the part a person gets wrong once
/// and then lives with.
#[derive(Default)]
struct Adding {
    text: Typing,
    global: bool,
}

/// The same caller ID must be reused after an uncertain socket delivery.
/// A turn ID keeps an ordinary Stop from affecting its successor.
#[derive(Clone)]
struct StopAttempt {
    session: u128,
    generation: Option<String>,
    turn: Option<String>,
    id: String,
}

impl StopAttempt {
    fn frame(&self) -> ClientMessage {
        ClientMessage::Stop {
            id: self.id.clone(),
            session: Some(rook_store::format_session_id(self.session)),
            generation: self.generation.clone(),
            turn: self.turn.clone(),
        }
    }
}

struct UnsentDraft {
    session: Option<u128>,
    prompt: String,
    attachments: Vec<rook_proto::Attachment>,
}

#[derive(Default)]
struct Chat {
    reads: recall::Reads,
    unsent: Option<UnsentDraft>,
    extensions: rook_core::extension_ui::State,
    extension_prefix: Option<(u128, u64)>,
    last_effort: Option<String>,
    input: Typing,
    /// Prompts already sent, oldest first, and where in them the up-arrow has
    /// walked. Kept here rather than in the store: it is what this window has
    /// typed, and a session's transcript is the record.
    history: Vec<String>,
    recalled: Option<usize>,
    /// What was being typed when the walk through history started, put back
    /// when the walk comes past the newest entry again.
    ///
    /// It was cleared instead, so pressing Up on a half-written message and
    /// Down to come back left an empty box: the walk destroyed the thing it was
    /// offering an alternative to.
    draft: String,
    log: Vec<(&'static str, String)>,
    layout: scrollback::LayoutCache,
    saw_model_text: bool,
    /// Metadata lives exactly as long as its scrollback row, never in an
    /// independent growing receipt history.
    receipt_lines: std::collections::BTreeMap<usize, rook_proto::queue::Notice>,
    /// Calls announced and not yet finished. A message announces several
    /// before any of them runs, so this is what pairs a finish with its line —
    /// core's, because the chat REPL and `rook run` ask the same question and
    /// used to answer it by marking whatever line the cursor was on.
    running_calls: rook_core::calls::Running,
    /// Links share the byte-bounded scrollback's lifetime. Never infer a source
    /// from a tool's prose, a later session or the current selection.
    tool_results: std::collections::BTreeMap<usize, (u128, u64)>,
    tool_selected: Option<usize>,
    focus_tool: bool,
    session: Option<u128>,
    /// Ignore the previous session's queued stream until Attach acknowledges the switch.
    joining: Option<u128>,
    busy: bool,
    /// Generation announced by the daemon for this observed managed turn.
    goal_generation: Option<String>,
    turn_id: Option<String>,
    stop_attempt: Option<StopAttempt>,
    pending: Option<ApprovalRequest>,
    asking: Option<Asking>,
    private: std::collections::VecDeque<crate::private_input::Draft>,
    /// Lines back from the newest, so zero is pinned to the bottom.
    scroll: usize,
    /// Input, output and cached tokens so far in this turn.
    spent: Option<(u32, u32, u32)>,
    /// Current main conversation, from the engine's context estimator. The
    /// cumulative spend also includes delegates and completion checks and
    /// therefore cannot be used to reconstruct this number.
    carried: u32,
    /// Which step of its budget the turn in flight is on. A window showing
    /// only that something is happening cannot say how much room is left, and
    /// a turn at step 190 of 200 is about to stop mid-task.
    step: Option<(u32, u32)>,
    /// When the turn in flight started. A long turn showed a fixed `working…`
    /// and a stream that only moved when the model spoke, which reads as a
    /// hang — and was reported as one.
    since: Option<std::time::Instant>,
    /// When this window last heard anything at all from the turn. Silence is
    /// the one thing a person cannot read: a build running, a model thinking
    /// and a wedged turn all draw the same screen, and the last of the three
    /// was reported as a hang twice.
    heard: Option<std::time::Instant>,
    /// Where to send what the person answers while the daemon runs the turn:
    /// approvals, answers and a cancellation. `None` when the turn is this
    /// process's own.
    remote: Option<mpsc::UnboundedSender<ClientMessage>>,
    /// Exact bounded prompt frame for manual retry after an uncertain socket
    /// failure. Only an observed start and completion, duplicate ack, or an
    /// explicit discard resolves it.
    prompt_retry: crate::remote::PromptRetry,
    retry_settings: Option<(Option<String>, rook_llm::Effort)>,
    /// What the call in flight last said about itself, while it is in flight.
    /// Cleared when it ends, because a finished call says nothing.
    working: Option<String>,
    /// Whether this window has already asked the daemon whether the turn it is
    /// drawing is still running. Asked once per silence, and forgotten the
    /// moment anything is heard.
    asked_if_alive: bool,
    /// How long the turn in flight will wait for the model, as the turn itself
    /// works it out. `None` until it says so — a window that attached mid-turn
    /// falls back to estimating, which is what every window did before.
    waiting_for: Option<std::time::Duration>,
}

/// The configuration a window shows, whether or not it holds a store of its own.
///
/// The comment here used to say that a window with no store still knows its
/// settings because the configuration is a file — and the code beside it fell
/// back to the built-in defaults instead of reading that file. So a window
/// routed through a daemon drew a footer saying the turn would give up on a
/// silent model after ninety seconds while the daemon running it was waiting
/// twenty minutes, as the file said. A number a person reads to decide whether
/// to keep waiting is worse wrong than absent.
///
/// A daemon on another machine reads its own file and this one cannot see it.
/// The local file is still the closer answer of the two.
fn config_seen_by(here: Option<&rook_core::Rook>, file: std::path::PathBuf) -> rook_core::Config {
    match here {
        Some(rook) => rook.config.clone(),
        None => rook_core::Config::load_from(file).unwrap_or_default(),
    }
}

/// Reasoning, which is read rather than glanced at.
///
/// It was the same `DarkGray` as the footer and the hints, and on a dark
/// terminal a page of it is genuinely hard to read — a turn that thinks out
/// loud fills the pane with it. Brighter than the chrome and still cooler than
/// an answer, because it is what the model is working through and not what it
/// is telling you.
const THINKING: Color = Color::Rgb(150, 156, 168);

/// A model's answer, styled the little that Markdown is actually used for.
///
/// The same subset the browser draws — fenced code, headings, bullets, inline
/// code and bold — because it is the same answer, and somebody moving between
/// the two should not meet two renderings of it. Everything else is left as
/// the text it is: a half-written table is more readable than a guess at one.
fn answer(body: &str, base: Style) -> Vec<Line<'static>> {
    let code = Style::default().fg(Color::Rgb(152, 195, 121));
    let mut lines = Vec::new();
    let mut fenced = false;
    for raw in body.split('\n') {
        let trimmed = raw.trim_start();
        if trimmed.starts_with("```") {
            // The fence itself is the marker, dimmed: dropping it as the
            // browser does leaves a block of code with no edge in a pane that
            // is all text.
            fenced = !fenced;
            lines.push(Line::from(Span::styled(raw.to_string(), Style::default().fg(Color::DarkGray))));
            continue;
        }
        if fenced {
            lines.push(Line::from(Span::styled(raw.to_string(), code)));
            continue;
        }
        if let Some(heading) = trimmed.strip_prefix('#') {
            let text = heading.trim_start_matches('#').trim_start();
            if !text.is_empty() && heading.starts_with(['#', ' ']) {
                lines.push(Line::from(Span::styled(text.to_string(), base.add_modifier(Modifier::BOLD))));
                continue;
            }
        }
        lines.push(Line::from(inline(raw, base, code)));
    }
    lines
}

/// `code` and **bold** inside one line, in that order of precedence: a `*`
/// inside a span of code is code, which is how it is meant and how the
/// browser reads it.
fn inline(text: &str, base: Style, code: Style) -> Vec<Span<'static>> {
    let mut spans = Vec::new();
    let mut plain = String::new();
    let mut rest = text;
    while let Some(at) = rest.find(['`', '*']) {
        let (marker, closing) = match rest[at..].starts_with("**") {
            true => ("**", "**"),
            false if rest[at..].starts_with('`') => ("`", "`"),
            // A single `*` is a bullet or a multiplication sign, not an
            // emphasis this bothers with.
            false => {
                plain.push_str(&rest[..at + 1]);
                rest = &rest[at + 1..];
                continue;
            }
        };
        let after = at + marker.len();
        let Some(end) = rest[after..].find(closing).map(|e| after + e) else {
            break;
        };
        plain.push_str(&rest[..at]);
        if !plain.is_empty() {
            spans.push(Span::styled(std::mem::take(&mut plain), base));
        }
        let inside = rest[after..end].to_string();
        spans.push(match marker {
            "`" => Span::styled(inside, code),
            _ => Span::styled(inside, base.add_modifier(Modifier::BOLD)),
        });
        rest = &rest[end + closing.len()..];
    }
    plain.push_str(rest);
    if !plain.is_empty() {
        spans.push(Span::styled(plain, base));
    }
    spans
}

/// What a long pause is waiting on, in the words of the log being read: the
/// tool that is still running, or the model that has sent nothing.
fn waiting_on(
    quiet: std::time::Duration,
    running: Option<&str>,
    patience: std::time::Duration,
    working: Option<&str>,
) -> String {
    match running {
        // What the call says about itself, where it says anything: how long it
        // has been running and how long since it printed. The window's own
        // elapsed time cannot answer the second, and the second is the whole
        // difference between a build and something stuck.
        Some(tool) if working.is_some() => {
            format!(" · {tool} {}", working.unwrap_or_default())
        }
        // A tool has its own timeout and its own line; this one is about the
        // model, and naming a deadline that is not this wait's would be worse
        // than naming none.
        Some(tool) => format!(" · {tool} running {}", crate::fmt::elapsed(quiet)),
        None => format!(
            " · nothing from the model for {} of {}",
            crate::fmt::elapsed(quiet),
            crate::fmt::elapsed(patience)
        ),
    }
}

/// Short enough for the footer, which already carries the mode, the effort and
/// whatever the last command said.
///
/// The window's share comes first because it is the question the rest of the
/// line was being read as the answer to: `1595.2k in` beside `2.4 MiB on disk`
/// was taken for how full the context was, when it is what thirty-nine steps
/// have spent between them. Somebody asked whether their context had passed a
/// million; it was at 29%.
///
/// The engine reports the main context independently of accounting for
/// sub-agents and checkers. Show it even while awaiting the first reply.
fn spent(totals: Option<(u32, u32, u32)>, carried: u32, size: usize) -> String {
    let window = match (carried, size) {
        (0, _) | (_, 0) => String::new(),
        (carried, size) => {
            format!("ctx {}/{}", thousands(carried), thousands(size.min(u32::MAX as usize) as u32))
        }
    };
    let Some((input, output, cached)) = totals else { return window };
    let cached = match (cached, input) {
        (0, _) | (_, 0) => String::new(),
        (n, all) => format!(" ({}% cached)", (n as u64 * 100 + all as u64 / 2) / all as u64),
    };
    let separator = if window.is_empty() { "" } else { " · " };
    format!("{window}{separator}{} in / {} out{cached}", thousands(input), thousands(output))
}

/// The tail of a path, which is what tells two projects apart in a narrow list.
fn elsewhere(workspace: &str) -> String {
    std::path::Path::new(workspace)
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| workspace.to_string())
}

fn thousands(n: u32) -> String {
    match n {
        0..=999 => n.to_string(),
        _ => format!("{:.1}k", n as f64 / 1000.0),
    }
}

/// One batch of questions, answered one at a time through the input line so the
/// TUI needs no second editor.
fn display(chosen: &[String]) -> String {
    if chosen.is_empty() { "(skipped)".into() } else { chosen.join(", ") }
}

struct Asking {
    id: String,
    questions: Vec<Question>,
    at: usize,
    chosen: Vec<Vec<String>>,
}

impl Asking {
    fn current(&self) -> &Question {
        &self.questions[self.at]
    }

    /// Takes one typed answer and moves on. Complete once it has taken one for
    /// every question, which is when the batch goes back to the agent.
    fn record(&mut self, typed: &str) -> Answer {
        let answer = self.current().interpret(typed);
        self.chosen.push(answer.chosen.clone());
        self.at += 1;
        answer
    }

    fn complete(&self) -> bool {
        self.at >= self.questions.len()
    }

    fn title(&self) -> String {
        format!(" question {} of {} ", self.at + 1, self.questions.len())
    }

    /// The panel's height comes from these lines, so it cannot disagree with
    /// what it is showing.
    fn panel(&self) -> Vec<Line<'static>> {
        let q = self.current();
        let mut lines: Vec<_> = q
            .question
            .lines()
            .map(|line| Line::from(Span::styled(line.to_owned(), Style::default().fg(Color::Cyan))))
            .collect();
        for (i, choice) in q.choices.iter().enumerate() {
            let recommended = if i == 0 && !q.multi { "  (recommended)" } else { "" };
            lines.push(Line::from(format!("  {}. {choice}{recommended}", i + 1)));
        }
        lines.push(Line::from(Span::styled(q.ask_line().to_string(), Style::default().fg(Color::DarkGray))));
        lines
    }

    fn height(&self, width: u16) -> u16 {
        rendered_rows(
            &Paragraph::new(self.panel()).wrap(Wrap { trim: false }),
            width.saturating_sub(2).max(1),
        )
        .saturating_add(2)
    }
}

impl Chat {
    fn extension_ui(&mut self, ui: rook_proto::ExtensionUi) {
        let Some(session) = rook_store::parse_session_id(&ui.session) else { return };
        if self.session != Some(session)
            || self.extension_prefix.is_some_and(|(id, end)| id == session && end > ui.through)
        {
            return;
        }
        match rook_core::extension_ui::State::from_display(&ui.state) {
            Ok(state) => {
                self.extensions = state;
                self.extension_prefix = Some((session, ui.through));
            }
            Err(error) => {
                self.extensions = Default::default();
                self.push("err", &format!("Extension display unavailable: {error}; inspect /context"));
            }
        }
    }
    fn effort_report(&mut self, report: String) {
        if self.last_effort.as_ref() != Some(&report) {
            self.push("stat", &format!("  {report}"));
            self.last_effort = Some(report);
        }
    }
    /// Append, merging consecutive pieces of a stream so a streamed reply is
    /// one paragraph rather than one line per token.
    ///
    /// Both kinds that stream, not just the answer: reasoning arrives token by
    /// token as well, and unmerged it rendered a word to a line with a blank
    /// line between — a page of `I` / `'ll` / `just` / `do`, which is what a
    /// model thinking out loud looked like in the terminal.
    /// What the window says under a line typed while a turn is running, and
    /// what it says once the turn has taken that line up.
    ///
    /// Two states rather than one, because the first is a promise and the
    /// second is the news: a message typed mid-turn cannot reach a request that
    /// has already been sent, so it waits for the next step — and how long that
    /// is, this side has no way to know. Saying only "the turn will see this"
    /// left a queue with no visible end.
    const QUEUED: &'static str = "  (the turn will see this at its next step)";
    // An already displayed row from the former execute-and-queue behavior can
    // still be acknowledged if the turn takes it up before this window closes.
    const RAN: &'static str = "  (done · the turn hears it at its next step)";
    const TAKEN: &'static str = "  ✓ taken up";

    /// Deliver to the process running the turn. Before rookd assigns the first
    /// session ID, keep the text here; a prompt without that ID starts another
    /// session instead of steering the one already opening.
    fn interject(&self, text: &str, locally: bool, pending: &rook_core::agent::Interjections) -> Result<()> {
        if locally {
            pending.say(text);
            return Ok(());
        }
        let remote = self.remote.as_ref().filter(|sender| !sender.is_closed()).ok_or_else(|| {
            anyhow::anyhow!("message not sent: the daemon connection is closed; reconnect and resend")
        })?;
        let Some(session) = self.session else {
            pending.say(text);
            return Ok(());
        };
        remote
            .send(ClientMessage::Prompt {
                session: Some(rook_store::format_session_id(session)),
                text: text.to_owned(),
                id: Some(rook_store::format_session_id(rook_store::new_session_id())),
                target: None,
                // Attachments and output settings belong to the next new turn.
                options: Default::default(),
            })
            .map_err(|_| {
                anyhow::anyhow!("message not sent: the daemon connection closed; reconnect and resend")
            })
    }

    fn taken_up(&mut self, text: &str, receipt: Option<rook_proto::queue::Notice>) {
        if let Some(receipt) = receipt {
            self.receipt_notice(receipt, &format!("✓ taken up: {text}"));
            return;
        }
        // In-memory local input has no receipt and cannot be edited. Match its
        // actual text; an unrelated acknowledgement must not tick the oldest row.
        let mut submitted = None;
        for (kind, body) in &mut self.log {
            if *kind == "you" {
                submitted = Some(body.as_str() == text);
            } else if *kind == "stat"
                && (body == Self::QUEUED || body == Self::RAN)
                && submitted == Some(true)
            {
                *body = Self::TAKEN.to_string();
                break;
            }
        }
    }

    fn receipt_notice(&mut self, receipt: rook_proto::queue::Notice, text: &str) {
        if self.session.map(rook_store::format_session_id).as_deref() != Some(&receipt.session) {
            return;
        }
        let previous = self.receipt_lines.iter().find(|(_, old)| old.reference == receipt.reference);
        let line = if let Some((&line, old)) = previous {
            if receipt.revision < old.revision
                || (receipt.revision == old.revision && old.status != rook_proto::queue::Status::Queued)
            {
                return;
            }
            line
        } else {
            self.log.len()
        };
        let status = match receipt.status {
            rook_proto::queue::Status::Queued => "queued",
            rook_proto::queue::Status::Accepted => "accepted",
            rook_proto::queue::Status::Withdrawn => "withdrawn",
        };
        let body = format!("  [{} · r{} · {status}] {text}", receipt.reference, receipt.revision);
        if line < self.log.len() {
            self.log[line] = ("stat", body);
        } else {
            self.log.push(("stat", body));
        }
        self.receipt_lines.insert(line, receipt);
        self.trim();
    }

    fn push(&mut self, kind: &'static str, text: &str) {
        if kind == "text" {
            self.saw_model_text = true;
        }
        let streams = matches!(kind, "text" | "think");
        match self.log.last_mut() {
            Some((last, body)) if *last == kind && streams => body.push_str(text),
            _ => self.log.push((kind, text.to_string())),
        }
        self.trim();
    }

    /// The engine may produce a final report without another model delta,
    /// notably after a delegated task has unverified cost. Keep that answer.
    fn final_reply(&mut self, reply: &str) {
        if reply.is_empty() {
            return;
        }
        if self.saw_model_text
            && self.log.iter().rev().find(|(kind, _)| *kind == "text").is_some_and(|(_, text)| text == reply)
        {
            return;
        }
        self.push("stat", "  final reply");
        self.push("text", reply);
    }

    /// A call has started: write its line, and remember which line it was.
    ///
    /// The name is kept beside what was written because the two differ — the
    /// line says `read src/main.rs` and the finish only names `read_file` —
    /// and because a message can announce several calls before any of them
    /// runs. They finish in the order they were announced, so a queue per name
    /// pairs each finish with the line it belongs to.
    fn tool_started(&mut self, name: &str, said: &str) {
        self.working = None;
        self.push("tool", &format!("  · {said}"));
        self.running_calls.started(name, said);
    }

    /// Mark the line that call was written for.
    ///
    /// The line gains its mark rather than a second line being written under
    /// it, which is what the code did while the comment below said otherwise:
    /// every call read as two events, and a turn of a dozen calls filled the
    /// pane twice over.
    fn tool_done(&mut self, name: &str, failed: bool, result_seq: Option<u64>) {
        let (said, took) = self.running_calls.finished(name);
        // A long call says how long it was: `working…` counts the turn, not
        // which call it is waiting on, so a turn that sat on one command for a
        // minute left no trace of it once the command came back.
        let mark = match (failed, took) {
            (true, None) => " ✗".to_string(),
            (false, None) => " ✓".to_string(),
            (true, Some(took)) => format!(" ✗ {}", crate::fmt::elapsed(took)),
            (false, Some(took)) => format!(" ✓ {}", crate::fmt::elapsed(took)),
        };
        let mark = mark.as_str();
        let unmarked = self
            .log
            .iter()
            .position(|(kind, body)| *kind == "tool" && body.trim_start().trim_start_matches("· ") == said);
        let line = match unmarked {
            Some(line) => {
                self.log[line].1.push_str(mark);
                line
            }
            // A call whose start was never seen — a window that attached to a
            // daemon mid-turn — still says that it finished.
            None => {
                self.log.push(("tool", format!("  · {said}{mark}")));
                self.log.len().saturating_sub(1)
            }
        };
        if let Some((session, seq)) = self.session.zip(result_seq) {
            self.log[line].1.push_str(&format!(" · saved result #{seq}"));
            self.tool_results.insert(line, (session, seq));
        }
        self.trim();
    }

    fn selected_tool(&self) -> Option<(usize, u128, u64)> {
        self.tool_selected
            .and_then(|line| self.tool_results.get_key_value(&line))
            .or_else(|| self.tool_results.last_key_value())
            .map(|(&line, &(session, seq))| (line, session, seq))
    }

    fn select_tool(&mut self, forward: bool) {
        let Some((line, ..)) = self.selected_tool() else { return };
        let next = if forward {
            self.tool_results.range((std::ops::Bound::Excluded(line), std::ops::Bound::Unbounded)).next()
        } else {
            self.tool_results.range(..line).next_back()
        };
        self.tool_selected = Some(next.map_or(line, |(&at, _)| at));
        self.focus_tool = true;
    }

    fn clear_log(&mut self) {
        self.reads.cancel();
        self.log.clear();
        self.layout = scrollback::LayoutCache::default();
        self.receipt_lines.clear();
        self.tool_results.clear();
        self.tool_selected = None;
        self.focus_tool = false;
    }

    /// A turn is under way, whether this window started it or joined it.
    ///
    /// The clocks start now and not when the turn did: what they answer is
    /// "has it stopped", and a window that has been watching for four seconds
    /// cannot say more than that.
    fn began(&mut self) {
        crate::notify::status(crate::notify::Status::Working);
        self.saw_model_text = false;
        self.busy = true;
        self.since = Some(std::time::Instant::now());
        self.step = None;
        self.heard = self.since;
        self.asked_if_alive = false;
        self.working = None;
        self.waiting_for = None;
    }

    /// A turn is over, however it ended.
    ///
    /// The window stops waiting and forgets where to send answers, so a key
    /// pressed afterwards is not sent into a turn that has ended. And whatever
    /// the turn was waiting for goes with it, which is the part `^c` left
    /// behind: an approval on screen takes the whole keyboard and answers
    /// nobody, so the window reads as frozen, and a question on screen captures
    /// Enter, so nothing can be sent. Said rather than done silently — a
    /// question that vanishes unexplained is its own confusion.
    fn ended(&mut self) {
        self.busy = false;
        self.remote = None;
        self.turn_id = None;
        self.private.clear();
        let waiting = self.pending.take().is_some() || self.asking.take().is_some();
        if waiting {
            self.push("stat", "  the turn ended, so what it was waiting for is gone");
        }
    }

    /// Whether this window has been drawing `working…` long enough to be worth
    /// asking the daemon whether there is still a turn behind it.
    ///
    /// Only a turn the daemon is running can be asked about — a turn this
    /// process runs itself cannot get lost on the way here — and only once per
    /// silence, so a slow model is asked about once rather than sixteen times a
    /// second.
    fn worth_asking_if_alive(&self, patience: std::time::Duration) -> bool {
        self.busy
            && !self.asked_if_alive
            && self.remote.is_some()
            && self.session.is_some()
            && self.heard.is_some_and(|at| at.elapsed() > patience)
    }

    /// The tool the turn is in the middle of, read from the log the person is
    /// looking at: a call is written when it starts and gains its mark when it
    /// ends, so the last line answers it without a second place to keep it.
    fn running(&self) -> Option<&str> {
        let (kind, line) = self.log.last()?;
        let done = line.ends_with('✓') || line.ends_with('✗');
        (*kind == "tool" && !done).then(|| line.trim().trim_start_matches("· "))
    }

    /// Silence, named — after half a minute of it, and not before, because a
    /// pause between tokens is ordinary and a caption that cries wolf is one
    /// more thing to ignore.
    fn silence(&self, patience: std::time::Duration) -> String {
        match self.heard.map(|at| at.elapsed()).filter(|d| *d >= QUIET) {
            Some(quiet) => waiting_on(quiet, self.running(), patience, self.working.as_deref()),
            None => String::new(),
        }
    }

    /// Scrollback, not the record: the session holds every word of this and the
    /// Sessions tab reads it back, so an afternoon of turns need not sit in
    /// memory to stay recoverable.
    fn trim(&mut self) {
        let mut total: usize = self.log.iter().map(|(_, body)| body.len()).sum();
        let mut removed = 0;
        for (_, body) in self.log.iter().take(self.log.len().saturating_sub(1)) {
            if total <= MAX_SCROLLBACK {
                break;
            }
            total -= body.len();
            removed += 1;
        }
        if removed > 0 {
            self.log.drain(..removed);
            self.layout.remove_prefix(removed);
            self.receipt_lines = std::mem::take(&mut self.receipt_lines)
                .into_iter()
                .filter_map(|(line, notice)| line.checked_sub(removed).map(|line| (line, notice)))
                .collect();
            self.tool_results = std::mem::take(&mut self.tool_results)
                .into_iter()
                .filter_map(|(line, source)| line.checked_sub(removed).map(|line| (line, source)))
                .collect();
            self.tool_selected = self.tool_selected.and_then(|line| line.checked_sub(removed));
        }
    }
}

/// How many typed prompts are kept between windows. The plain chat keeps its
/// own with rustyline in the same file; this is the ceiling either way, and
/// what accumulates without one is a file that grows a line per prompt for as
/// long as the agent is used.
const PROMPTS_KEPT: usize = 200;

/// What was typed in earlier windows, oldest first.
///
/// The same file the plain chat's history goes in: it is one person on one
/// machine, and an up-arrow that knows what they typed in `rook chat` and not
/// what they typed in `rook tui` is two histories of one conversation.
fn remembered_prompts() -> Vec<String> {
    let path = rook_core::paths::home().join("history");
    let Ok(text) = std::fs::read_to_string(&path) else { return Vec::new() };
    let all: Vec<&str> = text.lines().map(str::trim).filter(|line| !line.is_empty()).collect();
    let kept: Vec<String> = all.iter().rev().take(PROMPTS_KEPT).rev().map(|l| l.to_string()).collect();
    // Trimmed where it is read rather than where it is written: appending is
    // one line and rewriting the file is not something to do per prompt.
    if all.len() > PROMPTS_KEPT * 2 {
        let _ = std::fs::write(&path, kept.join("\n") + "\n");
    }
    kept
}

/// One more line in that file. Appended as it is typed, because a window that
/// is killed rather than closed still typed it.
fn remember_prompt(prompt: &str) {
    use std::io::Write;
    let path = rook_core::paths::home().join("history");
    if let Ok(mut file) = std::fs::OpenOptions::new().create(true).append(true).open(path) {
        let _ = writeln!(file, "{prompt}");
    }
}

/// Long enough that an ordinary pause between tokens says nothing, short
/// enough to answer "has it stopped?" before anyone reaches for ctrl-c.
const QUIET: std::time::Duration = std::time::Duration::from_secs(30);

/// About a screenful of history a thousand times over. Past this the older part
/// is in the store and nowhere else, which is where it was going anyway.
const MAX_SCROLLBACK: usize = 1 << 20;

struct App {
    bindings: Bindings,
    /// Where the browsing tabs read from: this process's own store, or a
    /// running `rookd` holding it. A second window on a second project is the
    /// ordinary case, and it used to be an error message.
    source: crate::source::Source,
    runtime: tokio::runtime::Runtime,
    chat: Chat,
    stop_retry: Option<stop_retry::Journal>,
    tasks: tasks::Tasks,
    mcp: mcp::Connections,
    asides: asides::Asides,
    queue: queue::Queue,
    editor: Option<editor::Picker>,
    /// Whether this window is taking the mouse, and so whether the terminal's
    /// own selection works.
    ///
    /// Both are wanted and only one can be had: capture is how the wheel
    /// scrolls back through what the agent said, and while it is on the
    /// terminal never sees the drag that selects a line to copy. Every terminal
    /// offers a modifier to get past it and no two agree on which — so this is
    /// a key instead, and the footer says which of the two you currently have.
    mouse: bool,
    /// Whether the terminal agreed to tell Shift+Enter from Enter. Carried
    /// rather than asked again, because what the help names has to be what the
    /// window will actually receive, and the request is made once at startup.
    shift_enter: bool,
    /// Every file in the workspace, walked when a mention starts and kept until
    /// it ends. Walking per keystroke would be twenty thousand files sixty
    /// times a second to narrow a list already in hand; walking once per
    /// mention also means a file written during the turn is picked up by the
    /// next `@` rather than never.
    files_here: Option<Vec<String>>,
    events: mpsc::UnboundedReceiver<TurnEvent>,
    to_loop: mpsc::UnboundedSender<TurnEvent>,
    connection_epoch: u64,
    approver: Arc<ChannelApprover>,
    asker: Arc<ChannelAsker>,
    /// The same state the chat REPL keeps, so the slash commands are one
    /// implementation rather than two that drift.
    shared: crate::chat::Session,
    history: history::History,
    preset_items: Vec<serde_json::Value>,
    preset_state: ListState,
    context: context::ContextPane,
    extension_changes: Option<tokio::sync::watch::Receiver<u64>>,
    /// Source boundary of the model draft currently offered for review.
    summary_boundary: Option<(u128, u128, u64)>,
    turn: Option<tokio::task::JoinHandle<()>>,
    /// `None` is the ordinary state: the conversation, whole.
    overlay: Option<Overlay>,
    /// What is typed into the palette, and where the cursor sits in its list.
    palette: Typing,
    palette_at: usize,
    /// The model this window talks to, for the footer. Read once: a file read
    /// per sixty-millisecond tick is a file read per frame.
    model: String,
    /// How many files a walk of the workspace may look at, from the same
    /// setting that caps the search tool's looking. Read once, for the reason
    /// above.
    most_files: usize,
    /// Effective model window, refreshed by the engine after discovery.
    context_window: usize,
    /// How long a stream may say nothing before the turn gives up on it.
    ///
    /// Shown beside the silence, because a wait with no end named reads as no
    /// end: on a local model a large context is minutes of prompt processing
    /// before the first token, and `nothing from the model for 12m` alone
    /// cannot be told from a turn that will sit there forever. With the
    /// deadline beside it, the same line says the wait is bounded and when.
    patience: std::time::Duration,
    sessions: Vec<SessionSummary>,
    switch_read: recall::SwitchRead,
    refresh: refresh::Refresh,
    session_rows: Vec<rook_core::session_list::Row>,
    session_state: ListState,
    expanded_sessions: bool,
    waiting: attention::Waiting,
    compact_state: ListState,
    /// The newest bounded calls, with what they were given and what came back.
    /// Read from the log so a window attached mid-turn sees earlier calls too.
    calls: Vec<Call>,
    calls_session: Option<u128>,
    calls_older: bool,
    calls_error: Option<String>,
    call_state: ListState,
    transcript: Vec<TranscriptEntry>,
    /// What the selected session was for and what it did, which is usually why
    /// its transcript is being read at all.
    selected: Option<Selected>,
    transcript_scroll: PanelScroll,
    facts: Vec<rook_core::Fact>,
    fact_state: ListState,
    adding: Option<Adding>,
    /// The last fact forgotten here, so `u` puts it back: a `d` on the wrong
    /// row is otherwise a version of memory nobody meant to write.
    forgotten: Option<rook_core::Fact>,
    /// What the last write did, said on the pane it changed. The footer is
    /// twenty-odd columns by the time the keys and the settings have had
    /// theirs, which is not enough to name a fact.
    fact_note: String,
    skills: Vec<SkillCard>,
    skill_state: ListState,
    /// Every captured version of the selected skill, newest first. Loaded with
    /// the selection, as a session's transcript is: it is what makes a
    /// rollback something you can see before you ask for it.
    skill_versions: Vec<rook_core::SkillVersionRecord>,
    /// What the last skill action did, said on the pane it changed.
    skill_note: String,
    /// Named snapshots of the workspace: what `checkpoint create` takes and
    /// what `checkpoint restore` puts back, which were a terminal away.
    checkpoints: Vec<(String, String)>,
    checkpoint_state: ListState,
    /// A checkpoint being named, when one is.
    naming: Option<Typing>,
    /// A restore waiting for a yes. It writes over the workspace, which is the
    /// one thing here worth asking about twice.
    restoring: Option<(String, String)>,
    checkpoint_note: String,
    /// The documentation gathered here, and the set under the cursor read out.
    /// A copy nobody can see is one nobody trusts — and the question a person
    /// actually has about it is which pages it was made from.
    docs: Vec<rook_core::docs::Kept>,
    docs_state: ListState,
    doc_set: Option<rook_core::DocSet>,
    docs_note: String,
    /// The endpoints this window can switch between: from `[models]` where it
    /// holds the store, and from what the daemon says it has where it does not.
    endpoints: Vec<String>,
    endpoint_state: ListState,
    checklist: checklist::Pane,
    picker: picker::Picker,
    /// What each said when it was last asked, by name. Empty until somebody
    /// asks: asking is a request per endpoint, and the panes are redrawn on a
    /// sixty-millisecond tick — a list that probed four machines every time it
    /// was drawn would be one nobody could leave open.
    endpoint_says: std::collections::HashMap<String, rook_core::models::Answered>,
    endpoint_note: String,
    /// Said once. A line repeated on every refresh is one nobody reads twice.
    asked_which: bool,
    objects: Vec<(String, String, u64, u64)>,
    stats: Option<StoreStats>,
    status: String,
    quit: bool,
}

impl Drop for App {
    fn drop(&mut self) {
        if let Some(turn) = self.turn.take() {
            turn.abort();
        }
        self.asides.close();
        self.mcp.close();
        if self.source.here().is_some() {
            // Windows pipe reads can outlive cancelled tasks until the stdio
            // child exits. Close its owner before dropping the runtime. Keep
            // remote HTTP cleanup bounded as well.
            self.runtime.block_on(async {
                let _ = tokio::time::timeout(Duration::from_secs(5), self.shared.mcp.shutdown()).await;
            });
        }
    }
}

impl App {
    fn new(source: crate::source::Source, runtime: tokio::runtime::Runtime, yes: bool) -> Self {
        let extension_changes = source.here().map(|r| r.extension_ui_changes());
        let (to_loop, events) = mpsc::unbounded_channel();
        let (requests, mut incoming) = mpsc::unbounded_channel::<ApprovalRequest>();

        let relay = to_loop.clone();
        runtime.spawn(async move {
            while let Some(request) = incoming.recv().await {
                if relay.send(TurnEvent::Approval(request)).is_err() {
                    break;
                }
            }
        });

        let (questions, mut asked) = mpsc::unbounded_channel::<AskRequest>();
        let relay = to_loop.clone();
        runtime.spawn(async move {
            while let Some(request) = asked.recv().await {
                if relay.send(TurnEvent::Ask(request)).is_err() {
                    break;
                }
            }
        });

        let (private_tx, mut private_rx) = mpsc::unbounded_channel();
        let relay = to_loop.clone();
        runtime.spawn(async move {
            while let Some(prompt) = private_rx.recv().await {
                if relay.send(TurnEvent::Secret(prompt)).is_err() {
                    break;
                }
            }
        });

        let config = config_seen_by(source.here().map(|r| &**r), rook_core::paths::config_file());
        let workspace = source.workspace().to_path_buf();
        // Connected only where turns run here: a routed window's tools are the
        // daemon's, and spawning a second copy of every server to leave them
        // idle is a cost with nothing on the other side of it.
        let (mcp, startup) = match source.here() {
            Some(rook) => {
                let servers: Vec<_> = rook.mcp_servers().map(|s| s.for_workspace(&rook.workspace)).collect();
                let (session, startup) = rook_core::McpSession::start(
                    &servers,
                    rook.config.proxy.for_mcp(),
                    rook.config.mcp_connections,
                );
                (session, Some(startup))
            }
            None => (Arc::new(rook_core::McpSession::default()), None),
        };
        let patience = config.agent.answer_timeout();

        let tasks = tasks::Tasks::new(&source, &runtime, &config.work);
        let history = history::History::new(&source);
        let refresh = refresh::Refresh::new(&source);
        let context = context::ContextPane::default();
        let queue = queue::Queue::new(&source, config.work.max_message_bytes);
        let (stop_retry, stop_retry_error) = if source.daemon_base().is_some() {
            match stop_retry::Journal::new(rook_core::paths::home(), &workspace) {
                Ok(journal) => (Some(journal), None),
                Err(error) => (None, Some(error)),
            }
        } else {
            (None, None)
        };
        let mcp_controls = mcp::Connections::new(&source, &runtime, mcp.clone(), startup);
        let (bindings, binding_error) = match config.tui.bindings() {
            Ok(bindings) => (bindings, None),
            Err(errors) => (
                rook_core::keybindings::Settings::default()
                    .bindings()
                    .expect("built-in keybindings have no conflicts"),
                Some(errors.join("; ")),
            ),
        };
        let mut app = Self {
            extension_changes,
            bindings,
            mcp: mcp_controls,
            asides: asides::Asides::default(),
            queue,
            tasks,
            history,
            preset_items: Vec::new(),
            preset_state: ListState::default(),
            context,
            summary_boundary: None,
            editor: None,
            runtime,
            chat: Chat {
                input: Typing { edits: draft::History::new(&config.tui), ..Default::default() },
                history: remembered_prompts(),
                ..Chat::default()
            },
            stop_retry,
            files_here: None,
            most_files: config.sandbox.max_files_searched,
            // Only when the window is configured. Otherwise it is the
            // provider's to report, and a share of a guess is worse than no
            // share at all.
            context_window: config.agent.context_window.unwrap_or(0),
            patience: config.agent.stream_idle(),
            events,
            to_loop,
            connection_epoch: 0,
            approver: Arc::new(ChannelApprover::new(requests, patience, config.user_input)),
            asker: Arc::new(
                ChannelAsker::new(questions, config.agent.decide_alone_after(), config.user_input)
                    .with_private_input(Arc::new(rook_tools::private_input::PrivateInput::new(
                        private_tx,
                        config.agent.decide_alone_after(),
                        config.user_input,
                    ))),
            ),
            shared: crate::chat::Session {
                output: Default::default(),
                policy: rook_core::agent::policy_for(&config),
                effort: std::cell::Cell::new(config.agent.effort()),
                model: std::cell::RefCell::new(None),
                servers: rook_core::agent::servers_for(&config, &workspace),
                jobs: rook_core::agent::jobs_for(&config),
                interjections: Default::default(),
                // Connected once: every turn would otherwise spawn each server,
                // wait out its handshake and kill it again.
                mcp,
                yes,
            },
            source,
            // Enabled by `run` before this window draws; a window that could
            // not take the mouse says so by leaving this false, and the footer
            // then offers nothing to toggle.
            mouse: false,
            shift_enter: false,
            turn: None,
            overlay: None,
            palette: Typing::default(),
            palette_at: 0,
            model: config.agent.model.clone(),
            sessions: Vec::new(),
            switch_read: Default::default(),
            refresh,
            session_rows: Vec::new(),
            session_state: ListState::default(),
            expanded_sessions: false,
            waiting: Default::default(),
            compact_state: ListState::default(),
            calls: Vec::new(),
            calls_session: None,
            calls_older: false,
            calls_error: None,
            call_state: ListState::default(),
            transcript: Vec::new(),
            selected: None,
            transcript_scroll: PanelScroll::default(),
            facts: Vec::new(),
            fact_state: ListState::default(),
            adding: None,
            forgotten: None,
            fact_note: String::new(),
            skills: Vec::new(),
            skill_state: ListState::default(),
            skill_versions: Vec::new(),
            skill_note: String::new(),
            checkpoints: Vec::new(),
            docs: Vec::new(),
            endpoints: Vec::new(),
            endpoint_state: ListState::default(),
            checklist: checklist::Pane::default(),
            picker: picker::Picker::default(),
            endpoint_says: std::collections::HashMap::new(),
            endpoint_note: String::new(),
            asked_which: false,
            docs_state: ListState::default(),
            doc_set: None,
            docs_note: String::new(),
            checkpoint_state: ListState::default(),
            naming: None,
            restoring: None,
            checkpoint_note: String::new(),
            objects: Vec::new(),
            stats: None,
            status: String::new(),
            quit: false,
        };
        app.reload();
        if app.shared.mcp.pending_connections() != 0 {
            app.chat.push("stat", "MCP servers are connecting. Drafts and commands are available; send your message when startup finishes.");
        }
        if let Some(error) = binding_error {
            app.chat.push("err", &format!("Invalid TUI settings; using default keys: {error}"));
        }
        if let Some(error) = stop_retry_error {
            app.chat.push("err", &format!("Stop retry cannot survive window close: {error}"));
        }
        app
    }

    fn refresh_scope(&self) -> refresh::Scope {
        refresh::Scope {
            backend: refresh::Backend::of(&self.source),
            workspace: self.source.workspace().to_path_buf(),
            live: self.chat.session,
            session: self
                .session_state
                .selected()
                .and_then(|i| self.sessions.get(i))
                .map(|s| s.meta.id)
                .or(self.chat.session),
            skill: self.selected_skill(),
            docs: self
                .docs_state
                .selected()
                .and_then(|i| self.docs.get(i))
                .map(|d| (d.topic.clone(), d.version.clone())),
        }
    }

    fn reload(&mut self) {
        if self.calls_session != self.chat.session {
            self.calls.clear();
            self.calls_older = false;
            self.calls_error = None;
            self.call_state.select(None);
            self.calls_session = self.chat.session;
        }
        self.refresh.request(refresh::Query {
            scope: self.refresh_scope(),
            selected: self.session_state.selected().and_then(|i| self.sessions.get(i)).cloned(),
        });
    }

    fn poll_refresh(&mut self) {
        let Some(snapshot) = self.refresh.poll() else { return };
        self.apply_refresh(snapshot);
    }

    fn apply_refresh(&mut self, snapshot: refresh::Snapshot) {
        if snapshot.scope != self.refresh_scope() {
            self.reload();
            return;
        }
        let mut errors = Vec::new();
        let fact_id = self.fact_state.selected().and_then(|i| self.facts.get(i)).map(|f| f.id.clone());
        let checkpoint = self.checkpoint_state.selected().and_then(|i| self.checkpoints.get(i)).cloned();
        let call = self.call_state.selected().and_then(|i| self.calls.get(i)).map(|c| c.seq);
        macro_rules! apply {
            ($value:expr, $name:literal, $field:expr) => {
                match $value {
                    Ok(value) => $field = value,
                    Err(error) => errors.push(format!("{}: {error}", $name)),
                }
            };
        }
        let selected_id = snapshot.selected.as_ref().map(|s| s.meta.id);
        match snapshot.sessions {
            Ok(sessions) => {
                self.session_rows = rook_core::session_list::rows(&sessions);
                self.sessions = self.session_rows.iter().map(|row| sessions[row.index].clone()).collect();
                self.session_state
                    .select(selected_id.and_then(|id| self.sessions.iter().position(|s| s.meta.id == id)));
            }
            Err(error) => errors.push(format!("sessions: {error}")),
        }
        apply!(snapshot.skills, "skills", self.skills);
        apply!(snapshot.facts, "memory", self.facts);
        self.fact_state.select(fact_id.and_then(|id| self.facts.iter().position(|f| f.id == id)));
        apply!(snapshot.stats.map(Some), "store stats", self.stats);
        apply!(snapshot.checkpoints, "checkpoints", self.checkpoints);
        self.checkpoint_state
            .select(checkpoint.and_then(|key| self.checkpoints.iter().position(|c| *c == key)));
        apply!(snapshot.docs, "documentation", self.docs);
        match snapshot.objects {
            Ok(rows) => {
                self.objects =
                    rows.into_iter().map(|r| (r.short, r.kind, r.size_raw, r.size_stored)).collect()
            }
            Err(error) => errors.push(format!("objects: {error}")),
        }
        if let Some(endpoints) = snapshot.endpoints {
            match endpoints {
                Ok(names) => self.replace_aliases(names),
                Err(error) => errors.push(format!("models: {error}")),
            }
        }
        if !self.asked_which && self.shared.model.borrow().is_none() {
            self.asked_which = true;
            if let Ok(Some(named)) = &snapshot.unchosen {
                self.endpoint_note = "nobody has chosen one yet".into();
                self.chat.push(
                    "stat",
                    &format!(
                        "no model is chosen - {} models, or `/model {}`",
                        keys::hint(&self.bindings, Action::Palette),
                        named.first().map(String::as_str).unwrap_or("<name>")
                    ),
                );
            }
        }
        if let Err(error) = snapshot.unchosen {
            errors.push(format!("model choice: {error}"));
        }
        if selected_id != snapshot.scope.session {
            self.transcript.clear();
            self.selected = None;
            self.transcript_scroll = PanelScroll::default();
        }
        if let Some(transcript) = snapshot.transcript {
            apply!(transcript, "transcript", self.transcript);
        }
        if let Some(meta) = snapshot.selected {
            match snapshot.changes {
                Some(Ok(changes)) => {
                    self.selected = Some(Selected { goal: meta.goal, forked_at: meta.forked_at, changes })
                }
                Some(Err(error)) => errors.push(format!("session changes: {error}")),
                None => {}
            }
        }
        if let Some((name, versions)) = snapshot.versions {
            if snapshot.scope.skill.as_ref() != Some(&name) {
                self.skill_versions.clear();
            }
            self.skill_state.select(self.skills.iter().position(|s| s.name == name));
            apply!(versions, "skill versions", self.skill_versions);
        } else if self.skills.is_empty() {
            self.skill_versions.clear();
        }
        if let Some((key, set)) = snapshot.doc_set {
            if snapshot.scope.docs.as_ref() != Some(&key) {
                self.doc_set = None;
            }
            self.docs_state.select(
                self.docs
                    .iter()
                    .position(|d| (d.topic.as_str(), d.version.as_str()) == (key.0.as_str(), key.1.as_str())),
            );
            apply!(set, "documentation pages", self.doc_set);
        } else if self.docs.is_empty() {
            self.doc_set = None;
        }
        if let Some(calls) = snapshot.calls {
            match calls {
                Ok((calls, older)) => {
                    self.calls = calls;
                    self.call_state.select(call.and_then(|seq| self.calls.iter().position(|c| c.seq == seq)));
                    self.calls_older = older;
                    self.calls_error = None;
                }
                Err(error) => {
                    self.calls_error = Some(error.clone());
                    errors.push(format!("calls: {error}"));
                }
            }
        }
        fn clamp(state: &mut ListState, len: usize) {
            state.select((len > 0).then(|| state.selected().unwrap_or(0).min(len.saturating_sub(1))));
        }
        clamp(&mut self.fact_state, self.facts.len());
        clamp(&mut self.skill_state, self.skills.len());
        clamp(&mut self.docs_state, self.docs.len());
        clamp(&mut self.call_state, self.calls.len());
        clamp(&mut self.checkpoint_state, self.checkpoints.len());
        clamp(&mut self.endpoint_state, self.endpoints.len());
        self.refresh.note = if errors.is_empty() {
            format!(
                "{} sessions; {} skills; {} on disk",
                self.sessions.len(),
                self.skills.len(),
                self.stats.as_ref().map(|s| fmt::bytes(s.disk_bytes())).unwrap_or_default()
            )
        } else {
            rook_llm::truncate(
                &format!("refresh failed (previous data retained): {}", errors.join("; ")),
                1024,
            )
        };
        if !errors.is_empty() {
            self.chat.push("err", &self.refresh.note);
        }
    }

    /// Schedule selection details without doing IO on the input thread.
    fn load_versions(&mut self) {
        self.skill_versions.clear();
        self.reload();
    }

    fn selected_skill(&self) -> Option<String> {
        self.skill_state.selected().and_then(|at| self.skills.get(at)).map(|card| card.name.clone())
    }

    /// The calls this conversation made, newest first, paired with their
    /// results.
    ///
    /// Paired by order within a tool name, which is the same rule every front
    /// end uses: a result carries only the name, and a turn that reads two files
    /// at once produces two `read_file` results that are told apart by nothing
    /// else. Read from the log rather than accumulated as the turn streams,
    /// because a window that attached to a daemon mid-turn never saw the
    /// earlier calls and the log has them all.
    fn load_calls(&mut self) {
        self.reload();
    }

    fn load_transcript(&mut self) {
        self.transcript.clear();
        self.selected = None;
        self.transcript_scroll = PanelScroll::default();
        self.reload();
    }

    fn run(mut self, terminal: &mut DefaultTerminal) -> Result<()> {
        while !self.quit {
            terminal.draw(|f| self.draw(f))?;
            self.drain_turn_events();
            self.poll_refresh();
            if self.source.here().is_some()
                && let Some(input) = self.asker.private_input()
            {
                self.chat.private.retain(|draft| input.accepts(&draft.prompt.id, &draft.prompt.session));
            }
            crate::notify::inputs(
                self.chat.pending.is_some(),
                self.chat.asking.is_some(),
                !self.chat.private.is_empty(),
            );
            self.tasks.poll();
            self.poll_models();
            self.poll_attention();
            if self.overlay == Some(Overlay::Context) {
                self.context.poll(&self.source, self.connection_epoch, self.chat.session);
            }
            if self.overlay == Some(Overlay::Checklist) {
                self.checklist.poll(&self.source, self.connection_epoch, self.chat.session);
            }
            self.history.poll();
            if let Some(result) = self.history.take_recall() {
                self.chat.push("stat", &result);
            }
            if let Some(owner) = self.history.take_diff_ready()
                && self.chat.session == Some(owner)
            {
                self.overlay = Some(Overlay::History);
            }
            if let Some(result) = self.history.take_worktree() {
                self.chat.push("stat", &result);
            }
            if let Some(notice) = self.history.take_saved_summary() {
                self.chat.push("stat", &notice);
            }
            if let Some(result) = self.history.take_export() {
                match result {
                    Ok((path, report)) => self.chat.push(
                        "stat",
                        &format!(
                            "Saved {} event(s) to {} ({} shortened bodies).",
                            report.events,
                            path.display(),
                            report.shortened
                        ),
                    ),
                    Err(error) => self.chat.push("err", &format!("HTML export failed: {error}")),
                }
            }
            if let Some((target, result)) = self.history.take_suggestion() {
                match result {
                    Ok(draft) => {
                        let source = rook_store::parse_session_id(&draft.source_session);
                        if source == self.chat.session {
                            self.summary_boundary =
                                source.map(|source| (source, target, draft.source_through));
                            self.chat.push("stat", &format!("{}\n\nReview and edit this draft, then use /summary {} <reviewed text>. The source boundary is pinned until a newer draft replaces it.", draft.text, rook_store::format_session_id(target)));
                        } else {
                            self.chat.push("stat", "Summary suggestion finished for a conversation no longer open; request it again from the source branch.");
                        }
                    }
                    Err(error) => self.chat.push("err", &format!("Summary suggestion failed: {error}")),
                }
            }
            self.poll_asides();
            if let Some(notice) = self.mcp.poll() {
                self.chat.push("stat", &notice);
            }
            if let Some(text) = self.queue.poll(self.chat.session) {
                self.chat.input.append_withdrawn(&text);
                if self.overlay == Some(Overlay::Queue) {
                    self.overlay = None;
                }
                self.chat.push("stat", "Message withdrawn and appended to draft; it has not been sent.");
            }
            if let Some(status) = self.queue.take_status() {
                self.chat.push("err", &status);
            }
            if let Some((receipt, text)) = self.queue.take_notice() {
                self.queue.invalidate_preview();
                self.chat.receipt_notice(receipt, &text);
            }
            self.apply_history_actions();
            if let Some(renamed) = self.history.take_renamed()
                && let Some(id) = rook_store::parse_session_id(&renamed.id)
                && let Some(saved) = self.sessions.iter_mut().find(|saved| saved.meta.id == id)
            {
                saved.meta.title = renamed.title;
            }
            self.still_running();
            self.queue
                .sync_preview(self.chat.session, self.chat.busy && self.overlay != Some(Overlay::Queue));
            // Poll rather than block: a streaming turn has to keep redrawing
            // even while nobody is typing.
            self.drain_input(&mut crate::paste::Terminal)?;
            if self.editor.as_ref().is_some_and(|picker| picker.launch) {
                self.edit_draft(terminal)?;
            }
        }
        if let Some(turn) = self.turn.take() {
            turn.abort();
        }
        Ok(())
    }

    fn edit_draft(&mut self, terminal: &mut DefaultTerminal) -> Result<()> {
        let picker = self.editor.take().expect("editor selected");
        let draft = self.chat.input.as_str().to_owned();
        let workspace = self.source.workspace().to_path_buf();
        let result = editor::edit(
            &picker.editors[picker.at],
            &draft,
            &workspace,
            self.mouse,
            self.shift_enter,
            || {
                // Streaming continues while the editor owns stdin. Keep draining
                // its events so an open editor cannot grow the channel forever.
                self.drain_turn_events();
                self.tasks.poll();
            },
        );
        // Rebuild the full viewport, including a resize made in the editor.
        // `clear()` asks the terminal for its cursor position, which some
        // terminals (and bare PTYs) cannot report. We will place it ourselves.
        terminal.resize(terminal.size()?.into())?;
        match result {
            Ok((text, warning)) => {
                self.chat.input.set(&text);
                self.chat.recalled = None;
                self.files_here = None;
                self.status = "draft updated; Enter sends".into();
                if let Some(warning) = warning {
                    self.chat.push("stat", &warning);
                }
            }
            Err(error) => {
                self.status = "editor failed; draft unchanged".into();
                self.chat.push("stat", &format!("{error:#}"));
            }
        }
        Ok(())
    }

    /// One event from the terminal, given its turn.
    ///
    /// A key is not taken alone: the keys queued behind it are read with it,
    /// because on Windows a paste arrives as keystrokes and only the run of
    /// them says so — `paste` has the reasoning. Typing comes back as the keys
    /// it was, in order.
    // Amortize rendering over queued events without waiting to fill a batch.
    fn drain_input(&mut self, input: &mut impl crate::paste::Keys) -> Result<()> {
        // Keep polling input between stream batches without paying a full
        // idle tick for each batch while model output is already waiting.
        let wait = if self.events.is_empty() { TICK } else { Duration::ZERO };
        let Some(mut event) = input.next(wait)? else { return Ok(()) };
        let start = input.now();
        for index in 0..128 {
            self.on_event(event)?;
            if self.quit
                || self.editor.as_ref().is_some_and(|p| p.launch)
                || index == 127
                || input.now().duration_since(start) >= Duration::from_millis(8)
            {
                break;
            }
            let Some(next) = input.next(Duration::ZERO)? else { break };
            event = next;
        }
        Ok(())
    }

    fn on_event(&mut self, event: Event) -> Result<()> {
        match event {
            Event::Key(key) if key.kind == KeyEventKind::Press => {
                let gathered = crate::paste::gather(key, &mut crate::paste::Terminal)?;
                match gathered.burst {
                    crate::paste::Burst::Paste(text) => self.on_paste(&text),
                    crate::paste::Burst::Keys(keys) => keys.into_iter().for_each(|key| self.on_key(key)),
                }
                // Whatever else arrived while the keys were being read — the
                // wheel, a resize — still gets its turn. None of it is a key
                // press, so this does not gather again.
                for event in gathered.then {
                    self.on_event(event)?;
                }
            }
            Event::Paste(text) => self.on_paste(&text),
            Event::Mouse(mouse) => self.on_scroll(mouse.kind),
            _ => {}
        }
        Ok(())
    }

    /// Aborting drops the loop's future, which is how the chat REPL cancels
    /// too. Whatever it had already logged stays in the session, so a stopped
    /// turn is still readable — and the note says why it ends where it does.
    fn stop(&mut self, turn: tokio::task::JoinHandle<()>) {
        crate::notify::attention();
        turn.abort();
        // Only where the store is here: a routed window does not run the turn
        // it is stopping, and the daemon writes its own note.
        if let (Some(session), Some(rook)) = (self.chat.session, self.source.here()) {
            rook.log(session, rook_store::EventKind::Note, "interrupted", "the user stopped this turn").ok();
        }
        crate::notify::status(crate::notify::Status::Idle);
        self.chat.push("stat", "[stopped]");
        self.chat.ended();
        self.status = "turn stopped".into();
    }

    /// How long the turn will wait for the model before giving up, which is not
    /// the number in the config once there is a context to read.
    ///
    /// A model cannot answer until it has read the prompt, so the wait for a
    /// first token grows with the prompt — and a footer quoting the configured
    /// patience over a turn that will wait far longer is the same lie as the
    /// one that quoted ninety seconds over a turn waiting twenty minutes, told
    /// the other way round. The same function the provider uses, so the two
    /// cannot drift; before the first reply there is no size to ask about and
    /// the configured number is the whole answer.
    fn waiting_for(&self) -> std::time::Duration {
        const BYTES_A_TOKEN: usize = 4;
        // What the turn says, where it has said it: it knows the prompt to the
        // byte and this side is estimating from the last reply's count.
        if let Some(said) = self.chat.waiting_for {
            return said;
        }
        rook_llm::first_token_patience(self.patience, self.chat.carried as usize * BYTES_A_TOKEN)
    }

    /// Asks the daemon whether the turn this window is drawing is still
    /// running — once, after a silence longer than the turn itself would wait
    /// for the model.
    ///
    /// A window is told when a turn ends and should not have to ask. But being
    /// told is one message, and one message can be lost: a turn's ending was
    /// put in a queue and the task that emptied the queue was aborted in the
    /// same breath, so a window that had streamed eleven minutes of work went
    /// on drawing `working…` over a turn the daemon had already finished. That
    /// particular race is fixed. Asking is for the next one, because the
    /// failure it produces — patience — is the one a person cannot tell from
    /// the thing working.
    fn still_running(&mut self) {
        if !self.chat.worth_asking_if_alive(self.waiting_for()) {
            return;
        }
        let (Some(remote), Some(session)) = (self.chat.remote.clone(), self.chat.session) else {
            return;
        };
        self.chat.asked_if_alive = true;
        // A send that fails is the answer: the connection carrying this turn is
        // gone, so nothing will ever arrive on it and no question can be put to
        // it either. Without this the window asked into a closed channel and
        // went on drawing `working…` — which is the failure this whole check
        // exists to end, reached by a different road.
        if remote.send(ClientMessage::Attach { session: rook_store::format_session_id(session) }).is_err() {
            self.chat.push(
                "err",
                &format!(
                    "[lost the connection to the daemon — it may have been restarted, and this turn \
                 may still be running there. `{}` → sessions → this one rejoins it]",
                    keys::hint(&self.bindings, Action::Palette)
                ),
            );
            self.chat.ended();
        }
    }

    fn drain_turn_events(&mut self) {
        if self.extension_changes.as_mut().is_some_and(|r| {
            if r.has_changed().unwrap_or(false) {
                r.borrow_and_update();
                true
            } else {
                false
            }
        }) {
            self.refresh_extension_ui();
        }
        self.poll_chat_reads();
        let start = std::time::Instant::now();
        for index in 0..128 {
            if index > 0 && start.elapsed() >= Duration::from_millis(8) {
                break;
            }
            let Ok(event) = self.events.try_recv() else { break };
            self.chat.heard = Some(std::time::Instant::now());
            match event {
                TurnEvent::Started(id) => {
                    self.picker.initial = None;
                    self.chat.session = Some(id);
                    self.refresh_extension_ui();
                }
                TurnEvent::Effort(report) => self.chat.effort_report(report),
                TurnEvent::Text(text) => self.chat.push("text", &text),
                TurnEvent::FinalReply(text) => self.chat.final_reply(&text),
                TurnEvent::Reasoning(text) => self.chat.push("think", &text),
                TurnEvent::Tool { name, said } => self.chat.tool_started(&name, &said),
                TurnEvent::Agent(line) => self.chat.push("agent", &line),
                TurnEvent::FollowUp(id) => {
                    self.chat.began();
                    self.chat.push("stat", &format!("Starting follow-up {id}"));
                }
                TurnEvent::Working(said) => self.chat.working = Some(said),
                TurnEvent::Waiting(secs) => {
                    self.chat.waiting_for = Some(std::time::Duration::from_secs(secs))
                }
                TurnEvent::Heard(text, receipt) => {
                    if receipt.is_some() {
                        self.queue.invalidate_preview();
                    }
                    self.chat.taken_up(&text, receipt);
                }
                TurnEvent::Step(at, of) => self.chat.step = Some((at, of)),
                TurnEvent::ToolDone(name, failed, result_seq) => {
                    self.chat.tool_done(&name, failed, result_seq)
                }
                TurnEvent::Context { used, size } => {
                    self.chat.carried = used.min(u32::MAX as usize) as u32;
                    self.context_window = size;
                }
                TurnEvent::Spent { input, output, cached } => {
                    self.chat.spent = Some((input, output, cached));
                }
                TurnEvent::Approval(request) => {
                    crate::notify::status(crate::notify::Status::Permission);
                    crate::notify::attention();
                    self.chat.pending = Some(request);
                }
                TurnEvent::Ask(request) => {
                    crate::notify::status(crate::notify::Status::Question);
                    crate::notify::attention();
                    self.chat.asking = Some(Asking {
                        id: request.id,
                        questions: request.questions,
                        at: 0,
                        chosen: Vec::new(),
                    })
                }
                TurnEvent::Secret(prompt) => self.offer_private(prompt),
                TurnEvent::PrivateResult(epoch, session, status)
                    if epoch == self.connection_epoch && session == self.chat.session =>
                {
                    let status = status
                        .and_then(|s| serde_json::to_value(s).ok())
                        .and_then(|s| s.as_str().map(str::to_owned))
                        .unwrap_or_else(|| "not confirmed; inspect request status".into());
                    self.chat.push("stat", &format!("private request: {status}"));
                }
                TurnEvent::PrivateResult(..) => {}
                TurnEvent::Done(note) => {
                    crate::notify::status(crate::notify::Status::Done);
                    self.chat.push("stat", &note);
                    self.finished();
                }
                TurnEvent::NotSubmitted { message, prompt, attachments } => {
                    crate::notify::status(crate::notify::Status::Error);
                    self.chat.push("err", &format!("Prompt not sent: {message}"));
                    for text in self.shared.interjections.take() {
                        self.chat.push("err", &format!("Correction not sent: {text}"));
                    }
                    self.chat.unsent = Some(UnsentDraft { session: self.chat.session, prompt, attachments });
                    self.restore_unsent();
                    self.finished();
                }
                TurnEvent::Error(message) => {
                    crate::notify::status(crate::notify::Status::Error);
                    self.chat.push("err", &message);
                    self.finished();
                }
                TurnEvent::FromDaemon(epoch, frame) if epoch == self.connection_epoch => {
                    if let Ok(event) = serde_json::from_str::<ChatEvent>(&frame.text) {
                        self.heard_from_daemon(event);
                    }
                }
                TurnEvent::DaemonFailed(epoch, message) if epoch == self.connection_epoch => {
                    self.heard_from_daemon(ChatEvent::Failed { message });
                }
                TurnEvent::FromDaemon(..) | TurnEvent::DaemonFailed(..) => {}
            }
            // After the event has been read, not before: the answer to "is it
            // still running?" is one of these, and clearing the question first
            // would leave the answer looking like somebody else's.
            self.chat.asked_if_alive = false;
        }
    }

    /// What the daemon streams, in the words this window already draws.
    ///
    /// One arm per event rather than a translation into `TurnEvent`: the two
    /// sets are close but not the same, and a mapping that pretended otherwise
    /// would have to invent a `Started` for a session id that arrives as text.
    fn heard_from_daemon(&mut self, event: ChatEvent) {
        if let Some(joining) = self.chat.joining {
            match &event {
                ChatEvent::Attached { session, .. }
                    if rook_store::parse_session_id(session) == Some(joining) =>
                {
                    self.chat.joining = None;
                }
                ChatEvent::Failed { .. } | ChatEvent::Error { .. } => self.chat.joining = None,
                _ => return,
            }
        }
        crate::notify::event(&event);
        match event {
            ChatEvent::Activity { state } => {
                self.chat.push(if state.stalled { "err" } else { "stat" }, &state.describe());
            }
            ChatEvent::Inputs { approvals, questions } => {
                self.chat.pending = self.chat.pending.take().filter(|r| approvals.contains(&r.id));
                self.chat.asking = self.chat.asking.take().filter(|r| questions.contains(&r.id));
                self.chat.private.retain(|draft| questions.contains(&draft.prompt.id));
            }
            ChatEvent::Snapshot { session, running, truncated, approvals, questions } => {
                self.chat.private.clear();
                self.chat.goal_generation = None;
                self.chat.turn_id = None;
                self.chat.session = rook_store::parse_session_id(&session);
                self.chat.clear_log();
                self.chat.running_calls = Default::default();
                self.chat.scroll = 0;
                self.chat.spent = None;
                self.chat.carried = 0;
                self.chat.last_effort = None;
                self.chat.pending = self.chat.pending.take().filter(|r| approvals.contains(&r.id));
                self.chat.asking = self.chat.asking.take().filter(|r| questions.contains(&r.id));
                self.chat.began();
                self.chat.busy = running;
                if running {
                    self.flush_interjections();
                    self.chat.push("stat", "[joined a turn already running here]");
                } else {
                    self.chat.push("stat", "[nothing is running in this session]");
                }
                if truncated {
                    self.chat.push("stat", "[live view refreshed; saved conversation is in history]");
                }
            }
            ChatEvent::Started { session } => {
                self.chat.goal_generation = None;
                self.chat.turn_id = None;
                self.picker.initial = None;
                self.chat.prompt_retry.started(&session);
                self.chat.session = rook_store::parse_session_id(&session);
                self.flush_interjections();
            }
            // Joined a turn this window did not start. Said out loud: a window
            // that opens onto a session and finds it already working looks,
            // for a second, like a window answering something you did not ask.
            ChatEvent::Attached { session, running } => {
                self.chat.prompt_retry.bind_owner(&session);
                self.chat.goal_generation = None;
                self.chat.turn_id = None;
                self.chat.session = rook_store::parse_session_id(&session);
                if running {
                    self.flush_interjections();
                }
                // A window that asked because it had been drawing `working…`
                // over a long silence is answering a different question, and
                // only one of the two answers is news.
                let worried = self.chat.asked_if_alive && self.chat.busy;
                match (running, worried) {
                    (true, true) => {}
                    (false, true) => {
                        self.chat.push(
                            "stat",
                            "[this turn is over — the daemon has nothing running in this session. \
                             Its ending never reached this window, so what is above may be short of \
                             where it stopped; `session show` has the whole of it]",
                        );
                        self.chat.ended();
                    }
                    (true, false) => {
                        self.chat.push("stat", "[joined a turn already running here]");
                        self.chat.began();
                    }
                    (false, false) => self.chat.push("stat", "[nothing is running in this session]"),
                }
            }
            ChatEvent::Text { text } => self.chat.push("text", &text),
            ChatEvent::Goal { generation } => self.chat.goal_generation = generation,
            ChatEvent::Turn { id, prompt_id } => {
                if let Some(prompt_id) = prompt_id {
                    self.chat.prompt_retry.admitted(
                        &prompt_id,
                        self.chat.session.map(rook_store::format_session_id).as_deref(),
                    );
                }
                if self.chat.stop_attempt.as_ref().is_some_and(|attempt| {
                    attempt.generation.is_none() && attempt.turn.as_deref() != Some(&id)
                }) {
                    self.clear_stop_attempt();
                }
                self.chat.turn_id = Some(id);
            }
            ChatEvent::StopApplied { id, already_applied, .. } => {
                if self.chat.stop_attempt.as_ref().is_some_and(|attempt| attempt.id == id) {
                    self.clear_stop_attempt();
                    self.chat.push(
                        "stat",
                        if already_applied {
                            "[saved Stop was already applied]"
                        } else {
                            "[Stop acknowledged by daemon]"
                        },
                    );
                }
            }
            ChatEvent::FollowUp { id } => {
                self.chat.turn_id = None;
                self.chat.began();
                self.chat.push("stat", &format!("Starting follow-up {id}"));
            }
            ChatEvent::ToolWorking { said, .. } => self.chat.working = Some(said),
            ChatEvent::Reasoning { text } => self.chat.push("think", &text),
            // The same kind a turn run here uses, so a sub-agent's work reads
            // the same whichever side of the socket it happens on.
            ChatEvent::Agent { text, receipt, admission, extension_ui } => {
                if let Some(ui) = extension_ui {
                    self.chat.extension_ui(ui);
                    return;
                }
                if let Some(admission) = admission {
                    self.chat.prompt_retry.saved(&admission);
                }
                match receipt {
                    Some(receipt) => {
                        self.queue.invalidate_preview();
                        self.chat.receipt_notice(receipt, &text);
                    }
                    None => self.chat.push("agent", &text),
                }
            }
            ChatEvent::Tool { name, doing } => {
                let said = from_daemon(&name, &doing);
                self.chat.tool_started(&name, &said)
            }
            // The daemon sends the tool's name and not its arguments, so a
            // window attached to one says less than a window running the turn
            // itself. What it must not do is say it twice.
            ChatEvent::ToolDone { name, failed, result_seq } => {
                self.chat.tool_done(&name, failed, result_seq)
            }
            ChatEvent::Step { at, of } => self.chat.step = Some((at, of)),
            ChatEvent::Remembered { text } => self.chat.push("stat", &format!("  remembered: {text}")),
            ChatEvent::Forgot { text } => self.chat.push("stat", &format!("  forgot: {text}")),
            ChatEvent::ModelRequest { model, requested_effort, effort } => {
                self.chat.effort_report(format!("{model}: effort requested {requested_effort}; {effort}"));
            }
            ChatEvent::Context { used, size } => {
                self.chat.carried = used.min(u32::MAX as usize) as u32;
                self.context_window = size;
            }
            ChatEvent::Spent { input_tokens, output_tokens, cached_tokens } => {
                self.chat.spent = Some((input_tokens, output_tokens, cached_tokens))
            }
            ChatEvent::Interjected { text, receipt } => match receipt {
                Some(receipt) => {
                    self.queue.invalidate_preview();
                    self.chat.receipt_notice(receipt, &format!("↩ {text}"));
                }
                None => self.chat.push("stat", &format!("  ↩ {text}")),
            },
            ChatEvent::Approval { id, tool, action, preview, kind } => {
                crate::notify::status(crate::notify::Status::Permission);
                if self.chat.pending.is_some() {
                    return;
                }
                crate::notify::attention();
                self.chat.pending = Some(ApprovalRequest { id, tool, action, preview, kind })
            }
            ChatEvent::SecretRequest { prompt } => self.offer_private(prompt),
            ChatEvent::Ask { id, questions } => {
                crate::notify::status(crate::notify::Status::Question);
                if self.chat.asking.is_some() {
                    return;
                }
                crate::notify::attention();
                self.chat.asking = Some(Asking {
                    id,
                    questions: questions
                        .into_iter()
                        .map(|q| rook_tools::ask::Question {
                            question: q.question,
                            choices: q.choices,
                            multi: q.multi,
                        })
                        .collect(),
                    at: 0,
                    chosen: Vec::new(),
                })
            }
            // Said only when it disagrees. A connection reports its settings
            // when it opens and again for each one this window sets, so the
            // handshake printed `stance: assist · effort: high` three times
            // before the turn had started — noise where a difference would
            // have been news.
            // What the turn is running under, taken rather than compared
            // against. A window that joins a turn does not decide what it runs
            // under — it is told, and its footer says so from then on. Only
            // reported before, so a window that joined an `autonomous` turn drew
            // `assist` over it and the person reading the footer had no way to
            // know which of the two was true.
            ChatEvent::Settings { mode, effort, model, models, .. } => {
                // Kept for the pane that lists them. A window on a daemon has
                // no config of its own to read: the names it can switch between
                // are the ones the engine says it has, which is the same rule
                // the stance and effort lists already follow.
                if !models.is_empty() {
                    self.replace_aliases(models);
                }
                let selection = self.settings_selection();
                let effort = selection
                    .as_ref()
                    .and_then(|view| view.selected_effort)
                    .map(|value| value.as_str().to_owned())
                    .unwrap_or(effort);
                // The socket announces defaults before processing queued settings.
                // Keep the explicit selection visible until the prompt starts.
                if self.chat.session.is_none() && self.picker.initial.is_some() {
                    return;
                }
                let selected = selection.and_then(|view| view.selected);
                if let Some(selected) = selected {
                    *self.shared.model.borrow_mut() = Some(selected);
                } else if !model.is_empty() {
                    *self.shared.model.borrow_mut() = Some(model);
                }
                let ours = (self.shared.policy.stance().as_str(), self.shared.effort.get().as_str());
                if (mode.as_str(), effort.as_str()) != ours {
                    self.chat.push("stat", &format!("  settings: {mode} · effort requested {effort}"));
                }
                if let Some(stance) = rook_tools::policy::Stance::parse(&mode) {
                    self.shared.policy.set_stance(stance);
                }
                if let Some(effort) = rook_llm::Effort::parse(&effort) {
                    self.shared.effort.set(effort);
                }
            }
            ChatEvent::Cancelled => {
                self.clear_stop_attempt();
                self.chat
                    .prompt_retry
                    .completed(self.chat.session.map(rook_store::format_session_id).as_deref());
                self.chat.push("stat", "[stopped]");
                self.finished();
            }
            ChatEvent::Done { reply, steps, input_tokens, output_tokens, files_changed, stopped, .. } => {
                self.clear_stop_attempt();
                if stopped == "already_admitted" {
                    self.chat.prompt_retry.acknowledged();
                    self.finished();
                    return;
                }
                if let Some(reply) = reply {
                    self.chat.final_reply(&reply);
                }
                self.chat
                    .prompt_retry
                    .completed(self.chat.session.map(rook_store::format_session_id).as_deref());
                if let Some(why) = rook_core::agent::why_it_stopped(&stopped) {
                    self.chat.push("stat", &format!("  {why}"));
                }
                if let Some(note) = rook_core::agent::changed_note(&files_changed) {
                    self.chat.push("stat", &format!("  {note}"));
                }
                self.chat
                    .push("stat", &format!("  {steps} step(s), {input_tokens} in / {output_tokens} out"));
                self.finished();
            }
            ChatEvent::Error { message } => {
                self.chat.push("err", &message);
            }
            ChatEvent::Failed { message } => {
                self.chat.prompt_retry.disconnected();
                self.chat.push("err", &message);
                if let Some(attempt) = self.chat.stop_attempt.as_ref() {
                    let advice = match attempt.generation.as_deref() {
                        Some(generation) => format!(
                            "Stop delivery uncertain. Inspect the goal, then retry: rook task pause {} --control-id {} --generation {generation}",
                            rook_store::format_session_id(attempt.session), attempt.id
                        ),
                        None => "Stop delivery uncertain. Use /retry-stop with the same turn and ID, or /discard-stop.".into(),
                    };
                    self.chat.push("stat", &advice);
                }
                if self.chat.prompt_retry.pending() {
                    self.chat.push(
                        "stat",
                        "Prompt saved. Use /retry with its original ID and options, or /discard to clear it.",
                    );
                }
                self.finished();
            }
        }
    }

    /// A turn is over — answered, stopped or failed.
    fn finished(&mut self) {
        if self.chat.busy {
            crate::notify::attention();
        }
        self.chat.ended();
        self.refresh_extension_ui();
        if self.source.here().is_none() {
            for text in self.shared.interjections.take() {
                self.chat.push("err", &format!("not sent (the turn ended before accepting it): {text}"));
            }
        }
        self.reload();
    }

    fn flush_interjections(&mut self) {
        if self.source.here().is_some() || self.chat.session.is_none() {
            return;
        }
        for text in self.shared.interjections.take() {
            if let Err(error) = self.chat.interject(&text, false, &self.shared.interjections) {
                self.chat.push("err", &format!("{error}: {text}"));
            }
        }
    }

    /// Give the mouse to the terminal, or take it back.
    ///
    /// A failure leaves the flag where it was rather than claiming the swap:
    /// a footer that says the wheel is yours while the terminal is still
    /// selecting is worse than one that never changed.
    fn take_or_yield_the_mouse(&mut self) {
        let swapped = match self.mouse {
            true => execute!(std::io::stdout(), event::DisableMouseCapture).is_ok(),
            false => execute!(std::io::stdout(), event::EnableMouseCapture).is_ok(),
        };
        if swapped {
            self.mouse = !self.mouse;
        }
    }

    fn on_key(&mut self, key: crossterm::event::KeyEvent) {
        if let Some(draft) = self.chat.private.front_mut() {
            if let Some(status) = draft.key(key) {
                self.submit_private(status);
            }
            return;
        }
        if let Some(picker) = &mut self.editor {
            match key.code {
                KeyCode::Esc => self.editor = None,
                KeyCode::Char('c') if key.modifiers == KeyModifiers::CONTROL => self.editor = None,
                KeyCode::Up | KeyCode::Char('k') => picker.at = picker.at.saturating_sub(1),
                KeyCode::Down | KeyCode::Char('j') if !picker.editors.is_empty() => {
                    picker.at = (picker.at + 1).min(picker.editors.len() - 1);
                }
                KeyCode::Enter if !picker.editors.is_empty() => picker.launch = true,
                _ => {}
            }
            return;
        }
        if key.code == KeyCode::Esc
            && self.overlay.is_none()
            && self.chat.pending.is_none()
            && self.chat.asking.is_none()
            && self.switching()
        {
            self.switch_read.cancel();
            self.chat.push("stat", "Session switch cancelled.");
            return;
        }
        if self.overlay == Some(Overlay::Models)
            && (self.picker.editing() || self.picker.filtering())
            && !key.modifiers.intersects(KeyModifiers::CONTROL | KeyModifiers::ALT | KeyModifiers::SUPER)
        {
            if self.picker.editing() {
                self.alias_key(key.code);
            } else {
                self.catalog_key(key.code);
            }
            return;
        }
        if self.overlay == Some(Overlay::History) && self.history.captures_review_key(key) {
            self.on_overlay_key(Overlay::History, key);
            return;
        }
        if self.overlay == Some(Overlay::Queue)
            && key.code == KeyCode::Char('s')
            && key.modifiers.contains(KeyModifiers::CONTROL)
        {
            self.on_overlay_key(Overlay::Queue, key);
            return;
        }
        if let Some(action) = self.bindings.action(&keys::name(key), false) {
            self.on_action(action);
            return;
        }
        match self.overlay {
            Some(overlay) => self.on_overlay_key(overlay, key),
            None => self.on_chat_key(key),
        }
    }

    /// Keys while a pane is up. Esc closes, and every pane's own keys are the
    /// ones it had as a tab — what changed is how you get to it.
    /// Text pasted into whichever box is taking typing.
    ///
    /// Whole, and never sent: a paste is material to work with, and deciding it
    /// was a prompt because it ended in a newline is what made pasting a
    /// paragraph impossible. An approval has the keyboard and takes no text, so
    /// a paste arriving there is dropped rather than typed into a box nobody can
    /// see.
    fn on_paste(&mut self, text: &str) {
        if let Some(draft) = self.chat.private.front_mut() {
            draft.push(text);
            return;
        }
        if self.editor.is_some() {
            return;
        }
        match self.overlay {
            Some(Overlay::Models) if !text.is_empty() => self.filter_text(text),
            Some(Overlay::Palette) => self.palette.paste(text),
            Some(Overlay::Tasks) => self.tasks.paste(text),
            Some(Overlay::History) => self.history.paste(text),
            Some(Overlay::Queue) => self.queue.paste(text),
            // The one-line boxes take a paste as one line: a fact or a topic
            // with a newline in it is not two of them.
            Some(Overlay::Memory) => {
                if let Some(adding) = &mut self.adding {
                    adding.text.paste(&text.replace('\n', " "));
                }
            }
            Some(_) => {}
            None if self.chat.pending.is_none() => self.chat.input.paste(text),
            None => {}
        }
    }

    fn on_overlay_key(&mut self, overlay: Overlay, key: crossterm::event::KeyEvent) {
        if overlay == Overlay::Presets {
            match key.code {
                KeyCode::Esc => self.overlay = None,
                KeyCode::Char('r') => self.open_presets(),
                KeyCode::Up => {
                    self.preset_state
                        .select(Some(self.preset_state.selected().unwrap_or(0).saturating_sub(1)));
                }
                KeyCode::Down => {
                    self.preset_state.select(Some(
                        (self.preset_state.selected().unwrap_or(0) + 1)
                            .min(self.preset_items.len().saturating_sub(1)),
                    ));
                }
                KeyCode::Enter => {
                    if self.chat.busy || self.chat.prompt_retry.pending() {
                        self.chat.push(
                            "err",
                            "Finish the active turn or saved submission before applying preset settings.",
                        );
                        return;
                    }
                    let name = self
                        .preset_state
                        .selected()
                        .and_then(|at| self.preset_items.get(at))
                        .and_then(|p| p["name"].as_str())
                        .map(str::to_owned);
                    if let Some(name) = name {
                        let request = serde_json::json!({"action":"get","name":name}).to_string();
                        let loaded = self.source.presets_command(&request).and_then(|text| {
                            let value: serde_json::Value = serde_json::from_str(&text)?;
                            Ok(serde_json::from_value::<rook_core::presets::Preset>(value["preset"].clone())?)
                        });
                        match loaded {
                            Ok(preset) => {
                                if preset.model.is_some() || preset.effort.is_some() {
                                    let model = preset
                                        .model
                                        .clone()
                                        .or_else(|| self.shared.model.borrow().clone())
                                        .unwrap_or_else(|| self.model.clone());
                                    if !self.run_on_with_effort(&model, preset.effort) {
                                        return;
                                    }
                                }
                                self.chat.input.set(&preset.prompt);
                                self.overlay = None;
                                self.chat.push("stat","Preset loaded into the draft; Ctrl+Z restores the previous draft. Review before submitting.");
                            }
                            Err(error) => self.chat.push("err", &error.to_string()),
                        }
                    }
                }
                _ => {}
            }
            return;
        }
        if overlay == Overlay::Queue {
            if self.queue.key(key) {
                self.overlay = None;
            }
            return;
        }
        if overlay == Overlay::Mcp {
            if self.mcp.key(key) {
                self.overlay = None;
            }
            return;
        }
        if overlay == Overlay::History {
            if self.history.wants_continue(key) && self.chat.busy && self.source.here().is_some() {
                self.overlay = None;
                self.chat.push(
                    "stat",
                    "A turn is running here; finish or stop it before preparing a branch transfer.",
                );
                return;
            }
            if self.history.wants_branch(key) && !self.can_load_branch() {
                self.overlay = None;
                self.chat.push("stat", "Before branching, save or clear the draft and attachments. Resolve unsent prompts and clear recipe and output settings. In --alone mode, finish or stop the running turn first.");
                return;
            }
            if self.history.key(key) {
                self.overlay = None;
            }
            return;
        }
        if overlay == Overlay::Checklist {
            if self.checklist.key(key.code) {
                self.overlay = None;
            }
            return;
        }
        if overlay == Overlay::Context {
            if key.code == KeyCode::Char('s')
                && let Some(seq) = self.context.summary(self.connection_epoch, self.chat.session)
            {
                self.history.open_entry(self.chat.session, seq, self.chat.session);
                self.overlay = Some(Overlay::History);
            } else if self.context.key(key) {
                self.overlay = None;
            }
            return;
        }
        if overlay == Overlay::Sessions && key.code == KeyCode::Char('w') {
            self.next_waiting();
            return;
        }
        if overlay == Overlay::Sessions && key.code == KeyCode::Char('x') {
            self.expanded_sessions = !self.expanded_sessions;
            return;
        }
        if overlay == Overlay::Sessions && key.code == KeyCode::Char('f') {
            let session = self.session_state.selected().and_then(|i| self.sessions.get(i)).map(|s| s.meta.id);
            self.history.open(session, self.chat.session);
            self.overlay = Some(Overlay::History);
            return;
        }
        if overlay == Overlay::Sessions && key.code == KeyCode::Char('b') {
            let session = self.session_state.selected().and_then(|i| self.sessions.get(i)).map(|s| s.meta.id);
            self.history.open_tree(session, self.chat.session);
            self.overlay = Some(Overlay::History);
            return;
        }
        if overlay == Overlay::Tasks {
            if self.tasks.key(key) {
                self.overlay = None;
                if let Some(session) = self.tasks.take_session() {
                    self.command(&format!("session {session}"));
                }
            }
            return;
        }
        if overlay == Overlay::Models && self.saving_model() && key.code != KeyCode::Esc {
            return;
        }
        if overlay == Overlay::Models && self.catalog_key(key.code) {
            return;
        }
        if key.code == KeyCode::Esc {
            self.overlay = None;
            return;
        }
        if overlay == Overlay::Help {
            match key.code {
                KeyCode::PageDown | KeyCode::Down => self.transcript_scroll.shift(10),
                KeyCode::PageUp | KeyCode::Up => self.transcript_scroll.shift(-10),
                KeyCode::Home => self.transcript_scroll = PanelScroll::default(),
                _ => {}
            }
            return;
        }
        if overlay == Overlay::Palette {
            return self.on_palette_key(key);
        }
        if overlay == Overlay::Memory && self.on_memory_key(key) {
            return;
        }
        if overlay == Overlay::Skills && self.on_skill_key(key) {
            return;
        }
        if overlay == Overlay::Checkpoints && self.on_checkpoint_key(key) {
            return;
        }
        if overlay == Overlay::Docs
            && key.code == KeyCode::Char('d')
            && let Some(set) = self.docs_state.selected().and_then(|at| self.docs.get(at)).cloned()
        {
            self.docs_note = match self.source.forget_docs(&set.topic, Some(&set.version)) {
                Ok(0) => format!("{} {} was already gone", set.topic, set.version),
                Ok(_) => {
                    format!("dropped {} {} — the agent will read it again when asked", set.topic, set.version)
                }
                Err(e) => format!("could not drop it: {e}"),
            };
            self.reload();
            return;
        }
        if overlay == Overlay::Calls && key.code == KeyCode::Char('c') {
            if let Some(note) =
                self.call_state.selected().and_then(|at| self.calls.get(at)).and_then(|call| call.change_note)
            {
                self.history.open_entry(self.chat.session, note, self.chat.session);
                self.overlay = Some(Overlay::History);
            }
            return;
        }
        if overlay == Overlay::Models {
            match key.code {
                // Asked here rather than on opening, because asking reaches
                // every endpoint and the pane is redrawn on a tick.
                KeyCode::Char('r' | 'o') => {
                    self.load_catalog(key.code == KeyCode::Char('o'));
                    return;
                }
                KeyCode::Left | KeyCode::Right => {
                    self.picker.page = if key.code == KeyCode::Left {
                        self.picker.page.saturating_sub(1)
                    } else {
                        self.picker.page.saturating_add(1)
                    };
                    return;
                }
                KeyCode::Char('e') => {
                    self.preview_effort();
                    return;
                }
                KeyCode::Enter => {
                    if let Some(name) =
                        self.endpoint_state.selected().and_then(|at| self.endpoints.get(at)).cloned()
                    {
                        self.choose_model(&name);
                    }
                    return;
                }
                _ => {}
            }
        }
        match key.code {
            // The session under the cursor, taken up in the chat — and the
            // overlay closes, because continuing one is a thing you do in the
            // conversation, which is now underneath.
            KeyCode::Enter if overlay == Overlay::Sessions => {
                self.continue_selected();
                self.overlay = None;
            }
            KeyCode::Char('q') => self.overlay = None,
            KeyCode::Char('r') => self.reload(),
            KeyCode::Char('j') | KeyCode::Down => self.move_selection(1),
            KeyCode::Char('k') | KeyCode::Up => self.move_selection(-1),
            KeyCode::PageDown | KeyCode::Char(' ') => self.transcript_scroll.shift(20),
            KeyCode::PageUp => self.transcript_scroll.shift(-20),
            _ => {}
        }
    }

    /// The key that puts a newline in a message, named as this keyboard labels
    /// it and chosen as this terminal allows.
    ///
    /// It was `⌥` everywhere, which is printed on an Apple keyboard and on no
    /// other, so on Windows the one line of help that says how to write a
    /// second line asked for a key that is not on the keyboard. Worse, the key
    /// it meant does not arrive there either: a Windows terminal keeps
    /// Alt+Enter for itself, to go full screen. Both were reported by the same
    /// person, who could not write a second line and could not find out why.
    ///
    /// Shift+Enter is what a hand reaches for, and on Windows it arrives —
    /// console input records carry the modifier outright, where a unix terminal
    /// reading escape sequences cannot tell it from Enter.
    ///
    /// Then the same fault turned up on macOS, from the other direction. `⌥⏎`
    /// is the right key there and it reaches nothing unless the terminal sends
    /// Option as Meta, which iTerm2 does not do until somebody finds the
    /// setting. Twice now the named key has been the one that could not work,
    /// so what is named first is the one that needs nothing configured: `^J`
    /// is the line feed, distinct from Enter in raw mode on every terminal.
    /// The nicer key is named second because it is nicer, and all of them are
    /// accepted.
    const NEWLINE_KEY: &str = if cfg!(windows) {
        "Shift+⏎"
    } else if cfg!(target_os = "macos") {
        "^J or ⌥⏎"
    } else {
        "^J or Alt+⏎"
    };

    /// What to call it here, which is a question about this terminal and not
    /// about this platform. Where it agreed to disambiguate, Shift+Enter is
    /// the one a hand reaches for and it arrives; where it did not, naming it
    /// would be the same fault a third time.
    fn named_newline(shift_enter: bool) -> &'static str {
        match shift_enter {
            true => "Shift+⏎",
            false => Self::NEWLINE_KEY,
        }
    }

    fn newline_key(&self) -> String {
        let label = self.bindings.label(Action::Newline);
        if label.split(" / ").count() == 3
            && ["ctrl+j", "shift+enter", "alt+enter"]
                .iter()
                .all(|key| self.bindings.action(key, true) == Some(Action::Newline))
        {
            Self::named_newline(self.shift_enter).into()
        } else {
            label
        }
    }

    /// Typing in the palette narrows the list; enter takes what is under the
    /// cursor.
    fn on_palette_key(&mut self, key: crossterm::event::KeyEvent) {
        let found = self.palette_entries();
        match key.code {
            KeyCode::Enter => {
                let Some((name, _)) = found.get(self.palette_at.min(found.len().saturating_sub(1))) else {
                    return;
                };
                let name = name.clone();
                self.overlay = None;
                if let Some(id) = name.strip_prefix("action: ")
                    && let Some(spec) = ACTIONS.iter().find(|spec| spec.id == id)
                {
                    self.on_action(spec.action);
                    return;
                }
                match name.strip_prefix('/') {
                    // A command goes to the message box rather than running
                    // itself: several take an argument, and one that ran the
                    // moment it was chosen would be a command with no way to
                    // give it one.
                    Some(command) => {
                        let bare = command.split_whitespace().next().unwrap_or(command);
                        self.chat.input.set(&format!("/{bare} "));
                    }
                    None => {
                        self.overlay = Overlay::PANES.iter().copied().find(|pane| pane.name() == name);
                        if self.overlay == Some(Overlay::History) {
                            self.history.open(self.chat.session, self.chat.session);
                        } else if self.overlay == Some(Overlay::Checklist) {
                            self.open_checklist();
                        } else if self.overlay == Some(Overlay::Context) {
                            self.context.open(&self.source, self.connection_epoch, self.chat.session, None);
                        } else if self.overlay == Some(Overlay::Queue) {
                            self.queue.open(self.chat.session);
                        } else if self.overlay == Some(Overlay::Models) {
                            self.open_models();
                        } else if self.overlay == Some(Overlay::Presets) {
                            self.open_presets();
                        } else if self.overlay == Some(Overlay::Mcp) {
                            self.mcp.request(None);
                        } else if self.overlay == Some(Overlay::Help) {
                            self.transcript_scroll = PanelScroll::default();
                        } else {
                            self.reload();
                        }
                    }
                }
            }
            KeyCode::Down => self.palette_at = (self.palette_at + 1).min(found.len().saturating_sub(1)),
            KeyCode::Up => self.palette_at = self.palette_at.saturating_sub(1),
            KeyCode::Backspace => {
                self.palette.backspace();
                self.palette_at = 0;
            }
            KeyCode::Char(c) => {
                self.palette.insert(c);
                self.palette_at = 0;
            }
            _ => {}
        }
    }

    fn on_chat_key(&mut self, key: crossterm::event::KeyEvent) {
        // An approval blocks the turn, so it takes the keyboard until answered.
        if let Some(request) = self.chat.pending.clone() {
            let approval = match key.code {
                KeyCode::Char('y') | KeyCode::Enter => Approval::Once,
                KeyCode::Char('a') => Approval::ForRun,
                KeyCode::Char('k') => Approval::KindForRun,
                KeyCode::Char('n') | KeyCode::Esc => Approval::declined(),
                _ => return,
            };
            self.chat.push("stat", &format!("  {} → {}", request.action, approval.describe()));
            // To whoever asked: the loop in this process, or the daemon running
            // the turn for this window.
            match &self.chat.remote {
                Some(say) => {
                    let decision = match approval {
                        Approval::Once => ApprovalDecision::Once,
                        Approval::ForRun => ApprovalDecision::ForRun,
                        Approval::KindForRun => ApprovalDecision::KindForRun,
                        Approval::Deny(_) | Approval::Unanswered(_) => ApprovalDecision::Deny,
                    };
                    let _ = say.send(ClientMessage::Approval { id: request.id.clone(), decision });
                }
                None => self.approver.answer(&request.id, approval),
            }
            self.chat.pending = None;
            return;
        }

        if let Some(action) = self.bindings.action(&keys::name(key), true) {
            self.on_action(action);
        } else if !key.modifiers.intersects(KeyModifiers::CONTROL | KeyModifiers::ALT | KeyModifiers::SUPER)
            && let KeyCode::Char(c) = key.code
        {
            self.chat.input.insert(c);
        }
    }

    fn on_action(&mut self, action: Action) {
        if self.chat.pending.is_some()
            && ACTIONS.iter().any(|s| s.action == action && s.scope == rook_core::keybindings::Scope::Prompt)
        {
            return;
        }
        match action {
            Action::Stop => {
                if self.chat.remote.is_some() && !self.chat.busy && self.chat.joining.is_none() {
                    self.quit = true;
                    return;
                }
                if let Some(say) = self.chat.remote.clone() {
                    let Some(observed_session) = self.chat.session else {
                        self.chat.push("err", "Wait for the session identity before Stop.");
                        return;
                    };
                    let generation = self.chat.goal_generation.clone();
                    let turn = if generation.is_some() { None } else { self.chat.turn_id.clone() };
                    if generation.is_none() && turn.is_none() {
                        self.chat.push("stat", "[waiting for the current turn identity before Stop]");
                        return;
                    }
                    let id = match self.chat.stop_attempt.as_ref() {
                        Some(attempt)
                            if attempt.session == observed_session
                                && attempt.generation == generation
                                && attempt.turn == turn =>
                        {
                            attempt.id.clone()
                        }
                        _ => rook_store::format_session_id(rook_store::new_session_id()),
                    };
                    let attempt = StopAttempt {
                        session: observed_session,
                        generation: generation.clone(),
                        turn: turn.clone(),
                        id: id.clone(),
                    };
                    let frame = attempt.frame();
                    if let Some(journal) = &self.stop_retry
                        && let Err(error) = journal.save(&attempt)
                    {
                        self.chat
                            .push("err", &format!("Stop will only be retryable in this window: {error}"));
                    }
                    self.chat.stop_attempt = Some(attempt);
                    if let Some(observed) = generation.as_ref() {
                        self.chat.push("stat", &format!(
                            "Stop ID {id}; retry: rook task pause {} --control-id {id} --generation {observed}",
                            rook_store::format_session_id(observed_session)
                        ));
                    }
                    let _ = say.send(frame);
                    self.chat.push("stat", "[stopping]");
                } else {
                    match self.turn.take_if(|turn| !turn.is_finished()) {
                        Some(turn) => self.stop(turn),
                        None => self.quit = true,
                    }
                }
            }
            Action::Palette => {
                self.palette.clear();
                self.palette_at = 0;
                self.overlay = Some(Overlay::Palette);
            }
            Action::Mouse => self.take_or_yield_the_mouse(),
            Action::Stance => self.cycle_stance(),
            Action::Effort => self.cycle_effort(),
            Action::Models => self.open_models(),
            Action::Tasks => self.overlay = Some(Overlay::Tasks),
            Action::Presets => self.open_presets(),
            Action::Home => self.chat.input.home(),
            Action::End if self.chat.input.is_empty() => self.chat.scroll = 0,
            Action::End => self.chat.input.end(),
            Action::Editor => self.editor = Some(editor::Picker::discover()),
            Action::History => {
                self.history.open(self.chat.session, self.chat.session);
                self.overlay = Some(Overlay::History);
            }
            Action::ToolPrevious => self.chat.select_tool(false),
            Action::ToolNext => self.chat.select_tool(true),
            Action::ToolResult => {
                if let Some((_, session, seq)) = self.chat.selected_tool() {
                    self.history.open_entry(Some(session), seq, self.chat.session);
                    self.overlay = Some(Overlay::History);
                } else {
                    self.chat.push("stat", "No saved tool result retained here; open conversation history.");
                }
            }
            Action::KillWord => self.chat.input.kill_word(),
            Action::KillStart => self.chat.input.kill_to_start(),
            Action::KillEnd => self.chat.input.kill_to_end(),
            Action::Calls => {
                self.load_calls();
                self.transcript_scroll = PanelScroll::default();
                self.overlay = Some(Overlay::Calls);
            }
            Action::Complete => self.complete(),
            Action::Escape if self.chat.input.is_empty() => self.quit = true,
            Action::Escape => self.chat.input.clear(),
            Action::Left => self.chat.input.left(),
            Action::Right => self.chat.input.right(),
            Action::Delete => self.chat.input.delete(),
            Action::Up => {
                if !self.chat.input.up() {
                    self.recall(-1);
                }
            }
            Action::Down => {
                if !self.chat.input.down() {
                    self.recall(1);
                }
            }
            Action::Newline => self.chat.input.insert('\n'),
            Action::Submit if self.chat.asking.is_some() => self.answer(),
            Action::Submit => self.send(),
            Action::FollowUp => self.follow_up(),
            Action::Backspace => self.chat.input.backspace(),
            Action::PageUp => self.chat.scroll = self.chat.layout.scroll_up(self.chat.scroll, 10),
            Action::PageDown => self.chat.scroll = self.chat.scroll.saturating_sub(10),
            Action::Undo => self.chat.input.undo(),
            Action::Redo => self.chat.input.redo(),
        }
    }

    /// The previous prompt, and the one before it. Walking off the end brings
    /// back the empty line rather than sticking on the newest, which is what a
    /// shell does and what a hand expects.
    fn recall(&mut self, by: i32) {
        if self.chat.history.is_empty() {
            return;
        }
        // Kept before the first step of the walk, which is the only step that
        // has it to lose.
        if self.chat.recalled.is_none() {
            self.chat.draft = self.chat.input.as_str().to_string();
        }
        let last = self.chat.history.len() - 1;
        self.chat.recalled = match (self.chat.recalled, by) {
            (None, -1) => Some(last),
            (None, _) => None,
            (Some(0), -1) => Some(0),
            (Some(at), -1) => Some(at - 1),
            (Some(at), _) if at >= last => None,
            (Some(at), _) => Some(at + 1),
        };
        match self.chat.recalled {
            Some(at) => self.chat.input.set(&self.chat.history[at].clone()),
            None => {
                let draft = std::mem::take(&mut self.chat.draft);
                self.chat.input.set(&draft);
            }
        }
    }

    /// A setting changed here, while the daemon is running the turn it applies
    /// to. Between turns there is nothing to tell: the next prompt carries them.
    fn tell_the_daemon(&self, name: &str, value: &str) {
        if let Some(say) = &self.chat.remote {
            let _ = say.send(ClientMessage::Setting { name: name.into(), value: value.into() });
        }
    }

    /// Hand the prompt to the daemon holding the store, and stream what it
    /// does back into the same events a local turn sends.
    ///
    /// The socket is the browser's, which is the point: one engine, and the
    /// second window is another client of it rather than a second copy that
    /// cannot exist.
    fn send_to_daemon(&mut self, prompt: String) {
        if self.chat.prompt_retry.pending() {
            self.chat.push("err", "Resolve the saved prompt with /retry or /discard before sending another.");
            self.chat.input.set(&prompt);
            self.chat.ended();
            return;
        }
        if prompt.len() > rook_core::attachments::MAX_FRAME_BYTES
            || !crate::remote::within_frame(&*self.shared.output.borrow())
        {
            self.chat.push("err", "Prompt or options exceed the 16 MiB socket frame limit.");
            self.chat.input.set(&prompt);
            self.chat.ended();
            return;
        }
        let opening = ClientMessage::Prompt {
            session: self.chat.session.map(rook_store::format_session_id),
            text: prompt,
            id: Some(rook_store::format_session_id(rook_store::new_session_id())),
            target: None,
            options: crate::turn_options::for_turn(&mut self.shared.output.borrow_mut()),
        };
        if let Err(error) = self.chat.prompt_retry.remember(&opening) {
            self.chat.push("err", &error.to_string());
            if let ClientMessage::Prompt { text, options, .. } = opening {
                self.chat.input.set(&text);
                self.shared.output.borrow_mut().attachments = options.attachments;
            }
            self.chat.ended();
            return;
        }
        self.chat.retry_settings = None;
        if let Some(frame) = self.chat.prompt_retry.frame() {
            self.send_saved_prompt(frame);
        }
    }

    fn send_saved_prompt(&mut self, frame: ClientMessage) {
        // On the socket this window already has, if it has one: attaching to a
        // session opens one before there is a prompt, and a second socket would
        // be a second view of the same daemon arguing with the first.
        if let Some(say) = &self.chat.remote {
            if say.send(frame.clone()).is_ok() {
                return;
            }
            self.chat.remote = None;
        }
        if !self.talk_to_daemon(frame) {
            self.chat.busy = false;
            self.chat.prompt_retry.disconnected();
            self.chat.push("err", "Prompt retained; use /retry when the daemon is available.");
        }
    }

    fn send_opening_settings(&self, say: &mpsc::UnboundedSender<ClientMessage>, opening: &ClientMessage) {
        if this_window_decides(opening) {
            if matches!(opening, ClientMessage::Prompt { session: None, .. })
                && let Some((alias, _)) = &self.picker.initial
            {
                let _ = say.send(ClientMessage::Setting { name: "model".into(), value: alias.clone() });
            }
            let _ = say.send(ClientMessage::Setting {
                name: "mode".into(),
                value: self.shared.policy.stance().as_str().to_string(),
            });
            let _ = say.send(ClientMessage::Setting {
                name: "effort".into(),
                value: self.shared.effort.get().as_str().to_string(),
            });
        }
    }

    /// Open a socket to the daemon and say one thing on it.
    ///
    /// `false` when there is no daemon to say it to. Everything after the
    /// opening message arrives as events, which is why this does not wait for
    /// an answer: the loop reads them like any other.
    fn talk_to_daemon(&mut self, opening: ClientMessage) -> bool {
        let Some(base) = self.source.daemon_base().map(|b| b.to_string()) else {
            self.chat.push("err", "no daemon to run this");
            return false;
        };
        let (say, mut outgoing) = mpsc::unbounded_channel::<ClientMessage>();
        let workspace = self.source.workspace().to_path_buf();
        let (heard, mut incoming) = match crate::remote::channel(&workspace) {
            Ok(channel) => channel,
            Err(error) => {
                self.chat.push("err", &error.to_string());
                return false;
            }
        };

        // The settings this window is showing, said before a prompt: a
        // connection starts at the daemon's own and a stance cycled here would
        // otherwise be a lie the footer keeps telling.
        //
        // Before a prompt, and not before an `Attach`. A window that starts a
        // turn decides what it runs under; a window that joins one adopts what
        // it is already running under, and saying its own here changed the turn
        // instead. That is what happened: a turn made `autonomous`, left alone,
        // rejoined from a new window — and dragged back to `assist` by the
        // window's own opening line, silently, while it was running.
        self.send_opening_settings(&say, &opening);
        let _ = say.send(opening);
        self.chat.remote = Some(say);

        let to_loop = self.to_loop.clone();
        let relay = to_loop.clone();
        self.connection_epoch = self.connection_epoch.wrapping_add(1);
        let epoch = self.connection_epoch;
        self.runtime.spawn(async move {
            while let Some(event) = incoming.recv().await {
                if relay.send(TurnEvent::FromDaemon(epoch, Box::new(event))).is_err() {
                    break;
                }
            }
        });
        self.turn = Some(self.runtime.spawn(async move {
            if let Err(e) = crate::remote::hold(&base, &workspace, &mut outgoing, heard).await {
                let _ = to_loop.send(TurnEvent::DaemonFailed(epoch, e.to_string()));
            }
        }));
        true
    }

    /// The files the mention being typed names, best first — and nothing at
    /// all when no mention is being typed.
    ///
    /// The walk happens on the first call of a mention and is kept until the
    /// mention ends, because the fragment grows a character at a time and the
    /// answer narrows from the same set each time.
    fn mentioned(&mut self) -> Vec<String> {
        let Some(fragment) = self.chat.input.mentioning().map(str::to_string) else {
            self.files_here = None;
            return Vec::new();
        };
        if self.files_here.is_none() {
            let workspace = self.source.workspace().to_path_buf();
            self.files_here = Some(rook_core::mention::here(&workspace, self.most_files));
        }
        let here = self.files_here.as_deref().unwrap_or_default();
        rook_core::mention::matching(here, &fragment, 8)
    }

    /// Finish the command being typed, as far as it is unambiguous.
    ///
    /// One match completes to the name and, where it takes arguments, a space
    /// to type them after. Several complete to what they share, which is how a
    /// person discovers `/se` is two commands rather than a typo.
    fn complete(&mut self) {
        // A file being named takes the key first: `/` starts a line and `@` is
        // in the middle of one, so only one of the two can be being typed.
        let files = self.mentioned();
        if let Some((first, rest)) = files.split_first() {
            let common = rest.iter().fold(first.clone(), |common: String, path| {
                common.chars().zip(path.chars()).take_while(|(a, b)| a == b).map(|(a, _)| a).collect()
            });
            // One match is finished, several complete to what they share —
            // which is how a directory of near-identical names narrows without
            // the list being read.
            match files.len() {
                1 => self.chat.input.mention(first),
                _ => self.chat.input.narrow(&common),
            }
            return;
        }
        let matches = tui_commands_matching(self.chat.input.as_str());
        let Some((first, args, _)) = matches.first() else { return };
        let common = matches.iter().skip(1).fold(first.to_string(), |common, (name, ..)| {
            common.chars().zip(name.chars()).take_while(|(a, b)| a == b).map(|(a, _)| a).collect()
        });
        self.chat.input.set(&match matches.len() {
            1 if args.is_empty() => format!("/{first}"),
            1 => format!("/{first} "),
            _ => format!("/{common}"),
        });
    }

    /// The wheel, on whichever pane the tab is showing. Three lines a notch,
    /// which is what a terminal sends and what every other reader does with it.
    ///
    /// The two panes count their scroll from opposite ends: the chat is pinned
    /// to the newest line, so its offset is lines back from there, and a
    /// transcript is read from the top.
    fn on_scroll(&mut self, wheel: MouseEventKind) {
        const BY: u16 = 3;
        match (self.overlay, wheel) {
            (None, MouseEventKind::ScrollUp) => {
                self.chat.scroll = self.chat.layout.scroll_up(self.chat.scroll, usize::from(BY))
            }
            (None, MouseEventKind::ScrollDown) => {
                self.chat.scroll = self.chat.scroll.saturating_sub(usize::from(BY))
            }
            (Some(Overlay::Sessions), MouseEventKind::ScrollUp) => self.transcript_scroll.shift(-(BY as i16)),
            (Some(Overlay::Sessions), MouseEventKind::ScrollDown) => self.transcript_scroll.shift(BY as i16),
            (Some(Overlay::Context), MouseEventKind::ScrollUp) => self.context.scroll(-3),
            (Some(Overlay::Context), MouseEventKind::ScrollDown) => self.context.scroll(3),
            (Some(Overlay::Checklist), MouseEventKind::ScrollUp) => self.checklist.scroll(-3),
            (Some(Overlay::Checklist), MouseEventKind::ScrollDown) => self.checklist.scroll(3),
            (Some(Overlay::History), MouseEventKind::ScrollUp | MouseEventKind::ScrollDown) => {
                self.history.wheel(wheel);
            }
            (Some(Overlay::Queue), MouseEventKind::ScrollUp | MouseEventKind::ScrollDown) => {
                self.queue.scroll(wheel)
            }
            _ => {}
        }
    }

    /// A socket failure leaves the original caller-owned Stop uncertain.
    /// Reuse its session, turn and ID so a restarted daemon can acknowledge
    /// an already applied Stop without touching a later turn.
    fn retry_stop(&mut self) {
        if let Some(attempt) = self.chat.stop_attempt.clone() {
            if self.chat.session != Some(attempt.session) {
                self.chat.push("err", "Return to the stopped session before retrying Stop.");
                return;
            }
            if self.chat.busy {
                let same_owner = match (attempt.generation.as_deref(), attempt.turn.as_deref()) {
                    (Some(generation), None) => self.chat.goal_generation.as_deref() == Some(generation),
                    (None, Some(turn)) => {
                        self.chat.goal_generation.is_none() && self.chat.turn_id.as_deref() == Some(turn)
                    }
                    _ => false,
                };
                if !same_owner {
                    self.chat.push("err", "Wait for the saved Stop's turn or goal identity before retrying; another owner must not receive it.");
                    return;
                }
            }
            let frame = attempt.frame();
            let sent = self.chat.remote.as_ref().is_some_and(|remote| remote.send(frame.clone()).is_ok());
            if sent || self.talk_to_daemon(frame) {
                self.chat.push("stat", &format!("Retrying Stop with caller ID {}.", attempt.id));
            } else {
                self.chat.push("err", "Stop retained; retry when the daemon is available.");
            }
        } else {
            self.chat.push("err", "No Stop attempt to retry.");
        }
    }

    fn clear_stop_attempt(&mut self) {
        if let Some(attempt) = self.chat.stop_attempt.take()
            && let Some(journal) = &self.stop_retry
            && let Err(error) = journal.clear(&attempt)
        {
            self.chat.push("err", &format!("Could not clear saved Stop retry: {error}"));
        }
    }

    /// One question per Enter. The input line is the answer field, so typing
    /// past the choices works here exactly as it does in the plain CLI.
    fn open_presets(&mut self) {
        match self
            .source
            .presets_command("")
            .and_then(|text| Ok(serde_json::from_str::<serde_json::Value>(&text)?))
        {
            Ok(reply) => {
                self.preset_items = reply["items"].as_array().cloned().unwrap_or_default();
                self.preset_state.select((!self.preset_items.is_empty()).then_some(0));
                self.overlay = Some(Overlay::Presets);
            }
            Err(error) => self.chat.push("err", &error.to_string()),
        }
    }
    fn draw_presets(&mut self, f: &mut Frame, area: Rect) {
        let [list, detail] =
            Layout::vertical([Constraint::Percentage(45), Constraint::Percentage(55)]).areas(area);
        let items: Vec<_> = self
            .preset_items
            .iter()
            .map(|item| {
                ListItem::new(format!(
                    "{} · {}",
                    item["name"].as_str().unwrap_or_default(),
                    item["preset"]["model"].as_str().unwrap_or("current model")
                ))
            })
            .collect();
        f.render_stateful_widget(
            List::new(items)
                .block(bordered("prompt presets · Enter loads draft · Esc cancels"))
                .highlight_style(Style::default().fg(Color::Cyan)),
            list,
            &mut self.preset_state,
        );
        let text = self
            .preset_state
            .selected()
            .and_then(|at| self.preset_items.get(at))
            .map(|item| {
                format!(
                    "model: {} · effort: {}\n\n{}",
                    item["preset"]["model"],
                    item["preset"]["effort"],
                    item["preset"]["prompt"].as_str().unwrap_or_default()
                )
            })
            .unwrap_or_else(|| {
                "No saved presets. Save one with rook presets or the browser's Prompt presets panel.".into()
            });
        f.render_widget(
            Paragraph::new(text)
                .wrap(Wrap { trim: false })
                .block(bordered("saved request · existing permissions remain")),
            detail,
        );
    }

    fn restore_unsent(&mut self) {
        if let Some(owner) = self.chat.unsent.as_ref().and_then(|draft| draft.session)
            && self.chat.session != Some(owner)
        {
            self.chat.push(
                "err",
                &format!(
                    "Draft retained. Use /session {}, then /retry.",
                    rook_store::format_session_id(owner)
                ),
            );
            return;
        }
        if !self.chat.input.as_str().is_empty() || !self.shared.output.borrow().attachments.is_empty() {
            self.chat.push("stat", "New draft kept. Clear the composer and attachments, then /retry to restore the unsent draft or /discard to drop it.");
            return;
        }
        if let Some(UnsentDraft { prompt, attachments, .. }) = self.chat.unsent.take() {
            self.chat.input.set(&prompt);
            self.shared.output.borrow_mut().attachments = attachments;
            self.chat.push("stat", "Unsent draft restored. Check the model before sending again.");
        }
    }

    fn command(&mut self, command: &str) {
        let (name, rest) = command.split_once(' ').unwrap_or((command, ""));
        if self.chat.unsent.is_some() && rest.trim().is_empty() {
            match name {
                "retry" => return self.restore_unsent(),
                "discard" => {
                    self.chat.unsent = None;
                    return self.chat.push("stat", "Unsent draft discarded.");
                }
                _ => {}
            }
        }
        if self.source.daemon_base().is_none()
            && matches!(name, "retry" | "discard" | "retry-stop" | "discard-stop")
        {
            self.chat.push("stat", "No daemon delivery is saved in local mode.");
            return;
        }
        if name == "retry-stop" {
            if !rest.trim().is_empty() {
                self.chat.push("err", "use /retry-stop without arguments");
            } else {
                self.retry_stop();
            }
            return;
        }
        if name == "discard-stop" {
            if !rest.trim().is_empty() {
                self.chat.push("err", "use /discard-stop without arguments");
            } else if self.chat.stop_attempt.is_some() {
                self.clear_stop_attempt();
                self.chat.push("stat", "Saved Stop discarded; it may already have reached the daemon.");
            } else {
                self.chat.push("stat", "No Stop attempt to discard.");
            }
            return;
        }
        if self.source.daemon_base().is_some() && name == "retry" {
            if self.unconfirmed_model() {
                self.chat.push("stat", "Confirm the model with F10 before retrying the saved prompt.");
                return;
            }
            if !rest.trim().is_empty() {
                self.chat.push("err", "use /retry without arguments");
            } else if self.chat.busy {
                self.chat.push("err", "Wait for the current turn to finish before retrying a saved prompt.");
            } else if self.chat.joining.is_some() {
                self.chat.push("err", "Wait for the session to attach before retrying.");
            } else if self.chat.prompt_retry.pending()
                && self.chat.prompt_retry.owner()
                    != self.chat.session.map(rook_store::format_session_id).as_deref()
            {
                let destination = self
                    .chat
                    .prompt_retry
                    .owner()
                    .map(|id| format!("/session {id}"))
                    .unwrap_or_else(|| "/new".into());
                self.chat.push(
                    "err",
                    &format!("Prompt retained for another conversation. Use {destination}, then /retry."),
                );
            } else if let Some(frame) = self.chat.prompt_retry.retry() {
                self.chat.push("stat", "Retrying the saved prompt with its original ID and options.");
                self.chat.began();
                self.send_saved_prompt(frame);
            } else {
                self.chat.push("err", "No saved prompt to retry.");
            }
            return;
        }
        if self.source.daemon_base().is_some() && name == "discard" {
            if !rest.trim().is_empty() {
                self.chat.push("err", "use /discard without arguments");
            } else {
                self.chat.prompt_retry.discard();
                self.chat.retry_settings = None;
                self.chat.push("stat", "Saved prompt discarded; it may already have reached the daemon.");
            }
            return;
        }
        if self.source.daemon_base().is_some() && name == "new" {
            self.detach_daemon_observer();
            self.chat.busy = false;
            self.chat.session = None;
            self.picker.initial = None;
            *self.shared.model.borrow_mut() = None;
            if self.chat.prompt_retry.pending()
                && self.chat.prompt_retry.owner().is_none()
                && let Some((alias, effort)) = self.chat.retry_settings.take()
            {
                self.picker.initial = alias.clone().map(|name| (name, Some(effort)));
                *self.shared.model.borrow_mut() = alias;
                self.shared.effort.set(effort);
            }
            self.chat.stop_attempt = None;
            self.chat.joining = None;
            self.chat.pending = None;
            self.chat.asking = None;
            self.chat.private.clear();
            self.chat.clear_log();
            self.chat.spent = None;
            self.chat.running_calls = Default::default();
            self.chat.push("stat", "New conversation. Other sessions keep working.");
            return;
        }
        if name == "session" && !rest.trim().is_empty() {
            self.select_session_by_name(rest.trim());
            return;
        }
        if name == "checklist" {
            self.open_checklist();
            return;
        }
        if name == "model" && rest.trim().is_empty() {
            self.open_models();
            let current = self.shared.model.borrow().clone().unwrap_or_else(|| self.model.clone());
            self.chat
                .push("stat", &format!("Current model {current} · configured {}", self.endpoints.join(", ")));
            return;
        }
        if name == "model" && self.source.daemon_base().is_some() {
            if self.endpoints.iter().any(|alias| alias == rest.trim()) {
                self.choose_model(rest.trim());
            } else {
                self.chat.push("err", "Unknown model alias. Open /model and refresh with r.");
            }
            return;
        }
        if name == "goal" && rest.trim().is_empty() {
            let said = match self.chat.session {
                Some(session) => self
                    .source
                    .goal(session)
                    .map(|goal| goal.unwrap_or_else(|| "no goal set — /goal <text> to start".into()))
                    .unwrap_or_else(|e| e.to_string()),
                None => "no goal set — /goal <text> to start".into(),
            };
            self.chat.push("stat", &said);
            return;
        }
        if name == "recall" {
            match rook_core::session_recall::arguments(rest) {
                Ok(request) => {
                    if self.history.recall(request) {
                        self.chat.push("stat", "Searching saved conversations…");
                    } else {
                        self.chat.push("err", "History reader is busy; try recall when it finishes.");
                    }
                }
                Err(error) => self.chat.push("err", &error.to_string()),
            }
            return;
        }
        if name == "telegram" {
            if let Err(e) = rook_core::telegram::arguments(rest) {
                return self.chat.push("err", &e.to_string());
            }
            if self.history.telegram(rest) {
                self.chat.push("stat", "Reading Telegram deliveries…");
            } else {
                self.chat.push("err", "History worker is busy; retry when it finishes.");
            }
            return;
        }
        if name == "events" {
            if let Err(e) = rook_core::inbound::arguments(rest) {
                return self.chat.push("err", &e.to_string());
            }
            if self.history.events(rest) {
                self.chat.push("stat", "Reading inbound events…");
            } else {
                self.chat.push("err", "History worker is busy; retry when it finishes.");
            }
            return;
        }
        if name == "mcp-apps" {
            let Some(owner) = self.chat.session else {
                return self.chat.push("err", "Start or resume a session first.");
            };
            let reply = self.source.mcp_apps_command(owner, rest).unwrap_or_else(|e| e.to_string());
            self.chat.push("stat", &reply);
            return;
        }
        if name == "presets" {
            let result = self.source.presets_command(rest);
            self.chat.push("stat", &result.unwrap_or_else(|e| e.to_string()));
            return;
        }
        if name == "preset" {
            if self.chat.busy || self.chat.prompt_retry.pending() {
                return self.chat.push(
                    "err",
                    "Finish the active turn or saved submission before applying preset settings.",
                );
            }
            let request = serde_json::json!({"action":"get","name":rest.trim()}).to_string();
            let result = self
                .source
                .presets_command(&request)
                .and_then(|text| Ok(serde_json::from_str::<serde_json::Value>(&text)?));
            match result {
                Ok(reply) => {
                    let preset: Result<rook_core::presets::Preset, _> =
                        serde_json::from_value(reply["preset"].clone());
                    match preset {
                        Ok(preset) => {
                            if preset.model.is_some() || preset.effort.is_some() {
                                let model = preset
                                    .model
                                    .clone()
                                    .or_else(|| self.shared.model.borrow().clone())
                                    .unwrap_or_else(|| self.model.clone());
                                if !self.run_on_with_effort(&model, preset.effort) {
                                    return;
                                }
                            }
                            self.chat.input.set(&preset.prompt);
                            self.chat.push("stat", "Preset loaded into the draft. Review settings and press Enter to submit. F8 loads presets while retaining an existing draft.");
                        }
                        Err(e) => self.chat.push("err", &e.to_string()),
                    }
                }
                Err(e) => self.chat.push("err", &e.to_string()),
            }
            return;
        }
        if name == "recipes" {
            let Some(owner) = self.chat.session else {
                return self.chat.push("err", "start or resume a session before recipe inspection");
            };
            if let Err(error) = rook_core::composite_recipes::arguments(rest) {
                return self.chat.push("err", &error.to_string());
            }
            if self.history.recipes(owner, rest) {
                self.chat.push("stat", "Reading recipe stages…");
            } else {
                self.chat.push("err", "History worker is busy; retry when it finishes.");
            }
            return;
        }
        if name == "environment" {
            let Some(owner) = self.chat.session else {
                return self.chat.push("err", "start or resume a session before environment inspection");
            };
            if let Err(error) = rook_core::environments::arguments(rest) {
                return self.chat.push("err", &error.to_string());
            }
            if self.history.environment(owner, rest) {
                self.chat.push("stat", "Reading execution environment…");
            } else {
                self.chat.push("err", "History worker is busy; retry when it finishes.");
            }
            return;
        }
        if name == "learning" {
            let Some(owner) = self.chat.session else {
                return self.chat.push("err", "start or resume a session before learning review");
            };
            if let Err(error) = rook_core::learning::arguments(rest) {
                return self.chat.push("err", &error.to_string());
            }
            if self.history.learning(owner, rest) {
                self.chat.push("stat", "Reading knowledge proposals…");
            } else {
                self.chat.push("err", "History worker is busy; retry when it finishes.");
            }
            return;
        }
        if name == "experiment" {
            let Some(owner) = self.chat.session else {
                return self.chat.push("err", "start or resume a session before experiments");
            };
            if let Err(error) = rook_core::experiments::arguments(rest) {
                return self.chat.push("err", &error.to_string());
            }
            if self.history.experiment(owner, rest) {
                self.chat.push("stat", "Reading experiment tree…");
            } else {
                self.chat.push("err", "History worker is busy; retry when it finishes.");
            }
            return;
        }
        if name == "shell-undo" {
            let Some(owner) = self.chat.session else {
                return self.chat.push("err", "start or resume a session before shell undo");
            };
            if let Err(error) = rook_core::shell_undo::arguments(rest) {
                return self.chat.push("err", &error.to_string());
            }
            if self.history.shell_undo(owner, rest) {
                self.chat.push("stat", "Reading shell receipts…");
            } else {
                self.chat.push("err", "History worker is busy; retry shell undo when it finishes.");
            }
            return;
        }
        if name == "review" {
            let Some(owner) = self.chat.session else {
                return self.chat.push("err", "start or resume a session before review");
            };
            if let Err(error) = rook_core::review::arguments(rest) {
                return self.chat.push("err", &error.to_string());
            }
            if self.history.review_changes(owner, rest) {
                self.chat.push("stat", "Reading retained review sources…");
            } else {
                self.chat.push("err", "History worker is busy; retry review when it finishes.");
            }
            return;
        }
        if name == "tree" {
            let session = if rest.trim().is_empty() {
                self.chat.session
            } else {
                match rook_store::parse_session_id(rest.trim()) {
                    Some(id) => Some(id),
                    None => return self.chat.push("err", "use /tree [session-id]"),
                }
            };
            self.overlay = Some(Overlay::History);
            self.history.open_tree(session, self.chat.session);
            return;
        }
        if name == "context" {
            let window = if rest.trim().is_empty() {
                None
            } else {
                match rest.trim().parse::<usize>() {
                    Ok(window) => Some(window),
                    Err(_) => return self.chat.push("err", "use /context [window-tokens]"),
                }
            };
            self.context.open(&self.source, self.connection_epoch, self.chat.session, window);
            self.overlay = Some(Overlay::Context);
            return;
        }
        if name == "summary-draft" {
            let Some(from) = self.chat.session else {
                return self.chat.push("err", "open a source conversation first");
            };
            let Some(target) = rook_store::parse_session_id(rest.trim()) else {
                return self.chat.push("err", "use /summary-draft TARGET_SESSION");
            };
            match self.source.branch_summary_draft(from, target) {
                Ok(draft) => {
                    self.summary_boundary = Some((from, target, draft.source_through));
                    self.chat.push("stat", &format!("{}\n\nReview and edit this draft, then use /summary {} <reviewed text>. The source boundary is pinned.", draft.text, rook_store::format_session_id(target)));
                }
                Err(error) => self.chat.push("err", &error.to_string()),
            }
            return;
        }
        if name == "summary-suggest" {
            let Some(from) = self.chat.session else {
                return self.chat.push("err", "open a source conversation first");
            };
            let Some(target) = rook_store::parse_session_id(rest.trim()) else {
                return self.chat.push("err", "use /summary-suggest TARGET_SESSION");
            };
            if self.history.suggest(from, target) {
                self.chat.push("stat", "Generating a bounded historical summary draft for review…");
            } else {
                self.chat.push("err", "History worker is busy; try again after the current read finishes.");
            }
            return;
        }
        if name == "summary" || name == "summary-at" {
            let Some(from) = self.chat.session else {
                return self.chat.push("err", "open a source conversation first");
            };
            let Some((target, remaining)) = rest.trim().split_once(' ') else {
                return self.chat.push("err", "use /summary TARGET_SESSION reviewed text, or /summary-at TARGET_SESSION SOURCE_EVENT reviewed text");
            };
            let Some(target) = rook_store::parse_session_id(target) else {
                return self.chat.push("err", "invalid target session ID");
            };
            let (through, text) = if name == "summary-at" {
                let Some((seq, text)) = remaining.split_once(' ') else {
                    return self
                        .chat
                        .push("err", "use /summary-at TARGET_SESSION SOURCE_EVENT reviewed text");
                };
                let Ok(seq) = seq.parse::<u64>() else {
                    return self.chat.push("err", "invalid source event number");
                };
                (Some(seq), text)
            } else {
                (
                    self.summary_boundary.and_then(|(source, to, through)| {
                        (source == from && to == target).then_some(through)
                    }),
                    remaining,
                )
            };
            match self.source.transfer_branch_summary_at(from, target, through, text) {
                Ok(event) => {
                    self.summary_boundary = None;
                    self.chat.push("stat", &format!("Saved attributed summary in {} at event #{event}. Switch with /tree; verify historical file and test claims in the current workspace.", rook_store::format_session_id(target)));
                }
                Err(error) => self.chat.push("err", &error.to_string()),
            }
            return;
        }
        if name == "turns" {
            let before = if rest.trim().is_empty() {
                None
            } else {
                match rest.trim().parse::<u64>() {
                    Ok(before) => Some(before),
                    Err(_) => return self.chat.push("err", "use /turns [event-number]"),
                }
            };
            self.overlay = Some(Overlay::History);
            self.history.open_turns(self.chat.session, before, self.chat.session);
            return;
        }
        if name == "queue" {
            self.overlay = Some(Overlay::Queue);
            self.queue.open(self.chat.session);
            return;
        }
        if name == "mcp" {
            for (prefix, logout) in [("login ", false), ("logout ", true)] {
                if let Some(server) =
                    rest.trim().strip_prefix(prefix).map(str::trim).filter(|s| !s.is_empty())
                {
                    self.overlay = Some(Overlay::Mcp);
                    self.mcp.authenticate(server.to_owned(), logout);
                    return;
                }
            }
            let name = if rest.trim().is_empty() {
                None
            } else if let Some(name) =
                rest.trim().strip_prefix("reconnect ").map(str::trim).filter(|s| !s.is_empty())
            {
                Some(name.to_owned())
            } else {
                return self.chat.push("err", "usage: /mcp [reconnect|login|logout <name>]");
            };
            self.overlay = Some(Overlay::Mcp);
            self.mcp.request(name);
            return;
        }
        if name == "task" {
            let said = if self.source.here().is_some() {
                "Durable tasks require the shared daemon: reopen with `rook tui` (without --alone).".into()
            } else {
                crate::commands::tasks::slash(rest, self.source.workspace()).unwrap_or_else(|e| e.to_string())
            };
            self.chat.push("stat", &said);
            return;
        }
        if name == "background" {
            let Some(session) = self.chat.session else {
                return self.chat.push("err", "start or resume a session first");
            };
            if self.history.background(session, rest, self.shared.jobs.clone()) {
                self.chat.push("stat", "Reading background work in the history worker…");
            } else {
                self.chat.push("err", "History worker busy or arguments too long; try again.");
            }
            return;
        }
        if name == "diagnostics" {
            let said = match self.chat.session {
                Some(session) => {
                    self.source.diagnostics_command(session, rest).unwrap_or_else(|e| e.to_string())
                }
                None => "start or resume a session first".into(),
            };
            self.chat.push("stat", &said);
            return;
        }
        if name == "attention" {
            let query =
                rook_core::attention::Query { after: (!rest.is_empty()).then(|| rest.into()), limit: None };
            self.request_attention(query);
            return;
        }
        if name == "daemon" {
            match self.source.drain_command(rest).and_then(|view| Ok(serde_json::to_string_pretty(&view)?)) {
                Ok(text) => self.chat.push("stat", &text),
                Err(error) => self.chat.push("err", &error.to_string()),
            }
            return;
        }
        if name == "results" {
            let Some(session) = self.chat.session else {
                return self.chat.push("err", "start or resume a session first");
            };
            match self
                .source
                .delegated_results(session)
                .and_then(|value| Ok(serde_json::to_string_pretty(&value)?))
            {
                Ok(text) => self.chat.push("stat", &text),
                Err(error) => self.chat.push("err", &error.to_string()),
            }
            return;
        }
        if name == "copy" {
            let Some(session) = self.chat.session else {
                return self.chat.push("err", "start or resume a session first");
            };
            let result = crate::clipboard::arguments(rest)
                .and_then(|summary| self.source.last_answer(session, summary))
                .map(|answer| crate::clipboard::copy(&answer));
            match result {
                Ok(text) => self.chat.push("stat", &text),
                Err(error) => self.chat.push("err", &error.to_string()),
            }
            return;
        }
        if name == "export-preview" {
            let Some(session) = self.chat.session else {
                return self.chat.push("err", "start or resume a session first");
            };
            if self.history.export_preview(session, rest) {
                self.chat.push("stat", "Preparing export content preview…");
            } else {
                self.chat.push("err", "History reader is busy or preview arguments exceed 4096 bytes.");
            }
            return;
        }
        if name == "export-html" {
            let Some(session) = self.chat.session else {
                return self.chat.push("err", "start or resume a session first");
            };
            match crate::commands::html_export::slash_arguments(rest) {
                Ok((from, through, path, profile)) => {
                    if self.history.export(session, from, through, path, profile) {
                        self.chat
                            .push("stat", "Preparing a bounded local HTML export in the history reader…");
                    } else {
                        self.chat.push("err", "History reader is busy; try export again when it finishes.");
                    }
                }
                Err(error) => self.chat.push("err", &error.to_string()),
            }
            return;
        }
        if name == "recovery" {
            let said = match self.chat.session {
                Some(session) => {
                    self.source.recovery_command(session, rest).unwrap_or_else(|e| e.to_string())
                }
                None => "start or resume a session first".into(),
            };
            self.chat.push("stat", &said);
            return;
        }
        if name == "worktree" {
            let Some(parent) = self.chat.session else {
                return self.chat.push("err", "start or resume the parent session first");
            };
            if let Err(e) = crate::commands::sessions::worktree_arguments(rest) {
                return self.chat.push("err", &e.to_string());
            }
            if self.history.worktree(parent, rest) {
                self.chat.push("stat", "Preparing worktree diagnosis/restoration in the history worker…");
            } else {
                self.chat.push("err", "History worker is busy; try again when it finishes.");
            }
            return;
        }
        let configured = crate::turn_options::configure(command, &mut self.shared.output.borrow_mut());
        if let Some(result) = configured {
            self.chat.push("stat", &result.unwrap_or_else(|e| e.to_string()));
            return;
        }
        // The slash commands read and write this process's store directly, so a
        // window reading through a daemon says so rather than half-working.
        let Some(rook) = self.source.here().cloned() else {
            return self.chat.push("stat", &format!("  {NOT_HERE}"));
        };
        // The first /new is itself the session creation. Do not allocate an
        // empty session merely to pass an ID to the slash dispatcher.
        let mut session = match self.chat.session {
            Some(id) => id,
            None => {
                let title = match (name, rest.trim()) {
                    ("new", "") => "chat",
                    ("new", title) => title,
                    _ => "",
                };
                match start_local_chat(&rook, title, self.picker.initial.as_ref()) {
                    Ok(id) => {
                        self.picker.initial = None;
                        if name == "new" {
                            self.continue_known(id, title.to_string(), 0);
                            self.reload();
                            return;
                        }
                        id
                    }
                    Err(error) => return self.chat.push("err", &error.to_string()),
                }
            }
        };
        let initial_session = session;
        let said = self.runtime.block_on(crate::chat::dispatch(&rook, &mut session, &self.shared, command));
        // A command that moved this window to another session — `/session
        // <id>`, `/new` — takes the pane with it. Continuing a conversation in
        // a window showing somebody else's is continuing it blind.
        self.chat.session = Some(session);
        if initial_session != session {
            self.recall_conversation(session, None);
            self.restore_local_selection(session);
        }
        match said {
            Ok(said) if said.quit => self.quit = true,
            Ok(said) => {
                for line in said.text.lines() {
                    self.chat.push("stat", line);
                }
                self.reload();
            }
            Err(e) => self.chat.push("err", &format!("{e}")),
        }
    }

    /// Continue the selected session in the chat tab.
    ///
    /// Works in a window that reads through a daemon as well, where the slash
    /// command cannot: switching is this window's own state and the transcript
    /// is a routed read, so neither needs the store to be here.
    fn continue_selected(&mut self) {
        let Some(session) = self.session_state.selected().and_then(|at| self.sessions.get(at)) else {
            return;
        };
        self.continue_known(session.meta.id, session.meta.title.clone(), session.meta.next_seq);
    }

    fn continue_known(&mut self, id: u128, title: String, next_seq: u64) {
        self.switch_read.cancel();
        if self.chat.busy && self.source.here().is_some() {
            self.chat.push("stat", "  a turn is running here — stop it or let it finish first");
            self.overlay = None;
            return;
        }
        if self.chat.session != Some(id) && self.source.daemon_base().is_some() {
            // A new socket epoch excludes already queued source frames, even
            // errors or snapshots which do not carry a matching session ID.
            // Disconnecting the observer leaves the daemon's turn running.
            self.detach_daemon_observer();
        }
        self.chat.busy = false;
        if self.chat.session != Some(id) {
            self.chat.stop_attempt = None;
        }
        let recovered_stop = if self.chat.stop_attempt.is_none() {
            self.stop_retry.as_ref().map(|journal| journal.load(id))
        } else {
            None
        };
        self.chat.pending = None;
        self.chat.asking = None;
        self.chat.private.clear();
        self.chat.running_calls = Default::default();
        self.chat.spent = None;
        self.chat.joining = self.source.daemon_base().map(|_| id);
        self.picker.initial = None;
        self.chat.session = Some(id);
        self.recall_conversation(id, Some(next_seq));
        self.restore_local_selection(id);
        match recovered_stop {
            Some(Ok(Some(attempt))) => {
                self.chat.push(
                    "stat",
                    &format!(
                        "  saved Stop ID {} has uncertain delivery · /retry-stop or /discard-stop",
                        attempt.id
                    ),
                );
                self.chat.stop_attempt = Some(attempt);
            }
            Some(Err(error)) => self.chat.push("err", &format!("Could not read saved Stop retry: {error}")),
            _ => {}
        }
        self.chat.push(
            "stat",
            &format!(
                "  continuing {} — {}",
                rook_store::format_session_id(id),
                match title.trim() {
                    "" => "(untitled)",
                    named => named,
                }
            ),
        );
        // And join whatever the daemon is running there. A turn belongs to the
        // daemon, so a session switched to may already be working — and a
        // window that showed its transcript and none of its progress was the
        // half of this that made switching useless.
        let joining = ClientMessage::Attach { session: rook_store::format_session_id(id) };
        match &self.chat.remote {
            Some(say) => {
                let _ = say.send(joining);
            }
            None if self.source.daemon_base().is_some() => {
                self.talk_to_daemon(joining);
            }
            None => {}
        }
        self.overlay = None;
    }

    fn apply_history_actions(&mut self) {
        if let Some(quote) = self.history.take_quote(self.chat.session)
            && self.overlay == Some(Overlay::History)
        {
            self.chat.input.paste(&format!("\n\n{quote}"));
            self.overlay = None;
            self.status = "Quote inserted in draft; Enter sends".into();
            self.chat.push("stat", "Quote inserted in draft; Enter sends");
        }
        if let Some(branch) = self.history.take_session(self.chat.session)
            && self.overlay == Some(Overlay::History)
            && let Some(id) = rook_store::parse_session_id(&branch.id)
        {
            self.continue_known(id, branch.title, branch.next_seq);
        }
        while let Some((forked, current)) = self.history.take_forked(self.chat.session) {
            if !current || self.overlay != Some(Overlay::History) || !self.can_load_branch() {
                self.chat.push(
                    "stat",
                    &format!(
                        "Created branch {}; open it from /tree. Current draft retained.",
                        forked.node.id
                    ),
                );
            } else if let Some(id) = rook_store::parse_session_id(&forked.node.id) {
                self.continue_known(id, forked.node.title, forked.node.next_seq);
                if let Some(draft) = forked.draft {
                    self.chat.input.set(&draft.text);
                    let count = draft.attachments.len();
                    self.shared.output.borrow_mut().attachments = draft.attachments;
                    self.chat.push("stat", &format!("Historical message loaded with {count} attachments; Enter submits in the new branch. Workspace files unchanged."));
                    if let Some(notice) = draft.notice {
                        self.chat.push("stat", &notice);
                    }
                }
            }
        }
    }

    fn can_load_branch(&self) -> bool {
        let options = self.shared.output.borrow();
        self.chat.input.as_str().is_empty()
            && self.chat.unsent.is_none()
            && !self.chat.prompt_retry.pending()
            && options.attachments.is_empty()
            && options.recipe.is_none()
            && options.output.is_none()
            && options.output_schema.is_none()
            && !(self.chat.busy && self.source.here().is_some())
    }

    fn detach_daemon_observer(&mut self) {
        self.switch_read.cancel();
        if self.chat.session.is_none()
            && self.chat.prompt_retry.pending()
            && self.chat.prompt_retry.owner().is_none()
        {
            // Capture the most recent explicit correction, including a model
            // chosen after a rejection but before leaving this conversation.
            self.chat.retry_settings = Some((
                self.picker.initial.as_ref().map(|(alias, _)| alias.clone()),
                self.shared.effort.get(),
            ));
        }
        self.chat.prompt_retry.disconnected();
        self.connection_epoch = self.connection_epoch.wrapping_add(1);
        if let Some(observer) = self.turn.take() {
            observer.abort();
        }
        self.chat.remote = None;
    }

    /// Through the stances in the order they are declared, so the key walks
    /// from least latitude to most and wraps — rather than an order of its own,
    /// which is a second list of the same thing.
    fn cycle_stance(&mut self) {
        use rook_tools::policy::Stance;
        let now = self.shared.policy.stance();
        let at = Stance::ALL.iter().position(|s| *s == now).unwrap_or(0);
        let next = Stance::ALL[(at + 1) % Stance::ALL.len()];
        self.shared.policy.set_stance(next);
        self.tell_the_daemon("mode", next.as_str());
        self.chat.push("stat", &format!("  stance: {}", next.as_str()));
    }

    fn accept_selection(&mut self, receipt: rook_core::model_selection::Receipt) {
        if let Some(session) = self.chat.session {
            self.picker.unconfirmed.remove(&session);
        }
        self.endpoint_note = format!(
            "{}{} saved, revision {}; next turn",
            receipt.model,
            receipt.effort.map(|level| format!(" / {}", level.as_str())).unwrap_or_default(),
            receipt.revision
        );
        self.invalidate_settings_read();
        *self.shared.model.borrow_mut() = Some(receipt.model);
        if let Some(effort) = receipt.effort {
            self.shared.effort.set(effort);
        }
        self.chat.push("stat", &self.endpoint_note);
    }

    fn run_on_with_effort(&mut self, name: &str, effort: Option<rook_llm::Effort>) -> bool {
        if self.saving_model() {
            self.chat.push("stat", "Wait for the pending model selection.");
            return false;
        }
        if let Some(session) = self.chat.session {
            let revision = if self.overlay == Some(Overlay::Models) {
                self.picker_revision(session)
            } else {
                self.source.model_selection(session).map(|view| view.revision)
            };
            let receipt = revision.and_then(|expected_revision| {
                self.source.select_model(
                    session,
                    &rook_core::model_selection::Request {
                        effort,
                        id: rook_store::format_session_id(rook_store::new_session_id()),
                        expected_revision,
                        model: name.into(),
                    },
                )
            });
            match receipt {
                Ok(receipt) => {
                    self.accept_selection(receipt);
                    return true;
                }
                Err(error) => {
                    self.picker.unconfirmed.insert(session);
                    self.picker.revision = None;
                    self.endpoint_note = error.to_string();
                    self.chat.push("err", &self.endpoint_note);
                    return false;
                }
            }
        } else {
            let previous = self.picker.initial.as_ref().and_then(|(_, level)| *level);
            self.picker.initial = Some((name.to_owned(), effort.or(previous)));
            self.tell_the_daemon("model", name);
            if let Some(effort) = effort {
                self.tell_the_daemon("effort", effort.as_str());
            }
            self.endpoint_note = format!("the next new session uses {name}");
        }
        self.invalidate_settings_read();
        *self.shared.model.borrow_mut() = Some(name.to_string());
        if let Some(effort) = effort {
            self.shared.effort.set(effort);
        }
        self.chat.push("stat", &self.endpoint_note);
        true
    }

    fn cycle_effort(&mut self) {
        self.invalidate_settings_read();
        let next = picker::cycle_level(self.shared.effort.get(), None).expect("all efforts are selectable");
        self.shared.effort.set(next);
        if let Some((_, level)) = &mut self.picker.initial {
            *level = Some(next);
        }
        self.tell_the_daemon("effort", next.as_str());
        self.chat.push("stat", &format!("  effort requested: {}", next.as_str()));
    }

    fn offer_private(&mut self, prompt: rook_proto::SecretPrompt) {
        crate::notify::status(crate::notify::Status::Secret);
        if self.chat.private.len() >= 32 || self.chat.private.iter().any(|d| d.prompt.id == prompt.id) {
            return;
        }
        crate::notify::attention();
        self.chat.private.push_back(crate::private_input::Draft::new(prompt));
    }

    fn submit_private(&mut self, status: rook_proto::SecretStatus) {
        let Some(draft) = self.chat.private.pop_front() else {
            return;
        };
        let relay = self.to_loop.clone();
        let epoch = self.connection_epoch;
        let session = self.chat.session;
        if let Some(base) = self.source.daemon_base().map(str::to_owned) {
            self.runtime.spawn(async move {
                let result =
                    crate::private_input::submit_remote(&base, &draft.prompt, status, draft.value(status))
                        .await;
                let _ = relay.send(TurnEvent::PrivateResult(epoch, session, result));
            });
        } else if let Some(input) = self.asker.private_input().cloned() {
            self.runtime.spawn_blocking(move || {
                let result =
                    input.respond(&draft.prompt.id, &draft.prompt.session, status, draft.value(status));
                let _ = relay.send(TurnEvent::PrivateResult(epoch, session, result));
            });
        }
    }

    fn answer(&mut self) {
        let Some(mut asking) = self.chat.asking.take() else { return };
        let answer = asking.record(&self.chat.input.take());
        self.chat.push("stat", &format!("  {} → {}", answer.question, display(&answer.chosen)));
        match (asking.complete(), &self.chat.remote) {
            (false, _) => self.chat.asking = Some(asking),
            (true, Some(say)) => {
                let answers = asking.chosen.clone();
                let _ = say.send(ClientMessage::Answers { id: asking.id.clone(), answers });
            }
            (true, None) => self.asker.answer(&asking.id, asking.chosen),
        }
    }

    fn unconfirmed_model(&self) -> bool {
        self.chat.session.is_some_and(|id| self.picker.unconfirmed.contains(&id))
    }

    fn follow_up_session(&self) -> Result<u128> {
        anyhow::ensure!(!self.unconfirmed_model(), "Confirm the model with F10 before queuing a follow-up.");
        anyhow::ensure!(
            self.chat.asking.is_none(),
            "Answer the current question before queuing a follow-up."
        );
        let options = self.shared.output.borrow();
        anyhow::ensure!(
            options.attachments.is_empty()
                && options.recipe.is_none()
                && options.output.is_none()
                && options.output_schema.is_none(),
            "Follow-ups accept text only; clear attachments, recipe and output settings first."
        );
        self.chat.session.ok_or_else(|| anyhow::anyhow!("start or open a session first"))
    }

    fn follow_up(&mut self) {
        if self.chat.input.as_str().trim().is_empty() {
            return;
        }
        // The queue reserves and bounds the text before history copies it. On
        // refusal the original draft (and its undo history) remains editable.
        let result = self
            .follow_up_session()
            .and_then(|session| self.queue.submit(session, self.chat.input.as_str().trim(), true));
        match result {
            Ok(()) => {
                let draft = self.chat.input.take();
                let prompt = format!("/followup {}", draft.trim());
                if self.chat.history.last() != Some(&prompt) {
                    self.chat.history.push(prompt.clone());
                    remember_prompt(&prompt);
                }
                self.chat.recalled = None;
                self.chat.draft.clear();
                self.chat.push("stat", "Submitting follow-up; /queue shows its status.");
            }
            Err(error) => self.chat.push("err", &error.to_string()),
        }
    }

    fn send(&mut self) {
        let typed = self.chat.input.as_str().trim();
        if self.switching()
            && !matches!(
                slash(typed).and_then(|s| s.split_whitespace().next()),
                Some("session" | "new" | "quit" | "help" | "stop" | "retry-stop" | "discard-stop")
            )
        {
            self.chat.push(
                "stat",
                "Opening session. Draft kept. Send again after switching or press Esc to cancel.",
            );
            return;
        }
        if self.chat.unsent.is_some() && (slash(typed).is_none() || rook_core::agent::carrying_on(typed)) {
            self.chat.push("stat", "Resolve the previous unsent draft with /retry or /discard first.");
            return;
        }
        if self.saving_model()
            && !matches!(
                slash(typed),
                Some("retry-stop" | "discard-stop" | "stop" | "quit" | "help" | "model")
            )
        {
            self.chat
                .push("stat", "Model selection pending. Your draft is kept. Send again after confirmation.");
            return;
        }
        if self.unconfirmed_model()
            && (slash(typed).is_none()
                || rook_core::agent::carrying_on(typed)
                || typed.starts_with("/goal ")
                || typed.starts_with("/followup ")
                || (typed == "/retry" && self.chat.unsent.is_none()))
        {
            self.chat.push(
                "stat",
                "Model selection unconfirmed. Draft kept. Choose a model with F10 or /model before sending.",
            );
            return;
        }
        if let Some(question) = crate::chat::side_question(typed) {
            if question.len() > rook_proto::aside::MAX_QUESTION_BYTES {
                self.chat.push("err", &format!(
                    "Side question has {} UTF-8 bytes (limit {}). Shorten it or use /attach-context <path> in a new turn.",
                    question.len(), rook_proto::aside::MAX_QUESTION_BYTES
                ));
                return;
            }
            self.send_aside(question.into());
            return;
        }
        if self.shared.mcp.pending_connections() != 0
            && !typed.is_empty()
            && (slash(typed).is_none() || rook_core::agent::carrying_on(typed))
        {
            self.chat.push("stat", "MCP servers are still connecting. Your draft is kept; send it again when startup finishes. /mcp shows connection status.");
            return;
        }
        if self.source.daemon_base().is_some()
            && self.chat.input.as_str().len() > rook_core::attachments::MAX_FRAME_BYTES
        {
            self.chat.push("err", "Prompt exceeds the 16 MiB socket frame limit.");
            return;
        }
        let prompt = self.chat.input.take().trim().to_string();
        if prompt.is_empty() {
            return;
        }
        if self.source.daemon_base().is_some()
            && !self.chat.busy
            && self.chat.prompt_retry.pending()
            && (slash(&prompt).is_none()
                || prompt.starts_with("/goal ")
                || rook_core::agent::carrying_on(&prompt))
        {
            self.chat.push("err", "Resolve the saved prompt with /retry or /discard first.");
            self.chat.input.set(&prompt);
            return;
        }
        // Kept whatever happens to it next — a refused turn is the one most
        // worth having back — and never twice in a row, which is the only
        // duplicate a history walk trips over.
        if self.chat.history.last() != Some(&prompt) {
            self.chat.history.push(prompt.clone());
            remember_prompt(&prompt);
        }
        self.chat.recalled = None;
        self.chat.draft.clear();
        if let Some(text) = prompt.strip_prefix("/followup ") {
            let result =
                self.follow_up_session().and_then(|session| self.queue.submit(session, text.trim(), true));
            match result {
                Ok(()) => self.chat.push("stat", "Submitting follow-up; /queue shows its status."),
                Err(error) => {
                    self.chat.push("err", &error.to_string());
                    self.chat.input.set(&prompt);
                }
            }
            return;
        }
        if let Some(command @ ("retry" | "discard")) = slash(&prompt)
            && self.source.daemon_base().is_some()
        {
            self.command(command);
            return;
        }
        if let Some(command) = slash(&prompt)
            && self.source.daemon_base().is_some()
            && (command == "new" || command.starts_with("session ") || command == "goal")
        {
            self.command(command);
            return;
        }
        if prompt.strip_prefix("/goal ").is_some_and(|goal| !goal.trim().is_empty())
            && self.source.daemon_base().is_some()
        {
            self.chat.push("you", &prompt);
            if self.chat.busy {
                match self.chat.interject(&prompt, false, &self.shared.interjections) {
                    Ok(()) => self.chat.push("stat", Chat::QUEUED),
                    Err(error) => {
                        self.chat.push("err", &error.to_string());
                        self.chat.input.set(&prompt);
                    }
                }
            } else {
                self.chat.began();
                self.send_to_daemon(prompt);
            }
            return;
        }
        // A sentence typed while a turn runs goes to the turn. Slash commands
        // instead act here; `/followup` and `/goal` have explicit paths above.
        if let Some(command) = slash(&prompt)
            && (command == "queue"
                || command == "summary"
                || command.starts_with("summary ")
                || command == "summary-at"
                || command.starts_with("summary-at ")
                || command == "summary-draft"
                || command.starts_with("summary-draft ")
                || command == "summary-suggest"
                || command.starts_with("summary-suggest ")
                || command == "mcp"
                || command.starts_with("mcp ")
                || command == "task"
                || command.starts_with("task ")
                || command == "background"
                || command.starts_with("background ")
                || command == "diagnostics"
                || command.starts_with("diagnostics ")
                || command == "export-html"
                || command == "worktree"
                || command == "environment"
                || command.starts_with("environment ")
                || command == "learning"
                || command.starts_with("learning ")
                || command == "experiment"
                || command.starts_with("experiment ")
                || command == "shell-undo"
                || command.starts_with("shell-undo ")
                || command == "review"
                || command.starts_with("review ")
                || command.starts_with("worktree ")
                || command.starts_with("export-html "))
        {
            self.command(command);
            return;
        }
        if self.chat.busy {
            self.chat.push("you", &prompt);
            // Slash commands act on this window or its settings. Their text is
            // not a correction for the model to receive as a later user turn.
            // `/goal` and `/followup` took their explicit paths above.
            if let Some(command) = slash(&prompt) {
                if let Some(why) = while_running(command) {
                    self.chat.push("stat", &format!("  not while a turn is running: {why}"));
                } else {
                    self.command(command);
                }
                self.chat.scroll = 0;
                return;
            }
            let result = match self.chat.session {
                Some(session) => self.queue.submit(session, &prompt, false),
                None => {
                    self.chat.interject(&prompt, self.source.here().is_some(), &self.shared.interjections)
                }
            };
            match result {
                Ok(()) => self.chat.push(
                    "stat",
                    if self.chat.session.is_some() {
                        "  submitting · /queue retains the ID until confirmation"
                    } else {
                        Chat::QUEUED
                    },
                ),
                Err(error) => {
                    self.chat.push("err", &error.to_string());
                    self.chat.input.set(&prompt);
                }
            }
            self.chat.scroll = 0;
            return;
        }
        // Side questions were dispatched before the foreground busy check.
        // Other slash commands use the same implementation as the plain CLI.
        // A command is one line. Pasted text that happens to start with a path
        // is not `/Users/...` the command, and reading it as one would answer a
        // paste with "no such command".
        // `/continue` is a prompt rather than a command: what it does is start
        // a turn, in the session already open, with a fresh allowance. A limit
        // is not a verdict on the task and the work is still in the session.
        let resume = rook_core::agent::carrying_on(&prompt);
        let prompt = match resume {
            true => rook_core::agent::CARRY_ON.to_string(),
            false => prompt,
        };
        if let Some(command) = slash(&prompt) {
            self.chat.push("you", &prompt);
            return self.command(command);
        }
        self.chat.push("you", if resume { "/continue" } else { &prompt });
        self.chat.began();
        self.chat.scroll = 0;

        let Some(rook) = self.source.here().cloned() else {
            return self.send_to_daemon(prompt);
        };
        let to_loop = self.to_loop.clone();
        let approver = self.approver.clone();
        let asker = self.asker.clone();
        let policy = self.shared.policy.clone();
        let effort = self.shared.effort.get();
        let output = crate::turn_options::for_turn(&mut self.shared.output.borrow_mut());
        // Taken here rather than in the task, because the task owns none of
        // this window and a `RefCell` does not cross into one.
        let named = self.shared.model.borrow().clone();
        let servers = self.shared.servers.clone();
        let mcp = self.shared.mcp.clone();
        let jobs = self.shared.jobs.clone();
        let interjections = self.shared.interjections.clone();
        let session = self.chat.session;
        let yes = self.shared.yes;
        let initial = self.picker.initial.clone();

        self.turn = Some(self.runtime.spawn(async move {
            let prepared = (|| {
                let session = match session {
                    Some(id) => id,
                    None => {
                        let id = start_local_chat(&rook, "", initial.as_ref())?;
                        let _ = to_loop.send(TurnEvent::Started(id));
                        id
                    }
                };
                rook.provider_for_turn(session, named.as_deref()).map(|provider| (session, provider))
            })();
            let (session, provider) = match prepared {
                Ok(pair) => pair,
                Err(e) => {
                    let _ = to_loop.send(TurnEvent::NotSubmitted {
                        message: e.to_string(),
                        prompt: if resume { "/continue".into() } else { prompt },
                        attachments: output.attachments,
                    });
                    return;
                }
            };

            let mut agent = AgentLoop::new(&rook, provider.into(), session);
            agent.options = output;
            agent.effort = effort;
            if yes {
                agent.allow_everything_not_denied();
            } else {
                agent.policy = policy;
                agent.approver = approver;
                agent.ask_via(asker);
            }
            agent.interjections = interjections;
            rook_core::agent::equip(&mut agent, servers, &mcp, jobs);

            let emit = to_loop.clone();
            // Before the loop borrows the agent: a call names its paths the way
            // somebody standing in this project would.
            let here = rook.workspace.clone();
            let result = agent
                .run_with(&prompt, |progress| {
                    let event = match progress {
                        // Coalesced committed-note notifications drive the
                        // local widget; full snapshots never queue unbounded.
                        Progress::ExtensionUi(_) => return,
                        Progress::Delta(Delta::Text(text)) => TurnEvent::Text(text.clone()),
                        Progress::Delta(Delta::Reasoning(text)) => TurnEvent::Reasoning(text.clone()),
                        Progress::Delta(Delta::ToolCall(call)) => TurnEvent::Tool {
                            name: call.name.clone(),
                            said: tool_line(&call.name, Some(&call.arguments), &here),
                        },
                        Progress::Delegated { task, done, total } => {
                            TurnEvent::Agent(format!("  [{done}/{total}] {task}"))
                        }
                        Progress::Delegating { at, doing } => {
                            TurnEvent::Agent(format!("    {}", rook_core::calls::delegating(at, doing)))
                        }
                        Progress::FollowUp { id } => TurnEvent::FollowUp(id.into()),
                        Progress::Working { said, .. } => TurnEvent::Working(said.to_string()),
                        // The window draws its own line for a silent model and
                        // has since before this existed; what it could not do
                        // was know how long that silence may last, because the
                        // size of the prompt is not something this side sees.
                        // This is that number, from the turn that will enforce
                        // it.
                        Progress::Waiting { patience, .. } => TurnEvent::Waiting(patience),
                        Progress::ProviderWait { wait } => TurnEvent::Working(
                            wait.map_or("provider wait ended".into(), |wait| wait.describe()),
                        ),
                        Progress::Heard { text, receipt } => {
                            TurnEvent::Heard(text.to_string(), receipt.cloned())
                        }
                        Progress::Step { at, of } => TurnEvent::Step(at, of),
                        Progress::ToolDone { name, failed, result_seq } => {
                            TurnEvent::ToolDone(name.to_string(), failed, result_seq)
                        }
                        Progress::Delta(Delta::Effort(report)) => TurnEvent::Effort(report.describe()),
                        Progress::Context { used, size } => TurnEvent::Context { used, size },
                        Progress::Spent { input, output, cached } => {
                            TurnEvent::Spent { input, output, cached }
                        }
                        Progress::Turn { .. }
                        | Progress::PromptAdmitted { .. }
                        | Progress::Delta(
                            Delta::Done { .. }
                            | Delta::ReasoningDone(_)
                            | Delta::Dispatch(_)
                            | Delta::IncompleteDetails(_)
                            | Delta::ResponseMetadata { .. },
                        ) => return,
                    };
                    let _ = emit.send(event);
                })
                .await;

            if let Ok(outcome) = &result {
                let _ = to_loop.send(TurnEvent::FinalReply(outcome.reply.clone()));
            }
            let _ = match result {
                Ok(outcome) => to_loop.send(TurnEvent::Done(format!(
                    "{}{}{}[{} steps · {} in / {} out{}]",
                    rook_core::agent::why_it_stopped(&outcome.stopped)
                        .map(|why| format!("  {why}\n"))
                        .unwrap_or_default(),
                    outcome.changed_note().map(|n| format!("  {n}\n")).unwrap_or_default(),
                    outcome.memory_note().map(|n| format!("{n}\n")).unwrap_or_default(),
                    outcome.steps,
                    outcome.input_tokens,
                    outcome.output_tokens,
                    if outcome.delegated.is_empty() {
                        String::new()
                    } else {
                        format!(" · {} sub-agent(s)", outcome.delegated.len())
                    }
                ))),
                Err(e) => to_loop.send(TurnEvent::Error(e.to_string())),
            };
        }));
    }

    /// Versioning a skill was `rook skills capture` and `rook skills rollback`
    /// in another terminal, with the object id read off a third command's
    /// output. The tab that lists the skills and their versions is where both
    /// belong. Returns whether the key was this tab's.
    fn on_skill_key(&mut self, key: crossterm::event::KeyEvent) -> bool {
        match key.code {
            KeyCode::Char('c') => self.capture_selected_skill(),
            KeyCode::Char('u') => self.roll_back_selected_skill(),
            _ => return false,
        }
        true
    }

    /// Take a version of the skill under the cursor, as it is on disk now.
    fn capture_selected_skill(&mut self) {
        let Some(name) = self.selected_skill() else { return };
        let said = match self.source.capture_skill(&name, Some("captured from the window".into())) {
            Ok((set, object)) => format!(
                "captured {name} as {} — {} file(s)",
                &object[..12.min(object.len())],
                set.files.len()
            ),
            Err(e) => e.to_string(),
        };
        self.skill_note = said;
        self.reload();
    }

    /// Back to the newest capture — which is what an undo means here, and what
    /// the id in `skills rollback <name> <object>` usually spells.
    ///
    /// Rolling back captures what is there first, so this is itself undoable;
    /// the note names that capture, because it is the only way back.
    fn roll_back_selected_skill(&mut self) {
        let Some(name) = self.selected_skill() else { return };
        let Some(newest) = self.skill_versions.first().map(|v| v.object.clone()) else {
            self.skill_note = format!("{name} has no captured version to go back to — `c` takes one");
            return;
        };
        let said = match self.source.rollback_skill(&name, &newest) {
            Ok(done) => format!(
                "rolled {name} back to {} — {} file(s){}",
                &newest[..12.min(newest.len())],
                done.restored,
                match done.undo {
                    Some(undo) => format!(", and what was there is {}", undo.short()),
                    None => String::new(),
                }
            ),
            Err(e) => e.to_string(),
        };
        self.skill_note = said;
        self.reload();
    }

    /// The Memory tab writes as well as reads. The browser can already forget
    /// and the command line can do both, and what the agent believes is the
    /// one thing a person most needs to correct where they are reading it.
    ///
    /// Returns whether the key was this tab's — while a fact is being typed
    /// every key is, `j` and `q` included.
    fn on_memory_key(&mut self, key: crossterm::event::KeyEvent) -> bool {
        match (self.adding.is_some(), key.code) {
            (false, KeyCode::Char('a')) => self.adding = Some(Adding::default()),
            (false, KeyCode::Char('A')) => self.adding = Some(Adding { global: true, ..Adding::default() }),
            (false, KeyCode::Char('d')) => self.forget_selected(),
            (false, KeyCode::Char('u')) => self.restore_forgotten(),
            (false, _) => return false,
            (true, KeyCode::Enter) => self.remember_typed(),
            (true, KeyCode::Esc) => self.adding = None,
            (true, code) => {
                if let Some(adding) = &mut self.adding {
                    match code {
                        KeyCode::Backspace => adding.text.backspace(),
                        KeyCode::Delete => adding.text.delete(),
                        KeyCode::Left => adding.text.left(),
                        KeyCode::Right => adding.text.right(),
                        KeyCode::Home => adding.text.home(),
                        KeyCode::End => adding.text.end(),
                        KeyCode::Char(c) => adding.text.insert(c),
                        _ => {}
                    }
                }
            }
        }
        true
    }

    fn remember_typed(&mut self) {
        let Some(adding) = self.adding.take() else { return };
        let text = adding.text.as_str().trim().to_string();
        if text.is_empty() {
            return;
        }
        let workspace = self.source.workspace().to_path_buf();
        let scope = match adding.global {
            true => rook_core::Scope::Global,
            false => rook_core::Scope::Project(workspace.display().to_string()),
        };
        let fact = rook_core::Fact::new(text, scope);
        let id = fact.id.clone();
        use rook_core::memory::Learned;
        let said = match self.source.remember(fact, &workspace) {
            Ok(Learned::Unchanged) => format!("already remembered as [{id}]"),
            Ok(Learned::ScopedElsewhere(scope)) => {
                format!("[{id}] stays scoped to {}; A adds it globally", scope.label())
            }
            Ok(_) => format!("remembered as [{id}]"),
            Err(e) => e.to_string(),
        };
        self.note(said);
    }

    fn forget_selected(&mut self) {
        let Some(fact) = self.fact_state.selected().and_then(|at| self.facts.get(at)).cloned() else {
            return;
        };
        let said = match self.source.forget(&fact.id) {
            Ok(Some(gone)) => {
                let text = gone.text.chars().take(40).collect::<String>();
                self.forgotten = Some(gone);
                format!("forgot {text:?}; u puts it back")
            }
            Ok(None) => format!("no fact [{}]", fact.id),
            Err(e) => e.to_string(),
        };
        self.note(said);
    }

    /// Back with its tags and its pinning, because it goes back as the fact it
    /// was rather than as one typed again from what the screen showed.
    fn restore_forgotten(&mut self) {
        let Some(fact) = self.forgotten.take() else {
            return self.note("nothing forgotten here to put back".into());
        };
        let workspace = self.source.workspace().to_path_buf();
        let id = fact.id.clone();
        let said = match self.source.remember(fact, &workspace) {
            Ok(_) => format!("[{id}] is back"),
            Err(e) => e.to_string(),
        };
        self.note(said);
    }

    fn note(&mut self, said: String) {
        self.fact_note = said;
        self.reload();
    }

    fn move_selection(&mut self, delta: isize) {
        let (state, len) = match self.overlay {
            Some(Overlay::Calls) => (&mut self.call_state, self.calls.len()),
            Some(Overlay::Sessions) => (&mut self.session_state, self.sessions.len()),
            Some(Overlay::Memory) => (&mut self.fact_state, self.facts.len()),
            Some(Overlay::Checkpoints) => (&mut self.checkpoint_state, self.checkpoints.len()),
            Some(Overlay::Docs) => (&mut self.docs_state, self.docs.len()),
            Some(Overlay::Models) => (&mut self.endpoint_state, self.endpoints.len()),
            Some(Overlay::Skills) => (&mut self.skill_state, self.skills.len()),
            _ => {
                self.transcript_scroll.shift(delta as i16 * 3);
                return;
            }
        };
        if len == 0 {
            return;
        }
        let current = state.selected().unwrap_or(0) as isize;
        let next = (current + delta).clamp(0, len as isize - 1) as usize;
        let next = if self.overlay == Some(Overlay::Sessions) && !self.expanded_sessions {
            let from = current as usize;
            let visible = |&at: &usize| {
                self.session_rows[at].depth == 0 || self.waiting.contains(self.sessions[at].meta.id)
            };
            if delta < 0 {
                (0..from).rev().find(visible).unwrap_or(from)
            } else {
                (from + 1..len).find(visible).unwrap_or(from)
            }
        } else {
            next
        };
        if state.selected() == Some(next) {
            return;
        }
        state.select(Some(next));
        if self.overlay == Some(Overlay::Models) {
            self.picker.navigated = true;
            self.picker.page = 0;
        }
        // What the selection is worth reading alongside, loaded with it: a
        // transcript, a skill's versions, a set's pages.
        match self.overlay {
            // A different call, read from the top of its own detail.
            Some(Overlay::Calls) => self.transcript_scroll = PanelScroll::default(),
            Some(Overlay::Sessions) => self.load_transcript(),
            Some(Overlay::Skills) => self.load_versions(),
            Some(Overlay::Docs) => self.load_doc_set(),
            _ => {}
        }
    }

    fn draw(&mut self, f: &mut Frame) {
        // The conversation and one line under it. No tab bar: what somebody
        // came here to do is talk to the agent, and eight names across the top
        // of every screen are eight names in the way of it.
        let [body, footer] = Layout::vertical([Constraint::Min(3), Constraint::Length(1)]).areas(f.area());
        self.draw_chat(f, body);

        // Over the conversation rather than instead of it: what is underneath
        // stays visible at the edges, so opening a pane does not read as
        // having left the place you were.
        if let Some(overlay) = self.overlay {
            // Wide enough that a two-pane view is still readable — these
            // were laid out for a whole screen, and a session's row lost the
            // end of its workspace name at 88 — and short enough that the
            // conversation is visibly still there behind it.
            let area = centred(f.area(), 94, 86);
            f.render_widget(Clear, area);
            let panel_data = matches!(
                overlay,
                Overlay::Calls
                    | Overlay::Sessions
                    | Overlay::Memory
                    | Overlay::Skills
                    | Overlay::Store
                    | Overlay::Checkpoints
                    | Overlay::Docs
                    | Overlay::Models
            );
            let (area, refresh_status) = if panel_data && !self.refresh.note.is_empty() {
                let [content, status] =
                    Layout::vertical([Constraint::Min(1), Constraint::Length(2)]).areas(area);
                (content, Some(status))
            } else {
                (area, None)
            };
            match overlay {
                Overlay::Palette => self.draw_palette(f, area),
                Overlay::Calls => self.draw_calls(f, area),
                Overlay::Context => self.context.draw(f, area, self.connection_epoch, self.chat.session),
                Overlay::Checklist => self.checklist.draw(f, area, self.connection_epoch, self.chat.session),
                Overlay::Tasks => self.tasks.draw(f, area),
                Overlay::History => self.history.draw(f, area),
                Overlay::Mcp => self.mcp.draw(f, area),
                Overlay::Queue => self.queue.draw(f, area),
                Overlay::Presets => self.draw_presets(f, area),
                Overlay::Sessions => self.draw_sessions(f, area),
                Overlay::Memory => self.draw_memory(f, area),
                Overlay::Skills => self.draw_skills(f, area),
                Overlay::Store => self.draw_store(f, area),
                Overlay::Checkpoints => self.draw_checkpoints(f, area),
                Overlay::Docs => self.draw_docs(f, area),
                Overlay::Models => self.draw_models(f, area),
                Overlay::Help => self.draw_help(f, area),
            }
            if let Some(status) = refresh_status {
                f.render_widget(
                    Paragraph::new(self.refresh.note.as_str())
                        .style(Style::default().fg(Color::Yellow))
                        .wrap(Wrap { trim: false }),
                    status,
                );
            }
        }

        if let Some(draft) = self.chat.private.front() {
            let area = centred(f.area(), 90, 40);
            f.render_widget(Clear, area);
            let text = format!(
                "Private credential: {}\n{}\n\n[value hidden]\nEnter saves · Esc declines · Ctrl-D skips\nThis value is not sent as a chat message.",
                draft.prompt.name, draft.prompt.reason
            );
            f.render_widget(
                Paragraph::new(text).block(bordered(" private input ")).wrap(Wrap { trim: false }),
                area,
            );
            f.set_cursor_position((area.x.saturating_add(1), area.y.saturating_add(1)));
        }

        let requested = short_model(self.shared.model.borrow().as_deref().unwrap_or(&self.model));
        let settings = format!(
            "  {}/{} (requested)",
            self.shared.policy.stance().as_str(),
            self.shared.effort.get().as_str()
        );
        let mut spans: Vec<Span> = vec![Span::raw(" ")];
        if let Some(overlay) = self.overlay {
            for (key, what) in overlay.keys() {
                spans.push(Span::styled(*key, Style::default().fg(Color::Cyan)));
                spans.push(Span::raw(*what));
            }
        } else if self.chat.stop_attempt.is_some() {
            let hint = if self.chat.busy {
                "Stop sent · stop key repeats it  "
            } else {
                "Stop uncertain · /retry-stop or /discard-stop  "
            };
            spans.push(Span::styled(hint, Style::default().fg(Color::Yellow)));
        } else {
            let actions = [
                (Action::Palette, "commands"),
                (Action::Tasks, "tasks"),
                (Action::Models, "models"),
                (Action::Editor, "editor"),
                (Action::Mouse, if self.mouse { "select" } else { "wheel" }),
                (Action::Stop, "stop"),
            ];
            let hints = actions.map(|(action, what)| {
                let key = Span::styled(
                    format!("{} ", keys::hint(&self.bindings, action)),
                    Style::default().fg(Color::Cyan),
                );
                let label = Span::raw(format!("{what}  "));
                (action, key, label)
            });
            // Keep the requested alias visible in an 80-column terminal.
            let room = usize::from(footer.width)
                .saturating_sub(4 + Span::raw(&requested[..]).width() + Span::raw(&settings[..]).width());
            let full = hints.iter().map(|(_, key, label)| key.width() + label.width()).sum::<usize>() <= room;
            // On medium screens keep task and mouse controls discoverable,
            // dropping the editor hint and shortening the stop key first.
            let medium = hints
                .iter()
                .filter(|(a, _, _)| *a != Action::Editor)
                .map(|(a, k, l)| k.width() + if *a == Action::Stop { 0 } else { l.width() })
                .sum::<usize>()
                <= room;
            for (action, key, label) in hints {
                if full
                    || (medium && action != Action::Editor)
                    || matches!(action, Action::Models | Action::Stop | Action::Palette)
                {
                    spans.push(key);
                    if full || (medium && action != Action::Stop) || (!medium && room >= 36) {
                        spans.push(label);
                    }
                }
            }
        }
        spans.push(Span::styled(" · ", Style::default().fg(Color::DarkGray)));
        spans.push(Span::styled(requested, Style::default().fg(Color::LightBlue)));
        spans.push(Span::styled(settings, Style::default().fg(Color::DarkGray)));
        let tail = format!(
            "  {}  {} {}",
            spent(self.chat.spent, self.chat.carried, self.context_window),
            self.status,
            self.refresh.note
        );
        spans.push(Span::styled(tail, Style::default().fg(Color::DarkGray)));

        f.render_widget(
            Paragraph::new(Line::from(spans)).style(Style::default().fg(Color::DarkGray)),
            footer,
        );
        if let Some(picker) = &self.editor {
            let area = centred(f.area(), 70, 65);
            f.render_widget(Clear, area);
            let block = bordered(" external editor — ↑↓ choose · Enter open · Esc cancel ");
            if picker.editors.is_empty() {
                f.render_widget(Paragraph::new("No console editor found. Install nano, vim or micro, or set EDITOR to a terminal editor command.").wrap(Wrap { trim: false }).block(block), area);
            } else {
                let items: Vec<ListItem> =
                    picker.editors.iter().map(|editor| ListItem::new(editor.label())).collect();
                let mut state = ListState::default().with_selected(Some(picker.at));
                f.render_stateful_widget(
                    List::new(items)
                        .block(block)
                        .highlight_symbol("› ")
                        .highlight_style(Style::default().fg(Color::Cyan)),
                    area,
                    &mut state,
                );
            }
        }
    }

    /// Everything reachable from here, filtered as it is typed.
    ///
    /// The panes and the slash commands in one list, because from where a
    /// person stands they are one question — "what can I do from here" — and
    /// answering it in two places is how the commands ended up discoverable
    /// only from `/help`, which is where you look after giving up.
    fn draw_palette(&mut self, f: &mut Frame, area: Rect) {
        let height = self.palette.box_height("› ", area.width, 8);
        let [entry, list] = Layout::vertical([Constraint::Length(height), Constraint::Min(3)]).areas(area);
        self.palette.draw_box(f, entry, "› ", " what would you like to do ");

        let found = self.palette_entries();
        let items: Vec<ListItem> = found
            .iter()
            .map(|(name, what)| {
                // A column and at least one space after it: `/session
                // [id|last]` is exactly as wide as the column, and ran into
                // its own description.
                ListItem::new(Line::from(vec![
                    Span::styled(format!("{name:<19} "), Style::default().fg(Color::Cyan)),
                    Span::styled(what.clone(), Style::default().fg(Color::DarkGray)),
                ]))
            })
            .collect();
        let mut state = ListState::default();
        state.select((!items.is_empty()).then_some(self.palette_at.min(items.len().saturating_sub(1))));
        match items.is_empty() {
            true => f.render_widget(
                Paragraph::new("nothing matches that")
                    .style(Style::default().fg(Color::DarkGray))
                    .block(bordered(" ")),
                list,
            ),
            false => f.render_stateful_widget(
                List::new(items)
                    .block(bordered(" "))
                    .highlight_style(Style::default().bg(Color::Rgb(40, 44, 52)))
                    .highlight_symbol("▌"),
                list,
                &mut state,
            ),
        }
    }

    /// The panes and the commands that match what has been typed.
    ///
    /// A pane is named as itself; a command keeps its slash, so what lands in
    /// the message box is what would have been typed there anyway.
    fn palette_entries(&self) -> Vec<(String, String)> {
        let typed = self.palette.as_str().trim().trim_start_matches('/').to_lowercase();
        let matches = |name: &str, what: &str| {
            typed.is_empty() || name.contains(&typed) || what.to_lowercase().contains(&typed)
        };
        let mut out: Vec<(String, String)> = Overlay::PANES
            .iter()
            .filter(|pane| matches(pane.name(), pane.what()))
            .map(|pane| (pane.name().to_string(), pane.what().to_string()))
            .collect();
        out.extend(tui_commands_matching("/").into_iter().filter(|(name, _, what)| matches(name, what)).map(
            |(name, args, what)| {
                let name = match args.is_empty() {
                    true => format!("/{name}"),
                    false => format!("/{name} {args}"),
                };
                (name, (*what).to_string())
            },
        ));
        out.extend(ACTIONS.iter().filter(|spec| matches(spec.id, spec.help)).map(|spec| {
            (format!("action: {}", spec.id), format!("{} [{}]", spec.help, self.bindings.label(spec.action)))
        }));
        out
    }

    fn draw_chat(&mut self, f: &mut Frame, area: Rect) {
        // Only one of the two can be up: an approval blocks the turn that would
        // have to be running for a question to arrive.
        // What the commands are is a thing nobody could see: they are in
        // `/help` and in the Help tab, which is where you look after giving up.
        // Shown while one is typed, they are a menu.
        let completing = match self.chat.input.as_str().starts_with('/') {
            true => tui_commands_matching(self.chat.input.as_str()),
            false => Vec::new(),
        };
        let mentioned = self.mentioned();
        let blocking = match (&self.chat.pending, &self.chat.asking) {
            (Some(request), _) => approval_height(request, area.width, area.height),
            (_, Some(asking)) => asking.height(area.width).min(area.height.saturating_sub(6).max(3)),
            _ if !mentioned.is_empty() => ((mentioned.len() + 2) as u16).min((area.height / 2).max(3)),
            _ if !completing.is_empty() => ((completing.len() + 2) as u16).min((area.height / 2).max(3)),
            _ => 0,
        };
        let progress = match (self.chat.busy && self.chat.asking.is_none(), self.chat.since) {
            _ if self.switching() => Some(" Opening session · Esc cancels ".into()),
            (true, Some(since)) => Some(format!(
                " working… {}{}{} ",
                crate::fmt::elapsed(since.elapsed()),
                match self.chat.step {
                    Some((at, of)) => format!(" · step {at}/{of}"),
                    None => String::new(),
                },
                self.chat.silence(self.waiting_for())
            )),
            (true, None) => Some(" working… ".to_string()),
            _ => None,
        };
        // A quiet-model status can fill almost an entire terminal row. Keep it
        // on the border so waiting never narrows or rewraps the editable draft.
        let prompt = "› ";
        self.chat.input.geometry.set(wrapping::Geometry::new(prompt, area.width.saturating_sub(2)));
        // The box grows with what is in it, because a pasted paragraph is one
        // prompt and a person editing it has to see it. Capped, since the
        // conversation is what the window is for: past this the box scrolls.
        const MOST_ROWS: u16 = 10;
        let typed = self.chat.input.rows().clamp(1, MOST_ROWS) + 2;
        let early = self.chat.busy.then(|| self.shared.interjections.preview()).flatten();
        let queued = self
            .chat
            .busy
            .then(|| self.queue.preview(self.chat.session))
            .flatten()
            .or_else(|| early.as_ref().map(|(count, text)| (*count, text.as_str())));
        let pinned = if queued.is_some() && area.height >= typed.saturating_add(blocking).saturating_add(6) {
            3
        } else {
            0
        };
        let mut widgets = Vec::new();
        if self.chat.extension_prefix.is_some_and(|(id, _)| Some(id) == self.chat.session) {
            let mut reports: Vec<_> = self.chat.extensions.reports.iter().collect();
            reports.sort_by_key(|r| std::cmp::Reverse(r.event_seq));
            let warning =
                self.chat.extensions.omitted_updates > 0 || self.chat.extensions.invalid_records > 0;
            for report in reports.into_iter().take(if warning { 1 } else { 2 }) {
                widgets.push(Line::from(format!(
                    "hook {} #{} · source {} · event #{}",
                    report.source.event.as_str(),
                    report.source.ordinal.saturating_add(1),
                    report.source.digest.get(..8).unwrap_or("unknown"),
                    report.event_seq
                )));
                widgets.push(Line::from(match &report.item {
                    rook_core::extension_ui::Item::Status { id, text } => format!("{id}: {text}"),
                    rook_core::extension_ui::Item::Progress { id, label, done, total } => {
                        format!("{id}: {label} · {done}/{total}")
                    }
                    rook_core::extension_ui::Item::Result { id, title, .. } => {
                        format!("{id}: {title} · /context for body")
                    }
                    rook_core::extension_ui::Item::Clear { .. } => String::new(),
                }));
            }
            if warning {
                widgets.push(Line::from(format!(
                    "{} omitted · {} invalid; inspect /context",
                    self.chat.extensions.omitted_updates, self.chat.extensions.invalid_records
                )));
            }
        }
        let widget_height = if widgets.is_empty() {
            0
        } else {
            (widgets.len() as u16 + 3).min(7).min(area.height.saturating_sub(typed + blocking + pinned + 3))
        };
        let [log, ask, input, preview] = chat_layout(
            Rect { height: area.height.saturating_sub(widget_height), ..area },
            blocking,
            typed,
            pinned,
        );
        // Reserve widget space above the composer/queue rather than displacing
        // the next queued message from the terminal's lower edge.
        let shift = |rect: Rect| Rect { y: rect.y.saturating_add(widget_height), ..rect };
        let widget_area = Rect { y: log.bottom(), height: widget_height, ..log };
        let ask = shift(ask);
        let input = shift(input);
        let preview = shift(preview);
        if widget_height > 0 {
            widgets.insert(0, Line::from("Saved reports; current files/tests not verified · /context"));
            f.render_widget(Paragraph::new(widgets).block(bordered(" Extension reports ")), widget_area);
        }

        let selected = self.chat.selected_tool().map(|(line, ..)| line);
        let width = log.width.saturating_sub(2);
        let visible = usize::from(log.height.saturating_sub(2));
        let overflow =
            self.chat.layout.reflow(&self.chat.log, width, selected, visible, &mut self.chat.scroll);
        if self.chat.focus_tool
            && let Some(row) = selected.and_then(|i| self.chat.layout.start(i))
        {
            self.chat.scroll = overflow.saturating_sub(row);
        }
        self.chat.focus_tool = false;
        let (mut lines, scroll) = self.chat.layout.viewport(overflow - self.chat.scroll, visible);
        if self.chat.log.is_empty() {
            lines.push(Line::from(Span::styled(
                format!(
                    "Ask it something. {} opens everything else.",
                    keys::hint(&self.bindings, Action::Palette)
                ),
                Style::default().fg(Color::DarkGray),
            )));
        }
        let body = Paragraph::new(lines).wrap(Wrap { trim: false });

        // Scrolled up, the pane looks exactly like a pane that has stopped
        // receiving: same border, same title, nothing moving. It says where it
        // is and how to get back.
        // Whether this window holds the store or shares one through `rookd`:
        // it decides what the slash commands can do and whose engine runs the
        // turns. It was in the header the tabs sat in, and the header is gone —
        // so it lives here, on the pane it is about.
        let where_from = match self.source.daemon_base() {
            Some(base) => format!(" · via {base}"),
            None => " · this window holds the store".to_string(),
        };
        // Which project, by the directory's own name: two windows on two
        // projects is the ordinary case, and a session from the other one read
        // as this one's until the window said which it was.
        let project = self
            .source
            .workspace()
            .file_name()
            .map(|name| format!("{} · ", name.to_string_lossy()))
            .unwrap_or_default();
        let session = match self.chat.session {
            Some(id) => rook_store::format_session_id(id),
            None => "new session".into(),
        };
        let title = match self.chat.scroll {
            0 => format!(" {project}{session}{where_from} "),
            // Scrolled up, the pane looks exactly like one that has stopped
            // receiving — same border, nothing moving — so the way back
            // displaces the rest rather than being appended to it.
            back => format!(" {project}{session} — {back} lines back, End returns "),
        };
        let mut frame = bordered(&title);
        if let Some((_, _, seq)) = self.chat.selected_tool() {
            frame = frame.title_bottom(
                Line::from(format!(
                    " {} prev · {} next · {} result #{seq} ",
                    keys::hint(&self.bindings, Action::ToolPrevious),
                    keys::hint(&self.bindings, Action::ToolNext),
                    keys::hint(&self.bindings, Action::ToolResult),
                ))
                .style(Style::default().fg(Color::Cyan)),
            );
        }
        f.render_widget(body.block(frame).scroll((scroll, 0)), log);

        if let Some((count, next)) = queued.filter(|_| pinned > 0) {
            let title = format!(" next to send · {count} queued · /queue manages ");
            let line: String =
                next.chars().take(160).map(|ch| if ch.is_control() { ' ' } else { ch }).collect();
            f.render_widget(
                Paragraph::new(Line::from(Span::styled(line, Style::default().fg(Color::Cyan))))
                    .block(bordered(&title)),
                preview,
            );
        }

        if let Some(request) = &self.chat.pending {
            let mut lines = vec![Line::from(Span::styled(
                format!("{} wants to {}", request.tool, request.action),
                Style::default().fg(Color::Yellow),
            ))];
            // Coloured the way a diff is read, because that is what it usually
            // is; the panel is small, so what does not fit scrolls off the top
            // rather than pushing the question off the bottom.
            let room = ask.height.saturating_sub(3) as usize;
            if let Some(preview) = &request.preview {
                let shown: Vec<&str> = preview.lines().collect();
                let from = shown.len().saturating_sub(room);
                lines.extend(shown[from..].iter().map(|line| {
                    let colour = match line.as_bytes().first() {
                        Some(b'+') => Color::Green,
                        Some(b'-') => Color::Red,
                        _ => Color::DarkGray,
                    };
                    Line::from(Span::styled((*line).to_string(), Style::default().fg(colour)))
                }));
            }
            // Named rather than called "this kind": what `k` would allow is
            // the difference between answering once and answering all
            // afternoon, and a person will not press a key for a category they
            // cannot see the edges of.
            let kind = match request.kind.is_empty() {
                true => String::new(),
                false => format!(" · [k] every {}", crate::approve::listed(&request.kind)),
            };
            lines.push(Line::from(Span::styled(
                format!("[y]es once · [a]lways this run{kind} · [n]o"),
                Style::default().fg(Color::DarkGray),
            )));
            f.render_widget(
                Paragraph::new(lines).block(bordered(" approval ")).wrap(Wrap { trim: false }),
                ask,
            );
        } else if let Some(asking) = &self.chat.asking {
            f.render_widget(
                Paragraph::new(asking.panel()).block(bordered(&asking.title())).wrap(Wrap { trim: false }),
                ask,
            );
        } else if !completing.is_empty() {
            let lines: Vec<Line> = completing
                .iter()
                .map(|(name, args, what)| {
                    Line::from(vec![
                        Span::styled(format!("/{name} "), Style::default().fg(Color::Cyan)),
                        Span::styled(format!("{args:<10} "), Style::default().fg(Color::DarkGray)),
                        Span::styled((*what).to_string(), Style::default().fg(Color::DarkGray)),
                    ])
                })
                .collect();
            f.render_widget(Paragraph::new(lines).block(bordered(" commands · tab completes ")), ask);
        } else if !mentioned.is_empty() {
            let lines: Vec<Line> = mentioned
                .iter()
                .map(|path| Line::from(Span::styled(path.clone(), Style::default().fg(Color::Cyan))))
                .collect();
            f.render_widget(Paragraph::new(lines).block(bordered(" files · tab completes ")), ask);
        }

        let inner = input.inner(ratatui::layout::Margin { horizontal: 1, vertical: 1 });
        let (typing, (row, column)) = self.chat.input.view(prompt, inner.width, inner.height);
        let (above, below) = self.chat.input.hidden_rows(inner.height);
        let title = match (above, below) {
            (0, 0) => String::new(),
            _ => format!(" draft · ↑{above} ↓{below} hidden rows · Home/End "),
        };
        let mut block = bordered(progress.as_deref().unwrap_or(&title));
        if progress.is_some() && !title.is_empty() {
            block = block.title_bottom(title.as_str());
        }
        f.render_widget(Paragraph::new(typing).block(block), input);
        // Wherever the box takes typing, which is everywhere but an approval:
        // a running turn takes what is typed as an interjection, and hiding the
        // caret there left somebody typing into a box with no sign of it. An
        // approval is answered with a letter and has the keyboard.
        if self.chat.pending.is_none() && inner.width > 0 && inner.height > 0 {
            f.set_cursor_position((inner.x + column, inner.y + row));
        }
    }

    fn draw_sessions(&mut self, f: &mut Frame, area: Rect) {
        let [left, right] =
            Layout::horizontal([Constraint::Percentage(34), Constraint::Percentage(66)]).areas(area);
        let here = self.source.workspace().display().to_string();

        let heading = self.waiting.title(self.expanded_sessions);
        if !self.expanded_sessions {
            let selected = self.session_state.selected();
            let rows = compact_rows(&self.session_rows, selected, |i| {
                self.waiting.contains(self.sessions[i].meta.id)
            });
            self.compact_state.select(rows.iter().position(|&(i, _)| Some(i) == selected));
            let items = rows.iter().map(|&(i, children)| {
                let meta = &self.sessions[i].meta;
                let title = if meta.title.trim().is_empty() { "(untitled)" } else { meta.title.trim() };
                let badge = if children > 0 {
                    format!("+{children} ")
                } else if self.session_rows[i].depth > 0 {
                    "↳ ".into()
                } else {
                    String::new()
                };
                ListItem::new(Line::from(vec![
                    self.waiting.badge(meta.id),
                    Span::styled(badge, Style::default().fg(Color::Cyan)),
                    Span::raw(title.lines().next().unwrap_or_default()),
                ]))
            });
            f.render_stateful_widget(
                List::new(items)
                    .block(bordered(&heading))
                    .highlight_style(Style::default().add_modifier(Modifier::REVERSED))
                    .highlight_symbol("▌"),
                left,
                &mut self.compact_state,
            );
        } else {
            let items: Vec<ListItem> = self
                .sessions
                .iter()
                .zip(&self.session_rows)
                .map(|(s, row)| {
                    ListItem::new(vec![
                        Line::from(vec![
                            self.waiting.badge(s.meta.id),
                            Span::styled(row.prefix.as_str(), Style::default().fg(Color::DarkGray)),
                            Span::styled(
                                match s.meta.title.trim().is_empty() {
                                    true => "(untitled)".to_string(),
                                    false => s.meta.title.chars().take(40).collect::<String>(),
                                },
                                Style::default().add_modifier(Modifier::BOLD),
                            ),
                        ]),
                        Line::from(Span::styled(
                            format!(
                                "{}  {} · {} events · {}",
                                row.continuation,
                                fmt::ago(s.meta.updated_at),
                                s.meta.event_count,
                                // The pane is a third of the width and only one of
                                // these fits. Which project a session came from
                                // tells two rows apart; which model ran it does not,
                                // and it is the same one for all of them anyway.
                                match s.meta.workspace == here {
                                    true => s.meta.model.clone(),
                                    false => elsewhere(&s.meta.workspace),
                                },
                            ),
                            Style::default().fg(Color::DarkGray),
                        )),
                    ])
                })
                .collect();

            f.render_stateful_widget(
                List::new(items)
                    .block(bordered(&heading))
                    .highlight_style(Style::default().bg(Color::Rgb(40, 44, 52)))
                    .highlight_symbol("▌"),
                left,
                &mut self.session_state,
            );
        }
        let mut lines: Vec<Line> = Vec::new();
        if let Some(selected) = &self.selected {
            if let Some(goal) = &selected.goal {
                lines.push(Line::from(Span::styled(
                    format!("goal: {goal}"),
                    Style::default().fg(Color::Cyan),
                )));
            }
            if let Some(at) = selected.forked_at {
                lines.push(Line::from(Span::styled(
                    format!("forked from its parent at event {at}"),
                    Style::default().fg(Color::DarkGray),
                )));
            }
            if selected.changes.touched() > 0 {
                lines.push(Line::from(Span::styled(
                    format!("changed {}", selected.changes.summary()),
                    Style::default().fg(Color::Yellow),
                )));
                for file in selected.changes.files.iter().filter(|f| f.lines_added + f.lines_removed > 0) {
                    lines.push(Line::from(Span::styled(
                        format!("  {} +{} -{}", file.path, file.lines_added, file.lines_removed),
                        Style::default().fg(Color::DarkGray),
                    )));
                }
            }
            if !lines.is_empty() {
                lines.push(Line::from(""));
            }
        }
        for e in &self.transcript {
            lines.push(Line::from(vec![
                Span::styled(format!("#{:<4} ", e.seq), Style::default().fg(Color::DarkGray)),
                Span::styled(format!("{:<13}", e.kind), kind_style(&e.kind)),
                Span::styled(
                    format!("{}  {} → {}", e.label, fmt::bytes(e.bytes), fmt::bytes(e.stored_bytes)),
                    Style::default().fg(Color::DarkGray),
                ),
            ]));
            for line in e.body.lines().take(40) {
                lines.push(Line::from(Span::raw(format!("  {line}"))));
            }
            if e.truncated {
                lines.push(Line::from(Span::styled(
                    "  … elided; `rook store cat` for the full object",
                    Style::default().fg(Color::Yellow),
                )));
            }
            lines.push(Line::from(""));
        }
        if lines.is_empty() {
            lines.push(Line::from(Span::styled(
                "no events in this session",
                Style::default().fg(Color::DarkGray),
            )));
        }

        let body = self.transcript_scroll.panel(lines, right);
        let mut title = " transcript ".to_owned();
        if !self.expanded_sessions
            && let Some(session) = self.session_state.selected().and_then(|i| self.sessions.get(i))
        {
            let meta = &session.meta;
            title.push_str(&format!("· {} events ", meta.event_count));
            if meta.workspace != here {
                title.push_str(&format!("· {} ", elsewhere(&meta.workspace)));
            }
        }
        f.render_widget(body.block(bordered(&title)), right);
    }

    /// What each call was given and what came back.
    ///
    /// A conversation shows a call as one line, which is the right amount while
    /// a turn is running and not enough afterwards: "it edited `service.toml`"
    /// does not say what it wrote there. The log has both halves and this is
    /// where they are read — one gesture from the conversation rather than the
    /// four it took to reach the same bytes through the sessions pane.
    fn draw_calls(&mut self, f: &mut Frame, area: Rect) {
        let [list, detail] =
            Layout::horizontal([Constraint::Percentage(38), Constraint::Percentage(62)]).areas(area);

        let rows: Vec<ListItem> = self
            .calls
            .iter()
            .map(|call| {
                ListItem::new(Line::from(vec![
                    Span::styled(format!("#{:<4} ", call.seq), Style::default().fg(Color::DarkGray)),
                    Span::styled(call.doing.clone(), Style::default().fg(Color::Magenta)),
                ]))
            })
            .collect();
        let title = if self.calls_older {
            format!(" recent calls ({}) · older in session history ", self.calls.len())
        } else {
            format!(" calls ({}) ", self.calls.len())
        };
        f.render_stateful_widget(
            List::new(rows).block(bordered(&title)).highlight_symbol("▌"),
            list,
            &mut self.call_state,
        );

        let mut lines: Vec<Line> = Vec::new();
        match self.call_state.selected().and_then(|at| self.calls.get(at)) {
            None if self.calls_error.is_some() => lines.push(Line::from(Span::styled(
                format!("could not read calls: {}", self.calls_error.as_deref().unwrap_or_default()),
                Style::default().fg(Color::Red),
            ))),
            None => lines.push(Line::from(Span::styled(
                match self.chat.session {
                    None => "nothing has been asked in this conversation yet.",
                    Some(_) if self.calls_older => {
                        "no calls in the newest 2,000 events; older calls are in session history."
                    }
                    Some(_) => "no calls in this conversation — the model has answered from what it knew.",
                },
                Style::default().fg(Color::DarkGray),
            ))),
            Some(call) => {
                lines.push(Line::from(Span::styled(
                    call.name.clone(),
                    Style::default().fg(Color::Magenta).add_modifier(Modifier::BOLD),
                )));
                lines.push(Line::from(""));
                if let Some(measurement) = call.measurement {
                    lines.push(Line::from(Span::styled(
                        format!(
                            "saved {} · dispatch {} ms · timing #{}",
                            if measurement.failed { "failure" } else { "completion" },
                            measurement.duration_ms,
                            measurement.timing_seq,
                        ),
                        Style::default().fg(if measurement.failed { Color::Red } else { Color::DarkGray }),
                    )));
                    lines.push(Line::from("includes waits/hooks; current files/tests not verified"));
                } else if call.came_back.is_some() {
                    lines.push(Line::from("saved status/duration unavailable"));
                }
                if let Some(note) = call.change_note {
                    lines.push(Line::from(format!("saved change preview #{note} · c opens bounded history")));
                }
                if let Some(details) = &call.details {
                    lines.push(Line::from(details.text()));
                }
                if let Some(note) = call.image_note {
                    lines.push(Line::from(format!(
                        "saved image source #{note} · session image exports retained pixels"
                    )));
                }
                lines.push(Line::from(Span::styled("given", Style::default().fg(Color::DarkGray))));
                for line in call.given.lines() {
                    lines.push(Line::from(Span::raw(format!("  {line}"))));
                }
                lines.push(Line::from(""));
                lines.push(Line::from(Span::styled("came back", Style::default().fg(Color::DarkGray))));
                match &call.came_back {
                    // A call with no result in the log is one still running, or
                    // one the turn was interrupted in the middle of. Both are
                    // worth saying rather than showing an empty half.
                    None => lines.push(Line::from(Span::styled(
                        "  nothing yet — it is still running, or the turn ended inside it",
                        Style::default().fg(Color::Yellow),
                    ))),
                    Some(came_back) => {
                        for line in came_back.lines() {
                            lines.push(Line::from(Span::raw(format!("  {line}"))));
                        }
                    }
                }
                if call.elided {
                    lines.push(Line::from(Span::styled(
                        "  … elided; `rook store cat` for the whole object",
                        Style::default().fg(Color::Yellow),
                    )));
                }
            }
        }
        let body = self.transcript_scroll.panel(lines, detail);
        f.render_widget(body.block(bordered(" what it was given, what came back ")), detail);
    }

    fn draw_memory(&mut self, f: &mut Frame, area: Rect) {
        let typing = self.adding.as_ref().map_or(0, |adding| adding.text.box_height("› ", area.width, 8));
        let [list, entry] = Layout::vertical([Constraint::Min(3), Constraint::Length(typing)]).areas(area);

        let dim = Style::default().fg(Color::DarkGray);
        let scope_of = |fact: &rook_core::Fact| match fact.scope {
            rook_core::Scope::Global => "everywhere".to_string(),
            rook_core::Scope::Project(_) => {
                fact.scope.label().rsplit('/').next().unwrap_or("here").to_string()
            }
        };
        let widest = self.facts.iter().map(|f| scope_of(f).chars().count()).max().unwrap_or(5).clamp(5, 20);

        let mut lines: Vec<Line> = Vec::new();
        if self.facts.is_empty() {
            lines.push(Line::from(Span::styled(
                "nothing remembered yet — the agent writes here as it learns, and `a` adds a fact",
                dim,
            )));
        } else {
            lines.push(Line::from(Span::styled(
                format!("{:<10}{:<4}{:<width$}  fact", "id", "", "scope", width = widest),
                dim,
            )));
        }
        let chosen = self.fact_state.selected();
        for (at, fact) in self.facts.iter().enumerate() {
            let line = Line::from(vec![
                Span::styled(format!("{:<10}", fact.id), dim),
                // A pinned fact is in every request whatever else is relevant,
                // which is worth seeing from across the pane.
                Span::styled(if fact.pinned { "pin " } else { "    " }, Style::default().fg(Color::Yellow)),
                Span::styled(
                    format!("{:<width$}  ", scope_of(fact), width = widest),
                    Style::default().fg(match fact.scope {
                        rook_core::Scope::Global => Color::Magenta,
                        rook_core::Scope::Project(_) => Color::Cyan,
                    }),
                ),
                Span::raw(fact.text.chars().take(70).collect::<String>()),
                Span::styled(
                    match fact.tags.is_empty() {
                        true => String::new(),
                        false => format!("  {}", fact.tags.join(" ")),
                    },
                    dim,
                ),
            ]);
            lines.push(match Some(at) == chosen {
                true => line.style(Style::default().bg(Color::Rgb(40, 44, 52))),
                false => line,
            });
        }
        let title = match self.fact_note.is_empty() {
            true => format!(" memory ({}) ", self.facts.len()),
            false => format!(" memory ({}) — {} ", self.facts.len(), self.fact_note),
        };
        f.render_widget(Paragraph::new(lines).block(bordered(&title)), list);

        if let Some(adding) = &self.adding {
            let reach = if adding.global { "everywhere" } else { "in this workspace" };
            adding.text.draw_box(f, entry, "› ", &format!(" remember {reach} — enter saves, esc cancels "));
        }
    }

    fn draw_skills(&mut self, f: &mut Frame, area: Rect) {
        let [left, right] =
            Layout::horizontal([Constraint::Percentage(40), Constraint::Percentage(60)]).areas(area);

        // An empty pane reads as a broken one. The Memory tab already says
        // what an empty one means and how it fills; this said nothing at all,
        // which on a fresh install is what everybody sees first.
        if self.skills.is_empty() {
            let empty = Paragraph::new(vec![
                Line::from("no skills here yet"),
                Line::from(""),
                Line::from("`rook skills search <words>` looks in the configured sources,"),
                Line::from("`rook skills install <name>` puts one in, and the agent can"),
                Line::from("write its own — they land in the same directory either way."),
            ])
            .style(Style::default().fg(Color::DarkGray))
            .block(bordered(" skills "));
            f.render_widget(empty, area);
            return;
        }

        let items: Vec<ListItem> = self
            .skills
            .iter()
            .map(|c| {
                let mark = if c.applicable { "✓" } else { "·" };
                let color = if c.applicable { Color::Green } else { Color::DarkGray };
                ListItem::new(Line::from(vec![
                    Span::styled(format!("{mark} "), Style::default().fg(color)),
                    Span::raw(format!("{:<24}", c.name)),
                    Span::styled(format!("{:<9}", c.version), Style::default().fg(Color::DarkGray)),
                    Span::styled(c.source.clone(), Style::default().fg(Color::Blue)),
                ]))
            })
            .collect();

        f.render_stateful_widget(
            List::new(items)
                .block(bordered(" skills "))
                .highlight_style(Style::default().bg(Color::Rgb(40, 44, 52)))
                .highlight_symbol("▌"),
            left,
            &mut self.skill_state,
        );

        let mut lines = Vec::new();
        if let Some(card) = self.skill_state.selected().and_then(|i| self.skills.get(i)) {
            lines.push(Line::from(Span::styled(
                format!("{} {}", card.name, card.version),
                Style::default().add_modifier(Modifier::BOLD),
            )));
            lines.push(Line::from(Span::styled(
                format!("source {} · body ~{} tokens", card.source, card.body_tokens),
                Style::default().fg(Color::DarkGray),
            )));
            lines.push(Line::from(""));
            lines.push(Line::from(card.description.clone()));
            lines.push(Line::from(""));
            if card.applicable {
                lines.push(Line::from(Span::styled(
                    "applies in this environment",
                    Style::default().fg(Color::Green),
                )));
            } else {
                lines.push(Line::from(Span::styled("blocked here:", Style::default().fg(Color::Yellow))));
                for m in &card.mismatches {
                    lines.push(Line::from(format!("  · {m}")));
                }
            }
            if !card.keywords.is_empty() {
                lines.push(Line::from(""));
                lines.push(Line::from(Span::styled(
                    format!("keywords: {}", card.keywords.join(", ")),
                    Style::default().fg(Color::DarkGray),
                )));
            }
            // Every captured version, because a rollback you cannot see is one
            // nobody asks for: `u` goes back to the first of these.
            lines.push(Line::from(""));
            lines.push(Line::from(Span::styled(
                format!("versions ({})", self.skill_versions.len()),
                Style::default().add_modifier(Modifier::BOLD),
            )));
            if self.skill_versions.is_empty() {
                lines.push(Line::from(Span::styled(
                    "  none captured — `c` takes one, and `u` goes back to it",
                    Style::default().fg(Color::DarkGray),
                )));
            }
            for (at, version) in self.skill_versions.iter().take(8).enumerate() {
                lines.push(Line::from(vec![
                    Span::styled(
                        match at {
                            0 => "  ▸ ".to_string(),
                            _ => "    ".to_string(),
                        },
                        Style::default().fg(Color::Cyan),
                    ),
                    Span::styled(
                        format!("{:<13}", version.object.chars().take(12).collect::<String>()),
                        Style::default().fg(Color::DarkGray),
                    ),
                    Span::raw(format!("{:<9}", version.version)),
                    Span::styled(
                        format!("{}  {} file(s)", fmt::ago(version.captured_at), version.files),
                        Style::default().fg(Color::DarkGray),
                    ),
                ]));
            }
        }
        let skill_errors = self.source.here().map(|rook| rook.skill_errors.clone()).unwrap_or_default();
        if !skill_errors.is_empty() {
            lines.push(Line::from(""));
            lines.push(Line::from(Span::styled("failed to load:", Style::default().fg(Color::Red))));
            for e in &skill_errors {
                lines.push(Line::from(format!("  {e}")));
            }
        }
        let title = match self.skill_note.is_empty() {
            true => " Detail ".to_string(),
            false => format!(" Detail — {} ", self.skill_note),
        };
        f.render_widget(Paragraph::new(lines).block(bordered(&title)).wrap(Wrap { trim: false }), right);
    }

    fn draw_store(&mut self, f: &mut Frame, area: Rect) {
        let [top, bottom] = Layout::vertical([Constraint::Length(12), Constraint::Min(3)]).areas(area);

        let mut lines = Vec::new();
        if let Some(s) = &self.stats {
            lines.push(Line::from(vec![
                Span::raw(format!("{:<16}", "logical")),
                Span::styled(fmt::bytes(s.bytes_raw), Style::default().add_modifier(Modifier::BOLD)),
            ]));
            lines.push(Line::from(vec![
                Span::raw(format!("{:<16}", "stored")),
                Span::styled(fmt::bytes(s.bytes_stored), Style::default().fg(Color::Green)),
                Span::styled(
                    format!("   {:.1}x compression", s.compression_ratio()),
                    Style::default().fg(Color::DarkGray),
                ),
            ]));
            lines.push(Line::from(format!("{:<16}{}", "saved by dedup", fmt::bytes(s.dedup_saved_hint))));
            lines.push(Line::from(format!(
                "{:<16}{}   (index {}, objects {})",
                "on disk",
                fmt::bytes(s.disk_bytes()),
                fmt::bytes(s.index_bytes),
                fmt::bytes(s.external_bytes)
            )));
            lines.push(Line::from(format!(
                "{:<16}{} objects · {} events · {} refs",
                "counts", s.objects, s.events, s.refs
            )));
            lines.push(Line::from(""));
            let max = s.per_kind.iter().map(|k| k.bytes_stored).max().unwrap_or(0);
            for k in &s.per_kind {
                lines.push(Line::from(vec![
                    Span::raw(format!("{:<14}", k.kind)),
                    Span::styled(fmt::bar(k.bytes_stored, max, 24), Style::default().fg(Color::Cyan)),
                    Span::raw(format!(
                        "  {:>9}  {:>9}  {:.1}x",
                        fmt::bytes(k.bytes_raw),
                        fmt::bytes(k.bytes_stored),
                        k.ratio()
                    )),
                ]));
            }
        }
        f.render_widget(Paragraph::new(lines).block(bordered(" store ")).wrap(Wrap { trim: false }), top);

        let items: Vec<ListItem> = self
            .objects
            .iter()
            .map(|(id, kind, raw, stored)| {
                ListItem::new(Line::from(vec![
                    Span::styled(format!("{id}  "), Style::default().fg(Color::DarkGray)),
                    Span::styled(format!("{kind:<13}"), kind_style(kind)),
                    Span::raw(format!("{:>10} → {:>10}", fmt::bytes(*raw), fmt::bytes(*stored))),
                ]))
            })
            .collect();
        f.render_widget(List::new(items).block(bordered(" Objects (newest 300) ")), bottom);
    }

    /// Named snapshots of the workspace, and the two things anybody does with
    /// them: take one, and put one back.
    /// The pages of the set under the cursor, loaded with the selection.
    ///
    /// With the selection rather than with the tab, because what a person wants
    /// off this pane is the addresses — and a list of topics with no sources
    /// under it is the same claim without the evidence.
    fn load_doc_set(&mut self) {
        self.doc_set = None;
        self.reload();
    }

    /// The endpoints, and what each said when it was last asked.
    ///
    /// Nothing is asked on opening. Every other pane here reads the store,
    /// which is local and costs nothing to redraw; this one would reach four
    /// machines, and the panes are redrawn on a tick. So the state arrives only
    /// when somebody asks for it, and until then the list says what the file
    /// says — which is the half that is true without asking anybody.
    fn draw_models(&mut self, f: &mut Frame, area: Rect) {
        if self.picker.draw_draft(f, area) {
            return;
        }
        let running_on = self.shared.model.borrow().clone().unwrap_or_else(|| self.model.clone());
        let area = self.draw_catalog(f, area);
        let title = format!(
            " models ({}) · effort {} · {} ",
            self.endpoints.len(),
            self.effort_label(),
            self.endpoint_note
        );
        if self.endpoints.is_empty() {
            f.render_widget(
                Paragraph::new(vec![
                    Line::from(format!("running on {running_on}")),
                    Line::from(""),
                    Line::from("No aliases listed. Press r to ask the configured endpoints."),
                    Line::from("Use [models] in config.toml to configure an alias."),
                ])
                .style(Style::default().fg(Color::DarkGray))
                .block(bordered(&title)),
                area,
            );
            return;
        }

        let items: Vec<ListItem> = self
            .endpoints
            .iter()
            .map(|name| {
                let here = name == &running_on;
                let mut spans = vec![
                    Span::styled(
                        match here {
                            true => "▸ ",
                            false => "  ",
                        },
                        Style::default().fg(Color::Green),
                    ),
                    Span::styled(
                        format!("{name:<18}"),
                        match here {
                            true => Style::default().add_modifier(Modifier::BOLD),
                            false => Style::default(),
                        },
                    ),
                ];
                if let Some(said) = self.endpoint_says.get(name) {
                    let rates = picker::picker_rates(said.input_usd_per_million, said.output_usd_per_million);
                    if !rates.is_empty() {
                        spans.push(Span::raw(format!("{rates}  ")));
                    }
                }
                match self.endpoint_says.get(name) {
                    Some(said) if said.offline && said.refused.is_none() => {
                        let label = match said.cache_age_secs {
                            None => "no cache".to_string(),
                            Some(_) => {
                                let status = if said.stale { "stale cache" } else { "cache" };
                                format!("{status} · {} models", said.serving.len())
                            }
                        };
                        spans.push(Span::styled(label, Style::default().fg(Color::Yellow)));
                    }
                    Some(said) if said.answering() => spans.push(Span::styled(
                        format!("{:>6} ms   {}", said.took_ms, what_it_serves(said)),
                        Style::default().fg(Color::Green),
                    )),
                    Some(said) => spans.push(Span::styled(
                        said.refused.as_deref().unwrap_or("refused").lines().next().unwrap_or("").to_string(),
                        Style::default().fg(Color::Red),
                    )),
                    // Not "no", which is what an empty column reads as. Nobody
                    // has asked, and that is a different thing from an endpoint
                    // that did not answer.
                    None => spans.push(Span::styled("not asked — r", Style::default().fg(Color::DarkGray))),
                }
                ListItem::new(Line::from(spans))
            })
            .collect();

        f.render_stateful_widget(
            List::new(items)
                .block(bordered(&title))
                .highlight_style(Style::default().add_modifier(Modifier::REVERSED)),
            area,
            &mut self.endpoint_state,
        );
    }

    fn draw_docs(&mut self, f: &mut Frame, area: Rect) {
        let [left, right] =
            Layout::horizontal([Constraint::Percentage(40), Constraint::Percentage(60)]).areas(area);

        let title = match self.docs_note.is_empty() {
            true => format!(" docs ({}) ", self.docs.len()),
            false => format!(" docs ({}) — {} ", self.docs.len(), self.docs_note),
        };
        if self.docs.is_empty() {
            f.render_widget(
                Paragraph::new(vec![
                    Line::from("no documentation gathered yet"),
                    Line::from(""),
                    Line::from("`/docs <topic>` reads a technology's documentation and keeps it"),
                    Line::from("here; `rook docs add <topic>` does the same from a terminal. The"),
                    Line::from("agent gathers on its own when it is asked about something it has"),
                    Line::from("no copy of, rather than answering from what it was trained on."),
                ])
                .style(Style::default().fg(Color::DarkGray))
                .block(bordered(&title)),
                area,
            );
            return;
        }

        let items: Vec<ListItem> = self
            .docs
            .iter()
            .map(|set| {
                ListItem::new(Line::from(vec![
                    Span::raw(format!("{:<20}", set.topic)),
                    Span::styled(format!("{:<9}", set.version), Style::default().fg(Color::Cyan)),
                    Span::styled(
                        format!("{:>3}p  {}", set.pages, fmt::ago(set.fetched_at)),
                        Style::default().fg(Color::DarkGray),
                    ),
                ]))
            })
            .collect();

        f.render_stateful_widget(
            List::new(items)
                .block(bordered(&title))
                .highlight_style(Style::default().bg(Color::Rgb(40, 44, 52)))
                .highlight_symbol("▌"),
            left,
            &mut self.docs_state,
        );

        let mut lines = Vec::new();
        if let Some(set) = &self.doc_set {
            lines.push(Line::from(Span::styled(
                format!("{} {}", set.topic, set.version),
                Style::default().add_modifier(Modifier::BOLD),
            )));
            lines.push(Line::from(Span::styled(
                format!(
                    "kept as {} · read {}",
                    rook_core::docs::reference(&set.topic, &set.version),
                    fmt::ago(set.fetched_at)
                ),
                Style::default().fg(Color::DarkGray),
            )));
            lines.push(Line::from(""));
            // Both addresses, which is the whole point of keeping the reading
            // rather than the page: the local copy is what an answer is made
            // of, and these are what anybody else can check it against.
            for (n, page) in set.pages.iter().enumerate() {
                lines.push(Line::from(Span::raw(format!("{}. {}", n + 1, page.title))));
                lines.push(Line::from(Span::styled(
                    format!("   {}", page.url),
                    Style::default().fg(Color::Blue),
                )));
                // The opening of what was kept, because a list of links is
                // what a browser already gives: the reason for the local copy
                // is that the reading is here.
                const SHOWN: usize = 400;
                let opening: String = page.text.chars().take(SHOWN).collect();
                let elided = page.text.chars().count() > SHOWN;
                lines.push(Line::from(Span::styled(
                    format!("   {opening}{}", if elided { "…" } else { "" }),
                    Style::default().fg(Color::DarkGray),
                )));
                lines.push(Line::from(""));
            }
        }
        f.render_widget(Paragraph::new(lines).wrap(Wrap { trim: false }).block(bordered(" sources ")), right);
    }

    fn draw_checkpoints(&mut self, f: &mut Frame, area: Rect) {
        let asking = self.naming.is_some() || self.restoring.is_some();
        let height = self.naming.as_ref().map_or(3, |naming| naming.box_height("› ", area.width, 8));
        let [list, entry] =
            Layout::vertical([Constraint::Min(3), Constraint::Length(if asking { height } else { 0 })])
                .areas(area);

        let items: Vec<ListItem> = self
            .checkpoints
            .iter()
            .map(|(reference, object)| {
                ListItem::new(Line::from(vec![
                    Span::raw(format!("{:<40}", named(reference))),
                    Span::styled(
                        object.chars().take(12).collect::<String>(),
                        Style::default().fg(Color::DarkGray),
                    ),
                ]))
            })
            .collect();

        let title = match self.checkpoint_note.is_empty() {
            true => format!(" checkpoints ({}) ", self.checkpoints.len()),
            false => format!(" checkpoints ({}) — {} ", self.checkpoints.len(), self.checkpoint_note),
        };
        match self.checkpoints.is_empty() {
            true => f.render_widget(
                Paragraph::new(vec![
                    Line::from("nothing snapshotted yet"),
                    Line::from(""),
                    Line::from("`c` takes one of the whole workspace, under a name you give it."),
                    Line::from("The agent takes its own before every write, and those are what"),
                    Line::from("`/undo` and `session rewind` put back — these are yours."),
                ])
                .style(Style::default().fg(Color::DarkGray))
                .block(bordered(&title)),
                list,
            ),
            false => f.render_stateful_widget(
                List::new(items)
                    .block(bordered(&title))
                    .highlight_style(Style::default().bg(Color::Rgb(40, 44, 52)))
                    .highlight_symbol("▌"),
                list,
                &mut self.checkpoint_state,
            ),
        }

        if let Some(naming) = &self.naming {
            naming.draw_box(f, entry, "› ", " name this checkpoint — enter takes it, esc cancels ");
        } else if let Some((name, _)) = &self.restoring {
            f.render_widget(
                Paragraph::new(Line::from(Span::styled(
                    // The workspace is in the window's own title bar; a line
                    // that names it again is a line too long to read the
                    // question at the end of.
                    format!("  restore {:?} over the workspace?   y / n", named(name)),
                    Style::default().fg(Color::Yellow),
                )))
                .block(bordered(" this writes over the workspace ")),
                entry,
            );
        }
    }

    /// The two things a checkpoint is for, where they are listed. Returns
    /// whether the key was this tab's — while a name is being typed, or an
    /// answer waited for, every key is.
    fn on_checkpoint_key(&mut self, key: crossterm::event::KeyEvent) -> bool {
        if self.restoring.is_some() {
            match key.code {
                KeyCode::Char('y') => self.restore_selected_checkpoint(),
                _ => {
                    self.restoring = None;
                    self.checkpoint_note = "not restored".into();
                }
            }
            return true;
        }
        match (self.naming.is_some(), key.code) {
            (false, KeyCode::Char('c')) => self.naming = Some(Typing::default()),
            (false, KeyCode::Char('R')) => {
                self.restoring =
                    self.checkpoint_state.selected().and_then(|at| self.checkpoints.get(at)).cloned();
            }
            (false, _) => return false,
            (true, KeyCode::Enter) => self.take_checkpoint(),
            (true, KeyCode::Esc) => self.naming = None,
            (true, code) => {
                if let Some(naming) = &mut self.naming {
                    match code {
                        KeyCode::Backspace => naming.backspace(),
                        KeyCode::Delete => naming.delete(),
                        KeyCode::Left => naming.left(),
                        KeyCode::Right => naming.right(),
                        KeyCode::Home => naming.home(),
                        KeyCode::End => naming.end(),
                        KeyCode::Char(c) => naming.insert(c),
                        _ => {}
                    }
                }
            }
        }
        true
    }

    fn take_checkpoint(&mut self) {
        let Some(naming) = self.naming.take() else { return };
        let name = naming.as_str().trim().to_string();
        if name.is_empty() {
            return;
        }
        let said = match self.source.checkpoint(&name, None) {
            Ok((set, object)) => {
                format!("took {name:?} as {} — {} file(s)", &object[..12.min(object.len())], set.files.len())
            }
            Err(e) => e.to_string(),
        };
        self.checkpoint_note = said;
        self.reload();
    }

    /// Into the workspace, which is where it was taken from. The CLI asks for
    /// `--to` because it can be anywhere; here the answer is the directory
    /// this window is about, and the question is whether to write over it.
    fn restore_selected_checkpoint(&mut self) {
        let Some((name, object)) = self.restoring.take() else { return };
        let into = self.source.workspace().to_path_buf();
        let said = match self.source.restore_checkpoint(&object, &into) {
            Ok(files) => format!("restored {:?} — {files} file(s) written", named(&name)),
            Err(e) => e.to_string(),
        };
        self.checkpoint_note = said;
        self.reload();
    }

    fn draw_help(&mut self, f: &mut Frame, area: Rect) {
        // Two columns, coloured by which they are: a page of one grey is read
        // by nobody, and what is being offered here is the left column.
        let two = |line: &str, at: usize, left: Color| {
            // Characters, not bytes: these lines carry arrows and middots, and
            // a split inside one of those is a panic rather than a colour.
            let at = line.char_indices().nth(at).map_or(line.len(), |(at, _)| at);
            Line::from(vec![
                Span::styled(line[..at].to_string(), Style::default().fg(left)),
                Span::styled(line[at..].to_string(), Style::default().fg(Color::DarkGray)),
            ])
        };
        let command = |line: &str| two(line, 33, Color::Cyan);
        let key = |line: &str| two(line, 14, Color::Cyan);
        let mut text = vec![
            Line::from(Span::styled("rook", Style::default().add_modifier(Modifier::BOLD))),
            Line::from(""),
            Line::from("The window is the conversation. Everything else — sessions, memory,"),
            Line::from(format!(
                "skills, checkpoints, docs, the store — opens from {} and closes",
                keys::hint(&self.bindings, Action::Palette)
            )),
            Line::from("with Esc. Everything here is also on the command line, as tables or --json:"),
            Line::from(""),
            command("  rook store stat                what memory costs, per kind"),
            command("  rook store ls / cat <id>       list and print raw objects"),
            command("  rook store gc --dry-run        what would be collected"),
            command("  rook session ls / show <id>    transcripts by sequence number"),
            command("  rook skills ls / why <name>    what applies here, and why not"),
            command("  rook skills history <name>     every captured version"),
            command("  rook skills rollback <n> <id>  restore one, undoably"),
            command("  rook checkpoint create <name>  snapshot part of the workspace"),
            command("  rook docs ls / show <topic>    documentation gathered here"),
            command("  rook doctor                    detected toolchains and platform"),
            Line::from(""),
            Line::from(Span::styled("keys", Style::default().add_modifier(Modifier::BOLD))),
            key(&format!(
                "  {} opens the action palette; search an action to see its keys",
                keys::hint(&self.bindings, Action::Palette)
            )),
            key(&format!(
                "  {} undo draft · {} redo draft",
                keys::hint(&self.bindings, Action::Undo),
                keys::hint(&self.bindings, Action::Redo)
            )),
            key(&format!(
                "  {} external editor · {} history",
                keys::hint(&self.bindings, Action::Editor),
                keys::hint(&self.bindings, Action::History)
            )),
            key(&format!(
                "  {} newline · {} submit",
                self.newline_key(),
                keys::hint(&self.bindings, Action::Submit)
            )),
            key("  @ names a file in the workspace; prompt.complete completes it"),
            key("  j k ↑ ↓     move · Space/PgDn scroll · r reload · wheel scrolls"),
            Line::from(""),
            key("  In sessions: ⏎ continues the one under the cursor, in the chat"),
            Line::from(""),
            key("  In checkpoints: c takes one of the workspace · R restores one over it"),
            key("  In docs: d drops the set under the cursor · /docs <topic> gathers one"),
            Line::from(""),
            key("  In skills:  c captures a version of the one under the cursor"),
            key("              u rolls it back to the newest capture, undoably"),
            Line::from(""),
            key("  In memory:  a adds a fact here · A adds it everywhere"),
            key("              d forgets the selected one · u puts it back"),
            Line::from(""),
            key(&format!(
                "  In the chat: {} sends · {} clears, then quits",
                keys::hint(&self.bindings, Action::Submit),
                keys::hint(&self.bindings, Action::Escape)
            )),
            key("              /btw <question> asks without joining the conversation"),
            key("              /continue carries a turn stopped at a limit on from there"),
            key("              /retry resends a saved daemon prompt; /discard clears it"),
            key("              /retry-stop resends an uncertain Stop; /discard-stop clears it"),
            key("              y / a / n answer an approval"),
            key("              enter     answer a question, one at a time"),
            key("              /…        tab completes; the list shows as you type"),
            key("              PgUp/PgDn scroll back through the conversation"),
            key("              ↑ / ↓     the prompts already sent, newest first"),
            key("              Named actions below use the active bindings"),
            key(&format!(
                "              {} / {} cycle approvals / reasoning effort",
                keys::hint(&self.bindings, Action::Stance),
                keys::hint(&self.bindings, Action::Effort)
            )),
            key(&format!(
                "              {} stops a running turn, or quits when idle",
                keys::hint(&self.bindings, Action::Stop)
            )),
        ];
        text.push(Line::from(""));
        text.push(Line::from("Active bindings — configure with rook config edit; reopen TUI to apply"));
        for spec in ACTIONS {
            text.push(Line::from(format!(
                "{}: {} — {}",
                spec.id,
                self.bindings.label(spec.action),
                spec.help
            )));
        }
        let width = area.width.saturating_sub(2).max(1) as usize;
        let text: Vec<Line<'static>> = text
            .into_iter()
            .flat_map(|line| {
                if line.width() <= width {
                    return vec![line];
                }
                let plain: String = line.spans.iter().map(|span| span.content.as_ref()).collect();
                wrapped(&plain, width).into_iter().map(Line::from).collect()
            })
            .collect();
        let body = self.transcript_scroll.panel(text, area);
        f.render_widget(body.block(bordered(" help · PgUp/PgDn scroll ")), area);
    }
}

/// How tall the approval panel has to be for what it is approving to be read.
///
/// It was four rows whatever it held, and the first of those is the command
/// itself — so `run_command wants to run cargo test --workspace …` was cut at
/// the panel's width with nothing saying so, and the approval was of a
/// sentence nobody had seen the end of. cline hit the same thing in a toast
/// and fixed it the same way: give the box a real edge, and let the text wrap
/// at it.
///
/// Capped at half the chat area, because the panel must not push the
/// conversation off the screen — past the cap the preview scrolls off the top,
/// which is what the drawing already does with it.
fn approval_height(request: &ApprovalRequest, width: u16, room: u16) -> u16 {
    let inside = width.saturating_sub(2).max(1) as usize;
    let header = format!("{} wants to {}", request.tool, request.action);
    let wrapped = header.lines().map(|line| line.chars().count().div_ceil(inside).max(1)).sum::<usize>();
    let preview = request.preview.as_deref().map_or(0, |p| p.lines().count());
    // The header, as much preview as there is, the key line, and two borders.
    let wanted = wrapped + preview + 3;
    (wanted as u16).clamp(4, (room / 2).max(4))
}

/// The name somebody gave a checkpoint, out of the reference it is stored
/// under: `checkpoint/<name>/<id>`. The whole reference is what the store
/// answers with and what `checkpoint ls` prints; it is not what anybody typed.
fn named(reference: &str) -> String {
    reference
        .strip_prefix("checkpoint/")
        .and_then(|rest| rest.rsplit_once('/'))
        .map(|(name, _)| name.to_string())
        .unwrap_or_else(|| reference.to_string())
}

/// Text broken to a width, on word boundaries where there are any.
///
/// Written out because what needs wrapping here is what carries a marker down
/// its left edge, and a paragraph that wraps for us puts the marker on the
/// first row only. Characters rather than bytes: the messages this wraps are
/// as often Russian as English, and slicing a byte count through one of those
/// is a panic.
fn wrapped(text: &str, width: usize) -> Vec<String> {
    let width = width.max(1);
    let mut out = Vec::new();
    for paragraph in text.split('\n') {
        let mut line = String::new();
        let mut line_chars = 0;
        for word in paragraph.split(' ') {
            let mut remaining = word.chars().count();
            if !line.is_empty() && remaining + 1 > width.saturating_sub(line_chars) {
                out.push(std::mem::take(&mut line));
                line_chars = 0;
            }
            if !line.is_empty() {
                line.push(' ');
                line_chars += 1;
            }
            // Visit the word once instead of copying and recounting its entire
            // remaining suffix for every display row.
            let mut start = 0;
            for (at, _) in word.char_indices().skip(width).step_by(width) {
                out.push(word[start..at].to_string());
                start = at;
                remaining -= width;
            }
            line.push_str(&word[start..]);
            line_chars += remaining;
        }
        out.push(line);
    }
    out
}

/// What a call is doing, in a few words.
///
/// A transcript of `read_file`, `read_file`, `edit_file` says which tools ran
/// and nothing about the work: the argument that matters is the file, the
/// command, the query. Named tools get the argument that identifies the call;
/// anything else is its own name, which is what it was before.
/// What a call over the socket is doing. An upgrade leaves the running daemon
/// on the old code — which is a case `daemon status` reports on purpose — and
/// one that predates the field sends nothing, where the tool's own name is
/// what a window has always shown.
fn from_daemon(name: &str, doing: &str) -> String {
    match doing.is_empty() {
        true => name.to_string(),
        false => rook_core::calls::within(doing, 72),
    }
}

fn tool_line(name: &str, args: Option<&serde_json::Value>, workspace: &std::path::Path) -> String {
    // The phrase is core's, so the same call reads the same here, in the chat
    // REPL, in `rook run` and in the browser. How much room there is is ours.
    rook_core::calls::within(&rook_core::calls::doing(name, args, workspace), 72)
}

/// A rectangle in the middle of another, by percentage.
///
/// Not the whole screen: what is underneath stays visible at the edges, so an
/// overlay reads as something on top of the conversation rather than as having
/// left it.
fn centred(area: Rect, width: u16, height: u16) -> Rect {
    let w = area.width * width / 100;
    let h = area.height * height / 100;
    Rect {
        x: area.x + (area.width.saturating_sub(w)) / 2,
        y: area.y + (area.height.saturating_sub(h)) / 2,
        width: w.min(area.width),
        height: h.min(area.height),
    }
}

/// The model, as much of it as a footer can carry.
///
/// A spec is `provider/vendor/model-name-and-a-date` often enough that the
/// whole of it would push everything else off the line. The last two segments
/// are the part that differs between the models somebody actually switches
/// between.
fn short_model(spec: &str) -> String {
    let parts: Vec<&str> = spec.split('/').collect();
    match parts.len() {
        0 => String::new(),
        1 => parts[0].to_string(),
        n => parts[n - 2..].join("/"),
    }
}

/// The command in a line, if it is one.
///
/// `/btw` is dispatched separately before foreground turn routing.
/// A line with a newline in it is not either — pasted text that happens to
/// begin with a path is not a command, and reading it as one answers a paste
/// with "no such command".
fn slash(prompt: &str) -> Option<&str> {
    prompt.strip_prefix('/').filter(|c| crate::chat::side_question(prompt).is_none() && !c.contains('\n'))
}

fn tui_commands_matching(typed: &str) -> Vec<&'static (&'static str, &'static str, &'static str)> {
    const TUI_ONLY: &[(&str, &str, &str)] = &[
        ("checklist", "", "show the latest turn plan and remaining steps"),
        ("retry-stop", "", "resend an uncertain Stop with its original turn and ID"),
        ("discard-stop", "", "forget an uncertain Stop attempt"),
    ];
    let mut matching = crate::chat::commands_matching(typed);
    let typed = typed.trim_start_matches('/');
    match typed.split_once(' ') {
        Some((name, _)) => matching.extend(TUI_ONLY.iter().filter(|(command, ..)| *command == name)),
        None => matching.extend(TUI_ONLY.iter().filter(|(command, ..)| command.starts_with(typed))),
    }
    matching
}

/// Why this command cannot run while a turn is running, if it cannot.
///
/// Named rather than allow-listed, and the four of them are one thing: each
/// moves the ground the running turn is standing on. Everything else — the
/// goal, the stance, the effort, and every command that only reads — is either
/// what the turn is run under, and better changed now than after it finishes,
/// or does not touch it at all.
fn while_running(command: &str) -> Option<&'static str> {
    match command.split_whitespace().next().unwrap_or_default() {
        "session" | "new" => {
            Some("it would move this window to another session, and the turn is in this one")
        }
        "undo" | "rewind" => Some("it restores files the turn may be writing · stop the turn first (^c)"),
        _ => None,
    }
}

/// How many rows this paragraph takes once it is wrapped to `width`.
///
/// The count a scroll has to be in. `Paragraph::scroll` moves by rendered rows
/// and the chat pane was measuring the lines before wrapping, so a pane narrow
/// enough to wrap never scrolled far enough and the newest output stayed below
/// the edge. Six lines of a build log are sixteen rows at width sixty.
///
/// Counted before the border is put on, so this is content and nothing else:
/// `line_count` adds a block's rows when there is one, and there is not one
/// yet. Behind ratatui's `unstable-rendered-line-info`, which is why no
/// hand-rolled word wrapper is here — this is the wrapper that will do the
/// rendering, asked what it is about to do.
fn chat_layout(area: Rect, blocking: u16, typed: u16, pinned: u16) -> [Rect; 4] {
    // A growing draft changes the composer height. The next submission stays
    // at the bottom of the chat, immediately above the status line.
    Layout::vertical([
        Constraint::Min(3),
        Constraint::Length(blocking),
        Constraint::Length(typed),
        Constraint::Length(pinned),
    ])
    .areas(area)
}

// A batch may reverse direction before the next draw. Cap each event
// against the last measured page so overshoot cannot swallow the reversal.
#[derive(Default)]
struct PanelScroll {
    row: usize,
    last: Option<usize>,
    layout: scrollback::LayoutCache,
}

impl PanelScroll {
    fn shift(&mut self, by: i16) {
        self.row = self.row.saturating_add_signed(isize::from(by)).min(self.last.unwrap_or(usize::MAX));
    }

    fn limit(&mut self, rows: usize) {
        self.last = Some(rows);
        self.row = self.row.min(rows);
    }

    fn panel(&mut self, lines: Vec<Line<'static>>, area: Rect) -> Paragraph<'static> {
        let width = area.width.saturating_sub(2);
        let height = usize::from(area.height.saturating_sub(2));
        if width == 0 || height == 0 {
            return Paragraph::default();
        }
        let rows = self.layout.panel(lines, width);
        self.limit(rows.saturating_sub(height));
        let (visible, skip) = self.layout.viewport(self.row, height);
        Paragraph::new(visible).wrap(Wrap { trim: false }).scroll((skip, 0))
    }
}

// A frame drains a bounded input batch. Apply each move against the
// current wrapped height, including after End, a resize or a data refresh.
#[derive(Default)]
struct ParagraphScroll {
    row: u16,
    moves: Vec<i16>,
}

impl ParagraphScroll {
    fn jump(&mut self, row: u16) {
        self.moves.clear();
        self.row = row;
    }

    fn offset(&mut self, body: &Paragraph, area: Rect) -> u16 {
        if area.width <= 2 || area.height <= 2 {
            self.moves.clear();
            return 0;
        }
        if self.row != 0 || !self.moves.is_empty() {
            let last = rendered_rows(body, area.width - 2).saturating_sub(area.height - 2);
            self.row = self.row.min(last);
            for by in self.moves.drain(..) {
                self.row = self.row.saturating_add_signed(by).min(last);
            }
        }
        self.row
    }
}

fn rendered_rows(body: &Paragraph, width: u16) -> u16 {
    u16::try_from(body.line_count(width)).unwrap_or(u16::MAX)
}

fn bordered(title: &str) -> Block<'_> {
    Block::default()
        .borders(Borders::ALL)
        .border_type(BorderType::Rounded)
        .border_style(Style::default().fg(Color::DarkGray))
        .title(title.bold())
}

fn kind_style(kind: &str) -> Style {
    let color = match kind {
        "user" => Color::Cyan,
        "assistant" => Color::White,
        "tool-call" => Color::Magenta,
        "tool-result" | "tool_result" => Color::Blue,
        "skill" => Color::Green,
        "error" => Color::Red,
        "compaction" => Color::Yellow,
        "file" => Color::Blue,
        "snapshot" => Color::Green,
        _ => Color::Gray,
    };
    Style::default().fg(color)
}

#[cfg(test)]
mod tests {
    #[test]
    #[ignore = "manual benchmark: cargo test long_chat_scroll_probe -- --ignored --nocapture"]
    fn long_chat_scroll_probe() {
        use crossterm::event::MouseEventKind;
        use ratatui::{Terminal, backend::TestBackend};
        use std::sync::Arc;
        use std::time::Instant;

        let home = tempfile::tempdir().unwrap();
        let rook = rook_core::Rook::from_parts(
            rook_store::Store::open(home.path().join("store")).unwrap(),
            rook_core::Config::default(),
            rook_skills::Environment::bare("windows", "x86_64", "0.1.0"),
            rook_skills::SkillIndex::default(),
            home.path().into(),
        );
        let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
        let mut app = super::App::new(crate::source::Source::Local(Arc::new(rook)), runtime, true);

        let body = (0..12).map(|row| format!("{:05} {}", row, "x".repeat(79))).collect::<Vec<_>>().join("\n");
        assert_eq!(body.len(), 12 * 85 + 11);
        assert!(body.len() >= 1024, "body should be ~1KiB, got {} bytes", body.len());

        for i in 0..512usize {
            app.chat.log.push((if i % 2 == 0 { "think" } else { "text" }, body.clone()));
        }
        assert_eq!(app.chat.log.len(), 512);

        let total_bytes = body.len() * app.chat.log.len();
        let mut terminal = Terminal::new(TestBackend::new(120, 40)).unwrap();

        let cold_start = Instant::now();
        terminal.draw(|f| app.draw_chat(f, f.area())).unwrap();
        let cold = cold_start.elapsed();
        eprintln!(
            "cold draw: {:?} ({} entries, {} body bytes each, {} total body bytes)",
            cold,
            app.chat.log.len(),
            body.len(),
            total_bytes
        );

        for redraw in 0..6 {
            app.on_scroll(MouseEventKind::ScrollUp);
            let start = Instant::now();
            terminal.draw(|f| app.draw_chat(f, f.area())).unwrap();
            eprintln!(
                "redraw {} after ScrollUp: {:?} (scroll={})",
                redraw + 1,
                start.elapsed(),
                app.chat.scroll
            );
        }

        assert_eq!(app.chat.scroll, 18);
    }

    #[test]
    fn startup_session_resolves_existing_history_and_workspace_scoped_last_without_creating_sessions() {
        use crate::source::Source;
        use std::sync::Arc;
        let home = tempfile::tempdir().unwrap();
        let workspace = home.path().join("project");
        let elsewhere = home.path().join("elsewhere");
        std::fs::create_dir(&workspace).unwrap();
        std::fs::create_dir(&elsewhere).unwrap();
        let rook = Arc::new(rook_core::Rook::from_parts(
            rook_store::Store::open(home.path().join("store")).unwrap(),
            Default::default(),
            rook_skills::Environment::bare("test", "test", "1"),
            Default::default(),
            workspace.clone(),
        ));
        let session = rook.start_session("saved conversation").unwrap();
        rook.log(session, rook_store::EventKind::UserMessage, "prompt", "STARTUP_HISTORY_MARKER").unwrap();
        let foreign = rook.for_workspace(elsewhere.clone());
        let other = foreign.start_session("another project").unwrap();
        foreign.log(other, rook_store::EventKind::UserMessage, "prompt", "OTHER_PROJECT").unwrap();
        let before = rook.session_summaries().unwrap().len();
        for requested in ["last".to_string(), rook_store::format_session_id(session)] {
            let (source, meta) =
                super::startup_session(Source::Local(rook.clone()), Some(&requested), true).unwrap();
            let meta = meta.unwrap();
            assert_eq!(meta.id, session);
            let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
            let mut app = super::App::new(source, runtime, true);
            app.continue_known(meta.id, meta.title, meta.next_seq);
            assert_eq!(app.chat.session, Some(session));
            assert!(app.chat.log.iter().any(|(_, line)| line.contains("STARTUP_HISTORY_MARKER")));
            assert!(!app.chat.busy);
        }
        for requested in
            ["invalid-selector".to_string(), rook_store::format_session_id(rook_store::new_session_id())]
        {
            assert!(super::startup_session(Source::Local(rook.clone()), Some(&requested), false).is_err());
        }
        let (_, meta) = super::startup_session(Source::Local(rook.clone()), None, false).unwrap();
        assert!(meta.is_none());
        assert_eq!(rook.session_summaries().unwrap().len(), before);

        let selector = rook_store::format_session_id(other);
        let (source, meta) =
            super::startup_session(Source::Local(rook.clone()), Some(&selector), false).unwrap();
        assert_eq!(source.workspace(), elsewhere);
        assert_eq!(meta.unwrap().id, other);
        let refused = super::startup_session(Source::Local(rook.clone()), Some(&selector), true);
        assert!(refused.err().unwrap().to_string().contains("belongs to"));
        assert_eq!(
            rook.store.get_session(other).unwrap().unwrap().workspace,
            elsewhere.display().to_string()
        );
    }

    #[test]
    fn medium_footer_keeps_task_mouse_and_model_controls() {
        let home = tempfile::tempdir().unwrap();
        let rook = std::sync::Arc::new(rook_core::Rook::from_parts(
            rook_store::Store::open(home.path().join("store")).unwrap(),
            Default::default(),
            rook_skills::Environment::bare("test", "test", "1"),
            Default::default(),
            home.path().into(),
        ));
        let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
        let mut app = super::App::new(crate::source::Source::Local(rook), runtime, true);
        app.model = "ollama/qwen3-coder:30b".into();
        let mut terminal = ratatui::Terminal::new(ratatui::backend::TestBackend::new(100, 30)).unwrap();
        for (mouse, hint) in [(true, "^s select"), (false, "^s wheel")] {
            app.mouse = mouse;
            terminal.draw(|frame| app.draw(frame)).unwrap();
            let screen = terminal.backend().buffer();
            let footer: String = (0..100).map(|x| screen[(x, 29)].symbol()).collect();
            for label in ["^p commands", "F4", "F10", hint, "qwen3-coder:30b"] {
                assert!(footer.contains(label), "{label} missing in {footer}");
            }
        }
    }

    #[test]
    fn background_read_uses_the_worker_and_preserves_a_busy_session_and_draft() {
        let home = tempfile::tempdir().unwrap();
        let rook = std::sync::Arc::new(rook_core::Rook::from_parts(
            rook_store::Store::open(home.path().join("store")).unwrap(),
            Default::default(),
            rook_skills::Environment::bare("test", "test", "1"),
            Default::default(),
            home.path().into(),
        ));
        let session = rook.start_session("parent").unwrap();
        let child = rook.fork_for_subtask(session, "visible child").unwrap();
        let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
        let mut app = super::App::new(crate::source::Source::Local(rook), runtime, true);
        app.chat.session = Some(session);
        app.chat.busy = true;
        app.chat.input.set("UNSENT_DRAFT");
        app.command("background");
        let until = std::time::Instant::now() + std::time::Duration::from_secs(30);
        let result = loop {
            app.history.poll();
            if let Some(result) = app.history.take_worktree() {
                break result;
            }
            assert!(std::time::Instant::now() < until, "background worker never completed");
            std::thread::sleep(std::time::Duration::from_millis(10));
        };
        assert!(result.contains(&rook_store::format_session_id(child)), "{result}");
        assert_eq!(app.chat.session, Some(session));
        assert!(app.chat.busy);
        assert_eq!(app.chat.input.as_str(), "UNSENT_DRAFT");
    }

    #[test]
    fn stopping_an_idle_daemon_observer_quits_without_sending_a_stop_to_any_branch() {
        let home = tempfile::tempdir().unwrap();
        let workspace = tempfile::tempdir().unwrap();
        let rook = rook_core::Rook::from_parts(
            rook_store::Store::open(home.path().join("store")).unwrap(),
            rook_core::Config::default(),
            rook_skills::Environment::bare("windows", "x86_64", "0.1.0"),
            rook_skills::SkillIndex::default(),
            workspace.path().to_path_buf(),
        );
        let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
        let mut app = super::App::new(crate::source::Source::Local(rook.into()), runtime, true);
        let (remote, mut commands) = tokio::sync::mpsc::unbounded_channel();
        app.chat.remote = Some(remote);
        app.chat.session = Some(42);
        app.chat.turn_id = Some("stale-idle-turn".into());
        app.chat.busy = false;
        app.on_action(super::Action::Stop);
        assert!(app.quit, "Ctrl+C quits when its observed session is idle");
        assert!(commands.try_recv().is_err(), "an idle observer must not pause or stop any turn");
        assert!(app.chat.stop_attempt.is_none());
    }

    #[test]
    fn local_busy_navigation_refuses_before_summary_preparation_and_retains_the_draft_and_attachments() {
        let home = tempfile::tempdir().unwrap();
        let workspace = tempfile::tempdir().unwrap();
        let file = workspace.path().join("untouched.txt");
        std::fs::write(&file, "current workspace").unwrap();
        let rook = std::sync::Arc::new(rook_core::Rook::from_parts(
            rook_store::Store::open(home.path().join("store")).unwrap(),
            rook_core::Config::default(),
            rook_skills::Environment::bare("windows", "x86_64", "0.1.0"),
            rook_skills::SkillIndex::default(),
            workspace.path().to_path_buf(),
        ));
        let source = rook.start_session("source").unwrap();
        rook.log(source, rook_store::EventKind::UserMessage, "", "source finding").unwrap();
        let target = rook.fork_session(source, 1).unwrap().id;
        let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
        let mut app = super::App::new(crate::source::Source::Local(rook.clone()), runtime, true);
        app.chat.session = Some(source);
        app.chat.busy = true;
        app.chat.input.set("UNSENT_DRAFT");
        app.shared.output.borrow_mut().attachments =
            vec![rook_proto::Attachment::Text { name: "context.txt".into(), text: "UNSENT_CONTEXT".into() }];
        let attachments = serde_json::to_value(&app.shared.output.borrow().attachments).unwrap();
        app.history.open_tree(Some(source), Some(source));
        app.overlay = Some(super::Overlay::History);
        let key = crossterm::event::KeyEvent::new(
            crossterm::event::KeyCode::Char('c'),
            crossterm::event::KeyModifiers::NONE,
        );
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
        while !app.history.wants_continue(key) {
            app.history.poll();
            assert!(std::time::Instant::now() < deadline, "history worker never loaded the tree");
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        app.on_key(crossterm::event::KeyEvent::new(
            crossterm::event::KeyCode::Char('j'),
            crossterm::event::KeyModifiers::NONE,
        ));
        app.on_key(key);
        assert!(app.overlay.is_none());
        assert_eq!(app.chat.session, Some(source));
        assert!(app.chat.busy);
        assert_eq!(app.chat.input.as_str(), "UNSENT_DRAFT");
        assert_eq!(serde_json::to_value(&app.shared.output.borrow().attachments).unwrap(), attachments);
        assert_eq!(
            rook.store.get_session(target).unwrap().unwrap().next_seq,
            1,
            "no transfer was saved before the local turn finished"
        );
        app.chat.busy = false;
        app.continue_known(target, "target".into(), 1);
        assert_eq!(app.chat.session, Some(target));
        assert_eq!(app.chat.input.as_str(), "UNSENT_DRAFT");
        assert_eq!(serde_json::to_value(&app.shared.output.borrow().attachments).unwrap(), attachments);
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "current workspace");
    }

    #[test]
    fn detached_daemon_observers_cannot_end_a_new_branch_with_an_already_queued_failure() {
        let home = tempfile::tempdir().unwrap();
        let workspace = tempfile::tempdir().unwrap();
        let rook = rook_core::Rook::from_parts(
            rook_store::Store::open(home.path().join("store")).unwrap(),
            rook_core::Config::default(),
            rook_skills::Environment::bare("windows", "x86_64", "0.1.0"),
            rook_skills::SkillIndex::default(),
            workspace.path().to_path_buf(),
        );
        let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
        let mut app = super::App::new(crate::source::Source::Local(rook.into()), runtime, true);
        let (remote, _commands) = tokio::sync::mpsc::unbounded_channel();
        app.chat.remote = Some(remote);
        app.connection_epoch = 9;
        app.to_loop.send(super::TurnEvent::DaemonFailed(9, "OLD_BRANCH_FAILURE".into())).unwrap();
        app.detach_daemon_observer();
        app.chat.session = Some(42);
        app.chat.busy = true;
        app.chat.input.set("new branch draft");
        app.drain_turn_events();
        assert_eq!(app.chat.session, Some(42));
        assert!(app.chat.busy, "a queued failure belongs to the detached observer");
        assert_eq!(app.chat.input.as_str(), "new branch draft");
        assert!(!app.chat.log.iter().any(|(_, text)| text.contains("OLD_BRANCH_FAILURE")));
        assert!(app.chat.remote.is_none());
    }

    #[test]
    fn call_pane_reads_latest_calls_after_a_long_session() {
        let home = tempfile::tempdir().unwrap();
        let workspace = tempfile::tempdir().unwrap();
        let store = rook_store::Store::open(home.path().join("store")).unwrap();
        let (skills, _) = rook_skills::SkillIndex::discover(&[]);
        let rook = rook_core::Rook::from_parts(
            store,
            rook_core::Config::default(),
            rook_skills::Environment::bare("linux", "x86_64", "0.1.0"),
            skills,
            workspace.path().to_path_buf(),
        );
        let session = rook.start_session("long calls").unwrap();
        rook.log(session, rook_store::EventKind::ToolCall, "ask", r#"{"questions":["old"]}"#).unwrap();
        rook.log(session, rook_store::EventKind::ToolResult, "ask", "old error").unwrap();
        for _ in 0..2_001 {
            rook.log(session, rook_store::EventKind::Note, "progress", "step").unwrap();
        }
        rook.log(session, rook_store::EventKind::ToolCall, "ask", r#"{"questions":["recent"]}"#).unwrap();
        rook.log(session, rook_store::EventKind::ToolResult, "ask", "recent error").unwrap();

        let (calls, older) =
            super::recent_calls(&crate::source::Source::Local(rook.into()), session).unwrap();
        assert!(older, "the pane must disclose that its event window has a beginning");
        assert_eq!(calls.len(), 1, "old calls must not displace the newest call");
        assert!(calls[0].given.contains("recent"));
        assert_eq!(calls[0].came_back.as_deref(), Some("recent error"));
    }

    #[test]
    fn retry_commands_are_in_tui_completion_without_replacing_shared_commands() {
        let names: Vec<_> = tui_commands_matching("/re").into_iter().map(|(name, ..)| *name).collect();
        assert!(names.contains(&"retry"));
        assert!(names.contains(&"retry-stop"));
        assert!(tui_commands_matching("/discard ").iter().any(|(name, ..)| *name == "discard"));
        assert!(tui_commands_matching("/discard-stop ").iter().any(|(name, ..)| *name == "discard-stop"));
        assert!(tui_commands_matching("/session").iter().any(|(name, ..)| *name == "session"));
        assert!(tui_commands_matching("/export-html ").iter().any(|(name, ..)| *name == "export-html"));
    }

    #[test]
    fn saved_goal_admission_frees_the_prompt_without_resetting_its_live_view_or_draft() {
        let home = tempfile::tempdir().unwrap();
        let workspace = tempfile::tempdir().unwrap();
        let rook = rook_core::Rook::from_parts(
            rook_store::Store::open(home.path().join("store")).unwrap(),
            rook_core::Config::default(),
            rook_skills::Environment::bare("windows", "x86_64", "0.1.0"),
            rook_skills::SkillIndex::default(),
            workspace.path().to_path_buf(),
        );
        let session = rook.start_session("goal admission").unwrap();
        let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
        let mut app = super::App::new(crate::source::Source::Local(rook.into()), runtime, true);
        let session_text = rook_store::format_session_id(session);
        app.chat.session = Some(session);
        app.chat.busy = true;
        app.chat.goal_generation = Some("saved-generation".into());
        app.chat.turn_id = Some("stage-turn".into());
        app.chat.input.set("UNSENT_TARGET_DRAFT");
        app.chat
            .prompt_retry
            .remember(&super::ClientMessage::Prompt {
                session: Some(session_text.clone()),
                text: "/goal inspect".into(),
                id: Some("caller".into()),
                target: None,
                options: Default::default(),
            })
            .unwrap();
        let event = |id: &str| super::ChatEvent::Agent {
            text: "Goal request saved.".into(),
            receipt: None,
            admission: Some(rook_proto::PromptAdmission { session: session_text.clone(), id: id.into() }),
            extension_ui: None,
        };
        app.heard_from_daemon(event("foreign"));
        assert!(app.chat.prompt_retry.pending());
        app.heard_from_daemon(event("caller"));
        assert!(!app.chat.prompt_retry.pending());
        assert_eq!(app.chat.session, Some(session));
        assert!(app.chat.busy);
        assert_eq!(app.chat.goal_generation.as_deref(), Some("saved-generation"));
        assert_eq!(app.chat.turn_id.as_deref(), Some("stage-turn"));
        assert_eq!(app.chat.input.as_str(), "UNSENT_TARGET_DRAFT");
    }

    #[test]
    fn uncertain_ordinary_stop_keeps_its_identity_until_acknowledged() {
        let home = tempfile::tempdir().unwrap();
        let workspace = tempfile::tempdir().unwrap();
        let rook = rook_core::Rook::from_parts(
            rook_store::Store::open(home.path().join("store")).unwrap(),
            rook_core::Config::default(),
            rook_skills::Environment::bare("linux", "x86_64", "0.1.0"),
            rook_skills::SkillIndex::default(),
            workspace.path().to_path_buf(),
        );
        let session = rook.start_session("stop retry").unwrap();
        let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
        let mut app = super::App::new(crate::source::Source::Local(std::sync::Arc::new(rook)), runtime, true);
        app.chat.session = Some(session);
        app.chat.turn_id = Some("turn-one".into());
        app.chat.busy = true;
        let (remote, mut received) = tokio::sync::mpsc::unbounded_channel();
        app.chat.remote = Some(remote);
        app.on_action(super::Action::Stop);
        let first = received.try_recv().unwrap();
        let saved = app.chat.stop_attempt.clone().unwrap();
        assert!(saved.generation.is_none());
        assert_eq!(saved.turn.as_deref(), Some("turn-one"));
        app.heard_from_daemon(super::ChatEvent::Failed { message: "socket lost".into() });
        assert_eq!(app.chat.stop_attempt.as_ref().unwrap().id, saved.id);
        assert_eq!(serde_json::to_value(first).unwrap(), serde_json::to_value(saved.frame()).unwrap());
        assert!(app.chat.log.iter().any(|(_, line)| line.contains("/retry-stop")));
        let (reconnected, mut repeated) = tokio::sync::mpsc::unbounded_channel();
        app.chat.remote = Some(reconnected);
        app.chat.busy = true;
        app.chat.turn_id = None;
        app.retry_stop();
        assert!(repeated.try_recv().is_err(), "a rejoin without identity cannot resend Stop");
        app.chat.turn_id = Some("another-turn".into());
        app.retry_stop();
        assert!(repeated.try_recv().is_err(), "a different ordinary turn cannot receive the saved Stop");
        app.chat.turn_id = Some("turn-one".into());
        app.chat.goal_generation = Some("promoted-goal".into());
        app.retry_stop();
        assert!(repeated.try_recv().is_err(), "an ordinary Stop must not pause a promoted goal");
        app.chat.goal_generation = None;
        app.retry_stop();
        assert_eq!(
            serde_json::to_value(repeated.try_recv().unwrap()).unwrap(),
            serde_json::to_value(saved.frame()).unwrap(),
            "retry must send the original caller ID and turn"
        );
        app.heard_from_daemon(super::ChatEvent::Turn { id: "turn-one".into(), prompt_id: None });
        assert!(app.chat.stop_attempt.is_some(), "reattaching to the same turn retains retry identity");
        app.heard_from_daemon(super::ChatEvent::StopApplied {
            id: saved.id.clone(),
            generation: None,
            already_applied: true,
        });
        assert!(app.chat.stop_attempt.is_none());
        app.chat.stop_attempt = Some(saved);
        app.heard_from_daemon(super::ChatEvent::Turn { id: "turn-two".into(), prompt_id: None });
        assert!(app.chat.stop_attempt.is_none(), "a successor must not inherit the old Stop");

        let saved_goal = super::StopAttempt {
            session,
            id: rook_store::format_session_id(rook_store::new_session_id()),
            generation: Some("saved-generation".into()),
            turn: None,
        };
        app.chat.stop_attempt = Some(saved_goal.clone());
        app.chat.goal_generation = None;
        app.retry_stop();
        assert!(repeated.try_recv().is_err(), "unknown goal identity cannot settle a goal Stop");
        app.chat.goal_generation = Some("replacement-generation".into());
        app.retry_stop();
        assert!(repeated.try_recv().is_err(), "a replacement generation cannot receive the old Stop");
        app.chat.goal_generation = saved_goal.generation.clone();
        app.retry_stop();
        assert_eq!(
            serde_json::to_value(repeated.try_recv().unwrap()).unwrap(),
            serde_json::to_value(saved_goal.frame()).unwrap(),
            "the same running generation can be stopped"
        );
        app.chat.session = Some(rook_store::new_session_id());
        app.retry_stop();
        assert!(repeated.try_recv().is_err(), "a different session cannot receive the old Stop");
    }

    #[test]
    fn a_new_tui_window_recovers_the_saved_stop_for_its_session() {
        let home = tempfile::tempdir().unwrap();
        let workspace = tempfile::tempdir().unwrap();
        let rook = std::sync::Arc::new(rook_core::Rook::from_parts(
            rook_store::Store::open(home.path().join("store")).unwrap(),
            rook_core::Config::default(),
            rook_skills::Environment::bare("linux", "x86_64", "0.1.0"),
            rook_skills::SkillIndex::default(),
            workspace.path().to_path_buf(),
        ));
        let session = rook.start_session("saved stop").unwrap();
        let turn = rook_store::format_session_id(rook_store::new_session_id());
        let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
        let mut first = super::App::new(crate::source::Source::Local(rook.clone()), runtime, true);
        first.stop_retry =
            Some(super::stop_retry::Journal::new(home.path().to_path_buf(), workspace.path()).unwrap());
        first.chat.session = Some(session);
        first.chat.turn_id = Some(turn);
        first.chat.busy = true;
        let (remote, mut sent) = tokio::sync::mpsc::unbounded_channel();
        first.chat.remote = Some(remote);
        first.on_action(super::Action::Stop);
        let original = serde_json::to_value(sent.try_recv().unwrap()).unwrap();
        let id = first.chat.stop_attempt.as_ref().unwrap().id.clone();
        drop(first);

        let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
        let mut reopened = super::App::new(crate::source::Source::Local(rook), runtime, true);
        reopened.stop_retry =
            Some(super::stop_retry::Journal::new(home.path().to_path_buf(), workspace.path()).unwrap());
        reopened.continue_known(session, "saved stop".into(), 1);
        assert_eq!(reopened.chat.stop_attempt.as_ref().unwrap().id, id);
        reopened.heard_from_daemon(super::ChatEvent::Snapshot {
            session: rook_store::format_session_id(session),
            running: false,
            truncated: false,
            approvals: Vec::new(),
            questions: Vec::new(),
        });
        let mut screen = ratatui::Terminal::new(ratatui::backend::TestBackend::new(100, 30)).unwrap();
        screen.draw(|frame| reopened.draw(frame)).unwrap();
        let footer: String =
            (0..100).map(|column| screen.backend().buffer()[(column, 29)].symbol()).collect();
        assert!(footer.contains("/retry-stop"), "snapshot must not hide the recovered retry: {footer}");
        let (remote, mut sent) = tokio::sync::mpsc::unbounded_channel();
        reopened.chat.remote = Some(remote);
        reopened.retry_stop();
        assert_eq!(serde_json::to_value(sent.try_recv().unwrap()).unwrap(), original);
        reopened.heard_from_daemon(super::ChatEvent::StopApplied {
            id,
            generation: None,
            already_applied: true,
        });
        assert!(reopened.stop_retry.as_ref().unwrap().load(session).unwrap().is_none());
    }

    #[test]
    fn request_effort_status_changes_are_visible_without_repeating_every_step() {
        let mut chat = Chat::default();
        let first = "route: effort requested max; sent reasoning_effort=high".to_string();
        chat.effort_report(first.clone());
        chat.effort_report(first.clone());
        assert_eq!(chat.log.len(), 1);
        assert!(chat.log[0].1.contains(&first));
        let omitted =
            "route: effort requested max; not sent: endpoint refused the effort parameter".to_string();
        chat.effort_report(omitted.clone());
        assert_eq!(chat.log.len(), 2);
        assert!(chat.log[1].1.contains(&omitted));
    }

    #[test]
    fn daemon_steering_waits_for_a_session_id_and_never_uses_the_local_runner_queue_afterwards() {
        let (sender, mut receiver) = tokio::sync::mpsc::unbounded_channel();
        let mut chat = super::Chat { remote: Some(sender), busy: true, ..Default::default() };
        let pending = rook_core::agent::Interjections::default();
        chat.interject("before the session ID", false, &pending).unwrap();
        assert!(receiver.try_recv().is_err(), "a prompt without an ID would start another session");
        chat.session = Some(42);
        for text in pending.take() {
            chat.interject(&text, false, &pending).unwrap();
        }
        chat.interject("after the session ID", false, &pending).unwrap();
        assert!(pending.take().is_empty(), "rookd never reads the local runner's queue");
        for expected in ["before the session ID", "after the session ID"] {
            let super::ClientMessage::Prompt { session, text, id, target, options } =
                receiver.try_recv().unwrap()
            else {
                panic!("expected a prompt addressed to the running session")
            };
            assert_eq!(session, Some(rook_store::format_session_id(42)));
            assert_eq!(text, expected);
            assert!(id.is_some());
            assert!(target.is_none());
            assert!(options.attachments.is_empty());
            assert!(options.output.is_none());
            assert!(options.recipe.is_none());
        }
    }

    #[test]
    fn a_closed_daemon_channel_does_not_claim_that_steering_was_queued() {
        let (sender, receiver) = tokio::sync::mpsc::unbounded_channel();
        drop(receiver);
        let mut chat = super::Chat { remote: Some(sender), busy: true, ..Default::default() };
        let pending = rook_core::agent::Interjections::default();
        for session in [None, Some(42)] {
            chat.session = session;
            let error = chat.interject("do not lose this", false, &pending).unwrap_err();
            assert!(error.to_string().contains("not sent"));
            assert!(pending.take().is_empty());
        }
        chat.remote = None;
        assert!(chat.interject("disconnected", false, &pending).is_err());
        chat.interject("local turn", true, &pending).unwrap();
        assert_eq!(pending.take(), ["local turn"]);
    }

    #[test]
    fn receipt_updates_follow_identity_revision_and_session_instead_of_submission_order() {
        use rook_proto::queue::{Notice, Status};
        let mut chat = super::Chat { session: Some(42), ..Default::default() };
        let notice = |reference: &str, revision, status| Notice {
            session: rook_store::format_session_id(42),
            reference: reference.into(),
            revision,
            status,
        };
        chat.push("you", "withdraw this first");
        chat.push("stat", super::Chat::QUEUED);
        chat.push("you", "accept the second");
        chat.push("stat", super::Chat::QUEUED);
        chat.receipt_notice(notice("session.first", 0, Status::Queued), "original first");
        chat.receipt_notice(notice("session.second", 0, Status::Queued), "original second");
        chat.receipt_notice(notice("session.first", 1, Status::Withdrawn), "withdraw this first");
        chat.taken_up("edited second", Some(notice("session.second", 1, Status::Accepted)));
        let accepted = chat.log.clone();
        chat.receipt_notice(notice("session.second", 1, Status::Queued), "late edit acknowledgement");
        chat.receipt_notice(notice("session.first", 0, Status::Queued), "late submission");
        let mut other = notice("session.second", 2, Status::Accepted);
        other.session = rook_store::format_session_id(43);
        chat.receipt_notice(other, "another conversation");
        assert_eq!(chat.log, accepted, "late or cross-session events cannot change current receipts");
        assert!(chat.log[4].1.contains("withdrawn"));
        assert!(chat.log[5].1.contains("edited second"));
        assert_eq!(chat.log[1].1, super::Chat::QUEUED, "receipt events never tick an unrelated local row");
        chat.taken_up("never submitted here", None);
        assert_eq!(chat.log, accepted, "unidentified text is not FIFO authority either");
    }

    #[test]
    fn receipt_metadata_is_evicted_with_its_bounded_scrollback_row() {
        use rook_proto::queue::{Notice, Status};
        let mut chat = super::Chat { session: Some(42), ..Default::default() };
        let text = "x".repeat(super::MAX_SCROLLBACK / 3);
        assert!(text.len() * 6 > super::MAX_SCROLLBACK, "the setup exceeds the cap");
        for n in 0..6 {
            chat.receipt_notice(
                Notice {
                    session: rook_store::format_session_id(42),
                    reference: format!("session.{n}"),
                    revision: 0,
                    status: Status::Accepted,
                },
                &text,
            );
        }
        assert!(chat.log.len() < 6, "rows must actually be evicted");
        assert_eq!(chat.receipt_lines.len(), chat.log.len());
        assert!(!chat.receipt_lines.values().any(|r| r.reference == "session.0"));
        for (index, notice) in &chat.receipt_lines {
            assert!(chat.log[*index].1.contains(&notice.reference));
        }
    }

    /// A line typed while a turn runs is marked when the turn takes it up.
    ///
    /// The window promised "the turn will see this at its next step" and then
    /// said nothing more, so the person was left watching a queue with no
    /// visible end — and there is a real wait there, because a request that has
    /// already been sent cannot be added to.
    #[test]
    fn a_line_said_during_a_turn_is_ticked_when_the_turn_takes_it_up() {
        let mut chat = super::Chat::default();
        chat.push("you", "ship the prototype");
        chat.push("stat", super::Chat::QUEUED);
        chat.push("you", "and hurry");
        chat.push("stat", super::Chat::QUEUED);

        // Oldest first, because the turn takes them in the order they were
        // said, so the ticks land on the lines the queue emptied.
        chat.taken_up("ship the prototype", None);
        let marks: Vec<&str> =
            chat.log.iter().filter(|(k, _)| *k == "stat").map(|(_, b)| b.as_str()).collect();
        assert_eq!(marks, vec![super::Chat::TAKEN, super::Chat::QUEUED], "the first one only");

        chat.taken_up("and hurry", None);
        let marks: Vec<&str> =
            chat.log.iter().filter(|(k, _)| *k == "stat").map(|(_, b)| b.as_str()).collect();
        assert_eq!(marks, vec![super::Chat::TAKEN, super::Chat::TAKEN], "and then the second");

        // Nothing left waiting, and nothing else is disturbed.
        chat.taken_up("a third nobody queued", None);
        assert_eq!(chat.log.iter().filter(|(k, _)| *k == "you").count(), 2, "the messages are untouched");
    }

    /// A command typed while a turn runs is a command, not a sentence.
    ///
    /// It was queued as its own text and nothing else, so `/goal …` set no
    /// goal: the line went to the model as a sentence beginning with a slash,
    /// while the window answered "the turn will see this", which reads as the
    /// command having been taken. Reported by somebody who set a goal that was
    /// never set.
    #[test]
    fn a_slash_command_is_told_from_a_sentence_and_from_a_paste() {
        assert_eq!(super::slash("/goal ship the prototype"), Some("goal ship the prototype"));
        assert_eq!(super::slash("/context"), Some("context"));
        // Not a command: a turn without tools, which goes the ordinary way.
        assert_eq!(super::slash("/btw what is the port"), None);
        // Not a command: a paste that happens to begin with a path. Reading it
        // as one answers a paste with "no such command".
        assert_eq!(
            super::slash(
                "/etc/hosts
and the next line"
            ),
            None
        );
        assert_eq!(super::slash("just a sentence"), None);
    }

    #[test]
    fn side_question_while_busy_never_enters_the_foreground_correction_queue() {
        let home = tempfile::tempdir().unwrap();
        let rook = rook_core::Rook::from_parts(
            rook_store::Store::open(home.path().join("store")).unwrap(),
            rook_core::Config::default(),
            rook_skills::Environment::bare("test", "test", "1"),
            Default::default(),
            home.path().into(),
        );
        let session = rook.start_session("busy side question").unwrap();
        let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
        let mut app = super::App::new(crate::source::Source::Local(rook.into()), runtime, true);
        app.chat.session = Some(session);
        app.chat.busy = true;
        app.chat.input.set("/btw What is the selected port?");
        app.send();
        eprintln!(
            "side fixture log={:?}, input={:?}, queue={:?}",
            app.chat.log,
            app.chat.input.as_str(),
            app.queue.preview(Some(session))
        );
        assert!(
            !app.chat.log.iter().any(|(_, line)| line.contains("/queue retains the ID")),
            "A side question must not become a foreground correction"
        );
        assert!(app.chat.busy && app.chat.session == Some(session));
    }

    #[test]
    fn slash_commands_during_a_turn_leave_the_correction_queue_free() {
        let home = tempfile::tempdir().unwrap();
        let workspace = tempfile::tempdir().unwrap();
        let rook = rook_core::Rook::from_parts(
            rook_store::Store::open(home.path().join("store")).unwrap(),
            rook_core::Config::default(),
            rook_skills::Environment::bare("linux", "x86_64", "0.1.0"),
            rook_skills::SkillIndex::default(),
            workspace.path().to_path_buf(),
        );
        let session = rook.start_session("slash while busy").unwrap();
        let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
        let mut app = super::App::new(crate::source::Source::Local(std::sync::Arc::new(rook)), runtime, true);
        app.chat.session = Some(session);
        app.chat.busy = true;
        for command in ["/context", "/jobs", "/diff", "/help", "/rewind 0"] {
            app.overlay = None;
            app.chat.input.set(command);
            app.send();
            assert!(app.chat.input.is_empty(), "{command} was handled as a command");
        }
        assert!(app.chat.log.iter().any(|(_, line)| line.contains("not while a turn is running")));
        assert!(!app.chat.log.iter().any(|(_, line)| line.contains("submitting · /queue")));
        app.chat.input.set("actual correction");
        app.send();
        assert!(app.chat.log.iter().any(|(_, line)| line.contains("submitting · /queue")));
    }

    #[test]
    fn restored_chat_keeps_asides_without_showing_auxiliary_accounting_records() {
        let home = tempfile::tempdir().unwrap();
        let rook = rook_core::Rook::from_parts(
            rook_store::Store::open(home.path().join("store")).unwrap(),
            rook_core::Config::default(),
            rook_skills::Environment::bare("windows", "x86_64", "0.1.0"),
            rook_skills::SkillIndex::default(),
            home.path().into(),
        );
        let session = rook.start_session("accounting records").unwrap();
        rook.log(session, rook_store::EventKind::UserMessage, "", "visible prompt").unwrap();
        rook.log(session, rook_store::EventKind::AssistantMessage, "", "visible answer").unwrap();
        rook.log(session, rook_store::EventKind::Note, "btw", "visible aside").unwrap();
        let receipt = serde_json::json!({"purpose":"aside","receipt":{"phase":"ordinary","usage":{"input_tokens":0,"output_tokens":0,"cache_read_tokens":0,"cache_write_tokens":0},"complete":false,"elapsed_ms":0}});
        rook.log(session, rook_store::EventKind::Note, "rook:model-aux:v1", &receipt.to_string()).unwrap();
        rook.log(session, rook_store::EventKind::Note, "rook:model-attempt:v1", "internal attempt data")
            .unwrap();
        rook.log(session, rook_store::EventKind::Note, "compaction usage", "compaction provider usage")
            .unwrap();
        rook.log(session, rook_store::EventKind::Note, "branch summary usage", "summary provider usage")
            .unwrap();
        let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
        let mut app = super::App::new(crate::source::Source::Local(rook.into()), runtime, true);
        app.recall_conversation(session, None);
        let text: String = app.chat.log.iter().map(|(_, line)| line.as_str()).collect();
        assert!(
            text.contains("visible prompt")
                && text.contains("visible answer")
                && text.contains("visible aside")
        );
        assert!(!text.contains("rook:model-aux") && !text.contains("compaction provider usage"));
        assert!(!text.contains("rook:model-attempt") && !text.contains("internal attempt data"));
        assert!(!text.contains("branch summary usage") && !text.contains("summary provider usage"));
    }

    #[test]
    fn withdrawn_message_appends_without_splitting_the_draft_and_undo_restores_the_cursor() {
        let mut input = Typing::default();
        input.set("текст🙂");
        input.left();
        let cursor = input.at;
        input.append_withdrawn("next\r\nline");
        assert_eq!(input.as_str(), "текст🙂\n\nnext\nline");
        input.undo();
        assert_eq!(input.as_str(), "текст🙂");
        assert_eq!(input.at, cursor);
        input.redo();
        assert_eq!(input.as_str(), "текст🙂\n\nnext\nline");
    }

    #[test]
    fn compact_session_list_keeps_families_and_the_selected_child() {
        let rows: Vec<_> = [0, 1, 2, 1, 0, 1]
            .into_iter()
            .enumerate()
            .map(|(index, depth)| rook_core::session_list::Row {
                index,
                depth,
                prefix: String::new(),
                continuation: String::new(),
            })
            .collect();
        assert_eq!(compact_rows(&rows, None, |_| false), vec![(0, 3), (4, 1)]);
        assert_eq!(compact_rows(&rows, Some(2), |_| false), vec![(0, 2), (2, 0), (4, 1)]);
        assert_eq!(
            compact_rows(&rows, Some(2), |i| matches!(i, 2 | 3 | 5)),
            vec![(0, 1), (2, 0), (3, 0), (4, 0), (5, 0)]
        );
    }

    #[test]
    fn history_overscroll_is_clamped_to_the_last_visible_page() {
        let mut scroll = ParagraphScroll::default();
        scroll.jump(u16::MAX);
        let body = Paragraph::new("one\ntwo\nthree\nfour").wrap(Wrap { trim: false });
        assert_eq!(scroll.offset(&body, Rect::new(0, 0, 12, 5)), 1);
        assert_eq!(scroll.offset(&body, Rect::new(0, 0, 12, 9)), 0);
    }

    #[test]
    fn model_shortcut_and_command_preserve_draft_and_settings() {
        let (_home, mut app, _rook, _) = follow_up_window(4096);
        let effort = app.shared.effort.get();
        app.endpoints = vec!["other".into(), "preferred".into()];
        *app.shared.model.borrow_mut() = Some("preferred".into());
        app.chat.input.set("draft");
        assert!(!app.expanded_sessions);
        app.on_key(crossterm::event::KeyEvent::new(KeyCode::F(10), KeyModifiers::NONE));
        assert!(app.overlay == Some(Overlay::Models));
        assert_eq!(app.endpoint_state.selected(), Some(1));
        app.on_key(crossterm::event::KeyEvent::new(KeyCode::Char('e'), KeyModifiers::NONE));
        assert_ne!(app.picker.effort, Some(effort));
        assert_eq!(app.shared.effort.get(), effort);
        app.overlay = None;
        app.command("model");
        assert!(app.overlay == Some(Overlay::Models));
        assert_eq!(app.chat.input.as_str(), "draft");
        assert_eq!(app.shared.effort.get(), effort);
    }

    #[test]
    fn drain_turn_events_bounds_batch_and_merges_all_chunks_in_order() {
        let (_home, mut app, _, _) = follow_up_window(4096);
        app.chat.clear_log();
        app.chat.busy = true;

        const TOTAL: usize = 1000;
        let expected = |n: usize| -> String { (0..n).map(|i| format!("{i},")).collect::<String>() };

        for index in 0..TOTAL {
            app.to_loop.send(super::TurnEvent::Text(index.to_string() + ",")).unwrap();
        }

        // One drain must be bounded, and must merge into a single log entry.
        app.drain_turn_events();
        let merged = app.chat.log.last().unwrap().1.clone();
        let mut seen = merged.matches(',').count();
        assert!((1..=128).contains(&seen), "first drain handled {seen} chunks, expected 1..=128");
        assert_eq!(merged, expected(seen), "first drain dropped or reordered chunks");

        // A draft typed mid-stream must survive every subsequent drain.
        app.chat.input.set("draft");

        let mut iterations = 0usize;
        while seen < TOTAL {
            assert!(iterations < 1024, "drain stalled after {seen}/{TOTAL} chunks");
            iterations += 1;

            app.drain_turn_events();

            let merged = app.chat.log.last().unwrap().1.clone();
            let now = merged.matches(',').count();
            assert!(now > seen, "drain made no progress at {seen}/{TOTAL}");
            assert!(now <= TOTAL, "drain yielded {now} chunks, more than the {TOTAL} sent");
            assert_eq!(merged, expected(now), "chunks dropped or reordered at {now}");
            assert_eq!(app.chat.input.as_str(), "draft", "drain clobbered the input draft at {now}/{TOTAL}");
            seen = now;
        }

        assert_eq!(seen, TOTAL, "not all chunks arrived");
        assert_eq!(app.chat.log.last().unwrap().1, expected(TOTAL));
        assert_eq!(app.chat.input.as_str(), "draft");
    }

    #[test]
    fn wheel_bursts_drain_in_bounded_batches_without_losing_input() {
        struct Wheel(usize);
        impl crate::paste::Keys for Wheel {
            fn now(&self) -> std::time::Instant {
                static CLOCK: std::sync::OnceLock<std::time::Instant> = std::sync::OnceLock::new();
                *CLOCK.get_or_init(std::time::Instant::now)
            }
            fn next(&mut self, _: Duration) -> std::io::Result<Option<Event>> {
                if self.0 == 0 {
                    return Ok(None);
                }
                self.0 -= 1;
                Ok(Some(Event::Mouse(event::MouseEvent {
                    kind: MouseEventKind::ScrollUp,
                    column: 0,
                    row: 0,
                    modifiers: KeyModifiers::NONE,
                })))
            }
        }
        let (_home, mut app, _rook, _) = follow_up_window(4096);
        let mut input = Wheel(180);
        app.drain_input(&mut input).unwrap();
        assert_eq!((input.0, app.chat.scroll), (52, 384));
        app.drain_input(&mut input).unwrap();
        assert_eq!((input.0, app.chat.scroll), (0, 540));
        app.on_action(Action::PageUp);
        assert_eq!(app.chat.scroll, 550);
        app.on_action(Action::PageDown);
        assert_eq!(app.chat.scroll, 540);
    }

    #[test]
    fn reversing_a_wheel_burst_moves_immediately_and_end_follows_streaming_output() {
        use ratatui::{Terminal, backend::TestBackend};
        let (_home, mut app, _rook, _) = follow_up_window(4096);
        let mut terminal = Terminal::new(TestBackend::new(80, 24)).unwrap();
        app.chat.clear_log();
        for i in 0..50 {
            app.chat.push("stat", &format!("line {i}"));
        }
        terminal.draw(|f| app.draw_chat(f, f.area())).unwrap();
        for _ in 0..180 {
            app.on_scroll(MouseEventKind::ScrollUp);
        }
        app.on_scroll(MouseEventKind::ScrollDown);
        terminal.draw(|f| app.draw_chat(f, f.area())).unwrap();
        let after_reverse = app.chat.scroll;
        app.on_action(Action::PageUp);
        assert_eq!(app.chat.scroll, after_reverse + 3);
        app.chat.push("stat", "new output");
        terminal.draw(|f| app.draw_chat(f, f.area())).unwrap();
        assert_eq!(app.chat.scroll, after_reverse + 5);
        app.on_action(Action::End);
        app.chat.push("stat", "more output");
        terminal.draw(|f| app.draw_chat(f, f.area())).unwrap();
        assert_eq!(app.chat.scroll, 0);
    }

    pub(super) fn follow_up_window(
        limit: usize,
    ) -> (tempfile::TempDir, App, std::sync::Arc<rook_core::Rook>, u128) {
        let home = tempfile::tempdir().unwrap();
        let mut config = rook_core::Config::default();
        config.work.max_message_bytes = limit;
        config.tui.keys.insert("prompt.followup".into(), vec!["f9".into()]);
        let rook = std::sync::Arc::new(rook_core::Rook::from_parts(
            rook_store::Store::open(home.path().join("store")).unwrap(),
            config,
            rook_skills::Environment::bare("windows", "x86_64", "0.1.0"),
            rook_skills::SkillIndex::default(),
            home.path().to_path_buf(),
        ));
        let session = rook.start_session("named follow-up").unwrap();
        rook_core::work::managed::start(
            &rook,
            rook_proto::work::Start {
                goal: "inspect evidence".into(),
                workspace: None,
                conversation: Some(rook_proto::work::Conversation {
                    session: rook_store::format_session_id(session),
                    model: None,
                    effort: "high".into(),
                    stance: "assist".into(),
                    options: Default::default(),
                }),
                autonomous: false,
                max_iterations: None,
                max_tokens: None,
                max_seconds: None,
            },
        )
        .unwrap();
        let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
        let mut app = App::new(crate::source::Source::Local(rook.clone()), runtime, true);
        app.chat.session = Some(session);
        (home, app, rook, session)
    }

    #[test]
    fn followup_key_and_palette_queue_the_same_unicode_draft_without_a_turn() {
        for palette in [false, true] {
            let (_home, mut app, rook, session) = follow_up_window(4096);
            let text = "Следующее поручение 🙂\nsecond line";
            let before = rook.store.get_session(session).unwrap().unwrap().next_seq;
            // An existing identical history entry also verifies deduplication;
            // these library tests never append to the operator's global history.
            app.chat.history = vec![format!("/followup {text}")];
            app.chat.input.set(text);
            if palette {
                app.overlay = Some(Overlay::Palette);
                app.palette.set("prompt.followup");
                let entries = app.palette_entries();
                assert_eq!(entries.len(), 1, "{entries:?}");
                assert_eq!(entries[0].0, "action: prompt.followup");
                assert!(entries[0].1.contains("f9"));
                app.on_palette_key(crossterm::event::KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
                assert!(app.overlay.is_none());
            } else {
                app.on_key(crossterm::event::KeyEvent::new(KeyCode::F(9), KeyModifiers::NONE));
            }
            assert!(app.chat.input.is_empty());
            assert_eq!(app.chat.history, [format!("/followup {text}")]);
            app.chat.input.set("WAITING_NEW_DRAFT");
            app.on_key(crossterm::event::KeyEvent::new(KeyCode::F(9), KeyModifiers::NONE));
            assert_eq!(app.chat.input.as_str(), "WAITING_NEW_DRAFT");
            assert_eq!(app.chat.history.len(), 1, "a pending send must not admit the next draft");
            let until = std::time::Instant::now() + std::time::Duration::from_secs(30);
            let entry = loop {
                app.queue.poll(Some(session));
                if let Some((receipt, text)) = app.queue.take_notice() {
                    assert!(text.contains("Следующее поручение 🙂"));
                    break app.source.queue_read(session, &receipt.reference).unwrap();
                }
                assert!(std::time::Instant::now() < until, "follow-up was never saved");
                std::thread::sleep(std::time::Duration::from_millis(5));
            };
            assert_eq!(entry.receipt.text, text);
            assert!(entry.receipt.applied_at.is_none());
            let follow_up = entry.receipt.follow_up.unwrap();
            assert!(follow_up.after.starts_with("goal."));
            assert!(follow_up.reserved.is_none());
            assert!(follow_up.goal.is_some());
            assert!(!app.chat.busy, "queueing does not start a model turn");
            assert_eq!(app.chat.input.as_str(), "WAITING_NEW_DRAFT");
            assert_eq!(app.source.queue_page(session, &Default::default()).unwrap().items.len(), 1);
            assert_eq!(rook.store.get_session(session).unwrap().unwrap().next_seq, before);
        }
    }

    #[test]
    fn refused_followup_actions_keep_the_draft_options_and_question_editable() {
        let (_home, mut app, _rook, session) = follow_up_window(16);
        let key = crossterm::event::KeyEvent::new(KeyCode::F(9), KeyModifiers::NONE);
        app.picker.unconfirmed.insert(session);
        app.chat.input.set("draft");
        app.on_key(key);
        assert_eq!(app.chat.input.as_str(), "draft");
        assert!(app.chat.log.last().unwrap().1.contains("Confirm the model"));
        app.picker.unconfirmed.remove(&session);
        app.chat.input.take();
        let oversized = "🙂".repeat(5);
        assert!(oversized.len() > 16, "the message must exceed the byte limit");
        app.chat.input.set(&oversized);
        app.on_key(key);
        assert_eq!(app.chat.input.as_str(), oversized);
        assert!(app.chat.log.last().unwrap().1.contains("max_message_bytes"));
        app.chat.input.undo();
        assert!(app.chat.input.is_empty(), "refusal must preserve undo");
        app.chat.input.set("answer draft");
        app.chat.asking = Some(Asking {
            id: "question".into(),
            questions: vec![Question { question: "Which?".into(), choices: vec![], multi: false }],
            at: 0,
            chosen: vec![],
        });
        app.on_key(key);
        assert_eq!(app.chat.input.as_str(), "answer draft");
        assert!(app.chat.asking.as_ref().unwrap().chosen.is_empty());
        app.chat.asking = None;
        app.chat.pending = Some(asking_to_run("echo approval"));
        app.on_action(Action::FollowUp);
        assert_eq!(app.chat.input.as_str(), "answer draft");
        assert!(app.chat.pending.is_some(), "a follow-up cannot answer an approval");
        app.chat.pending = None;
        app.chat.session = None;
        app.on_key(key);
        assert_eq!(app.chat.input.as_str(), "answer draft");
        app.chat.session = Some(session);
        for options in [
            rook_proto::TurnOptions {
                attachments: vec![rook_proto::Attachment::Text { name: "note".into(), text: "kept".into() }],
                ..Default::default()
            },
            rook_proto::TurnOptions {
                recipe: Some(rook_proto::RecipeInvocation {
                    path: "recipe".into(),
                    parameters: Default::default(),
                }),
                ..Default::default()
            },
            rook_proto::TurnOptions { output: Some("answer.txt".into()), ..Default::default() },
            rook_proto::TurnOptions {
                output_schema: Some(serde_json::json!({"type":"object"})),
                ..Default::default()
            },
        ] {
            *app.shared.output.borrow_mut() = options;
            let before = serde_json::to_value(&*app.shared.output.borrow()).unwrap();
            app.on_key(key);
            assert_eq!(app.chat.input.as_str(), "answer draft");
            assert_eq!(serde_json::to_value(&*app.shared.output.borrow()).unwrap(), before);
            assert!(app.chat.log.last().unwrap().1.contains("text only"));
        }
        assert!(app.source.queue_page(session, &Default::default()).unwrap().items.is_empty());
    }

    /// The few that cannot run while a turn is running, and why.
    ///
    /// Named rather than allow-listed: each moves the ground the turn is
    /// standing on. Everything else is either what the turn is run under —
    /// better changed now than after it finishes — or does not touch it.
    #[test]
    fn what_cannot_run_under_a_turn_is_what_would_move_it() {
        for refused in ["session 01ABC", "new", "undo", "rewind"] {
            assert!(super::while_running(refused).is_some(), "{refused} moves the turn");
        }
        for allowed in ["goal ship it", "stance autonomous", "effort high", "context", "jobs", "diff"] {
            assert!(super::while_running(allowed).is_none(), "{allowed} is safe under a turn");
        }
    }

    /// The chat pane measures itself in rows, not in lines.
    ///
    /// `Paragraph::scroll` moves by rendered rows. The pane counted the lines
    /// before they were wrapped, so on a pane narrow enough to wrap it scrolled
    /// short by exactly what the wrapping added, and that much of the newest
    /// output sat below the bottom edge where nothing could reach it. Reported
    /// as output that only turned up when the next thing was typed — the line
    /// count growing until the scroll it implied happened to reach far enough.
    #[test]
    fn what_the_chat_pane_scrolls_by_is_rows_and_not_lines() {
        use ratatui::text::Line;
        use ratatui::widgets::{Paragraph, Wrap};

        let long = "  Compiling rook-core v0.3.0 (/home/runner/work/rook/rook/crates/rook-core) and more";
        let lines: Vec<Line> =
            std::iter::once(Line::from("exit 0")).chain(std::iter::repeat_n(Line::from(long), 5)).collect();
        let logical = lines.len() as u16;
        let body = Paragraph::new(lines).wrap(Wrap { trim: false });

        // Narrow enough to wrap, which is the case that was broken.
        let rows = super::rendered_rows(&body, 60);
        assert!(rows > logical, "the precondition: this text wraps, {rows} rows from {logical} lines");

        // The newest row has to be on screen when nothing is scrolled back. A
        // count of lines would put `logical - visible` rows between the top and
        // the view, leaving `rows - logical` of the newest below the edge.
        let visible = 10u16;
        let scrolled = rows.saturating_sub(visible);
        assert_eq!(scrolled + visible, rows, "the last row sits on the bottom line");
        assert!(
            logical.saturating_sub(visible) + visible < rows,
            "and counting lines would have left {} rows below the edge",
            rows - logical
        );

        // Wide enough that nothing wraps, the two agree — which is why this was
        // invisible on a wide terminal and plain on a narrow one.
        assert_eq!(super::rendered_rows(&body, 200), logical);
    }

    /// The help names a key this keyboard has.
    ///
    /// It named `⌥`, which is printed on an Apple keyboard and on no other, in
    /// the one line that says how to write a second line of a message. So the
    /// answer was on the screen and unreadable, and the person on Windows asked
    /// instead — which is the same as not having it.
    #[test]
    fn the_key_for_a_newline_is_named_the_way_this_keyboard_labels_it() {
        let named = super::App::NEWLINE_KEY;
        assert!(named.contains('⏎'), "it is a key with Enter in it: {named:?}");
        match cfg!(windows) {
            // Alt+Enter never reaches the app here: the terminal keeps it to go
            // full screen, so naming it would be naming the one key that cannot
            // work.
            true => assert!(named.starts_with("Shift+"), "the one that arrives here: {named:?}"),
            // And on unix the first one named is the one that arrives whatever
            // the terminal is set to. `⌥⏎` reaches nothing until iTerm2 is told
            // to send Option as Meta, so naming it alone was the same fault in
            // the other direction.
            false => assert!(named.starts_with("^J"), "the one needing nothing configured: {named:?}"),
        }
        assert!(cfg!(target_os = "macos") || !named.contains('⌥'), "no keyboard here has that on it");

        // And where the terminal agreed to tell the two apart, the key named is
        // the one a hand reaches for — which is the whole reason for asking it.
        assert_eq!(super::App::named_newline(true), "Shift+⏎");
        assert_eq!(super::App::named_newline(false), named, "otherwise, what arrives without asking");
    }
    use super::*;

    #[test]
    fn queued_message_stays_at_the_bottom_as_output_and_draft_grow() {
        let area = Rect::new(0, 0, 100, 29); // status line occupies row 29
        let [short_log, _, short_input, short_preview] = chat_layout(area, 0, 3, 3);
        let [long_log, _, long_input, long_preview] = chat_layout(area, 0, 10, 3);
        assert_eq!(short_preview, long_preview, "a wrapped draft must not move the queue");
        assert_eq!(short_preview.bottom(), area.bottom());
        assert_eq!(short_input.bottom(), short_preview.y);
        assert_eq!(long_input.bottom(), long_preview.y);
        assert!(long_log.height < short_log.height, "only the conversation yields space");

        let [_, approval, input, preview] = chat_layout(area, 6, 3, 3);
        assert_eq!(preview, short_preview, "approval controls must not move the queue");
        assert_eq!(approval.bottom(), input.y);
    }

    #[test]
    fn a_quiet_model_does_not_squeeze_the_retained_draft_into_a_narrow_column() {
        let home = tempfile::tempdir().unwrap();
        let rook = rook_core::Rook::from_parts(
            rook_store::Store::open(home.path().join("store")).unwrap(),
            rook_core::Config::default(),
            rook_skills::Environment::bare("windows", "x86_64", "0.1.0"),
            rook_skills::SkillIndex::default(),
            home.path().to_path_buf(),
        );
        let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
        let mut app = App::new(crate::source::Source::Local(rook.into()), runtime, true);
        let draft = "KEEP_DRAFT Поправка 🙂 final\n\nWITHDRAWN_MESSAGE";
        app.chat.input.set(draft);
        app.shared.interjections.say("NEXT_MESSAGE");
        app.chat.session = Some(42);
        app.chat.extension_ui(rook_proto::ExtensionUi {
            session: rook_store::format_session_id(42),
            through: 7,
            state: serde_json::json!({"reports":[{"source":{"event":"prompt","ordinal":0,"digest":"a".repeat(64)},"event_seq":6,"item":{"kind":"status","id":"build","text":"LIVE_REPORT"}}],"omitted_updates":0,"invalid_records":0}),
        });
        for width in [40, 80] {
            let mut terminal = ratatui::Terminal::new(ratatui::backend::TestBackend::new(width, 24)).unwrap();
            app.chat.busy = false;
            terminal.draw(|frame| app.draw_chat(frame, frame.area())).unwrap();
            let idle_rows = app.chat.input.rows();
            let idle_caret = app.chat.input.caret();
            app.chat.busy = true;
            let quiet = std::time::Instant::now() - std::time::Duration::from_secs(95);
            app.chat.since = Some(quiet);
            app.chat.heard = Some(quiet);
            app.chat.step = Some((2, 200));
            assert!(
                app.chat.silence(app.waiting_for()).len() > 30,
                "the regression must show a long model-wait status"
            );
            terminal.draw(|frame| app.draw_chat(frame, frame.area())).unwrap();
            assert_eq!(app.chat.input.rows(), idle_rows, "status changed draft wrapping at width {width}");
            assert_eq!(app.chat.input.caret(), idle_caret, "status moved the draft caret at width {width}");
            let buffer = terminal.backend().buffer();
            let rows: Vec<String> = (0..24)
                .map(|row| (0..width).map(|column| buffer[(column, row)].symbol()).collect())
                .collect();
            assert!(rows.iter().any(|row| row.contains("working…")), "{rows:?}");
            assert!(
                rows.iter().any(|row| row.contains("KEEP_DRAFT Поправка 🙂") && row.contains("final")),
                "{rows:?}"
            );
            assert!(rows.iter().any(|row| row.contains("WITHDRAWN_MESSAGE")), "{rows:?}");
            assert!(rows.iter().any(|row| row.contains("LIVE_REPORT")), "{rows:?}");
            assert!(rows.iter().any(|row| row.contains("hook prompt #1")), "{rows:?}");
            assert!(
                rows[22].contains("NEXT_MESSAGE"),
                "the queued message must stay at the bottom: {rows:?}"
            );
            assert_eq!(app.chat.input.as_str(), draft);
        }
    }

    #[test]
    fn extension_widgets_ignore_foreign_and_older_prefixes_and_clear_without_changing_the_draft() {
        let mut chat = super::Chat { session: Some(42), ..Default::default() };
        chat.input.set("UNSENT");
        let event = |session, through, text: &str| rook_proto::ExtensionUi {
            session: rook_store::format_session_id(session),
            through,
            state: serde_json::json!({"reports":[{"source":{"event":"prompt","ordinal":0,"digest":"a".repeat(64)},"event_seq":through-1,"item":{"kind":"status","id":"build","text":text}}],"omitted_updates":0,"invalid_records":0}),
        };
        chat.extension_ui(event(42, 8, "LATEST"));
        chat.extension_ui(event(42, 7, "OLDER"));
        chat.extension_ui(event(43, 9, "FOREIGN"));
        assert!(chat.extensions.describe().contains("LATEST"));
        chat.extension_ui(rook_proto::ExtensionUi {
            session: rook_store::format_session_id(42),
            through: 9,
            state: serde_json::json!({"reports":[],"omitted_updates":0,"invalid_records":0}),
        });
        assert!(chat.extensions.reports.is_empty());
        assert_eq!(chat.input.as_str(), "UNSENT");
    }

    fn asking_to_run(command: &str) -> ApprovalRequest {
        ApprovalRequest {
            id: "1".into(),
            tool: "run_command".into(),
            action: format!("run {command}"),
            preview: None,
            kind: vec!["echo".into()],
        }
    }

    /// The panel was four rows whatever it held, and the command is its first
    /// line: at eighty columns everything past the sixtieth character of a
    /// command was cut, silently, in the one place where reading the whole
    /// thing is the point.
    #[test]
    fn the_approval_panel_is_tall_enough_for_the_command_being_approved() {
        let long = format!("cargo test --workspace -- {}", "an-exact-test-name ".repeat(12));
        let width = 80;
        let inside = (width - 2) as usize;
        let needed = format!("run_command wants to run {long}").chars().count().div_ceil(inside);
        assert!(needed > 1, "the test has to need more than one line to be about wrapping: {needed}");

        let tall = approval_height(&asking_to_run(&long), width, 40);

        assert!(
            tall as usize >= needed + 3,
            "{tall} rows for {needed} lines of command, a key line and two borders"
        );
    }

    /// And never so tall that the conversation it is about is off the screen.
    #[test]
    fn the_approval_panel_leaves_the_chat_on_the_screen() {
        let sprawling = "x ".repeat(4_000);
        assert!(approval_height(&asking_to_run(&sprawling), 80, 40) <= 20, "half of forty rows");
        assert!(approval_height(&asking_to_run("ls"), 80, 6) >= 4, "and never less than it had");
    }

    /// The pane kept every word of every turn for the life of the process. What
    /// makes a bound safe here is that the session holds all of it: the
    /// Sessions tab reads back what the pane has let go of.
    #[test]
    fn the_chat_pane_keeps_a_bounded_tail_rather_than_everything() {
        let mut chat = Chat::default();
        let filler = "x".repeat(1024);
        for i in 0..4_000 {
            chat.push("tool", &format!("  · a tool call number {i}: {filler}"));
        }

        let pushed = 4_000 * (filler.len() + 32);
        assert!(pushed > MAX_SCROLLBACK, "the test has to exceed the bound to be about it: {pushed}");
        let held: usize = chat.log.iter().map(|(_, body)| body.len()).sum();
        assert!(held <= MAX_SCROLLBACK, "{held} bytes held against a bound of {MAX_SCROLLBACK}");
        assert!(
            chat.log.last().unwrap().1.contains("number 3999"),
            "and it is the tail that is kept, not the head"
        );
    }

    #[test]
    fn live_tool_links_pair_identical_calls_and_keep_their_original_session() {
        let mut chat = Chat { session: Some(41), ..Default::default() };
        chat.tool_started("read_file", "read same.txt");
        chat.tool_started("read_file", "read same.txt");
        chat.tool_done("read_file", false, Some(7));
        chat.tool_done("read_file", true, Some(9));
        assert_eq!(chat.tool_results.get(&0), Some(&(41, 7)));
        assert_eq!(chat.tool_results.get(&1), Some(&(41, 9)));
        chat.select_tool(false);
        assert_eq!(chat.selected_tool(), Some((0, 41, 7)));
        chat.session = Some(42);
        chat.tool_done("read_file", false, Some(2)); // Joining after the start.
        assert_eq!(chat.selected_tool(), Some((0, 41, 7)), "new completion keeps the selected source");
        chat.select_tool(true);
        assert_eq!(chat.selected_tool(), Some((1, 41, 9)));
        chat.select_tool(true);
        assert_eq!(chat.selected_tool(), Some((2, 42, 2)));
        chat.tool_done("read_file", true, None); // Old daemon completion.
        assert_eq!(chat.tool_results.len(), 3, "an old frame must not invent a link");
        chat.clear_log();
        assert!(chat.selected_tool().is_none() && chat.tool_results.is_empty());
    }

    #[test]
    fn live_tool_links_leave_with_evicted_scrollback_and_keep_the_selected_row() {
        let mut chat = Chat { session: Some(41), ..Default::default() };
        let filler = "x".repeat(1024);
        for seq in 0..4000 {
            chat.tool_started("read_file", &format!("read {seq} {filler}"));
            chat.tool_done("read_file", false, Some(seq));
        }
        assert!(4000 * filler.len() > MAX_SCROLLBACK, "the byte cap is reached");
        assert!(chat.tool_results.len() < 4000);
        assert_eq!(chat.tool_results.len(), chat.log.len());
        for (line, (_, seq)) in &chat.tool_results {
            assert!(chat.log[*line].1.contains(&format!("saved result #{seq}")));
        }
        chat.select_tool(false);
        let source = chat.selected_tool().unwrap();
        chat.push("text", &filler.repeat(2));
        let kept = chat.selected_tool().unwrap();
        assert_eq!((kept.1, kept.2), (source.1, source.2));
        assert!(kept.0 < source.0, "selection shifts with the removed prefix");
        chat.push("text", &filler.repeat(MAX_SCROLLBACK / filler.len() + 1));
        assert!(
            chat.tool_results.is_empty() && chat.selected_tool().is_none(),
            "a large streamed replacement evicts every link"
        );
    }

    #[test]
    fn live_tool_navigation_opens_the_selected_result_without_changing_a_busy_draft() {
        let home = tempfile::tempdir().unwrap();
        let rook = rook_core::Rook::from_parts(
            rook_store::Store::open(home.path().join("store")).unwrap(),
            rook_core::Config::default(),
            rook_skills::Environment::bare("windows", "x86_64", "0.1.0"),
            rook_skills::SkillIndex::default(),
            home.path().into(),
        );
        let session = rook.start_session("tool links").unwrap();
        let first =
            rook.log(session, rook_store::EventKind::ToolResult, "read_file", "FIRST_SAVED_RESULT").unwrap();
        let second =
            rook.log(session, rook_store::EventKind::ToolResult, "read_file", "SECOND_SAVED_RESULT").unwrap();
        let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
        let mut app = super::App::new(crate::source::Source::Local(rook.into()), runtime, true);
        app.chat.session = Some(session);
        app.chat.busy = true;
        app.chat.input.set("keep this draft");
        app.to_loop
            .send(super::TurnEvent::Tool { name: "read_file".into(), said: "read first.txt".into() })
            .unwrap();
        app.to_loop.send(super::TurnEvent::ToolDone("read_file".into(), false, Some(first))).unwrap();
        app.drain_turn_events();
        app.heard_from_daemon(rook_proto::ChatEvent::Tool {
            name: "read_file".into(),
            doing: "read second.txt".into(),
        });
        app.heard_from_daemon(rook_proto::ChatEvent::ToolDone {
            name: "read_file".into(),
            failed: false,
            result_seq: Some(second),
        });
        app.chat.push("text", &"newer output ".repeat(500));
        app.on_key(crossterm::event::KeyEvent::new(
            crossterm::event::KeyCode::F(5),
            crossterm::event::KeyModifiers::NONE,
        ));
        let mut terminal = ratatui::Terminal::new(ratatui::backend::TestBackend::new(120, 30)).unwrap();
        terminal.draw(|frame| app.draw_chat(frame, frame.area())).unwrap();
        let text = (0..30)
            .map(|row| {
                (0..120).map(|col| terminal.backend().buffer()[(col, row)].symbol()).collect::<String>()
            })
            .collect::<Vec<_>>()
            .join("\n");
        assert!(text.contains("read first.txt") && text.contains(&format!("F7 result #{first}")), "{text}");
        assert!(app.chat.scroll > 0, "navigation reveals an older result above streaming output");
        app.on_key(crossterm::event::KeyEvent::new(
            crossterm::event::KeyCode::F(7),
            crossterm::event::KeyModifiers::NONE,
        ));
        assert!(app.overlay == Some(super::Overlay::History));
        assert_eq!(app.chat.input.as_str(), "keep this draft");
        assert!(app.chat.busy);
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
        loop {
            app.history.poll();
            terminal.draw(|frame| app.history.draw(frame, frame.area())).unwrap();
            let text = (0..30)
                .map(|row| {
                    (0..120).map(|col| terminal.backend().buffer()[(col, row)].symbol()).collect::<String>()
                })
                .collect::<Vec<_>>()
                .join("\n");
            if text.contains("FIRST_SAVED_RESULT") {
                break;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "bounded reader never returned the selected source: {text}"
            );
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        app.overlay = None;
        let mut settings = rook_core::keybindings::Settings::default();
        settings.keys.insert("prompt.tool_result".into(), vec!["ctrl+t".into()]);
        app.bindings = settings.bindings().unwrap();
        app.on_key(crossterm::event::KeyEvent::new(
            crossterm::event::KeyCode::F(7),
            crossterm::event::KeyModifiers::NONE,
        ));
        assert!(app.overlay.is_none(), "the replaced default must stop opening results");
        app.on_key(crossterm::event::KeyEvent::new(
            crossterm::event::KeyCode::Char('t'),
            crossterm::event::KeyModifiers::CONTROL,
        ));
        assert!(app.overlay == Some(super::Overlay::History));
        assert_eq!(app.chat.input.as_str(), "keep this draft");
        app.heard_from_daemon(rook_proto::ChatEvent::Snapshot {
            session: rook_store::format_session_id(session),
            running: true,
            truncated: true,
            approvals: Vec::new(),
            questions: Vec::new(),
        });
        assert!(app.chat.tool_results.is_empty() && app.chat.selected_tool().is_none());
        app.recall_conversation(session, Some(second + 1));
        assert_eq!(app.chat.selected_tool().map(|(_, id, seq)| (id, seq)), Some((session, second)));
        assert!(
            app.chat.log.iter().any(|(_, text)| text.contains("saved status/duration unavailable")),
            "old saved events gain links without fabricated verdicts"
        );
        assert_eq!(app.chat.input.as_str(), "keep this draft");
    }

    #[test]
    fn streamed_text_still_joins_into_one_block() {
        let mut chat = Chat::default();
        chat.push("text", "the sky ");
        chat.push("text", "is blue");

        assert_eq!(chat.log.len(), 1, "a reply arrives in fragments and reads as one: {:?}", chat.log);
        assert_eq!(chat.log[0].1, "the sky is blue");
    }

    #[test]
    fn draft_undo_restores_unicode_deletions_pastes_and_editor_replacements() {
        let mut draft = Typing::default();
        for c in "Привет".chars() {
            draft.insert(c);
        }
        draft.undo();
        assert_eq!(draft.as_str(), "", "continuous word input is one edit");
        draft.redo();
        assert_eq!(draft.as_str(), "Привет");
        draft.left();
        let cursor = draft.at;
        draft.backspace();
        assert_eq!(draft.as_str(), "Привт");
        draft.undo();
        assert_eq!((draft.as_str(), draft.at), ("Привет", cursor));
        draft.end();
        draft.paste("\r\nмир 🌍");
        assert_eq!(draft.as_str(), "Привет\nмир 🌍");
        draft.undo();
        assert_eq!(draft.as_str(), "Привет", "the entire paste is one edit");
        draft.redo();
        draft.set("from external editor");
        draft.undo();
        assert_eq!(draft.as_str(), "Привет\nмир 🌍");
        draft.clear();
        draft.undo();
        assert_eq!(draft.as_str(), "Привет\nмир 🌍", "clearing the draft is reversible");
        let sent = draft.take();
        draft.undo();
        assert!(draft.is_empty(), "undo cannot resurrect a submitted prompt");
        assert!(!sent.is_empty());
    }

    #[test]
    fn draft_completion_is_atomic_and_new_input_discards_redo() {
        let mut draft = Typing::default();
        draft.paste("read @sr");
        draft.mention("src/main.rs");
        assert_eq!(draft.as_str(), "read @src/main.rs ");
        draft.undo();
        assert_eq!(draft.as_str(), "read @sr");
        draft.insert('c');
        draft.redo();
        assert_eq!(draft.as_str(), "read @src");
        draft.kill_word();
        draft.undo();
        assert_eq!(draft.as_str(), "read @src");
    }

    /// Reasoning streams the same way an answer does, and unmerged it rendered
    /// one word per line with a blank line between: a model thinking out loud
    /// filled the pane with `I` / `'ll` / `just` / `do` and nothing readable.
    #[test]
    fn streamed_reasoning_joins_the_same_way_an_answer_does() {
        let mut chat = Chat::default();
        for word in ["I", "'ll", " just", " do", " the", " table", " dump"] {
            chat.push("think", word);
        }

        assert_eq!(chat.log.len(), 1, "one block, not seven: {:?}", chat.log);
        assert_eq!(chat.log[0].1, "I'll just do the table dump");
    }

    /// Merging is per stream and not across them: an answer that follows a
    /// thought is a different block, and so is every tool line between.
    #[test]
    fn a_thought_and_the_answer_after_it_stay_apart() {
        let mut chat = Chat::default();
        chat.push("think", "reading it");
        chat.push("tool", "  · read_file");
        chat.push("text", "8443");

        let kinds: Vec<&str> = chat.log.iter().map(|(kind, _)| *kind).collect();
        assert_eq!(kinds, ["think", "tool", "text"]);
    }

    fn drawn(lines: &[Line<'static>]) -> Vec<String> {
        lines.iter().map(|line| line.spans.iter().map(|s| s.content.as_ref()).collect::<String>()).collect()
    }

    /// An answer arrived as its Markdown source: `## Heading`, fences, and
    /// backticks around every identifier. The browser has drawn the little of
    /// it a model uses since the beginning; the terminal showed the source.
    #[test]
    fn an_answer_is_drawn_rather_than_shown_as_its_source() {
        let body = "## Where it goes\n\nThe dir comes from `tempfile`, **not** the config.\n\n                    ```rust\nlet f = NamedTemporaryFile::new();\n```\n";
        let base = Style::default();

        let lines = answer(body, base);
        let text = drawn(&lines);

        assert_eq!(text[0], "Where it goes", "the marker is the styling, not the text");
        assert_eq!(text[2], "The dir comes from tempfile, not the config.", "and so are the ticks");
        assert!(text.iter().any(|l| l.contains("let f = NamedTemporaryFile::new();")), "{text:?}");
        assert!(lines[0].spans[0].style.add_modifier.contains(Modifier::BOLD), "a heading is bold");
    }

    /// A fence keeps its edge: dropping the ``` as the browser does leaves a
    /// block of code with nothing marking it in a pane that is all text.
    #[test]
    fn a_fence_keeps_the_line_that_opened_it() {
        let lines = drawn(&answer("before\n```sh\nls\n```\nafter", Style::default()));
        assert_eq!(lines, ["before", "```sh", "ls", "```", "after"]);
    }

    /// A `*` on its own is a bullet or a multiplication sign, and an unclosed
    /// tick is a model still typing. Neither is emphasis, and neither may eat
    /// the rest of the line.
    #[test]
    fn half_written_markup_is_left_as_the_text_it_is() {
        for text in ["2 * 3 * 4", "a `half written", "**unclosed bold", "- a bullet"] {
            assert_eq!(drawn(&answer(text, Style::default()))[0], text, "{text:?}");
        }
    }

    /// The input was a `String` with `push` and `pop`: the cursor never left
    /// the end, so fixing a typo in the middle of a long prompt cost every
    /// character after it.
    #[test]
    fn the_message_being_typed_has_a_cursor_in_it() {
        let mut line = Typing::default();
        for c in "cargo tets".chars() {
            line.insert(c);
        }
        line.backspace();
        line.backspace();
        line.insert('s');
        line.insert('t');
        assert_eq!(line.as_str(), "cargo test");
        assert_eq!(line.column(), 10);

        line.home();
        line.delete();
        assert_eq!(line.as_str(), "argo test", "delete takes the character ahead of the cursor");

        line.end();
        line.kill_word();
        assert_eq!(line.as_str(), "argo ", "ctrl-w takes the word behind it");
        assert_eq!(line.column(), 5);
        line.kill_word();
        assert_eq!(line.as_str(), "", "and the spaces before that word with it");
    }

    /// Characters, not bytes: the cursor is drawn at a column, and a prompt in
    /// any language somebody types put it in the wrong place.
    #[test]
    fn the_cursor_is_counted_in_characters() {
        let mut line = Typing::default();
        for c in "привет".chars() {
            line.insert(c);
        }
        assert_eq!(line.column(), 6);
        line.left();
        line.backspace();
        assert_eq!(line.as_str(), "привт", "two-byte characters step one at a time");
    }

    /// Reasoning was the same grey as the footer and the hints. A turn that
    /// thinks out loud fills the pane with it, and a page of chrome-coloured
    /// text is hard to read on a dark terminal — which is how it was reported.
    #[test]
    fn reasoning_is_brighter_than_the_chrome_around_it() {
        let (Color::Rgb(r, g, b), Color::Rgb(dr, dg, db)) = (THINKING, Color::Rgb(80, 80, 80)) else {
            unreachable!("both are literals")
        };
        let brightness = |r: u8, g: u8, b: u8| r as u32 + g as u32 + b as u32;
        assert!(
            brightness(r, g, b) > brightness(dr, dg, db),
            "reasoning is read, not glanced at: {r},{g},{b}"
        );
        // And not so bright it competes with the answer, which is what the
        // turn is actually telling you.
        assert!(brightness(r, g, b) < brightness(255, 255, 255), "still quieter than white");
    }

    /// A turn that thinks for two minutes showed a fixed `working…` and a
    /// stream that moved only when the model spoke. It was reported as a hang,
    /// which it was not.
    #[test]
    fn how_long_it_has_been_working_is_said_in_the_units_someone_waiting_reads() {
        assert_eq!(crate::fmt::elapsed(std::time::Duration::from_secs(9)), "9s");
        assert_eq!(crate::fmt::elapsed(std::time::Duration::from_secs(59)), "59s");
        assert_eq!(crate::fmt::elapsed(std::time::Duration::from_secs(60)), "1m00s");
        assert_eq!(crate::fmt::elapsed(std::time::Duration::from_secs(250)), "4m10s");
    }

    /// A call was written when it started and written again when it finished,
    /// so a turn of a dozen calls filled the pane twice over — while the
    /// comment on `running` said the line gained its mark.
    #[test]
    fn a_call_is_one_line_that_gains_its_mark() {
        let mut chat = Chat::default();
        chat.tool_started("read_file", "read src/main.rs");
        assert_eq!(chat.log.len(), 1, "{:?}", chat.log);
        assert_eq!(chat.running(), Some("read src/main.rs"), "and it is what the turn is doing");

        chat.tool_done("read_file", false, None);
        assert_eq!(chat.log.len(), 1, "still one line: {:?}", chat.log);
        assert!(chat.log[0].1.ends_with('✓'), "{:?}", chat.log);
        assert_eq!(chat.running(), None, "and nothing is running");
    }

    /// Somebody read `1595.2k in` beside `2.4 MiB on disk` and asked whether
    /// their context had passed a million tokens. It had not: that is what
    /// thirty-nine steps had spent between them, and the context was at 29% of
    /// the window. The line answered a question nobody was asking and left the
    /// one they were.
    #[test]
    fn the_footer_says_how_full_the_window_is_before_what_the_turn_has_spent() {
        let said = spent(Some((1_595_200, 24_400, 1_387_800)), 41_000, 175_000);
        assert!(said.starts_with("ctx 41.0k/175.0k · "), "the window's share comes first: {said}");
        assert!(said.contains("1595.2k in"), "and what the turn has spent is still there: {said}");
        assert!(said.contains("(87% cached)"), "as a share, not a second large number: {said}");

        // A window nobody configured is the provider's to report, and a share
        // of a guess is worse than none.
        let unknown = spent(Some((900, 20, 0)), 800, 0);
        assert_eq!(unknown, "900 in / 20 out", "no share, and no claim about the cache either");

        // Before the first reply there is nothing to report at all.
        assert_eq!(spent(None, 0, 175_000), "");
        assert_eq!(spent(None, 41_000, 175_000), "ctx 41.0k/175.0k");
    }

    /// Up walked straight into the history and set the box to the last prompt,
    /// so a half-written message of several rows was gone at the first press of
    /// a key that, in every editor, moves within it.
    #[test]
    fn up_walks_the_rows_before_it_walks_the_history() {
        let mut typing = Typing::default();
        typing.paste("first\nsecond\nthird");

        assert!(typing.up(), "from the last row there is one above");
        assert_eq!(typing.caret(), (1, 5), "and the column is kept where the row is long enough");
        assert!(typing.up());
        assert_eq!(typing.caret(), (0, 5));
        assert!(!typing.up(), "at the top the box has nothing more to offer");

        assert!(typing.down());
        assert_eq!(typing.caret(), (1, 5));
        typing.end();
        assert!(!typing.down(), "and at the end of the last row, nothing below");

        // A short row takes the cursor to where it ends rather than past it.
        let mut ragged = Typing::default();
        ragged.paste("a very long first row\nshort");
        ragged.end();
        assert!(ragged.up());
        assert_eq!(ragged.caret(), (0, 5), "five characters along, which is where `short` reached");

        // One row is where it always was: nothing above, so the key is history.
        let mut one = Typing::default();
        one.set("just this");
        assert!(!one.up());
        assert!(!one.down());
    }

    /// A pasted paragraph was sent one line at a time: the terminal delivers a
    /// pasted newline as the Enter key, so the first line went as a prompt and
    /// the rest chased it as prompts of their own. Bracketed paste is what tells
    /// a paste from typing; this is the half that keeps the newlines.
    #[test]
    fn a_pasted_paragraph_is_one_message_and_not_one_per_line() {
        let mut typing = Typing::default();
        for c in "look at ".chars() {
            typing.insert(c);
        }
        typing.paste("first line\r\nsecond line\rthird line\n");

        assert_eq!(
            typing.as_str(),
            "look at first line\nsecond line\nthird line\n",
            "every ending is a newline: a bare `\\r` left in would draw over the line before it"
        );
        assert_eq!(typing.rows(), 4, "and the box grows to hold them");
        assert_eq!(typing.caret(), (3, 0), "with the cursor after the last one");

        // Typing goes on where the paste left off, on the row it left off on.
        for c in "and that".chars() {
            typing.insert(c);
        }
        assert_eq!(typing.caret(), (3, 8));
        assert!(typing.as_str().ends_with("third line\nand that"));
    }

    /// The cursor is a row and a column now, and both are counted in characters
    /// — a byte offset put it in the middle of a letter in anybody's language
    /// but English.
    #[test]
    fn the_caret_is_counted_in_characters_on_the_row_it_is_on() {
        let mut typing = Typing::default();
        typing.paste("посмотри\nна файл");
        assert_eq!(typing.caret(), (1, 7), "seven characters, not thirteen bytes");
        typing.home();
        assert_eq!(typing.caret(), (0, 0));
    }

    #[test]
    fn long_quoted_drafts_keep_the_tail_and_unicode_caret_inside_the_viewport() {
        let mut typing = Typing::default();
        let text = format!("draft\n{}界🙂END", "x".repeat(70000));
        typing.paste(&text);
        assert!(typing.caret().1 > u16::MAX as usize);
        let (lines, cursor) = typing.view("› ", 20, 2);
        assert!(typing.rows() > 4000, "the draft exceeds the viewport many times");
        assert_eq!(cursor.0, 1);
        assert!(cursor.1 < 20);
        assert_eq!(lines.len(), 2);
        assert!(lines.iter().all(|line| line.width() <= 20));
        let tail: String = lines.iter().map(|line| line.to_string()[2..].to_string()).collect();
        assert!(tail.ends_with("界🙂END"));
        assert_eq!(typing.as_str(), text);
        typing.home();
        let (lines, cursor) = typing.view("› ", 20, 2);
        assert_eq!(cursor, (0, 2));
        assert!(lines[0].to_string().contains("draft"));
        typing.set("界🙂e\u{301}");
        let (lines, cursor) = typing.view("", 4, 3);
        assert_eq!(cursor, (1, 3));
        assert_eq!(lines.iter().map(ToString::to_string).collect::<String>(), "界🙂e\u{301}");
    }

    #[test]
    fn a_long_single_line_wraps_and_arrows_edit_its_visual_rows_before_history() {
        let text = "abcdefghijklmnopqrstuvwxyz";
        let mut typing = Typing::default();
        typing.paste(text);
        let (lines, cursor) = typing.view("› ", 12, 10);
        assert_eq!(typing.rows(), 3);
        assert_eq!(drawn(&lines), ["› abcdefghi", "  jklmnopqr", "  stuvwxyz"]);
        assert_eq!(cursor, (2, 10));
        assert!(typing.up());
        assert_eq!(typing.at, 17);
        assert!(typing.up());
        assert_eq!(typing.at, 8);
        assert!(!typing.up());
        assert!(typing.down());
        assert_eq!(typing.at, 17);
        typing.insert('!');
        assert_eq!(typing.as_str(), "abcdefghijklmnopq!rstuvwxyz");
        typing.undo();
        assert_eq!(typing.as_str(), text);
        typing.end();
        let (lines, cursor) = typing.view("› ", 40, 10);
        assert_eq!(lines.len(), 1, "resizing recomputes wraps");
        assert_eq!(cursor, (0, 28));
        assert!(!typing.up(), "history is reachable again with just one visual row");
        assert_eq!(typing.take(), text, "soft wraps never enter the submitted prompt");
    }

    #[test]
    fn pasted_unicode_graphemes_survive_wrapping_and_tiny_viewports() {
        let text = "я界🙂e\u{301}👩‍💻".repeat(12);
        let mut typing = Typing::default();
        typing.paste(&text);
        let (lines, cursor) = typing.view("› ", 14, 50);
        assert!(lines.len() > 5, "the paste must wrap several times");
        assert!(lines.iter().all(|line| line.width() < 14));
        assert_eq!(cursor.0 as usize, lines.len() - 1);
        let displayed: String =
            lines.iter().flat_map(|line| line.spans.iter().skip(1)).map(|s| s.content.as_ref()).collect();
        assert_eq!(displayed, text, "wide and combining graphemes must not disappear at the edge");
        for width in 0..5 {
            for height in 0..3 {
                let (lines, (row, col)) = typing.view("working… long status", width, height);
                assert!(lines.len() <= height as usize);
                assert!(lines.iter().all(|line| line.width() <= width as usize));
                if width > 0 && height > 0 {
                    assert!(row < height && col < width);
                }
                assert_eq!(typing.as_str(), text);
            }
        }
        typing.set("a\tb\n");
        let (lines, cursor) = typing.view("", 20, 4);
        assert_eq!(drawn(&lines), ["a    b", ""]);
        assert_eq!(cursor, (1, 0));
        assert_eq!(typing.take(), "a\tb\n");
        // External editor replacements and queue edits bypass paste normalization.
        typing.set("one\r\ntwo\r\n");
        let (lines, cursor) = typing.view("", 20, 4);
        assert_eq!(drawn(&lines), ["one", "two", ""]);
        assert_eq!(cursor, (2, 0));
        assert_eq!(typing.take(), "one\r\ntwo\r\n");
    }

    /// Naming a file meant knowing its path and typing it, so the short way to
    /// ask about one was to leave the window and come back with a paste.
    #[test]
    fn a_file_is_named_at_the_cursor_and_the_sentence_goes_on() {
        let mut typing = Typing::default();
        for c in "why does ".chars() {
            typing.insert(c);
        }
        assert_eq!(typing.mentioning(), None, "an ordinary sentence names no file");

        for c in "@serv".chars() {
            typing.insert(c);
        }
        assert_eq!(typing.mentioning(), Some("serv"), "what follows the mark is the fragment");

        typing.mention("src/service.rs");
        assert_eq!(typing.as_str(), "why does @src/service.rs ", "the path lands where the mark was");
        assert_eq!(typing.mentioning(), None, "and the mention is over, so the pane closes");

        // In the middle of a line the space is already there, and a second one
        // is a gap nobody typed.
        let mut middle = Typing::default();
        for c in "read @a and then some".chars() {
            middle.insert(c);
        }
        for _ in 0.."read @a and then some".len() - "read @a".len() {
            middle.left();
        }
        middle.mention("alpha.rs");
        assert_eq!(middle.as_str(), "read @alpha.rs and then some");

        // Typing goes on after it, in the middle of the line.
        for c in "fail?".chars() {
            typing.insert(c);
        }
        assert_eq!(typing.as_str(), "why does @src/service.rs fail?");
    }

    /// An address is not a mention, and neither is a mention somebody has gone
    /// back past: the pane offers what the cursor is in.
    #[test]
    fn a_mark_with_a_word_against_it_is_not_a_file() {
        let mut typing = Typing::default();
        for c in "mail vart@example.com".chars() {
            typing.insert(c);
        }
        assert_eq!(typing.mentioning(), None, "an address is one word with a mark inside it");

        let mut earlier = Typing::default();
        for c in "read @a.rs and @b.rs".chars() {
            earlier.insert(c);
        }
        assert_eq!(earlier.mentioning(), Some("b.rs"), "the one the cursor is in");
        // Back to just after the first `a.rs`, which `"read @a.rs"` is the
        // length of.
        for _ in 0..("read @a.rs and @b.rs".len() - "read @a.rs".len()) {
            earlier.left();
        }
        assert_eq!(earlier.mentioning(), Some("a.rs"), "and it follows the cursor back");
    }

    /// Several files share a prefix; completing to it is how a directory of
    /// near-identical names narrows without the list being read.
    #[test]
    fn several_files_complete_as_far_as_they_agree() {
        let mut typing = Typing::default();
        for c in "read @ser".chars() {
            typing.insert(c);
        }
        typing.narrow("service");
        assert_eq!(typing.as_str(), "read @service", "grown, not finished");
        assert_eq!(typing.mentioning(), Some("service"), "so more can be typed");
    }

    /// Two reads in one turn produce two `read_file` results that are told
    /// apart by the order they were logged in and by nothing else — the same
    /// rule the conversation marks its lines by. Paired the wrong way, the
    /// pane says a call returned somebody else's bytes, which is worse than
    /// saying nothing.
    #[test]
    fn a_result_is_paired_with_the_call_it_answers_and_not_the_first_of_its_name() {
        let calls = paired(logged(&[
            ("tool-call", "read_file", r#"{"path":"a.rs"}"#),
            ("tool-call", "read_file", r#"{"path":"b.rs"}"#),
            ("tool-call", "run_command", r#"{"command":"cargo test"}"#),
            ("tool-result", "read_file", "contents of a"),
            ("tool-result", "run_command", "ok"),
            ("tool-result", "read_file", "contents of b"),
        ]));

        // Newest first, which is what the question is almost always about.
        let answered: Vec<(&str, &str)> =
            calls.iter().map(|c| (c.given.as_str(), c.came_back.as_deref().unwrap_or("nothing"))).collect();
        assert_eq!(
            answered,
            vec![
                (r#"{"command":"cargo test"}"#, "ok"),
                (r#"{"path":"b.rs"}"#, "contents of b"),
                (r#"{"path":"a.rs"}"#, "contents of a"),
            ],
            "each call keeps its own answer"
        );
    }

    /// A turn stopped in the middle of a call leaves it with no result. Saying
    /// so beats an empty half that reads as a call that returned nothing.
    #[test]
    fn a_call_the_turn_ended_inside_says_that_nothing_came_back() {
        let calls = paired(logged(&[("tool-call", "run_command", r#"{"command":"sleep 90"}"#)]));
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].came_back, None, "and it is not invented");
    }

    #[test]
    fn paired_calls_keep_their_results_measurements_and_leave_older_status_unknown() {
        let mut entries = logged(&[
            ("tool-call", "run_command", "first"),
            ("tool-call", "run_command", "second"),
            ("tool-result", "run_command", "passed"),
            ("tool-result", "run_command", "error"),
        ]);
        let measurement =
            rook_core::transcript::ToolMeasurement { failed: true, duration_ms: 42, timing_seq: 4 };
        entries[2].tool_measurement = Some(measurement);
        entries[2].change_note = Some(1);
        entries[2].image_note = Some(0);
        let details = rook_core::transcript::ToolDetails {
            note_seq: 0,
            result: rook_core::transcript::ToolResultDetails::Command {
                exit_code: Some(7),
                timed_out: false,
                running: false,
                environment: None,
            },
        };
        entries[2].tool_details = Some(details.clone());
        let calls = paired(entries);
        assert_eq!(calls[1].given, "first");
        assert_eq!(calls[1].measurement, Some(measurement));
        assert_eq!(calls[1].change_note, Some(1));
        assert_eq!(calls[1].image_note, Some(0));
        assert_eq!(calls[1].details, Some(details));
        assert_eq!(calls[0].given, "second");
        assert_eq!(calls[0].measurement, None, "failure is not inferred from prose");
        let home = tempfile::tempdir().unwrap();
        let rook = rook_core::Rook::from_parts(
            rook_store::Store::open(home.path().join("store")).unwrap(),
            rook_core::Config::default(),
            rook_skills::Environment::bare("linux", "x86_64", "0.1.0"),
            rook_skills::SkillIndex::default(),
            home.path().to_path_buf(),
        );
        let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
        let mut app = super::App::new(crate::source::Source::Local(rook.into()), runtime, true);
        app.calls = calls;
        app.call_state.select(Some(1));
        let mut terminal = ratatui::Terminal::new(ratatui::backend::TestBackend::new(120, 30)).unwrap();
        terminal.draw(|frame| app.draw_calls(frame, frame.area())).unwrap();
        let buffer = terminal.backend().buffer();
        let text = (0..30)
            .map(|row| (0..120).map(|column| buffer[(column, row)].symbol()).collect::<String>())
            .collect::<Vec<_>>()
            .join("\n");
        assert!(text.contains("saved failure") && text.contains("dispatch 42 ms"), "{text}");
        assert!(text.contains("current files/tests not verified"), "{text}");
        assert!(text.contains("saved change preview #1"), "{text}");
        assert!(text.contains("saved image source #0"), "{text}");
        assert!(text.contains("command exit 7") && text.contains("details #0"), "{text}");
        app.overlay = Some(super::Overlay::Calls);
        app.on_key(crossterm::event::KeyEvent::new(
            crossterm::event::KeyCode::Char('c'),
            crossterm::event::KeyModifiers::NONE,
        ));
        assert!(app.overlay == Some(super::Overlay::History));
    }

    /// Entries as the log hands them over, with the fields the pairing reads.
    fn logged(events: &[(&str, &str, &str)]) -> Vec<TranscriptEntry> {
        events
            .iter()
            .enumerate()
            .map(|(seq, (kind, label, body))| TranscriptEntry {
                internal: *kind == "note" && !rook_core::agent::note_is_for_a_person(label),
                seq: seq as u64,
                ts: 0,
                kind: (*kind).to_string(),
                label: (*label).to_string(),
                object: String::new(),
                bytes: body.len() as u64,
                stored_bytes: body.len() as u64,
                tokens_in: 0,
                tokens_out: 0,
                truncated: false,
                body: (*body).to_string(),
                doing: String::new(),
                tool_measurement: None,
                change_note: None,
                tool_details: None,
                image_note: None,
            })
            .collect()
    }

    /// `^c` on a turn that was waiting for an answer left the question on
    /// screen. An approval takes the whole keyboard until it is answered, so
    /// the window read as frozen; a question captures Enter, so nothing could
    /// be sent. Both belong to the turn that asked and end with it.
    #[test]
    fn a_turn_that_ends_takes_what_it_was_waiting_for_with_it() {
        let mut chat = Chat {
            busy: true,
            pending: Some(rook_tools::policy::ApprovalRequest {
                id: "1".into(),
                tool: "run_command".into(),
                action: "rm -rf build".into(),
                preview: None,
                kind: Vec::new(),
            }),
            ..Chat::default()
        };

        chat.ended();
        assert!(!chat.busy, "the window stops waiting");
        assert!(chat.pending.is_none(), "and the approval goes with the turn that asked");
        assert!(
            chat.log.iter().any(|(_, body)| body.contains("what it was waiting for is gone")),
            "and it is said, because a question that vanishes is its own confusion: {:?}",
            chat.log
        );

        // A turn nobody was asked about says nothing extra: a note on every
        // ending is a note nobody reads.
        let mut quiet = Chat { busy: true, ..Chat::default() };
        quiet.ended();
        assert!(quiet.log.is_empty(), "{:?}", quiet.log);
    }

    /// A feature reachable from one front end and not another is a defect here,
    /// and this one was invisible: the window holding the store showed the
    /// work, the window over the socket showed the tool's name.
    #[test]
    fn a_window_over_the_socket_reads_a_call_the_same_as_one_holding_the_store() {
        // The same call, both ways in: the daemon sends the phrase, and the
        // window that holds the store works it out itself.
        let here = std::path::Path::new("/nowhere");
        let arguments = serde_json::json!({ "path": "src/main.rs" });
        let held = tool_line("read_file", Some(&arguments), here);
        let over = from_daemon("read_file", &rook_core::calls::doing("read_file", Some(&arguments), here));
        assert_eq!(held, over, "one turn, one reading");
        assert_eq!(held, "read src/main.rs");

        // A daemon older than the field: the name, which is what it sent
        // before, rather than an empty line where a call was.
        assert_eq!(from_daemon("read_file", ""), "read_file", "and never nothing at all");
    }

    /// Several calls are announced before any of them runs, and they finish in
    /// that order. The finish carries only the tool's name, so what pairs it
    /// with its line is the order it was announced in.
    #[test]
    fn calls_announced_together_mark_the_lines_they_belong_to() {
        let mut chat = Chat::default();
        chat.tool_started("read_file", "read a.rs");
        chat.tool_started("read_file", "read b.rs");
        chat.tool_started("run_command", "run cargo test");

        chat.tool_done("read_file", false, None);
        chat.tool_done("read_file", true, None);
        chat.tool_done("run_command", false, None);

        let marks: Vec<&str> = chat.log.iter().map(|(_, body)| body.as_str()).collect();
        assert_eq!(
            marks,
            vec!["  · read a.rs ✓", "  · read b.rs ✗", "  · run cargo test ✓"],
            "each line gets its own call's answer"
        );
    }

    /// A transcript of `read_file`, `read_file`, `edit_file` says which tools
    /// ran and nothing about the work.
    #[test]
    fn a_call_says_what_it_is_doing_and_not_only_its_name() {
        // Paths already relative to it, which is the ordinary case; the
        // trimming of an absolute one is core's, and tested there.
        let here = std::path::Path::new("/nowhere");
        let path = serde_json::json!({ "path": "src/main.rs" });
        assert_eq!(tool_line("read_file", Some(&path), here), "read src/main.rs");
        assert_eq!(tool_line("edit_file", Some(&path), here), "edit src/main.rs");
        let command = serde_json::json!({ "command": "cargo test -p rook-core" });
        assert_eq!(tool_line("run_command", Some(&command), here), "run cargo test -p rook-core");
        // A refactor names files rather than a path, and the first of them is
        // what identifies the call.
        let files = serde_json::json!({ "files": [{ "path": "a.rs" }, { "path": "b.rs" }] });
        assert_eq!(tool_line("edit_file", Some(&files), here), "edit a.rs");
        // A tool nothing here knows about keeps its own name, which is what
        // every tool had before.
        assert_eq!(tool_line("some_mcp_tool", Some(&path), here), "some_mcp_tool");
        assert_eq!(tool_line("read_file", None, here), "read_file");
        // And a line stays a line: a command that fills the pane pushes the
        // answer off it.
        let long = serde_json::json!({ "command": "x".repeat(200) });
        assert!(tool_line("run_command", Some(&long), here).chars().count() <= 72);
    }

    /// A marker that stops after the first row marks a row, and what is being
    /// marked is a message.
    #[test]
    fn a_wrapped_message_is_broken_on_words_and_counts_characters() {
        let lines = wrapped("одно два три четыре пять", 12);
        assert!(lines.iter().all(|line| line.chars().count() <= 12), "{lines:?}");
        assert_eq!(lines.join(" "), "одно два три четыре пять", "and nothing is lost");

        // A word wider than the pane is cut at the pane rather than pushing
        // the rest of the line off it.
        let long = wrapped("ααααααααααααααααα", 8);
        assert!(long.iter().all(|line| line.chars().count() <= 8), "{long:?}");
        assert_eq!(long.concat(), "ααααααααααααααααα");
    }

    #[test]
    fn wrapping_keeps_spacing_paragraphs_and_multibyte_split_boundaries() {
        assert_eq!(wrapped("ab  cd\n\nя🙂界 xyz", 4), ["ab ", "cd", "", "я🙂界", "xyz"]);
        assert_eq!(wrapped("   ab  ", 4), ["ab  "]);
        assert_eq!(wrapped("аб🙂xyz", 2), ["аб", "🙂x", "yz"]);
        assert_eq!(wrapped("a\n", 8), ["a", ""]);
        assert_eq!(wrapped("", 8), [""]);
        assert_eq!(wrapped("a🙂b", 0), ["a", "🙂", "b"]);
    }

    #[test]
    fn wrapping_a_large_unicode_word_keeps_each_character_once() {
        let text = "界".repeat(65_536);
        let rows = wrapped(&text, 8);
        assert_eq!(rows.len(), 8192);
        assert!(rows.iter().all(|row| row.chars().count() == 8));
        assert_eq!(rows.concat(), text);
    }

    /// A minute of nothing on the screen is a build running, a model thinking,
    /// or a turn that has died, and all three drew the same `working…`. Two of
    /// the three can be named, which is enough to know whether to wait.
    ///
    /// And the wait is named with its end. On a local model a large context is
    /// minutes of prompt processing before the first token — thirteen of them,
    /// measured, at the size a sub-agent reaches — so the honest answer to "has
    /// it stopped?" is not only how long it has been quiet but how long it will
    /// stay before the turn gives up on the stream.
    #[test]
    fn a_quiet_turn_says_what_it_is_waiting_on_and_for_how_much_longer() {
        let a_while = std::time::Duration::from_secs(90);
        let patience = std::time::Duration::from_secs(1200);
        let mut chat = Chat::default();
        assert_eq!(
            waiting_on(a_while, chat.running(), patience, None),
            " · nothing from the model for 1m30s of 20m00s"
        );

        // A tool has a timeout of its own, so the model's would be the wrong
        // number to put beside it.
        chat.push("tool", "  · run_command");
        assert_eq!(waiting_on(a_while, chat.running(), patience, None), " · run_command running 1m30s");

        // What the call says about itself displaces the window's own count of
        // the seconds, because it answers the question the count cannot: the
        // window can time a silence and only the call knows whether anything is
        // happening inside it.
        assert_eq!(
            waiting_on(a_while, chat.running(), patience, Some("running 300s, quiet for 295s")),
            " · run_command running 300s, quiet for 295s"
        );

        // A call that has finished is not what the turn is waiting on.
        chat.push("tool", "  · run_command ✓");
        assert_eq!(
            waiting_on(a_while, chat.running(), patience, None),
            " · nothing from the model for 1m30s of 20m00s"
        );

        let mut waiting = Chat { heard: Some(std::time::Instant::now()), ..Chat::default() };
        assert_eq!(waiting.silence(patience), "", "an ordinary pause between tokens says nothing");
        waiting.heard = None;
        assert_eq!(waiting.silence(patience), "", "and neither does a turn nobody started");
    }

    /// The commands were discoverable only from `/help`, which is where you
    /// look after giving up. Typing `/se` narrows to what could follow it.
    #[test]
    fn typing_a_slash_narrows_to_the_commands_that_could_follow() {
        let all = crate::chat::commands_matching("/");
        assert!(all.len() > 10, "everything, for a bare slash: {}", all.len());

        let se: Vec<&str> = crate::chat::commands_matching("/se").iter().map(|(n, ..)| *n).collect();
        assert_eq!(se, ["session", "secrets", "search"], "everything sharing the prefix is offered");

        let past = crate::chat::commands_matching("/search rook");
        assert_eq!(past.len(), 1, "past the name it is an argument, not a prefix");
        assert_eq!(past[0].0, "search");

        assert!(crate::chat::commands_matching("/nosuch").is_empty());
    }

    fn asking(questions: Vec<Question>) -> Asking {
        Asking { id: "1".into(), questions, at: 0, chosen: Vec::new() }
    }

    fn question(text: &str, choices: &[&str], multi: bool) -> Question {
        Question { question: text.into(), choices: choices.iter().map(|c| c.to_string()).collect(), multi }
    }

    /// A ratatui buffer holds characters cell by cell, so what the screen shows
    /// has to be read back a row at a time rather than searched as text.
    fn screen(asking: &Asking, width: u16) -> Vec<String> {
        let height = asking.height(width);
        let mut terminal = ratatui::Terminal::new(ratatui::backend::TestBackend::new(width, height)).unwrap();
        terminal
            .draw(|f| {
                f.render_widget(
                    Paragraph::new(asking.panel())
                        .block(bordered(&asking.title()))
                        .wrap(Wrap { trim: false }),
                    f.area(),
                );
            })
            .unwrap();
        let buffer = terminal.backend().buffer().clone();
        (0..height)
            .map(|y| (0..width).map(|x| buffer[(x, y)].symbol()).collect::<String>().trim_end().to_string())
            .collect()
    }

    #[test]
    fn a_question_shows_its_choices_numbered_and_the_first_as_recommended() {
        let lines = screen(&asking(vec![question("Which target?", &["staging", "prod"], false)]), 50);

        assert!(lines[0].contains("question 1 of 1"), "{lines:?}");
        assert!(lines[1].contains("Which target?"), "{lines:?}");
        assert!(lines[2].contains("1. staging  (recommended)"), "{lines:?}");
        assert!(lines[3].contains("2. prod") && !lines[3].contains("recommended"), "{lines:?}");
        assert!(lines[4].contains("a number, your own answer, or /skip"), "{lines:?}");
    }

    #[test]
    fn extension_form_source_title_and_field_wrap_as_separate_readable_rows() {
        let q = question(
            "Extension hook prompt #1 · source abcdef12\nTyped extension setup\nTarget (choose listed options)",
            &["local", "remote"],
            false,
        );
        let ask = asking(vec![q]);
        let lines = screen(&ask, 40);
        let shown = lines.join("\n");
        assert!(shown.contains("Typed extension setup"));
        assert!(shown.contains("Target (choose listed options)"));
        assert!(shown.contains("1. local") && shown.contains("2. remote"));
        assert!(ask.height(40) > ask.panel().len() as u16 + 2);
    }

    #[test]
    fn the_panel_reserves_the_wrapped_hint_before_its_bottom_border() {
        let asking = asking(vec![question("Which?", &["a", "b", "c"], true)]);
        let lines = screen(&asking, 40);

        assert_eq!(lines.len(), 8, "the 38-column interior wraps the hint onto a second row");
        assert!(lines.last().unwrap().starts_with('╰'), "the last row is the border: {lines:?}");
        assert!(!lines[2].contains("recommended"), "a multi-select recommends nothing: {lines:?}");
        assert!(lines[5].contains("numbers, comma-separated"), "{lines:?}");
        assert!(
            lines[5].contains("your own") && lines[6].contains("answer, or /skip:"),
            "the wrapped hint remains readable: {lines:?}"
        );
    }

    #[test]
    fn a_free_text_question_draws_no_choice_rows() {
        let lines = screen(&asking(vec![question("Why?", &[], false)]), 40);

        assert_eq!(lines.len(), 4, "border, question, prompt, border: {lines:?}");
        assert!(lines[2].contains("your answer, or /skip:"), "{lines:?}");
    }

    #[test]
    fn a_batch_is_answered_one_question_at_a_time_and_kept_in_order() {
        let mut a = asking(vec![
            question("Which target?", &["staging", "prod"], false),
            question("Why?", &[], false),
        ]);

        assert_eq!(a.record("2").chosen, ["prod"]);
        assert!(!a.complete(), "a batch is not done until every question is");
        assert_eq!(a.record("the canary is unhealthy").chosen, ["the canary is unhealthy"]);

        assert!(a.complete());
        assert_eq!(a.chosen, vec![vec!["prod".to_string()], vec!["the canary is unhealthy".into()]]);
    }

    #[test]
    fn an_empty_line_answers_the_question_it_was_typed_at_not_the_next_one() {
        let mut a = asking(vec![question("first", &["a", "b"], false), question("second", &[], false)]);

        let answer = a.record("");
        assert_eq!(answer.question, "first");
        assert_eq!(answer.chosen, ["a"], "enter takes the recommendation");
        assert_eq!(a.record("").chosen, Vec::<String>::new(), "free text has none to take");
    }

    #[test]
    fn the_title_counts_through_the_batch() {
        let mut a = asking(vec![question("first", &[], false), question("second", &[], false)]);
        assert!(screen(&a, 40)[0].contains("question 1 of 2"));
        a.at = 1;
        let lines = screen(&a, 40);
        assert!(lines[0].contains("question 2 of 2"), "{lines:?}");
        assert!(lines[1].contains("second"), "{lines:?}");
    }

    /// A window drawing `working…` over a long silence asks the daemon whether
    /// the turn is still there, and asks once.
    ///
    /// Being told a turn has ended is one message, and the message was lost:
    /// the turn's ending went into a queue and the task that emptied the queue
    /// was aborted in the same breath, so a window that had streamed eleven
    /// minutes of work went on drawing `working…` over a finished turn while
    /// the daemon beside it answered `turns_running: 0`. The race is fixed;
    /// this is the window noticing for itself, because the shape that failure
    /// takes — patience — is the one nobody can tell from work.
    #[test]
    fn a_window_left_drawing_working_asks_the_daemon_whether_the_turn_is_still_there() {
        let patience = std::time::Duration::from_secs(90);
        let long_ago = std::time::Instant::now()
            .checked_sub(std::time::Duration::from_secs(600))
            .unwrap_or_else(std::time::Instant::now);
        let (remote, _held) = mpsc::unbounded_channel::<ClientMessage>();

        let mut chat = Chat {
            busy: true,
            heard: Some(long_ago),
            session: Some(1),
            remote: Some(remote),
            ..Chat::default()
        };
        assert!(chat.worth_asking_if_alive(patience), "ten minutes of silence is worth one question");

        chat.asked_if_alive = true;
        assert!(!chat.worth_asking_if_alive(patience), "and the question is asked once, not every frame");

        chat.asked_if_alive = false;
        chat.heard = Some(std::time::Instant::now());
        assert!(
            !chat.worth_asking_if_alive(patience),
            "an ordinary pause between tokens is not a reason to ask"
        );

        // And a window whose daemon has gone is not left asking a closed
        // channel: the send fails, which is itself the answer.
        let (dead, gone) = mpsc::unbounded_channel::<ClientMessage>();
        drop(gone);
        assert!(
            dead.send(ClientMessage::Attach { session: "x".into() }).is_err(),
            "the precondition is a channel nobody is reading"
        );

        let mut quiet = Chat { busy: true, heard: Some(long_ago), session: Some(1), ..Chat::default() };
        assert!(
            !quiet.worth_asking_if_alive(patience),
            "a turn this process runs itself has no daemon to ask and cannot lose the ending on the way"
        );
        quiet.busy = false;
        assert!(!quiet.worth_asking_if_alive(patience), "and a window with no turn in flight asks nothing");
    }

    /// A window routed through a daemon reads the configuration file, not the
    /// built-in defaults.
    ///
    /// It read the defaults, under a comment saying it read the file. The
    /// visible cost was a footer promising to give up on a silent model after
    /// ninety seconds while the daemon behind it waited the twenty minutes the
    /// file asked for — and a local model filling a two-hundred-thousand-token
    /// prompt is silent for minutes at a time, so the number a person reads to
    /// decide whether to keep waiting was the wrong one by a factor of
    /// thirteen.
    #[test]
    fn a_window_with_no_store_of_its_own_still_reads_the_configuration() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("config.toml");
        std::fs::write(&file, "[agent]\nstream_idle_timeout_secs = 1200\n").unwrap();

        let built_in = rook_core::Config::default().agent.stream_idle_timeout_secs;
        assert_ne!(built_in, 1200, "the file has to say something the default does not");

        let seen = config_seen_by(None, file);
        assert_eq!(
            seen.agent.stream_idle_timeout_secs, 1200,
            "the window would have drawn a patience of {built_in}s over a turn waiting twenty minutes"
        );
    }

    /// A window that joins a turn does not decide what it runs under.
    ///
    /// The settings a window shows are sent ahead of what it says, so a turn it
    /// starts begins where the footer says. Sent ahead of joining one too, they
    /// changed a turn that was already running: made `autonomous`, left alone,
    /// rejoined later from a new window, and back at `assist` without a word.
    /// Reported from use, which is the only place it shows.
    #[test]
    fn a_window_joining_a_turn_does_not_change_what_it_runs_under() {
        assert!(this_window_decides(&ClientMessage::Prompt {
            session: None,
            text: "audit the three projects".into(),
            id: None,
            target: None,
            options: Default::default()
        }));
        assert!(!this_window_decides(&ClientMessage::Attach { session: "01M26DDB".into() }));
    }

    /// The wait the footer names is the wait the turn will take.
    ///
    /// It quoted the configured patience, and a turn waiting for a first token
    /// waits longer than that in proportion to the context it sent — so the
    /// number was wrong again, the other way round from the last time it was
    /// wrong. Both sides now ask the same function.
    #[test]
    fn the_wait_the_footer_names_grows_with_the_context_the_turn_sent() {
        let configured = std::time::Duration::from_secs(90);

        let fresh = rook_llm::first_token_patience(configured, 0);
        assert_eq!(fresh, configured, "before there is a context, the config is the whole answer");

        // A context the size this was reported on: two hundred thousand tokens.
        let long = rook_llm::first_token_patience(configured, 200_000 * 4);
        assert!(
            long > configured * 10,
            "a model reading two hundred thousand tokens is given longer than ninety seconds: {long:?}"
        );
        assert!(
            long < std::time::Duration::from_secs(4 * 3600),
            "and not so long that a dead stream is never noticed: {long:?}"
        );
    }
}

#[cfg(test)]
mod final_reply_tests {
    #[test]
    fn the_engine_final_report_survives_without_deltas_and_preserves_the_draft() {
        let mut chat = super::Chat::default();
        chat.input.set("retained draft");
        chat.began();
        chat.push("tool", "delegate completed");
        chat.final_reply("A delegated executor returned without a complete cost report.");
        assert!(chat.log.iter().any(|(kind, text)| *kind == "text" && text.contains("complete cost report")));
        assert_eq!(chat.input.text, "retained draft");
    }
    #[test]
    fn a_streamed_final_answer_is_not_repeated_but_a_new_turn_may_repeat_its_answer() {
        let mut chat = super::Chat::default();
        chat.began();
        chat.push("text", "answer");
        chat.final_reply("answer");
        assert_eq!(chat.log.iter().filter(|(kind, _)| *kind == "text").count(), 1);
        chat.began();
        chat.final_reply("answer");
        assert_eq!(chat.log.iter().filter(|(kind, _)| *kind == "text").count(), 2);
    }
}

#[cfg(test)]
mod preset_picker_tests {
    use super::*;
    #[test]
    fn loading_from_the_picker_keeps_the_existing_draft_undoable_and_changes_no_permissions() {
        let root = tempfile::tempdir().unwrap();
        let mut config = rook_core::Config::default();
        config.agent.install_servers = false;
        let rook = Arc::new(rook_core::Rook::from_parts(
            rook_store::Store::open(root.path()).unwrap(),
            config,
            rook_skills::Environment::bare("linux", "x86_64", "1"),
            Default::default(),
            root.path().into(),
        ));
        rook.preset_request(rook_core::presets::Request::Save {
            name: "review".into(),
            preset: rook_core::presets::Preset {
                prompt: "Saved request".into(),
                model: None,
                effort: Some(rook_llm::Effort::Low),
            },
            expected: None,
        })
        .unwrap();
        let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
        let mut app = App::new(crate::source::Source::Local(rook), runtime, true);
        app.chat.input.set("Unsent original draft");
        let stance = app.shared.policy.stance();
        app.open_presets();
        assert!(app.overlay == Some(Overlay::Presets));
        app.on_overlay_key(
            Overlay::Presets,
            crossterm::event::KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE),
        );
        assert_eq!(app.chat.input.text, "Saved request");
        assert!(!app.chat.busy);
        assert_eq!(app.shared.policy.stance(), stance);
        app.chat.input.undo();
        assert_eq!(app.chat.input.text, "Unsent original draft");
    }
}
