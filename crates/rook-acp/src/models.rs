//! Project clients see configured aliases only, never provider configuration.
use crate::protocol::Error;
use rook_core::{Rook, model_selection::Request};
use serde_json::{Value, json};

pub(super) fn describe(rook: &Rook, session: Option<u128>, catalog: bool) -> Result<Value, Error> {
    let choice = session
        .map(|id| rook.model_selection(id))
        .transpose()
        .map_err(|_| Error::internal("cannot read session model"))?;
    let default = &rook.config.agent.model;
    let selected = choice.as_ref().and_then(|v| v.selected.as_ref()).unwrap_or(default);
    let mut result = json!({"kind":"models","selected":selected,"default":default,
        "revision":choice.as_ref().map_or(0, |v| v.revision)});
    if catalog {
        let mut names: Vec<_> = rook
            .config
            .models
            .keys()
            .chain(std::iter::once(default))
            .filter(|s| {
                !s.is_empty() && s.trim() == **s && s.len() <= 256 && !s.chars().any(char::is_control)
            })
            .collect();
        names.sort_unstable();
        names.dedup();
        result["names"] = json!(names);
    }
    Ok(result)
}

pub(super) fn select(rook: &Rook, session: u128, params: &Value) -> Result<Value, Error> {
    let model = params["model"].as_str().ok_or_else(|| Error::invalid_params("missing model"))?;
    if model != rook.config.agent.model && !rook.config.models.contains_key(model) {
        return Err(Error::invalid_params("unknown model, refresh /model"));
    }
    let expected_revision =
        params["revision"].as_u64().ok_or_else(|| Error::invalid_params("missing model revision"))?;
    let request = Request {
        id: rook_store::format_session_id(rook_store::new_session_id()),
        expected_revision,
        model: model.to_owned(),
        effort: None,
    };
    rook.select_model(session, &request)
        .map_err(|_| Error::invalid_params("model unavailable or selection changed, refresh /model"))?;
    describe(rook, Some(session), false)
}
