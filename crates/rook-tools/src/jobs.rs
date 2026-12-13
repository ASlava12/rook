//! Commands that outlive the call that started them.
//!
//! `run_command` waits, caps and kills at a timeout, which is right for a build
//! and wrong for a server: a watch process or a dev server has no end, so the
//! only way to run one was not to. Here it is started, its output accumulates
//! between the same bounded ends, and the turn carries on.
//!
//! Owned by the front end rather than by a turn, for the reason the language
//! server pool is: a new `AgentLoop` is built per turn, and a registry built
//! there would kill everything in it between one turn and the next.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use tokio::io::AsyncReadExt;

use crate::{Result, ToolError};

/// What one background command has printed and whether it is still going.
#[derive(Clone, Debug, serde::Serialize)]
pub struct Job {
    pub id: String,
    pub command: String,
    pub started_at: i64,
    pub output: String,
    /// Captured output available independently of the in-memory head and tail.
    pub output_file: Option<String>,
    pub output_complete: bool,
    /// `None` while it runs.
    pub exit_code: Option<i32>,
    /// Seconds since it last printed anything, while it runs. `None` when it
    /// has printed nothing at all, or has finished.
    pub quiet_for_secs: Option<u64>,
    /// What to point a question at while it runs: on unix the process group,
    /// because the command is put in its own and so the number reaches the
    /// children too; on Windows the process id, which is all there is.
    ///
    /// Given out because the agent can ask the operating system things this
    /// code should not try to ask portably: what state the processes are in —
    /// an uninterruptible wait is almost always I/O that is not coming back,
    /// and a stopped process is one nobody meant to stop — whether any of them
    /// is using the processor, and where they are stuck. `ps`, `/proc` and
    /// `tasklist` answer that in three different spellings, none of which
    /// belongs in here; the number to ask about does.
    pub group: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub execution_environment: Option<serde_json::Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub processes_stopped: Option<bool>,
}

#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct Metadata {
    pub id: String,
    pub session: String,
    pub started_at: i64,
    pub exit_code: Option<i32>,
    pub quiet_for_secs: Option<u64>,
    pub processes_stopped: Option<bool>,
}
#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct Overview {
    pub jobs: Vec<Metadata>,
    pub omitted: usize,
    pub unassigned: usize,
}
fn rook_session(session: u128) -> String {
    // rook-tools cannot depend on the store; ULIDs have a canonical wire spelling.
    ulid::Ulid::from(session).to_string()
}

struct Running {
    redactions: Vec<String>,
    session: Option<u128>,
    pinned: bool,
    command: String,
    started_at: i64,
    /// Woken to stop it. The child lives in the task that reads it, so this is
    /// how anyone else reaches it — and it works where a process group is not a
    /// thing that can be signalled.
    stop: Arc<tokio::sync::Notify>,
    /// The same thing without waiting, for `Drop`, which cannot. A process
    /// group on unix and a job object on Windows, where there is no group.
    ///
    /// Shared with the task that owns the child rather than copied to it: on
    /// Windows the job has to be the one taken when the command started, so
    /// that what the command started since is inside it.
    group: Arc<crate::exec::Group>,
    printed: Arc<Mutex<Printed>>,
    spill: Option<Arc<Mutex<crate::exec::Spill>>>,
    exit: Arc<Mutex<Option<i32>>>,
    environment: Arc<Mutex<Option<Arc<crate::environments::Lease>>>>,
    environment_stopped: Arc<Mutex<Option<bool>>>,
    environment_description: Option<serde_json::Value>,
}

/// Every background command this front end started.
pub struct Jobs {
    registry: u64,
    retained: bool,
    scope: Option<u128>,
    secrets: Option<Arc<dyn crate::Secrets>>,
    running: Mutex<BTreeMap<String, Running>>,
    started: std::sync::atomic::AtomicU64,
    most: usize,
    /// Per job, so one runaway server cannot spend the memory of all of them.
    max_output_bytes: usize,
}

impl Jobs {
    pub fn new(most: usize, max_output_bytes: usize) -> Self {
        static NEXT_REGISTRY: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
        Self {
            registry: NEXT_REGISTRY.fetch_add(1, std::sync::atomic::Ordering::Relaxed),
            retained: false,
            scope: None,
            secrets: None,
            running: Mutex::new(BTreeMap::new()),
            started: std::sync::atomic::AtomicU64::new(0),
            most,
            max_output_bytes,
        }
    }

    /// Job identifiers in resumable sessions must not alias a command from
    /// before a host restart or eviction of an inactive registry.
    pub fn retained(most: usize, max_output_bytes: usize) -> Self {
        let mut jobs = Self::new(most, max_output_bytes);
        jobs.retained = true;
        jobs
    }

    /// A private delegated registry uses opaque IDs distinct from the parent's
    /// commands, so a frontend cannot accidentally address an unrelated job.
    pub fn scoped(
        most: usize,
        max_output_bytes: usize,
        session: u128,
        secrets: Arc<dyn crate::Secrets>,
    ) -> Self {
        let mut jobs = Self::new(most, max_output_bytes);
        jobs.scope = Some(session);
        jobs.secrets = Some(secrets);
        jobs
    }

    /// Start one and return its id.
    ///
    /// Refuses past the cap rather than evicting: what would be evicted is a
    /// process somebody is waiting on, and the message says which to stop.
    pub fn start(
        &self,
        command: &str,
        cwd: &std::path::Path,
        isolation: Option<&crate::isolate::Isolation>,
    ) -> Result<String> {
        self.start_captured(command, cwd, isolation, None)
    }

    pub(crate) fn start_captured(
        &self,
        command: &str,
        cwd: &std::path::Path,
        isolation: Option<&crate::isolate::Isolation>,
        spill: Option<crate::exec::Spill>,
    ) -> Result<String> {
        self.start_transport(command, cwd, isolation, spill, None, (None, Vec::new()))
    }
    pub(crate) fn start_transport(
        &self,
        command: &str,
        cwd: &std::path::Path,
        isolation: Option<&crate::isolate::Isolation>,
        spill: Option<crate::exec::Spill>,
        transport: Option<Arc<crate::environments::Transport>>,
        owner: (Option<u128>, Vec<String>),
    ) -> Result<String> {
        let mut running = self.running.lock().unwrap_or_else(|e| e.into_inner());
        // A finished job is kept so its output can still be read, and a turn
        // that starts a thousand short ones would otherwise keep all thousand.
        // Ids are zero-padded, so the map's own order is the order they started.
        let finished: Vec<String> =
            running.iter().filter(|(_, r)| r.finished() && !r.pinned).map(|(id, _)| id.clone()).collect();
        for id in finished.iter().rev().skip(self.most) {
            running.remove(id);
        }

        let live: Vec<&str> =
            running.iter().filter(|(_, r)| !r.finished()).map(|(id, _)| id.as_str()).collect();
        if live.len() >= self.most {
            return Err(ToolError::Invalid {
                tool: "run_command".into(),
                message: format!(
                    "{} background commands are already running, which is `[sandbox] \
                     max_background_jobs` — stop one first: {}",
                    live.len(),
                    live.join(", ")
                ),
            });
        }

        let (mut child, input) = crate::exec::spawn_shell_input(
            command,
            cwd,
            &[],
            isolation,
            transport.as_ref().and_then(|t| t.input.clone()),
        )?;
        let index = self.started.fetch_add(1, std::sync::atomic::Ordering::Relaxed) + 1;
        let id = match self.scope {
            Some(session) => format!("job-{session:032x}-{index:020}"),
            None if self.retained => format!("job-{}", ulid::Ulid::generate()),
            None => format!("job{index:03}"),
        };
        let printed = Arc::new(Mutex::new(Printed::default()));
        let exit = Arc::new(Mutex::new(None));
        let stop = Arc::new(tokio::sync::Notify::new());
        let group = Arc::new(crate::exec::Group::holding(child.id()));

        let (into, code, cap, stopped) = (printed.clone(), exit.clone(), self.max_output_bytes, stop.clone());
        let environment = Arc::new(Mutex::new(transport.as_ref().map(|t| t.lease.clone())));
        let remote = environment.clone();
        let environment_stopped = Arc::new(Mutex::new(transport.as_ref().map(|_| false)));
        let remote_stopped = environment_stopped.clone();
        let held = group.clone();
        let spill = spill.map(|s| Arc::new(Mutex::new(s)));
        let capture = spill.clone();
        tokio::spawn(async move {
            let _input = input;
            let mut out = child.stdout.take();
            let mut err = child.stderr.take();
            // Both together, for the reason `run_command` reads them together: a
            // command that fills the stderr pipe while stdout is drained blocks
            // on the write and never finishes either.
            let reading = async {
                tokio::join!(
                    drain(&mut out, &into, cap, capture.as_ref()),
                    drain(&mut err, &into, cap, capture.as_ref())
                );
            };
            tokio::select! {
                _ = async { reading.await; let _ = child.wait().await; } => {}
                _ = stopped.notified() => {
                    if let Some(lease)=remote.lock().unwrap_or_else(|e|e.into_inner()).take(){ *remote_stopped.lock().unwrap_or_else(|e|e.into_inner()) = Some(lease.stop()); }
                    crate::exec::kill_tree(&mut child, &held).await;
                }
            }
            let mut status = child.wait().await.ok().and_then(|s| s.code()).unwrap_or(-1);
            let lease = remote.lock().unwrap_or_else(|e| e.into_inner()).clone();
            if let Some(lease) = lease {
                let completing = lease.clone();
                let completed = tokio::task::spawn_blocking(move || completing.complete(status)).await;
                let stopped = match completed {
                    Ok(Ok(())) => true,
                    error => {
                        status = -1;
                        let text = format!("\nremote completion failed; inspect the environment: {error:?}");
                        into.lock().unwrap_or_else(|e| e.into_inner()).push(&text, cap);
                        if let Some(spill) = &capture {
                            spill.lock().unwrap_or_else(|e| e.into_inner()).write(text.as_bytes());
                        }
                        lease.stop() && !lease.uncertain_effects()
                    }
                };
                *remote_stopped.lock().unwrap_or_else(|e| e.into_inner()) = Some(stopped);
                remote.lock().unwrap_or_else(|e| e.into_inner()).take();
            }
            if let Some(spill) = &capture {
                spill.lock().unwrap_or_else(|e| e.into_inner()).flush_redacted(true);
            }
            *code.lock().unwrap_or_else(|e| e.into_inner()) = Some(status);
        });

        running.insert(
            id.clone(),
            Running {
                session: self.scope.or(owner.0),
                redactions: owner.1,
                pinned: self.scope.is_some(),
                command: transport.as_ref().map(|t| t.display.clone()).unwrap_or_else(|| command.to_owned()),
                started_at: now(),
                stop,
                group,
                printed,
                exit,
                spill,
                environment,
                environment_stopped,
                environment_description: transport.map(|t| t.description.clone()),
            },
        );
        Ok(id)
    }

    pub(crate) fn enabled(&self) -> bool {
        self.most > 0
    }

    /// Process-local identity; an execution receipt pairs it with its process owner.
    pub fn identity(&self) -> u64 {
        self.registry
    }

    /// Display only, without copying the output for every process.
    pub fn command_label(&self, id: &str) -> Option<String> {
        let running = self.running.lock().unwrap_or_else(|e| e.into_inner());
        let job = running.get(id)?;
        let mut label = job.command.clone();
        for secret in job.redactions.iter().filter(|v| v.len() >= 6) {
            label = label.replace(secret, "${secret}");
        }
        if let Some(secrets) = &self.secrets {
            for secret in secrets.redactions().into_iter().filter(|v| v.len() >= 6) {
                label = label.replace(&secret, "${secret}");
            }
        }
        Some(label.chars().take(128).collect())
    }

    pub fn started_count(&self) -> u64 {
        self.started.load(std::sync::atomic::Ordering::Relaxed)
    }

    pub fn list(&self) -> Vec<Job> {
        let running = self.running.lock().unwrap_or_else(|e| e.into_inner());
        running.iter().map(|(id, r)| self.redacted(r.seen_as(id))).collect()
    }

    /// Metadata only: never clones command text, captured output or environment values.
    pub fn overview(&self, sessions: &std::collections::BTreeSet<u128>, limit: usize) -> Overview {
        let running = self.running.lock().unwrap_or_else(|e| e.into_inner());
        let mut result = Overview { jobs: Vec::new(), omitted: 0, unassigned: 0 };
        for (id, job) in running.iter() {
            let Some(session) = job.session else {
                result.unassigned += 1;
                continue;
            };
            if !sessions.contains(&session) {
                continue;
            }
            if result.jobs.len() >= limit.min(512) {
                result.omitted += 1;
                continue;
            }
            let exit_code = *job.exit.lock().unwrap_or_else(|e| e.into_inner());
            result.jobs.push(Metadata {
                id: id.clone(),
                session: rook_session(session),
                started_at: job.started_at,
                exit_code,
                processes_stopped: *job.environment_stopped.lock().unwrap_or_else(|e| e.into_inner()),
                quiet_for_secs: if exit_code.is_none() {
                    job.printed.lock().unwrap_or_else(|e| e.into_inner()).quiet_for().map(|d| d.as_secs())
                } else {
                    None
                },
            });
        }
        result
    }

    pub fn get(&self, id: &str) -> Option<Job> {
        let running = self.running.lock().unwrap_or_else(|e| e.into_inner());
        running.get(id).map(|r| self.redacted(r.seen_as(id)))
    }

    fn redacted(&self, mut job: Job) -> Job {
        if let Some(secrets) = &self.secrets {
            for value in secrets.redactions().into_iter().filter(|value| value.len() >= 6) {
                job.output = job.output.replace(&value, "${secret}");
                job.command = job.command.replace(&value, "${secret}");
            }
        }
        job
    }

    /// Capture omission is independent of credential redaction changing text length.
    pub fn output_truncated(&self, id: &str) -> Option<bool> {
        self.running
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(id)
            .map(|job| job.printed.lock().unwrap_or_else(|e| e.into_inner()).elided > 0)
    }

    /// Release an explicitly owned terminal's output lease. It may be pruned
    /// only after release, even when newer short commands have finished.
    pub fn release(&self, id: &str) -> bool {
        let mut running = self.running.lock().unwrap_or_else(|e| e.into_inner());
        let Some(job) = running.get_mut(id) else { return false };
        job.pinned = false;
        true
    }

    /// Actual bytes received, including data omitted from the bounded output.
    /// Reading the same retained output again does not advance this counter.
    pub fn output_count(&self, id: &str) -> Option<u64> {
        let running = self.running.lock().unwrap_or_else(|e| e.into_inner());
        running.get(id).map(|job| job.printed.lock().unwrap_or_else(|e| e.into_inner()).received)
    }

    /// Test actual liveness without cloning captured output for a guard.
    /// Count live jobs without cloning their captured output.
    pub fn running_count(&self) -> usize {
        self.running.lock().unwrap_or_else(|e| e.into_inner()).values().filter(|job| !job.finished()).count()
    }

    pub fn is_running(&self, id: Option<&str>) -> bool {
        let running = self.running.lock().unwrap_or_else(|e| e.into_inner());
        match id {
            Some(id) => running.get(id).is_some_and(|job| !job.finished()),
            None => running.values().any(|job| !job.finished()),
        }
    }

    /// The job once it has finished, or as it stands when the wait runs out.
    ///
    /// Polled rather than signalled: a signal has to be armed before the thing
    /// it waits for happens, and a job that finished before this was called
    /// would then be waited on forever. This is what lets several commands run
    /// at once — the alternative is the model asking again and again, and every
    /// ask is a whole turn.
    pub async fn wait(&self, id: &str, patience: std::time::Duration) -> Option<Job> {
        let deadline = std::time::Instant::now() + patience;
        loop {
            let job = self.get(id)?;
            if job.exit_code.is_some() || std::time::Instant::now() >= deadline {
                return Some(job);
            }
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        }
    }

    /// Certify cleanup of the originally owned group before observing file
    /// effects. A shell's exit alone says nothing about its descendants.
    pub async fn quiesce(&self, id: &str) -> Result<()> {
        let group = {
            let running = self.running.lock().unwrap_or_else(|e| e.into_inner());
            let job = running.get(id).ok_or_else(|| ToolError::Invalid {
                tool: "job".into(),
                message: "job receipt is no longer retained; inspect execution recovery".into(),
            })?;
            if !job.finished() {
                return Err(ToolError::Invalid {
                    tool: "job".into(),
                    message: "job is still running".into(),
                });
            }
            if *job.environment_stopped.lock().unwrap_or_else(|e| e.into_inner()) == Some(false) {
                return Err(ToolError::Invalid {
                    tool: "job".into(),
                    message: "remote job cleanup could not be certified; inspect its execution environment"
                        .into(),
                });
            }
            job.group.clone()
        };
        if !crate::exec::quiesce_group(&group).await {
            return Err(ToolError::Invalid {
                tool: "job".into(),
                message: "owned process group cleanup could not be certified; inspect remaining processes"
                    .into(),
            });
        }
        Ok(())
    }

    /// Ask one to stop and keep what it printed: the output is why anyone asked.
    ///
    /// True means there is such a job, not that it has already died — the kill
    /// happens in the task that owns the child, and `job` reports the exit code
    /// once it has one.
    pub fn stop(&self, id: &str) -> bool {
        let running = self.running.lock().unwrap_or_else(|e| e.into_inner());
        let Some(job) = running.get(id) else { return false };
        // `notify_one` rather than `notify_waiters`: the latter wakes whoever is
        // already waiting and is otherwise lost, so stopping a job in the same
        // breath as starting it would do nothing at all.
        job.stop.notify_one();
        true
    }
}

impl Running {
    fn finished(&self) -> bool {
        self.exit.lock().unwrap_or_else(|e| e.into_inner()).is_some()
    }

    fn seen_as(&self, id: &str) -> Job {
        let printed = self.printed.lock().unwrap_or_else(|e| e.into_inner());
        let quiet = printed.quiet_for();
        let output = printed.seen();
        drop(printed);
        let exit_code = *self.exit.lock().unwrap_or_else(|e| e.into_inner());
        let (output_file, output_complete) = self
            .spill
            .as_ref()
            .map(|s| {
                let (path, complete) = s.lock().unwrap_or_else(|e| e.into_inner()).details();
                (Some(path), complete && exit_code.is_some_and(|code| code >= 0))
            })
            .unwrap_or((None, false));
        let mut command = self.command.clone();
        let mut output = output;
        for value in self.redactions.iter().filter(|v| v.len() >= 6) {
            command = command.replace(value, "${secret}");
            output = output.replace(value, "${secret}");
        }
        Job {
            id: id.to_string(),
            command,
            started_at: self.started_at,
            output,
            output_file,
            output_complete,
            exit_code,
            quiet_for_secs: quiet.map(|d| d.as_secs()),
            group: self.group.pid(),
            execution_environment: self.environment_description.clone(),
            processes_stopped: *self.environment_stopped.lock().unwrap_or_else(|e| e.into_inner()),
        }
    }
}

/// Nothing here outlives the front end, so a `Jobs` going away takes the
/// processes with it: a dev server that survived the agent that started it is
/// one nobody knows to stop.
impl Drop for Jobs {
    fn drop(&mut self) {
        for job in self.running.lock().unwrap_or_else(|e| e.into_inner()).values() {
            // Both, and the signal is the fallback rather than the plan: dropping
            // this usually means the process is on its way out, and the task that
            // would answer the signal may never be scheduled again. Killing the
            // group needs nobody's cooperation; where there is no group to kill,
            // the signal is all there is.
            if let Some(lease) = job.environment.lock().unwrap_or_else(|e| e.into_inner()).take() {
                lease.stop();
            }
            job.group.end();
            job.stop.notify_one();
        }
    }
}

/// Both ends of what a job has printed, for the reason `run_command` keeps
/// both: a build's first error is at the head, and a server's interesting line
/// is the one it printed most recently. Unlike `run_command` this arrives over
/// hours, so the head is kept as it goes and the tail slides.
#[derive(Default)]
pub struct Printed {
    received: u64,
    head: String,
    tail: String,
    elided: usize,
    /// When anything was last added, so somebody asking after a background
    /// command can tell one that is working from one that is stuck. "Running
    /// for three hundred seconds" says nothing either way; "and quiet for two
    /// hundred and ninety of them" is the whole question.
    heard: Option<std::time::Instant>,
}

impl Printed {
    /// Public because the language-server installer runs `npm` and `go` and
    /// has the same problem: a failed install explains itself at the end of a
    /// long output, and a reader that keeps the head reports the noise.
    /// How long since anything was printed, or `None` if nothing ever was.
    pub fn quiet_for(&self) -> Option<std::time::Duration> {
        self.heard.map(|at| at.elapsed())
    }

    pub fn push(&mut self, text: &str, cap: usize) {
        if text.is_empty() {
            return;
        }
        self.heard = Some(std::time::Instant::now());
        let head_room = cap / 3;
        match head_room.checked_sub(self.head.len()) {
            Some(room) => {
                let take = crate::boundary_at_or_after(text, room.min(text.len()));
                self.head.push_str(&text[..take]);
                self.tail.push_str(&text[take..]);
            }
            None => self.tail.push_str(text),
        }
        let tail_room = cap.saturating_sub(self.head.len());
        if self.tail.len() > tail_room {
            let from = crate::boundary_at_or_after(&self.tail, self.tail.len() - tail_room);
            self.elided += from;
            self.tail.drain(..from);
        }
    }

    pub fn seen(&self) -> String {
        match self.elided {
            0 => format!("{}{}", self.head, self.tail),
            gone => format!("{}\n… {gone} bytes elided …\n{}", self.head, self.tail),
        }
    }
}

/// Keep at most the unfinished UTF-8 suffix between reads of one pipe.
/// Invalid bytes retain the platform's existing best-effort decoding.
#[derive(Default)]
struct PipeText {
    pending: Vec<u8>,
}

impl PipeText {
    fn feed(&mut self, bytes: &[u8], mut emit: impl FnMut(&str)) {
        if self.pending.is_empty() {
            self.decode(bytes, &mut emit);
        } else {
            let mut joined = std::mem::take(&mut self.pending);
            joined.extend_from_slice(bytes);
            self.decode(&joined, &mut emit);
        }
    }

    fn decode(&mut self, bytes: &[u8], emit: &mut impl FnMut(&str)) {
        match std::str::from_utf8(bytes) {
            Ok(text) => emit(text),
            Err(error) if error.error_len().is_none() => {
                let split = error.valid_up_to();
                emit(&rook_contain::printed(&bytes[..split]));
                self.pending.extend_from_slice(&bytes[split..]);
            }
            Err(_) => emit(&rook_contain::printed(bytes)),
        }
    }

    fn finish(&mut self, mut emit: impl FnMut(&str)) {
        let pending = std::mem::take(&mut self.pending);
        if !pending.is_empty() {
            emit(&rook_contain::printed(&pending));
        }
    }
}

struct PipeDisplay<'a> {
    text: PipeText,
    output: &'a Arc<Mutex<Printed>>,
    cap: usize,
}

impl Drop for PipeDisplay<'_> {
    fn drop(&mut self) {
        // EOF, read errors and cancellation can leave a partial character.
        // Flushing retained text is not fresh activity from the child.
        let mut printed = self.output.lock().unwrap_or_else(|e| e.into_inner());
        let heard = printed.heard;
        self.text.finish(|text| printed.push(text, self.cap));
        printed.heard = heard;
    }
}

async fn drain(
    stream: &mut Option<impl tokio::io::AsyncRead + Unpin>,
    into: &Arc<Mutex<Printed>>,
    cap: usize,
    spill: Option<&Arc<Mutex<crate::exec::Spill>>>,
) {
    let Some(stream) = stream else { return };
    let mut chunk = vec![0u8; 16 * 1024];
    let mut decoder = PipeDisplay { text: PipeText::default(), output: into, cap };
    while let Ok(n) = stream.read(&mut chunk).await {
        if n == 0 {
            break;
        }
        if let Some(spill) = spill {
            spill.lock().unwrap_or_else(|e| e.into_inner()).write(&chunk[..n]);
        }
        let mut printed = into.lock().unwrap_or_else(|e| e.into_inner());
        printed.received = printed.received.saturating_add(n as u64);
        // A partial code point is activity even before it becomes display text.
        printed.heard = Some(std::time::Instant::now());
        decoder.text.feed(&chunk[..n], |text| printed.push(text, cap));
    }
}

fn now() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

/// Reading and stopping what `run_command` left running.
///
/// Registered only where there is a registry to read, the way `ask` is
/// registered only where somebody can answer: advertising it otherwise spends a
/// schema on a tool that has nothing to say.
pub struct JobTool;

#[async_trait::async_trait]
impl crate::Tool for JobTool {
    fn name(&self) -> &str {
        "job"
    }

    fn spec(&self) -> rook_llm::ToolSpec {
        rook_llm::ToolSpec {
            name: "job".into(),
            description: "Inspect or stop jobs. Omit id to list.".into(),
            parameters: serde_json::json!({
                "type": "object",
                "properties": {
                    "id": { "type": "string" },
                    "stop": { "type": "boolean", "description": "Kill it; what it printed is kept." },
                    "wait_secs": { "type": "integer", "description": "Answer when it ends, or after this." }
                }
            }),
        }
    }

    async fn call(&self, ctx: &crate::ToolContext, args: &serde_json::Value) -> Result<crate::ToolOutcome> {
        let Some(jobs) = &ctx.jobs else {
            return Ok(crate::ToolOutcome::error("nothing is running in the background".to_string()));
        };
        let Some(id) = args.get("id").and_then(|i| i.as_str()) else {
            let listed: Vec<String> = jobs.list().iter().map(describe).collect();
            return Ok(match listed.is_empty() {
                true => crate::ToolOutcome::ok("no background commands".to_string()),
                false => crate::ToolOutcome::ok(listed.join("\n")),
            });
        };
        if args.get("stop").and_then(|s| s.as_bool()).unwrap_or(false) && !jobs.stop(id) {
            return Ok(crate::ToolOutcome::error(format!("{id} is not running")));
        }
        // No longer than a command in the foreground would have been given: the
        // same wait, whichever way it was started.
        let patience = args
            .get("wait_secs")
            .and_then(|w| w.as_u64())
            .map(std::time::Duration::from_secs)
            .map(|asked| asked.min(ctx.command_timeout));
        let job = match patience {
            Some(patience) => jobs.wait(id, patience).await,
            None => jobs.get(id),
        };
        match job {
            Some(job) => {
                let mut outcome = crate::ToolOutcome::ok(format!("{}\n{}", describe(&job), job.output))
                    .with("running", job.exit_code.is_none());
                if let Some(code) = job.exit_code {
                    outcome = outcome.with("exit_code", code);
                }
                if let Some(environment) = job.execution_environment {
                    outcome = outcome.with("execution_environment", environment);
                }
                if let Some(path) = job.output_file {
                    outcome
                        .content
                        .push_str("\n[read_result with source=output reads the captured command output]");
                    outcome = outcome.with("output_file", path).with("output_complete", job.output_complete);
                }
                Ok(outcome)
            }
            None => Ok(crate::ToolOutcome::error(format!("no background command {id}"))),
        }
    }
}

/// A job in one line, as somebody deciding what to do about it reads it.
///
/// "Running for three hundred seconds" says nothing about whether it is working
/// — which is the only thing anybody asks a background command. So it says how
/// long it has been quiet as well, and the two together answer it: a build
/// prints as it goes, and a command waiting on a prompt nobody is at, a lock,
/// or a host that will not reply has been quiet for as long as it has been
/// running. This is the reading the agent can act on: stop it, look at the
/// process, or leave it alone.
fn describe(job: &Job) -> String {
    let state = match job.exit_code {
        Some(code) => format!("exit {code}"),
        None => {
            let running = now().saturating_sub(job.started_at);
            match job.quiet_for_secs {
                // Said as a share of the run, because that is what makes it
                // mean something: quiet for two seconds of two hundred is a
                // build between crates, and quiet for all of them is a wedge.
                Some(quiet) => format!("running for {running}s, quiet for {quiet}s"),
                None => format!("running for {running}s, has printed nothing at all"),
            }
        }
    };
    // What to point the next question at, so it can go to the operating system
    // rather than be guessed from silence: what state its processes are in,
    // whether any is using the processor, where they are stuck. Named for what
    // it actually is on this platform — a group on unix, where the command is
    // put in its own, and a single process id on Windows, where there is no
    // such thing to name.
    let group = match (job.exit_code, job.group) {
        (None, Some(group)) if cfg!(unix) => format!(" (process group {group})"),
        (None, Some(pid)) => format!(" (process {pid})"),
        _ => String::new(),
    };
    format!("{} [{state}]{group} {}", job.id, job.command)
}

#[cfg(test)]
mod stream_text_tests {
    use super::*;
    use std::{
        collections::VecDeque,
        pin::Pin,
        task::{Context, Poll},
    };
    use tokio::io::{AsyncRead, ReadBuf};

    struct Chunks(VecDeque<Vec<u8>>);
    impl AsyncRead for Chunks {
        fn poll_read(
            mut self: Pin<&mut Self>,
            _: &mut Context<'_>,
            into: &mut ReadBuf<'_>,
        ) -> Poll<std::io::Result<()>> {
            if let Some(bytes) = self.0.pop_front() {
                assert!(bytes.len() <= into.remaining());
                into.put_slice(&bytes);
            }
            Poll::Ready(Ok(()))
        }
    }

    #[tokio::test]
    async fn background_output_preserves_utf8_at_every_read_boundary() {
        let text = "ASCII Русский 你好 🙂 end";
        for split in 1..text.len() {
            let bytes = text.as_bytes();
            let mut stream = Some(Chunks(VecDeque::from([bytes[..split].to_vec(), bytes[split..].to_vec()])));
            let output = Arc::new(Mutex::new(Printed::default()));
            drain(&mut stream, &output, 4096, None).await;
            let printed = output.lock().unwrap();
            assert_eq!(printed.received, bytes.len() as u64);
            assert_eq!(printed.seen(), text, "split at byte {split}");
        }
    }

    #[tokio::test]
    async fn background_output_preserves_utf8_in_one_byte_reads() {
        let text = "Русский 你好 🙂";
        let mut stream = Some(Chunks(text.as_bytes().iter().map(|b| vec![*b]).collect()));
        let output = Arc::new(Mutex::new(Printed::default()));
        drain(&mut stream, &output, 4096, None).await;
        assert_eq!(output.lock().unwrap().seen(), text);

        let mut decoder = PipeText::default();
        let mut bounded = Printed::default();
        for byte in "🙂".repeat(4096).as_bytes() {
            decoder.feed(&[*byte], |text| bounded.push(text, 128));
            assert!(decoder.pending.len() <= 3);
            assert!(bounded.seen().len() < 256);
        }
        decoder.finish(|text| bounded.push(text, 128));
        assert!(bounded.seen().contains("bytes elided"));
        assert!(!bounded.seen().contains(char::REPLACEMENT_CHARACTER));
    }

    struct FailsAfter(Option<Vec<u8>>);
    impl AsyncRead for FailsAfter {
        fn poll_read(
            mut self: Pin<&mut Self>,
            _: &mut Context<'_>,
            into: &mut ReadBuf<'_>,
        ) -> Poll<std::io::Result<()>> {
            match self.0.take() {
                Some(bytes) => {
                    into.put_slice(&bytes);
                    Poll::Ready(Ok(()))
                }
                None => Poll::Ready(Err(std::io::Error::other("owned pipe failure"))),
            }
        }
    }

    #[tokio::test]
    async fn background_output_flushes_incomplete_utf8_on_eof_or_read_error() {
        let bytes = b"valid \xf0\x9f";
        let expected = rook_contain::printed(bytes);
        let eof = Arc::new(Mutex::new(Printed::default()));
        drain(&mut Some(Chunks(VecDeque::from([bytes.to_vec()]))), &eof, 4096, None).await;
        assert_eq!(eof.lock().unwrap().seen(), expected);
        let error = Arc::new(Mutex::new(Printed::default()));
        drain(&mut Some(FailsAfter(Some(bytes.to_vec()))), &error, 4096, None).await;
        assert_eq!(error.lock().unwrap().seen(), expected);
        assert_eq!(error.lock().unwrap().received, bytes.len() as u64);
    }

    #[tokio::test]
    async fn background_output_retains_platform_fallback_for_invalid_bytes() {
        let bytes = [0x8e, 0xe8, 0xa8, 0xa1, 0xaa, 0xa0];
        let expected = format!("ASCII {}", rook_contain::printed(&bytes));
        let mut stream = Some(Chunks(VecDeque::from([b"ASCII ".to_vec(), bytes.to_vec()])));
        let output = Arc::new(Mutex::new(Printed::default()));
        drain(&mut stream, &output, 4096, None).await;
        assert_eq!(output.lock().unwrap().seen(), expected);
    }

    async fn received(output: &Arc<Mutex<Printed>>, count: u64) {
        tokio::time::timeout(std::time::Duration::from_secs(10), async {
            while output.lock().unwrap().received != count {
                tokio::task::yield_now().await;
            }
        })
        .await
        .unwrap();
    }

    #[tokio::test]
    async fn background_pipes_keep_separate_utf8_state_and_count_partial_activity() {
        use tokio::io::AsyncWriteExt;
        let (out_read, mut out_write) = tokio::io::duplex(16);
        let (err_read, mut err_write) = tokio::io::duplex(16);
        let output = Arc::new(Mutex::new(Printed::default()));
        let out = output.clone();
        let err = output.clone();
        let out_task = tokio::spawn(async move { drain(&mut Some(out_read), &out, 4096, None).await });
        let err_task = tokio::spawn(async move { drain(&mut Some(err_read), &err, 4096, None).await });
        out_write.write_all(&[0xe4]).await.unwrap();
        received(&output, 1).await;
        {
            let printed = output.lock().unwrap();
            assert!(printed.seen().is_empty());
            assert!(printed.quiet_for().is_some(), "a partial character is real pipe activity");
        }
        err_write.write_all(b"stderr ").await.unwrap();
        received(&output, 8).await;
        assert_eq!(output.lock().unwrap().seen(), "stderr ");
        out_write.write_all(&[0xbd, 0xa0]).await.unwrap();
        received(&output, 10).await;
        assert_eq!(output.lock().unwrap().seen(), "stderr 你");
        drop(out_write);
        drop(err_write);
        tokio::time::timeout(std::time::Duration::from_secs(10), async {
            out_task.await.unwrap();
            err_task.await.unwrap();
        })
        .await
        .unwrap();
        assert_eq!(output.lock().unwrap().received, 10);
    }

    #[tokio::test]
    async fn cancelled_background_reads_flush_partial_text_without_fresh_activity() {
        use tokio::io::AsyncWriteExt;
        let (reader, mut writer) = tokio::io::duplex(16);
        let output = Arc::new(Mutex::new(Printed::default()));
        let into = output.clone();
        let reading = tokio::spawn(async move { drain(&mut Some(reader), &into, 4096, None).await });
        writer.write_all(b"E \xf0").await.unwrap();
        received(&output, 3).await;
        let heard = output.lock().unwrap().heard;
        assert_eq!(output.lock().unwrap().seen(), "E ");
        reading.abort();
        assert!(reading.await.unwrap_err().is_cancelled());
        let printed = output.lock().unwrap();
        assert_eq!(printed.seen(), "E �");
        assert_eq!(printed.heard, heard, "flushing does not reset the inactivity clock");
        assert_eq!(printed.received, 3);
    }
}
