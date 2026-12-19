//! Command handlers grouped by the resource or workflow they own.

pub(crate) mod config;
mod config_edit;
pub(crate) mod daemon;
pub(crate) mod devices;
pub(crate) mod discovery;
pub(crate) mod doctor;
pub(crate) mod html_export;
pub(crate) mod knowledge;
pub(crate) mod lsp;
pub(crate) mod mcp;
mod model_calls;
mod prices;
pub(crate) mod queue;
pub(crate) mod run;
pub(crate) mod secrets;
pub(crate) mod sessions;
pub(crate) mod skills;
pub(crate) mod store;
pub(crate) mod update;
pub(crate) mod work;

pub(crate) mod tasks;
