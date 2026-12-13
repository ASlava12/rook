//! Optional editor operations scoped to the workspace selected at launch.
use crate::{preview::Preview, protocol::Error, sessions, setup};
use rook_core::{Rook, Scope, agent::AgentLoop, memory::Learned};
use serde_json::{Value, json};
use std::{path::Path, sync::Arc};

fn internal(e: impl std::fmt::Display) -> Error {
    Error::internal(e.to_string())
}
pub(super) fn session(rook: &Rook, p: &Value) -> Result<u128, Error> {
    let id = sessions::existing(rook, p)?;
    let meta = rook
        .store
        .get_session_limited(id, 65536)
        .map_err(internal)?
        .ok_or_else(|| Error::invalid_params("missing session"))?;
    if meta.tags.iter().any(|t| t == "subtask")
        || Path::new(&meta.workspace).canonicalize().map_err(internal)?
            != rook.workspace.canonicalize().map_err(internal)?
    {
        return Err(Error::invalid_params("session outside this project"));
    }
    Ok(id)
}

pub(super) async fn aside(rook: &Rook, p: &Value) -> Result<Value, Error> {
    let id = session(rook, p)?;
    let request = rook_proto::aside::Request {
        question: p["question"].as_str().unwrap_or_default().into(),
        model: None,
    };
    request.validate().map_err(Error::invalid_params)?;
    let reply = rook_core::asides::reply(rook, id, request).await;
    Ok(json!({"kind":"aside","sessionId":rook_store::format_session_id(id),"reply":reply}))
}

fn context(rook: &Rook, id: u128) -> Result<Value, Error> {
    let c = rook.context_usage(id, None).map_err(internal)?;
    Ok(
        json!({"kind":"context","live":c.live_tokens,"logged":c.logged_tokens,"usable":c.usable,"threshold":c.compact_at,"count":c.compactions}),
    )
}
pub(super) async fn compact(rook: &Rook, id: u128, display: Arc<Preview>) -> Result<Value, Error> {
    let before = context(rook, id)?;
    let provider = rook.provider_for_turn(id, None).map_err(internal)?;
    let mut agent = AgentLoop::new(rook, provider.into(), id);
    for secret in setup::secrets(rook) {
        agent.hide_connection_secret(&secret);
    }
    agent.observer = Some(display);
    agent.compact_now().await;
    let mut after = context(rook, id)?;
    after["compacted"] = json!(after["count"] != before["count"]);
    Ok(after)
}

pub(super) fn report(rook: &Rook, p: &Value) -> Result<Value, Error> {
    let scope = Scope::Project(rook.workspace.display().to_string());
    let text = p["text"].as_str().unwrap_or("").trim();
    if text.len() > 4096 {
        return Err(Error::invalid_params("4096 bytes maximum"));
    }
    let mut query = "";
    match p["action"].as_str() {
        Some("paths") if !rook.config.execution_environment.native_workspace => {
            let (paths, complete) = rook_core::mention::project_paths(&rook.workspace);
            return Ok(json!({"kind":"paths","paths":paths,"complete":complete}));
        }
        Some("teams") => {
            let id = session(rook, p)?;
            let boards = rook.team_boards(id).map_err(internal)?;
            return Ok(json!({"kind":"teams","sessionId":rook_store::format_session_id(id),"boards":boards}));
        }
        Some("cost") => {
            let id = session(rook, p)?;
            let costs = rook.session_costs(id).map_err(internal)?;
            return Ok(json!({"kind":"cost","sessionId":rook_store::format_session_id(id),"costs":costs}));
        }
        Some("models") => {
            let id = if p["sessionId"].is_null() { None } else { Some(session(rook, p)?) };
            return crate::models::describe(rook, id, true);
        }
        Some("history") => {
            let id = session(rook, p)?;
            let request: rook_core::transcript::PageRequest = serde_json::from_value(p["page"].clone())
                .map_err(|_| Error::invalid_params("invalid history cursor"))?;
            let mut page = rook.transcript_page(id, &request).map_err(internal)?;
            // Preserve event positions for paging even on bookkeeping-only pages.
            for entry in &mut page.items {
                if entry.internal || entry.kind == "reasoning" {
                    entry.body.clear();
                    entry.doing.clear();
                }
            }
            return serde_json::to_value(page).map_err(internal);
        }
        Some("context") => return context(rook, session(rook, p)?),
        Some("memory") => query = text,
        Some("remember") if !text.is_empty() => {
            if matches!(rook.remember_project_fact(text).map_err(internal)?, Learned::ScopedElsewhere(_)) {
                return Err(Error::invalid_params("note already exists in another scope"));
            }
        }
        Some("forget") if !text.is_empty() => {
            if rook.forget_project_fact(text).map_err(internal)?.is_none() {
                return Err(Error::invalid_params("unknown project note"));
            }
        }
        _ => return Err(Error::invalid_params("invalid project action or missing text")),
    }
    let q = query.to_lowercase();
    let book = rook.memory().map_err(internal)?;
    let mut notes =
        book.facts.iter().rev().filter(|f| f.scope == scope && f.text.to_lowercase().contains(&q));
    let rows: Vec<_> = notes
        .by_ref()
        .take(50)
        .map(|f| json!({"id":f.id,"text":f.text.chars().take(4096).collect::<String>()}))
        .collect();
    Ok(
        json!({"kind":"memory","notes":rows,"more":notes.next().is_some(),"enabled":rook.config.memory.enabled}),
    )
}

mod rewind;
fn prompt(rook: &Rook, id: u128, params: &Value) -> Result<u64, Error> {
    let seq = params["seq"].as_u64().ok_or_else(|| Error::invalid_params("missing event"))?;
    let page = rook
        .transcript_page(
            id,
            &rook_core::transcript::PageRequest { from: Some(seq), before: None, limit: Some(1) },
        )
        .map_err(internal)?;
    if !page
        .items
        .first()
        .is_some_and(|e| e.seq == seq && e.kind == "user" && !e.internal && e.label != "rook:attachments:v1")
    {
        return Err(Error::invalid_params("select a user prompt"));
    }
    Ok(seq)
}

pub(super) fn review(rook: &Rook, id: u128, params: &Value) -> Result<Value, Error> {
    let choice = match params["action"].as_str() {
        Some("branch_before") => {
            let seq = prompt(rook, id, params)?;
            let branch = rook.fork_session(id, seq).map_err(internal)?;
            return Ok(json!({"parent":rook_store::format_session_id(id),
                "session":rook_store::format_session_id(branch.id)}));
        }
        Some("diff") => None,
        Some(action @ ("accept" | "reject")) => {
            let token = params["token"]
                .as_str()
                .filter(|s| s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit()))
                .ok_or_else(|| Error::invalid_params("invalid review token"))?;
            let hunk = params
                .get("hunk")
                .map(|v| {
                    v.as_u64()
                        .and_then(|n| usize::try_from(n).ok())
                        .ok_or_else(|| Error::invalid_params("invalid hunk"))
                })
                .transpose()?;
            Some((token, action == "accept", hunk))
        }
        _ => return Err(Error::invalid_params("invalid review action")),
    };
    let mut report = rook.file_review(id, choice).map_err(internal)?;
    report["decision"] = if params.get("hunk").is_some() { json!("hunk") } else { params["action"].clone() };
    Ok(report)
}

/// Bound to the SSH project selected at launch, including before session/new.
pub(super) async fn remote_git(rook: &Rook, p: &Value) -> Result<Value, Error> {
    if !rook.config.execution_environment.native_workspace {
        return Err(Error::invalid_params("SSH project required"));
    }
    let file = match (p.get("path"), p.get("code")) {
        (None, None) => None,
        (Some(Value::String(path)), Some(Value::String(code))) => Some((path.as_str(), code.as_str())),
        _ => return Err(Error::invalid_params("invalid Git selection")),
    };
    rook.remote_git_review(file).await.map_err(internal)
}

/// Uses the same session-owned SSH receipts and recovery journal as the CLI.
/// A client selects an operation ID only. Paths and contents come from the ledger.
pub(super) async fn remote_review(rook: &Rook, owner: u128, p: &Value) -> Result<Value, Error> {
    use rook_core::environments::Request;
    if !rook.config.execution_environment.native_workspace {
        return Err(Error::invalid_params("SSH project required"));
    }
    if matches!(p["action"].as_str(), Some("native_rewind_preview" | "native_rewind")) {
        return rewind::run(rook, owner, p).await;
    }
    let id = match p.get("receipt") {
        None => None,
        Some(v) => Some(
            v.as_str()
                .filter(|s| s.len() == 26 && s.bytes().all(|b| b.is_ascii_alphanumeric()))
                .ok_or_else(|| Error::invalid_params("invalid receipt"))?
                .to_owned(),
        ),
    };
    let undo = p["action"] == "native_undo";
    let stop = p["action"] == "native_stop";
    let mut details = Value::Null;
    let mut journal = Value::Null;
    if let Some(id) = id {
        let checked = rook
            .environment_request(
                owner,
                if stop {
                    Request::NativeStop { id: id.clone() }
                } else if undo {
                    Request::NativeInspect { id: Some(id.clone()) }
                } else {
                    Request::NativePreview { id: id.clone() }
                },
            )
            .await
            .map_err(internal)?;
        let obs = &checked["observation"];
        if undo {
            if obs["matches_after"] != true || obs["status"] != "applied" {
                return Err(Error::invalid_params("SSH checkpoint changed. Refresh /diff."));
            }
            let restored =
                rook.environment_request(owner, Request::NativeUndo { id }).await.map_err(internal)?;
            journal = restored["session"].clone();
        } else {
            details = serde_json::json!({"call":obs["call"],"execution":obs["execution"],"preview":obs["preview"],"matches":obs["matches_after"],"status":obs["status"]});
        }
    } else if undo || stop {
        return Err(Error::invalid_params("missing receipt"));
    }
    let list =
        rook.environment_request(owner, Request::NativeInspect { id: None }).await.map_err(internal)?;
    let recovery = rewind::status(rook, owner, &list)?;
    Ok(
        json!({"kind":"remote_review","rewind":recovery,"receipts":list["receipts"],"details":details,"journal":journal}),
    )
}
