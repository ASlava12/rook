//! User-supplied commands that run at points in a turn.
//!
//! The demand this answers is "run the formatter after every edit", "block this
//! shape of command", "tell me when it finishes" — things people should not have
//! to fork an agent to get. codex defines twelve events with a schema each; five
//! cover the same ground, and a smaller surface is one a person can hold in mind.
//!
//! A hook reads JSON on stdin and may write JSON on stdout to influence what
//! happens next. Plain text on stdout is treated as context, so `echo` works.

use std::process::Stdio;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use tokio::io::AsyncWriteExt;

use rook_tools::policy::{Decision, Rule};

mod interactive;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Event {
    /// Once per loop, before anything is sent. Its context joins the system prompt.
    SessionStart,
    /// Before a turn runs. May refuse the turn.
    Prompt,
    /// Before a tool call. May allow, deny, or force an approval prompt.
    PreTool,
    /// After a tool call. Its context is appended to what the model sees, which
    /// is where "format the file that was just written" belongs.
    PostTool,
    /// After the turn finishes. Nothing it says changes the outcome.
    TurnEnd,
    /// After a compaction record commits. Observer output cannot alter replay.
    PostCompaction,
    /// After an explicit operator deletion commits; retention does not invoke it.
    SessionDelete,
}

impl Event {
    /// The spelling the user writes in `config.toml`, which is what they should
    /// read back — the debug name is a Rust identifier.
    pub fn as_str(self) -> &'static str {
        match self {
            Event::SessionStart => "session_start",
            Event::Prompt => "prompt",
            Event::PreTool => "pre_tool",
            Event::PostTool => "post_tool",
            Event::TurnEnd => "turn_end",
            Event::PostCompaction => "post_compaction",
            Event::SessionDelete => "session_delete",
        }
    }

    fn observer(self) -> bool {
        matches!(self, Self::PostCompaction | Self::SessionDelete)
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct HookConfig {
    pub event: Event,
    /// Restricts the hook to matching subjects: a tool name for the tool events,
    /// the prompt for turn events, or summary/source_fallback/explicit for
    /// observers. A plain string matches as a substring, `/…/` is a regex.
    #[serde(rename = "match")]
    pub matches: Option<String>,
    pub command: String,
    pub timeout_secs: u64,
    /// Accept bounded display-only declarations in the reply's `ui` array.
    pub ui: bool,
    /// Newline-delimited UI frames and typed form replies over stdin.
    pub ui_stream: bool,
}

impl Default for HookConfig {
    fn default() -> Self {
        Self {
            event: Event::PostTool,
            matches: None,
            command: String::new(),
            timeout_secs: 30,
            ui: false,
            ui_stream: false,
        }
    }
}

/// What a hook asked for.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct HookReply {
    /// `allow` skips the approval prompt, `ask` forces one, `deny` refuses.
    /// It cannot unlock something the deny list forbids — see ADR-0009.
    #[serde(default)]
    pub decision: Option<String>,
    #[serde(default)]
    pub reason: Option<String>,
    /// Extra text for the model.
    #[serde(default)]
    pub context: Option<String>,
}

#[derive(Clone, Debug, Default)]
pub struct Outcome {
    pub decision: Option<Decision>,
    pub context: Vec<String>,
}

impl Outcome {
    pub fn context(&self) -> Option<String> {
        (!self.context.is_empty()).then(|| self.context.join("\n"))
    }
}

pub struct Hooks {
    hooks: Vec<(HookConfig, Option<Rule>, usize)>,
}

fn matches_hook(config: &HookConfig, rule: Option<&Rule>, event: Event, subject: &str) -> bool {
    config.event == event && rule.is_none_or(|rule| rule.matches(subject))
}

impl Hooks {
    /// Unusable match patterns are reported rather than dropped: a hook that
    /// silently never fires is worse than one that fails loudly.
    pub fn compile(configs: &[HookConfig]) -> (Self, Vec<String>) {
        let mut errors = Vec::new();
        let hooks = configs
            .iter()
            .enumerate()
            .filter(|(_, c)| !c.command.trim().is_empty())
            .filter_map(|(ordinal, config)| {
                let rule = match config.matches.as_deref().map(Rule::parse).transpose() {
                    Ok(rule) => rule,
                    Err(e) => {
                        errors.push(format!("{}: {e}", config.command));
                        return None;
                    }
                };
                Some((config.clone(), rule, ordinal))
            })
            .collect();
        (Self { hooks }, errors)
    }

    pub fn is_empty(&self) -> bool {
        self.hooks.is_empty()
    }

    /// Run every hook registered for `event` whose matcher accepts `subject`.
    ///
    /// The first denial stops the rest: once the answer is no, running further
    /// commands only delays it.
    pub async fn run(&self, event: Event, subject: &str, payload: &serde_json::Value) -> Outcome {
        self.run_with_ui(event, subject, payload, &crate::extension_ui::Settings::default(), None, |_| {})
            .await
    }

    pub(crate) fn has_ui(&self) -> bool {
        self.hooks.iter().any(|(config, _, _)| config.ui)
    }

    pub(crate) fn listens(&self, event: Event) -> bool {
        self.hooks.iter().any(|(config, _, _)| config.event == event)
    }

    /// Phone turns cannot run local gates. Refuse a matching prompt and
    /// retain the matchers only to remove tools that require a pre-tool gate.
    pub fn phone_gates(configs: &[HookConfig], prompt: &str) -> Option<Self> {
        let gates: Vec<_> =
            configs.iter().filter(|c| matches!(c.event, Event::Prompt | Event::PreTool)).cloned().collect();
        let (hooks, errors) = Self::compile(&gates);
        (errors.is_empty() && !hooks.has_matching(Event::Prompt, prompt)).then_some(hooks)
    }

    pub(crate) fn has_matching(&self, event: Event, subject: &str) -> bool {
        self.hooks.iter().any(|(config, rule, _)| matches_hook(config, rule.as_ref(), event, subject))
    }

    pub(crate) async fn run_with_ui(
        &self,
        event: Event,
        subject: &str,
        payload: &serde_json::Value,
        settings: &crate::extension_ui::Settings,
        asker: Option<&dyn rook_tools::ask::Asker>,
        mut on_ui: impl FnMut(crate::extension_ui::Batch),
    ) -> Outcome {
        let mut outcome = Outcome::default();
        for (config, rule, ordinal) in &self.hooks {
            if !matches_hook(config, rule.as_ref(), event, subject) {
                continue;
            }

            // Observer callbacks run after the operation is committed. They
            // cannot ask for input, inject context/UI or veto other observers.
            let observer;
            let config = if event.observer() {
                observer = HookConfig { ui: false, ui_stream: false, ..config.clone() };
                &observer
            } else {
                config
            };
            // Keep ordinary hook IO out of every enclosing agent/delegate
            // future as well as interactive hooks. Even a turn with no hooks
            // has that frame layout, which matters on Windows' main stack.
            let reply = match Box::pin(invoke(config, payload, *ordinal, settings, asker, &mut on_ui)).await {
                Ok(reply) => reply,
                Err(e) => {
                    tracing::warn!("hook {:?} failed: {e}", config.command);
                    // A hook that cannot run must not silently approve what it
                    // was there to check.
                    if matches!(event, Event::Prompt | Event::PreTool) {
                        outcome.decision = Some(Decision::Deny(format!("hook failed: {e}")));
                        return outcome;
                    }
                    continue;
                }
            };

            if event.observer() {
                continue;
            }

            if let Some(context) = reply.context.filter(|c| !c.trim().is_empty()) {
                outcome.context.push(context);
            }
            match reply.decision.as_deref() {
                Some("deny") | Some("block") => {
                    let reason = reply.reason.unwrap_or_else(|| config.command.clone());
                    outcome.decision = Some(Decision::Deny(format!("hook: {reason}")));
                    return outcome;
                }
                Some("ask") => outcome.decision = Some(Decision::Ask),
                Some("allow") if outcome.decision.is_none() => outcome.decision = Some(Decision::Allow),
                _ => {}
            }
        }
        outcome
    }
}

/// A hook's command is a line for a shell, and the two shells do not agree on
/// how to get one there.
///
/// On Windows `arg` is wrong: Rust quotes an argument for the C runtime's rules,
/// escaping an embedded `"` as `\"`, and `cmd.exe` parses neither — it takes the
/// backslash literally. A hook whose command contains a quotation mark, which is
/// most of the useful ones, arrived mangled. `raw_arg` hands the line over
/// untouched, which is what `cmd /C` wants.
#[cfg(windows)]
fn shell(command: &str) -> tokio::process::Command {
    use std::os::windows::process::CommandExt;
    let mut c = tokio::process::Command::new("cmd");
    c.creation_flags(rook_contain::NO_WINDOW);
    c.as_std_mut().raw_arg(format!("/C {command}"));
    c
}

#[cfg(not(windows))]
fn shell(command: &str) -> tokio::process::Command {
    let mut c = tokio::process::Command::new("/bin/sh");
    c.arg("-c").arg(command);
    c
}

/// What a hook may say. Its stdout becomes context the model carries, so a
/// chatty one would spend the window on its own output; the timeout bounds how
/// long it talks and this bounds how much.
const MOST_REPLY_BYTES: usize = 64 * 1024;

struct HookGroup(rook_contain::Group);
impl Drop for HookGroup {
    fn drop(&mut self) {
        self.0.end();
    }
}

async fn invoke(
    config: &HookConfig,
    payload: &serde_json::Value,
    ordinal: usize,
    settings: &crate::extension_ui::Settings,
    asker: Option<&dyn rook_tools::ask::Asker>,
    on_ui: &mut impl FnMut(crate::extension_ui::Batch),
) -> std::io::Result<HookReply> {
    if config.ui_stream {
        // Optional form state must not enlarge every enclosing agent/delegation
        // future, including turns without UI hooks, on Windows' small stacks.
        return Box::pin(interactive::invoke(config, payload, ordinal, settings, asker, on_ui)).await;
    }
    let input = crate::extension_ui::encoded(payload, 8 * 1024 * 1024)?;
    let mut command = shell(&config.command);
    rook_contain::on_its_own(command.as_std_mut());
    let mut child = command
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .spawn()?;

    let _group = HookGroup(rook_contain::Group::holding(child.id()));
    let stdin = child.stdin.take();
    let (mut out, mut err) = (child.stdout.take(), child.stderr.take());
    let completed = [const { std::sync::atomic::AtomicBool::new(false) }; 4];
    async fn tracked<T>(
        completed: &std::sync::atomic::AtomicBool,
        future: impl std::future::Future<Output = T>,
    ) -> T {
        let result = future.await;
        completed.store(true, std::sync::atomic::Ordering::Relaxed);
        result
    }
    let finished = async {
        let feed = async {
            if let Some(mut stdin) = stdin {
                let _ = stdin.write_all(&input).await;
                let _ = stdin.shutdown().await;
            }
        };
        let status = async {
            let result =
                wait_after_input(tracked(&completed[0], feed), tracked(&completed[3], child.wait())).await;
            completed[0].store(true, std::sync::atomic::Ordering::Relaxed);
            result
        };
        let (stdout, stderr, status) = tokio::join!(
            tracked(&completed[1], bounded(&mut out)),
            tracked(&completed[2], bounded(&mut err)),
            status,
        );
        (status, stdout, stderr)
    };
    let (status, (stdout, truncated, _), (stderr, _, _)) =
        tokio::time::timeout(Duration::from_secs(config.timeout_secs), finished).await.map_err(|_| {
            std::io::Error::new(
                std::io::ErrorKind::TimedOut,
                format!(
                    "no answer within {}s (completed: stdin={}, stdout={}, stderr={}, process={})",
                    config.timeout_secs,
                    completed[0].load(std::sync::atomic::Ordering::Relaxed),
                    completed[1].load(std::sync::atomic::Ordering::Relaxed),
                    completed[2].load(std::sync::atomic::Ordering::Relaxed),
                    completed[3].load(std::sync::atomic::Ordering::Relaxed),
                ),
            )
        })?;

    let status = status?;
    if !status.success() {
        return Err(std::io::Error::other(format!(
            "exit {}: {}",
            status.code().unwrap_or(-1),
            if stderr.is_empty() { stdout } else { stderr }
        )));
    }

    if config.ui {
        if truncated {
            return Err(std::io::Error::other("hook display reply exceeds 64 KiB"));
        }
        let reply = serde_json::from_str::<HookReply>(&stdout)?;
        #[derive(Deserialize)]
        struct Declared<'a> {
            #[serde(borrow)]
            ui: Option<&'a serde_json::value::RawValue>,
        }
        if let Ok(declared) = serde_json::from_str::<Declared<'_>>(&stdout)
            && let Some(raw) = declared.ui
        {
            match crate::extension_ui::Batch::parse(
                raw.get(),
                crate::extension_ui::Source::hook(config, ordinal),
                settings,
            ) {
                Ok(batch) => on_ui(batch),
                Err(why) => tracing::warn!("hook display declaration refused: {why}"),
            }
        }
        return Ok(reply);
    }
    // JSON when it is JSON, otherwise whatever was printed is the context.
    Ok(serde_json::from_str(&stdout)
        .unwrap_or(HookReply { context: (!stdout.is_empty()).then_some(stdout), ..Default::default() }))
}

/// Read to the end, keep the beginning.
///
/// Not `take`: stopping the read leaves the writer blocked on a full pipe, so a
/// hook that printed more than the cap would never exit and every one of them
/// would end at its timeout. The pipe is drained; only the memory is bounded.
async fn bounded(stream: &mut Option<impl tokio::io::AsyncRead + Unpin>) -> (String, bool, u64) {
    use tokio::io::AsyncReadExt;
    let Some(stream) = stream else { return (String::new(), false, 0) };
    let (mut kept, mut chunk) = (Vec::new(), vec![0u8; 16 * 1024]);
    let mut truncated = false;
    let mut bytes = 0u64;
    while let Ok(n) = stream.read(&mut chunk).await {
        if n == 0 {
            break;
        }
        let room = MOST_REPLY_BYTES.saturating_sub(kept.len());
        bytes = bytes.saturating_add(n as u64);
        truncated |= n > room;
        kept.extend_from_slice(&chunk[..n.min(room)]);
    }
    (String::from_utf8_lossy(&kept).trim().to_string(), truncated, bytes)
}

// Input cannot be consumed after the child exits, even if a pipe write never
// receives its readiness notification. Its caller still drains both outputs.
async fn wait_after_input<I, W>(input: I, wait: W) -> W::Output
where
    I: std::future::Future<Output = ()>,
    W: std::future::Future,
{
    tokio::pin!(input, wait);
    tokio::select! {
        biased;
        result = &mut wait => result,
        _ = &mut input => wait.await,
    }
}

#[cfg(test)]
mod lifecycle_tests;
