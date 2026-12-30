//! `rookd` — the HTTP API, agent execution and integration backend.
//!
//! Separate from the CLI binary so a headless machine, a container or an editor
//! integration can run the backend without linking a terminal UI into it. Bound
//! to loopback unless told otherwise: an agent's transcript is the most sensitive
//! thing on a developer's machine, and it should not become reachable by
//! accident.

mod a2a;
mod acp;
mod agent_api;
mod api;
mod auto_sleep;
mod chat;
#[cfg(any(windows, target_os = "linux"))]
mod controllers;
mod drain;
mod inbound;
mod telegram;
mod work;

use std::net::{IpAddr, SocketAddr};
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, Result};
use clap::Parser;
use tokio::sync::{OnceCell, RwLock};

use rook_core::Rook;

#[derive(Parser)]
#[command(name = "rookd", version = rook_core::AGENT_VERSION, about = "Rook API and agent backend")]
struct Args {
    #[arg(long)]
    port: Option<u16>,
    #[arg(long)]
    bind: Option<String>,
    #[arg(long, short = 'C')]
    workspace: Option<std::path::PathBuf>,
    /// Serve on a non-loopback address. Requires an explicit --bind.
    #[arg(long)]
    allow_remote: bool,
    /// Run the paired-device listener and work supervisor without HTTP, ACP or Telegram.
    #[cfg(any(windows, target_os = "linux"))]
    #[arg(long, requires = "controller_bind", conflicts_with_all = ["bind", "port", "allow_remote"])]
    controller_only: bool,
    /// Separate TLS endpoint for registered controllers (IP:port). Any admin API must be loopback.
    #[cfg(any(windows, target_os = "linux"))]
    #[arg(long)]
    controller_bind: Option<SocketAddr>,
    /// Grant one paired registration read access to chats in its project for this process.
    #[cfg(any(windows, target_os = "linux"))]
    #[arg(long, requires = "controller_bind")]
    controller_chat_device: Option<String>,
    /// Allow stopping chats and starting read-only turns on the selected phone.
    #[cfg(any(windows, target_os = "linux"))]
    #[arg(long, requires = "controller_chat_device")]
    controller_manage_chats: bool,
    /// Allow stopping active chats on the selected phone.
    #[cfg(any(windows, target_os = "linux"))]
    #[arg(long, requires = "controller_chat_device")]
    controller_stop_chats: bool,
    /// Allow new read-only turns in idle chats on the selected phone.
    #[cfg(any(windows, target_os = "linux"))]
    #[arg(long, requires = "controller_chat_device")]
    controller_continue_chats: bool,
    /// Let the selected registration answer individual local chat tool approvals.
    #[cfg(any(windows, target_os = "linux"))]
    #[arg(long, requires = "controller_chat_device")]
    controller_chat_approvals: bool,
    /// Accept bounded files outside the project from the selected phone.
    #[cfg(any(windows, target_os = "linux"))]
    #[arg(long, requires = "controller_bind")]
    controller_file_device: Option<String>,
    /// Public transport identity disclosed to authenticated phones.
    #[cfg(any(windows, target_os = "linux"))]
    #[arg(long, requires = "controller_bind")]
    controller_peer: Option<String>,
}

pub struct AppState {
    #[cfg(any(windows, target_os = "linux"))]
    phone_approvals: bool,
    pub drain: Arc<rook_core::drain::Control>,
    pub restart_cli: std::path::PathBuf,
    pub work: work::Tasks,
    oauth: api::mcp_oauth::Logins,
    /// An `Arc` so a websocket turn can take an owned read guard and outlive the
    /// request that spawned it.
    pub rook: Arc<RwLock<Rook>>,
    /// One engine per project, all sharing the store this daemon holds.
    ///
    /// A workspace is per project and the store takes one writer, so binding the
    /// two together made a second project a second process — and the second
    /// process the one that could not open the store. Kept apart here: several
    /// projects run at once against one history, one memory and one search.
    pub elsewhere: RwLock<std::collections::HashMap<std::path::PathBuf, Project>>,
    /// Per project, and outliving every connection to it: see [`chat::Shared`].
    equipment: RwLock<std::collections::HashMap<std::path::PathBuf, Arc<OnceCell<chat::Shared>>>>,
    pub started: std::time::Instant,
    /// Read once at startup rather than through the lock on every request: none
    /// of it changes while the process runs, and `/api/health` must be able to
    /// answer while a turn holds the store — a liveness check that waits reports
    /// a working daemon as a dead one.
    pub about: About,
    /// The ceiling on `elsewhere`, from `[server] max_projects`.
    pub max_projects: usize,
    /// When `config.toml` was last read. The daemon read it once at start, so
    /// changing `[agent] model` — the setting people change most — took a
    /// restart, and the restart was something a person had to be told to do
    /// rather than something that happened.
    config_read: std::sync::Mutex<Option<std::time::SystemTime>>,
    /// Resolved once, with the rest of what is read at startup: where the file
    /// is does not change while the process runs.
    pub config_path: std::path::PathBuf,
    /// When this process started, against which the binary's own timestamp is
    /// read: an upgrade leaves the running daemon on the old code, and until
    /// something says so the only symptom is a fix that did not take.
    pub started_at: std::time::SystemTime,
    /// Turns in flight, so stopping can say what it would interrupt.
    turns: std::sync::atomic::AtomicU32,
    /// Every turn this daemon is running or has just run, by session.
    ///
    /// A turn used to belong to the socket that asked for it: closing the
    /// window aborted it, so an hour of work ended with the window and nothing
    /// said why. It belongs here now, and a window is a view of it — one can
    /// leave, another can join, and only `Cancel` ends it.
    pub live: tokio::sync::RwLock<std::collections::HashMap<u128, std::sync::Arc<crate::chat::Live>>>,
    /// Coalesced registry revisions let an attached window follow a new owner
    /// after a deferred stage, without retaining any producer payload here.
    pub live_changes: tokio::sync::watch::Sender<u64>,
    /// When the turn that has been running longest started, or `None` when
    /// none is.
    ///
    /// A count answers "is it doing anything" and not "has it stopped", and
    /// those are the same screen: a local model spends minutes on prompt
    /// processing before its first token, so a turn twenty minutes in is
    /// ordinary and a turn twenty minutes in is also what a wedged one looks
    /// like. The number that tells them apart is how long it has been, and
    /// nothing was keeping it.
    oldest_turn: std::sync::Mutex<Option<std::time::Instant>>,
    /// Asked to stop over the API rather than by a signal. Stopping a daemon
    /// meant finding its process id, which is not something a person should
    /// have to do to a program they started by opening a window.
    pub stopping: tokio::sync::Notify,
}

/// A turn in flight. Counted for as long as this lives, which is the turn's
/// task — so a cancelled turn stops counting when its future is dropped,
/// rather than leaving a daemon that believes it is forever busy.
pub struct Running(Arc<AppState>);

impl Drop for Running {
    fn drop(&mut self) {
        // `fetch_sub` returns the value before it, so one left means this was
        // the last.
        if self.0.turns.fetch_sub(1, std::sync::atomic::Ordering::Relaxed) <= 1 {
            *self.0.oldest_turn.lock().unwrap_or_else(|e| e.into_inner()) = None;
        }
    }
}

impl AppState {
    /// The engine for `workspace`, built once and kept.
    ///
    /// `None` is the daemon's own, which is what a client naming no project
    /// gets. A path that is not a directory is refused rather than created: the
    /// name arrives from a request, and a typo should not quietly become an
    /// empty project.
    /// Re-read the configuration if the file has changed, before a turn uses
    /// it. Says what changed, or nothing when nothing did.
    ///
    /// Asked once per turn rather than watched: a turn is when it matters, and
    /// a watcher is a thread and a dependency for a question that costs one
    /// `stat`.
    pub fn turn_started(self: &Arc<Self>) -> Running {
        let was = self.turns.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        // The first of them, and not each: what is worth reporting is how long
        // this daemon has been busy without pause, and a second turn starting
        // beside the first does not make the first any younger.
        if was == 0 {
            *self.oldest_turn.lock().unwrap_or_else(|e| e.into_inner()) = Some(std::time::Instant::now());
        }
        Running(self.clone())
    }

    /// Keep a turn under its session, and forget the finished ones.
    ///
    /// Finished turns are kept on purpose: a window that opens a moment after
    /// one ends still wants what it said, and the backlog is where that is.
    /// Bounded, because a daemon that runs for a week would otherwise hold the
    /// tail of every turn it ever ran — the oldest finished ones go, and a
    /// running one is never evicted.
    pub async fn remember(&self, session: u128, live: std::sync::Arc<crate::chat::Live>) {
        const KEPT: usize = 16;
        let mut live_turns = self.live.write().await;
        live_turns.insert(session, live);
        while live_turns.len() > KEPT {
            let Some(oldest) = live_turns.iter().filter(|(_, l)| !l.running()).map(|(id, _)| *id).min()
            else {
                break;
            };
            live_turns.remove(&oldest);
        }
        drop(live_turns);
        self.live_changes.send_modify(|revision| *revision = revision.wrapping_add(1));
    }

    pub fn turns_running(&self) -> u32 {
        self.turns.load(std::sync::atomic::Ordering::Relaxed)
    }

    /// How long the daemon has been running turns without a gap.
    pub fn busy_for(&self) -> Option<std::time::Duration> {
        self.oldest_turn
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .filter(|_| self.turns_running() > 0)
            .map(|at| at.elapsed())
    }

    /// Whether the `rookd` on disk is not the one this process is running.
    /// Read at the question rather than at startup: the replacement happens
    /// while it runs, which is the whole point of asking.
    pub fn binary_replaced(&self) -> bool {
        replaced_since(self.started_at)
    }

    pub async fn config_if_changed(&self) -> Option<String> {
        let touched = std::fs::metadata(&self.config_path).and_then(|m| m.modified()).ok();
        if *self.config_read.lock().unwrap_or_else(|e| e.into_inner()) == touched {
            return None;
        }
        let Ok(config) = rook_core::Config::load_from(self.config_path.clone()) else { return None };
        let model = config.agent.model.clone();
        // Never queue a writer behind a running turn: Tokio then queues new readers too.
        let Ok(projects) = self.elsewhere.try_read() else { return None };
        let Ok(mut rook) = self.rook.try_write() else { return None };
        let mut guards = Vec::new();
        for project in projects.values() {
            if project.result.borrow().as_ref().is_some_and(Result::is_err) {
                continue;
            }
            let engine = project.engine()?;
            let Ok(guard) = engine.try_write_owned() else { return None };
            guards.push(guard);
        }
        let was = rook.config.agent.model.clone();
        rook.config = config.clone();
        for mut guard in guards {
            guard.config = config.clone();
        }
        *self.config_read.lock().unwrap_or_else(|e| e.into_inner()) = touched;
        (was != model).then(|| format!("the model is `{model}` now, from config.toml"))
    }

    pub async fn engine_for(
        self: &Arc<Self>,
        workspace: Option<&std::path::Path>,
    ) -> std::result::Result<Arc<RwLock<Rook>>, String> {
        self.engine_for_with(workspace, |seed, root| seed.build(root)).await
    }

    async fn engine_for_with(
        self: &Arc<Self>,
        workspace: Option<&std::path::Path>,
        build: impl FnOnce(rook_core::service::WorkspaceSeed, std::path::PathBuf) -> Rook + Send + 'static,
    ) -> ProjectResult {
        let Some(asked) = workspace else { return Ok(self.rook.clone()) };
        let here = asked.canonicalize().map_err(|e| format!("{}: {e}", asked.display()))?;
        if !here.is_dir() {
            return Err(format!("{} is not a directory", here.display()));
        }
        // Naming the daemon's own project has to reach the daemon's own engine.
        // A second one for the same directory is a second registry of who is
        // writing what, and two agents that cannot see each other's claims are
        // exactly what the claims exist to prevent.
        if self.rook.read().await.workspace.canonicalize().is_ok_and(|own| own == here) {
            return Ok(self.rook.clone());
        }
        let mut kept = self.elsewhere.write().await;
        if let Some(known) = kept.get_mut(&here) {
            known.last_used = std::time::Instant::now();
            let result = known.result.clone();
            drop(kept);
            return self.project_result(&here, result).await;
        }

        if kept.len() >= self.max_projects {
            let stale = kept
                .iter()
                .filter(|(_, p)| p.idle())
                .min_by_key(|(_, p)| p.last_used)
                .map(|(path, _)| path.clone());
            let Some(stale) = stale else {
                return Err("all project slots are in use; close a project connection and retry".into());
            };
            kept.remove(&stale);
            self.equipment.write().await.remove(&stale);
        }
        let (published, result) = tokio::sync::watch::channel(None);
        let result = Arc::new(result);
        kept.insert(here.clone(), Project { result: result.clone(), last_used: std::time::Instant::now() });
        // The cache slot admits the worker before snapshots are copied. Owning
        // publication separately from the requester keeps cancellation from
        // spawning duplicate discovery or leaving a permanently pending slot.
        let state = self.clone();
        let root = here.clone();
        tokio::spawn(async move {
            let seed = state.rook.read().await.workspace_seed();
            let prepared = tokio::task::spawn_blocking(move || build(seed, root)).await;
            let prepared = match prepared {
                Ok(mut rook) => {
                    // A snapshot is for discovery, not permission to publish an
                    // older daemon configuration after a concurrent refresh.
                    rook.config = state.rook.read().await.config.clone();
                    Ok(Arc::new(RwLock::new(rook)))
                }
                Err(_) => Err("project preparation failed; retry opening the project".into()),
            };
            let _ = published.send(Some(prepared));
        });
        drop(kept);
        self.project_result(&here, result).await
    }

    async fn project_result(
        &self,
        root: &std::path::Path,
        result: Arc<tokio::sync::watch::Receiver<Option<ProjectResult>>>,
    ) -> ProjectResult {
        let mut updates = result.as_ref().clone();
        let ready = loop {
            if let Some(ready) = updates.borrow_and_update().clone() {
                break ready;
            }
            if updates.changed().await.is_err() {
                break Err("project preparation was interrupted; retry opening the project".into());
            }
        };
        if ready.is_err() {
            let mut kept = self.elsewhere.write().await;
            if kept.get(root).is_some_and(|project| Arc::ptr_eq(&project.result, &result)) {
                kept.remove(root);
            }
        }
        ready
    }

    /// The shared equipment for whatever project `engine` is, made on first ask.
    ///
    /// Keyed by workspace rather than held on the connection: two browser tabs
    /// on one project are one set of language servers, one MCP session and one
    /// list of background commands, and closing a tab is not the end of any of
    /// them.
    pub async fn equipment_for(&self, engine: &Arc<RwLock<Rook>>) -> Arc<OnceCell<chat::Shared>> {
        let workspace = engine.read().await.workspace.clone();
        if let Some(kept) = self.equipment.read().await.get(&workspace) {
            return kept.clone();
        }
        self.equipment.write().await.entry(workspace).or_default().clone()
    }
}

/// An engine the daemon is keeping, and when it was last wanted.
pub struct Project {
    result: Arc<tokio::sync::watch::Receiver<Option<ProjectResult>>>,
    last_used: std::time::Instant,
}

type ProjectResult = std::result::Result<Arc<RwLock<Rook>>, String>;

impl Project {
    fn engine(&self) -> Option<Arc<RwLock<Rook>>> {
        self.result.borrow().as_ref().and_then(|result| result.as_ref().ok()).cloned()
    }

    fn idle(&self) -> bool {
        // Waiters already own this registry entry before they can clone the
        // published engine. Evicting in that gap would split writing claims.
        if Arc::strong_count(&self.result) != 1 {
            return false;
        }
        match self.result.borrow().as_ref() {
            Some(Ok(engine)) => Arc::strong_count(engine) == 1,
            Some(Err(_)) => true,
            None => false,
        }
    }
}

pub struct About {
    pub store_root: String,
    pub workspace: String,
    pub os: String,
    pub arch: String,
}

/// Before the runtime, deliberately: setting an environment variable in a
/// process that already has threads is the case `set_var` is unsafe for, and
/// `#[tokio::main]` builds a multi-threaded runtime before the body runs. So
/// the file is read here, in a `main` with one thread in it, and the server is
/// what the runtime runs.
fn main() -> Result<()> {
    rook_contain::launcher_entry();
    // The same file the CLI reads, for the same reason: the daemon runs the
    // turns, and a key it cannot see is a key the turn does not have.
    rook_core::config::load_env_file();
    // A scheduled chat can enter independent verification on the same
    // worker. The default stack overflows here on Windows debug builds.
    // Match the CLI's agent stack without changing the process environment.
    tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .thread_stack_size(8 * 1024 * 1024)
        .build()
        .context("starting the daemon runtime")?
        .block_on(serve())
}

/// What this daemon is, for `/api/health`.
///
/// Not `rook.env()`, which detects the machine: that is sixteen subprocesses —
/// `java -version` starts a JVM, `dotnet` and `docker` are no faster — and it
/// was paid before the address file was written, so every window waiting for
/// this daemon waited for a probe whose only two answers here are compile-time
/// constants. The store stopped doing this at startup for the same reason; the
/// daemon had reintroduced it one layer up, where it cost more, because a
/// window cannot begin until the address exists. It read as a slow start on the
/// Windows runner and failed a test outright there, twice.
fn about(rook: &Rook) -> About {
    About {
        store_root: rook.store.root().display().to_string(),
        workspace: rook.workspace.display().to_string(),
        os: std::env::consts::OS.to_string(),
        arch: std::env::consts::ARCH.to_string(),
    }
}

/// Puts the daemon's address where every window looks for it, whole or not at
/// all.
///
/// `fs::write` creates the file and then fills it, and a window that catches it
/// between the two reads an empty address and concludes that nothing is
/// answering. What follows is not a second daemon — the store takes one writer
/// and the second `rookd` refuses to start, saying so plainly — but a window
/// that cannot open at all: it tries to start a daemon, fails on the lock, and
/// falls back to taking the store itself, which the daemon already holds. A
/// running agent and a window that will not open, from one interrupted write.
///
/// The gate caught it, as `left: "http://127.0.0.1:54322", right: ""` under
/// load and green on a rerun. The claim first written here — that it splits the
/// windows across two daemons — was wrong, and checked afterwards by starting a
/// second `rookd` on one store to see what it actually does.
fn publish_address(path: &std::path::Path, address: &str) {
    let beside = path.with_extension("addr.incoming");
    if std::fs::write(&beside, address).is_err() {
        return;
    }
    if std::fs::rename(&beside, path).is_err() {
        std::fs::remove_file(&beside).ok();
    }
}

async fn serve() -> Result<()> {
    let args = Args::parse();
    let rook = Rook::open(args.workspace).context("opening the store")?;
    let config = rook.config.clone();
    // The daemon draws nothing: its stderr is a log file or a console.
    rook_core::telemetry::init(&config.telemetry, true);
    let _runtime_probe = rook_core::runtime_diagnostics::start(&config.telemetry.runtime_diagnostics)?;
    #[cfg(any(windows, target_os = "linux"))]
    let controller_only = args.controller_only;
    #[cfg(not(any(windows, target_os = "linux")))]
    let controller_only = false;

    // Decide before binding. Even a short-lived administrative socket exposes
    // an unrelated API to other local accounts on a shared Linux host.
    let admin = if controller_only {
        None
    } else {
        let port = args.port.unwrap_or(config.server.port);
        let bind: IpAddr = args
            .bind
            .unwrap_or(config.server.bind.clone())
            .parse()
            .context("--bind must be an IP address")?;

        if !bind.is_loopback() && !(args.allow_remote || config.server.allow_remote) {
            anyhow::bail!(
                "refusing to bind {bind}: it is not loopback. Pass --allow-remote if you really mean \
             to expose the agent's transcripts on the network, and put an authenticating proxy \
             in front of it."
            );
        }

        #[cfg(any(windows, target_os = "linux"))]
        if args.controller_bind.is_some() && !bind.is_loopback() {
            anyhow::bail!("--controller-bind requires a loopback administrative --bind");
        }

        let addr = SocketAddr::new(bind, port);
        let listener =
            tokio::net::TcpListener::bind(addr).await.with_context(|| format!("binding {addr}"))?;
        Some((listener, addr))
    };
    let about = about(&rook);
    let restart_cli =
        std::env::current_exe()?.with_file_name(if cfg!(windows) { "rook.exe" } else { "rook" });
    let state = Arc::new(AppState {
        #[cfg(any(windows, target_os = "linux"))]
        phone_approvals: args.controller_chat_approvals,
        drain: Default::default(),
        restart_cli,
        work: Default::default(),
        oauth: Default::default(),
        rook: Arc::new(RwLock::new(rook)),
        elsewhere: RwLock::new(std::collections::HashMap::new()),
        equipment: RwLock::new(std::collections::HashMap::new()),
        max_projects: config.server.max_projects.max(1),
        // Read at start, so the first turn compares against this rather than
        // reloading a file nothing has touched.
        config_read: std::sync::Mutex::new(
            std::fs::metadata(rook_core::paths::config_file()).and_then(|m| m.modified()).ok(),
        ),
        config_path: rook_core::paths::config_file(),
        started_at: std::time::SystemTime::now(),
        turns: std::sync::atomic::AtomicU32::new(0),
        live: Default::default(),
        live_changes: tokio::sync::watch::channel(0).0,
        oldest_turn: std::sync::Mutex::new(None),
        stopping: tokio::sync::Notify::new(),
        started: std::time::Instant::now(),
        about,
    });
    #[cfg(any(windows, target_os = "linux"))]
    let controllers = match args.controller_bind {
        Some(addr) => Some(
            controllers::start(
                state.clone(),
                addr,
                args.controller_chat_device,
                args.controller_file_device,
                chat::mobile::Rights {
                    approve: args.controller_chat_approvals,
                    stop: args.controller_manage_chats || args.controller_stop_chats,
                    resume: args.controller_manage_chats || args.controller_continue_chats,
                },
                args.controller_peer,
            )
            .await?,
        ),
        None => None,
    };
    let maintenance = tokio::spawn(maintain(state.clone(), config.storage.maintenance_interval_hours));
    let work = tokio::spawn(work::supervise(state.clone()));
    #[cfg(any(windows, target_os = "linux"))]
    if controller_only {
        let mut controller = controllers.context("controller listener required")?;
        println!("rook controller ready");
        let result = tokio::select! {
            _ = shutdown(state.clone(), false) => {
                controller.abort();
                let _ = controller.await;
                Ok(())
            }
            ended = &mut controller => Err(anyhow::anyhow!("controller listener stopped unexpectedly: {ended:?}")),
        };
        maintenance.abort();
        work.abort();
        let _ = work.await;
        work::stop(&state).await;
        let _ = maintenance.await;
        return result;
    }

    let (listener, addr) = admin.context("administrative listener required")?;
    let app = api::router(state.clone()).layer(axum::middleware::from_fn_with_state(
        config.server.allowed_hosts.clone(),
        chat::trusted_authority,
    ));
    let telegram = tokio::spawn(telegram::run(state.clone()));
    let drain = tokio::spawn(drain::supervise(state.clone()));

    // Where it landed, not where it asked: `--port 0` means the OS chooses, and
    // an address file naming port 0 is one nothing can reach.
    let addr = listener.local_addr().unwrap_or(addr);
    tracing::info!("rookd listening on http://{addr}");
    let address_file = rook_core::paths::daemon_address_file();
    let editors = match acp::start(state.clone()).await {
        Ok(editor) => Some(editor),
        Err(error) => {
            tracing::warn!(%error, "local ACP unavailable");
            None
        }
    };
    publish_address(&address_file, &format!("http://{addr}"));
    println!("rook API:     http://{addr}/api/health");

    let sleeper = tokio::spawn(auto_sleep::run(state.clone()));
    let stopping = state.clone();
    axum::serve(listener, app)
        .with_graceful_shutdown(async move {
            shutdown(stopping, true).await;
            #[cfg(any(windows, target_os = "linux"))]
            if let Some(task) = controllers {
                task.abort();
                let _ = task.await;
            }
        })
        .await
        .context("serving")?;
    // The store's lock goes before the address file does. A window reads that
    // file as "there is a daemon"; with no file it opens the store itself, and
    // a daemon still holding the lock meets it with the error this ordering
    // exists to prevent — which is what a restart hit, every time, on the
    // daemon it had just stopped.
    if let Some(editors) = editors {
        editors.stop().await;
    }
    sleeper.abort();
    let _ = sleeper.await;
    drain.abort();
    let _ = drain.await;
    telegram.abort();
    let _ = telegram.await;
    maintenance.abort();
    work.abort();
    let _ = work.await;
    work::stop(&state).await;
    let _ = maintenance.await;
    drop(state);
    std::fs::remove_file(&address_file).ok();
    Ok(())
}

/// Prune, collect and enforce the size budget on a schedule, because a daemon
/// left running is exactly where an unbounded store grows unnoticed.
///
/// It needs the store to itself, which is the single-writer store showing
/// through, and it is why this is hourly at its most frequent rather than
/// continuous. It asks rather than waits: this lock is fair, so a writer that
/// queues behind a turn puts every reader behind it too — and a turn holds its
/// read guard for as long as the turn runs, which is minutes. Waiting for the
/// lock would make the whole daemon, `/api/health` included, unanswerable for
/// that long. Postponing the work by a minute costs nothing by comparison.
async fn maintain(state: Arc<AppState>, every_hours: u32) {
    let period = Duration::from_secs(u64::from(every_hours.max(1)) * 3600);
    const WHEN_BUSY: Duration = Duration::from_secs(60);
    let mut waiting = period;
    loop {
        tokio::time::sleep(waiting).await;
        let Ok(rook) = state.rook.clone().try_write_owned() else {
            tracing::debug!("maintenance postponed: a turn is holding the store");
            waiting = WHEN_BUSY;
            continue;
        };
        // As in the handler: off the runtime, so the hours-long timer does not
        // become a stall the moment it fires.
        let queued =
            rook_core::runtime_diagnostics::queued(rook_core::runtime_diagnostics::Operation::Maintenance);
        let done = tokio::task::spawn_blocking(move || {
            let _running = queued.map(|p| p.start());
            rook.maintenance(false)
        })
        .await;
        match done.unwrap_or_else(|e| Err(rook_core::CoreError::Other(e.to_string()))) {
            Ok(report) => tracing::info!(
                sessions = report.prune.sessions_deleted,
                collected = report.gc.collected,
                freed = report.gc.bytes_freed,
                over_budget_by = report.over_budget_by,
                "maintenance"
            ),
            Err(e) => tracing::warn!("maintenance failed: {e}"),
        }
        waiting = period;
    }
}

/// Whether the binary running this process has been written since `started`.
pub fn replaced_since(started: std::time::SystemTime) -> bool {
    let Ok(exe) = std::env::current_exe() else { return false };
    std::fs::metadata(exe).and_then(|m| m.modified()).is_ok_and(|built| built > started)
}

/// Both signals, because the address file and the store lock are released on
/// the way out and a service manager sends SIGTERM, not SIGINT — and the API,
/// because `rook daemon stop` should not mean going to find a process id.
async fn shutdown(state: Arc<AppState>, published_address: bool) {
    let asked = async { state.stopping.notified().await };
    #[cfg(unix)]
    {
        // A handler that cannot be installed is not worth the process: `stop`
        // over the API and ctrl-c both still end it, and dying here would end
        // it in the one way that leaves every turn unfinished.
        match tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()) {
            Ok(mut term) => {
                tokio::select! {
                    _ = tokio::signal::ctrl_c() => {}
                    _ = term.recv() => {}
                    _ = asked => {}
                }
            }
            Err(e) => {
                tracing::warn!("no SIGTERM handler ({e}); `rook daemon stop` and ctrl-c still work");
                tokio::select! {
                    _ = tokio::signal::ctrl_c() => {}
                    _ = asked => {}
                }
            }
        }
    }
    #[cfg(not(unix))]
    tokio::select! {
        _ = tokio::signal::ctrl_c() => {}
        _ = asked => {}
    }
    tracing::info!("shutting down");
    // A turn holds its websocket open and a graceful shutdown waits for every
    // connection, so a stop that was asked for while one runs would hang
    // instead of stopping. Whoever asked was told what was running and said so
    // anyway; the store is crash-safe by design, and the address file is the
    // one thing that would be left behind.
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_secs(5)).await;
        tracing::warn!("a connection is still open five seconds on; exiting anyway");
        if published_address {
            std::fs::remove_file(rook_core::paths::daemon_address_file()).ok();
        }
        std::process::exit(0);
    });
}

/// One home for every test in this *binary*, set once.
///
/// `ROOK_HOME` belongs to the process, so a test that sets its own moves the
/// config and the secrets out from under whichever test is reading them — which
/// passes alone and fails in parallel, as such a thing does. It lived in
/// `api.rs` and said "every test in this file"; the hazard was never the file.
/// A test added over here set its own and took the secrets test down with it.
///
/// The store is still per test: redb takes one writer, and two tests sharing a
/// path would fight over it.
#[cfg(test)]
pub(crate) fn shared_home() -> &'static std::path::Path {
    static HOME: std::sync::OnceLock<tempfile::TempDir> = std::sync::OnceLock::new();
    HOME.get_or_init(|| {
        let dir = tempfile::tempdir().unwrap();
        // SAFETY: set once, before any test has a second thread reading it.
        unsafe { std::env::set_var("ROOK_HOME", dir.path()) };
        dir
    })
    .path()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The address file is what every window waits for, so anything on the way
    /// to it is paid by all of them. Detecting the machine — sixteen processes,
    /// among them a JVM — was on that path for two compile-time constants, and
    /// on the Windows runner it was slow enough that `rookd never published its
    /// address` failed the daemon tests twice.
    ///
    /// Asked of `about` rather than of a stopwatch: a deadline in a test is a
    /// guess about a machine, and three CI failures here were exactly that.
    #[test]
    fn starting_up_does_not_probe_the_machine() {
        let workspace = tempfile::tempdir().unwrap();
        let _ = crate::shared_home();
        let rook = Rook::open(Some(workspace.path().to_path_buf())).unwrap();

        let about = about(&rook);
        assert_eq!(about.os, std::env::consts::OS, "and it still says what it is running on");
        assert!(
            !rook.machine_probed(),
            "the daemon probed the machine before publishing its address, which every window waits for"
        );
    }

    /// A window never reads a half-written address.
    ///
    /// `fs::write` creates the file and then fills it. A window that reads it
    /// in between finds nothing and decides no daemon is answering — and then
    /// cannot open at all, because starting one fails on the store lock the
    /// running daemon holds, and so does falling back to taking the store
    /// itself. The gate caught the empty read.
    #[test]
    fn the_address_a_window_reads_is_whole_or_it_is_the_old_one() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("rookd.addr");
        std::fs::write(&path, "http://127.0.0.1:1111").unwrap();
        // A second name for the same file: it keeps the old address only if the
        // old file was replaced rather than emptied and refilled.
        let was = dir.path().join("what-a-window-had-open");
        std::fs::hard_link(&path, &was).unwrap();

        publish_address(&path, "http://127.0.0.1:2222");

        assert_eq!(std::fs::read_to_string(&path).unwrap(), "http://127.0.0.1:2222");
        assert_eq!(
            std::fs::read_to_string(&was).unwrap(),
            "http://127.0.0.1:1111",
            "the file that was there was replaced, not emptied under whoever was reading it"
        );
        assert!(!path.with_extension("addr.incoming").exists(), "and nothing is left beside it");
    }
}
