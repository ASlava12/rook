//! Read a single saved tool result without replaying or reserving a turn.
use crate::{Peer, history, preview, project, protocol::Error, setup};
use rook_core::Rook;
use serde_json::{Value, json};
use std::sync::Arc;

const MAX: usize = 16 * 1024 * 1024;

fn invalid() -> Error {
    Error::invalid_params("Tool result unavailable in this project session")
}

fn read(rook: &Rook, p: &Value) -> Result<String, Error> {
    let root = project::session(rook, p)?;
    let owner =
        rook_store::parse_session_id(p["owner"].as_str().filter(|s| s.len() <= 64).ok_or_else(invalid)?)
            .ok_or_else(invalid)?;
    let seq = p["seq"].as_u64().ok_or_else(invalid)?;
    // Only the root's delegated descendants qualify. A fork or a sibling
    // session cannot be used to cross the current project's boundary.
    let mut current = owner;
    let workspace = rook.workspace.canonicalize().map_err(|_| invalid())?;
    for _ in 0..64 {
        if current == root {
            break;
        }
        let meta =
            rook.store.get_session_limited(current, 65536).map_err(|_| invalid())?.ok_or_else(invalid)?;
        if !meta.tags.iter().any(|tag| tag == "subtask")
            || std::path::Path::new(&meta.workspace).canonicalize().map_err(|_| invalid())? != workspace
        {
            return Err(invalid());
        }
        current = meta.parent.ok_or_else(invalid)?;
    }
    if current != root {
        return Err(invalid());
    }
    let events = rook.store.events_bounded(owner, seq, 1, 65536).map_err(|_| invalid())?;
    let event = events.first().ok_or_else(invalid)?;
    if event.seq != seq
        || event.record.kind != rook_store::EventKind::ToolResult
        || p["object"] != event.record.body.to_hex()
    {
        return Err(invalid());
    }
    // Resolve the change note only from the verified result. A caller cannot
    // request a note by event number, file path or object id.
    let companion;
    let event = match p.get("part") {
        None => event,
        Some(part) if part == "changes" => {
            companion = rook.tool_annotations(event).map_err(|_| invalid())?.0.ok_or_else(invalid)?;
            &companion
        }
        _ => return Err(invalid()),
    };
    let bytes = history::admitted_body(rook, event, rook.config.server.acp_history_body_bytes.min(MAX))?;
    let text = String::from_utf8(bytes).map_err(|_| Error::invalid_params("Tool result is not UTF-8"))?;
    let safe = preview::mask_result(text, &setup::secrets(rook));
    if safe.len() > MAX {
        return Err(Error::invalid_params("Tool result exceeds 16 MiB"));
    }
    Ok(safe)
}

pub(super) async fn stream(rook: Arc<Rook>, peer: &Peer, params: Value) -> Result<Value, Error> {
    let changes = params["part"] == "changes";
    let result = tokio::task::spawn_blocking(move || read(&rook, &params)).await.map_err(|_| invalid())??;
    let budget = (peer.outbound.byte_limit().saturating_sub(256) / 6).min(32768);
    if budget < 4 {
        return Err(Error::internal("Tool output frame budget too small"));
    }
    let mut offset = 0;
    while offset < result.len() {
        let text = preview::prefix(&result[offset..], budget);
        peer.notify_wait("_rook/tool_output", &json!({"offset":offset,"text":text})).await?;
        offset += text.len();
    }
    let mut receipt = json!({"kind":"tool_output","bytes":offset});
    if changes {
        receipt["part"] = "changes".into();
    }
    Ok(receipt)
}
