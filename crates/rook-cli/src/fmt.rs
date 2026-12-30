//! Output formatting shared by the commands.

use unicode_segmentation::UnicodeSegmentation;

pub(crate) fn input_allocation(a: &rook_core::context::InputAllocation) -> String {
    format!(
        "Input estimate · instructions {} · schemas {} · task and guidance {} · overhead {}\n\
         Memory {} · results {} · history {} · output reserve {} of {}\n\
         Soft targets · memory {} · results {} · history {}",
        a.instructions,
        a.schemas,
        a.task,
        a.overhead,
        a.memory,
        a.results,
        a.history,
        a.reserve_output,
        a.window,
        a.targets.memory,
        a.targets.results,
        a.targets.history
    )
}

pub(crate) fn recall_budget(b: &rook_core::context::RecallBudget) -> String {
    format!(
        "Automatic memory ~{} of {} tokens · window {} · output reserve {} · compact at {}\n\
         Before memory ~{} message tokens · {} native schema tokens · {} overhead",
        b.included,
        b.allowance,
        b.window,
        b.reserve_output,
        b.threshold,
        b.messages,
        b.native_schemas,
        b.overhead
    )
}

fn columns(text: &str) -> usize {
    ratatui::text::Line::raw(text).width()
}

/// Keep a catalog description on one line and within its cell budget. A scalar
/// boundary can still split an accent or an emoji sequence into another symbol.
pub fn preview(text: &str, width: usize) -> String {
    if width == 0 {
        return String::new();
    }
    // A column bound alone does not bound combining marks in one grapheme.
    // Stop while copying rather than normalizing an entire long description.
    const MAX_BYTES: usize = 4096;
    let mut output = String::new();
    let mut used = 0;
    let graphemes =
        text.split_whitespace().flat_map(|word| std::iter::once(" ").chain(word.graphemes(true))).skip(1);
    for grapheme in graphemes {
        let cells = columns(grapheme);
        if cells > width.saturating_sub(used) || grapheme.len() > MAX_BYTES.saturating_sub(output.len()) {
            while !output.is_empty()
                && (columns(&output) >= width || output.len() > MAX_BYTES - '…'.len_utf8())
            {
                let boundary = output.grapheme_indices(true).next_back().map_or(0, |(at, _)| at);
                output.truncate(boundary);
            }
            output.push('…');
            return output;
        }
        output.push_str(grapheme);
        used += cells;
    }
    output
}

pub fn bytes(n: u64) -> String {
    const UNITS: [&str; 6] = ["B", "KiB", "MiB", "GiB", "TiB", "PiB"];
    let mut v = n as f64;
    let mut i = 0;
    while v >= 1024.0 && i < UNITS.len() - 1 {
        v /= 1024.0;
        i += 1;
    }
    if i == 0 { format!("{n} B") } else { format!("{v:.1} {}", UNITS[i]) }
}

/// Unix seconds as a local-ish `YYYY-MM-DD HH:MM` stamp.
///
/// Hand-rolled civil-from-days rather than a date crate: this is the only place
/// the binary needs calendar arithmetic, and it is not worth a dependency plus
/// a timezone database on four platforms.
pub fn timestamp(unix: i64) -> String {
    let days = unix.div_euclid(86_400);
    let secs = unix.rem_euclid(86_400);
    let (y, m, d) = civil_from_days(days);
    format!("{y:04}-{m:02}-{d:02} {:02}:{:02}", secs / 3600, (secs % 3600) / 60)
}

pub fn ago(unix: i64) -> String {
    let delta = rook_store::now_unix() - unix;
    match delta {
        d if d < 0 => "in the future".into(),
        d if d < 60 => format!("{d}s ago"),
        d if d < 3600 => format!("{}m ago", d / 60),
        d if d < 86_400 => format!("{}h ago", d / 3600),
        d if d < 86_400 * 60 => format!("{}d ago", d / 86_400),
        d => format!("{}mo ago", d / (86_400 * 30)),
    }
}

/// Howard Hinnant's civil_from_days.
fn civil_from_days(z: i64) -> (i64, u32, u32) {
    let z = z + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    (if m <= 2 { y + 1 } else { y }, m, d)
}

/// Render rows as an aligned table.
pub fn table(headers: &[&str], rows: &[Vec<String>]) -> String {
    let mut widths: Vec<usize> = headers.iter().map(|h| columns(h)).collect();
    for row in rows {
        for (i, cell) in row.iter().enumerate() {
            if i < widths.len() {
                widths[i] = widths[i].max(columns(cell));
            }
        }
    }
    let mut out = String::new();
    for (i, h) in headers.iter().enumerate() {
        out.push_str(&pad(h, widths[i]));
        if i + 1 < headers.len() {
            out.push_str("  ");
        }
    }
    out.push('\n');
    out.push_str(&"─".repeat(widths.iter().sum::<usize>() + 2 * headers.len().saturating_sub(1)));
    out.push('\n');
    for row in rows {
        for (i, cell) in row.iter().enumerate() {
            if i >= widths.len() {
                continue;
            }
            out.push_str(&pad(cell, widths[i]));
            if i + 1 < row.len() {
                out.push_str("  ");
            }
        }
        out.push('\n');
    }
    out
}

fn pad(s: &str, width: usize) -> String {
    let len = columns(s);
    if len >= width { s.to_string() } else { format!("{s}{}", " ".repeat(width - len)) }
}

/// A one-line proportional bar, for the storage breakdown.
pub fn bar(value: u64, max: u64, width: usize) -> String {
    if max == 0 {
        return " ".repeat(width);
    }
    let filled = ((value as f64 / max as f64) * width as f64).round() as usize;
    format!("{}{}", "█".repeat(filled.min(width)), "·".repeat(width.saturating_sub(filled)))
}

/// Where a search hit came from, in one column.
///
/// A hit in something said belongs to a session and a sequence number; one in a
/// captured file belongs to the capture and the path, and a checkpoint someone
/// made by hand has no session at all.
pub fn hit_where(hit: &rook_core::search::Hit) -> String {
    match (&hit.file, hit.session.is_empty()) {
        (Some(path), true) => format!("{}:{path}", hit.title),
        (Some(path), false) => format!("{}:{path}", &hit.session[..12]),
        (None, _) => format!("{}  #{:<4}", &hit.session[..12], hit.seq),
    }
}

/// `12s`, `4m10s` — the two units a person waiting reads, and no more.
///
/// Here rather than in the TUI because a call that took a while says so in
/// every front end now, and two formatters for one question drift.
pub fn elapsed(since: std::time::Duration) -> String {
    let seconds = since.as_secs();
    match seconds < 60 {
        true => format!("{seconds}s"),
        false => format!("{}m{:02}s", seconds / 60, seconds % 60),
    }
}

/// A turn's tool calls as a terminal reads them: announced when they start,
/// marked when they finish.
///
/// The mark used to go wherever the cursor was, which is right only while calls
/// run one at a time. A turn that lists a directory and reads a file announces
/// both before either finishes, and the two ticks landed on the end of the
/// second line and on a line of their own — so the read was reported as
/// finished twice and the listing not at all. What the mark belongs to is a
/// queue question, which `rook_core::calls::Running` answers for every front
/// end; what a terminal can do about it is this: append when the call's own
/// line is still the last thing written, and name the call again when it is
/// not.
///
/// Not "when only one is running": a call can be alone and still not be the
/// last line, because another finished under it.
#[derive(Debug, Default)]
pub struct Calls {
    running: rook_core::calls::Running,
    /// The announcement whose line is still the last thing written.
    announced: Option<String>,
    /// Whether what was written last left the line unterminated.
    open: bool,
}

impl Calls {
    /// Text from the model. It writes itself; what this needs to know is that
    /// no call's line is the current one any more.
    pub fn said(&mut self, text: &str) {
        self.announced = None;
        self.open = !text.ends_with('\n');
    }

    pub fn started(&mut self, name: &str, doing: &str) -> String {
        let line = format!("{}  · {doing}", if self.open { "\n" } else { "" });
        self.running.started(name, doing);
        self.announced = Some(doing.to_string());
        self.open = true;
        line
    }

    /// A call that is taking a while, saying what it is doing while it does.
    ///
    /// The CLI showed none of this. A long command and a wedged one are the
    /// same await from outside, and the tool is the only thing that knows which
    /// — `Progress::Working` is where it says so, and the TUI, the ACP server
    /// and the daemon all render it while `rook run` and `rook chat` dropped it
    /// into a catch-all arm. Twenty-five seconds of a silent command looked
    /// exactly like a hang, which is the one thing this was built to prevent.
    ///
    /// On its own line rather than rewritten in place, which is how the
    /// sub-agent lines beside it already read, and which survives being piped
    /// into a file: a carriage return is a terminal's trick and this output is
    /// not always going to one. The call's own line is no longer the last, so
    /// the mark that follows names what it belongs to.
    pub fn working(&mut self, said: &str) -> String {
        let line = format!("{}    {said}\n", if self.open { "\n" } else { "" });
        self.announced = None;
        self.open = false;
        line
    }

    pub fn finished(&mut self, name: &str, failed: bool) -> String {
        let (said, took) = self.running.finished(name);
        // A call worth having waited for says how long it was. `working…`
        // counts the turn rather than the call, so a minute spent inside one
        // command left no trace of itself once the command came back.
        let mark = match (failed, took) {
            (true, None) => "✗".to_string(),
            (false, None) => "✓".to_string(),
            (true, Some(took)) => format!("✗ {}", elapsed(took)),
            (false, Some(took)) => format!("✓ {}", elapsed(took)),
        };
        let line = match self.announced.as_deref() == Some(said.as_str()) {
            true => format!(" {mark}\n"),
            false => format!("{}  {mark} {said}\n", if self.open { "\n" } else { "" }),
        };
        self.announced = None;
        self.open = false;
        line
    }
}

/// What a person watching a turn sees while it is running.
///
/// One of these rather than one per command. `rook run` rendered a turn live
/// and `rook work` rendered nothing at all: an iteration printed its heading
/// and then, for however long the turn took, nothing — which is the one shape
/// that cannot be told from a hang, and on a local model one step is minutes.
/// The command built for runs measured in days was the one with no way to see
/// that anything was happening.
pub struct Watching {
    last_effort: Option<String>,
    out: std::io::Stdout,
    calls: Calls,
    /// For naming a call by what it is doing here rather than by its arguments.
    here: std::path::PathBuf,
    /// Under `--json` the one output is the object at the end, and a stream a
    /// person would watch only corrupts it.
    quiet: bool,
}

impl Watching {
    pub fn new(here: std::path::PathBuf, quiet: bool) -> Self {
        Self { out: std::io::stdout(), calls: Calls::default(), here, quiet, last_effort: None }
    }

    pub fn see(&mut self, progress: rook_core::agent::Progress<'_>) {
        use rook_core::agent::Progress;
        use std::io::Write;

        if self.quiet {
            return;
        }
        if matches!(progress, Progress::Turn { .. } | Progress::Step { .. } | Progress::FollowUp { .. }) {
            crate::notify::status(crate::notify::Status::Working);
        }
        let written = match progress {
            Progress::ExtensionUi(rook_proto::ChatEvent::Agent { text, .. }) if !text.is_empty() => {
                format!("\n{text}\n")
            }
            Progress::Delta(rook_llm::Delta::Effort(report)) => {
                let report = report.describe();
                if self.last_effort.as_ref() == Some(&report) {
                    return;
                }
                self.last_effort = Some(report.clone());
                format!("\n  {report}\n")
            }
            Progress::Delta(rook_llm::Delta::Text(text)) => {
                self.calls.said(text);
                text.to_string()
            }
            Progress::Delta(rook_llm::Delta::ToolCall(call)) => {
                let said = rook_core::calls::doing(&call.name, Some(&call.arguments), &self.here);
                self.calls.started(&call.name, &said)
            }
            Progress::Delegated { task, done, total } => format!("\n  [{done}/{total}] {task}\n"),
            Progress::Delegating { at, doing } => {
                format!("\n    {}\n", rook_core::calls::delegating(at, doing))
            }
            Progress::ToolDone { name, failed, .. } => self.calls.finished(name, failed),
            // What the tool knows and nobody else does: how long it has been
            // running and how long since it printed. A quarter of a minute of a
            // silent command reads as a hang otherwise.
            Progress::FollowUp { id } => format!("\nStarting follow-up {id}\n"),
            Progress::Working { said, .. } => self.calls.working(said),
            // The same, for the wait nothing else reports: the model has been
            // asked and has not begun to answer. A terminal has no line to
            // rewrite, so it gets one line every half minute — which is what
            // tells a cold prefill from a tunnel that has gone.
            Progress::Waiting { secs, patience } => {
                self.calls.working(&rook_core::calls::waiting(secs, patience))
            }
            Progress::ProviderWait { wait } => {
                self.calls.working(&wait.map_or("provider wait ended".into(), |wait| wait.describe()))
            }
            _ => String::new(),
        };
        if written.is_empty() {
            return;
        }
        let _ = write!(self.out, "{written}");
        let _ = self.out.flush();
    }
}

/// Cache hits only matter when there are any; a constant "0 cached" is noise.
pub fn cached(tokens: u32) -> String {
    if tokens == 0 { String::new() } else { format!(" ({tokens} cached)") }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A command that goes quiet says so, and the mark still finds its call.
    ///
    /// The CLI rendered none of this: `Progress::Working` fell into a catch-all
    /// arm in both `rook run` and `rook chat`, while the TUI, the ACP server and
    /// the daemon all showed it. Twenty-five seconds of a silent `ping` looked
    /// exactly like a hang — the one thing the line exists to prevent — and it
    /// looked that way on every platform, which is what checking it on Windows
    /// turned up.
    #[test]
    fn a_command_that_goes_quiet_says_so_and_is_still_marked_by_name() {
        let mut calls = Calls::default();
        let mut screen = String::new();

        screen.push_str(&calls.started("run_command", "run ping -n 25 127.0.0.1"));
        screen.push_str(&calls.working("running 2s, quiet for 2s"));
        screen.push_str(&calls.working("running 7s, quiet for 7s"));
        screen.push_str(&calls.finished("run_command", false));

        let expected = concat!(
            "  · run ping -n 25 127.0.0.1\n",
            "    running 2s, quiet for 2s\n",
            "    running 7s, quiet for 7s\n",
            "  ✓ run ping -n 25 127.0.0.1\n",
        );
        assert_eq!(
            screen, expected,
            "the waiting is visible, and the mark names the call rather than landing on the last note"
        );
    }

    /// Two calls announced before either finishes. The mark used to go where
    /// the cursor was, so the listing's tick landed on the read's line and the
    /// read's tick on a line of its own — one call marked twice, the other not
    /// at all, and a stray ` ✓` under them both.
    #[test]
    fn a_mark_belongs_to_its_own_call_however_many_are_running() {
        let mut calls = Calls::default();
        let mut screen = String::new();
        screen.push_str("I'll look.");
        calls.said("I'll look.");

        screen.push_str(&calls.started("list_dir", "list ."));
        screen.push_str(&calls.started("read_file", "read service.toml"));
        screen.push_str(&calls.finished("list_dir", false));
        screen.push_str(&calls.finished("read_file", false));

        assert_eq!(
            screen, "I'll look.\n  · list .\n  · read service.toml\n  ✓ list .\n  ✓ read service.toml\n",
            "each call is announced once and marked once, by name"
        );
    }

    /// One at a time, which is most turns: the mark goes on the end of the line
    /// the call was announced on, and no line names it twice.
    #[test]
    fn a_call_that_is_the_only_one_running_is_marked_where_it_stands() {
        let mut calls = Calls::default();
        let mut screen = String::new();
        screen.push_str(&calls.started("read_file", "read a.rs"));
        screen.push_str(&calls.finished("read_file", false));
        screen.push_str(&calls.started("run_command", "run cargo test"));
        screen.push_str(&calls.finished("run_command", true));

        assert_eq!(screen, "  · read a.rs ✓\n  · run cargo test ✗\n", "and a failure says so");
    }

    /// A turn that sat on one command for a minute left no trace of it once the
    /// command came back: `working…` counts the turn, not the call. Whether a
    /// call is long enough to be worth a number is core's rule and is tested
    /// there; what this asks is that nothing is said before it is known, and
    /// that a fast call stays quiet.
    #[test]
    fn a_duration_is_claimed_only_once_there_is_one_worth_claiming() {
        let mut calls = Calls::default();
        assert_eq!(
            calls.started("run_command", "run cargo test"),
            "  · run cargo test",
            "the announcement is the work, and the call has not finished"
        );
        assert_eq!(calls.finished("run_command", false), " ✓\n", "and a fast one stays quiet");
    }
}
