//! Operator-declared controls, restricted to implemented dialect wire fields.
use crate::{Api, Effort, EffortUse, LlmError};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::BTreeMap;

/// Output tokens to reserve alongside a Google thinking budget when possible.
pub const GOOGLE_VISIBLE_OUTPUT_RESERVE: u32 = 128;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Control {
    OpenaiEffort,
    ResponsesEffort,
    AnthropicEffort,
    GoogleLevel,
    GoogleBudget,
    Custom,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Override {
    pub supported: Option<bool>,
    pub control: Option<Control>,
    pub effort_levels: Option<Vec<Effort>>,
    pub budget_min: Option<u32>,
    pub budget_max: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub parameter: Option<String>,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub values: BTreeMap<String, Value>,
}

impl Override {
    pub fn validate(&self, api: Api) -> crate::Result<()> {
        let compatible = match self.control {
            Some(Control::OpenaiEffort) => api == Api::OpenAi,
            Some(Control::ResponsesEffort) => api == Api::Responses,
            Some(Control::AnthropicEffort) => api == Api::Anthropic,
            Some(Control::GoogleLevel | Control::GoogleBudget) => api == Api::Google,
            Some(Control::Custom) => {
                self.parameter.as_deref().is_some_and(|path| custom_path(api, path))
                    && !self.values.is_empty()
                    && self.values.iter().all(|(level, value)| {
                        Effort::ALL.iter().any(|effort| level == effort.as_str()) && custom_value(value)
                    })
                    && self.effort_levels.as_ref().is_none_or(|levels| {
                        levels.iter().all(|level| self.values.contains_key(level.as_str()))
                    })
            }
            None => true,
        };
        let levels_valid = self.effort_levels.as_ref().is_none_or(|levels| {
            levels.len() <= 5 && levels.iter().enumerate().all(|(i, level)| !levels[..i].contains(level))
        });
        let min = self.budget_min.unwrap_or(512);
        let max = self.budget_max.unwrap_or(32768);
        if !compatible
            || !levels_valid
            || (self.supported == Some(false)
                && (self.control.is_some()
                    || self.effort_levels.is_some()
                    || self.budget_min.is_some()
                    || self.budget_max.is_some()))
            || (self.control != Some(Control::GoogleBudget)
                && (self.budget_min.is_some() || self.budget_max.is_some()))
            || (self.control != Some(Control::Custom)
                && (self.parameter.is_some() || !self.values.is_empty()))
            || min == 0
            || min > max
            || max > 131072
        {
            return Err(LlmError::Other("reasoning declaration: use a control compatible with the endpoint, unique mapped effort levels and a valid Google budget or custom reasoning path and values".into()));
        }
        Ok(())
    }

    pub fn apply(&self, facts: &mut crate::ModelCapabilities) {
        facts.reasoning = self.supported.or_else(|| self.control.map(|_| true)).or(facts.reasoning);
        if let Some(levels) = &self.effort_levels {
            facts.effort_levels = Some(levels.clone());
        } else if self.control == Some(Control::Custom) {
            facts.effort_levels = Some(
                Effort::ALL.into_iter().filter(|level| self.values.contains_key(level.as_str())).collect(),
            );
        }
        if self.supported == Some(false) {
            facts.adaptive_thinking = Some(false);
        }
        if self.control == Some(Control::AnthropicEffort) {
            facts.adaptive_thinking = Some(true);
        }
        facts.reasoning_override = Some(self.clone());
    }

    pub fn parameter(&self, effort: Effort) -> Option<(&'static str, Value)> {
        if self.supported == Some(false) {
            return None;
        }
        Some(match self.control? {
            Control::OpenaiEffort => ("reasoning_effort", json!(effort.as_str())),
            Control::ResponsesEffort => ("reasoning.effort", json!(effort.as_str())),
            Control::AnthropicEffort => (
                "output_config.effort",
                json!(match effort {
                    Effort::XHigh => "high",
                    _ => effort.as_str(),
                }),
            ),
            Control::GoogleLevel => (
                "generationConfig.thinkingConfig.thinkingLevel",
                json!(match effort {
                    Effort::Low => "low",
                    Effort::Medium => "medium",
                    _ => "high",
                }),
            ),
            Control::GoogleBudget => {
                let low = self.budget_min.unwrap_or(512).clamp(1, 131072);
                let high = self.budget_max.unwrap_or(32768).clamp(low, 131072);
                let rank = Effort::ALL.iter().position(|level| *level == effort).unwrap_or(0) as u32;
                ("generationConfig.thinkingConfig.thinkingBudget", json!(low + (high - low) * rank / 4))
            }
            Control::Custom => return None,
        })
    }

    pub fn parameter_for_output(&self, effort: Effort, output: u32) -> Option<(&'static str, Value)> {
        let (name, mut value) = self.parameter(effort)?;
        if self.control == Some(Control::GoogleBudget) {
            value = json!(value.as_u64()?.min(output.saturating_sub(GOOGLE_VISIBLE_OUTPUT_RESERVE) as u64));
        }
        Some((name, value))
    }

    pub fn effort_use_for_output(&self, effort: Effort, output: u32) -> EffortUse {
        match self.parameter_for_output(effort, output) {
            Some((name, value)) => EffortUse::parameter(
                name,
                value.as_str().map(str::to_owned).unwrap_or_else(|| value.to_string()),
            ),
            None => self.effort_use(effort),
        }
    }

    pub fn effort_use(&self, effort: Effort) -> EffortUse {
        if self.control == Some(Control::Custom)
            && let Some((name, value)) = self.custom_parameter(effort)
        {
            return EffortUse::CustomParameter {
                name: name.into(),
                value: value.as_str().map(str::to_owned).unwrap_or_else(|| value.to_string()),
            };
        }
        match self.parameter(effort) {
            Some((name, value)) => EffortUse::parameter(
                name,
                value.as_str().map(str::to_owned).unwrap_or_else(|| value.to_string()),
            ),
            None => {
                EffortUse::Omitted { reason: "configured reasoning controls are disabled or unspecified" }
            }
        }
    }

    fn custom_parameter(&self, effort: Effort) -> Option<(&str, &Value)> {
        if self.control != Some(Control::Custom) || self.supported == Some(false) {
            return None;
        }
        Some((self.parameter.as_deref()?, self.values.get(effort.as_str())?))
    }
}

fn custom_value(value: &Value) -> bool {
    value.is_boolean()
        || value.is_number()
        || value.as_str().is_some_and(|text| !text.is_empty() && text.len() <= 128)
}

fn custom_path(api: Api, path: &str) -> bool {
    if path.len() > 128
        || path.split('.').count() > 4
        || path.split('.').any(|part| {
            part.is_empty() || !part.bytes().all(|byte| byte.is_ascii_alphanumeric() || byte == b'_')
        })
    {
        return false;
    }
    let root = path.split('.').next().unwrap_or_default();
    match api {
        Api::OpenAi => matches!(
            root,
            "reasoning"
                | "reasoning_effort"
                | "reasoning_budget"
                | "thinking"
                | "enable_thinking"
                | "thinking_budget"
                | "include_reasoning"
                | "chat_template_kwargs"
        ),
        Api::Responses => matches!(root, "reasoning" | "thinking" | "reasoning_effort" | "thinking_budget"),
        Api::Anthropic => root == "thinking" || path == "output_config.effort",
        Api::Google => path.starts_with("generationConfig.thinkingConfig."),
    }
}

pub(crate) fn custom_for(request: &crate::Request, api: Api) -> Option<(&str, &Value)> {
    if request.model_capabilities.reasoning == Some(false) {
        return None;
    }
    let (path, value) =
        request.model_capabilities.reasoning_override.as_ref()?.custom_parameter(request.effort?)?;
    (custom_path(api, path) && custom_value(value)).then_some((path, value))
}

pub(crate) fn set_custom(body: &mut Value, path: &str, value: &Value) {
    let mut slot = body;
    for key in path.split('.') {
        if !slot.is_object() {
            *slot = json!({});
        }
        slot = &mut slot[key];
    }
    *slot = value.clone();
}

pub(crate) fn effort(request: &crate::Request) -> Option<Effort> {
    if request.model_capabilities.reasoning == Some(false)
        || request.model_capabilities.reasoning_override.as_ref().is_some_and(|settings| {
            settings.supported == Some(false) || settings.control == Some(Control::Custom)
        })
    {
        None
    } else {
        request.effort
    }
}
