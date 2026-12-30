//! Durable session selection: a queued choice and its retry receipt commit together.
use crate::{CoreError, Result, Rook};
use serde::{Deserialize, Serialize};

const MAX_BYTES: usize = 96 * 1024;
const KEPT: usize = 64;
fn key(session: u128) -> String {
    format!("model-selection/{session:032x}")
}
fn bad(text: &str) -> CoreError {
    CoreError::Other(text.into())
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Request {
    pub id: String,
    pub expected_revision: u64,
    pub model: String,
    #[serde(default)]
    pub effort: Option<rook_llm::Effort>,
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Receipt {
    pub id: String,
    pub model: String,
    #[serde(default)]
    pub effort: Option<rook_llm::Effort>,
    pub revision: u64,
    pub expected_revision: u64,
    /// This immutable acknowledgement does not claim a model request already ran.
    pub status: String,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct View {
    pub revision: u64,
    pub selected: Option<String>,
    pub last_effective: Option<String>,
    pub selected_effort: Option<rook_llm::Effort>,
    pub last_effective_effort: Option<rook_llm::Effort>,
    pub pending: bool,
}
#[derive(Default, Serialize, Deserialize)]
struct State {
    version: u32,
    revision: u64,
    applied_revision: u64,
    selected: Option<String>,
    route: Option<String>,
    effective: Option<String>,
    #[serde(default)]
    selected_effort: Option<rook_llm::Effort>,
    #[serde(default)]
    effective_effort: Option<rook_llm::Effort>,
    receipts: Vec<Receipt>,
}
fn read(rook: &Rook, session: u128) -> Result<(Option<Vec<u8>>, State)> {
    if rook.store.get_session(session)?.is_none() {
        return Err(bad("model selection session disappeared"));
    }
    let bytes = rook.store.kv_get_limited(&key(session), MAX_BYTES)?;
    let state = match &bytes {
        Some(bytes) => {
            let mut state: State = serde_json::from_slice(bytes)?;
            if !matches!(state.version, 1 | 2)
                || state.receipts.len() > KEPT
                || state.applied_revision > state.revision
                || state.selected.as_ref().is_some_and(|name| !valid_name(name))
                || state
                    .route
                    .as_ref()
                    .is_some_and(|hash| hash.len() != 64 || !hash.bytes().all(|b| b.is_ascii_hexdigit()))
                || state.selected.is_some() != state.route.is_some()
            {
                return Err(bad("invalid saved model selection; inspect the session before changing it"));
            }
            // JSON v1 receipts remain readable; their omitted effort means preserve.
            state.version = 2;
            state
        }
        None => State { version: 2, ..Default::default() },
    };
    Ok((bytes, state))
}
fn valid_name(name: &str) -> bool {
    !name.is_empty() && name.len() <= 256 && name.trim() == name && !name.chars().any(char::is_control)
}
impl State {
    fn view(&self) -> View {
        View {
            revision: self.revision,
            selected: self.selected.clone(),
            last_effective: self.effective.clone(),
            selected_effort: self.selected_effort,
            last_effective_effort: self.effective_effort,
            pending: self.revision != self.applied_revision,
        }
    }
}
impl Rook {
    pub fn model_selection(&self, session: u128) -> Result<View> {
        Ok(read(self, session)?.1.view())
    }

    /// Commit the first explicit picker choice with the new conversation.
    /// No other window should observe a session with the wrong default.
    pub fn start_session_with_selection(
        &self,
        title: &str,
        alias: &str,
        effort: Option<rook_llm::Effort>,
    ) -> Result<u128> {
        if !valid_name(alias) || !self.config.models.contains_key(alias) {
            return Err(bad("choose a configured model alias for the new session"));
        }
        let mut meta = self.new_session_meta(title);
        let (name, bytes, limit) = self.initial_selection(&mut meta, alias, effort)?;
        if self.store.create_session_with_value_once(&meta, &name, &bytes, limit)?.is_some() {
            return Err(bad("new session already has a model selection"));
        }
        Ok(meta.id)
    }

    pub(crate) fn initial_selection(
        &self,
        meta: &mut rook_store::SessionMeta,
        alias: &str,
        effort: Option<rook_llm::Effort>,
    ) -> Result<(String, Vec<u8>, usize)> {
        if !valid_name(alias) {
            return Err(bad("invalid initial model name"));
        }
        let route = self.selection_route(alias)?;
        meta.model = alias.to_owned();
        let state = State {
            version: 2,
            revision: 1,
            selected: Some(alias.to_owned()),
            selected_effort: effort,
            route: Some(route),
            ..State::default()
        };
        let bytes = crate::persistence::encode_with_limit(&state, MAX_BYTES)?;
        Ok((key(meta.id), bytes, MAX_BYTES))
    }

    fn selection_route(&self, name: &str) -> Result<String> {
        crate::models::usable(&self.config, name).map_err(CoreError::Other)?;
        let vault = crate::Vault::load().unwrap_or_else(|_| crate::Vault::empty());
        Ok(crate::models::selection_scope(&self.config, &vault, name)?)
    }

    /// Exact retries return their original result before checking today's revision/configuration.
    pub fn select_model(&self, session: u128, request: &Request) -> Result<Receipt> {
        if request.id.is_empty()
            || request.id.len() > 64
            || !request.id.bytes().all(|b| b.is_ascii_alphanumeric() || b"_-".contains(&b))
            || !valid_name(&request.model)
        {
            return Err(bad(
                "model request needs a 1–64 byte alphanumeric ID and a model name of at most 256 bytes",
            ));
        }
        for _ in 0..8 {
            let (old, mut state) = read(self, session)?;
            if let Some(receipt) = state.receipts.iter().find(|r| r.id == request.id) {
                if receipt.model != request.model
                    || receipt.effort != request.effort
                    || receipt.expected_revision != request.expected_revision
                {
                    return Err(bad("model request ID already belongs to a different selection"));
                }
                return Ok(receipt.clone());
            }
            if state.revision != request.expected_revision {
                return Err(bad("model selection changed; refresh its revision before choosing again"));
            }
            let route = self.selection_route(&request.model)?;
            state.revision =
                state.revision.checked_add(1).ok_or_else(|| bad("model selection revision exhausted"))?;
            state.selected = Some(request.model.clone());
            state.selected_effort = request.effort.or(state.selected_effort);
            state.route = Some(route);
            let receipt = Receipt {
                id: request.id.clone(),
                model: request.model.clone(),
                effort: request.effort,
                revision: state.revision,
                expected_revision: request.expected_revision,
                status: "queued".into(),
            };
            if state.receipts.len() == KEPT {
                state.receipts.remove(0);
            }
            state.receipts.push(receipt.clone());
            let bytes = crate::persistence::encode_with_limit(&state, MAX_BYTES)?;
            if self.store.kv_update_checked(
                &key(session),
                old.as_deref(),
                &[(&key(session), &bytes)],
                Some(session),
            )? {
                return Ok(receipt);
            }
        }
        Err(bad("model selection is busy; refresh and retry with the same request ID"))
    }

    fn checked_provider(&self, state: &State, name: &str) -> Result<Box<dyn rook_llm::Provider>> {
        let vault = crate::Vault::load().unwrap_or_else(|_| crate::Vault::empty());
        if state.route.as_deref()
            != Some(crate::models::selection_scope(&self.config, &vault, name)?.as_str())
        {
            return Err(bad(
                "selected model route or credential source changed; explicitly select the model again",
            ));
        }
        let provider = crate::models::provider_for(&self.config, &vault, name)?;
        Ok(provider)
    }

    // A side question must not acknowledge the model as used by the root turn.
    pub(crate) fn aside_provider(
        &self,
        session: u128,
        fallback: Option<&str>,
    ) -> Result<Box<dyn rook_llm::Provider>> {
        let (_, state) = read(self, session)?;
        match state.selected.as_deref() {
            Some(name) => self.checked_provider(&state, name),
            None => Ok(crate::models::chosen(&self.config, fallback)?),
        }
    }

    /// Called only at a new root turn boundary. Never mutates an in-flight provider.
    pub fn provider_for_turn(
        &self,
        session: u128,
        fallback: Option<&str>,
    ) -> Result<Box<dyn rook_llm::Provider>> {
        if let Some(alias) = crate::remote_agents::worker::alias() {
            return Ok(crate::models::pinned_errand(&self.config, &crate::Vault::load()?, &alias)?);
        }
        for _ in 0..8 {
            let (old, mut state) = read(self, session)?;
            let Some(name) = &state.selected else {
                return Ok(crate::models::chosen(&self.config, fallback)?);
            };
            let provider = self.checked_provider(&state, name)?;
            state.applied_revision = state.revision;
            state.effective = state.selected.clone();
            state.effective_effort = state.selected_effort;
            let bytes = crate::persistence::encode_with_limit(&state, MAX_BYTES)?;
            if self.store.kv_update_session_checked(
                session,
                &key(session),
                old.as_deref(),
                &bytes,
                |meta| {
                    if let Some(name) = &state.selected {
                        meta.model = name.clone();
                    }
                },
            )? {
                return Ok(Box::new(crate::phase_routing::Selected::admitted(
                    provider,
                    state.effective_effort,
                )));
            }
        }
        Err(bad("model selection changed during turn admission; retry this turn"))
    }
}
