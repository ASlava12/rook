//! Opt-in controller access to ordinary daemon chats in a single route's project.
use super::{AppState, Settings, StartTurn, begin, followups, managed, where_it_belongs};
use rook_core::remote_agents::channel::{SessionAccess, SessionResponse};
use rook_core::remote_agents::devices::{ChatGrant, audit::Action};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    path::{Path, PathBuf},
    sync::Arc,
};

#[derive(Clone, Copy, Default)]
pub(crate) struct Rights {
    pub approve: bool,
    pub stop: bool,
    pub resume: bool,
}

pub(crate) struct Access {
    pub state: Arc<AppState>,
    pub device: Option<String>,
    pub file_device: Option<String>,
    pub rights: Rights,
    pub peer: Option<String>,
}

#[derive(Deserialize)]
#[serde(tag = "op", rename_all = "snake_case", deny_unknown_fields)]
enum Request {
    List {
        #[serde(default)]
        offset: usize,
        receipts: Option<Vec<String>>,
    },
    Reports {
        before: Option<String>,
    },
    Report {
        session: String,
    },
    File {
        sha256: String,
        size: usize,
        offset: usize,
        data: String,
    },
    ApprovalStatus {},
    ReportStatus {},
    Review {
        session: String,
        epoch: String,
    },
    Decide {
        session: String,
        epoch: String,
        id: String,
        ticket: String,
        allow_once: bool,
    },
    Costs {
        session: String,
    },
    Read {
        session: String,
    },
    Stop {
        session: String,
        epoch: String,
    },
    ContinueStatus {
        session: String,
        id: String,
    },
    Continue {
        session: String,
        revision: u64,
        text: String,
        id: String,
    },
}

impl SessionAccess for Access {
    fn request(&self, grant: ChatGrant, workspace: PathBuf, body: Vec<u8>) -> SessionResponse {
        let enabled = self.device.as_deref() == Some(grant.id());
        let files = self.file_device.as_deref() == Some(grant.id());
        let rights = self.rights;
        let peer = self.peer.clone();
        let state = self.state.clone();
        Box::pin(async move {
            if body == br#"{"op":"info"}"# {
                return Ok(
                    json!({"enabled":enabled,"files":files,"report_alerts":enabled,"approval_alerts":enabled && rights.approve,"peer":peer,"tasks":grant.tasks_enabled()?,"receipt_lookup":true}),
                );
            }
            let Ok(request) = serde_json::from_slice::<Request>(&body) else {
                return Ok(json!({"error":"invalid"}));
            };
            if let Request::List { receipts: Some(ids), offset } = &request {
                // A task-only registration may inspect its own jobs, never chat
                // metadata. Check the task grant independently on each request.
                let mut reply = if enabled {
                    dispatch(
                        &state,
                        &workspace,
                        Request::List { offset: *offset, receipts: None },
                        rights,
                        &grant,
                    )
                    .await
                    .unwrap_or_else(|_| json!({"error":"unavailable"}))
                } else {
                    json!({"enabled":false})
                };
                if grant.tasks_enabled()? {
                    let ids = ids.clone();
                    let views = tokio::task::spawn_blocking(move || {
                        let core = state.rook.try_read().ok()?;
                        let views = grant.task_overview(&core, &ids).ok()?;
                        grant.tasks_enabled().ok()?.then_some(views)
                    })
                    .await
                    .map_err(std::io::Error::other)?;
                    if let Some(views) = views {
                        reply["task_status"] = json!(views);
                        reply["tasks"] = json!(true);
                    }
                } else {
                    reply["tasks"] = json!(false);
                }
                return Ok(reply);
            }
            if let Request::File { sha256, size, offset, data } = request {
                if !files {
                    return Ok(json!({"error":"denied"}));
                }
                return tokio::task::spawn_blocking(move || {
                    let core = state.rook.blocking_read();
                    // Short-lived registry contention or a Windows sharing
                    // violation can race a durable page replacement. Retrying
                    // the same offset rechecks the grant and cannot append twice.
                    for attempt in 0..=3 {
                        match grant.receive_file(&core.config, &workspace, &sha256, size, offset, &data) {
                            Ok(result) => return Ok(result),
                            Err(err) => {
                                let os = err.raw_os_error();
                                let retry = matches!(err.kind(), std::io::ErrorKind::WouldBlock | std::io::ErrorKind::Interrupted)
                                    || (cfg!(windows) && matches!(os, Some(5 | 32 | 33)));
                                tracing::debug!(kind=?err.kind(), ?os, attempt, "phone inbox operation interrupted");
                                if !retry || attempt == 3 {
                                    break;
                                }
                                std::thread::sleep(std::time::Duration::from_millis(20 << attempt));
                            }
                        }
                    }
                    Ok(json!({"error":"unavailable"}))
                })
                .await
                .map_err(std::io::Error::other)?;
            }
            let action = match &request {
                Request::File { .. }
                | Request::ReportStatus { .. }
                | Request::ApprovalStatus { .. }
                | Request::List { .. }
                | Request::ContinueStatus { .. } => None,
                Request::Review { .. } => Some(Action::ChatReview),
                Request::Decide { allow_once, .. } => {
                    Some(if *allow_once { Action::ChatAllowOnce } else { Action::ChatDeny })
                }
                Request::Reports { .. }
                | Request::Report { .. }
                | Request::Costs { .. }
                | Request::Read { .. } => Some(Action::ChatRead),
                Request::Continue { .. } => Some(Action::ChatContinue),
                Request::Stop { .. } => Some(Action::ChatStop),
            };
            if !allowed(enabled, rights, &request) {
                if let Some(action) = action {
                    grant.record(action, false);
                }
                return Ok(if enabled { json!({"error":"denied"}) } else { json!({"enabled":false}) });
            }
            let response = dispatch(&state, &workspace, request, rights, &grant).await;
            if let Some(action) = action {
                grant.record(action, response.as_ref().is_ok_and(|r| r.get("error").is_none()));
            }
            Ok(response.unwrap_or_else(|_| json!({"error":"unavailable"})))
        })
    }
}
fn belongs(folder: &str, root: &Path) -> bool {
    // Do not probe arbitrary paths from the session index (including UNC paths).
    let Some(root) = root.to_str() else { return false };
    #[cfg(windows)]
    {
        let clean = |s: &str| s.strip_prefix(r"\\?\").unwrap_or(s).replace('/', r"\");
        clean(folder) == clean(root)
    }
    #[cfg(not(windows))]
    {
        // A backslash is an ordinary filename character on Linux.
        folder == root
    }
}
fn valid(text: &str, id: &str) -> bool {
    !text.trim().is_empty()
        && text.len() <= 4096
        && id.len() == 32
        && id.bytes().all(|c| c.is_ascii_hexdigit())
}

fn allowed(enabled: bool, rights: Rights, request: &Request) -> bool {
    enabled
        && match request {
            Request::File { .. } => false,
            Request::List { .. }
            | Request::ReportStatus { .. }
            | Request::Reports { .. }
            | Request::Report { .. }
            | Request::Read { .. }
            | Request::Costs { .. }
            | Request::ContinueStatus { .. } => true,
            Request::ApprovalStatus { .. } | Request::Review { .. } | Request::Decide { .. } => {
                rights.approve
            }
            Request::Continue { .. } => rights.resume,
            Request::Stop { .. } => rights.stop,
        }
}
async fn dispatch(
    state: &Arc<AppState>,
    root: &Path,
    request: Request,
    rights: Rights,
    grant: &ChatGrant,
) -> anyhow::Result<Value> {
    use anyhow::{Context, ensure};

    let vault = rook_core::Vault::load_for_display()?;
    let clip = |s: &str, n: usize| {
        vault.redact(s).chars().filter(|c| !c.is_control() || *c == '\n').take(n).collect::<String>()
    };
    let session = match &request {
        Request::File { .. } => anyhow::bail!("file request outside inbox"),
        Request::ReportStatus {} | Request::Reports { .. } | Request::Report { .. } => {
            let status = matches!(request, Request::ReportStatus {});
            let parse = |s: &str| {
                rook_store::parse_session_id(s)
                    .filter(|id| rook_store::format_session_id(*id) == s)
                    .context("id")
            };
            let (before, only) = match &request {
                Request::ReportStatus {} => (None, None),
                Request::Reports { before } => (before.as_deref().map(parse).transpose()?, None),
                Request::Report { session } => (None, Some(parse(session)?)),
                _ => unreachable!(),
            };
            static READS: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(2);
            let permit = READS.try_acquire()?;
            let source = state.clone();
            let folder = root.to_path_buf();
            let (mut rows, markers) = tokio::task::spawn_blocking(move || {
                let _permit = permit;
                let rook = source.rook.blocking_read();
                let project = |path: &str| belongs(path, &folder);
                if status {
                    rook_core::schedules::report_markers(&rook, project).map(|ids| (vec![], ids))
                } else {
                    rook_core::schedules::reports(&rook, project, before, only).map(|rows| (rows, vec![]))
                }
            })
            .await??;
            let current = state.rook.read().await;
            let _authorized = grant.admit(&current.config, root)?;
            if status {
                return Ok(json!({"markers":markers}));
            }
            if only.is_some() {
                let row = rows.pop().context("missing report")?;
                let reply = clip(&row.reply, 4097);
                return Ok(
                    json!({"session":row.session,"reply":reply.chars().take(4096).collect::<String>(),"more":reply.chars().count()>4096}),
                );
            }
            let items = rows
                .iter()
                .take(8)
                .map(|r| json!({"session":r.session,"title":clip(&r.title,100),"at":r.at}))
                .collect::<Vec<_>>();
            return Ok(json!({"items":items,"more":rows.len()>8}));
        }
        Request::ApprovalStatus {} => {
            // The background monitor never needs a chat list or a decision ticket.
            let rook = state.rook.read().await;
            let live = state.live.read().await;
            let _authorized = grant.admit(&rook.config, root)?;
            let seconds = live
                .iter()
                .filter(|(_, l)| l.running())
                .filter_map(|(id, l)| l.approver.phone_review(*id, root))
                .filter(|item| vault.redact(&item.arguments) == item.arguments)
                .map(|item| item.seconds)
                .max()
                .unwrap_or(0);
            return Ok(json!({"seconds":seconds}));
        }
        Request::List { offset, .. } => {
            let mut rows = state.rook.read().await.sessions()?;
            rows.retain(|m| belongs(&m.workspace, root));
            // Freeze membership once so that completion during sort cannot
            // change the ordering or disagree with the count on this page.
            let live = state.live.read().await;
            let mut rows = rows
                .into_iter()
                .map(|m| {
                    let owner = live.get(&m.id).filter(|l| l.running()).cloned();
                    (m, owner)
                })
                .collect::<Vec<_>>();
            drop(live);
            rows.sort_by_key(|(m, owner)| (owner.is_none(), std::cmp::Reverse(m.updated_at), m.id));
            let total = rows.len();
            let active = rows.partition_point(|(_, owner)| owner.is_some());
            let items = rows.into_iter().skip(*offset).take(16).map(|(m,owner)| {
                let owner = owner.as_deref();
                let activity = owner.and_then(|l| l.activity());
                let snapshot = activity.as_ref();
                json!({
                    "session":rook_store::format_session_id(m.id),"title":clip(&m.title,88),
                    "model":clip(&m.model,42),"agent":clip(&m.agent,32),"revision":m.next_seq,
                    "pending_approval": rights.approve && owner.is_some_and(|l|l.approver.phone_review(m.id,root).is_some()),
                    "epoch":owner.map(|l|&l.epoch),"stage":snapshot.map(|a|a.stage),"updated":m.updated_at,
                    "elapsed_secs":owner.map(|l|l.started.elapsed().as_secs()),
                    "idle_secs":snapshot.map(|a|a.idle_secs),"stalled":snapshot.map(|a|a.stalled),
                    "operation":snapshot.and_then(|a|a.operation.as_deref()).map(|name|clip(name,64)),
                    "input_tokens":m.tokens_in,"output_tokens":m.tokens_out,
                })
            }).collect::<Vec<_>>();
            return Ok(json!({"enabled":true,"manage":rights.stop && rights.resume,
                "can_approve":rights.approve,"can_stop":rights.stop,"can_continue":rights.resume,"items":items,"total":total,"active":active,"costs":true,"continue_lookup":true,"schedule_reports":true}));
        }
        Request::Review { session, .. }
        | Request::Decide { session, .. }
        | Request::Costs { session }
        | Request::ContinueStatus { session, .. }
        | Request::Read { session }
        | Request::Stop { session, .. }
        | Request::Continue { session, .. } => rook_store::parse_session_id(session).context("id")?,
    };
    // Scan the delegation family off the async executor, before taking the
    // admission lock. This is a preflight only. Core still enforces the
    // recovery barrier at dispatch if a related turn changes afterwards.
    let review_required = if matches!(request, Request::Read { .. } | Request::Continue { .. }) {
        static REVIEWS: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(2);
        let permit = REVIEWS.try_acquire()?;
        let source = state.clone();
        let folder = root.to_path_buf();
        tokio::task::spawn_blocking(move || -> anyhow::Result<bool> {
            let _permit = permit;
            let core = source.rook.try_read()?;
            let meta = core.store.get_session_limited(session, 256 * 1024)?.context("missing")?;
            ensure!(belongs(&meta.workspace, &folder), "project");
            Ok(core.requires_local_review(session)?)
        })
        .await??
    } else {
        false
    };
    let _admission = state.work.0.lock().await;
    ensure!(!state.drain.active() && !state.work.1.contains(session), "reserved");
    let meta = state.rook.read().await.store.get_session_limited(session, 256 * 1024)?.context("missing")?;
    ensure!(belongs(&meta.workspace, root), "project");
    let (engine, shared) =
        where_it_belongs(state, session).await.map_err(anyhow::Error::msg)?.context("workspace")?;
    let rook = engine.read().await;
    ensure!(rook.workspace.canonicalize()? == root, "project changed");
    if let Request::ContinueStatus { session: name, id } = &request {
        use rook_core::chat_submission::{Status, phone_status};
        let _authorized = grant.admit(&rook.config, root)?;
        let state = match phone_status(&rook, session, grant, id)? {
            Some(Status::Admitted) => "admitted",
            Some(Status::Pending | Status::Created) => "pending",
            None => "unknown",
        };
        return Ok(json!({"session":name,"id":id,"status":state}));
    }
    if matches!(request, Request::Costs { .. }) {
        // Keep full-prefix scans off the request executor and admission lock.
        // The worker retains the permit if a slow client's timeout fires.
        static SCANS: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(2);
        let permit = SCANS.try_acquire()?;
        let store = rook.store.clone();
        drop(rook);
        drop(_admission);
        let mut report = tokio::task::spawn_blocking(move || {
            let _permit = permit;
            rook_core::session_model_usage(&store, session)
        })
        .await??;
        for row in &mut report.models {
            row.model = row.model.take().map(|name| clip(&name, 256));
        }
        let current = state.rook.read().await;
        let meta = current.store.get_session_limited(session, 65536)?.context("missing")?;
        ensure!(belongs(&meta.workspace, root), "project changed");
        let _authorized = grant.admit(&current.config, root)?;
        let c = report.coverage;
        return Ok(json!({
            "models":report.models,"branch":report.branch,
            "known_usd":c.known_subtotal_usd,
            "unassigned":c.usage_events_without_receipt,
            "delegated":c.delegated.known_receipt_subtotal_usd,
            "has_delegates":c.delegated.started>0 || c.delegated.captured_sessions>0,
        }));
    }
    if matches!(request, Request::Read { .. }) {
        let _authorized = grant.admit(&rook.config, root)?;
        if review_required {
            // An earlier answer is not proof that the interrupted work finished.
            return Ok(json!({"reply":null,"review_required":true}));
        }
        let reply = rook.completed_turn(session)?.map(|t| clip(&t.reply, 4096));
        return Ok(json!({"reply":reply}));
    }
    ensure!(!managed::for_session(&rook, session)?.is_some_and(|r| !r.status.terminal()), "managed");
    if let Request::Review { epoch, .. } | Request::Decide { epoch, .. } = &request {
        let live = state.live.read().await;
        let owner = live.get(&session).filter(|l| l.running() && &l.epoch == epoch).context("stale")?;
        let _authorized = grant.admit(&rook.config, root)?;
        let item = owner.approver.phone_review(session, root).context("expired")?;
        ensure!(vault.redact(&item.arguments) == item.arguments, "local review required");
        if let Request::Decide { id, ticket, allow_once, .. } = &request {
            ensure!(id == &item.id && ticket == &item.ticket && owner.running(), "changed");
            ensure!(owner.approver.answer_phone(session, root, id, ticket, *allow_once), "answered");
            return Ok(json!({"ok":true,"id":id,"epoch":epoch}));
        }
        return Ok(json!({"session":rook_store::format_session_id(session),"epoch":epoch,
            "tool":item.tool,"arguments":item.arguments,"seconds":item.seconds,
            "id":item.id,"ticket":item.ticket}));
    }
    let current = state.live.read().await.get(&session).filter(|l| l.running()).cloned();
    match request {
        Request::Continue { revision, text, id, .. } => {
            ensure!(current.is_none() && meta.next_seq == revision && valid(&text, &id), "stale");
            if review_required {
                let _authorized = grant.admit(&rook.config, root)?;
                return Ok(json!({"error":"review_required"}));
            }
            if rook_core::hooks::Hooks::phone_gates(&rook.config.hooks, &text).is_none() {
                return Ok(json!({"error":"local_check"}));
            }
            let settings = Arc::new(Settings::mobile(&rook));
            let options = rook_proto::TurnOptions::default();
            let key = rook_core::chat_submission::phone_id(grant, &id)?;
            // Older clients may have lost the ACK before the scoped-key upgrade.
            let legacy = format!("phone-{id}");
            ensure!(
                rook_core::chat_submission::read(&rook, session, &legacy, &text, &options)?.is_none(),
                "legacy duplicate"
            );
            ensure!(
                rook_core::chat_submission::read(&rook, session, &key, &text, &options)?.is_none(),
                "duplicate"
            );
            let claim = {
                let _guard = grant.admit(&rook.config, root)?;
                rook_core::chat_submission::claim(&rook, Some(session), &key, &text, &options)?
            };
            ensure!(claim.status == rook_core::chat_submission::Status::Created, "concurrent duplicate");
            drop(rook);
            let live = begin(
                state,
                &engine,
                &shared,
                &settings,
                session,
                StartTurn::Prompt(text, Some(claim.key)),
                options,
            )
            .await;
            state.remember(session, live).await;
        }
        Request::Stop { epoch, .. } => {
            let mut live = state.live.write().await;
            ensure!(live.get(&session).is_some_and(|l| l.running() && l.epoch == epoch), "stale");
            let _guard = grant.admit(&rook.config, root)?;
            followups::pause(&rook, session, None).map_err(anyhow::Error::msg)?;
            if let Some(owner) = live.remove(&session) {
                owner.stop();
            }
        }
        _ => unreachable!(),
    }
    Ok(json!({"ok":true}))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[tokio::test(start_paused = true)]
    async fn review_expires_independently_of_the_local_waiter() {
        use rook_tools::policy::{Approval, Approver, ChannelApprover, Risk};
        use std::time::Duration;
        let folder = tempfile::tempdir().unwrap();
        let root = folder.path().canonicalize().unwrap();
        let ctx = rook_tools::ToolContext::new(root.clone());
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let owner = ChannelApprover::new(tx, Duration::from_secs(600), Default::default());
        let risk = Risk::Execute("pwd".into());
        let args = json!({"command":"pwd"});
        for (enabled, body) in [
            (false, args.clone()),
            (true, json!({"command":"pwd","secrets":["key"]})),
            (true, json!({"command":"x".repeat(4097)})),
            (true, json!({"command":"x\u{202e}"})),
            (true, args),
        ] {
            if enabled {
                owner.enable_phone_reviews();
            }
            let prompt = owner.ask_call("run_command", &risk, None, 17, &ctx, &body);
            tokio::pin!(prompt);
            let request =
                tokio::select! { _=&mut prompt=>panic!("expected a local question"),v=rx.recv()=>v.unwrap() };
            assert!(owner.phone_review(18, &root).is_none());
            assert!(owner.phone_review(17, &root.join("other")).is_none());
            if enabled && body == json!({"command":"pwd"}) {
                let item = owner.phone_review(17, &root).unwrap();
                assert_eq!(item.seconds, 300);
                tokio::time::advance(Duration::from_secs(300)).await;
                assert!(!owner.answer_phone(17, &root, &item.id, &item.ticket, true));
                assert!(owner.phone_review(17, &root).is_none());
            } else {
                assert!(owner.phone_review(17, &root).is_none());
            }
            owner.answer(&request.id, Approval::declined());
            assert!(matches!(prompt.await, Approval::Deny(_)));
        }
    }

    #[test]
    fn permissions() {
        for (msg, write) in [
            (r#"{"op":"list"}"#, false),
            (r#"{"op":"read","session":"s"}"#, false),
            (r#"{"op":"costs","session":"s"}"#, false),
            (r#"{"op":"continue_status","session":"s","id":"a"}"#, false),
            (r#"{"op":"continue","session":"s","revision":2,"text":"x","id":"a"}"#, true),
            (r#"{"op":"stop","epoch":"e","session":"s"}"#, true),
        ] {
            let req = serde_json::from_str(msg).unwrap();
            for stop in [false, true] {
                for resume in [false, true] {
                    let rights = Rights { stop, resume, approve: false };
                    assert!(!allowed(false, rights, &req));
                    let expected = !write || if msg.contains("continue") { resume } else { stop };
                    assert_eq!(allowed(true, rights, &req), expected, "{msg}");
                }
            }
        }
        for msg in [
            r#"{"op":"steer","session":"s","epoch":"e","text":"x","id":"a"}"#,
            r#"{"op":"read","session":"s","manage":true}"#,
        ] {
            assert!(serde_json::from_str::<Request>(msg).is_err());
        }
    }
    #[test]
    fn scope() {
        #[cfg(windows)]
        {
            let root = Path::new(r"\\?\C:\work");
            assert!(belongs(r"C:\work", root));
            assert!(!belongs(r"C:\work2", root));
            assert!(!belongs(r"C:\work\..\other", root));
        }
        #[cfg(target_os = "linux")]
        {
            use std::{ffi::OsStr, os::unix::ffi::OsStrExt};
            let root = Path::new("/home/demo/project");
            assert!(belongs("/home/demo/project", root));
            assert!(!belongs(r"/home/demo\project", root));
            assert!(!belongs(r"\\?\/home/demo/project", root));
            let bad = Path::new(OsStr::from_bytes(b"/home/\xff"));
            assert!(!belongs(&bad.to_string_lossy(), bad));
        }
        assert!(serde_json::from_str::<Request>(r#"{"op":"stop","session":"abc"}"#).is_err());
        assert!(!valid("  ", &"a".repeat(32)));
    }
}
