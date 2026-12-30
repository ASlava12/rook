//! Operator-selected destination for one managed peer stage.
use crate::{Config, CoreError, Result};
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct Binding {
    alias: String,
    destination: String,
}

impl Binding {
    pub(crate) fn resolve(config: &Config, route: &str) -> Result<Option<Self>> {
        let Some(alias) = config.remote_agents.worker_models.get(route) else { return Ok(None) };
        let destination = crate::models::worker_destination(config, alias)?;
        Ok(Some(Self { alias: alias.clone(), destination }))
    }

    pub(crate) async fn scope<F: std::future::Future>(&self, config: &Config, stage: F) -> Result<F::Output> {
        let source =
            config.models.get(&self.alias).ok_or_else(|| CoreError::Other("worker model missing".into()))?;
        let expected = rook_llm::Dispatch::bounded(&self.alias, source.model.trim(), false)
            .ok_or_else(|| CoreError::Other("worker model identity is not bounded".into()))?;
        Ok(CURRENT.scope(expected, stage).await)
    }
}

tokio::task_local! { static CURRENT: rook_llm::Dispatch; }

pub(crate) fn alias() -> Option<String> {
    CURRENT.try_with(|expected| expected.provider.clone()).ok()
}
pub(crate) fn authorize(actual: Option<&rook_llm::Dispatch>) -> rook_llm::Result<()> {
    if matches!(
        CURRENT
            .try_with(|expected| actual
                .is_some_and(|d| d.provider == expected.provider && d.model == expected.model)),
        Ok(false)
    ) {
        return Err(rook_llm::LlmError::Other(
            "worker model differs from the operator-selected destination; request not sent".into(),
        ));
    }
    Ok(())
}
