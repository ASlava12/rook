//! Driving a turn from the browser.
//!
//! One websocket per conversation. The turn streams back as it happens, and when
//! the policy wants an approval the socket is what asks — so the web UI is a way
//! to *use* the agent rather than only to read what it did.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use axum::extract::State;
use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::response::{IntoResponse, Response};
use futures_util::{SinkExt, StreamExt};
use tokio::sync::mpsc;

use rook_core::agent::{AgentLoop, Progress};
use rook_core::work::managed;
use rook_llm::Delta;
use rook_proto::AskQuestion;
use rook_proto::queue::Change;
use rook_proto::work::{Action, Conversation, IdentifiedControl, Run, Start, Status, Steer};
use rook_proto::{ApprovalDecision, ChatEvent, ClientMessage};
use rook_tools::ask::{AskRequest, ChannelAsker};
use rook_tools::policy::{Approval, ChannelApprover};

use crate::AppState;

use rook_core::delivery;
pub(crate) mod activity;
pub(crate) mod followups;
#[cfg(any(windows, target_os = "linux"))]
pub(crate) mod mobile;
mod replay;
mod work_slot;

/// `?workspace=` names the project this conversation is in, defaulting to the
/// daemon's own. A connection is bound to one for its life, because a project is
/// what a conversation is about — not something a single prompt changes.
#[derive(serde::Deserialize)]
pub struct Where {
    workspace: Option<std::path::PathBuf>,
    #[serde(default)]
    live_snapshots: bool,
}

pub async fn upgrade(
    ws: WebSocketUpgrade,
    axum::extract::Query(here): axum::extract::Query<Where>,
    State(state): State<Arc<AppState>>,
) -> Response {
    let engine = match state.engine_for(here.workspace.as_deref()).await {
        Ok(engine) => engine,
        Err(why) => return (axum::http::StatusCode::BAD_REQUEST, why).into_response(),
    };
    let equipment = state.equipment_for(&engine).await;
    ws.max_message_size(rook_core::attachments::MAX_FRAME_BYTES)
        .max_frame_size(rook_core::attachments::MAX_FRAME_BYTES)
        .on_upgrade(move |socket| serve(socket, engine, equipment, state, here.live_snapshots))
}

/// Refuses the upgrade before anything else looks at the request.
///
/// A layer rather than a check inside the handler: the handler cannot run until
/// `WebSocketUpgrade` has extracted, so a decision made there is made after the
/// framework has already answered a malformed upgrade — and a rule about who
/// may connect belongs in front of the connecting, not inside it.
pub async fn only_from_this_daemon(
    request: axum::extract::Request,
    next: axum::middleware::Next,
) -> Response {
    if !from_this_daemon(request.headers()) {
        return (
            axum::http::StatusCode::FORBIDDEN,
            "this websocket only accepts connections from the daemon's own page",
        )
            .into_response();
    }
    next.run(request).await
}

/// Whether the upgrade came from the page this daemon serves.
///
/// A websocket is outside the same-origin policy and is not preflighted, so any
/// page the user has open can connect to a daemon on loopback — and what this
/// one reaches is a turn: tools, the workspace, the transcript, and a setting
/// that widens what runs without asking. The other endpoints are covered by
/// their JSON content type forcing a preflight that no CORS header answers;
/// this one has nothing equivalent, so it checks for itself.
///
/// A request with no `Origin` is not a browser — curl, an editor, the tests —
/// and is left alone; a browser always sends one.
fn from_this_daemon(headers: &axum::http::HeaderMap) -> bool {
    let Some(origin) = headers.get(axum::http::header::ORIGIN) else {
        return true;
    };
    let (Ok(origin), Some(Ok(host))) =
        (origin.to_str(), headers.get(axum::http::header::HOST).map(|h| h.to_str()))
    else {
        return false;
    };
    origin.strip_prefix("http://").or_else(|| origin.strip_prefix("https://")) == Some(host)
}

/// Host is untrusted input, even when Origin repeats it (DNS rebinding).
/// Explicit proxy aliases are configuration, not values supplied by the caller.
pub async fn trusted_authority(
    State(allowed): State<Vec<String>>,
    request: axum::extract::Request,
    next: axum::middleware::Next,
) -> Response {
    let authority = request.headers().get(axum::http::header::HOST).and_then(|h| h.to_str().ok());
    let trusted = authority.is_some_and(|host| {
        if allowed.iter().any(|a| a == host) {
            return true;
        }
        host.parse::<axum::http::uri::Authority>().is_ok_and(|a| {
            let name = a.host().trim_matches(['[', ']']);
            name.eq_ignore_ascii_case("localhost")
                || name.parse::<std::net::IpAddr>().is_ok_and(|ip| ip.is_loopback())
        })
    });
    if !trusted || !from_this_daemon(request.headers()) {
        return (axum::http::StatusCode::FORBIDDEN, "untrusted Host or Origin").into_response();
    }
    next.run(request).await
}

async fn serve(
    socket: WebSocket,
    engine: Arc<tokio::sync::RwLock<rook_core::Rook>>,
    shared: Arc<tokio::sync::OnceCell<Shared>>,
    state: Arc<AppState>,
    live_snapshots: bool,
) {
    let (sink, mut stream) = socket.split();
    let limits = engine.read().await.config.server.clone();
    let (outbound, queued) = delivery::channel(limits.chat_queue_events, limits.chat_queue_bytes);

    // One writer task: the turn, the approver and the error path all emit
    // concurrently, and a socket has a single writer.
    let writer = tokio::spawn(write_frames(sink, queued));

    // Settings are cheap and wanted before the first prompt, so they are not in
    // the cell with the expensive things.
    let settings = Arc::new(Settings::new(&*engine.read().await));
    let _ = outbound.send(settings.describe()).await;

    // A client can pipeline the model, effort and prompt without waiting for
    // acknowledgements. A rejected alias must not fall through to the old route.
    let mut rejected_model = false;

    // Which turn this window is watching, and the task carrying it here. The
    // turn itself is the daemon's; this is only the view of it.
    let mut watching: Option<Watching> = None;
    let mut display_session = None;
    let mut extension_changes = engine.read().await.extension_ui_changes();
    let mut live_changes = state.live_changes.subscribe();
    loop {
        let incoming = tokio::select! {
            changed = live_changes.changed() => {
                if changed.is_err() { break; }
                if let Some(session) = watching.as_ref().map(|view| view.session).or(display_session) {
                    let current = state.live.read().await.get(&session).cloned();
                    if let Some(live) = current
                        && !watching.as_ref().and_then(|view| view.live.upgrade())
                            .is_some_and(|previous| Arc::ptr_eq(&previous, &live))
                    {
                        watching = Some(carry_view(&live, session, outbound.clone(), watching, live_snapshots, false));
                    }
                }
                continue;
            }
            changed = extension_changes.changed() => {
                if changed.is_err() { break; }
                // Cancellation publishes its report while the task is still
                // dropping. Read committed reports independently of task state,
                // through this view's bounded delivery queue.
                if let Some(session) = watching.as_ref().map(|w| w.session).or(display_session) {
                    let snapshot = engine.read().await.extension_ui_snapshot(session);
                    if let Ok(event) = snapshot && outbound.send(event).await.is_err() { break; }
                }
                continue;
            }
            incoming = stream.next() => incoming,
        };
        let Some(Ok(message)) = incoming else { break };
        let Message::Text(text) = message else { continue };
        let Ok(incoming) = serde_json::from_str::<ClientMessage>(&text) else { continue };

        if matches!(&incoming, ClientMessage::Setting { name, .. } if name == "model") {
            rejected_model = true;
        }
        let permit = match &incoming {
            ClientMessage::Setting { .. } => Some(state.drain.request()),
            ClientMessage::Approval { .. }
            | ClientMessage::Answers { .. }
            | ClientMessage::Cancel
            | ClientMessage::Stop { .. } => Some(state.drain.interaction()),
            _ => None,
        };
        let _permit = match permit.transpose() {
            Ok(permit) => permit,
            Err(error) => {
                report_window(&outbound, error.to_string()).await;
                continue;
            }
        };
        match incoming {
            ClientMessage::Approval { id, decision } => {
                if let Some(live) = attached(&state, &watching).await {
                    live.approver.answer(
                        &id,
                        match decision {
                            ApprovalDecision::Once => Approval::Once,
                            ApprovalDecision::ForRun => Approval::ForRun,
                            ApprovalDecision::KindForRun => Approval::KindForRun,
                            ApprovalDecision::Deny => Approval::declined(),
                        },
                    );
                }
            }
            ClientMessage::Answers { id, answers } => {
                if let Some(live) = attached(&state, &watching).await {
                    live.asker.answer(&id, answers);
                }
            }
            ClientMessage::Setting { name, value } => {
                // The turn's, while one is running here: changing a stance in a
                // window that is watching a turn means changing that turn's.
                let theirs = attached(&state, &watching).await.filter(|l| l.running());
                let setting = theirs.as_ref().map(|l| l.settings.clone()).unwrap_or(settings.clone());
                if matches!(name.as_str(), "model" | "effort")
                    && let Some(watching) = &watching
                {
                    let rook = engine.read().await;
                    let result = rook.model_selection(watching.session).and_then(|view| {
                        let effort = if name == "effort" {
                            Some(
                                rook_llm::Effort::parse(&value)
                                    .ok_or_else(|| rook_core::CoreError::Other("invalid effort".into()))?,
                            )
                        } else {
                            None
                        };
                        let model = if name == "model" {
                            value.clone()
                        } else {
                            view.selected.unwrap_or_else(|| {
                                setting.model().unwrap_or_else(|| rook.config.agent.model.clone())
                            })
                        };
                        rook.select_model(
                            watching.session,
                            &rook_core::model_selection::Request {
                                effort,
                                id: rook_store::format_session_id(rook_store::new_session_id()),
                                expected_revision: view.revision,
                                model,
                            },
                        )
                    });
                    match result {
                        Ok(receipt) => {
                            if let Err(message) = setting.set("model", &receipt.model) {
                                report_window(&outbound, message).await;
                                continue;
                            }
                            if let Some(effort) = receipt.effort
                                && let Err(message) = setting.set("effort", effort.as_str())
                            {
                                report_window(&outbound, message).await;
                                continue;
                            }
                            if name == "model" {
                                rejected_model = false;
                            }
                            let _ = outbound.send(setting.describe()).await;
                        }
                        Err(error) => report_window(&outbound, error.to_string()).await,
                    }
                    continue;
                }
                if let Err(message) = setting.set(&name, &value) {
                    let _ = outbound.send(ChatEvent::Error { message }).await;
                    continue;
                }
                if name == "model" {
                    rejected_model = false;
                }
                let mut persistence_error = None;
                if let Some(session) = watching.as_ref().map(|w| w.session) {
                    let rook = engine.read().await;
                    if let Err(error) = setting.save_followups(&rook, session, false) {
                        persistence_error =
                            Some(format!("setting changed, but could not save follow-ups: {error}"));
                    }
                    if let Ok(Some(run)) = session_goal(&rook, session)
                        && !run.status.terminal()
                        && let Err(error) = managed::update(&rook, &run.id, |saved| {
                            if let Some(c) = &mut saved.run.conversation {
                                c.model = setting.model();
                                c.effort = setting.effort().as_str().into();
                                c.stance = setting.policy.stance().as_str().into();
                            }
                            Ok(())
                        })
                    {
                        persistence_error =
                            Some(format!("setting changed, but could not save it for restart: {error}"));
                    }
                }
                if let Some(error) = persistence_error {
                    report_window(&outbound, error).await;
                }
                let _ = outbound.send(setting.describe()).await;
            }
            ClientMessage::Cancel | ClientMessage::Stop { .. } => {
                let control = match incoming {
                    ClientMessage::Stop { id, session, generation, turn } => {
                        Some((id, session, generation, turn))
                    }
                    _ => None,
                };
                if let Some((request, destination, generation, turn)) = &control {
                    if request.is_empty()
                        || request.len() > 64
                        || !request
                            .bytes()
                            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-' || byte == b'_')
                    {
                        let _ = outbound
                            .send(ChatEvent::Error {
                                message: "Stop ID must be 1–64 letters, digits, hyphens or underscores"
                                    .into(),
                            })
                            .await;
                        continue;
                    }
                    if generation
                        .as_ref()
                        .is_some_and(|generation| rook_store::parse_session_id(generation).is_none())
                    {
                        let _ = outbound
                            .send(ChatEvent::Error { message: "invalid Stop generation".into() })
                            .await;
                        continue;
                    }
                    if turn.as_ref().is_some_and(|turn| rook_store::parse_session_id(turn).is_none()) {
                        let _ =
                            outbound.send(ChatEvent::Error { message: "invalid Stop turn ID".into() }).await;
                        continue;
                    }
                    if destination.as_ref().is_some_and(|id| rook_store::parse_session_id(id).is_none()) {
                        let _ = outbound
                            .send(ChatEvent::Error { message: "invalid Stop session ID".into() })
                            .await;
                        continue;
                    }
                }
                let observed = watching.as_ref().map(|w| w.session);
                let destination = control
                    .as_ref()
                    .and_then(|(_, session, _, _)| session.as_deref())
                    .and_then(rook_store::parse_session_id);
                if observed.is_some() && destination.is_some() && observed != destination {
                    let _ = outbound
                        .send(ChatEvent::Error {
                            message: "Stop session differs from the attached session".into(),
                        })
                        .await;
                    continue;
                }
                let Some(session) = destination.or(observed) else { continue };
                let id = rook_store::format_session_id(session);
                let goal = session_goal(&*engine.read().await, session);
                match goal {
                    Ok(Some(run)) if !run.status.terminal() => {
                        let paused = match control.as_ref() {
                            Some((request, _, Some(generation), _)) => managed::control_identified(
                                &*engine.read().await,
                                &id,
                                IdentifiedControl {
                                    id: request.clone(),
                                    generation: generation.clone(),
                                    action: Action::Pause,
                                },
                            )
                            .map(|outcome| outcome.already_applied),
                            Some((_, _, None, _)) => {
                                let _ = outbound
                                    .send(ChatEvent::Error {
                                        message: "goal identity is not known yet; attach and retry Stop"
                                            .into(),
                                    })
                                    .await;
                                continue;
                            }
                            None => {
                                managed::control(&*engine.read().await, &id, Action::Pause).map(|_| false)
                            }
                        };
                        match paused {
                            Ok(already_applied) => {
                                if let Some((request, _, generation, _)) = &control {
                                    let _ = outbound
                                        .send(ChatEvent::StopApplied {
                                            id: request.clone(),
                                            generation: generation.clone(),
                                            already_applied,
                                        })
                                        .await;
                                }
                                let _ = outbound
                                    .send(ChatEvent::Agent {
                                        receipt: None,
                                        admission: None, extension_ui: None,
                                        text: if already_applied {
                                            "Stop was already applied; inspect the current goal before stopping it again."
                                        } else {
                                            "Pausing goal after the active operation; /continue resumes it."
                                        }
                                        .into(),
                                    })
                                    .await;
                            }
                            Err(error) => {
                                let _ = outbound.send(ChatEvent::Error { message: error.to_string() }).await;
                            }
                        }
                        continue;
                    }
                    Err(error) => {
                        let _ = outbound.send(ChatEvent::Error { message: error }).await;
                        continue;
                    }
                    _ => {}
                }
                if control.as_ref().is_some_and(|(_, _, generation, _)| generation.is_some()) {
                    let _ = outbound
                        .send(ChatEvent::Error {
                            message:
                                "the observed goal is no longer active; attach and inspect the current turn"
                                    .into(),
                        })
                        .await;
                    continue;
                }
                let _admission = state.work.0.lock().await;
                let rook = engine.read().await;
                let observed_live = watching.as_ref().and_then(|w| w.live.upgrade());
                let current_live = state.live.read().await.get(&session).cloned();
                let matching_live =
                    observed_live.as_ref().zip(current_live.as_ref()).is_some_and(|(observed, current)| {
                        std::sync::Arc::ptr_eq(observed, current) && current.running()
                    });
                let result = match control.as_ref() {
                    Some((request, _, _, Some(turn))) => rook_core::execution::stop_identified(
                        &rook,
                        session,
                        turn,
                        request,
                        |key, receipt| {
                            if !matching_live {
                                return Err(rook_core::CoreError::Other(
                                    "the observed ordinary turn is no longer active; attach and inspect the current turn".into(),
                                ));
                            }
                            followups::pause_with_stop_receipt(&rook, session, key, receipt)
                        },
                    ),
                    _ => followups::pause(&rook, session, None)
                        .map(|()| false)
                        .map_err(rook_core::CoreError::Other),
                };
                match result {
                    Ok(already_applied) => {
                        let cancelled = if already_applied {
                            false
                        } else if let Some(live) = state.live.write().await.remove(&session) {
                            // This socket gets its acknowledgement and ending
                            // directly, in that order. Other observers receive
                            // the ending from the shared replay.
                            if let Some(view) = watching.as_ref().filter(|view| view.session == session) {
                                view.stopping.store(true, Ordering::Release);
                            }
                            live.stop();
                            true
                        } else {
                            false
                        };
                        if let Some((request, _, generation, _)) = &control {
                            let _ = outbound
                                .send(ChatEvent::StopApplied {
                                    id: request.clone(),
                                    generation: generation.clone(),
                                    already_applied,
                                })
                                .await;
                        }
                        if cancelled {
                            let _ = outbound.send(ChatEvent::Cancelled).await;
                        }
                    }
                    Err(error) => {
                        let _ = outbound.send(ChatEvent::Error { message: error.to_string() }).await;
                        continue;
                    }
                }
            }
            ClientMessage::Attach { session } => {
                let Some(id) = rook_store::parse_session_id(&session) else {
                    let _ =
                        outbound.send(ChatEvent::Error { message: format!("no session {session:?}") }).await;
                    continue;
                };
                let live = state.live.read().await.get(&id).cloned();
                display_session = Some(id);
                if let Some(previous) = watching.take() {
                    previous.carrying.abort();
                }
                let running = live.as_ref().is_some_and(|l| l.running());
                let _ = outbound.send(ChatEvent::Attached { session, running }).await;
                restore_extension_ui(&engine, &outbound, id).await;
                match session_goal(&*engine.read().await, id) {
                    Ok(run) => {
                        let _ = outbound.send(goal_event(run.as_ref())).await;
                    }
                    Err(error) => report_window(&outbound, error).await,
                }
                if let Some(live) = live {
                    // What it is running under, not what this window was
                    // showing: a footer reading `autonomous` over a turn in
                    // `assist` explains none of the approvals it asks for.
                    if running {
                        let _ = outbound.send(live.settings.describe()).await;
                    }
                    watching = Some(watch(&live, id, outbound.clone(), watching, live_snapshots));
                }
            }
            ClientMessage::Prompt {
                session,
                text,
                id: submission_id,
                target: submission_target,
                options,
            } => {
                if rejected_model {
                    report_window(
                        &outbound,
                        "Prompt not sent. The model selection failed. Choose an available model and retry."
                            .into(),
                    )
                    .await;
                    continue;
                }
                if submission_id.as_ref().is_some_and(|id| {
                    id.is_empty()
                        || id.len() > 64
                        || !id
                            .bytes()
                            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-' || byte == b'_')
                }) {
                    report_window(
                        &outbound,
                        "instruction id must be 1–64 letters, digits, hyphens or underscores".into(),
                    )
                    .await;
                    continue;
                }
                if submission_target.as_ref().is_some_and(|target| {
                    submission_id.is_none()
                        || target.len() > 128
                        || !target.bytes().all(|byte| {
                            byte.is_ascii_alphanumeric() || byte == b'.' || byte == b'-' || byte == b'_'
                        })
                }) {
                    report_window(
                        &outbound,
                        "submission target requires an ID and must fit in 128 ASCII bytes".into(),
                    )
                    .await;
                    continue;
                }
                // The browser types it too, and it is the same thing there.
                let text = match rook_core::agent::carrying_on(&text) {
                    true => rook_core::agent::CARRY_ON.to_string(),
                    false => text,
                };
                let requested_goal = text.strip_prefix("/goal ").map(str::trim).filter(|s| !s.is_empty());
                if let Some(team) = &options.team {
                    if let Err(why) = team.validate() {
                        report_window(&outbound, why.into()).await;
                        continue;
                    }
                    if requested_goal.is_some()
                        || options.recipe.is_some()
                        || submission_target.is_some()
                        || (team.role.is_some()
                            && (options.output.is_some() || options.output_schema.is_some()))
                    {
                        report_window(&outbound,"team selection needs a new ordinary prompt without recipes or direct-role output contracts".into()).await;
                        continue;
                    }
                }
                // Cover the first-session claim and live registration with the
                // same admission lock used for ordinary turn starts. A second
                // socket must see either the saved claim or its live turn.
                let waiting = rook_core::runtime_diagnostics::queued(
                    rook_core::runtime_diagnostics::Operation::TurnAdmission,
                );
                let admission = state.work.0.lock().await;
                if state.drain.active() {
                    report_window(&outbound, "daemon is draining; no new prompt was admitted. Pending input replies remain available.".into()).await;
                    continue;
                }
                if let Some(waiting) = waiting {
                    waiting.waited(rook_core::runtime_diagnostics::Metric::AdmissionWait);
                }
                if session
                    .as_deref()
                    .and_then(rook_store::parse_session_id)
                    .is_some_and(|id| state.work.1.contains(id))
                {
                    report_window(&outbound, "this session is running in an editor".into()).await;
                    continue;
                }
                let claimed = match (session.as_deref(), submission_id.as_deref()) {
                    (None, Some(request)) => {
                        if submission_target.is_some() {
                            report_window(&outbound, "a new session has no queue target".into()).await;
                            continue;
                        }
                        let model = settings.model();
                        rook_core::chat_submission::claim_new(
                            &*engine.read().await,
                            request,
                            &text,
                            &options,
                            model.as_deref().map(|alias| (alias, settings.effort())),
                        )
                        .map(Some)
                    }
                    (Some(named), Some(request)) => match rook_store::parse_session_id(named) {
                        Some(id) => rook_core::chat_submission::read(
                            &*engine.read().await,
                            id,
                            request,
                            &text,
                            &options,
                        ),
                        None => Ok(None),
                    },
                    _ => Ok(None),
                };
                let claimed = match claimed {
                    Ok(value) => value,
                    Err(error) => {
                        report_window(&outbound, error.to_string()).await;
                        continue;
                    }
                };
                if let Some(claim) = &claimed {
                    let goal_claim = if requested_goal.is_some() {
                        true
                    } else if text == rook_core::agent::CARRY_ON && claim.turn.is_some() {
                        match managed::for_session(&*engine.read().await, claim.session) {
                            Ok(run) => run
                                .as_ref()
                                .is_some_and(|run| claim.turn.as_deref() == Some(run.generation.as_str())),
                            Err(error) => {
                                report_window(&outbound, error.to_string()).await;
                                continue;
                            }
                        }
                    } else {
                        false
                    };
                    if claim.status == rook_core::chat_submission::Status::Admitted {
                        // The committed claim is immutable. Rejoining or
                        // sending its acknowledgement need not hold the
                        // admission lock through socket backpressure.
                        drop(admission);
                        if goal_claim {
                            repeat_goal_claim(
                                &state,
                                &engine,
                                claim,
                                &outbound,
                                &mut watching,
                                live_snapshots,
                            )
                            .await;
                        } else {
                            repeat_claim(&state, &engine, claim, &outbound, &mut watching, live_snapshots)
                                .await;
                        }
                        continue;
                    }
                    let handled = if goal_claim {
                        repeat_goal_claim(&state, &engine, claim, &outbound, &mut watching, live_snapshots)
                            .await
                    } else {
                        repeat_claim(&state, &engine, claim, &outbound, &mut watching, live_snapshots).await
                    };
                    if handled {
                        continue;
                    }
                }
                let id = match session.as_deref().and_then(rook_store::parse_session_id) {
                    Some(id) => Some(id),
                    None if session.is_some() => None,
                    None if claimed.is_some() => claimed.as_ref().map(|claim| claim.session),
                    None => {
                        let started = engine.read().await.start_session("");
                        match started {
                            Ok(id) => Some(id),
                            Err(e) => {
                                report_window(&outbound, e.to_string()).await;
                                continue;
                            }
                        }
                    }
                };
                let Some(id) = id else {
                    report_window(&outbound, format!("no session {:?}", session.unwrap_or_default())).await;
                    continue;
                };
                let goal = session_goal(&*engine.read().await, id);
                let existing = match goal {
                    Ok(run) => run.filter(|r| !r.status.terminal()),
                    Err(error) => {
                        report_window(&outbound, error).await;
                        continue;
                    }
                };
                if existing.is_some() && options.team.is_some() {
                    report_window(&outbound, "a team prompt cannot steer an active goal".into()).await;
                    continue;
                }
                if requested_goal.is_some() || existing.is_some() {
                    let continuation = existing.is_some() && text == rook_core::agent::CARRY_ON;
                    let identified_continuation =
                        continuation && existing.as_ref().is_some_and(|run| !run.generation.is_empty());
                    if claimed.is_some()
                        && (existing.is_some() || requested_goal.is_none())
                        && !(continuation && claimed.as_ref().is_some_and(|claim| claim.turn.is_none()))
                    {
                        report_window(&outbound, "this prompt has a pending ordinary-turn receipt; inspect that turn before starting a goal".into()).await;
                        continue;
                    }
                    if !options.attachments.is_empty() && existing.is_some() {
                        report_window(&outbound, "Attachments cannot be added to a running goal.".into())
                            .await;
                        continue;
                    }
                    let (goal_engine, _) = match where_it_belongs(&state, id).await {
                        Ok(Some(theirs)) => theirs,
                        Ok(None) => (engine.clone(), shared.clone()),
                        Err(error) => {
                            report_window(&outbound, error).await;
                            continue;
                        }
                    };
                    let promotion = if existing.is_none() {
                        state.live.read().await.get(&id).filter(|live| live.running()).cloned()
                    } else {
                        None
                    };
                    let starting = existing.is_none() && promotion.is_none();
                    let selected = promotion
                        .as_ref()
                        .map(|live| live.settings.clone())
                        .unwrap_or_else(|| settings.clone());
                    let previously_watched = watching.as_ref().and_then(|w| w.live.upgrade());
                    let mut interjected = None;
                    let goal_claim_key =
                        if (existing.is_none() || identified_continuation) && submission_id.is_some() {
                            match claimed {
                                Some(ref claim) => Some(claim.key.clone()),
                                None => match rook_core::chat_submission::claim(
                                    &*goal_engine.read().await,
                                    Some(id),
                                    submission_id.as_deref().unwrap_or_default(),
                                    &text,
                                    &options,
                                ) {
                                    Ok(claim) => Some(claim.key),
                                    Err(error) => {
                                        report_window(&outbound, error.to_string()).await;
                                        continue;
                                    }
                                },
                            }
                        } else {
                            None
                        };
                    let result = {
                        let rook = goal_engine.read().await;
                        if let Some(run) = existing {
                            (|| {
                                if !rook_core::agent::carrying_on(&text) && text != rook_core::agent::CARRY_ON
                                {
                                    let notice = if let Some(target) = submission_target.as_deref() {
                                        scoped_correction(
                                            &rook,
                                            id,
                                            target,
                                            correction_id(&submission_id),
                                            text.clone(),
                                        )?
                                    } else {
                                        managed::steer_noticed(
                                            &rook,
                                            &run.id,
                                            Steer { id: correction_id(&submission_id), text: text.clone() },
                                        )?
                                        .1
                                    };
                                    interjected = Some(notice);
                                }
                                if continuation && let Some(claim_key) = goal_claim_key.as_deref() {
                                    managed::resume_with_claim(
                                        &rook,
                                        &run.id,
                                        IdentifiedControl {
                                            id: submission_id.as_deref().unwrap_or_default().into(),
                                            generation: run.generation,
                                            action: Action::Resume,
                                        },
                                        claim_key,
                                    )
                                    .map(|outcome| outcome.run)
                                } else if !run.status.runnable() {
                                    if let Some(control_id) =
                                        submission_id.as_deref().filter(|_| !run.generation.is_empty())
                                    {
                                        managed::control_identified(
                                            &rook,
                                            &run.id,
                                            IdentifiedControl {
                                                id: control_id.into(),
                                                generation: run.generation,
                                                action: Action::Resume,
                                            },
                                        )
                                        .map(|outcome| outcome.run)
                                    } else {
                                        managed::control(&rook, &run.id, Action::Resume)
                                    }
                                } else {
                                    Ok(run)
                                }
                            })()
                        } else {
                            managed::start_with_claim(
                                &rook,
                                Start {
                                    goal: requested_goal.unwrap_or_default().into(),
                                    workspace: None,
                                    autonomous: false,
                                    max_iterations: Some(0),
                                    max_tokens: Some(0),
                                    max_seconds: Some(0),
                                    conversation: Some(Conversation {
                                        session: rook_store::format_session_id(id),
                                        model: selected.model(),
                                        effort: selected.effort().as_str().into(),
                                        stance: selected.policy.stance().as_str().into(),
                                        options,
                                    }),
                                },
                                goal_claim_key.as_deref(),
                            )
                        }
                    };
                    drop(admission);
                    if let Some(receipt) = interjected {
                        let _ = outbound
                            .send(ChatEvent::Interjected { receipt: Some(receipt), text: text.clone() })
                            .await;
                    }
                    match result {
                        Ok(run) => {
                            display_session = Some(id);
                            let joined = crate::work::join_conversation(&state, &run).await;
                            if goal_claim_key.is_some()
                                && let Some(request) = submission_id.as_deref()
                            {
                                acknowledge_goal_prompt(&outbound, id, request).await;
                            }
                            match joined {
                                Ok(Some(live)) => {
                                    if promotion.is_some() {
                                        let receipt = if let Some(target) = submission_target.as_deref() {
                                            scoped_correction(
                                                &*goal_engine.read().await,
                                                id,
                                                target,
                                                correction_id(&submission_id),
                                                text.clone(),
                                            )
                                        } else {
                                            managed::steer_noticed(
                                                &*goal_engine.read().await,
                                                &run.id,
                                                Steer {
                                                    id: correction_id(&submission_id),
                                                    text: text.clone(),
                                                },
                                            )
                                            .map(|(_, notice)| notice)
                                        };
                                        match receipt {
                                            Ok(receipt) => {
                                                let _ = outbound
                                                    .send(ChatEvent::Interjected {
                                                        receipt: Some(receipt),
                                                        text: text.clone(),
                                                    })
                                                    .await;
                                            }
                                            Err(error) => report_window(&outbound, error.to_string()).await,
                                        }
                                    }
                                    let _ = outbound.send(live.settings.describe()).await;
                                    if !previously_watched
                                        .as_ref()
                                        .is_some_and(|previous| Arc::ptr_eq(previous, &live))
                                    {
                                        watching = Some(carry_view(
                                            &live,
                                            id,
                                            outbound.clone(),
                                            watching,
                                            live_snapshots,
                                            !starting,
                                        ));
                                    }
                                }
                                Ok(None) => {
                                    if watching.as_ref().is_some_and(|view| view.session != id)
                                        && let Some(previous) = watching.take()
                                    {
                                        previous.carrying.abort();
                                    }
                                    let _ = outbound.send(goal_event(Some(&run))).await;
                                    let text = if let Some(waiting) = &run.waiting {
                                        format!(
                                            "Checkpoint saved; waiting until unix {}. {}",
                                            waiting.until, waiting.reason
                                        )
                                    } else {
                                        "Goal queued; continuation starts when executor capacity is available.".into()
                                    };
                                    let _ = outbound
                                        .send(ChatEvent::Agent {
                                            admission: None,
                                            extension_ui: None,
                                            receipt: None,
                                            text,
                                        })
                                        .await;
                                    let _ = outbound
                                        .send(ChatEvent::Done {
                                            reply: None,
                                            steps: 0,
                                            input_tokens: 0,
                                            output_tokens: 0,
                                            delegated: Vec::new(),
                                            compactions: 0,
                                            decisions: Vec::new(),
                                            open_questions: Vec::new(),
                                            files_changed: Vec::new(),
                                            stopped: if run.waiting.is_some() {
                                                "work_deferred"
                                            } else {
                                                "work_queued"
                                            }
                                            .into(),
                                        })
                                        .await;
                                }
                                Err(error) => report_window(&outbound, error).await,
                            }
                        }
                        Err(error) => report_window(&outbound, error.to_string()).await,
                    }
                    continue;
                }
                let _admission = admission;
                // Typed while that session's turn runs, it goes to the turn:
                // the window had to wait or cancel, and cancelling loses
                // everything the turn had done to say one sentence to it.
                let current = state.live.read().await.get(&id).filter(|l| l.running()).cloned();
                if let Some(live) = current {
                    if options.team.is_some() {
                        report_window(&outbound, "a team prompt cannot steer a running turn".into()).await;
                        continue;
                    }
                    if !options.attachments.is_empty() {
                        report_window(&outbound, "Attachments cannot be added to a running turn; wait for it to finish or stop it first.".into()).await;
                        continue;
                    }
                    let receipt = if let Some(target) = submission_target.as_deref() {
                        scoped_correction(
                            &*engine.read().await,
                            id,
                            target,
                            correction_id(&submission_id),
                            text.clone(),
                        )
                    } else {
                        rook_core::message_queue::submit_noticed(
                            &*engine.read().await,
                            id,
                            Steer { id: correction_id(&submission_id), text: text.clone() },
                        )
                        .map(|(_, notice)| notice)
                    };
                    let receipt = match receipt {
                        Ok(value) => value,
                        Err(error) => {
                            report_window(&outbound, error.to_string()).await;
                            continue;
                        }
                    };
                    let _ = outbound.send(ChatEvent::Interjected { receipt: Some(receipt), text }).await;
                    // Steering the turn already on screen is not a rejoin:
                    // replacing its view erases local submission receipts.
                    if !watching.as_ref().is_some_and(|w| w.live.ptr_eq(&Arc::downgrade(&live))) {
                        watching = Some(watch(&live, id, outbound.clone(), watching, live_snapshots));
                    }
                    continue;
                }
                if submission_target.is_some() {
                    report_window(
                        &outbound,
                        "queue target is stale; this session has no running turn".into(),
                    )
                    .await;
                    continue;
                }
                let submission_key = match (claimed, submission_id.as_deref()) {
                    (Some(claim), _) => Some(claim.key),
                    (None, Some(request)) => {
                        match rook_core::chat_submission::claim(
                            &*engine.read().await,
                            Some(id),
                            request,
                            &text,
                            &options,
                        ) {
                            Ok(claim) => Some(claim.key),
                            Err(error) => {
                                report_window(&outbound, error.to_string()).await;
                                continue;
                            }
                        }
                    }
                    (None, None) => None,
                };
                // Before the turn, because a setting changed while the daemon
                // ran took a restart — and the restart was something a person
                // had to be told to do.
                if let Some(said) = state.config_if_changed().await {
                    let _ = outbound.send(ChatEvent::Text { text: format!("({said})\n") }).await;
                }
                // A session is somewhere, and continuing one runs it there
                // rather than wherever the window happens to be. A turn
                // resumed from a connection that named no project got the
                // daemon's own workspace: it audited one repository from
                // inside another, was refused the paths it had been reading
                // all along, and said so — which is how this was found.
                let (engine, shared) = match where_it_belongs(&state, id).await {
                    Ok(Some(theirs)) => theirs,
                    Ok(None) => (engine.clone(), shared.clone()),
                    Err(why) => {
                        report_window(&outbound, why).await;
                        continue;
                    }
                };
                let live = begin(
                    &state,
                    &engine,
                    &shared,
                    &settings,
                    id,
                    StartTurn::Prompt(text, submission_key),
                    options,
                )
                .await;
                watching = Some(carry_view(&live, id, outbound.clone(), watching, live_snapshots, false));
                state.remember(id, live).await;
            }
        }
    }

    // The window is gone; the turn is not. Only the view of it ends here —
    // which is the whole point: an hour of work used to end with a closed tab.
    if let Some(watching) = watching {
        watching.carrying.abort();
    }
    drop(outbound);
    let _ = writer.await;
}

async fn repeat_claim(
    state: &Arc<AppState>,
    engine: &Arc<tokio::sync::RwLock<rook_core::Rook>>,
    claim: &rook_core::chat_submission::Claim,
    outbound: &delivery::Sender,
    watching: &mut Option<Watching>,
    live_snapshots: bool,
) -> bool {
    use rook_core::chat_submission::Status;
    if claim.status == Status::Created {
        return false;
    }
    let live = state.live.read().await.get(&claim.session).filter(|live| live.running()).cloned();
    let same_turn = match claim.status {
        Status::Pending if claim.turn.is_none() => true,
        Status::Pending | Status::Admitted => {
            rook_core::chat_submission::current_turn(&*engine.read().await, claim).unwrap_or(false)
        }
        Status::Created => false,
    };
    let session = rook_store::format_session_id(claim.session);
    if same_turn && let Some(live) = live.as_ref() {
        let _ = outbound.send(ChatEvent::Attached { session, running: true }).await;
        restore_extension_ui(engine, outbound, claim.session).await;
        *watching = Some(watch(live, claim.session, outbound.clone(), watching.take(), live_snapshots));
        return true;
    }
    if claim.status == Status::Pending && live.is_some() {
        let _ = outbound.send(ChatEvent::Failed {
            message: "this pending prompt belongs to an earlier turn; stop or finish the current turn before retrying it".into(),
        }).await;
        return true;
    }
    if claim.status == Status::Pending && claim.turn.is_some() {
        let _ = outbound.send(ChatEvent::Failed {
            message: "the earlier turn ended before admitting this prompt; inspect its recovery record before sending a new request".into(),
        }).await;
        return true;
    }
    if claim.status == Status::Admitted {
        acknowledge_admitted(outbound, session).await;
        return true;
    }
    false
}

async fn repeat_goal_claim(
    state: &Arc<AppState>,
    engine: &Arc<tokio::sync::RwLock<rook_core::Rook>>,
    claim: &rook_core::chat_submission::Claim,
    outbound: &delivery::Sender,
    watching: &mut Option<Watching>,
    live_snapshots: bool,
) -> bool {
    use rook_core::chat_submission::Status;
    if claim.status == Status::Created {
        return false;
    }
    let run = match managed::for_session(&*engine.read().await, claim.session) {
        Ok(run) => run,
        Err(error) => {
            report_window(outbound, error.to_string()).await;
            return true;
        }
    };
    let same_generation =
        run.as_ref().is_some_and(|run| claim.turn.as_deref() == Some(run.generation.as_str()));
    if claim.status == Status::Pending {
        if run.as_ref().is_some_and(|run| !run.status.terminal()) {
            report_window(outbound, "this goal receipt is pending while a goal already runs; inspect the current goal before retrying".into()).await;
            return true;
        }
        return false;
    }
    let session = rook_store::format_session_id(claim.session);
    if let Some(request) = claim.key.rsplit('/').next().filter(|id| {
        !id.is_empty()
            && id.len() <= 64
            && id.bytes().all(|byte| byte.is_ascii_alphanumeric() || byte == b'-' || byte == b'_')
    }) {
        acknowledge_goal_prompt(outbound, claim.session, request).await;
    }
    if same_generation
        && run.as_ref().is_some_and(|run| !run.status.terminal())
        && let Some(live) = state.live.read().await.get(&claim.session).filter(|live| live.running()).cloned()
    {
        let _ = outbound.send(ChatEvent::Attached { session, running: true }).await;
        restore_extension_ui(engine, outbound, claim.session).await;
        *watching = Some(watch(&live, claim.session, outbound.clone(), watching.take(), live_snapshots));
        return true;
    }
    acknowledge_admitted(outbound, session).await;
    true
}

async fn restore_extension_ui(
    engine: &Arc<tokio::sync::RwLock<rook_core::Rook>>,
    outbound: &delivery::Sender,
    session: u128,
) {
    let snapshot = engine.read().await.extension_ui_snapshot(session);
    if let Ok(event) = snapshot
        && matches!(&event, ChatEvent::Agent { text, .. } if !text.is_empty())
    {
        let _ = outbound.send(event).await;
    }
}

async fn acknowledge_admitted(outbound: &delivery::Sender, session: String) {
    let _ = outbound.send(ChatEvent::Started { session }).await;
    let _ = outbound.send(ChatEvent::Agent {
        text: "This prompt was already admitted; no new turn was started. Read session history for its recorded result.\n".into(),
        receipt: None,
        admission: None, extension_ui: None,
    }).await;
    let _ = outbound
        .send(ChatEvent::Done {
            reply: None,
            steps: 0,
            input_tokens: 0,
            output_tokens: 0,
            delegated: Vec::new(),
            compactions: 0,
            decisions: Vec::new(),
            open_questions: Vec::new(),
            files_changed: Vec::new(),
            stopped: "already_admitted".into(),
        })
        .await;
}

async fn acknowledge_goal_prompt(outbound: &delivery::Sender, session: u128, request: &str) {
    let _ = outbound
        .send(ChatEvent::Agent {
            text: "Goal request saved.\n".into(),
            receipt: None,
            extension_ui: None,
            admission: Some(rook_proto::PromptAdmission {
                session: rook_store::format_session_id(session),
                id: request.into(),
            }),
        })
        .await;
}

fn correction_id(supplied: &Option<String>) -> String {
    supplied.clone().unwrap_or_else(|| rook_store::format_session_id(rook_store::new_session_id()))
}

fn scoped_correction(
    rook: &rook_core::Rook,
    session: u128,
    target: &str,
    id: String,
    text: String,
) -> rook_core::Result<rook_proto::queue::Notice> {
    let entry = rook_core::message_queue::view::change(
        rook,
        session,
        Change::Submit { target: target.into(), id, text },
    )?;
    Ok(rook_proto::queue::Notice::new(
        rook_store::format_session_id(session),
        entry.reference,
        &entry.receipt,
    ))
}

/// Where a session's turns run: the workspace it was started in, always.
///
/// Not the window's. A session's checkpoints were taken there, its reads were
/// relative to it, and a rewind restores into it — a turn continued anywhere
/// else is a conversation about one project carried out in another. That
/// happened: an audit resumed from a connection that named no project got the
/// daemon's own workspace, was refused the paths it had been reading all along,
/// asked for more latitude to get past the refusals, and was given it.
///
/// A workspace that is gone is a refusal rather than a fallback. Falling back
/// to the window's is exactly the thing above, arrived at politely.
pub(crate) async fn where_it_belongs(
    state: &Arc<AppState>,
    session: u128,
) -> Result<Option<(Arc<tokio::sync::RwLock<rook_core::Rook>>, Arc<tokio::sync::OnceCell<Shared>>)>, String> {
    // Unknown here is a session this daemon has not seen — a new one, which
    // starts where the window is standing.
    let Ok(Some(meta)) = state.rook.read().await.store.get_session(session) else { return Ok(None) };
    let theirs = std::path::PathBuf::from(&meta.workspace);
    let engine = state.engine_for(Some(&theirs)).await.map_err(|why| {
        format!(
            "this session belongs to {} and that is where it has to continue, but {why}",
            theirs.display()
        )
    })?;
    let shared = state.equipment_for(&engine).await;
    Ok(Some((engine, shared)))
}

/// A window's view of one live turn.
struct Watching {
    stopping: Arc<AtomicBool>,
    session: u128,
    live: std::sync::Weak<Live>,
    carrying: tokio::task::JoinHandle<()>,
}

/// The live turn this window is watching, if it is still registered.
async fn attached(state: &Arc<AppState>, watching: &Option<Watching>) -> Option<Arc<Live>> {
    let session = watching.as_ref()?.session;
    state.live.read().await.get(&session).cloned()
}

/// Carry one turn's events to one window: what it missed, then the rest.
///
/// Replaces whatever this window was watching before, so a window that moves
/// between sessions does not end up with two turns writing into it.
fn watch(
    live: &Arc<Live>,
    session: u128,
    to_window: delivery::Sender,
    previous: Option<Watching>,
    live_snapshots: bool,
) -> Watching {
    carry_view(live, session, to_window, previous, live_snapshots, true)
}

fn carry_view(
    live: &Arc<Live>,
    session: u128,
    to_window: delivery::Sender,
    previous: Option<Watching>,
    live_snapshots: bool,
    mut replace: bool,
) -> Watching {
    if let Some(previous) = previous {
        previous.carrying.abort();
    }
    let watched = Arc::downgrade(live);
    let live = live.clone();
    let stopping = Arc::new(AtomicBool::new(false));
    let stopped = stopping.clone();
    let carrying = tokio::spawn(async move {
        let mut approvals_changed = live.approver.changes();
        let mut questions_changed = live.asker.changes();
        let mut private_changed = live.asker.private_input().map(|input| input.changes());
        loop {
            let (mut coming, missed, truncated) = live.join();
            // Starting a new turn keeps this window's prior conversation and
            // optimistic prompt. Reconnect/lag replaces the view; a fresh
            // turn does so only if it already outgrew the replay budget.
            if live_snapshots && (replace || truncated) {
                let approvals = missed.iter().filter_map(|e| match e { ChatEvent::Approval { id, .. } => Some(id.clone()), _ => None }).collect();
                let questions = missed.iter().filter_map(|e| match e {
                    ChatEvent::Ask { id, .. } => Some(id.clone()),
                    ChatEvent::SecretRequest { prompt } => Some(prompt.id.clone()),
                    _ => None,
                }).collect();
                if to_window.send(ChatEvent::Snapshot {
                    session: rook_store::format_session_id(session), running: live.running(), truncated,
                    approvals, questions,
                }).await.is_err() { return; }
            } else if truncated && to_window.send(ChatEvent::Text {
                text: "\n[live view refreshed; recent output follows; saved conversation is in history]\n".into(),
            }).await.is_err() { return; }
            if to_window.send(live.settings.describe()).await.is_err() {
                return;
            }
            for event in missed {
                if stopped.load(Ordering::Acquire) {
                    return;
                }
                if to_window.send(event).await.is_err() {
                    return;
                }
            }
            loop {
                tokio::select! {
                    changed = approvals_changed.changed(), if live_snapshots => {
                        if changed.is_err() || send_inputs(&live, &to_window).await.is_err() { return; }
                    }
                    changed = questions_changed.changed(), if live_snapshots => {
                        if changed.is_err() || send_inputs(&live, &to_window).await.is_err() { return; }
                    }
                    changed=async {match private_changed.as_mut(){Some(changed)=>changed.changed().await,None=>std::future::pending().await}}, if live_snapshots => {
                        if changed.is_err() || send_inputs(&live,&to_window).await.is_err(){return;}
                    }
                    notification = coming.recv() => match notification {
                        Ok(sequence) => {
                            let event = live.backlog.lock().unwrap_or_else(|e| e.into_inner()).get(sequence);
                            let Some(event) = event else { break };
                            if stopped.load(Ordering::Acquire) { return; }
                            // Current requests arrive from their authoritative map,
                            // including resolution; an old relay event is not state.
                            if live_snapshots && matches!(event, ChatEvent::Approval { .. } | ChatEvent::Ask { .. } | ChatEvent::SecretRequest { .. }) { continue; }
                            if to_window.send(event).await.is_err() { return; }
                        }
                        Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => break,
                        Err(tokio::sync::broadcast::error::RecvError::Closed) => return,
                    },
                }
            }
            // The observer has fallen out of the retained range. Rejoin at
            // one atomic snapshot/subscription boundary; the turn keeps going.
            replace = true;
        }
    });
    Watching { session, live: watched, carrying, stopping }
}

async fn send_inputs(live: &Live, to_window: &delivery::Sender) -> Result<(), delivery::Closed> {
    let events = live.inputs();
    let approvals = events
        .iter()
        .filter_map(|event| match event {
            ChatEvent::Approval { id, .. } => Some(id.clone()),
            _ => None,
        })
        .collect();
    let questions = events
        .iter()
        .filter_map(|event| match event {
            ChatEvent::Ask { id, .. } => Some(id.clone()),
            ChatEvent::SecretRequest { prompt } => Some(prompt.id.clone()),
            _ => None,
        })
        .collect();
    to_window.send(ChatEvent::Inputs { approvals, questions }).await?;
    for event in events {
        to_window.send(event).await?;
    }
    Ok(())
}

/// Start a turn that belongs to the daemon.
pub(crate) mod telegram;

enum StartTurn {
    Prompt(String, Option<String>),
    FollowUps,
}

async fn begin(
    state: &Arc<AppState>,
    engine: &Arc<tokio::sync::RwLock<rook_core::Rook>>,
    shared: &Arc<tokio::sync::OnceCell<Shared>>,
    settings: &Arc<Settings>,
    session: u128,
    prompt: StartTurn,
    options: rook_proto::TurnOptions,
) -> Arc<Live> {
    // Resolve before assigning UI controls, installing shared servers or
    // persisting follow-up settings. Core also enforces this for other clients.
    let inherited;
    let settings = if !settings.policy.is_fixed_read_only()
        && match &prompt {
            StartTurn::FollowUps => true,
            StartTurn::Prompt(text, _) => {
                rook_core::agent::carrying_on(text) || text == rook_core::agent::CARRY_ON
            }
        }
        && engine.read().await.store.replay_boundary(session).map_or(true, |b| b.phone)
    {
        inherited = Arc::new(Settings::mobile(&*engine.read().await));
        &inherited
    } else {
        settings
    };
    let calendar;
    let settings = if settings.policy.is_fixed_read_only() {
        settings
    } else {
        let rook = engine.read().await;
        use rook_tools::policy::{Policy, Stance};
        match rook_core::schedules::active_stance(&rook, session).unwrap_or(Some(Stance::ReadOnly)) {
            Some(stance @ (Stance::Assist | Stance::ReadOnly)) => {
                calendar = Arc::new(Settings {
                    policy: Arc::new(Policy::scheduled(stance, &rook.config.sandbox.deny)),
                    effort: std::sync::RwLock::new(settings.effort()),
                    model: std::sync::RwLock::new(settings.model()),
                    config: settings.config.clone(),
                });
                &calendar
            }
            _ => settings,
        }
    };
    let input_limits = engine.read().await.config.user_input;
    let patience = engine.read().await.config.agent.answer_timeout();
    // A question waits longer than an approval, and for the opposite reason:
    // an unanswered approval is denied and nothing was changed, while a turn
    // that stops on an unanswered question throws away everything it did to
    // reach it.
    let deciding = engine.read().await.config.agent.decide_alone_after();

    // What the turn writes into. One receiver, which fans it out to every
    // window attached and to the backlog for the next one.
    let (from_turn, events) = mpsc::unbounded_channel::<ChatEvent>();
    let (approver, relay) = approver(from_turn.clone(), patience, input_limits);
    #[cfg(any(windows, target_os = "linux"))]
    if state.phone_approvals && !settings.policy.is_fixed_read_only() {
        approver.enable_phone_reviews();
    }
    let (asker, ask_relay) = asker(from_turn.clone(), deciding, input_limits);
    let activity = activity::Observation::new(&*engine.read().await, session);
    let watchdog = activity.start(approver.clone(), asker.clone(), from_turn.clone());

    let (said, _) = tokio::sync::broadcast::channel::<u64>(BROADCAST);
    let replay_limits = engine.read().await.config.server.clone();
    let backlog = Arc::new(std::sync::Mutex::new(replay::Replay::new(
        replay_limits.chat_replay_events,
        replay_limits.chat_replay_bytes,
        replay_limits.chat_queue_bytes,
    )));

    // Counted while it runs: a daemon asked to stop should say what stopping
    // would interrupt rather than find out after.
    let counted = state.turn_started();
    let work_slot = Arc::new(work_slot::Slot::new(state));
    let running_turn = turn(
        engine.clone(),
        Connection {
            approver: approver.clone(),
            asker: asker.clone(),
            settings: settings.clone(),
            options,
            activity: Some(activity.clone()),
            work_slot: work_slot.clone(),
        },
        shared.clone(),
        from_turn,
        session,
        prompt,
    );
    let helpers = vec![relay.abort_handle(), ask_relay.abort_handle(), watchdog.abort_handle()];
    let ending = helpers.clone();
    let completed = Arc::new(AtomicBool::new(false));
    let task = tokio::spawn({
        let (said, backlog, activity) = (said.clone(), backlog.clone(), activity.clone());
        let completed = completed.clone();
        async move {
            // Dropped with the future, so a cancelled turn stops being counted
            // where it stops running.
            let _counted = counted;
            everything_it_says(running_turn, events, said, backlog, ending, Some(activity), completed).await;
        }
    });

    Arc::new(Live {
        started: std::time::Instant::now(),
        epoch: rook_store::format_session_id(rook_store::new_session_id()),
        task,
        helpers,
        said,
        backlog,
        approver,
        asker,
        settings: settings.clone(),
        activity: Some(activity),
        completed,
        work_slot,
    })
}

fn session_goal(rook: &rook_core::Rook, session: u128) -> Result<Option<Run>, String> {
    managed::for_session(rook, session).map_err(|e| e.to_string())
}

fn goal_event(run: Option<&Run>) -> ChatEvent {
    ChatEvent::Goal {
        generation: run
            .filter(|run| !run.status.terminal() && rook_store::parse_session_id(&run.generation).is_some())
            .map(|run| run.generation.clone()),
    }
}

/// Recovery recreates the same live conversation, so joining it uses the
/// existing session picker, stream and approval controls.
pub(crate) async fn resume_goal(state: &Arc<AppState>, run: &Run) -> Result<Arc<Live>, String> {
    let conversation = run.conversation.as_ref().ok_or("not a conversation goal")?;
    let session = rook_store::parse_session_id(&conversation.session).ok_or("invalid session")?;
    let engine = state.engine_for(Some(std::path::Path::new(&run.workspace))).await?;
    let shared = state.equipment_for(&engine).await;
    let settings = Arc::new(Settings::new(&*engine.read().await));
    settings.set("stance", &conversation.stance)?;
    settings.set("effort", &conversation.effort)?;
    if let Some(model) = &conversation.model {
        settings.set("model", model)?;
    }
    Ok(begin(
        state,
        &engine,
        &shared,
        &settings,
        session,
        StartTurn::Prompt(run.goal.clone(), None),
        conversation.options.clone(),
    )
    .await)
}

/// How long one frame may take to reach a client before the socket counts as
/// gone rather than slow.
///
/// A `send` on a socket nobody is reading blocks once the kernel's buffer
/// fills, and there is no error to notice. The queue is independently bounded
/// by encoded bytes and frames; this deadline releases a connection whose
/// reader has gone away without ending the daemon-owned turn.
const SEND_DEADLINE: std::time::Duration = std::time::Duration::from_secs(30);

/// Every event, in order, until the socket stops taking them.
///
/// Its own function so the deadline can be tested with a sink that never
/// completes, rather than by holding a real socket unread for thirty seconds.
async fn write_frames<S>(mut sink: S, mut queued: delivery::Receiver)
where
    S: SinkExt<Message> + Unpin,
{
    while let Some(mut frame) = queued.recv().await {
        let text = std::mem::take(&mut frame.text);
        // Both endings are one ending: this socket is not taking frames.
        // Closing the view leaves the daemon-owned turn running.
        match tokio::time::timeout(SEND_DEADLINE, sink.send(Message::Text(text.into()))).await {
            Ok(Ok(())) => {}
            Ok(Err(_)) | Err(_) => break,
        }
    }
    let _ = tokio::time::timeout(SEND_DEADLINE, sink.close()).await;
}

/// What the connection gives a turn: who answers its questions, and what the
/// user has set for the rest of the session.
/// A turn the daemon is running, and everything a window needs to join it.
///
/// The turn used to be a `JoinHandle` held by one socket, aborted when that
/// socket closed. An hour of work ended with a window and nothing said why —
/// and there was no way to leave a turn running and come back to it, which is
/// the thing a long turn most needs.
///
/// It is here instead, and a window is a view. What the turn says goes to
/// everyone attached and into a bounded backlog for whoever attaches next; the
/// approver and the asker belong to the turn, so a question put while nobody
/// was watching is still there to answer when somebody is.
pub struct Live {
    started: std::time::Instant,
    epoch: String,
    activity: Option<Arc<activity::Observation>>,
    completed: Arc<AtomicBool>,
    work_slot: Arc<work_slot::Slot>,
    /// Aborting this is what `Cancel` means, and the only thing that ends a
    /// turn early. A window closing is a window closing.
    task: tokio::task::JoinHandle<()>,
    /// The relays and the fan-out, which have nothing to do once the turn is
    /// gone and would otherwise outlive it as tasks nobody can reach.
    ///
    /// Abort handles rather than the tasks themselves, so the turn can end them
    /// when it finishes and `Cancel` can end them when it does not — the same
    /// three either way, without either owner having to be the only one.
    helpers: Vec<tokio::task::AbortHandle>,
    said: tokio::sync::broadcast::Sender<u64>,
    /// What was said before anyone attached, oldest first.
    ///
    /// Bounded, like everything else that accumulates here: a turn that runs
    /// for an hour with no window open would otherwise hold every token it
    /// produced. Past the bound the oldest go, because the end of a turn is
    /// what somebody joining it wants.
    backlog: Arc<std::sync::Mutex<replay::Replay>>,
    approver: Arc<ChannelApprover>,
    asker: Arc<ChannelAsker>,
    /// What this turn is actually running under.
    ///
    /// The connection that started it chose them, and once a turn outlived its
    /// connection the two stopped being the same thing: a window showed its own
    /// stance in the footer while the turn ran under the one it was started
    /// with, so `autonomous` on the screen asked for approvals because the turn
    /// was in `assist`. A window that joins a turn is shown the turn's, and
    /// changes those rather than its own.
    settings: Arc<Settings>,
}

/// Runs a turn and carries what it says, to the last word.
///
/// The two used to be separate tasks, and the ending raced: a turn's last word
/// — `Done`, or the error that ended it — is put in the queue as the turn
/// returns, and the next line aborted the task that empties the queue. Whether
/// that task had been polled in between was the scheduler's business. Once it
/// had not, and the result was the worst shape a failure can take: eleven
/// minutes of real work, a window still drawing `working…` over it, and a
/// daemon reporting `turns_running: 0` beside it. Nothing was wrong and nothing
/// said so.
async fn everything_it_says(
    running_turn: impl std::future::Future<Output = ()>,
    mut events: mpsc::UnboundedReceiver<ChatEvent>,
    said: tokio::sync::broadcast::Sender<u64>,
    backlog: Arc<std::sync::Mutex<replay::Replay>>,
    ending: Vec<tokio::task::AbortHandle>,
    activity: Option<Arc<activity::Observation>>,
    completed: Arc<AtomicBool>,
) {
    tokio::pin!(running_turn);
    loop {
        tokio::select! {
            // What has been said goes out before the turn is noticed to have
            // ended, so the two cannot swap places.
            biased;
            Some(event) = events.recv() => {
                if matches!(event, ChatEvent::Done { .. } | ChatEvent::Failed { .. } | ChatEvent::Cancelled) {
                    if completed.swap(true, Ordering::AcqRel) { continue; }
                    if let Some(activity) = &activity { activity.observe(&event); }
                }
                fan_out(&backlog, &said, event);
            },
            () = &mut running_turn => break,
        }
    }
    // Nothing more will be asked or answered, and the relays hold senders that
    // would otherwise keep the queue open for as long as the registry keeps the
    // turn.
    for helper in ending {
        helper.abort();
    }
    // The turn has returned and the relays are stopped, so nothing is still
    // being sent: what is left in the queue is the turn's last word, and
    // reading it out is exact rather than a pause long enough to probably be
    // enough.
    while let Ok(event) = events.try_recv() {
        if matches!(event, ChatEvent::Done { .. } | ChatEvent::Failed { .. } | ChatEvent::Cancelled) {
            if completed.swap(true, Ordering::AcqRel) {
                continue;
            }
            if let Some(activity) = &activity {
                activity.observe(&event);
            }
        }
        fan_out(&backlog, &said, event);
    }
    if let Some(activity) = &activity {
        activity.finish();
    }
}

/// One thing a turn said, to everyone who will ever want it: the windows
/// attached now, and the backlog for a window that attaches later.
fn fan_out(
    backlog: &std::sync::Mutex<replay::Replay>,
    said: &tokio::sync::broadcast::Sender<u64>,
    event: ChatEvent,
) {
    let mut kept = backlog.lock().unwrap_or_else(|e| e.into_inner());
    let sequence = kept.push(event);
    // Payload lives only in the bounded replay. The broadcast ring contains
    // sequence notifications, so old broadcasts cannot pin evicted payloads.
    let _ = said.send(sequence);
}

/// How far behind a window may fall before it is told rather than quietly
/// skipped. Only sequence numbers live in this ring; payloads live in the
/// count/byte-bounded replay and a lagging observer takes a fresh snapshot.
const BROADCAST: usize = 4_096;

impl Live {
    pub(crate) fn app_policy(&self) -> Arc<rook_tools::policy::Policy> {
        self.settings.policy.clone()
    }
    pub(crate) fn activity(&self) -> Option<rook_proto::activity::Snapshot> {
        self.activity.as_ref().map(|activity| activity.snapshot(self.running()))
    }
    pub(crate) fn family_activity(&self, session: u128) -> Option<rook_proto::activity::Snapshot> {
        self.activity.as_ref().and_then(|a| a.for_session(session, self.running()))
    }
    pub(crate) fn queue_notice(&self, receipt: rook_proto::queue::Notice, text: String) {
        if self.running() {
            let status = match receipt.status {
                rook_proto::queue::Status::Queued => "queued",
                rook_proto::queue::Status::Accepted => "accepted",
                rook_proto::queue::Status::Withdrawn => "withdrawn",
            };
            let text = if receipt.status == rook_proto::queue::Status::Queued {
                format!("↩ {text}")
            } else {
                format!("Message {status}: {text}")
            };
            fan_out(
                &self.backlog,
                &self.said,
                ChatEvent::Agent { text, receipt: Some(receipt), admission: None, extension_ui: None },
            );
        }
    }
    pub(crate) fn attention(&self) -> Option<rook_core::attention::Live> {
        self.running().then(|| rook_core::attention::Live {
            generation: self.epoch.clone(),
            questions: self.asker.pending_count(),
            approvals: self.approver.pending_count(),
            secrets: self.private_input().map_or(0, |input| input.pending_count()),
        })
    }
    pub(crate) fn needs_input(&self) -> bool {
        self.running() && (self.approver.is_waiting() || self.asker.is_waiting())
    }

    /// Assembled from parts, so the registry's own bookkeeping can be asked
    /// about without starting a turn to ask it.
    #[doc(hidden)]
    #[cfg(test)]
    pub fn for_test(
        task: tokio::task::JoinHandle<()>,
        helpers: Vec<tokio::task::AbortHandle>,
        said: tokio::sync::broadcast::Sender<u64>,
        approver: Arc<ChannelApprover>,
        asker: Arc<ChannelAsker>,
    ) -> Self {
        Self {
            started: std::time::Instant::now(),
            epoch: rook_store::format_session_id(rook_store::new_session_id()),
            task,
            activity: None,
            completed: Default::default(),
            work_slot: Default::default(),
            helpers,
            said,
            backlog: Default::default(),
            approver,
            asker,
            settings: Arc::new(Settings::for_test()),
        }
    }

    pub fn running(&self) -> bool {
        // Publishing an ending commits completion, even while helpers and
        // persisted observations are still being cleaned up.
        !self.completed.load(Ordering::Acquire) && !self.task.is_finished()
    }

    pub(crate) fn has_work_slot(&self) -> bool {
        self.running() && self.work_slot.held()
    }

    /// Everything said so far, then everything said from now on.
    ///
    /// The replay boundary and subscription are atomic with publication.
    /// Input controls come from live requests; a historical approval is not
    /// evidence that anything still waits for a person's decision.
    fn join(&self) -> (tokio::sync::broadcast::Receiver<u64>, Vec<ChatEvent>, bool) {
        let kept = self.backlog.lock().unwrap_or_else(|e| e.into_inner());
        let live = self.said.subscribe();
        let (events, truncated) = kept.snapshot();
        let mut missed: Vec<_> = events
            .into_iter()
            .filter(|event| {
                !matches!(
                    event,
                    ChatEvent::Approval { .. } | ChatEvent::Ask { .. } | ChatEvent::SecretRequest { .. }
                )
            })
            .collect();
        missed.extend(self.inputs());
        if let Some(state) = self.activity() {
            missed.retain(|event| !matches!(event, ChatEvent::Activity { .. }));
            missed.push(ChatEvent::Activity { state });
        }
        (live, missed, truncated)
    }

    fn inputs(&self) -> Vec<ChatEvent> {
        let mut missed = Vec::new();
        for request in self.approver.current() {
            missed.push(ChatEvent::Approval {
                id: request.id,
                tool: request.tool,
                action: request.action,
                preview: request.preview,
                kind: request.kind,
            });
        }
        for request in self.asker.current() {
            missed.push(ChatEvent::Ask {
                id: request.id,
                questions: request
                    .questions
                    .into_iter()
                    .map(|q| AskQuestion { question: q.question, choices: q.choices, multi: q.multi })
                    .collect(),
            });
        }
        if let Some(private) = self.asker.private_input() {
            missed.extend(private.current().into_iter().map(|prompt| ChatEvent::SecretRequest { prompt }));
        }
        missed
    }

    pub(crate) fn private_input(&self) -> Option<Arc<rook_tools::private_input::PrivateInput>> {
        self.asker.private_input().cloned()
    }

    /// End the turn and everything that was carrying it.
    fn stop(&self) {
        self.task.abort();
        for helper in &self.helpers {
            helper.abort();
        }
        // The task carrying ordinary endings has just been aborted. Publish
        // cancellation through the shared replay so every window, including
        // the original caller, can finish without waiting for a socket close.
        if !self.completed.swap(true, Ordering::AcqRel) {
            fan_out(&self.backlog, &self.said, ChatEvent::Cancelled);
            if let Some(activity) = &self.activity {
                activity.observe(&ChatEvent::Cancelled);
            }
        }
        if let Some(activity) = &self.activity {
            activity.finish();
        }
    }

    pub(crate) async fn shutdown(&self) {
        self.stop();
        while !self.task.is_finished() {
            tokio::task::yield_now().await;
        }
    }
}

#[derive(Clone)]
struct Connection {
    work_slot: Arc<work_slot::Slot>,
    activity: Option<Arc<activity::Observation>>,
    options: rook_proto::TurnOptions,
    approver: Arc<ChannelApprover>,
    asker: Arc<ChannelAsker>,
    settings: Arc<Settings>,
}

async fn turn(
    engine: Arc<tokio::sync::RwLock<rook_core::Rook>>,
    connection: Connection,
    shared: Arc<tokio::sync::OnceCell<Shared>>,
    outbound: mpsc::UnboundedSender<ChatEvent>,
    session: u128,
    prompt: StartTurn,
) {
    // Owned so the guard outlives this task's spawn point.
    let rook = engine.clone().read_owned().await;
    // Resolved by the caller, because the daemon has to register the turn
    // under its session before it starts one — a turn that names itself after
    // it is already running cannot be joined while it does so.
    let _ = outbound.send(ChatEvent::Started { session: rook_store::format_session_id(session) });
    match session_goal(&rook, session) {
        Ok(run) => {
            let _ = outbound.send(goal_event(run.as_ref()));
        }
        Err(error) => return ended_badly(&rook, session, &outbound, error),
    }

    if let Err(error) =
        connection.settings.save_followups(&rook, session, matches!(&prompt, StartTurn::Prompt(_, _)))
    {
        return ended_badly(&rook, session, &outbound, error);
    }
    match session_goal(&rook, session) {
        Ok(Some(run)) if run.status.runnable() => {
            drop(rook);
            goal_turn(&engine, &connection, &shared, &outbound, session, &run.id).await;
            return;
        }
        Err(error) => return ended_badly(&rook, session, &outbound, error),
        _ => {}
    }

    // The connection's choice where it has made one, and the configured
    // endpoint otherwise. Read here rather than carried in: a turn takes the
    // setting as it stands when the turn starts, which is what "the next turn"
    // means to somebody who has just switched.
    let named = connection.settings.model();
    let provider = match rook.provider_for_turn(session, named.as_deref()) {
        Ok(provider) => provider,
        Err(e) => return ended_badly(&rook, session, &outbound, e.to_string()),
    };

    let equipment = shared.clone();
    let shared = Shared::for_turn(&shared, &rook, &connection.settings).await;

    let mut agent = AgentLoop::new(&rook, provider.into(), session);
    agent.observer = connection
        .activity
        .clone()
        .map(|observation| observation as Arc<dyn rook_core::agent::observe::Observer>);
    agent.submission_key = match &prompt {
        StartTurn::Prompt(_, key) => key.clone(),
        StartTurn::FollowUps => None,
    };
    followups::configure(&mut agent, connection.settings.clone());
    agent.policy = connection.settings.policy.clone();
    if let Err(e) = telegram::configure(&mut agent) {
        return ended_badly(&rook, session, &outbound, e.to_string());
    }
    agent.effort = connection.settings.effort();
    agent.approver = connection.approver.clone();
    agent.ask_via(connection.asker.clone());
    agent.options = connection.options.clone();
    Shared::attach(shared, &mut agent);

    let emit = outbound.clone();
    // Cloned out before the loop borrows the agent: a call's phrase names paths
    // the way somebody standing in this project would.
    let workspace = rook.workspace.clone();
    let mut progress = |progress: Progress<'_>| {
        if let Some(event) = as_event(progress, &workspace) {
            let _ = emit.send(event);
        }
    };
    let result = match prompt {
        StartTurn::Prompt(prompt, _) => agent.run_with(&prompt, &mut progress).await.map(Some),
        StartTurn::FollowUps => agent.run_followups(&mut progress).await,
    };

    if let Err(error) = connection.settings.save_followups(&rook, session, false) {
        return ended_badly(&rook, session, &outbound, error);
    }
    // /goal can promote a turn already in flight. Keep its observer, approval
    // channels and settings instead of ending the stream between stages.
    if let Ok(Some(run)) = session_goal(&rook, session)
        && run.status.runnable()
    {
        drop(agent);
        drop(rook);
        goal_turn(&engine, &connection, &equipment, &outbound, session, &run.id).await;
        return;
    }
    match result {
        Ok(Some(outcome)) => ended_outcome(&outbound, outcome),
        Ok(None) => {
            let _ = outbound.send(ChatEvent::Cancelled);
        }
        Err(e) => {
            ended_badly(&rook, session, &outbound, e.to_string());
        }
    }
}

fn ended_outcome(outbound: &mpsc::UnboundedSender<ChatEvent>, outcome: rook_core::agent::TurnOutcome) {
    for text in &outcome.facts_learned {
        let _ = outbound.send(ChatEvent::Remembered { text: text.clone() });
    }
    for text in &outcome.facts_forgotten {
        let _ = outbound.send(ChatEvent::Forgot { text: text.clone() });
    }
    let _ = outbound.send(ChatEvent::Done {
        reply: Some(outcome.reply.clone()),
        steps: outcome.steps,
        input_tokens: outcome.input_tokens,
        output_tokens: outcome.output_tokens,
        delegated: outcome.delegated,
        compactions: outcome.compactions,
        decisions: outcome.decisions,
        open_questions: outcome.open_questions,
        files_changed: outcome.files_changed,
        stopped: outcome.stopped,
    });
}

async fn goal_turn(
    engine: &Arc<tokio::sync::RwLock<rook_core::Rook>>,
    connection: &Connection,
    equipment: &tokio::sync::OnceCell<Shared>,
    outbound: &mpsc::UnboundedSender<ChatEvent>,
    session: u128,
    id: &str,
) {
    let shared = {
        let rook = engine.read().await;
        Shared::for_turn(equipment, &rook, &connection.settings).await
    };
    let _ = outbound.send(ChatEvent::Agent { receipt: None, admission: None, extension_ui: None, text: "Goal started in this session; continuing automatically between stages. Ctrl-C pauses; /continue resumes.".into() });
    let mut announced_retry = None;
    let mut announced_generation = None;
    let mut capacity_since = None;
    loop {
        let rook = engine.read().await;
        let run = match managed::read(&rook, id) {
            Ok(saved) => saved.run,
            Err(error) => return ended_badly(&rook, session, outbound, error.to_string()),
        };
        if announced_generation.as_deref() != Some(run.generation.as_str()) {
            let _ = outbound.send(goal_event(Some(&run)));
            announced_generation = Some(run.generation.clone());
        }
        let followups_ready = match goal_followups_ready(&rook, session, &run) {
            Ok(ready) => ready,
            Err(error) => return ended_badly(&rook, session, outbound, error),
        };
        // Admission and waiting must agree even across a wall-clock second.
        let now = managed::now();
        if (crate::work::ready(&run, now) || followups_ready) && !connection.work_slot.held() {
            // Admission takes work -> config locks. Never wait for it while
            // retaining this project's engine guard, including during reload.
            drop(rook);
            match connection.work_slot.acquire().await {
                Ok(true) => {}
                Ok(false) => {
                    if capacity_since.is_none() {
                        let at = run.next_attempt_at.unwrap_or_else(managed::now);
                        capacity_since = Some(at);
                        if let Some(activity) = &connection.activity {
                            let _ = outbound.send(ChatEvent::Activity { state: activity.retry_wait(at) });
                        }
                        let _ = outbound.send(ChatEvent::Agent {
                            receipt: None,
                            admission: None,
                            extension_ui: None,
                            text: "Continuation is ready; waiting for an available work slot.".into(),
                        });
                    }
                    tokio::time::sleep(std::time::Duration::from_secs(1)).await;
                }
                Err(error) => {
                    let rook = engine.read().await;
                    return ended_badly(&rook, session, outbound, error);
                }
            }
            // Re-read generation, pause/cancel and any changed deadline after
            // admission rather than acting on the state read before waiting.
            continue;
        }
        if !run.status.runnable() {
            if run.status.terminal() {
                let _ = outbound.send(goal_event(Some(&run)));
            }
            if !ended_goal(&rook, outbound, session, run, connection, shared, followups_ready).await {
                return;
            }
            announced_retry = None;
            drop(rook);
            continue;
        }
        if let Some(at) = run.next_attempt_at.filter(|at| *at > now) {
            if run.waiting.is_some() {
                ended_goal(&rook, outbound, session, run, connection, shared, false).await;
                return;
            }
            connection.work_slot.release();
            if announced_retry != Some(at) {
                if let Some(activity) = &connection.activity {
                    let _ = outbound.send(ChatEvent::Activity { state: activity.retry_wait(at) });
                }
                let _ = outbound.send(ChatEvent::Agent {
                    admission: None,
                    extension_ui: None,
                    receipt: None,
                    text: format!("Goal saved; retry in {}s: {}", at - managed::now().min(at), run.reason),
                });
                announced_retry = Some(at);
            }
            drop(rook);
            tokio::time::sleep(std::time::Duration::from_secs(1)).await;
            continue;
        }
        announced_retry = None;
        capacity_since = None;
        if let Some(activity) = &connection.activity
            && let Some(state) = activity.clear_retry()
        {
            let _ = outbound.send(ChatEvent::Activity { state });
        }
        let result = managed::advance(
            &rook,
            id,
            |session| {
                let named = connection.settings.model();
                let provider = rook.provider_for_turn(session, named.as_deref())?;
                let mut agent = AgentLoop::new(&rook, provider.into(), session);
                agent.observer = connection
                    .activity
                    .clone()
                    .map(|observation| observation as Arc<dyn rook_core::agent::observe::Observer>);
                followups::configure(&mut agent, connection.settings.clone());
                agent.policy = connection.settings.policy.clone();
                telegram::configure(&mut agent)?;
                agent.effort = connection.settings.effort();
                agent.approver = connection.approver.clone();
                agent.ask_via(connection.asker.clone());
                agent.options = run
                    .conversation
                    .as_ref()
                    .map_or_else(|| connection.options.clone(), |conversation| conversation.options.clone());
                if run.iterations > 0 {
                    agent.options.attachments.clear();
                }
                Shared::attach(shared, &mut agent);
                Ok(agent)
            },
            |progress| {
                if let Some(event) = as_event(progress, &rook.workspace) {
                    let _ = outbound.send(event);
                }
            },
        )
        .await;
        match result {
            Ok(run) if run.status.runnable() && run.waiting.is_some() => {
                ended_goal(&rook, outbound, session, run, connection, shared, false).await;
                return;
            }
            Ok(run) if !run.status.runnable() => {
                if run.status.terminal() {
                    let _ = outbound.send(goal_event(Some(&run)));
                }
                let ready = match goal_followups_ready(&rook, session, &run) {
                    Ok(ready) => ready,
                    Err(error) => return ended_badly(&rook, session, outbound, error),
                };
                if !ended_goal(&rook, outbound, session, run, connection, shared, ready).await {
                    return;
                }
                announced_retry = None;
            }
            Ok(run) if run.status == Status::Queued => {
                let _ = outbound.send(ChatEvent::Agent {
                    admission: None,
                    extension_ui: None,
                    receipt: None,
                    text: format!(
                        "Continuing goal in this session (stage {}).",
                        run.iterations.saturating_add(1)
                    ),
                });
            }
            Err(error) => {
                let _ = managed::update(&rook, id, |s| {
                    if s.run.status.runnable() {
                        s.run.status = Status::Blocked;
                        s.run.reason = error.to_string().chars().take(2048).collect();
                    }
                    Ok(())
                });
                return ended_badly(&rook, session, outbound, error.to_string());
            }
            _ => {}
        }
        // Release the engine between stages: keeping its read guard for days
        // would prevent configuration reload and maintenance for the same days.
        drop(rook);
        tokio::time::sleep(std::time::Duration::from_secs(1)).await;
    }
}

fn goal_followups_ready(rook: &rook_core::Rook, session: u128, run: &Run) -> Result<bool, String> {
    if run.status == Status::Completed {
        rook_core::message_queue::followups::ready(rook, session).map_err(|error| error.to_string())
    } else {
        Ok(false)
    }
}

async fn ended_goal(
    rook: &rook_core::Rook,
    outbound: &mpsc::UnboundedSender<ChatEvent>,
    session: u128,
    run: Run,
    connection: &Connection,
    shared: Option<&Shared>,
    followups_ready: bool,
) -> bool {
    if followups_ready {
        let named = connection.settings.model();
        let provider = match rook.provider_for_turn(session, named.as_deref()) {
            Ok(provider) => provider,
            Err(error) => {
                ended_badly(rook, session, outbound, error.to_string());
                return false;
            }
        };
        let mut agent = AgentLoop::new(rook, provider.into(), session);
        agent.observer = connection
            .activity
            .clone()
            .map(|observation| observation as Arc<dyn rook_core::agent::observe::Observer>);
        followups::configure(&mut agent, connection.settings.clone());
        agent.policy = connection.settings.policy.clone();
        if let Err(e) = telegram::configure(&mut agent) {
            ended_badly(rook, session, outbound, e.to_string());
            return false;
        }
        agent.effort = connection.settings.effort();
        agent.approver = connection.approver.clone();
        agent.ask_via(connection.asker.clone());
        Shared::attach(shared, &mut agent);
        let result = agent
            .run_followups(|progress| {
                if let Some(event) = as_event(progress, &rook.workspace) {
                    let _ = outbound.send(event);
                }
            })
            .await;
        // /goal may replace the completed generation while its follow-up is
        // running. Keep the observer and shared controls through that handoff;
        // the outer loop will also report a newly paused goal accurately.
        match session_goal(rook, session) {
            Ok(Some(current)) if current.identity() != run.identity() => return true,
            Err(error) => {
                ended_badly(rook, session, outbound, error);
                return false;
            }
            _ => {}
        }
        match result {
            Ok(Some(outcome)) => {
                ended_outcome(outbound, outcome);
                return false;
            }
            Ok(None) => {}
            Err(error) => {
                ended_badly(rook, session, outbound, error.to_string());
                return false;
            }
        }
    }
    let last = rook
        .completed_turn(session)
        .ok()
        .flatten()
        .filter(|outcome| run.waiting.is_none() || outcome.stopped == "work_deferred");
    let stopped = match run.status {
        Status::Completed => "end_turn",
        Status::Paused | Status::Cancelled => "work_paused",
        _ if run.waiting.is_some() && run.status.runnable() => "work_deferred",
        _ => "blocked",
    };
    if let Some(waiting) = &run.waiting
        && run.status.runnable()
    {
        let _ = outbound.send(ChatEvent::Agent {
            admission: None, extension_ui: None, receipt: None,
            text: format!("Saved checkpoint; waiting until unix {}. {} The daemon resumes this transcript when due; pause or cancel prevents automatic continuation, /continue resumes early.", waiting.until, waiting.reason),
        });
    }
    let _ = outbound.send(ChatEvent::Done {
        reply: Some(if run.reply.is_empty() { run.reason.clone() } else { run.reply }),
        steps: last.as_ref().map_or(0, |o| o.steps),
        input_tokens: last.as_ref().map_or(0, |o| o.input_tokens),
        output_tokens: last.as_ref().map_or(0, |o| o.output_tokens),
        delegated: last.as_ref().map_or_else(Vec::new, |o| o.delegated.clone()),
        compactions: last.as_ref().map_or(0, |o| o.compactions),
        decisions: Vec::new(),
        open_questions: if stopped == "blocked" { vec![run.reason] } else { Vec::new() },
        files_changed: last.map_or_else(Vec::new, |o| o.files_changed),
        stopped: stopped.into(),
    });
    false
}

/// What a window is told about one step of a turn.
///
/// `None` for the two deltas that only mark the end of a stream the window has
/// already been given.
fn as_event(progress: Progress<'_>, workspace: &std::path::Path) -> Option<ChatEvent> {
    Some(match progress {
        // Committed revision notifications deliver these through each view's
        // bounded queue. Do not enqueue full snapshots in the turn's ordinary
        // unbounded progress channel.
        Progress::ExtensionUi(_) => return None,
        Progress::Turn { id } => ChatEvent::Turn { id: id.into(), prompt_id: None },
        Progress::PromptAdmitted { id, turn } => {
            ChatEvent::Turn { id: turn.into(), prompt_id: Some(id.into()) }
        }
        Progress::Delta(Delta::Effort(report)) => ChatEvent::ModelRequest {
            model: report.provider.clone(),
            requested_effort: report.requested.as_str().into(),
            effort: report.applied.describe(),
        },
        Progress::Delta(Delta::Text(text)) => ChatEvent::Text { text: text.clone() },
        Progress::Delta(Delta::Reasoning(text)) => ChatEvent::Reasoning { text: text.clone() },
        Progress::Delta(Delta::ToolCall(call)) => ChatEvent::Tool {
            name: call.name.clone(),
            doing: rook_core::calls::doing(&call.name, Some(&call.arguments), workspace),
        },
        // A sub-agent working is not the model thinking. Both of these were
        // `Reasoning` over the socket and `Agent` when the turn ran in the
        // window itself, so the same work read as two different things
        // depending on which side of a socket somebody was watching from.
        Progress::Delegated { task, done, total } => ChatEvent::Agent {
            receipt: None,
            admission: None,
            extension_ui: None,
            text: format!("  [{done}/{total}] {task}"),
        },
        // Counted from one, because the reader is a person and the first
        // sub-agent is the first, not the zeroth.
        Progress::Delegating { at, doing } => ChatEvent::Agent {
            admission: None,
            extension_ui: None,
            receipt: None,
            text: format!("    {}", rook_core::calls::delegating(at, doing)),
        },
        Progress::FollowUp { id } => ChatEvent::FollowUp { id: id.into() },
        Progress::Working { call, said } => {
            ChatEvent::ToolWorking { name: call.to_string(), said: said.to_string() }
        }
        // What the person said while it ran, at the moment it is taken up.
        Progress::Heard { text, receipt } => ChatEvent::Agent {
            receipt: receipt.cloned(),
            admission: None,
            extension_ui: None,
            text: format!("  ✓ taken up: {text}"),
        },
        Progress::ToolDone { name, failed, result_seq } => {
            ChatEvent::ToolDone { name: name.to_string(), failed, result_seq }
        }
        Progress::Step { at, of } => ChatEvent::Step { at, of },
        // A model that has been asked and has not begun to answer, said the
        // same way a tool that is taking a while is: a line that is replaced
        // rather than added to, because it is one fact changing.
        Progress::Waiting { secs, patience } => ChatEvent::ToolWorking {
            name: "model".to_string(),
            said: rook_core::calls::waiting(secs, patience),
        },
        Progress::ProviderWait { wait } => ChatEvent::ToolWorking {
            name: "model".into(),
            said: wait.map_or("provider wait ended".into(), |wait| wait.describe()),
        },
        Progress::Context { used, size } => ChatEvent::Context { used, size },
        Progress::Spent { input, output, cached } => {
            ChatEvent::Spent { input_tokens: input, output_tokens: output, cached_tokens: cached }
        }
        Progress::Delta(
            Delta::Done { .. }
            | Delta::ReasoningDone(_)
            | Delta::Dispatch(_)
            | Delta::IncompleteDetails(_)
            | Delta::ResponseMetadata { .. },
        ) => return None,
    })
}

/// A turn ending badly, said to whoever is watching and written into the
/// session either way.
///
/// It used to be only said. The reason went to the window as one message and
/// nowhere else, so a window that had closed — or a message lost on the way,
/// which happened — left a session that simply stopped: two hundred and
/// eighteen events, no ending, and nothing anywhere to say why. The store
/// outlives the window, the connection and the daemon, and `session show` is
/// where someone looks afterwards.
fn ended_badly(
    rook: &rook_core::Rook,
    session: u128,
    outbound: &mpsc::UnboundedSender<ChatEvent>,
    message: String,
) {
    if let Err(error) = followups::pause(rook, session, Some(message.clone())) {
        tracing::warn!("could not pause follow-ups after failure: {error}");
    }
    if let Err(e) = rook.log(session, rook_store::EventKind::Note, "failed", &message) {
        tracing::warn!("could not record why the turn ended: {e}");
    }
    report(outbound, message);
}

async fn report_window(outbound: &delivery::Sender, message: String) {
    let _ = outbound.send(ChatEvent::Failed { message }).await;
}

fn report(outbound: &mpsc::UnboundedSender<ChatEvent>, message: String) {
    let _ = outbound.send(ChatEvent::Failed { message });
}

/// What a connection keeps between turns.
/// What a turn needs and nobody wants rebuilt: the language-server pool, the
/// MCP session and the commands left running.
///
/// Per project rather than per connection, because for a daemon the front end
/// is the daemon. Rebuilt on every socket, a browser reload re-indexed every
/// language server, respawned every MCP server, and killed every background
/// command the agent had started.
pub struct Shared {
    pub(crate) servers: Arc<rook_core::lsp::Servers>,
    pub(crate) mcp: Arc<rook_core::McpSession>,
    pub jobs: Arc<rook_tools::jobs::Jobs>,
}

impl Shared {
    // Do not initialize a project pool for a phone, or reuse one started by
    // a desktop window. Connecting an MCP stdio server can itself run code.
    async fn for_turn<'a>(
        cell: &'a tokio::sync::OnceCell<Self>,
        rook: &rook_core::Rook,
        settings: &Settings,
    ) -> Option<&'a Self> {
        if settings.policy.is_fixed_read_only() {
            return None;
        }
        Some(cell.get_or_init(|| Self::for_project(rook)).await)
    }

    fn attach(shared: Option<&Self>, agent: &mut AgentLoop<'_>) {
        if let Some(shared) = shared {
            rook_core::agent::equip(agent, shared.servers.clone(), &shared.mcp, shared.jobs.clone());
        }
    }

    pub async fn for_project(rook: &rook_core::Rook) -> Self {
        Self {
            servers: rook_core::agent::servers_for(&rook.config, &rook.workspace),
            mcp: Arc::new(rook.connect_mcp().await),
            jobs: rook_core::agent::jobs_for(&rook.config),
        }
    }
}

/// What the browser may change for the rest of the connection.
struct Settings {
    policy: Arc<rook_tools::policy::Policy>,
    effort: std::sync::RwLock<rook_llm::Effort>,
    /// The endpoint this connection's next turn runs on, where it is not the
    /// configured one.
    ///
    /// The next one, not the one in flight: moving a turn between endpoints
    /// part-way throws away the cached prefix of everything it has sent and
    /// hands its next step to a model that did not write the last one. So this
    /// is the one setting here that a running turn does not take up.
    model: std::sync::RwLock<Option<String>>,
    /// The one this connection was opened against, for checking a name against
    /// `[models]` without reaching back through the registry for a lock that
    /// this is holding one side of.
    config: rook_core::Config,
}

impl Settings {
    fn new(rook: &rook_core::Rook) -> Self {
        Self {
            policy: rook_core::agent::policy_for(&rook.config),
            effort: std::sync::RwLock::new(rook.config.agent.effort()),
            model: std::sync::RwLock::new(None),
            config: rook.config.clone(),
        }
    }

    fn mobile(rook: &rook_core::Rook) -> Self {
        Self { policy: Arc::new(rook_tools::policy::Policy::fixed_read_only()), ..Self::new(rook) }
    }

    /// A policy and an effort that no config was read for, so the registry's
    /// own bookkeeping can be tested without a project on disk. Reached only
    /// through `Live::for_test`, which is the seam.
    #[cfg(test)]
    fn for_test() -> Self {
        let (policy, _) =
            rook_tools::policy::Policy::compile(rook_tools::policy::Stance::ALL[0], &[], &[], &[]);
        Self {
            policy: Arc::new(policy),
            effort: std::sync::RwLock::new(rook_llm::Effort::ALL[0]),
            model: std::sync::RwLock::new(None),
            config: rook_core::Config::default(),
        }
    }

    fn effort(&self) -> rook_llm::Effort {
        *self.effort.read().unwrap_or_else(|e| e.into_inner())
    }

    /// The endpoint chosen here, where one has been.
    fn model(&self) -> Option<String> {
        self.model.read().unwrap_or_else(|e| e.into_inner()).clone()
    }

    fn describe(&self) -> ChatEvent {
        ChatEvent::Settings {
            mode: self.policy.stance().as_str().into(),
            effort: self.effort().as_str().into(),
            stances: if self.policy.is_fixed_read_only() || self.policy.is_scheduled() {
                vec![self.policy.stance().as_str().to_owned()]
            } else {
                rook_tools::policy::Stance::ALL.iter().map(|s| s.as_str().to_string()).collect()
            },
            efforts: rook_llm::Effort::ALL.iter().map(|e| e.as_str().to_string()).collect(),
            // What it is running on and what else it could: a page that drew
            // its own list would be drawing its memory of the file rather than
            // the file, and the file is what the engine reads.
            model: self.model().unwrap_or_else(|| self.config.agent.model.clone()),
            models: self.config.models.keys().cloned().collect(),
        }
    }

    fn set(&self, name: &str, value: &str) -> Result<(), String> {
        match name {
            "stance" | "mode" if self.policy.is_scheduled() && value != self.policy.stance().as_str() => {
                Err("the schedule fixes permissions for this run".into())
            }
            "stance" | "mode" if self.policy.is_fixed_read_only() && value != "readonly" => {
                Err("phone turns are restricted to read-only mode".into())
            }
            "stance" | "mode" => rook_tools::policy::Stance::parse(value)
                .map(|mode| self.policy.set_stance(mode))
                .ok_or_else(|| format!("no mode {value:?}")),
            "effort" => rook_llm::Effort::parse(value)
                .map(|effort| *self.effort.write().unwrap_or_else(|e| e.into_inner()) = effort)
                .ok_or_else(|| format!("no effort {value:?}")),
            // Checked through the function that will build it, so a name with a
            // typo in it says so while somebody is still looking at what they
            // typed rather than at the top of the next turn.
            "model" => rook_core::models::usable(&self.config, value).map(|()| {
                *self.model.write().unwrap_or_else(|e| e.into_inner()) = Some(value.to_string());
            }),
            other => Err(format!("no setting {other:?}")),
        }
    }
}

/// Relays the agent's questions to the browser and routes the answers back.
pub(crate) fn asker(
    outbound: mpsc::UnboundedSender<ChatEvent>,
    patience: std::time::Duration,
    limits: rook_tools::pending::Limits,
) -> (Arc<ChannelAsker>, tokio::task::JoinHandle<()>) {
    let (requests, mut incoming) = mpsc::unbounded_channel::<AskRequest>();
    let (secrets, mut private_requests) = mpsc::unbounded_channel::<rook_proto::SecretPrompt>();
    let private = Arc::new(rook_tools::private_input::PrivateInput::new(secrets, patience, limits));
    let relay = tokio::spawn(async move {
        loop {
            tokio::select! {
                request = incoming.recv() => {
                    let Some(request) = request else { break };
                    let questions = request.questions.into_iter()
                        .map(|q| AskQuestion { question: q.question, choices: q.choices, multi: q.multi })
                        .collect();
                    if outbound.send(ChatEvent::Ask { id: request.id, questions }).is_err() { break; }
                }
                prompt = private_requests.recv() => {
                    let Some(prompt) = prompt else { break };
                    if outbound.send(ChatEvent::SecretRequest { prompt }).is_err() { break; }
                }
            }
        }
    });
    (Arc::new(ChannelAsker::new(requests, patience, limits).with_private_input(private)), relay)
}

/// Relays approval requests to the browser and routes the answers back.
pub(crate) fn approver(
    outbound: mpsc::UnboundedSender<ChatEvent>,
    patience: std::time::Duration,
    limits: rook_tools::pending::Limits,
) -> (Arc<ChannelApprover>, tokio::task::JoinHandle<()>) {
    let (requests, mut incoming) = mpsc::unbounded_channel::<rook_tools::policy::ApprovalRequest>();
    let relay = tokio::spawn(async move {
        while let Some(request) = incoming.recv().await {
            let sent = outbound.send(ChatEvent::Approval {
                id: request.id,
                tool: request.tool,
                action: request.action,
                preview: request.preview,
                kind: request.kind,
            });
            if sent.is_err() {
                break;
            }
        }
    });
    (Arc::new(ChannelApprover::new(requests, patience, limits)), relay)
}

#[cfg(test)]
mod settings_tests {
    use super::*;

    /// The page draws its selects from these lists, so a stance the engine
    /// grows appears without the page learning its name — and one it loses
    /// disappears rather than sitting in a menu as a choice that errors.
    #[test]
    fn the_settings_event_carries_the_engines_own_lists() {
        let mut config = rook_core::Config::default();
        config.models.insert("next-door".into(), rook_core::ModelSource::default());
        let settings = Settings {
            policy: rook_core::agent::policy_for(&config),
            effort: std::sync::RwLock::new(config.agent.effort()),
            model: std::sync::RwLock::new(None),
            config: config.clone(),
        };
        let ChatEvent::Settings { mode, effort, stances, efforts, model, models } = settings.describe()
        else {
            panic!("describe() is the settings event");
        };
        let expected: Vec<String> =
            rook_tools::policy::Stance::ALL.iter().map(|s| s.as_str().to_string()).collect();
        assert_eq!(stances, expected);
        assert!(stances.contains(&mode), "the current stance is one of the offered: {mode} in {stances:?}");
        assert_eq!(efforts, ["low", "medium", "high", "xhigh", "max"]);
        assert!(efforts.contains(&effort), "{effort} in {efforts:?}");
        // The endpoints are the same kind of list and are read the same way: a
        // window draws what the engine says it has rather than its own memory
        // of the file.
        assert_eq!(models, ["next-door"]);
        assert_eq!(model, config.agent.model, "nothing switched yet, so it is the configured one");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A live turn with nothing actually running in it, to ask the questions a
    /// window joining one asks.
    fn parked(said: tokio::sync::broadcast::Sender<u64>) -> Live {
        let (to_turn, _held) = mpsc::unbounded_channel::<ChatEvent>();
        let (approver, relay) =
            approver(to_turn.clone(), std::time::Duration::from_secs(1), Default::default());
        let (asker, ask_relay) = asker(to_turn, std::time::Duration::from_secs(1), Default::default());
        Live {
            started: std::time::Instant::now(),
            epoch: rook_store::format_session_id(rook_store::new_session_id()),
            task: tokio::spawn(std::future::pending()),
            activity: None,
            completed: Default::default(),
            work_slot: Default::default(),
            helpers: vec![relay.abort_handle(), ask_relay.abort_handle()],
            said,
            backlog: Default::default(),
            approver,
            asker,
            settings: Arc::new(Settings::for_test()),
        }
    }

    fn text(what: &str) -> ChatEvent {
        ChatEvent::Text { text: what.to_string() }
    }

    #[tokio::test(start_paused = true)]
    async fn stopping_a_turn_notifies_every_attached_view_and_retains_one_terminal_event() {
        let (said, _) = tokio::sync::broadcast::channel(8);
        let live = Arc::new(parked(said));
        let mut views = Vec::new();
        for epoch in [1, 2] {
            let (out, frames) = delivery::channel(8, 4096);
            views.push((carry_view(&live, epoch, out, None, true, false), frames));
        }
        live.stop();
        live.stop();
        for (view, mut frames) in views {
            tokio::time::timeout(std::time::Duration::from_secs(5), async {
                loop {
                    let frame = frames.recv().await.expect("attached view lost its ending");
                    let event: ChatEvent = serde_json::from_str(&frame.text).unwrap();
                    if matches!(event, ChatEvent::Cancelled) {
                        break;
                    }
                }
            })
            .await
            .expect("Stop must end every attached view, including the original caller");
            // The connection relay stays available for input-state updates;
            // receiving the terminal frame is what ends the client turn.
            view.carrying.abort();
            assert!(view.carrying.await.unwrap_err().is_cancelled());
        }
        assert!(!live.running());
        let (_, missed, _) = live.join();
        assert_eq!(missed.iter().filter(|event| matches!(event, ChatEvent::Cancelled)).count(), 1);
        assert!(matches!(missed.last(), Some(ChatEvent::Cancelled)));
    }

    #[tokio::test]
    async fn stopping_an_already_completed_turn_keeps_its_original_ending() {
        let (said, _) = tokio::sync::broadcast::channel(8);
        let live = parked(said);
        live.completed.store(true, Ordering::Release);
        fan_out(&live.backlog, &live.said, ChatEvent::Failed { message: "original ending".into() });
        live.stop();
        let (_, missed, _) = live.join();
        assert_eq!(missed.len(), 1);
        assert!(matches!(&missed[0], ChatEvent::Failed { message } if message == "original ending"));
    }

    /// A window that joins a turn already running has to be given what it
    /// missed, or it shows a turn that is halfway through something and looks
    /// as if it started there. And what it missed is bounded: a turn running
    /// for an hour with nobody watching would otherwise hold every token.
    #[tokio::test]
    async fn joining_a_running_turn_gives_what_was_missed_and_then_the_rest() {
        let (said, _) = tokio::sync::broadcast::channel::<u64>(16);
        let live = parked(said.clone());

        // Said before anybody was watching.
        for i in 0..3 {
            let event = text(&format!("before {i}"));
            let mut kept = live.backlog.lock().unwrap();
            kept.push(event);
        }

        let (mut coming, missed, _) = live.join();
        assert_eq!(missed.len(), 3, "everything said before the window arrived");
        assert!(matches!(&missed[0], ChatEvent::Text { text } if text == "before 0"), "oldest first");

        fan_out(&live.backlog, &said, text("after"));
        let sequence = coming.recv().await.expect("and then what happens next");
        let next = live.backlog.lock().unwrap().get(sequence).unwrap();
        assert!(matches!(&next, ChatEvent::Text { text } if text == "after"));

        assert!(live.running(), "a turn nobody is watching is still running");
        live.stop();
        // The task is aborted, which the runtime completes at the next yield.
        tokio::task::yield_now().await;
        assert!(!live.running(), "and `Cancel` is the thing that ends it");
    }

    #[tokio::test]
    async fn joining_replays_current_questions_even_if_their_old_events_are_gone() {
        use rook_tools::ask::{Asker, Question};
        let (said, _) = tokio::sync::broadcast::channel(16);
        let live = parked(said);
        let questions = [Question { question: "Which branch?".into(), choices: vec![], multi: false }];
        let mut asking = Box::pin(live.asker.ask(&questions));
        assert!(
            std::future::poll_fn(|cx| std::task::Poll::Ready(asking.as_mut().poll(cx).is_pending())).await
        );
        live.backlog.lock().unwrap().push(ChatEvent::Ask { id: "obsolete".into(), questions: vec![] });
        let (_, replay, _) = live.join();
        assert_eq!(replay.len(), 1, "an obsolete request must not be replayed");
        let ChatEvent::Ask { id, questions } = &replay[0] else { panic!("current question missing") };
        assert_eq!(questions[0].question, "Which branch?");
        assert_ne!(id, "obsolete");
        live.asker.answer(id, vec![vec!["main".into()]]);
        assert_eq!(asking.await[0].chosen, ["main"]);
        assert!(live.join().1.is_empty(), "answered questions are no longer controls");
        live.stop();
    }

    #[tokio::test]
    async fn text_choice_objects_reach_a_daemon_window_as_selectable_options() {
        use rook_tools::{Tool, ToolContext, ask::AskUser};
        let (said, _) = tokio::sync::broadcast::channel(16);
        let live = parked(said);
        let tool = AskUser(live.asker.clone());
        let context = ToolContext::new(std::env::temp_dir());
        let args = serde_json::json!({"questions": [{
            "question": "Which approach?",
            "choices": [{"id": "full", "text": "Full support"}, {"id": "json", "text": "JSON only"}]
        }]});
        let mut asking = Box::pin(tool.call(&context, &args));
        assert!(
            std::future::poll_fn(|cx| std::task::Poll::Ready(asking.as_mut().poll(cx).is_pending())).await
        );

        let (_, replay, _) = live.join();
        let ChatEvent::Ask { id, questions } = &replay[0] else { panic!("the question must reach the view") };
        assert_eq!(questions[0].choices, ["Full support", "JSON only"]);
        live.asker.answer(id, vec![vec!["Full support".into()]]);
        let result = asking.await.unwrap();
        assert!(result.content.contains("Full support"));
        assert!(live.join().1.is_empty(), "resolved questions must leave replay");
        live.stop();
    }

    #[tokio::test]
    async fn concurrent_publication_and_join_deliver_every_event_exactly_once() {
        for _ in 0..20 {
            let (said, _) = tokio::sync::broadcast::channel(1024);
            let live = Arc::new(parked(said));
            let publishing = live.clone();
            let publisher = std::thread::spawn(move || {
                for i in 0..400 {
                    fan_out(&publishing.backlog, &publishing.said, text(&i.to_string()));
                }
            });
            let (mut coming, mut replay, _) = live.join();
            publisher.join().unwrap();
            while let Ok(sequence) = coming.try_recv() {
                replay.push(live.backlog.lock().unwrap().get(sequence).unwrap());
            }
            let values: Vec<_> = replay
                .into_iter()
                .map(|event| {
                    let ChatEvent::Text { text } = event else { panic!("expected text") };
                    text.parse::<usize>().unwrap()
                })
                .collect();
            assert_eq!(values, (0..400).collect::<Vec<_>>(), "no duplicate or gap at the join boundary");
            live.stop();
        }
    }

    /// A sink that accepts a frame and then never finishes another, which is
    /// what a socket whose reader has stopped does once the buffer fills.
    struct Stalls {
        took: std::sync::Arc<std::sync::atomic::AtomicUsize>,
    }

    impl futures_util::Sink<Message> for Stalls {
        type Error = std::convert::Infallible;

        fn poll_ready(
            self: std::pin::Pin<&mut Self>,
            _cx: &mut std::task::Context<'_>,
        ) -> std::task::Poll<Result<(), Self::Error>> {
            match self.took.load(std::sync::atomic::Ordering::SeqCst) {
                0 => std::task::Poll::Ready(Ok(())),
                // Pending forever, and never waking: nothing is coming.
                _ => std::task::Poll::Pending,
            }
        }
        fn start_send(self: std::pin::Pin<&mut Self>, _item: Message) -> Result<(), Self::Error> {
            self.took.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            Ok(())
        }
        fn poll_flush(
            self: std::pin::Pin<&mut Self>,
            _cx: &mut std::task::Context<'_>,
        ) -> std::task::Poll<Result<(), Self::Error>> {
            std::task::Poll::Ready(Ok(()))
        }
        fn poll_close(
            self: std::pin::Pin<&mut Self>,
            _cx: &mut std::task::Context<'_>,
        ) -> std::task::Poll<Result<(), Self::Error>> {
            std::task::Poll::Ready(Ok(()))
        }
    }

    /// The writer waited forever on a socket nobody was reading, and the turn
    /// went on filling the queue in front of it: neither the connection nor the
    /// memory it was using ever ended.
    ///
    /// Time is paused, so this is the deadline being tested and not thirty
    /// seconds being spent.
    #[tokio::test(start_paused = true)]
    async fn a_socket_that_stops_taking_frames_is_let_go_of() {
        let took = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let (outbound, queued) = delivery::channel(8, 4096);
        for text in ["one", "two", "three"] {
            outbound.send(ChatEvent::Text { text: text.into() }).await.unwrap();
        }

        let writer = tokio::spawn(write_frames(Stalls { took: took.clone() }, queued));
        // Held open, as a stalled client holds it: the writer has to end on the
        // deadline rather than because the queue closed.
        let done = tokio::time::timeout(SEND_DEADLINE * 3, writer).await;

        assert!(done.is_ok(), "the writer let go of the socket");
        assert_eq!(took.load(std::sync::atomic::Ordering::SeqCst), 1, "after the one frame it took");
        drop(outbound);
    }

    #[tokio::test(start_paused = true)]
    async fn a_slow_but_live_socket_backpressures_its_relay_and_receives_the_ending() {
        use std::sync::atomic::{AtomicUsize, Ordering};

        let sent = Arc::new(AtomicUsize::new(0));
        let received = Arc::new(std::sync::Mutex::new(Vec::new()));
        let sink = futures_util::sink::unfold(received.clone(), |received, message| async move {
            // Every send beats SEND_DEADLINE, so that timeout cannot bound
            // the backlog of a producer that is faster than this consumer.
            tokio::time::sleep(SEND_DEADLINE / 3).await;
            received.lock().unwrap().push(message);
            Ok::<_, std::convert::Infallible>(received)
        });
        let (outbound, queued) = delivery::channel(3, 4096);
        let writer = tokio::spawn(write_frames(Box::pin(sink), queued));
        let produced = sent.clone();
        let producer = tokio::spawn(async move {
            for _ in 0..100 {
                outbound.send(text(&"x".repeat(1000))).await.unwrap();
                produced.fetch_add(1, Ordering::SeqCst);
            }
            outbound.send(ChatEvent::Cancelled).await.unwrap();
        });
        // Yield without advancing paused time: the writer owns one frame,
        // two can wait, and the relay cannot enqueue the other 97.
        while sent.load(Ordering::SeqCst) < 3 {
            tokio::task::yield_now().await;
        }
        tokio::task::yield_now().await;
        assert_eq!(sent.load(Ordering::SeqCst), 3, "the queue limit was actually reached");
        assert!(!producer.is_finished());
        producer.await.unwrap();
        writer.await.unwrap();
        let received = received.lock().unwrap();
        assert_eq!(received.len(), 101);
        assert!(matches!(received.last(), Some(Message::Text(text)) if text.contains("cancelled")));
    }

    #[tokio::test]
    async fn answering_a_question_clears_it_in_every_view_without_new_turn_output() {
        use rook_tools::ask::{Asker, Question};
        let (said, _) = tokio::sync::broadcast::channel(8);
        let live = Arc::new(parked(said));
        let questions = [Question { question: "Choose a branch".into(), choices: vec![], multi: false }];
        let mut asking = Box::pin(live.asker.ask(&questions));
        assert!(
            std::future::poll_fn(|cx| std::task::Poll::Ready(asking.as_mut().poll(cx).is_pending())).await
        );
        let id = live.asker.current()[0].id.clone();
        let (one, mut first) = delivery::channel(8, 4096);
        let (two, mut second) = delivery::channel(8, 4096);
        let first_watch = watch(&live, 7, one, None, true);
        let second_watch = watch(&live, 7, two, None, true);
        for frames in [&mut first, &mut second] {
            loop {
                let frame = tokio::time::timeout(std::time::Duration::from_secs(30), frames.recv())
                    .await
                    .unwrap()
                    .unwrap();
                let event: ChatEvent = serde_json::from_str(&frame.text).unwrap();
                if matches!(event, ChatEvent::Ask { id: seen, .. } if seen == id) {
                    break;
                }
            }
        }
        live.asker.answer(&id, vec![vec!["main".into()]]);
        assert_eq!(asking.await[0].chosen, ["main"]);
        assert!(
            live.backlog.lock().unwrap().snapshot().0.is_empty(),
            "no progress event triggers this update"
        );
        for frames in [&mut first, &mut second] {
            loop {
                let frame = tokio::time::timeout(std::time::Duration::from_secs(30), frames.recv())
                    .await
                    .unwrap()
                    .unwrap();
                let event: ChatEvent = serde_json::from_str(&frame.text).unwrap();
                if let ChatEvent::Inputs { approvals, questions } = event {
                    assert!(approvals.is_empty() && questions.is_empty());
                    break;
                }
            }
        }
        first_watch.carrying.abort();
        second_watch.carrying.abort();
        live.stop();
    }

    #[tokio::test]
    async fn shortened_live_endings_report_partial_history_without_breaking_legacy_clients() {
        let old: Where = serde_json::from_str("{}").unwrap();
        assert!(!old.live_snapshots, "old clients do not opt into new event variants");
        for snapshots in [false, true] {
            let (said, _) = tokio::sync::broadcast::channel(8);
            let mut live = parked(said);
            live.backlog = Arc::new(std::sync::Mutex::new(replay::Replay::new(8, 8192, 4096)));
            let live = Arc::new(live);
            let (out, mut frames) = delivery::channel(8, 4096);
            let watching = watch(&live, 7, out, None, snapshots);
            // Wait for initial replay before publishing: the test is about
            // an attached live subscriber, not only a later reconnect.
            loop {
                let frame = tokio::time::timeout(std::time::Duration::from_secs(30), frames.recv())
                    .await
                    .unwrap()
                    .unwrap();
                if matches!(
                    serde_json::from_str::<ChatEvent>(&frame.text).unwrap(),
                    ChatEvent::Settings { .. }
                ) {
                    break;
                }
            }
            fan_out(&live.backlog, &live.said, ChatEvent::Failed { message: "x".repeat(5000) });
            let mut marked = false;
            loop {
                let frame = tokio::time::timeout(std::time::Duration::from_secs(30), frames.recv())
                    .await
                    .unwrap()
                    .unwrap();
                let event: ChatEvent = serde_json::from_str(&frame.text).unwrap();
                assert!(snapshots || !matches!(event, ChatEvent::Snapshot { .. } | ChatEvent::Inputs { .. }));
                match event {
                    ChatEvent::Snapshot { truncated: true, .. } => marked = true,
                    ChatEvent::Text { text } if text.contains("live view refreshed") => marked = true,
                    ChatEvent::Failed { message } => {
                        assert!(marked, "shortened results must be marked before the client exits");
                        assert!(message.contains("error shortened"));
                        break;
                    }
                    _ => {}
                }
            }
            watching.carrying.abort();
            live.stop();
        }
    }

    #[tokio::test]
    async fn a_lagging_view_converges_to_a_snapshot_and_the_terminal_outcome() {
        let (said, _) = tokio::sync::broadcast::channel(2);
        let mut live = parked(said);
        live.backlog = Arc::new(std::sync::Mutex::new(replay::Replay::new(3, 4096, 4096)));
        let live = Arc::new(live);
        let (out, mut frames) = delivery::channel(1, 4096);
        let watching = carry_view(&live, 7, out, None, true, false);
        let first = frames.recv().await.unwrap();
        let event: ChatEvent = serde_json::from_str(&first.text).unwrap();
        assert!(matches!(event, ChatEvent::Settings { .. }), "a fresh turn does not erase the conversation");
        // The sole queue slot remains in flight while more events are
        // produced than either the replay or notification ring can retain.
        for n in 0..20 {
            fan_out(&live.backlog, &live.said, text(&format!("part {n}")));
        }
        fan_out(&live.backlog, &live.said, ChatEvent::Cancelled);
        let (kept, truncated) = live.backlog.lock().unwrap().snapshot();
        assert!(truncated);
        assert_eq!(kept.len(), 3, "the retained event limit was actually reached");
        drop(first);
        let mut recovered = false;
        let mut finished = false;
        for _ in 0..10 {
            let frame = tokio::time::timeout(std::time::Duration::from_secs(30), frames.recv())
                .await
                .unwrap()
                .unwrap();
            let event: ChatEvent = serde_json::from_str(&frame.text).unwrap();
            if matches!(event, ChatEvent::Snapshot { truncated: true, .. }) {
                recovered = true;
            }
            if matches!(event, ChatEvent::Cancelled) {
                finished = true;
                break;
            }
        }
        assert!(recovered, "a skipped delta must trigger snapshot replacement");
        assert!(finished, "the recovered view must receive the terminal result");
        assert!(live.running(), "resynchronizing a view must not cancel daemon-owned work");
        watching.carrying.abort();
        live.stop();
    }

    /// A turn's last word reaches the window that was watching it all along.
    ///
    /// The turn puts its ending in the queue as it returns, and nothing else
    /// ever will. This turn has no `.await` in it, so it finishes on its first
    /// poll — which means a fan-out living in its own task has not been polled
    /// once by the time the turn is over, and aborting it there loses
    /// everything the turn said. That shipped. The window it left behind drew
    /// `working…` over a turn that had been finished for minutes, while the
    /// daemon beside it answered `turns_running: 0`.
    #[tokio::test]
    async fn a_turns_last_word_reaches_the_window_that_was_watching_all_along() {
        let (from_turn, events) = mpsc::unbounded_channel::<ChatEvent>();
        let (said, mut watching) = tokio::sync::broadcast::channel::<u64>(8);
        let backlog: Arc<std::sync::Mutex<replay::Replay>> = Default::default();

        let turn = {
            let out = from_turn.clone();
            async move {
                let _ = out.send(ChatEvent::Text { text: "the work".into() });
                let _ = out.send(ChatEvent::Cancelled);
            }
        };
        drop(from_turn);

        everything_it_says(turn, events, said, backlog.clone(), vec![], None, Default::default()).await;

        let watched: Vec<ChatEvent> = std::iter::from_fn(|| watching.try_recv().ok())
            .map(|sequence| backlog.lock().unwrap().get(sequence).unwrap())
            .collect();
        assert_eq!(watched.len(), 2, "the window watching saw {watched:?}");
        assert!(matches!(watched.last(), Some(ChatEvent::Cancelled)), "it ended on {watched:?}");

        let kept: Vec<ChatEvent> = backlog.lock().unwrap().snapshot().0;
        assert!(
            matches!(kept.last(), Some(ChatEvent::Cancelled)),
            "a window attaching afterwards reads {kept:?} and would wait for an ending that had passed"
        );
    }

    #[tokio::test]
    async fn publishing_an_ending_finishes_the_owner_before_cleanup_returns() {
        let (said, mut watching) = tokio::sync::broadcast::channel(8);
        let mut live = parked(said.clone());
        live.task.abort();
        let (outbound, events) = mpsc::unbounded_channel();
        let (release, cleanup) = tokio::sync::oneshot::channel();
        live.task = tokio::spawn(everything_it_says(
            async move {
                outbound.send(ChatEvent::Cancelled).unwrap();
                cleanup.await.unwrap();
            },
            events,
            said,
            live.backlog.clone(),
            Vec::new(),
            None,
            live.completed.clone(),
        ));
        tokio::time::timeout(std::time::Duration::from_secs(10), watching.recv()).await.unwrap().unwrap();
        assert!(!live.task.is_finished(), "cleanup is still blocked until explicitly released");
        assert!(!live.running(), "a retry after the ending must not attach to a finished turn");
        release.send(()).unwrap();
        live.shutdown().await;
    }

    /// A turn that ends badly says why in the session, not only to the window.
    ///
    /// The reason used to be one message to whoever was watching, and a message
    /// can be lost — one was. What it left behind was a session of two hundred
    /// and eighteen events that simply stopped: no ending, no error, and
    /// nothing in `session show` to say the model host had gone quiet. A
    /// failure nobody can read is the same as no failure at all.
    #[tokio::test]
    async fn a_turn_that_ends_badly_says_why_in_the_session_and_not_only_to_the_window() {
        let home = tempfile::tempdir().unwrap();
        let workspace = tempfile::tempdir().unwrap();
        let store = rook_store::Store::open(home.path().join("store")).unwrap();
        let mut config = rook_core::Config::default();
        // No provider answers to this, so the turn cannot start and says so
        // without a network in the test.
        config.agent.model = "no-such-provider/no-such-model".into();
        let rook = rook_core::Rook::from_parts(
            store,
            config,
            rook_skills::Environment::bare("linux", "x86_64", "0.1.0"),
            rook_skills::SkillIndex::discover(&[]).0,
            workspace.path().to_path_buf(),
        );
        let session = rook.start_session("a turn that cannot start").unwrap();

        let (outbound, mut heard) = mpsc::unbounded_channel::<ChatEvent>();
        let (approver, _relay) =
            approver(outbound.clone(), std::time::Duration::from_secs(1), Default::default());
        let (asker, _ask_relay) =
            asker(outbound.clone(), std::time::Duration::from_secs(1), Default::default());
        let engine = Arc::new(tokio::sync::RwLock::new(rook));
        turn(
            engine.clone(),
            Connection {
                options: Default::default(),
                work_slot: Default::default(),
                activity: None,
                approver,
                asker,
                settings: Arc::new(Settings::for_test()),
            },
            Default::default(),
            outbound,
            session,
            StartTurn::Prompt("find the leak".into(), None),
        )
        .await;

        let said: Vec<ChatEvent> = std::iter::from_fn(|| heard.try_recv().ok()).collect();
        let told = said.iter().find_map(|e| match e {
            ChatEvent::Failed { message } => Some(message.clone()),
            _ => None,
        });
        let told = told.unwrap_or_else(|| panic!("the window was told nothing: {said:?}"));

        let events = engine.read().await.store.events(session, 0, 100).unwrap();
        let written = events.iter().find(|e| e.record.label == "failed");
        let written = written.unwrap_or_else(|| {
            let kinds: Vec<_> = events.iter().map(|e| (e.seq, e.record.label.clone())).collect();
            panic!("the session stops without saying why: {kinds:?}")
        });
        assert_eq!(
            engine.read().await.store.get(&written.record.body).unwrap(),
            told.as_bytes(),
            "what the window was told and what the session records are the same reason"
        );
    }

    #[test]
    fn accepted_request_effort_is_separate_from_the_configured_setting() {
        let report = rook_llm::EffortReport {
            provider: "fallback-model".into(),
            requested: rook_llm::Effort::Max,
            applied: rook_llm::EffortUse::Parameter { name: "reasoning_effort", value: "high".into() },
        };
        let delta = rook_llm::Delta::Effort(report);
        let event = as_event(Progress::Delta(&delta), std::path::Path::new("."));
        let value = serde_json::to_value(event.unwrap()).unwrap();
        assert_eq!(value["type"], "model_request");
        assert_eq!(value["model"], "fallback-model");
        assert_eq!(value["requested_effort"], "max");
        assert_eq!(value["effort"], "sent reasoning_effort=high");
        assert!(serde_json::from_value::<ChatEvent>(value).is_ok());
    }

    #[test]
    fn acceptance_metadata_survives_the_wire_without_turning_text_into_authority() {
        let receipt = rook_proto::queue::Notice {
            session: "session".into(),
            reference: "goal.generation.message".into(),
            revision: 7,
            status: rook_proto::queue::Status::Accepted,
        };
        let event = as_event(
            Progress::Heard { text: "edited text", receipt: Some(&receipt) },
            std::path::Path::new("."),
        );
        let json = serde_json::to_value(event.unwrap()).unwrap();
        assert_eq!(json["type"], "agent", "legacy clients still understand the event kind");
        let ChatEvent::Agent { text, receipt: Some(actual), .. } = serde_json::from_value(json).unwrap()
        else {
            panic!("missing identity")
        };
        assert_eq!(actual, receipt);
        assert!(text.contains("edited text"));
        let legacy: ChatEvent =
            serde_json::from_value(serde_json::json!({"type":"agent","text":"[work instruction message]"}))
                .unwrap();
        assert!(matches!(legacy, ChatEvent::Agent { receipt: None, .. }));
    }

    /// A sub-agent working is told apart from the model thinking.
    ///
    /// A turn run in the window itself said `Agent` and a turn run through the
    /// daemon said `Reasoning`, so the same work was styled as the model's own
    /// thoughts for anybody watching over a socket — which is everybody now
    /// that a turn belongs to the daemon. One engine, and the front ends were
    /// being told two different stories about it.
    #[tokio::test]
    async fn a_sub_agent_working_is_not_reported_as_the_model_thinking() {
        let here = std::path::Path::new("/tmp");
        let working = as_event(rook_core::agent::Progress::Delegating { at: 0, doing: "run pwd" }, here);
        let Some(ChatEvent::Agent { text, .. }) = working else {
            panic!("a sub-agent's step came back as {working:?}");
        };
        assert!(text.contains("run pwd"), "and it says what the sub-agent is doing: {text:?}");
        assert!(text.contains('1'), "counted from one, for a person: {text:?}");

        let counted =
            as_event(rook_core::agent::Progress::Delegated { task: "audit", done: 2, total: 3 }, here);
        assert!(
            matches!(counted, Some(ChatEvent::Agent { receipt: None, .. })),
            "and so is the count of them: {counted:?}"
        );

        // The model's own thinking stays what it is.
        let thought = rook_llm::Delta::Reasoning("let me see".into());
        let thinking = as_event(rook_core::agent::Progress::Delta(&thought), here);
        assert!(matches!(thinking, Some(ChatEvent::Reasoning { .. })), "{thinking:?}");
    }
}
