//! Where the CLI reads from.
//!
//! The index allows one writer, and `rookd` holds it while it runs. Rather than
//! telling the user to stop the daemon, a read goes over its API and prints the
//! same thing — the difference should not be visible unless something fails.

use crate::remote::escaped;
use anyhow::{Context, Result, bail};
use serde::de::DeserializeOwned;

use rook_core::search::Found;
use rook_core::{Rook, SessionSummary, TranscriptEntry, paths};
use rook_proto::Page;
use rook_skills::{SkillCard, SkillDetail};
use rook_store::{ObjectRow, RefRow, StoreStats};

pub enum Source {
    /// Shared rather than owned: the TUI hands the same engine to every turn
    /// it runs, and a turn outlives the call that started it.
    Local(std::sync::Arc<Rook>),
    Daemon(Daemon),
}

impl Source {
    /// A source for a window that expects other windows.
    ///
    /// The store takes one writer and a `tui` that takes it serves nobody, so
    /// the second window was an error message however many projects somebody
    /// works in. This makes sure there is a daemon — starting one if there is
    /// none — and works through it, which makes every window the same kind of
    /// client and takes nothing from the others when one is closed.
    ///
    /// Falling back to the store itself where no daemon can be had: one window
    /// with no `rookd` beside it is still the ordinary case on a machine where
    /// the binary was installed alone.
    pub fn shared(workspace: Option<std::path::PathBuf>) -> Result<(Self, Option<String>)> {
        if let Some(mut daemon) = Daemon::running() {
            daemon.workspace = asked_about(workspace.clone());
            // An upgrade leaves the running daemon on the old code, and every
            // window keeps working — at the previous version. Said on the way
            // in, because the alternative is finding out from a fix that did
            // not take.
            let note = daemon.replaced.then(|| {
                format!(
                    "the rookd at {} started before this build was installed —                      `rook daemon restart` runs the new one",
                    daemon.base
                )
            });
            return Ok((Self::Daemon(daemon), note));
        }
        let Some((mut child, started)) = start_daemon(None) else {
            return Ok((Self::open(workspace)?, None));
        };
        if let Some(mut daemon) = came_up(&mut child) {
            daemon.workspace = asked_about(workspace.clone());
            return Ok((Self::Daemon(daemon), Some(started)));
        }
        let _ = child.kill();
        // It did not come up. The direct path says what is actually wrong, and
        // a window that opens is better than a window that explains.
        Ok((Self::open(workspace)?, None))
    }

    /// Start one and wait for it, for `rook daemon start` and the restart that
    /// is a stop and this.
    ///
    /// `on_port` is how a restart keeps the address every open window is
    /// holding: they read it once, when they attached, and a daemon that comes
    /// back somewhere else has stranded all of them.
    pub fn start_a_daemon(on_port: Option<u16>) -> Result<String> {
        let Some((mut child, beside)) = start_daemon(on_port) else {
            bail!("no `rookd` next to this binary — install the two together")
        };
        match came_up(&mut child) {
            Some(daemon) => Ok(daemon.base),
            None => {
                let _ = child.kill();
                bail!("`{beside}` did not come up; what it says is in {}", paths::logs_dir().display())
            }
        }
    }

    /// Local unless the store is locked and a daemon is reachable, which is the
    /// only case the fallback is for: any other failure is the user's to see.
    pub fn open(workspace: Option<std::path::PathBuf>) -> Result<Self> {
        let here = asked_about(workspace.clone());
        match Rook::open(workspace) {
            Ok(rook) => Ok(Self::Local(std::sync::Arc::new(rook))),
            Err(e) if is_locked(&e) => match Daemon::running() {
                Some(mut daemon) => {
                    daemon.workspace = here;
                    // On stderr, so `--json` output stays machine-readable, and
                    // said at all because the answer may be a moment stale.
                    eprintln!("using the running rookd at {}", daemon.base);
                    Ok(Self::Daemon(daemon))
                }
                None => Err(e.into()),
            },
            Err(e) => Err(e.into()),
        }
    }

    /// The workspace being worked in, which both kinds know: a routed source
    /// was opened against a path even though it does not hold the store.
    pub fn workspace(&self) -> &std::path::Path {
        match self {
            Self::Local(rook) => &rook.workspace,
            Self::Daemon(daemon) => &daemon.workspace,
        }
    }

    pub fn drain_command(&self, arguments: &str) -> Result<rook_core::drain::View> {
        anyhow::ensure!(arguments.len() <= 4096, "daemon arguments exceed 4096 bytes");
        let daemon = match self {
            Self::Daemon(daemon) => daemon,
            Self::Local(_) => anyhow::bail!("daemon is not running; use rook daemon start"),
        };
        let action = if arguments.trim_start().starts_with('{') {
            Some(serde_json::from_str::<rook_core::drain::Action>(arguments)?)
        } else {
            let parts: Vec<_> = arguments.split_whitespace().collect();
            match parts.as_slice() {
                [] | ["status"] => None,
                ["cancel", id] => Some(rook_core::drain::Action::Cancel { id: (*id).into() }),
                [action @ ("drain" | "restart")] | [action @ ("drain" | "restart"), _] => {
                    let timeout_secs =
                        parts.get(1).map(|value| value.parse::<u64>()).transpose()?.unwrap_or(300);
                    Some(rook_core::drain::Action::Start {
                        id: rook_store::format_session_id(rook_store::new_session_id()),
                        timeout_secs,
                        restart: *action == "restart",
                    })
                }
                _ => anyhow::bail!(
                    "use /daemon status|drain [seconds]|restart [seconds]|cancel ID, or exact JSON"
                ),
            }
        };
        let body = action.map(serde_json::to_value).transpose()?;
        daemon.request_bounded("/api/daemon/drain", body.as_ref(), 16384)
    }

    pub fn delegated_results(&self, session: u128) -> Result<Vec<rook_core::delegated_results::Receipt>> {
        match self {
            Self::Local(rook) => Ok(rook.delegated_results(session)?),
            Self::Daemon(daemon) => daemon.request_bounded(
                &format!("/api/sessions/{}/delegated-results", rook_store::format_session_id(session)),
                None,
                8 * 1024 * 1024,
            ),
        }
    }

    pub fn last_answer(&self, session: u128, summary: bool) -> Result<rook_core::last_answer::Answer> {
        match self {
            Self::Local(rook) => Ok(rook.last_answer(session, summary)?),
            Self::Daemon(daemon) => daemon.request_bounded(
                &format!(
                    "/api/sessions/{}/last-answer?summary={summary}",
                    rook_store::format_session_id(session)
                ),
                None,
                512 * 1024,
            ),
        }
    }

    pub fn model_selection(&self, session: u128) -> Result<rook_core::model_selection::View> {
        match self {
            Self::Local(rook) => Ok(rook.model_selection(session)?),
            Self::Daemon(d) => d.request_bounded(
                &format!("/api/sessions/{}/model-selection", rook_store::format_session_id(session)),
                None,
                8192,
            ),
        }
    }
    pub fn select_model(
        &self,
        session: u128,
        request: &rook_core::model_selection::Request,
    ) -> Result<rook_core::model_selection::Receipt> {
        match self {
            Self::Local(rook) => Ok(rook.select_model(session, request)?),
            Self::Daemon(d) => d.request_bounded(
                &format!("/api/sessions/{}/model-selection", rook_store::format_session_id(session)),
                Some(&serde_json::to_value(request)?),
                8192,
            ),
        }
    }
    pub fn attention(&self, query: &rook_core::attention::Query) -> Result<rook_core::attention::Page> {
        match self {
            Self::Local(rook) => Ok(rook.attention_page(query, false, |_| None)?),
            Self::Daemon(d) => d.request_bounded(
                &format!(
                    "/api/attention?limit={}{}",
                    query.count(),
                    query.after.as_ref().map(|id| format!("&after={}", escaped(id))).unwrap_or_default()
                ),
                None,
                262144,
            ),
        }
    }

    pub fn export_preview(&self, session: u128, text: &str) -> Result<String> {
        let request = rook_core::conversation_export::arguments(text)?;
        Ok(self.conversation_export(session, &request)?.preview_json()?)
    }

    pub fn model_calls(
        &self,
        session: u128,
        request: &rook_core::model_calls::ReadRequest,
    ) -> Result<rook_core::model_calls::Artifact> {
        match self {
            Self::Local(rook) => Ok(rook.model_calls(session, request)?),
            Self::Daemon(d) => d.request_bounded(
                &format!("/api/sessions/{}/model-calls", rook_store::format_session_id(session)),
                Some(&serde_json::to_value(request)?),
                4 * 1024 * 1024,
            ),
        }
    }

    pub fn conversation_export(
        &self,
        session: u128,
        request: &rook_core::conversation_export::Request,
    ) -> Result<rook_core::conversation_export::Export> {
        match self {
            Self::Local(rook) => Ok(rook.conversation_export(session, request)?),
            Self::Daemon(d) => d.request_bounded(
                &format!("/api/sessions/{}/export", rook_store::format_session_id(session)),
                Some(&serde_json::to_value(request)?),
                32 * 1024 * 1024,
            ),
        }
    }

    pub fn session_recall(
        &self,
        request: &rook_core::session_recall::Request,
    ) -> Result<rook_core::session_recall::Response> {
        match self {
            Self::Local(rook) => Ok(rook.session_recall(request)?),
            Self::Daemon(daemon) => daemon.request_bounded(
                &format!("/api/history/recall?workspace={}", escaped(&daemon.workspace.to_string_lossy())),
                Some(&serde_json::to_value(request)?),
                128 * 1024,
            ),
        }
    }

    pub fn telegram_command(&self, text: &str) -> Result<String> {
        let request = rook_core::telegram::arguments(text)?;
        let result = match self {
            Self::Local(rook) => rook.telegram_request(request)?,
            Self::Daemon(daemon) => {
                daemon.request_bounded("/api/telegram", Some(&serde_json::to_value(request)?), 1024 * 1024)?
            }
        };
        Ok(serde_json::to_string_pretty(&result)?)
    }
    pub fn mcp_apps_command(&self, session: u128, text: &str) -> Result<String> {
        let request = rook_core::mcp_apps::arguments(text)?;
        let reply = match self {
            Self::Local(rook) => {
                if !matches!(request, rook_core::mcp_apps::Request::List) {
                    anyhow::bail!(
                        "Stateful MCP Apps require the daemon; open the browser frontend or attach to rookd"
                    );
                }
                let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build()?;
                runtime.block_on(async {
                    let manager = rook.connect_mcp().await;
                    let policy = rook_core::agent::policy_for(&rook.config);
                    let vault = rook_core::Vault::load().unwrap_or_else(|_| rook_core::Vault::empty());
                    let reply = rook.mcp_app_request(session, &manager, &policy, &vault, request).await;
                    manager.shutdown().await;
                    reply
                })?
            }
            Self::Daemon(d) => d.request_bounded(
                &format!("/api/sessions/{}/mcp-apps", rook_store::format_session_id(session)),
                Some(&serde_json::to_value(request)?),
                524288,
            )?,
        };
        Ok(serde_json::to_string_pretty(&reply)?)
    }

    pub fn presets_command(&self, text: &str) -> Result<String> {
        let request = rook_core::presets::arguments(text)?;
        let reply = match self {
            Self::Local(rook) => rook.preset_request(request)?,
            Self::Daemon(daemon) => {
                daemon.request_bounded("/api/presets", Some(&serde_json::to_value(request)?), 524288)?
            }
        };
        Ok(serde_json::to_string_pretty(&reply)?)
    }

    pub fn events_command(&self, text: &str) -> Result<String> {
        let request = rook_core::inbound::arguments(text)?;
        let result = match self {
            Self::Local(rook) => rook.event_request(request)?,
            Self::Daemon(daemon) => {
                daemon.request_bounded("/api/events", Some(&serde_json::to_value(request)?), 1024 * 1024)?
            }
        };
        Ok(serde_json::to_string_pretty(&result)?)
    }

    pub fn recipes_command(&self, session: u128, text: &str) -> Result<String> {
        let request = rook_core::composite_recipes::arguments(text)?;
        let reply = match self {
            Self::Local(rook) => rook.composite_request(session, request)?,
            Self::Daemon(daemon) => daemon.request_bounded(
                &format!("/api/sessions/{}/recipes", rook_store::format_session_id(session)),
                Some(&serde_json::to_value(request)?),
                1024 * 1024,
            )?,
        };
        Ok(serde_json::to_string_pretty(&reply)?)
    }
    pub fn environment_command(&self, session: u128, text: &str) -> Result<String> {
        let request = rook_core::environments::arguments(text)?;
        let result = match self {
            Self::Local(rook) => {
                let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build()?;
                runtime.block_on(rook.environment_request(session, request))?
            }
            Self::Daemon(daemon) => daemon.request_bounded(
                &format!("/api/sessions/{}/environment", rook_store::format_session_id(session)),
                Some(&serde_json::to_value(request)?),
                65536,
            )?,
        };
        Ok(serde_json::to_string_pretty(&result)?)
    }

    pub fn learning_command(&self, session: u128, text: &str) -> Result<String> {
        let request = rook_core::learning::arguments(text)?;
        let result = match self {
            Self::Local(rook) => {
                let vault = std::sync::Arc::new(rook_core::Vault::load()?);
                let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build()?;
                runtime.block_on(rook.learning_request(session, request, vault))?
            }
            Self::Daemon(daemon) => daemon.request_bounded(
                &format!("/api/sessions/{}/learning", rook_store::format_session_id(session)),
                Some(&serde_json::to_value(request)?),
                8 * 1024 * 1024,
            )?,
        };
        Ok(serde_json::to_string_pretty(&result)?)
    }

    pub fn experiment_command(&self, session: u128, text: &str) -> Result<String> {
        let request = rook_core::experiments::arguments(text)?;
        let result = match self {
            Self::Local(rook) => {
                anyhow::ensure!(
                    !matches!(request, rook_core::experiments::Request::Run { wait: false, .. }),
                    "detached experiment runs require the daemon; use wait:true locally"
                );
                let vault = std::sync::Arc::new(rook_core::Vault::load()?);
                let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build()?;
                runtime.block_on(rook.experiment_request(session, request, vault))?
            }
            Self::Daemon(daemon) => daemon.request_bounded(
                &format!("/api/sessions/{}/experiments", rook_store::format_session_id(session)),
                Some(&serde_json::to_value(request)?),
                8 * 1024 * 1024,
            )?,
        };
        Ok(serde_json::to_string_pretty(&result)?)
    }

    pub fn shell_undo_command(&self, session: u128, text: &str) -> Result<String> {
        let request = rook_core::shell_undo::arguments(text)?;
        let result = match self {
            Self::Local(rook) => rook.shell_undo_request(session, request)?,
            Self::Daemon(daemon) => daemon.request_bounded(
                &format!("/api/sessions/{}/shell-undo", rook_store::format_session_id(session)),
                Some(&serde_json::to_value(request)?),
                8 * 1024 * 1024,
            )?,
        };
        Ok(serde_json::to_string_pretty(&result)?)
    }

    pub fn review_request(
        &self,
        session: u128,
        request: rook_core::review::Request,
    ) -> Result<serde_json::Value> {
        match self {
            Self::Local(rook) => {
                let vault = rook_core::Vault::load()?;
                let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build()?;
                Ok(runtime.block_on(rook.review_request(session, request, &vault))?)
            }
            Self::Daemon(daemon) => daemon.request_bounded(
                &format!("/api/sessions/{}/reviews", rook_store::format_session_id(session)),
                Some(&serde_json::to_value(request)?),
                8 * 1024 * 1024,
            ),
        }
    }
    pub fn review_command(&self, session: u128, text: &str) -> Result<String> {
        Ok(serde_json::to_string_pretty(&self.review_request(session, rook_core::review::arguments(text)?)?)?)
    }

    /// Where the daemon answers, when one is holding the store: the address a
    /// second window opens its chat socket to.
    pub fn daemon_base(&self) -> Option<&str> {
        match self {
            Self::Local(_) => None,
            Self::Daemon(daemon) => Some(&daemon.base),
        }
    }

    /// The engine in this process, when the store is held here — and `None`
    /// when a daemon holds it, which is what a front end has to branch on
    /// before it can run a turn.
    pub fn here(&self) -> Option<&std::sync::Arc<Rook>> {
        match self {
            Self::Local(rook) => Some(rook),
            Self::Daemon(_) => None,
        }
    }

    /// The engine itself, when there is one here.
    ///
    /// No command needs this to do its work any more — every one of them
    /// routes. What is left is the detail `store maintain` prints beside the
    /// report, which counts sessions in a store this process may not have:
    /// routed, it says the number and stops rather than guessing, which is the
    /// difference between a shorter answer and a wrong one.
    pub fn local(&self) -> Result<&Rook> {
        match self {
            Self::Local(rook) => Ok(rook),
            Self::Daemon(daemon) => bail!(
                "`rookd` is running at {} and holds the store's single write lock. \
                 Stop it to run this command.",
                daemon.base
            ),
        }
    }

    pub fn stats(&self) -> Result<StoreStats> {
        match self {
            Self::Local(rook) => Ok(rook.stats()?),
            Self::Daemon(d) => d.get("/api/store/stats"),
        }
    }

    pub fn objects(&self, kind: Option<rook_store::Kind>, limit: usize) -> Result<Vec<ObjectRow>> {
        match self {
            Self::Local(rook) => Ok(rook.store.object_rows(kind, limit)?),
            Self::Daemon(d) => {
                let kind = kind.map(|k| format!("&kind={}", k.as_str())).unwrap_or_default();
                Ok(d.get::<Page<ObjectRow>>(&format!("/api/store/objects?limit={limit}{kind}"))?.items)
            }
        }
    }

    pub fn refs(&self, prefix: &str) -> Result<Vec<RefRow>> {
        match self {
            Self::Local(rook) => Ok(rook.store.ref_rows(prefix)?),
            Self::Daemon(d) => {
                Ok(d.get::<Page<RefRow>>(&format!("/api/store/refs?prefix={}", escaped(prefix)))?.items)
            }
        }
    }

    /// One object's bytes. `max_bytes` is what the caller can take: the daemon
    /// windows a large payload rather than sending all of it, and says so.
    pub fn object(&self, id: &str, max_bytes: usize) -> Result<(Vec<u8>, bool)> {
        match self {
            Self::Local(rook) => {
                let object = rook
                    .store
                    .resolve_prefix(id)?
                    .with_context(|| format!("no object matches {id:?} (or the prefix is ambiguous)"))?;
                Ok((rook.store.get(&object)?, false))
            }
            Self::Daemon(d) => {
                let got: serde_json::Value =
                    d.get(&format!("/api/store/objects/{}?max_bytes={max_bytes}", escaped(id)))?;
                let body = got["body"].as_str().unwrap_or_default().as_bytes().to_vec();
                Ok((body, got["truncated"].as_bool().unwrap_or(false)))
            }
        }
    }

    pub fn sessions(&self) -> Result<Vec<SessionSummary>> {
        match self {
            Self::Local(rook) => Ok(rook.session_summaries()?),
            Self::Daemon(d) => Ok(d.get::<Page<SessionSummary>>("/api/sessions")?.items),
        }
    }

    /// Read one session without depending on the unrelated session listing.
    pub fn session_metadata(&self, session: u128) -> Result<rook_store::SessionMeta> {
        let meta = match self {
            Self::Local(rook) => {
                rook.store.get_session_limited(session, 256 * 1024)?.context("no session there")?
            }
            Self::Daemon(daemon) => daemon.get::<rook_store::SessionMeta>(&format!(
                "/api/sessions/{}",
                rook_store::format_session_id(session)
            ))?,
        };
        anyhow::ensure!(meta.id == session, "the daemon returned a different session");
        Ok(meta)
    }

    /// Keep the same store/daemon, looking at the selected session's project.
    pub fn in_workspace(self, workspace: std::path::PathBuf) -> Self {
        match self {
            Self::Local(rook) => Self::Local(std::sync::Arc::new(rook.for_workspace(workspace))),
            Self::Daemon(mut daemon) => {
                daemon.workspace = workspace;
                Self::Daemon(daemon)
            }
        }
    }

    pub fn catalog(&self, workspace: &std::path::Path) -> Result<Vec<SkillCard>> {
        match self {
            Self::Local(rook) => Ok(rook.catalog()),
            Self::Daemon(d) => {
                Ok(d.get::<Page<SkillCard>>(&format!("/api/skills?workspace={}", here(workspace)))?.items)
            }
        }
    }

    pub fn skill_resource(
        &self,
        name: &str,
        path: &str,
        offset: usize,
        identity: Option<&str>,
        workspace: &std::path::Path,
    ) -> Result<serde_json::Value> {
        match self {
            Self::Local(rook) => {
                let catalog = rook.skill_resources(name)?;
                Ok(serde_json::to_value(rook.read_skill_resource(
                    name,
                    identity.unwrap_or(&catalog.identity),
                    path,
                    offset,
                    8000,
                )?)?)
            }
            Self::Daemon(d) => Ok(d.post(
                &format!("/api/skills/{}/resource?workspace={}", escaped(name), here(workspace)),
                &serde_json::json!({"path":path,"offset":offset,"identity":identity}),
            )?),
        }
    }

    pub fn skill(&self, name: &str, workspace: &std::path::Path) -> Result<SkillDetail> {
        match self {
            Self::Local(rook) => Ok(rook.skills().resolve(name, rook.env())?.detail()),
            Self::Daemon(d) => d.get(&format!("/api/skills/{}?workspace={}", escaped(name), here(workspace))),
        }
    }

    /// Resolve `last` or a whole id, wherever the sessions come from.
    pub fn session_named(&self, spec: &str, workspace: &std::path::Path) -> Result<u128> {
        if !spec.eq_ignore_ascii_case("last") {
            return Ok(rook_core::session_named(spec, workspace, &[])?);
        }
        Ok(rook_core::session_named(spec, workspace, &self.sessions()?)?)
    }

    pub fn search(&self, query: &str, options: &rook_core::search::Search) -> Result<Found> {
        match self {
            Self::Local(rook) => Ok(rook.search(query, options)?),
            Self::Daemon(d) => {
                let mut path = format!("/api/search?q={}&limit={}", escaped(query), options.limit);
                if let Some(session) = options.session {
                    path.push_str(&format!("&session={}", rook_store::format_session_id(session)));
                }
                if options.conversation_only {
                    path.push_str("&conversation=true");
                }
                d.get(&path)
            }
        }
    }

    /// What a session costs in context. The workspace travels with the request:
    /// the window is decided by the model that project configured.
    pub fn context_usage(
        &self,
        session: u128,
        window: Option<usize>,
        workspace: &std::path::Path,
    ) -> Result<rook_core::ContextUsage> {
        match self {
            Self::Local(rook) => Ok(rook.context_usage(session, window)?),
            Self::Daemon(d) => {
                let mut path = format!(
                    "/api/sessions/{}/context?workspace={}",
                    rook_store::format_session_id(session),
                    here(workspace)
                );
                if let Some(window) = window {
                    path.push_str(&format!("&window={window}"));
                }
                d.get(&path)
            }
        }
    }

    pub fn extension_ui_snapshot(
        &self,
        session: u128,
        workspace: &std::path::Path,
    ) -> Result<rook_proto::ChatEvent> {
        match self {
            Self::Local(rook) => Ok(rook.extension_ui_snapshot(session)?),
            Self::Daemon(d) => d.get_bounded(&format!(
                "/api/sessions/{}/extension-ui?workspace={}",
                rook_store::format_session_id(session),
                here(workspace)
            )),
        }
    }

    pub fn changes(&self, session: u128, with_diff: bool) -> Result<rook_core::changes::Changes> {
        match self {
            Self::Local(rook) => Ok(rook.changes(session, with_diff)?),
            Self::Daemon(d) => d.get(&format!(
                "/api/sessions/{}/changes?diff={with_diff}",
                rook_store::format_session_id(session)
            )),
        }
    }

    /// Every fact the agent holds, unscoped.
    ///
    /// Scoping is left to the caller so that both paths do it with the same
    /// code: a listing that narrowed differently depending on where it read from
    /// would be a difference the user can see, which is the one thing routing is
    /// not allowed to be.
    /// The writes the daemon's API already serves. Routed for the same reason
    /// the reads are: the store takes one writer, and a person who has `rookd`
    /// running should not have to stop it to set a goal.
    ///
    /// Each is the same call the daemon would make on its own store, so there
    /// is one implementation and two ways in — which is what keeps the direct
    /// path and the routed one from drifting.
    /// Reading a goal has no endpoint of its own: it is a field of the session
    /// the listing already carries, which is one round trip rather than two
    /// and one thing to keep in step rather than two.
    pub fn goal(&self, session: u128) -> Result<Option<String>> {
        match self {
            Source::Local(rook) => Ok(rook.goal(session)?),
            Source::Daemon(_) => {
                Ok(self.sessions()?.into_iter().find(|s| s.meta.id == session).and_then(|s| s.goal))
            }
        }
    }

    pub fn set_goal(&self, session: u128, goal: &str) -> Result<()> {
        match self {
            Source::Local(rook) => Ok(rook.set_goal(session, goal)?),
            Source::Daemon(daemon) => {
                let id = rook_store::format_session_id(session);
                daemon
                    .post::<serde_json::Value>(
                        &format!("/api/sessions/{id}/goal"),
                        &serde_json::json!({ "goal": goal }),
                    )
                    .map(|_| ())
            }
        }
    }

    pub fn recovery_command(&self, session: u128, arguments: &str) -> Result<String> {
        let arguments = arguments.trim();
        if !arguments.is_empty() {
            let (operation, note) = arguments
                .split_once(' ')
                .ok_or_else(|| anyhow::anyhow!("use /recovery <operation-id> <inspection note>"))?;
            self.acknowledge_operation(session, operation, note)?;
        }
        Ok(serde_json::to_string_pretty(&self.execution(session)?)?)
    }

    pub fn worktree(
        &self,
        parent: u128,
        child: u128,
        token: Option<&str>,
    ) -> Result<rook_core::worktree_recovery::Report> {
        match self {
            Self::Local(rook) => {
                let request = rook_core::worktree_recovery::prepare(rook, parent, child)?;
                let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build()?;
                Ok(runtime.block_on(async {
                    match token {
                        Some(token) => request.restore(token).await,
                        None => request.inspect().await,
                    }
                })?)
            }
            Self::Daemon(daemon) => {
                let path = format!(
                    "/api/sessions/{}/worktrees/{}",
                    rook_store::format_session_id(parent),
                    rook_store::format_session_id(child)
                );
                match token {
                    Some(token) => daemon.request_bounded(
                        &path,
                        Some(&serde_json::json!({"review_token":token})),
                        256 * 1024,
                    ),
                    None => daemon.request_bounded(&path, None, 256 * 1024),
                }
            }
        }
    }

    pub fn worktree_command(&self, parent: u128, arguments: &str) -> Result<String> {
        let (child, token) = crate::commands::sessions::worktree_arguments(arguments)?;
        Ok(serde_json::to_string_pretty(&self.worktree(parent, child, token.as_deref())?)?)
    }

    pub fn execution(&self, session: u128) -> Result<Vec<rook_core::execution::Execution>> {
        match self {
            Self::Local(rook) => Ok(rook.execution(session)?),
            Self::Daemon(daemon) => {
                daemon.get(&format!("/api/sessions/{}/recovery", rook_store::format_session_id(session)))
            }
        }
    }

    pub fn diagnostics(&self, session: u128, logs: bool) -> Result<rook_core::diagnostics::Report> {
        match self {
            Self::Local(rook) => Ok(rook.diagnostics(session, logs)?),
            Self::Daemon(daemon) => daemon.get(&format!(
                "/api/sessions/{}/diagnostics?logs={logs}",
                rook_store::format_session_id(session)
            )),
        }
    }

    pub fn diagnostics_command(&self, session: u128, arguments: &str) -> Result<String> {
        let (logs, path) = crate::commands::sessions::diagnostic_arguments(arguments)?;
        let report = self.diagnostics(session, logs)?;
        Ok(format!("Diagnostics saved to {}", report.save(&path)?.display()))
    }

    pub fn acknowledge_operation(&self, session: u128, operation: &str, note: &str) -> Result<()> {
        match self {
            Self::Local(rook) => Ok(rook.acknowledge_operation(session, operation, note)?),
            Self::Daemon(daemon) => {
                let _: serde_json::Value = daemon.post(
                    &format!("/api/sessions/{}/recovery", rook_store::format_session_id(session)),
                    &serde_json::json!({"operation":operation,"note":note}),
                )?;
                Ok(())
            }
        }
    }

    pub fn rewind(&self, session: u128, to_seq: u64, restore_files: bool) -> Result<rook_core::Rewind> {
        match self {
            Source::Local(rook) => Ok(rook.rewind(session, to_seq, restore_files)?),
            Source::Daemon(daemon) => {
                let id = rook_store::format_session_id(session);
                daemon.post(
                    &format!("/api/sessions/{id}/rewind"),
                    &serde_json::json!({ "to_seq": to_seq, "restore_files": restore_files }),
                )
            }
        }
    }

    pub fn forget(&self, id: &str) -> Result<Option<rook_core::Fact>> {
        match self {
            Source::Local(rook) => Ok(rook.forget(id, Some("removed from the command line".into()))?),
            // The endpoint answers `{"forgot": …}` and 404s for a fact that
            // was not there; both are the same two answers the direct call
            // gives, said differently.
            Source::Daemon(daemon) => {
                match daemon.post::<serde_json::Value>("/api/memory", &serde_json::json!({ "id": id })) {
                    Ok(said) => Ok(serde_json::from_value(said["forgot"].clone()).ok()),
                    Err(e) if e.to_string().contains("404") => Ok(None),
                    Err(e) => Err(e),
                }
            }
        }
    }

    pub fn maintenance(&self, dry_run: bool) -> Result<rook_core::MaintenanceReport> {
        match self {
            Source::Local(rook) => Ok(rook.maintenance(dry_run)?),
            Source::Daemon(daemon) => {
                daemon.post("/api/maintenance", &serde_json::json!({ "dry_run": dry_run }))
            }
        }
    }

    // ------------------------------------------------------------- secrets

    /// What is set, where each comes from, and whether it answers — never a
    /// value. There is no method here that returns one, and no endpoint behind
    /// it that would: that is the property the whole feature rests on.
    pub fn secrets(&self) -> Result<Vec<rook_core::Named>> {
        match self {
            // Read straight off the file rather than through the engine: a
            // window with no daemon still manages secrets, and the file is the
            // user's, not the store's.
            Self::Local(_) => Ok(rook_core::Vault::load()?.named()),
            Self::Daemon(d) => Ok(d.get::<Page<rook_core::Named>>("/api/secrets")?.items),
        }
    }

    pub fn keep_secret(&self, name: &str, value: &str) -> Result<()> {
        match self {
            Self::Local(_) => Ok(rook_core::Vault::load()?.keep(name, value)?),
            Self::Daemon(d) => {
                let _: serde_json::Value =
                    d.post("/api/secrets", &serde_json::json!({ "name": name, "value": value }))?;
                Ok(())
            }
        }
    }

    pub fn refer_secret(&self, name: &str, source: &rook_core::Source) -> Result<()> {
        match self {
            Self::Local(_) => Ok(rook_core::Vault::load()?.refer(name, source)?),
            Self::Daemon(d) => {
                let _: serde_json::Value =
                    d.post("/api/secrets", &serde_json::json!({ "name": name, "source": source.as_str() }))?;
                Ok(())
            }
        }
    }

    pub fn forget_secret(&self, name: &str) -> Result<bool> {
        match self {
            Self::Local(_) => Ok(rook_core::Vault::load()?.forget(name)?),
            Self::Daemon(d) => {
                let said: serde_json::Value =
                    d.post("/api/secrets/forget", &serde_json::json!({ "name": name }))?;
                Ok(said["dropped"].as_bool().unwrap_or(false))
            }
        }
    }

    // ------------------------------------------------------- documentation

    pub fn docs_kept(&self) -> Result<Vec<rook_core::docs::Kept>> {
        match self {
            Self::Local(rook) => Ok(rook.docs_kept()?),
            Self::Daemon(d) => Ok(d.get::<Page<rook_core::docs::Kept>>("/api/docs")?.items),
        }
    }

    pub fn docs(&self, topic: &str, version: Option<&str>) -> Result<Option<rook_core::DocSet>> {
        let version = version.unwrap_or(rook_core::docs::LATEST);
        match self {
            Self::Local(rook) => Ok(rook.docs(topic, Some(version))?),
            // A topic nobody has gathered is not an error here any more than it
            // is there: the caller decides whether to fetch it.
            Self::Daemon(d) => match d.get::<rook_core::DocSet>(&format!(
                "/api/docs/{}?version={}",
                escaped(topic),
                escaped(version)
            )) {
                Ok(set) => Ok(Some(set)),
                Err(e) if e.to_string().contains("404") => Ok(None),
                Err(e) => Err(e),
            },
        }
    }

    /// Sets kept under a name near this one, for a miss that is usually
    /// answered by one of them.
    pub fn docs_like(&self, topic: &str) -> Result<Vec<rook_core::DocSet>> {
        match self {
            Self::Local(rook) => Ok(rook.docs_like(topic)?),
            // Worked out from the listing rather than routed: the daemon
            // already answers what is kept, and a second endpoint for a
            // question this one contains is an endpoint to keep in step.
            Self::Daemon(_) => {
                let mut out = Vec::new();
                for kept in self.docs_kept()? {
                    if rook_core::docs::relates(topic, &kept.topic)
                        && !kept.topic.eq_ignore_ascii_case(topic.trim())
                        && let Some(set) = self.docs(&kept.topic, Some(&kept.version))?
                    {
                        out.push(set);
                    }
                }
                Ok(out)
            }
        }
    }

    /// Read a topic's documentation off the web and keep it.
    ///
    /// The daemon does the fetching when there is one, because it is the
    /// process that may write to the store — and because the copy is for
    /// everything on this machine, not for the window that asked.
    pub fn gather_docs(
        &self,
        topic: &str,
        version: &str,
    ) -> Result<(String, rook_core::DocSet, Vec<String>)> {
        match self {
            Self::Local(rook) => {
                let sources = rook.doc_sources()?;
                let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build()?;
                // A copy already here is checked against its sources rather
                // than read again: each page is asked for with the validator
                // its server gave, and one that has not moved answers 304 with
                // no body. That is what makes a refresh cheap enough to do.
                match rook.docs(topic, Some(version))? {
                    Some(kept) => {
                        let (reference, checked) = runtime.block_on(rook.recheck_docs(&kept, &sources))?;
                        let notes = said_about(&checked);
                        Ok((reference, checked.set, notes))
                    }
                    None => Ok(runtime.block_on(rook.gather_docs(topic, version, &sources))?),
                }
            }
            Self::Daemon(d) => {
                let said: serde_json::Value = d.post(
                    "/api/docs",
                    &serde_json::json!({ "topic": topic, "version": version, "refresh": true }),
                )?;
                let set: rook_core::DocSet = serde_json::from_value(said["set"].clone())?;
                let mut notes: Vec<String> =
                    serde_json::from_value(said["notes"].clone()).unwrap_or_default();
                // Only when it was a check. A gather has nothing to say about
                // what changed, and saying "none had changed" about a set that
                // did not exist a second ago is a sentence about nothing.
                if said["checked"].as_bool().unwrap_or(false) {
                    let changed: Vec<String> =
                        serde_json::from_value(said["changed"].clone()).unwrap_or_default();
                    notes.insert(0, changed_note(&changed));
                }
                Ok((said["ref"].as_str().unwrap_or_default().to_string(), set, notes))
            }
        }
    }

    pub fn forget_docs(&self, topic: &str, version: Option<&str>) -> Result<usize> {
        match self {
            Self::Local(rook) => Ok(rook.forget_docs(topic, version)?),
            Self::Daemon(d) => {
                let said: serde_json::Value =
                    d.post("/api/docs/forget", &serde_json::json!({ "topic": topic, "version": version }))?;
                Ok(said["dropped"].as_u64().unwrap_or_default() as usize)
            }
        }
    }

    pub fn memory(&self) -> Result<Vec<rook_core::Fact>> {
        match self {
            Self::Local(rook) => Ok(rook.memory()?.facts.clone()),
            Self::Daemon(d) => Ok(d.get::<Page<rook_core::Fact>>("/api/memory?all=true")?.items),
        }
    }

    /// Scored search, which is `recall`'s question asked differently — so the
    /// routed call is the same core function and not the listing endpoint
    /// filtered down.
    pub fn memory_search(
        &self,
        query: &str,
        workspace: &std::path::Path,
    ) -> Result<Vec<rook_core::memory::Hit>> {
        match self {
            Self::Local(rook) => Ok(rook.memory_search(query)?),
            Self::Daemon(d) => Ok(d
                .get::<Page<rook_core::memory::Hit>>(&format!(
                    "/api/memory/search?q={}&workspace={}",
                    escaped(query),
                    here(workspace)
                ))?
                .items),
        }
    }

    pub fn remember(
        &self,
        fact: rook_core::Fact,
        workspace: &std::path::Path,
    ) -> Result<rook_core::memory::Learned> {
        match self {
            Self::Local(rook) => Ok(rook.remember(fact, Some("added from the command line".into()))?),
            // The scope travels as the workspace it is scoped to, because the
            // daemon's own project is not necessarily the one being asked
            // about — a fact filed against the wrong one is not a smaller
            // answer but a different fact.
            Self::Daemon(d) => {
                let said: serde_json::Value = d.post(
                    "/api/memory/add",
                    &serde_json::json!({
                        "text": fact.text,
                        "tags": fact.tags,
                        "global": fact.scope == rook_core::Scope::Global,
                        "pinned": fact.pinned,
                        "workspace": workspace,
                    }),
                )?;
                Ok(serde_json::from_value(said["learned"].clone())?)
            }
        }
    }

    pub fn memory_history(&self) -> Result<Vec<rook_core::MemoryVersion>> {
        match self {
            Self::Local(rook) => Ok(rook.memory_history()?),
            Self::Daemon(d) => Ok(d.get::<Page<rook_core::MemoryVersion>>("/api/memory/history")?.items),
        }
    }

    pub fn memory_diff(&self, a: &str, b: &str) -> Result<Vec<(rook_core::memory::Change, rook_core::Fact)>> {
        match self {
            Self::Local(rook) => Ok(rook.memory_diff(&rook.object_named(a)?, &rook.object_named(b)?)?),
            Self::Daemon(d) => {
                Ok(d.get::<Page<_>>(&format!("/api/memory/diff?a={}&b={}", escaped(a), escaped(b)))?.items)
            }
        }
    }

    pub fn memory_since(&self, days: i64) -> Result<Vec<(rook_core::memory::Change, rook_core::Fact)>> {
        match self {
            Self::Local(rook) => Ok(rook.memory_since(rook_store::now_unix() - days * 86_400)?),
            Self::Daemon(d) => Ok(d.get::<Page<_>>(&format!("/api/memory/since?days={days}"))?.items),
        }
    }

    pub fn why_skill(&self, name: &str, workspace: &std::path::Path) -> Result<rook_core::SkillWhy> {
        match self {
            Self::Local(rook) => Ok(rook.why_skill(name)?),
            Self::Daemon(d) => {
                d.get(&format!("/api/skills/{}/why?workspace={}", escaped(name), here(workspace)))
            }
        }
    }

    /// What the sources offer, and what could not be reached. The errors come
    /// back with the list because a source that is down and a source with
    /// nothing to offer are the same short list otherwise.
    pub fn skills_offered(
        &self,
        query: &str,
        refresh: bool,
    ) -> Result<(Vec<rook_core::catalog::Offered>, Vec<String>)> {
        match self {
            Self::Local(rook) => Ok(rook.skills_offered(query, refresh)),
            Self::Daemon(d) => {
                let said: serde_json::Value =
                    d.get(&format!("/api/skills/offered?q={}&refresh={refresh}", escaped(query)))?;
                Ok((
                    serde_json::from_value(said["items"].clone())?,
                    serde_json::from_value(said["errors"].clone())?,
                ))
            }
        }
    }

    pub fn skill_history(&self, name: &str) -> Result<Vec<rook_core::SkillVersionRecord>> {
        match self {
            Self::Local(rook) => Ok(rook.skill_history(name)?),
            Self::Daemon(d) => Ok(d
                .get::<Page<rook_core::SkillVersionRecord>>(&format!(
                    "/api/skills/{}/history",
                    escaped(name)
                ))?
                .items),
        }
    }

    pub fn skill_diff(&self, a: &str, b: &str) -> Result<Vec<(String, rook_core::fileset::Change)>> {
        match self {
            Self::Local(rook) => Ok(rook.skill_diff(&rook.object_named(a)?, &rook.object_named(b)?)?),
            Self::Daemon(d) => {
                Ok(d.get::<Page<_>>(&format!("/api/skills/diff?a={}&b={}", escaped(a), escaped(b)))?.items)
            }
        }
    }

    pub fn install_skill(&self, name: &str, origin: Option<&str>) -> Result<std::path::PathBuf> {
        match self {
            Self::Local(rook) => Ok(rook.install_skill_from(name, origin)?),
            Self::Daemon(d) => {
                let said: serde_json::Value =
                    d.post("/api/skills/install", &serde_json::json!({ "name": name, "source": origin }))?;
                Ok(serde_json::from_value(said["path"].clone())?)
            }
        }
    }

    pub fn update_skills(&self) -> Result<Vec<(String, rook_core::Refreshed)>> {
        match self {
            Self::Local(rook) => Ok(rook.update_skills()?),
            Self::Daemon(d) => {
                let said: serde_json::Value = d.post("/api/skills/update", &serde_json::json!({}))?;
                Ok(serde_json::from_value(said["skills"].clone())?)
            }
        }
    }

    pub fn new_skill(&self, name: &str, description: &str) -> Result<std::path::PathBuf> {
        match self {
            Self::Local(rook) => Ok(rook.new_skill(name, description)?),
            Self::Daemon(d) => {
                let said: serde_json::Value = d.post(
                    "/api/skills/new",
                    &serde_json::json!({ "name": name, "description": description }),
                )?;
                Ok(serde_json::from_value(said["dir"].clone())?)
            }
        }
    }

    pub fn capture_skill(
        &self,
        name: &str,
        message: Option<String>,
    ) -> Result<(rook_core::fileset::FileSet, String)> {
        match self {
            Self::Local(rook) => {
                let (set, id) = rook.capture_skill(name, message)?;
                Ok((set, id.to_hex()))
            }
            Self::Daemon(d) => {
                let said: serde_json::Value = d.post(
                    &format!("/api/skills/{}/capture", escaped(name)),
                    &serde_json::json!({ "message": message }),
                )?;
                Ok((
                    serde_json::from_value(said["set"].clone())?,
                    serde_json::from_value(said["object"].clone())?,
                ))
            }
        }
    }

    pub fn rollback_skill(&self, name: &str, object: &str) -> Result<rook_core::Rollback> {
        match self {
            Self::Local(rook) => Ok(rook.rollback_skill(name, &rook.object_named(object)?)?),
            Self::Daemon(d) => d.post(
                &format!("/api/skills/{}/rollback", escaped(name)),
                &serde_json::json!({ "object": object }),
            ),
        }
    }

    pub fn collect_garbage(&self, dry_run: bool) -> Result<rook_store::GcReport> {
        match self {
            Self::Local(rook) => Ok(rook.collect_garbage(dry_run)?),
            Self::Daemon(d) => d.post("/api/store/gc", &serde_json::json!({ "dry_run": dry_run })),
        }
    }

    pub fn prune(&self, dry_run: bool) -> Result<rook_store::PruneReport> {
        match self {
            Self::Local(rook) => Ok(rook.prune(dry_run)?),
            Self::Daemon(d) => d.post("/api/store/prune", &serde_json::json!({ "dry_run": dry_run })),
        }
    }

    pub fn verify(&self) -> Result<Vec<(String, String)>> {
        match self {
            Self::Local(rook) => Ok(rook.verify()?.into_iter().map(|(id, why)| (id.to_hex(), why)).collect()),
            Self::Daemon(d) => {
                let said: serde_json::Value = d.post("/api/store/verify", &serde_json::json!({}))?;
                Ok(said["failed"]
                    .as_array()
                    .map(|rows| {
                        rows.iter()
                            .map(|r| {
                                (
                                    r["object"].as_str().unwrap_or_default().to_string(),
                                    r["why"].as_str().unwrap_or_default().to_string(),
                                )
                            })
                            .collect()
                    })
                    .unwrap_or_default())
            }
        }
    }

    pub fn train_dictionaries(&self) -> Result<Vec<(String, usize)>> {
        match self {
            Self::Local(rook) => Ok(rook.train_dictionaries()?),
            Self::Daemon(d) => {
                let said: serde_json::Value = d.post("/api/store/train", &serde_json::json!({}))?;
                Ok(serde_json::from_value(said["trained"].clone())?)
            }
        }
    }

    /// The new session's id and how many events it carries.
    pub fn fork_session(&self, session: u128, at: u64) -> Result<(String, u64)> {
        match self {
            Self::Local(rook) => {
                let forked = rook.fork_session(session, at)?;
                Ok((rook_store::format_session_id(forked.id), forked.event_count))
            }
            Self::Daemon(d) => {
                let id = rook_store::format_session_id(session);
                let said: serde_json::Value =
                    d.post(&format!("/api/sessions/{id}/fork"), &serde_json::json!({ "at": at }))?;
                Ok((
                    said["id"].as_str().unwrap_or_default().to_string(),
                    said["event_count"].as_u64().unwrap_or(0),
                ))
            }
        }
    }

    pub fn move_session(&self, session: u128, to: &std::path::Path) -> Result<String> {
        match self {
            Self::Local(rook) => Ok(rook.move_session(session, to)?.workspace),
            Self::Daemon(d) => {
                let id = rook_store::format_session_id(session);
                let said: serde_json::Value = d.post(
                    &format!("/api/sessions/{id}/move"),
                    &serde_json::json!({ "to": to.display().to_string() }),
                )?;
                Ok(said["workspace"].as_str().unwrap_or_default().to_string())
            }
        }
    }

    pub(crate) fn queue_page(
        &self,
        session: u128,
        query: &rook_proto::queue::Query,
    ) -> Result<rook_proto::queue::Page> {
        match self {
            Self::Local(rook) => Ok(rook_core::message_queue::view::page(rook, session, query)?),
            Self::Daemon(daemon) => daemon.get_bounded(&format!(
                "/api/sessions/{}/queue?include_finished={}{}",
                rook_store::format_session_id(session),
                query.include_finished,
                query.after.as_ref().map(|after| format!("&after={}", escaped(after))).unwrap_or_default()
            )),
        }
    }
    pub(crate) fn queue_read(&self, session: u128, reference: &str) -> Result<rook_proto::queue::Entry> {
        match self {
            Self::Local(rook) => Ok(rook_core::message_queue::view::read(rook, session, reference)?),
            Self::Daemon(daemon) => daemon.request_bounded(
                &format!(
                    "/api/sessions/{}/queue/{}",
                    rook_store::format_session_id(session),
                    escaped(reference)
                ),
                None,
                16 * 1024 * 1024,
            ),
        }
    }
    pub(crate) fn queue_change(
        &self,
        session: u128,
        change: rook_proto::queue::Change,
    ) -> Result<rook_proto::queue::Entry> {
        match self {
            Self::Local(rook) => Ok(rook_core::message_queue::view::change(rook, session, change)?),
            Self::Daemon(daemon) => daemon.request_bounded(
                &format!("/api/sessions/{}/queue", rook_store::format_session_id(session)),
                Some(&serde_json::to_value(change)?),
                16 * 1024 * 1024,
            ),
        }
    }

    pub fn delete_session(&self, session: u128) -> Result<u64> {
        match self {
            Self::Local(rook) => {
                let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build()?;
                Ok(runtime.block_on(rook.delete_session_notifying(session))?)
            }
            Self::Daemon(d) => {
                let id = rook_store::format_session_id(session);
                let said: serde_json::Value = d.delete(&format!("/api/sessions/{id}"))?;
                Ok(said["events"].as_u64().unwrap_or(0))
            }
        }
    }

    pub fn checkpoint(
        &self,
        name: &str,
        path: Option<&std::path::Path>,
    ) -> Result<(rook_core::fileset::FileSet, String)> {
        match self {
            Self::Local(rook) => {
                let (set, id) = rook.checkpoint(name, path)?;
                Ok((set, id.to_hex()))
            }
            Self::Daemon(d) => {
                let said: serde_json::Value =
                    d.post("/api/checkpoints", &serde_json::json!({ "name": name, "path": path }))?;
                Ok((
                    serde_json::from_value(said["set"].clone())?,
                    serde_json::from_value(said["object"].clone())?,
                ))
            }
        }
    }

    pub fn checkpoints(&self) -> Result<Vec<(String, String)>> {
        match self {
            Self::Local(rook) => {
                Ok(rook.checkpoints()?.into_iter().map(|(n, id)| (n, id.to_hex())).collect())
            }
            Self::Daemon(d) => Ok(d
                .get::<Page<serde_json::Value>>("/api/checkpoints")?
                .items
                .iter()
                .map(|row| {
                    (
                        row["ref"].as_str().unwrap_or_default().to_string(),
                        row["object"].as_str().unwrap_or_default().to_string(),
                    )
                })
                .collect()),
        }
    }

    pub fn restore_checkpoint(&self, object: &str, to: &std::path::Path) -> Result<usize> {
        match self {
            Self::Local(rook) => Ok(rook.restore_checkpoint(&rook.object_named(object)?, to)?),
            Self::Daemon(d) => {
                let said: serde_json::Value =
                    d.post("/api/checkpoints/restore", &serde_json::json!({ "object": object, "to": to }))?;
                Ok(said["restored"].as_u64().unwrap_or(0) as usize)
            }
        }
    }

    /// A private reader for a UI worker. It shares a local engine but gives a
    /// routed reader its own runtime/client so pooled sockets stay on that runtime.
    pub(crate) fn reader(&self) -> Result<Self> {
        Ok(match self {
            Self::Local(rook) => Self::Local(rook.clone()),
            Self::Daemon(d) => Self::Daemon(Daemon {
                base: d.base.clone(),
                replaced: d.replaced,
                workspace: d.workspace.clone(),
                runtime: tokio::runtime::Builder::new_current_thread().enable_all().build()?,
                http: daemon_client(&d.base)?,
                read_bounds: d.read_bounds,
                navigation: None,
            }),
        })
    }

    pub(crate) fn navigation_epoch(&mut self, epoch: u64, current: tokio::sync::watch::Receiver<u64>) {
        if let Self::Daemon(d) = self {
            d.navigation = Some((epoch, current));
        }
    }

    /// Panel refreshes are reads, not long-running routed operations.
    pub(crate) fn panel_reader(&self) -> Result<Self> {
        let mut reader = self.reader()?;
        if let Self::Daemon(daemon) = &mut reader {
            daemon.read_bounds = Some((std::time::Duration::from_secs(15), 32 * 1024 * 1024));
        }
        Ok(reader)
    }

    #[cfg(test)]
    pub(crate) fn panel_fixture(base: String) -> Self {
        rook_llm::init_tls();
        Self::Daemon(Daemon {
            http: daemon_client(&base).unwrap(),
            base,
            replaced: false,
            workspace: std::path::PathBuf::from("."),
            runtime: tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap(),
            read_bounds: None,
            navigation: None,
        })
    }

    pub(crate) fn background_page(
        &self,
        session: u128,
        after: Option<&str>,
        jobs: Option<&rook_tools::jobs::Jobs>,
    ) -> Result<rook_core::background::Page> {
        let after = after
            .map(|id| {
                rook_store::parse_session_id(id)
                    .map(rook_store::format_session_id)
                    .ok_or_else(|| anyhow::anyhow!("invalid background scan cursor"))
            })
            .transpose()?;
        match self {
            Self::Local(rook) => {
                Ok(rook_core::background::page(rook, session, &rook_core::branches::Query { after }, jobs)?)
            }
            Self::Daemon(d) => d.get_bounded(&format!(
                "/api/sessions/{}/background{}",
                rook_store::format_session_id(session),
                after.map(|after| format!("?after={after}")).unwrap_or_default()
            )),
        }
    }
    pub(crate) fn background_command(
        &self,
        session: u128,
        arguments: &str,
        jobs: Option<&rook_tools::jobs::Jobs>,
    ) -> Result<String> {
        let (session, after) = crate::commands::sessions::background_arguments(session, arguments)?;
        Ok(rook_core::background::describe(&self.background_page(session, after.as_deref(), jobs)?))
    }

    pub(crate) fn branch_page(
        &self,
        session: u128,
        after: Option<&str>,
    ) -> Result<rook_core::branches::Page> {
        let after = after
            .map(|id| {
                rook_store::parse_session_id(id)
                    .map(rook_store::format_session_id)
                    .ok_or_else(|| anyhow::anyhow!("invalid branch scan cursor"))
            })
            .transpose()?;
        match self {
            Self::Local(rook) => {
                Ok(rook_core::branches::page(rook, session, &rook_core::branches::Query { after })?)
            }
            Self::Daemon(d) => d.get_bounded(&format!(
                "/api/sessions/{}/tree{}",
                rook_store::format_session_id(session),
                after.map(|after| format!("?after={after}")).unwrap_or_default()
            )),
        }
    }

    pub(crate) fn branch_from_event(&self, session: u128, event: u64) -> Result<rook_core::branches::Forked> {
        match self {
            Self::Local(rook) => Ok(rook_core::branches::from_event(rook, session, event)?),
            Self::Daemon(d) => d.request_bounded(
                &format!("/api/sessions/{}/branch", rook_store::format_session_id(session)),
                Some(&serde_json::json!({ "event": event })),
                rook_core::attachments::MAX_FRAME_BYTES,
            ),
        }
    }

    pub(crate) fn rename_branch(&self, session: u128, title: &str) -> Result<rook_core::branches::Node> {
        match self {
            Self::Local(rook) => Ok(rook_core::branches::rename(rook, session, title)?),
            Self::Daemon(d) => d.request_bounded(
                &format!("/api/sessions/{}/rename", rook_store::format_session_id(session)),
                Some(&serde_json::json!({ "title": title })),
                8192,
            ),
        }
    }

    pub(crate) fn transfer_branch_summary_at(
        &self,
        source: u128,
        target: u128,
        through: Option<u64>,
        text: &str,
    ) -> Result<u64> {
        match self {
            Self::Local(rook) => {
                Ok(rook_core::branches::transfer_summary_at(rook, source, target, through, text)?)
            }
            Self::Daemon(d) => {
                let reply: serde_json::Value = d.request_bounded(
                    &format!("/api/sessions/{}/summary", rook_store::format_session_id(target)),
                    Some(
                        &serde_json::json!({ "source": rook_store::format_session_id(source), "text": text, "source_through": through }),
                    ),
                    8192,
                )?;
                reply["event"].as_u64().ok_or_else(|| anyhow::anyhow!("summary response has no event number"))
            }
        }
    }

    pub(crate) fn branch_summary_draft(
        &self,
        source: u128,
        target: u128,
    ) -> Result<rook_core::branches::SummaryDraft> {
        match self {
            Self::Local(rook) => Ok(rook_core::branches::draft_summary(rook, source, target)?),
            Self::Daemon(d) => d.get_bounded(&format!(
                "/api/sessions/{}/summary-draft?source={}",
                rook_store::format_session_id(target),
                rook_store::format_session_id(source)
            )),
        }
    }

    pub(crate) fn branch_summary_suggest(
        &self,
        source: u128,
        target: u128,
    ) -> Result<rook_core::branches::SummaryDraft> {
        match self {
            Self::Local(rook) => {
                let suggestion = rook_core::branches::prepare_summary_suggestion(rook, source, target)?;
                let generated = std::thread::Builder::new()
                    .name("branch-summarizer".into())
                    .stack_size(8 * 1024 * 1024)
                    .spawn(move || -> Result<_> {
                        let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build()?;
                        Ok(runtime.block_on(suggestion.generate())?)
                    })?
                    .join()
                    .map_err(|_| anyhow::anyhow!("branch summarizer stopped unexpectedly"))??;
                Ok(generated)
            }
            Self::Daemon(d) => d.request_bounded(
                &format!("/api/sessions/{}/summary-suggest", rook_store::format_session_id(target)),
                Some(&serde_json::json!({ "source": rook_store::format_session_id(source) })),
                24 * 1024,
            ),
        }
    }

    pub(crate) fn bookmarks(&self, session: u128) -> Result<rook_core::branches::Bookmarks> {
        match self {
            Self::Local(rook) => Ok(rook_core::branches::bookmarks(rook, session)?),
            Self::Daemon(d) => {
                d.get_bounded(&format!("/api/sessions/{}/bookmarks", rook_store::format_session_id(session)))
            }
        }
    }

    pub(crate) fn mark_bookmark(
        &self,
        session: u128,
        event: u64,
        label: &str,
    ) -> Result<rook_core::branches::Bookmarks> {
        match self {
            Self::Local(rook) => Ok(rook_core::branches::mark(rook, session, event, label)?),
            Self::Daemon(d) => d.request_bounded(
                &format!("/api/sessions/{}/bookmarks", rook_store::format_session_id(session)),
                Some(&serde_json::json!({ "event": event, "label": label })),
                2 * 1024 * 1024,
            ),
        }
    }

    pub(crate) fn turn_results(&self, session: u128, before: Option<u64>) -> Result<rook_core::turns::Page> {
        match self {
            Self::Local(rook) => {
                Ok(rook_core::turns::page(rook, session, &rook_core::turns::Query { before })?)
            }
            Self::Daemon(d) => d.get_bounded(&format!(
                "/api/sessions/{}/turns{}",
                rook_store::format_session_id(session),
                before.map(|n| format!("?before={n}")).unwrap_or_default()
            )),
        }
    }

    pub fn transcript_page(
        &self,
        session: u128,
        q: &rook_core::transcript::PageRequest,
    ) -> Result<rook_core::transcript::Page> {
        match self {
            Self::Local(rook) => Ok(rook.transcript_page(session, q)?),
            Self::Daemon(d) => {
                let mut path = format!("/api/sessions/{}/history?", rook_store::format_session_id(session));
                if let Some(from) = q.from {
                    path.push_str(&format!("&from={from}"));
                }
                if let Some(before) = q.before {
                    path.push_str(&format!("&before={before}"));
                }
                if let Some(limit) = q.limit {
                    path.push_str(&format!("&limit={limit}"));
                }
                d.get_bounded(&path)
            }
        }
    }
    pub fn transcript_search(
        &self,
        session: u128,
        query: &str,
        cursor: rook_core::transcript::Cursor,
    ) -> Result<rook_core::transcript::Matches> {
        match self {
            Self::Local(rook) => Ok(rook.transcript_search(session, query, cursor)?),
            Self::Daemon(d) => {
                let mut path = format!(
                    "/api/sessions/{}/history/search?q={}&seq={}&offset={}",
                    rook_store::format_session_id(session),
                    escaped(query),
                    cursor.seq,
                    cursor.offset
                );
                if let Some(through) = cursor.through {
                    path.push_str(&format!("&through={through}"));
                }
                d.get_bounded(&path)
            }
        }
    }
    pub fn transcript_entry(
        &self,
        session: u128,
        seq: u64,
        offset: u64,
    ) -> Result<rook_core::transcript::EntryPage> {
        match self {
            Self::Local(rook) => Ok(rook.transcript_entry(session, seq, offset)?),
            Self::Daemon(d) => d.get_bounded(&format!(
                "/api/sessions/{}/history/{seq}?offset={offset}",
                rook_store::format_session_id(session)
            )),
        }
    }
    pub(crate) fn transcript_image(
        &self,
        session: u128,
        seq: u64,
        index: usize,
    ) -> Result<rook_core::transcript::SavedToolImage> {
        anyhow::ensure!(
            index < rook_llm::images::MAX_IMAGES_PER_MESSAGE,
            "image index must be between 0 and 3"
        );
        match self {
            Self::Local(rook) => Ok(rook.transcript_image(session, seq, index)?),
            Self::Daemon(d) => d.request_bounded(
                &format!(
                    "/api/sessions/{}/history/{seq}/images/{index}",
                    rook_store::format_session_id(session)
                ),
                None,
                rook_core::transcript::IMAGE_RESPONSE_BYTES,
            ),
        }
    }
    pub fn transcript_quote(
        &self,
        session: u128,
        seq: u64,
        offset: u64,
    ) -> Result<rook_core::transcript::Quote> {
        match self {
            Self::Local(rook) => Ok(rook.transcript_quote(session, seq, offset)?),
            Self::Daemon(d) => d.get_bounded(&format!(
                "/api/sessions/{}/history/{seq}/quote?offset={offset}",
                rook_store::format_session_id(session)
            )),
        }
    }

    pub fn transcript(
        &self,
        session: u128,
        from: u64,
        limit: usize,
        max_body: usize,
    ) -> Result<Vec<TranscriptEntry>> {
        match self {
            Self::Local(rook) => Ok(rook.transcript(session, from, limit, max_body)?),
            Self::Daemon(d) => Ok(d
                .get::<Page<TranscriptEntry>>(&format!(
                    "/api/sessions/{}/transcript?from={from}&limit={limit}&max_body={max_body}",
                    rook_store::format_session_id(session)
                ))?
                .items),
        }
    }
}

/// The project a command is about: what was asked for, else where it was run.
pub(crate) fn asked_about(workspace: Option<std::path::PathBuf>) -> std::path::PathBuf {
    workspace.or_else(|| std::env::current_dir().ok()).unwrap_or_else(|| std::path::PathBuf::from("."))
}

pub(crate) fn ensure_acp_daemon() -> Result<bool> {
    if Daemon::running().is_some() {
        return Ok(true);
    }
    if rookd_beside_us().is_none() {
        return Ok(false);
    }
    // Simultaneous first turns must wait for the same daemon to publish its address.
    paths::ensure_dirs()?;
    let lock =
        std::fs::OpenOptions::new().create(true).append(true).open(paths::home().join("acp-start.lock"))?;
    lock.lock()?;
    if Daemon::running().is_none() {
        Source::start_a_daemon(None)?;
    }
    Ok(true)
}

/// Start `rookd` beside this binary, detached, and say where it came from.
///
/// Beside rather than on the `PATH`: the two are installed together and a
/// second `rookd` from somewhere else would open a different store. Its output
/// does not come back here — a line printed into a terminal a TUI is drawing in
/// is a line that corrupts the screen — but it goes to the log rather than to
/// nowhere.
///
/// Stderr in particular. `panic = "abort"` is set for release, so a panic on
/// any worker takes the whole daemon and every turn it was holding, and the one
/// line that says which panic it was is printed by the runtime on stderr and
/// nowhere else — not through `tracing`, so the log file never saw it. One did:
/// a daemon aborted at 00:24, a turn a thousand steps deep stopped mid-sentence
/// with nothing written in its session, and all that was left of the reason was
/// a stripped address in a crash report.
fn start_daemon(on_port: Option<u16>) -> Option<(std::process::Child, String)> {
    let beside = rookd_beside_us()?;
    let mut command = std::process::Command::new(&beside);
    command
        // A port the system picks, not the default one: the address file is how
        // anyone finds it, and a fixed port collides with whatever else is on
        // it — including a daemon somebody started for a different `ROOK_HOME`.
        // Except where a caller names the one that was just released, which is
        // what makes a restart invisible to the windows already attached.
        .args(["--port", &on_port.unwrap_or(0).to_string()])
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(
            match rook_core::telemetry::open_named(
                &paths::logs_dir(),
                rook_core::telemetry::PANICS,
                rook_core::Config::load().map(|c| c.telemetry.max_log_bytes).unwrap_or(u64::MAX),
            ) {
                // Its own file, not the one `tracing` writes to. It was that one,
                // and every line the daemon logged went into it twice — once from
                // the file layer, once down this stderr — which doubles the length
                // of the thing somebody reads when the daemon is misbehaving. What
                // this file is for is the other half: a panic aborts the release
                // build without `tracing` getting a word in, and the reason is
                // here or nowhere. Empty is the ordinary state of it.
                Some(log) => std::process::Stdio::from(log),
                // A log that cannot be opened is not a reason to refuse to start,
                // which is the rule the log itself follows.
                None => std::process::Stdio::null(),
            },
        );
    // Its own process group, so ctrl-c in this terminal is this window's to
    // handle and does not take the engine every other window is using.
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        command.process_group(0);
    }
    // The same on Windows, and one more thing: a daemon that outlives the
    // command that started it must not hold that command's console or its
    // handles. `rook daemon restart` read to the end of its own output and
    // waited six hours for it, twelve times, because what it had started was
    // still holding the other end.
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const DETACHED_PROCESS: u32 = 0x0000_0008;
        const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;
        command.creation_flags(DETACHED_PROCESS | CREATE_NEW_PROCESS_GROUP);
    }
    // And not this command's handles either. Windows hands a child every
    // inheritable handle the parent holds, not only the stdio it was given, so
    // the daemon kept the pipe `rook daemon restart` was writing its own output
    // to — and whoever was reading that pipe waited for an end that could not
    // come while the daemon lived. Detaching the process does not undo that;
    // only clearing the flag does.
    rook_contain::keep_the_console_to_ourselves();
    Some((command.spawn().ok()?, beside.display().to_string()))
}

/// The `rookd` installed beside this binary, which is the one a window starts
/// and the one an upgrade replaces.
fn rookd_beside_us() -> Option<std::path::PathBuf> {
    let beside =
        std::env::current_exe().ok()?.parent()?.join(if cfg!(windows) { "rookd.exe" } else { "rookd" });
    beside.is_file().then_some(beside)
}

/// Whether the `rookd` on disk was installed after the daemon that is running
/// started.
///
/// This side's question, because the daemon's own answer only works on a
/// daemon new enough to give it: one from before that field existed says
/// `false` to everything, and that is exactly the daemon most likely to be
/// running yesterday's code.
fn installed_since(uptime_secs: u64) -> bool {
    rookd_beside_us().is_some_and(|beside| written_since(&beside, uptime_secs))
}

/// Whether `binary` was written after something that has been up for
/// `uptime_secs` started.
fn written_since(binary: &std::path::Path, uptime_secs: u64) -> bool {
    let Ok(built) = std::fs::metadata(binary).and_then(|m| m.modified()) else { return false };
    let Some(started) = std::time::SystemTime::now().checked_sub(std::time::Duration::from_secs(uptime_secs))
    else {
        return false;
    };
    built > started
}

/// Its own address file is the only "it is up" there is, and it writes one
/// after opening the store, discovering skills and binding a port.
///
/// Watched rather than waited out: a daemon that cannot start says so in a
/// moment, and thirty seconds of nothing before a window opens is
/// indistinguishable from a hang.
fn came_up(child: &mut std::process::Child) -> Option<Daemon> {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
    while std::time::Instant::now() < deadline {
        // The one it answered, not a second probe of the same thing: asked
        // again, a daemon that had just come up was missed on a loaded machine
        // and reported as one that "answered and then stopped" — after which
        // the caller started another on a different port, which is the thing a
        // restart exists not to do.
        if let Some(daemon) = Daemon::running() {
            return Some(daemon);
        }
        if matches!(child.try_wait(), Ok(Some(_)) | Err(_)) {
            return None;
        }
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
    None
}

/// The project being asked about, as a query value.
fn here(workspace: &std::path::Path) -> String {
    escaped(&workspace.display().to_string())
}

/// What a check found, as a line somebody reads.
fn said_about(checked: &rook_core::docs::Checked) -> Vec<String> {
    std::iter::once(changed_note(&checked.changed)).chain(checked.unreadable.clone()).collect()
}

/// Nothing having changed is a result, not a silence: a check that says nothing
/// reads as a check that did nothing.
fn changed_note(changed: &[String]) -> String {
    match changed.is_empty() {
        true => "checked every page against its source: none had changed".into(),
        false => format!("read again: {}", changed.join(", ")),
    }
}

/// What a refused routed call says.
///
/// A 404 for a route this binary knows about is not a missing thing, it is a
/// daemon older than the binary asking: routes are added, never removed, so the
/// one process that cannot have the route is one built before it. `rook docs
/// ls` against yesterday's `rookd` answered "404: no such endpoint", which is
/// true and sends nobody anywhere. Codex answers the same question by comparing
/// versions on connect; the failure itself carries it here, where somebody is
/// already reading.
fn refused(url: &str, status: reqwest::StatusCode, body: &str) -> String {
    // Older daemons know this session route only as DELETE, so its new GET
    // answers 405 rather than the usual missing-endpoint 404.
    let old_metadata_route = status == reqwest::StatusCode::METHOD_NOT_ALLOWED
        && reqwest::Url::parse(url).ok().is_some_and(|url| {
            url.path().strip_prefix("/api/sessions/").and_then(rook_store::parse_session_id).is_some()
        });
    let older =
        old_metadata_route || (status == reqwest::StatusCode::NOT_FOUND && body.contains("no such endpoint"));
    match older {
        true => format!(
            "{url} answered {status}: {body}\nthat route exists in this build of `rook`, so the \
             `rookd` answering is an older one — `rook daemon restart` picks up the installed \
             build on the same port"
        ),
        false => format!("{url} answered {status}: {body}"),
    }
}

pub(crate) fn is_locked(e: &rook_core::CoreError) -> bool {
    matches!(e, rook_core::CoreError::Store(rook_store::StoreError::Locked { .. }))
}

/// A `rookd` answering on this machine, talked to synchronously.
///
/// Every method here blocks for its answer, and that is a property callers have
/// to know: blocking a thread that is driving a tokio runtime is a panic rather
/// than a wait, and the message is about runtimes rather than about anything
/// anybody did. It has cost twice — `models --recheck` and `run` both reached
/// for one of these from inside `block_on`. Decide whether to use a daemon
/// before entering a runtime, and give the runtime only the work.
pub struct Daemon {
    pub base: String,
    /// From the health check that proved it was answering: whether the `rookd`
    /// on disk has changed since that process started.
    pub replaced: bool,
    /// The project this window is about, which the daemon serves several of:
    /// every routed read names it, and a front end asking about the daemon's
    /// own workspace instead would be answering a different question.
    workspace: std::path::PathBuf,
    runtime: tokio::runtime::Runtime,
    http: reqwest::Client,
    read_bounds: Option<(std::time::Duration, usize)>,
    // Only the history worker's dedicated GET client follows this epoch.
    navigation: Option<(u64, tokio::sync::watch::Receiver<u64>)>,
}

/// How long to wait for the daemon to say it is there.
///
/// Short, because that is the whole question: a file left behind by a crash
/// must not send every command into a long wait. Nothing is listening in the
/// ordinary case and the connection is refused at once; this covers the other
/// one, where something else took the port and will never answer. Discovery
/// confirms a timeout once; a refused connection still returns immediately.
const PROBE: std::time::Duration = std::time::Duration::from_secs(5);

/// How long a routed command may take.
///
/// It was `PROBE` for everything, because one `timeout` on the client is
/// inherited by every request made with it — so `store train`, `store verify`,
/// `skills install` and a skill search that fetches from a remote source were
/// all given the patience of a health check, and answered `operation timed out`
/// while doing exactly what was asked. It took a hosted runner to show it:
/// `skills ls` on two cores under the rest of the suite went past ten seconds
/// and `test windows-latest` went red, which read as a broken daemon.
///
/// Generous because it is a wait and not a question. The work is local and
/// there is no number that is past what a loaded machine can cost; what this is
/// for is telling a daemon that is wedged from one that is busy, and ten
/// minutes tells them apart.
const ROUTED: std::time::Duration = std::time::Duration::from_secs(600);

// A local control request must reach the owning process even in a shell
// whose general HTTP traffic goes through a proxy. Remote addresses retain
// their existing proxy behavior; frontend readers build the same client.
pub(crate) fn daemon_client(base: &str) -> reqwest::Result<reqwest::Client> {
    let local = reqwest::Url::parse(base).is_ok_and(|url| {
        let Some(host) = url.host_str() else { return false };
        let host = host.strip_prefix('[').and_then(|h| h.strip_suffix(']')).unwrap_or(host);
        host.eq_ignore_ascii_case("localhost")
            || host.eq_ignore_ascii_case("localhost.")
            || host.parse::<std::net::IpAddr>().is_ok_and(|ip| ip.is_loopback() || ip.is_unspecified())
    });
    let client = reqwest::Client::builder().timeout(ROUTED);
    if local { client.no_proxy() } else { client }.build()
}

impl Daemon {
    /// The address `rookd` wrote when it started, if something still answers
    /// there: a file left behind by a crash must not send every command into a
    /// connection error.
    pub fn running() -> Option<Self> {
        Self::at(&paths::daemon_address_file(), PROBE)
    }

    fn at(address_file: &std::path::Path, patience: std::time::Duration) -> Option<Self> {
        let base = std::fs::read_to_string(address_file).ok()?.trim().to_string();
        let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().ok()?;
        // reqwest panics on build without one, even for plain HTTP to loopback.
        rook_llm::init_tls();
        // The default every request inherits; the probe below asks for less.
        let http = daemon_client(&base).ok()?;
        let mut daemon = Self {
            base,
            replaced: false,
            workspace: std::path::PathBuf::from("."),
            runtime,
            http,
            read_bounds: None,
            navigation: None,
        };
        // The same request that proves it is alive answers what it is running,
        // so knowing costs nothing beyond what was already asked — and where
        // it is too old to answer, this side works it out from how long it
        // says it has been up.
        let health = match daemon.get_within::<rook_proto::Health>("/api/health", patience) {
            Ok(health) => health,
            Err(error) if error.downcast_ref::<reqwest::Error>().is_some_and(reqwest::Error::is_timeout) => {
                // A missed probe is not proof that the owner disappeared.
                // Confirm once before callers try starting another writer;
                // reread the address in case recovery published a new port.
                daemon.base = std::fs::read_to_string(address_file).ok()?.trim().to_string();
                daemon.get_within::<rook_proto::Health>("/api/health", patience).ok()?
            }
            Err(_) => return None,
        };
        daemon.replaced = health.binary_replaced || installed_since(health.uptime_secs);
        Some(daemon)
    }

    pub fn health(&self) -> Result<rook_proto::Health> {
        self.get_within("/api/health", PROBE)
    }

    /// Ask it to stop. It refuses while a turn is running unless told to end
    /// them, which is a decision to make with the number in front of you.
    pub fn stop(&self, force: bool) -> Result<u32> {
        let said: serde_json::Value = self.post("/api/shutdown", &serde_json::json!({ "force": force }))?;
        Ok(said["turns_interrupted"].as_u64().unwrap_or(0) as u32)
    }

    /// Put every configured endpoint back in the rotation and ask each one.
    ///
    /// On `Daemon` rather than on `Source`, because this is the one command
    /// that wants the daemon even where the store is free. The endpoints that
    /// are out live in the memory of the process that talks to them, and that
    /// is the daemon: a terminal that asked on its own would clear its own
    /// empty set and leave the agent believing what it believed a minute ago.
    pub fn recheck_models(&self) -> Result<Vec<rook_core::models::Answered>> {
        let page: Page<rook_core::models::Answered> =
            self.post("/api/models/recheck", &serde_json::json!({}))?;
        Ok(page.items)
    }

    pub fn offline_models(&self) -> Result<Vec<rook_core::models::Answered>> {
        let page: Page<rook_core::models::Answered> = self.get("/api/models/offline")?;
        Ok(page.items)
    }

    pub(crate) fn post<T: DeserializeOwned>(&self, path: &str, body: &serde_json::Value) -> Result<T> {
        let url = format!("{}{path}", self.base);
        self.runtime.block_on(async {
            let response =
                self.http.post(&url).json(body).send().await.with_context(|| format!("POST {url}"))?;
            let status = response.status();
            let said = response.text().await.with_context(|| format!("reading {url}"))?;
            if !status.is_success() {
                bail!("{}", refused(&url, status, &said));
            }
            serde_json::from_str(&said).with_context(|| format!("decoding {url}"))
        })
    }

    pub(crate) fn delete<T: DeserializeOwned>(&self, path: &str) -> Result<T> {
        let url = format!("{}{path}", self.base);
        self.runtime.block_on(async {
            let response = self.http.delete(&url).send().await.with_context(|| format!("DELETE {url}"))?;
            let status = response.status();
            let said = response.text().await.with_context(|| format!("reading {url}"))?;
            if !status.is_success() {
                bail!("{}", refused(&url, status, &said));
            }
            serde_json::from_str(&said).with_context(|| format!("decoding {url}"))
        })
    }

    fn get_bounded<T: DeserializeOwned>(&self, path: &str) -> Result<T> {
        self.request_bounded(path, None, 2 * 1024 * 1024)
    }

    pub(crate) fn request_bounded<T: DeserializeOwned>(
        &self,
        path: &str,
        body: Option<&serde_json::Value>,
        limit: usize,
    ) -> Result<T> {
        let url = format!("{}{path}", self.base);
        let fetch = async {
            let request = match body {
                Some(body) => self.http.post(&url).json(body),
                None => self.http.get(&url),
            };
            let patience = self.read_bounds.map_or(ROUTED, |(limit, _)| ROUTED.min(limit));
            let limit = self.read_bounds.map_or(limit, |(_, bytes)| limit.min(bytes));
            let mut response = request.timeout(patience).send().await?;
            let status = response.status();
            let mut bytes = Vec::new();
            while let Some(chunk) = response.chunk().await? {
                anyhow::ensure!(
                    chunk.len() <= limit.saturating_sub(bytes.len()),
                    "API response exceeds {limit} bytes"
                );
                bytes.extend_from_slice(&chunk);
            }
            if !status.is_success() {
                bail!("{}", refused(&url, status, &String::from_utf8_lossy(&bytes)));
            }
            Ok(serde_json::from_slice(&bytes)?)
        };
        if body.is_none()
            && let Some((epoch, mut current)) = self.navigation.clone()
        {
            return self.runtime.block_on(async {
                tokio::select! {
                    biased;
                    _ = current.wait_for(|seen| *seen != epoch) => bail!("history navigation cancelled"),
                    result = fetch => result,
                }
            });
        }
        self.runtime.block_on(fetch)
    }

    pub(crate) fn get<T: DeserializeOwned>(&self, path: &str) -> Result<T> {
        self.get_within(path, ROUTED)
    }

    /// The same, for the one request that is a question about the daemon rather
    /// than work asked of it.
    fn get_within<T: DeserializeOwned>(&self, path: &str, patience: std::time::Duration) -> Result<T> {
        let url = format!("{}{path}", self.base);
        self.runtime.block_on(async {
            let patience = self.read_bounds.map_or(patience, |(limit, _)| patience.min(limit));
            let mut response =
                self.http.get(&url).timeout(patience).send().await.with_context(|| format!("GET {url}"))?;
            let status = response.status();
            if let Some((_, limit)) = self.read_bounds {
                let mut body = Vec::new();
                while let Some(chunk) = response.chunk().await? {
                    anyhow::ensure!(
                        chunk.len() <= limit.saturating_sub(body.len()),
                        "panel reply exceeds {limit} bytes"
                    );
                    body.extend_from_slice(&chunk);
                }
                if !status.is_success() {
                    bail!("{}", refused(&url, status, &String::from_utf8_lossy(&body)));
                }
                return serde_json::from_slice(&body).with_context(|| format!("decoding {url}"));
            }
            let body = response.text().await.with_context(|| format!("reading {url}"))?;
            if !status.is_success() {
                bail!("{}", refused(&url, status, &body));
            }
            serde_json::from_str(&body).with_context(|| format!("decoding {url}"))
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn panel_reader_bounds_body_and_deadline_without_restricting_the_original_client() {
        use std::io::{Read, Write};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let source = Source::panel_fixture(format!("http://{}", listener.local_addr().unwrap()));
        let observer = std::thread::spawn(move || {
            for index in 0..5 {
                let (mut socket, _) = listener.accept().unwrap();
                socket.set_read_timeout(Some(std::time::Duration::from_secs(5))).unwrap();
                let mut head = Vec::new();
                let mut byte = [0];
                while !head.ends_with(b"\r\n\r\n") {
                    socket.read_exact(&mut byte).unwrap();
                    head.push(byte[0]);
                }
                let body = serde_json::to_vec(&"x".repeat(100)).unwrap();
                write!(
                    socket,
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    body.len()
                )
                .unwrap();
                if index == 2 || index == 4 {
                    std::thread::sleep(std::time::Duration::from_secs(2));
                }
                let _ = socket.write_all(&body);
            }
        });
        let Source::Daemon(original) = &source else { unreachable!() };
        assert!(original.read_bounds.is_none());
        assert_eq!(original.get::<String>("/ordinary").unwrap().len(), 100);
        let Source::Daemon(mut panel) = source.panel_reader().unwrap() else { unreachable!() };
        assert_eq!(panel.read_bounds, Some((std::time::Duration::from_secs(15), 32 * 1024 * 1024)));
        panel.read_bounds = Some((std::time::Duration::from_secs(5), 64));
        let error = panel.get::<String>("/oversized").unwrap_err();
        assert!(error.to_string().contains("panel reply exceeds 64 bytes"), "{error}");
        panel.read_bounds = Some((std::time::Duration::from_secs(1), 64));
        let error = panel.get::<String>("/slow").unwrap_err();
        assert!(error.downcast_ref::<reqwest::Error>().is_some_and(reqwest::Error::is_timeout), "{error:#}");
        assert!(original.read_bounds.is_none());
        panel.read_bounds = Some((std::time::Duration::from_secs(5), 64));
        let error = panel.request_bounded::<String>("/bounded", None, 8192).unwrap_err();
        assert!(error.to_string().contains("exceeds 64 bytes"));
        panel.read_bounds = Some((std::time::Duration::from_secs(1), 8192));
        let error = panel.request_bounded::<String>("/slow-bounded", None, 8192).unwrap_err();
        assert!(error.downcast_ref::<reqwest::Error>().is_some_and(reqwest::Error::is_timeout));
        observer.join().unwrap();
    }

    #[test]
    fn startup_session_old_metadata_method_is_reported_as_version_skew() {
        let route = "http://127.0.0.1:7717/api/sessions/00000000000000000000000000";
        let old = refused(route, reqwest::StatusCode::METHOD_NOT_ALLOWED, "");
        assert!(old.contains("older one") && old.contains("daemon restart"), "{old}");
        let missing = refused(route, reqwest::StatusCode::NOT_FOUND, "no session there");
        assert!(!missing.contains("older one"), "{missing}");
        let unrelated = refused(&format!("{route}/goal"), reqwest::StatusCode::METHOD_NOT_ALLOWED, "");
        assert!(!unrelated.contains("older one"), "{unrelated}");
    }

    #[test]
    fn explicit_session_ids_do_not_fetch_an_unrelated_listing_but_last_still_does() {
        use std::io::{Read, Write};
        use std::sync::{
            Arc, Mutex,
            atomic::{AtomicBool, Ordering},
        };
        rook_llm::init_tls();
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let seen = Arc::new(Mutex::new(Vec::new()));
        let stop = Arc::new(AtomicBool::new(false));
        let requests = seen.clone();
        let done = stop.clone();
        let observer = std::thread::spawn(move || {
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
            while !done.load(Ordering::SeqCst) && std::time::Instant::now() < deadline {
                let mut socket = match listener.accept() {
                    Ok((socket, _)) => socket,
                    Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                        std::thread::sleep(std::time::Duration::from_millis(5));
                        continue;
                    }
                    other => panic!("owned listing observer failed: {other:?}"),
                };
                socket.set_nonblocking(false).unwrap();
                socket.set_read_timeout(Some(std::time::Duration::from_secs(2))).unwrap();
                let mut request = Vec::new();
                while !request.windows(4).any(|part| part == b"\r\n\r\n") {
                    let mut chunk = [0; 1024];
                    let n = socket.read(&mut chunk).unwrap();
                    assert!(n > 0 && request.len() + n <= 4096);
                    request.extend_from_slice(&chunk[..n]);
                }
                requests.lock().unwrap().push(String::from_utf8(request).unwrap());
                let body = b"owned listing unavailable";
                write!(
                    socket,
                    "HTTP/1.1 503 Service Unavailable\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    body.len()
                )
                .unwrap();
                socket.write_all(body).unwrap();
            }
        });
        let source = Source::Daemon(Daemon {
            http: daemon_client(&base).unwrap(),
            read_bounds: None,
            navigation: None,
            base,
            replaced: false,
            workspace: std::path::PathBuf::from("owned-workspace"),
            runtime: tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap(),
        });
        let id = rook_store::new_session_id();
        let workspace = std::path::Path::new("owned-workspace");
        let explicit = source.session_named(&rook_store::format_session_id(id), workspace);
        let invalid = source.session_named("invalid-owned-id", workspace);
        let before_last = seen.lock().unwrap().len();
        let last = source.session_named("last", workspace);
        // Collect the negative-control verdict before assertions and retire the
        // owned observer even when a regression made unwanted HTTP requests.
        stop.store(true, Ordering::SeqCst);
        observer.join().unwrap();
        assert_eq!(explicit.unwrap(), id);
        assert!(invalid.is_err());
        assert_eq!(before_last, 0, "explicit/invalid identifiers must not list sessions");
        assert!(last.is_err());
        let requests = seen.lock().unwrap();
        assert_eq!(requests.len(), 1);
        assert!(requests[0].starts_with("GET /api/sessions "));
    }

    /// Work asked of the daemon gets longer than the question "are you there".
    ///
    /// Both were one `timeout` on the client, so `store train`, `store verify`,
    /// `skills install` and a refreshing skill search were each given a health
    /// check's patience and answered `operation timed out` while working. The
    /// hosted runner is what showed it — `skills ls` on two cores went past the
    /// ceiling and `test windows-latest` went red.
    ///
    /// The stub answers the probe at once and the work slowly, because that is
    /// the shape being asserted: a daemon this side has already found, taking a
    /// while over one command. Twelve seconds is not a measurement of anything
    /// — it is comfortably past the ten the client used to allow, so a global
    /// timeout put back would fail this rather than pass it.
    #[test]
    fn work_asked_of_the_daemon_outlives_the_probe_that_found_it() {
        use std::io::{Read, Write};

        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("a port");
        let port = listener.local_addr().expect("an address").port();
        let slow = std::time::Duration::from_secs(12);

        std::thread::spawn(move || {
            let health = r#"{"ok":true,"version":"0.3.0","api_version":1,"store_root":"/s",
                "workspace":"/w","os":"windows","arch":"x86_64","uptime_secs":99999}"#;
            // Counted across connections rather than per connection, and served
            // in a loop, because the client keeps one alive and reuses it. A
            // stub that answered one request per connection passed on its own
            // and, under the rest of the suite, answered the second request
            // never: the socket had been dropped after the first, and what came
            // back was a closed connection in two seconds rather than the
            // twelve this is here to measure.
            let mut served = 0;
            for sock in listener.incoming() {
                let Ok(mut sock) = sock else { continue };
                loop {
                    let mut buf = [0u8; 2048];
                    match sock.read(&mut buf) {
                        Ok(0) | Err(_) => break,
                        Ok(_) => {}
                    }
                    served += 1;
                    // The probe at once, the work slowly: the shape asserted.
                    let body = match served {
                        1 => health,
                        _ => {
                            std::thread::sleep(slow);
                            r#"{"ok":true}"#
                        }
                    };
                    let sent = sock.write_all(
                        format!(
                            "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\n\r\n{body}",
                            body.len()
                        )
                        .as_bytes(),
                    );
                    if sent.is_err() || sock.flush().is_err() {
                        break;
                    }
                }
            }
        });

        let dir = tempfile::tempdir().expect("a directory");
        let address = dir.path().join("address");
        std::fs::write(&address, format!("http://127.0.0.1:{port}")).expect("an address file");

        let daemon = Daemon::at(&address, PROBE).expect("the probe found it, which is the precondition");

        let began = std::time::Instant::now();
        let answered: serde_json::Value = daemon.get("/api/store/stats").expect("work is not cut short");
        assert_eq!(answered["ok"], serde_json::json!(true));
        // The precondition for the claim: it really did take longer than the
        // ceiling that used to be there, or this passes without proving it.
        assert!(began.elapsed() >= slow, "the stub answered early, so nothing was waited out");
    }

    #[test]
    fn a_transient_health_timeout_is_confirmed_before_a_live_daemon_is_treated_as_absent() {
        use std::io::{Read, Write};
        use std::sync::{
            Arc,
            atomic::{AtomicBool, AtomicUsize, Ordering},
        };

        for answer_second in [true, false] {
            let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
            let base = format!("http://{}", listener.local_addr().unwrap());
            listener.set_nonblocking(true).unwrap();
            let stop = Arc::new(AtomicBool::new(false));
            let requests = Arc::new(AtomicUsize::new(0));
            let done = stop.clone();
            let seen = requests.clone();
            let server = std::thread::spawn(move || {
                let watchdog = std::time::Instant::now() + std::time::Duration::from_secs(60);
                let mut held = Vec::new();
                while !done.load(Ordering::SeqCst) && std::time::Instant::now() < watchdog {
                    let (mut socket, _) = match listener.accept() {
                        Ok(connection) => connection,
                        Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                            std::thread::sleep(std::time::Duration::from_millis(5));
                            continue;
                        }
                        Err(error) => panic!("owned health listener: {error}"),
                    };
                    socket.set_nonblocking(false).unwrap();
                    socket.set_read_timeout(Some(std::time::Duration::from_secs(5))).unwrap();
                    let mut header = Vec::new();
                    while !header.ends_with(b"\r\n\r\n") && header.len() < 2048 {
                        let mut byte = [0];
                        assert_eq!(socket.read(&mut byte).unwrap(), 1);
                        header.push(byte[0]);
                    }
                    assert!(header.starts_with(b"GET /api/health ") && header.ends_with(b"\r\n\r\n"));
                    let number = seen.fetch_add(1, Ordering::SeqCst) + 1;
                    assert!(number <= 2, "discovery must have a bounded confirmation");
                    if number == 2 && answer_second {
                        let body = r#"{"ok":true,"version":"0.19.0","api_version":1,"store_root":"/s","workspace":"/w","os":"test","arch":"test","uptime_secs":99999}"#;
                        socket.write_all(format!("HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",body.len()).as_bytes()).unwrap();
                    } else {
                        // An accepted connection stays open without a reply:
                        // discovery must reach its timeout, rather than EOF.
                        held.push(socket);
                    }
                }
            });
            let dir = tempfile::tempdir().unwrap();
            let address = address_file(&dir, Some(&base));
            let patience = std::time::Duration::from_secs(2);
            let began = std::time::Instant::now();
            let found = Daemon::at(&address, patience);
            stop.store(true, Ordering::SeqCst);
            server.join().unwrap();
            let required_wait = if answer_second { patience } else { patience * 2 };
            assert!(began.elapsed() >= required_wait, "each unanswered probe must reach its timeout");
            assert_eq!(requests.load(Ordering::SeqCst), 2, "confirm the unresponsive address once");
            assert_eq!(found.is_some(), answer_second, "admit only a confirmed typed health response");
            if let Some(daemon) = found {
                assert_eq!(daemon.base, base);
            }
        }
    }

    /// A route this build knows and the daemon does not is a version skew, and
    /// "404: no such endpoint" is the one answer that sends nobody anywhere.
    /// Read off a real one: `rook docs ls` against yesterday's `rookd`.
    #[test]
    fn a_route_the_daemon_has_never_heard_of_says_the_daemon_is_older() {
        let said = refused(
            "http://127.0.0.1:7717/api/docs",
            reqwest::StatusCode::NOT_FOUND,
            "{\"error\":\"no such endpoint\"}",
        );
        assert!(said.contains("older one"), "{said}");
        assert!(said.contains("daemon restart"), "and what to do about it: {said}");

        // Every other refusal is left as it was: a 404 from an endpoint that
        // exists means the thing asked for is not there, which is a different
        // sentence.
        let missing = refused(
            "http://127.0.0.1:7717/api/skills/nope",
            reqwest::StatusCode::NOT_FOUND,
            "{\"error\":\"no skill nope\"}",
        );
        assert!(!missing.contains("older one"), "{missing}");
    }

    /// The daemon most likely to be running yesterday's code is the one too
    /// old to say so — the field it would answer with did not exist then — so
    /// this side works it out from what is on disk and how long the one
    /// answering says it has been up.
    #[test]
    fn a_binary_written_after_the_daemon_started_is_newer_than_what_it_runs() {
        let dir = tempfile::tempdir().unwrap();
        let binary = dir.path().join("rookd");
        std::fs::write(&binary, b"pretend").unwrap();

        assert!(written_since(&binary, 3_600), "written now, and it has been up an hour");
        assert!(!written_since(&binary, 0), "and not for one that started this instant");
        assert!(!written_since(&dir.path().join("nothing"), 3_600), "nothing there says nothing");
    }

    fn address_file(dir: &tempfile::TempDir, contents: Option<&str>) -> std::path::PathBuf {
        let path = dir.path().join("rookd.addr");
        if let Some(contents) = contents {
            std::fs::write(&path, contents).unwrap();
        }
        path
    }

    #[test]
    fn no_address_file_means_no_daemon() {
        let dir = tempfile::tempdir().unwrap();
        assert!(Daemon::at(&address_file(&dir, None), PROBE).is_none());
    }

    #[test]
    fn an_address_nothing_answers_is_not_a_daemon() {
        // Port 1 is reserved and never listening. A file left behind by a crash
        // must not turn every command into a connection error.
        let dir = tempfile::tempdir().unwrap();
        assert!(Daemon::at(&address_file(&dir, Some("http://127.0.0.1:1")), PROBE).is_none());
    }

    #[test]
    fn an_address_that_is_not_a_url_is_not_a_daemon() {
        let dir = tempfile::tempdir().unwrap();
        assert!(Daemon::at(&address_file(&dir, Some("nonsense")), PROBE).is_none());
    }
}
