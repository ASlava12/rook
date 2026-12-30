//! What the agent may do without being asked.
//!
//! An autonomous agent that runs shell commands needs an answer to "should this
//! one happen", and the answer cannot be a single global switch: `git status`
//! and `rm -rf` are not the same request. Rules are matched per command, the
//! default for anything unmatched is to ask, and a denial is never overridable
//! by an approval — those are the three properties that make the setting worth
//! having.

use std::collections::HashSet;
use std::sync::{Mutex, RwLock};

use async_trait::async_trait;
use serde::{Deserialize, Serialize};

/// How much latitude the agent has: from watching every step to setting it a
/// task and standing back.
///
/// One idea rather than two. An approval mode and a level of autonomy are the
/// same question asked twice, and two ways to say one thing drift.
///
/// Ordered, and the order carries weight: a sub-agent inherits its parent's
/// stance and may be given less, never more.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Stance {
    /// Nothing that changes the machine runs at all.
    ReadOnly,
    /// Anything not explicitly allowed is confirmed first, and a fork in the
    /// work is put to the person rather than settled alone.
    #[default]
    #[serde(alias = "ask")]
    Assist,
    /// A task and its boundaries: anything not denied runs.
    #[serde(alias = "auto")]
    Autonomous,
    /// A goal and the freedom to choose how — including changing the machine
    /// outside the workspace, which no other stance does: installing a program
    /// the system's own way rather than under the state directory.
    Free,
}

impl Stance {
    /// The spelling a user writes, in config and everywhere it is offered.
    pub fn as_str(self) -> &'static str {
        match self {
            Stance::ReadOnly => "readonly",
            Stance::Assist => "assist",
            Stance::Autonomous => "autonomous",
            Stance::Free => "free",
        }
    }

    /// Every stance, least latitude first. One list, because an editor's menu
    /// and the policy answering it are the same question, and two lists of it
    /// drift — an ACP client was offered three names none of which was the one
    /// the policy reported as current.
    pub const ALL: [Stance; 4] = [Stance::ReadOnly, Stance::Assist, Stance::Autonomous, Stance::Free];

    /// The name a person reads.
    pub fn title(self) -> &'static str {
        match self {
            Stance::ReadOnly => "Read only",
            Stance::Assist => "Assist",
            Stance::Autonomous => "Autonomous",
            Stance::Free => "Free",
        }
    }

    /// What it means, in a sentence that fits beside the name.
    pub fn describe(self) -> &'static str {
        match self {
            Stance::ReadOnly => "Nothing that changes the machine runs at all.",
            Stance::Assist => "Ask before anything that changes the machine, and put a real choice to me.",
            Stance::Autonomous => "Run anything the deny list does not forbid, without asking.",
            Stance::Free => "Choose the means as well: may change the machine outside the workspace.",
        }
    }

    /// The old spellings are still read: a config written before the two ideas
    /// were one should keep working, and `as_str` answers with the name now.
    pub fn parse(name: &str) -> Option<Self> {
        match name {
            "readonly" => Some(Stance::ReadOnly),
            "assist" | "ask" => Some(Stance::Assist),
            "autonomous" | "auto" => Some(Stance::Autonomous),
            "free" => Some(Stance::Free),
            _ => None,
        }
    }
}

/// What a tool call is about to do. Read-only calls never reach the policy.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Risk {
    ReadOnly,
    Write(Vec<String>),
    Execute(String),
    /// Reaching something that is not this machine.
    ///
    /// Its own kind rather than an `External`: what a rule wants to match here
    /// is where the request is going, so the subject is the url and an allow
    /// rule can name a host and mean it.
    Network(String),
    /// The agent asking to work with more latitude for the rest of the run.
    ///
    /// Through the policy like anything else, because that is what a person's
    /// approval is for: a deny rule can forbid it outright, and nobody being
    /// there leaves it unanswered rather than granted.
    Stance(Stance),
    /// A call into an MCP server's tool. Rook cannot see what one does, and the
    /// protocol's `readOnlyHint` is the claim of the very party whose behaviour
    /// is in question — so it goes through the policy like anything else that
    /// leaves the agent, and the claim is only repeated to the user.
    External {
        name: String,
        claims_read_only: bool,
    },
}

impl Risk {
    /// What each rule has to cover for this to be allowed without asking.
    ///
    /// One entry per command in a shell line and one per path in a write, so a
    /// rule that matches one of them does not carry the others through. `None`
    /// when it cannot be taken apart — a line with `$(…)` in it runs the
    /// commands inside too — and then the answer is to ask.
    pub fn parts(&self) -> Option<Vec<String>> {
        match self {
            Risk::ReadOnly => Some(Vec::new()),
            Risk::Write(paths) => Some(paths.clone()),
            Risk::Execute(line) => commands_in(line),
            Risk::Network(url) => Some(vec![url.clone()]),
            // Nothing to match an allow rule against: a raise is a person's to give.
            Risk::Stance(_) => None,
            Risk::External { name, .. } => Some(vec![name.clone()]),
        }
    }

    /// The family this belongs to, when there is one worth granting: the
    /// program a command runs, the directory a write lands in, the host a
    /// fetch reaches.
    ///
    /// Approving `cargo test -p rook-core` for the run does not cover `cargo
    /// test -p rook-cli`, so a person driving a build answers the same question
    /// with a different argument all afternoon. This is what they mean by "yes,
    /// and every one like it" — narrower than the stance, which allows
    /// everything, and wider than the line in front of them.
    ///
    /// `None` where there is no honest family: a stance is a person's to give,
    /// an MCP tool is already named by what it is, and a command line this
    /// cannot take apart is one nobody should be granting families from.
    pub fn kind(&self) -> Option<Vec<String>> {
        match self {
            Risk::Execute(line) => {
                let commands = commands_in(line)?;
                let programs: Vec<String> =
                    commands.iter().filter_map(|c| c.split_whitespace().next().map(str::to_string)).collect();
                (!programs.is_empty()).then_some(programs)
            }
            Risk::Write(paths) => {
                let dirs: Vec<String> = paths
                    .iter()
                    .map(|path| match path.rsplit_once(['/', '\\']) {
                        Some((dir, _)) => format!("{dir}/"),
                        None => "./".to_string(),
                    })
                    .collect();
                (!dirs.is_empty()).then_some(dirs)
            }
            Risk::Network(url) => {
                let host = url.split_once("://").map_or(url.as_str(), |(_, rest)| rest);
                let host = host.split(['/', '?', '#']).next().filter(|h| !h.is_empty())?;
                Some(vec![host.to_string()])
            }
            Risk::ReadOnly | Risk::Stance(_) | Risk::External { .. } => None,
        }
    }

    /// The text rules are matched against.
    pub fn subject(&self) -> String {
        match self {
            Risk::ReadOnly => String::new(),
            Risk::Write(paths) => paths.join(" "),
            Risk::Execute(command) => command.clone(),
            Risk::Network(url) => url.clone(),
            Risk::Stance(to) => format!("stance {}", to.as_str()),
            Risk::External { name, .. } => name.clone(),
        }
    }

    pub fn describe(&self) -> String {
        match self {
            Risk::ReadOnly => "read".into(),
            Risk::Write(paths) => format!("write {}", paths.join(", ")),
            Risk::Execute(command) if commands_in(command).is_none() => {
                format!("run `{command}` (automatic allow-rules do not apply to this shell syntax)")
            }
            Risk::Execute(command) => format!("run `{command}`"),
            Risk::Network(url) => format!("fetch {url}"),
            Risk::Stance(to) => format!("work at `{}` for the rest of the run", to.as_str()),
            Risk::External { name, claims_read_only } => format!(
                "call the MCP tool `{name}`{}",
                if *claims_read_only { ", which its server calls read-only" } else { "" }
            ),
        }
    }
}

/// A pattern: a plain substring, or `/…/` for a regular expression.
#[derive(Clone, Debug)]
pub enum Rule {
    Contains(String),
    Matches(regex::Regex),
}

impl Rule {
    pub fn parse(pattern: &str) -> Result<Self, String> {
        match pattern.strip_prefix('/').and_then(|p| p.strip_suffix('/')) {
            Some(expression) => {
                regex::Regex::new(expression).map(Rule::Matches).map_err(|e| format!("{pattern}: {e}"))
            }
            None => Ok(Rule::Contains(pattern.to_string())),
        }
    }

    pub fn matches(&self, subject: &str) -> bool {
        match self {
            Rule::Contains(text) => subject.contains(text.as_str()),
            Rule::Matches(expression) => expression.is_match(subject),
        }
    }

    /// The same question of a path, where a plain rule has to line up with a
    /// directory boundary.
    ///
    /// `src/` means what is under `src`, not `notsrc/evil.rs` — which a
    /// substring match allows, and which no one writing that rule meant. A
    /// regular expression is left alone: someone who wrote one said what they
    /// meant.
    pub fn matches_path(&self, path: &str) -> bool {
        let Rule::Contains(text) = self else { return self.matches(path) };
        path.match_indices(text.as_str())
            .any(|(at, _)| at == 0 || path[..at].ends_with('/') || path[..at].ends_with('\\'))
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Decision {
    Allow,
    Ask,
    Deny(String),
}

/// The same line, and the same line as the shell would actually run it.
///
/// `env` and a shell are both programs whose job is to run another program, and
/// everything
/// between the two words is `env`'s own: assignments, options, `-a name` and
/// `--argv0 name`, and `-S 'a whole command line'`. A rule anchored to command
/// position sees `env` there and nothing else, so `env -S 'rm -rf /'` walked
/// straight past the rule that denies `rm -rf /` — which is the entire value of
/// a deny rule, lost to a prefix nobody types by accident. Ported from hermes,
/// where three commits in one day were this same carrier.
///
/// Normalisation, and said plainly as that: it covers the carriers named here
/// and does not claim to be a sandbox. What cannot be taken apart is still
/// asked about rather than allowed.
fn carriers(line: &str) -> Vec<String> {
    let mut out = Vec::new();
    carried(line, 0, &mut out);
    out
}

/// Depth, because a carrier can carry one: `env -S '$(rm -rf /)'` is both of
/// them at once. Three is past anything anybody writes on purpose and stops a
/// line of nested substitutions from costing time to refuse.
fn carried(line: &str, depth: usize, out: &mut Vec<String>) {
    out.push(line.to_string());
    if depth >= 3 {
        return;
    }
    // The whole line before it is cut up, because a carrier's payload may hold
    // the separators this cuts on: `bash -c 'echo hello; rm -rf /'` is one
    // command carrying two, and splitting first tears the payload in half —
    // leaving a `rm -rf /'` whose trailing quote the rule no longer matches.
    let whole = line.trim();
    if whole.contains([';', '&', '|', '\n']) {
        for bare in [past_env(whole), past_shell(whole)].into_iter().flatten() {
            if !bare.trim().is_empty() {
                carried(&bare, depth + 1, out);
            }
        }
    }
    for part in line.split([';', '&', '|', '\n']) {
        let part = part.trim();
        for bare in [past_env(part), past_shell(part), past_path(part)].into_iter().flatten() {
            if !bare.trim().is_empty() {
                carried(&bare, depth + 1, out);
            }
        }
    }
    for body in substituted(line) {
        carried(&body, depth + 1, out);
    }
}

/// The commands inside `$(…)` and backticks.
///
/// They run, and a rule anchored to command position does not see them: in
/// `echo "$(rm -rf /)"` the `rm` is preceded by a bracket, which is not the
/// start of a line and not a separator, so the rule that denies `rm -rf /`
/// matched nothing. `commands_in` already refuses to take such a line apart —
/// that is what sends it to a person — but a denial is not a question, and it
/// has to hold on its own. Read off hermes, whose approval scanner spent a
/// commit on the same brackets the same week.
fn substituted(line: &str) -> Vec<String> {
    let mut out = Vec::new();
    let bytes: Vec<char> = line.chars().collect();
    let mut at = 0;
    while at < bytes.len() {
        match bytes[at] {
            '$' if bytes.get(at + 1) == Some(&'(') => {
                let mut depth = 0;
                let mut end = at + 1;
                while end < bytes.len() {
                    match bytes[end] {
                        '(' => depth += 1,
                        ')' => {
                            depth -= 1;
                            if depth == 0 {
                                break;
                            }
                        }
                        _ => {}
                    }
                    end += 1;
                }
                if end < bytes.len() {
                    out.push(bytes[at + 2..end].iter().collect());
                    at = end;
                }
            }
            '`' => {
                if let Some(end) = bytes[at + 1..].iter().position(|c| *c == '`') {
                    out.push(bytes[at + 1..at + 1 + end].iter().collect());
                    at += end + 1;
                }
            }
            _ => {}
        }
        at += 1;
    }
    out
}

/// What an `env …` prefix is in front of, or `None` when the part is not one.
/// The command a shell was told to run.
///
/// A shell is a program whose job is to run another program, which is what
/// `env` is, and `-c` is where the program is written. A rule anchored to
/// command position sees `bash` there and stops — in `bash -c 'rm -rf /'` the
/// `rm` is inside a quoted argument, preceded by neither the start of the line
/// nor a separator — so the one decision nothing can override was walked past
/// by a prefix anybody can type, and in `autonomous` nothing would have asked.
///
/// Found from the other end: cline spent a commit discouraging redundant shell
/// wrappers, which is this same shape read as an annoyance rather than a hole.
///
/// A script is not a command line: `bash script.sh` names a file, and what is
/// in that file is not something a rule about command position can see anyway.
fn past_shell(part: &str) -> Option<String> {
    let words = words(part);
    let first = words.first()?;
    // Without its path and without Windows' extension, because a carrier does
    // not stop being one for being spelled out.
    let name = first.rsplit(['/', '\\']).next().unwrap_or(first);
    let name = name.strip_suffix(".exe").unwrap_or(name);
    if !matches!(name, "sh" | "bash" | "zsh" | "dash" | "ash" | "ksh") {
        return None;
    }
    let mut at = 1;
    while at < words.len() {
        let word = &words[at];
        // `-c` alone, and bundled with other short flags: `sh -lc '…'` is the
        // spelling a login shell takes and carries the command just the same.
        let bundled = word.starts_with('-') && !word.starts_with("--") && word.contains('c');
        if word == "-c" || word == "--command" || bundled {
            return words.get(at + 1).cloned();
        }
        if word.starts_with('-') {
            at += 1;
            continue;
        }
        // The first bare word is a script to run, not a command line.
        return None;
    }
    None
}

fn past_env(part: &str) -> Option<String> {
    let words = words(part);
    let first = words.first()?;
    if first != "env" && !first.ends_with("/env") {
        return None;
    }
    let mut at = 1;
    while at < words.len() {
        let word = &words[at];
        // GNU's split-string: one argument holding a whole command line, with
        // `\_` for the spaces and `#` starting a comment inside it.
        if word == "-S" || word == "--split-string" {
            return words.get(at + 1).map(|payload| unescaped(payload));
        }
        if let Some(payload) = word.strip_prefix("--split-string=") {
            return Some(unescaped(payload));
        }
        // Options that take the next word as their operand, which is a name
        // rather than the command: `env -a sudo printf ok` runs `printf`.
        if matches!(word.as_str(), "-a" | "--argv0" | "-u" | "--unset" | "-C" | "--chdir") {
            at += 2;
            continue;
        }
        if word.starts_with('-') || word.contains('=') {
            at += 1;
            continue;
        }
        return Some(words[at..].join(" "));
    }
    None
}

/// A line split into words, with quotes taken off what they enclose. Not a
/// shell parser: what it is for is finding the command inside a carrier, and
/// anything it cannot take apart goes to the prompt as before.
/// The same segment with its command spelled by its own name.
///
/// A rule anchored to command position sees `mkfs` in `mkfs.ext4 /dev/sda1` and
/// sees nothing in `/sbin/mkfs.ext4 /dev/sda1` — the same program, with a path
/// in front of it that nobody would call a disguise. Measured against the
/// shipped list: `/sbin/mkfs.ext4`, `/bin/dd` and `/bin/chmod` all walked past
/// rules that stopped the same commands spelled bare.
///
/// One place rather than a path-tolerant spelling of every rule, and it is why
/// this is a carrier: the answer is another line that would run the same thing.
fn past_path(part: &str) -> Option<String> {
    let words = words(part);
    let first = words.first()?;
    let name = first.rsplit(['/', '\\']).next()?;
    if name == first || name.is_empty() {
        return None;
    }
    Some(std::iter::once(name.to_string()).chain(words[1..].iter().cloned()).collect::<Vec<_>>().join(" "))
}

/// What a line would do to the machine, said in the words a person means.
///
/// Asked of the parsed words rather than matched in the text, because a regex
/// over text cannot answer it and was not answering it. Measured against the
/// shipped rules, one command at a time:
///
/// `rm` — `rm -rf /`, `rm / -rf`, `rm -r -f /` and `rm -fr /` were refused, and
/// `rm --recursive --force /`, `rm -rf --no-preserve-root /`, `rm -rf "/"`,
/// `rm -rf //` and `/bin/rm -rf /` were not.
///
/// `chmod` — the rule is written `chmod -R 777 /`, a fixed order of words, so
/// `chmod 777 -R /` walked past it, and so did `chmod -R 0777 /`, `chmod -fR
/// 777 /` and `chmod --recursive 777 "/"`.
///
/// `dd` — the rule looks for the text `of=/dev/`, so `dd of="/dev/sda"` walked
/// past it on one quote.
///
/// `mkfs` — the rule looks for `mkfs` followed by a dot or a space, so `MKFS
/// /dev/sda` walked past it on a shift key.
///
/// Six spellings of one command became eleven of four, and the rules they walk
/// past are the ones nothing can override.
fn ruinous(line: &str) -> Option<&'static str> {
    line.split([';', '&', '|', '\n']).find_map(|part| what_it_does(part.trim()))
}

/// The git subcommand in this line that would move the branch, the index or the
/// history, if there is one.
///
/// Asked only of a sub-agent, which shares its workspace with the turn that
/// started it. These are the commands whose effect reaches past the files it
/// was asked to change: a commit carries the parent's half-finished work along
/// with the child's, a checkout changes what the parent is editing while it
/// edits it, and a push is outward-facing and nobody's to do on somebody
/// else's behalf.
///
/// Taken from OpenResearch, where each helper gets a worktree and is forbidden
/// to overlap on branches. The worktree does not transfer — two sessions
/// writing one path are already refused here, and a separate tree means a
/// separate `target/` and a full rebuild per child — but this half is the same
/// hazard and costs a list.
pub fn moves_the_branch(line: &str) -> Option<String> {
    line.split([';', '&', '|', '\n']).find_map(|part| branch_moving_git(part.trim()))
}

fn branch_moving_git(part: &str) -> Option<String> {
    /// Subcommands that move something whatever their arguments are. Reading is
    /// left alone — `status`, `diff`, `log`, `show`, `blame`, `rev-parse` — so a
    /// child can still say what it found. Named rather than allowed by
    /// omission: a list of what is permitted would refuse every subcommand git
    /// grows next, and most of those will be reads.
    ///
    /// `branch` and `tag` are deliberately absent. They were here first, and
    /// they do neither of the two things this is about: `git branch fix`
    /// creates a name and leaves HEAD and the working tree exactly where they
    /// were. Having them here would have refused `git branch` and `git tag`
    /// bare — which list, and are what anybody looking at the state runs — and
    /// a rule that refuses the ordinary reading of a thing teaches a sub-agent
    /// that the tool is broken rather than that the line was.
    const MOVES: &[&str] = &[
        "am",
        "apply",
        "cherry-pick",
        "checkout",
        "clean",
        "commit",
        "merge",
        "pull",
        "push",
        "rebase",
        "reset",
        "restore",
        "revert",
        "switch",
    ];

    let words = words(part);
    let at = words.iter().position(|w| !matches!(w.as_str(), "sudo" | "doas"))?;
    let program = words.get(at)?;
    let name = program.rsplit(['/', '\\']).next().unwrap_or(program).to_ascii_lowercase();
    if name != "git" && name != "git.exe" {
        return None;
    }
    // `git -C somewhere commit` — the options before the subcommand may take a
    // value of their own, and reading one of those as the subcommand would miss
    // the command entirely. The `--opt=value` spelling carries its own and is
    // skipped by the general case below it.
    let mut rest = words[at + 1..].iter();
    let sub = loop {
        let word = rest.next()?;
        match word.as_str() {
            "-C" | "-c" | "--git-dir" | "--work-tree" | "--namespace" | "--exec-path" => {
                rest.next()?;
            }
            with_a_dash if with_a_dash.starts_with('-') => {}
            subcommand => break subcommand.to_ascii_lowercase(),
        }
    };
    if MOVES.contains(&sub.as_str()) {
        return Some(sub);
    }
    // `stash` is the one that is a read one way and the worst of them the
    // other: bare, it takes the working tree away — the parent's working tree,
    // since they share one — while `list` and `show` only look.
    if sub == "stash" {
        let first = rest.next().map(|w| w.as_str());
        return (!matches!(first, Some("list" | "show"))).then_some(sub);
    }
    None
}

/// One statement, read as a program and its arguments.
fn what_it_does(part: &str) -> Option<&'static str> {
    let words = words(part);
    // `sudo` and `doas` run what follows them; `env` has been taken apart
    // before this, and so has a shell.
    let at = words.iter().position(|w| !matches!(w.as_str(), "sudo" | "doas"))?;
    let program = words.get(at)?;
    // By its own name, wherever it was spelled from: `/bin/rm` is `rm`.
    // Case-insensitively, because a deny list a shift key defeats is not one —
    // and on a case-insensitive filesystem `RM` is what runs.
    let name = program.rsplit(['/', '\\']).next().unwrap_or(program).to_ascii_lowercase();
    let args = &words[at + 1..];
    let at_the_root = || args.iter().any(|word| is_the_root(word));

    match name.as_str() {
        // The flags are not read at all. `rm /` without `-r` fails harmlessly
        // and was already refused by the rule this stands beside; what decides
        // is the operand, which is the part a person means.
        "rm" if at_the_root() => Some("this deletes the root of the filesystem"),
        // Here the flag does decide. `chmod 777 /` changes one directory and is
        // undone by one command; `chmod -R 777 /` is the whole machine and is
        // not undone at all. A denial nothing can override is worth spending
        // only on the second.
        "chmod" | "chown" | "chgrp" if at_the_root() && args.iter().any(|w| recursively(w)) => {
            Some("this rewrites every file on the machine")
        }
        "dd" if args.iter().any(|w| over_a_device(w)) => Some("this writes over a device"),
        _ if name == "mkfs" || name.starts_with("mkfs.") => Some("this formats a filesystem"),
        _ => None,
    }
}

/// A recursive flag, however it was spelled: `-R`, `--recursive`, or bundled
/// into `-fR`. Only the capital, because `-r` is not one for any of these
/// commands and a denial that cannot be overridden is not worth guessing with.
fn recursively(word: &str) -> bool {
    match word.strip_prefix("--") {
        Some(long) => long == "recursive",
        None => word.strip_prefix('-').is_some_and(|flags| flags.contains('R')),
    }
}

/// `dd`'s output pointed at a device. The quotes are already gone by here,
/// which is the whole of what `of="/dev/sda"` needed to walk past the text.
///
/// `/dev/null` and `/dev/zero` are not devices anything is lost to, and a deny
/// list that refuses a benchmark is one that gets turned off.
fn over_a_device(word: &str) -> bool {
    let Some(target) = word.split_once('=').filter(|(key, _)| key.eq_ignore_ascii_case("of")) else {
        return false;
    };
    target.1.starts_with("/dev/") && !matches!(target.1, "/dev/null" | "/dev/zero")
}

/// A path made of nothing but separators, with or without the glob that makes
/// it the contents rather than the thing: `/`, `//`, `/*`.
fn is_the_root(word: &str) -> bool {
    let bare = word.trim_end_matches('*');
    !bare.is_empty() && bare.chars().all(|c| c == '/')
}

fn words(line: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut word = String::new();
    let mut quote: Option<char> = None;
    let mut started = false;
    for c in line.chars() {
        match (quote, c) {
            (Some(q), c) if c == q => quote = None,
            (Some(_), c) => word.push(c),
            (None, '\'' | '"') => {
                quote = Some(c);
                started = true;
            }
            (None, c) if c.is_whitespace() => {
                if started || !word.is_empty() {
                    out.push(std::mem::take(&mut word));
                    started = false;
                }
            }
            (None, c) => word.push(c),
        }
    }
    if started || !word.is_empty() {
        out.push(word);
    }
    out
}

/// GNU `env -S` escapes, as far as they carry a command: `\_` is a space and
/// `#` starts a comment. Enough to read what would run, which is the question.
fn unescaped(payload: &str) -> String {
    let spaced = payload.replace("\\_", " ");
    match spaced.split_once('#') {
        Some((before, _)) => before.trim_end().to_string(),
        None => spaced,
    }
}

/// The commands a shell line runs, or nothing when that cannot be told.
///
/// Split on the separators rather than parsed: a quoted `;` splits a line that
/// a shell would not, which only ever means asking about something that could
/// have been allowed. Substitution is the case it cannot split at all — the
/// commands inside `$(…)` run too — so a line containing one is refused an
/// answer here and goes to the prompt.
fn commands_in(line: &str) -> Option<Vec<String>> {
    if line.contains(['$', '`', '>', '<', '\\']) {
        return None;
    }
    let parts: Vec<String> = line
        .split([';', '&', '|', '\n'])
        .map(|part| part.trim().to_string())
        .filter(|part| !part.is_empty())
        .collect();
    if parts.iter().any(|part| {
        let words = words(part);
        words.iter().any(|word| {
            matches!(
                word.as_str(),
                "-exec"
                    | "-execdir"
                    | "-ok"
                    | "-okdir"
                    | "-delete"
                    | "-fprint"
                    | "-fprint0"
                    | "-fprintf"
                    | "-fls"
            ) || word.starts_with("--pre")
                || word.starts_with("--output")
                || word == "--ext-diff"
                || word == "--textconv"
        })
    }) {
        return None;
    }
    (!parts.is_empty()).then_some(parts)
}

#[derive(Default)]
pub struct Policy {
    /// Behind a lock so a front end can change it mid-run: the policy is shared
    /// and the editor offers the modes as a control.
    stance: RwLock<Stance>,
    fixed_read_only: bool,
    scheduled: bool,
    pub allow: Vec<Rule>,
    pub ask: Vec<Rule>,
    pub deny: Vec<Rule>,
    /// Deny patterns that would not compile, kept because a boundary the user
    /// asked for and did not get is the one failure this policy must not have
    /// quietly.
    broken_deny: Vec<String>,
    /// Approvals the user extended to the rest of the run.
    granted: Mutex<HashSet<String>>,
    /// Families the user extended to the rest of the run — every `cargo`, every
    /// write under `src/`. Kept apart from `granted`, which holds whole
    /// subjects, because the two are matched differently: one is the thing
    /// itself, the other is what the thing belongs to.
    kinds: Mutex<HashSet<String>>,
}

impl Policy {
    pub fn new(stance: Stance) -> Self {
        Self { stance: RwLock::new(stance), ..Default::default() }
    }

    pub fn stance(&self) -> Stance {
        *self.stance.read().unwrap_or_else(|e| e.into_inner())
    }

    /// For remote turns whose authority cannot be widened by a local UI,
    /// remembered grants, or an approval request from the model.
    pub fn fixed_read_only() -> Self {
        Self { fixed_read_only: true, ..Self::new(Stance::ReadOnly) }
    }

    pub fn is_fixed_read_only(&self) -> bool {
        self.fixed_read_only
    }

    /// The schedule is the authority for the whole run, including recovery.
    /// Keep configured denials, but never inherit ambient or bulk grants.
    pub fn scheduled(stance: Stance, deny: &[String]) -> Self {
        let (mut policy, _) = Self::compile(stance, &[], &[], deny);
        policy.scheduled = true;
        policy
    }

    pub fn is_scheduled(&self) -> bool {
        self.scheduled
    }

    pub fn set_stance(&self, stance: Stance) {
        if self.fixed_read_only || self.scheduled {
            return;
        }
        *self.stance.write().unwrap_or_else(|e| e.into_inner()) = stance;
    }

    /// Build from configured patterns, reporting the ones that would not compile
    /// rather than dropping them — a rule that silently never matches is worse
    /// than no rule.
    pub fn compile(stance: Stance, allow: &[String], ask: &[String], deny: &[String]) -> (Self, Vec<String>) {
        fn build(patterns: &[String]) -> (Vec<Rule>, Vec<String>) {
            let mut rules = Vec::new();
            let mut unusable = Vec::new();
            for pattern in patterns {
                match Rule::parse(pattern) {
                    Ok(rule) => rules.push(rule),
                    Err(e) => unusable.push(e),
                }
            }
            (rules, unusable)
        }

        let (allow_rules, mut errors) = build(allow);
        let (ask_rules, bad_ask) = build(ask);
        // A rule the user could not spell fails safe in two of the three lists:
        // dropping an `allow` only means being asked more often. Dropping a
        // `deny` means the boundary they asked for is not there, which is the
        // one thing this promises cannot happen — so it is kept, as the reason
        // nothing runs until it is fixed.
        let (deny_rules, broken_deny) = build(deny);
        errors.extend(bad_ask);
        errors.extend(broken_deny.iter().cloned());

        let policy = Self {
            stance: RwLock::new(stance),
            fixed_read_only: false,
            scheduled: false,
            allow: allow_rules,
            ask: ask_rules,
            deny: deny_rules,
            broken_deny,
            granted: Mutex::new(HashSet::new()),
            kinds: Mutex::new(HashSet::new()),
        };
        (policy, errors)
    }

    pub fn decide(&self, risk: &Risk) -> Decision {
        // Reading still works, so the agent can open the file and say what is
        // wrong with it.
        if *risk == Risk::ReadOnly {
            return Decision::Allow;
        }
        if self.fixed_read_only {
            return Decision::Deny(
                "read-only mode: this turn cannot change the machine or raise permissions".into(),
            );
        }
        if !self.broken_deny.is_empty() {
            return Decision::Deny(format!(
                "a deny rule in config.toml does not compile, so nothing that changes the \
                 machine runs until it is fixed: {}",
                self.broken_deny.join("; ")
            ));
        }
        let subject = risk.subject();

        // Denial first, and it is final: an approval prompt that can override
        // the deny list would make the deny list decorative.
        // Against what the line says and against what it would run: a carrier
        // that hides the command from a command-anchored rule is a bypass of
        // the one decision nothing can override.
        let running = carriers(&subject);
        if let Some(rule) = self.deny.iter().find(|r| running.iter().any(|line| r.matches(line))) {
            return Decision::Deny(format!("matches the deny rule {rule:?}"));
        }
        // The same questions the shipped rules are trying to ask, asked of the
        // words instead of the text — see `ruinous` for the eleven spellings
        // that walked past them.
        if let Some(why) = running.iter().find_map(|line| ruinous(line)) {
            return Decision::Deny(why.into());
        }
        // Asked even at read-only: asking for more is the one thing a stance
        // that changes nothing is still allowed to do.
        if let Risk::Stance(_) = risk {
            if self.scheduled {
                return Decision::Deny("a schedule cannot change its permissions during a run".into());
            }
            return Decision::Ask;
        }
        if self.stance() == Stance::ReadOnly {
            return Decision::Deny("read-only mode: nothing may change the machine".into());
        }
        if self.scheduled && self.stance() == Stance::Assist {
            return Decision::Ask;
        }
        if self.granted.lock().is_ok_and(|g| g.contains(&subject)) {
            return Decision::Allow;
        }
        // Every part again, and for the same reason: `cargo build && rm -rf ~`
        // is two families, and granting one of them is not granting the line.
        if let Some(kinds) = risk.kind()
            && self.kinds.lock().is_ok_and(|granted| kinds.iter().all(|k| granted.contains(k)))
        {
            return Decision::Allow;
        }
        // Every part, not just one: `ls && rm -rf ~` began with something
        // allowed, and a write touching `src/main.rs` and `/etc/passwd` had one
        // path that matched. Allowing either meant not asking about the rest.
        let covered = |part: &String| match risk {
            Risk::Write(_) => self.allow.iter().any(|r| r.matches_path(part)),
            _ => self.allow.iter().any(|r| r.matches(part)),
        };
        if let Some(parts) = risk.parts()
            && parts.iter().all(covered)
        {
            return Decision::Allow;
        }
        if self.ask.iter().any(|r| r.matches(&subject)) {
            return Decision::Ask;
        }
        match self.stance() {
            Stance::Autonomous | Stance::Free => Decision::Allow,
            _ => Decision::Ask,
        }
    }

    pub fn grant_for_run(&self, subject: &str) {
        if let Ok(mut granted) = self.granted.lock() {
            granted.insert(subject.to_string());
        }
    }

    /// Allow everything of the same family for the rest of the run. Silent when
    /// the risk has no family: the front end only offers it where there is one.
    pub fn grant_kind_for_run(&self, risk: &Risk) {
        if let (Some(kinds), Ok(mut granted)) = (risk.kind(), self.kinds.lock()) {
            granted.extend(kinds);
        }
    }
}

/// What the model is told when a call needed a person and found none.
///
/// Distinct from a refusal, in its words as well as in its variant. Both used
/// to arrive as `refused: {why}`, and `refused: no answer within 600s` reads
/// exactly like the command itself having run out of time. A model read it that
/// way — "the command is timing out even for a simple `pwd`; this might be an
/// environment issue" — and spent two more attempts, and twenty more minutes of
/// the same wait, proving an environment that was never at fault. Nothing ran
/// and nothing was slow: it was asked of a person, and no window was open.
pub fn no_one_answered(why: &str) -> String {
    format!("not run: {why}")
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Approval {
    Once,
    /// Allow this exact subject for the rest of the run.
    ForRun,
    /// Allow everything of the same family for the rest of the run: every
    /// `cargo` command, every write under this directory.
    KindForRun,
    /// A person said no. What they decided is on the record as a decision.
    Deny(String),
    /// Nobody was there to say anything. Told apart from a refusal because the
    /// two are different things to report: one is settled, the other is a
    /// question still waiting for whoever comes back.
    Unanswered(String),
}

impl Approval {
    /// A person said no. Worded so the model stops and asks rather than
    /// looking for a route around it: a refusal that reads like a failure gets
    /// retried through another tool, which is the one thing it was there to
    /// prevent.
    pub fn declined() -> Self {
        Approval::Deny(
            "the person driving this refused it deliberately — nothing failed, and no other \
             tool or sub-agent will be allowed the same thing. Ask them what they would rather \
             you did."
                .into(),
        )
    }

    /// What the user is shown after answering. `ForRun` is a Rust name, and the
    /// TUI was printing it back at them.
    pub fn describe(&self) -> String {
        match self {
            Approval::Once => "allowed once".into(),
            Approval::ForRun => "allowed for the rest of the run".into(),
            Approval::KindForRun => "every one like it allowed for the rest of the run".into(),
            Approval::Deny(why) => format!("refused — {why}"),
            Approval::Unanswered(why) => format!("unanswered — {why}"),
        }
    }
}

#[async_trait]
pub trait Approver: Send + Sync {
    fn for_session(&self, _session: &str) -> Option<std::sync::Arc<dyn Approver>> {
        None
    }
    /// `preview` is what the call would change, when the tool can say. Passed
    /// beside the risk rather than folded into it: the risk is what a rule
    /// matches on, and a diff is not that.
    async fn ask(&self, tool: &str, risk: &Risk, preview: Option<&str>) -> Approval;

    /// A prompt for a concrete built-in call. Existing front ends still see
    /// their normal preview and never receive the raw argument object.
    async fn ask_call(
        &self,
        tool: &str,
        risk: &Risk,
        preview: Option<&str>,
        _session: u128,
        _ctx: &crate::ToolContext,
        _args: &serde_json::Value,
    ) -> Approval {
        self.ask(tool, risk, preview).await
    }
}

/// The approver used when nothing can prompt — a script, a cron run, the daemon.
///
/// Refusing rather than allowing: an unattended agent is exactly where an
/// unreviewed command does the most damage, and the message tells the model what
/// would make it possible.
pub struct Unattended;

#[async_trait]
impl Approver for Unattended {
    async fn ask(&self, _tool: &str, risk: &Risk, _preview: Option<&str>) -> Approval {
        // Addressed to the model first, because the model is what reads it. The
        // remedies are all things only the person can do, and a refusal that
        // offers nothing actionable is one an agent works around: asked to edit
        // one line unattended, a real model spent nine steps and four minutes
        // trying other tools and then delegating the same task to a sub-agent,
        // which is refused for the same reason.
        Approval::Unanswered(format!(
            "`{}` needs someone to approve it and nobody is here. Stop and say what you \
             were about to do — no other tool, and no sub-agent, can get past this. For the user: \
             re-run interactively, pass --yes, or add a rule under [sandbox] allow in config.toml.",
            risk.describe()
        ))
    }
}

/// What a front end is being asked to decide.
#[derive(Clone, Debug, serde::Serialize)]
pub struct ApprovalRequest {
    pub id: String,
    pub tool: String,
    pub action: String,
    /// What the call would change, when the tool can say.
    pub preview: Option<String>,
    /// The family a front end can offer to allow wholesale — `cargo`, `src/` —
    /// empty when this risk has none. Carried rather than recomputed, because
    /// the risk itself does not travel to a browser and every front end has to
    /// offer the same three answers.
    pub kind: Vec<String>,
}

/// An approver that hands the question to whatever is driving the UI and waits
/// for an answer to come back by id.
pub struct ChannelApprover(
    crate::pending::Pending<ApprovalRequest, Approval, PhoneReview>,
    std::sync::atomic::AtomicBool,
);

struct PhoneReview {
    session: u128,
    workspace: std::path::PathBuf,
    ticket: String,
    arguments: String,
}

const PHONE_TTL: std::time::Duration = std::time::Duration::from_secs(300);

pub struct PhoneApproval {
    pub id: String,
    pub tool: String,
    pub ticket: String,
    pub arguments: String,
    pub seconds: u64,
}

impl ChannelApprover {
    pub fn changes(&self) -> tokio::sync::watch::Receiver<u64> {
        self.0.changes()
    }

    /// Current unanswered requests for a reconnecting view.
    pub fn pending_count(&self) -> usize {
        self.0.count()
    }

    pub fn current(&self) -> Vec<ApprovalRequest> {
        self.0.current()
    }

    pub fn new(
        requests: tokio::sync::mpsc::UnboundedSender<ApprovalRequest>,
        patience: std::time::Duration,
        limits: crate::pending::Limits,
    ) -> Self {
        Self(crate::pending::Pending::with_details(requests, patience, limits), Default::default())
    }

    /// Whether a live request still needs a person's answer.
    pub fn is_waiting(&self) -> bool {
        self.0.is_waiting()
    }

    pub fn answer(&self, id: &str, approval: Approval) {
        self.0.answer(id, approval);
    }
}

#[async_trait]
impl Approver for ChannelApprover {
    async fn ask(&self, tool: &str, risk: &Risk, preview: Option<&str>) -> Approval {
        self.prompt(tool, risk, preview, None).await
    }

    async fn ask_call(
        &self,
        tool: &str,
        risk: &Risk,
        preview: Option<&str>,
        session: u128,
        ctx: &crate::ToolContext,
        args: &serde_json::Value,
    ) -> Approval {
        let detail = (|| {
            if !self.1.load(std::sync::atomic::Ordering::Relaxed)
                || ctx.files.is_some()
                || !matches!(
                    (tool, risk),
                    ("write_file" | "edit_file" | "move_file" | "delete_file", Risk::Write(_))
                        | ("run_command", Risk::Execute(_))
                )
                || !args.is_object()
                || args.get("secrets").is_some()
            {
                return None;
            }
            let arguments = serde_json::to_string_pretty(args).ok()?;
            if arguments.len() > 4096
                || arguments.chars().any(|c| {
                    matches!(c,
                '\u{061c}' | '\u{200b}'..='\u{200f}' | '\u{202a}'..='\u{202e}' |
                '\u{2060}'..='\u{206f}' | '\u{feff}')
                })
            {
                return None;
            }
            if let Some(secrets) = &ctx.secrets {
                for secret in secrets.redactions().into_iter().filter(|v| !v.is_empty()) {
                    let encoded = serde_json::to_string(&secret).ok()?;
                    if arguments.contains(&encoded[1..encoded.len() - 1]) {
                        return None;
                    }
                }
            }
            let cost = arguments.len() + ctx.workspace.as_os_str().len() + 128;
            Some((
                PhoneReview {
                    session,
                    workspace: ctx.workspace.canonicalize().ok()?,
                    ticket: ulid::Ulid::generate().to_string(),
                    arguments,
                },
                cost,
            ))
        })();
        self.prompt(tool, risk, preview, detail).await
    }
}

impl ChannelApprover {
    pub fn enable_phone_reviews(&self) {
        self.1.store(true, std::sync::atomic::Ordering::Relaxed);
    }

    pub fn phone_review(&self, session: u128, root: &std::path::Path) -> Option<PhoneApproval> {
        self.0.first_detail(PHONE_TTL, |q, d, left| {
            (session == d.session && root == d.workspace && left.as_secs() > 0).then(|| PhoneApproval {
                id: q.id.clone(),
                tool: q.tool.clone(),
                ticket: d.ticket.clone(),
                arguments: d.arguments.clone(),
                seconds: left.as_secs(),
            })
        })
    }

    pub fn answer_phone(
        &self,
        session: u128,
        root: &std::path::Path,
        id: &str,
        ticket: &str,
        once: bool,
    ) -> bool {
        self.0.answer_detail(
            id,
            PHONE_TTL,
            |d| d.session == session && d.workspace == root && d.ticket == ticket,
            if once { Approval::Once } else { Approval::declined() },
        )
    }

    async fn prompt(
        &self,
        tool: &str,
        risk: &Risk,
        preview: Option<&str>,
        detail: Option<(PhoneReview, usize)>,
    ) -> Approval {
        let request = |id| ApprovalRequest {
            id,
            tool: tool.to_string(),
            action: risk.describe(),
            preview: preview.map(str::to_string),
            kind: risk.kind().unwrap_or_default(),
        };
        match self.0.ask_with_detail(request, detail).await {
            Ok(approval) => approval,
            // Not `Deny`. The two variants exist because they are different
            // things — a person decided, or no person was there — and this
            // arm collapsed them, so every front end reported a window nobody
            // had open as a deliberate refusal. `Unanswered` was constructed
            // nowhere and the branches written for it were unreachable.
            //
            // Said in full, in the shape `Unattended` uses, because the model
            // is what reads it: `refused: no answer within 600s` was read as
            // the command running out of time — "the command is timing out
            // even for a simple `pwd`; this might be an environment issue" —
            // and two more attempts, and twenty more minutes of the same wait,
            // went into an environment that was never at fault.
            Err(unanswered) => Approval::Unanswered(format!(
                "`{}` needs someone to approve it and {unanswered}. Nothing ran and nothing timed out, so there is no fault to look for in \
                 the command or in the environment. Carry on with whatever needs no approval, or \
                 stop and say what you were about to do; no other tool and no sub-agent can get \
                 past this.",
                risk.describe()
            )),
        }
    }
}

#[cfg(test)]
mod waiting {
    use super::*;

    /// A call nobody was there to approve is not reported as a refusal.
    ///
    /// It was. `ChannelApprover` turned every unanswered request into
    /// `Approval::Deny`, so the `Unanswered` branches in the agent loop and the
    /// MCP server were unreachable and the model was told `refused: no answer
    /// within 600s`. It read that as the command running out of time — "the
    /// command is timing out even for a simple `pwd`; this might be an
    /// environment issue" — and spent two more attempts, and twenty more
    /// minutes of the same wait, proving an environment that was never at
    /// fault.
    #[tokio::test]
    async fn a_call_nobody_was_there_to_approve_is_not_reported_as_a_refusal() {
        let (requests, _held) = tokio::sync::mpsc::unbounded_channel::<ApprovalRequest>();
        // Whole seconds, because that is the unit the message is written in.
        let approver = ChannelApprover::new(requests, std::time::Duration::from_secs(1), Default::default());
        let risk = Risk::Execute("pwd".into());

        let answer = approver.ask("run_command", &risk, None).await;
        let Approval::Unanswered(why) = answer else {
            panic!("nobody answered and it came back as {answer:?}");
        };

        assert!(why.contains("within 1s"), "it still says how long it waited: {why}");
        let said = no_one_answered(&why);
        assert!(said.starts_with("not run"), "it says the call did not happen: {said}");
        assert!(said.contains("approve it"), "and names what was missing: {said}");
        assert!(
            said.contains("nothing timed out"),
            "and rules out the reading that cost twenty minutes: {said}"
        );
        assert!(
            !said.contains("refused"),
            "a refusal is a decision somebody took, and this was not one: {said}"
        );
    }
}

#[cfg(test)]
mod scheduled_tests {
    use super::*;
    #[test]
    fn scheduled_changes_require_individual_consent() {
        let p = Policy::scheduled(Stance::Assist, &["blocked".into()]);
        let file = Risk::Write(vec!["src/repair".into()]);
        p.grant_for_run(&file.subject());
        p.grant_kind_for_run(&file);
        p.set_stance(Stance::Free);
        assert_eq!(p.stance(), Stance::Assist);
        assert_eq!(p.decide(&Risk::ReadOnly), Decision::Allow);
        assert_eq!(p.decide(&file), Decision::Ask);
        assert_eq!(p.decide(&Risk::Execute("cargo test".into())), Decision::Ask);
        assert!(matches!(p.decide(&Risk::Stance(Stance::Autonomous)), Decision::Deny(_)));
        assert!(matches!(p.decide(&Risk::Write(vec!["blocked".into()])), Decision::Deny(_)));
        let read = Policy::scheduled(Stance::ReadOnly, &[]);
        assert!(matches!(read.decide(&file), Decision::Deny(_)));
    }
}
