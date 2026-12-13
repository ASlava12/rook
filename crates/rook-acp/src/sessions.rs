//! Stable id cursors keep discovery bounded even when most sessions belong to
//! another workspace. Empty filtered pages may still carry a continuation.

use rook_core::Rook;
use serde::Deserialize;

use crate::protocol::Error;

const PAGE_SESSIONS: usize = 64;
const SCAN_SESSIONS: usize = 512;
const META_BYTES: usize = 64 * 1024;

#[derive(Default, Deserialize)]
struct List {
    cwd: Option<String>,
    cursor: Option<String>,
}

pub(crate) fn list(rook: &Rook, params: serde_json::Value) -> Result<serde_json::Value, Error> {
    if !params.is_null() && !params.is_object() {
        return Err(Error::invalid_params("session/list parameters must be an object or null"));
    }
    // ACP clients without this extension retain the standard forward cursor.
    let browse = params["_meta"]["rook"]["browse"].as_bool().unwrap_or(false);
    let query = if browse {
        let q = params["_meta"]["rook"]["query"].as_str().unwrap_or("");
        if q.len() > 1024 {
            return Err(Error::invalid_params("session query exceeds 1024 bytes"));
        }
        q.trim().to_lowercase()
    } else {
        String::new()
    };
    let request: List = if params.is_null() {
        List::default()
    } else {
        serde_json::from_value(params).map_err(|error| Error::invalid_params(error.to_string()))?
    };
    if let Some(cwd) = &request.cwd
        && (cwd.len() > 4096 || !std::path::Path::new(cwd).is_absolute())
    {
        return Err(Error::invalid_params("cwd must be an absolute path of at most 4096 bytes"));
    }
    // Session setup canonicalizes cwd. Match Windows verbatim paths and Unix
    // aliases the same way, while retaining discovery of a removed directory.
    let cwd = request.cwd.as_ref().map(|cwd| {
        let path = std::path::PathBuf::from(cwd);
        path.canonicalize().unwrap_or(path)
    });
    let after = request
        .cursor
        .as_deref()
        .map(|cursor| {
            rook_store::parse_session_id(cursor)
                .ok_or_else(|| Error::invalid_params("invalid session-list cursor"))
        })
        .transpose()?;
    let ids = if browse {
        rook.store.session_ids_before(after, SCAN_SESSIONS + 1)
    } else {
        rook.store.session_ids_after(after, SCAN_SESSIONS + 1)
    }
    .map_err(|error| Error::internal(error.to_string()))?;
    let mut sessions = Vec::new();
    let mut last = after;
    let mut scanned = 0;
    for &id in ids.iter().take(SCAN_SESSIONS) {
        last = Some(id);
        scanned += 1;
        let meta = rook
            .store
            .get_session_limited(id, META_BYTES)
            .map_err(|error| Error::internal(error.to_string()))?;
        let Some(meta) = meta else { continue };
        if meta.workspace.len() > 4096 {
            return Err(Error::internal("stored session workspace exceeds 4096 bytes"));
        }
        if let Some(cwd) = &cwd {
            let stored = std::path::Path::new(&meta.workspace);
            if cwd != stored && !stored.canonicalize().is_ok_and(|stored| &stored == cwd) {
                continue;
            }
        }
        let key = rook_store::format_session_id(meta.id);
        if browse
            && (meta.tags.iter().any(|tag| tag == "subtask")
                || (!query.is_empty()
                    && !key.to_lowercase().contains(&query)
                    && !meta.title.to_lowercase().contains(&query)))
        {
            continue;
        }
        let mut row = serde_json::json!({
            "sessionId": key,
            "title": rook_tools::elide_middle(&meta.title, 1024),
            "cwd": meta.workspace,
        });
        if browse {
            row["_meta"] = serde_json::json!({"rook":{"updated":meta.updated_at,"events":meta.event_count,"model":rook_tools::elide_middle(&meta.model,128)}});
        }
        sessions.push(row);
        if sessions.len() == PAGE_SESSIONS {
            break;
        }
    }
    let mut result = serde_json::json!({ "sessions": sessions });
    if browse {
        result["_meta"] = serde_json::json!({"rook":{"browse":true}});
    }
    if ids.len() > scanned
        && let Some(last) = last
    {
        result["nextCursor"] = rook_store::format_session_id(last).into();
    }
    Ok(result)
}

/// Close validates identity before it cancels any connection-owned turn.
pub(crate) fn existing(rook: &Rook, params: &serde_json::Value) -> Result<u128, Error> {
    let session = params["sessionId"]
        .as_str()
        .filter(|id| id.len() <= 64)
        .ok_or_else(|| Error::invalid_params("sessionId must be a string of at most 64 bytes"))?;
    let id =
        rook_store::parse_session_id(session).ok_or_else(|| Error::invalid_params("not a session id"))?;
    match rook.store.get_session_limited(id, META_BYTES) {
        Ok(Some(_)) => Ok(id),
        Ok(None) => Err(Error::invalid_params("no such session")),
        Err(error) => Err(Error::internal(error.to_string())),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rook_store::{SessionMeta, format_session_id};
    use serde_json::json;
    #[test]
    fn discovery_crosses_empty_pages_and_excludes_delegates() {
        let store = tempfile::tempdir().unwrap();
        let workspace = tempfile::tempdir().unwrap();
        let rook = Rook::from_parts(
            rook_store::Store::open(store.path()).unwrap(),
            Default::default(),
            rook_skills::Environment::bare("linux", "x86_64", "0.1.0"),
            Default::default(),
            workspace.path().to_owned(),
        );
        let cwd = workspace.path().display().to_string();
        for n in 1..=515 {
            let path = if n == 2 { "/not-in-workspace" } else { &cwd };
            let title = if n <= 3 { "Поиск" } else { "other" };
            let mut meta = SessionMeta::new(n, title, path, 1);
            if n == 3 {
                meta.tags.push("subtask".into());
            }
            rook.store.create_session(&meta).unwrap();
        }
        let browse = |q: &str, cursor: serde_json::Value| {
            list(&rook, json!({"cwd":cwd,"cursor":cursor,"_meta":{"rook":{"browse":true,"query":q}}}))
                .unwrap()
        };
        let page = browse("ПОИСК", json!(null));
        assert_eq!(page["sessions"], json!([]));
        assert_eq!(page["nextCursor"], format_session_id(4));
        let next = browse("ПОИСК", page["nextCursor"].clone());
        assert_eq!(next["sessions"].as_array().unwrap().len(), 1);
        assert_eq!(next["sessions"][0]["sessionId"], format_session_id(1));
        assert!(next.get("nextCursor").is_none());
        let first = browse("", json!(null));
        assert_eq!(first["sessions"][0]["sessionId"], format_session_id(515));
        assert_eq!(
            browse("", first["nextCursor"].clone())["sessions"][0]["sessionId"],
            format_session_id(451)
        );
        assert_eq!(
            browse(&format_session_id(407), json!(null))["sessions"][0]["sessionId"],
            format_session_id(407)
        );
        assert!(rook.store.session_ids_before(Some(0), 1).unwrap().is_empty());
    }
}
