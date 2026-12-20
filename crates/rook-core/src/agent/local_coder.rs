use super::AgentLoop;

impl AgentLoop<'_> {
    pub(super) fn step_catalog(
        &self,
        prompt: &str,
        outcome: &super::TurnOutcome,
    ) -> (Vec<rook_llm::ToolSpec>, bool) {
        let mut specs = self.tool_specs();
        // Keep the first synthesis after a direct lookup free of competing
        // tool schemas. Further steps can still retrieve missing evidence.
        if self.scope == super::scope::Scope::Lookup
            && self.focus_allowed()
            && outcome.steps == 2
            && outcome.tools_called.len() == 1
            && matches!(outcome.tools_called[0].as_str(), "read_file" | super::LOAD_SKILL | super::RECALL)
            && prompt.split_once('?').is_some_and(|(_, tail)| !tail.trim().is_empty())
        {
            return (Vec::new(), true);
        }
        if self.focus_allowed()
            && outcome.steps <= 2
            && !outcome.tools_called.iter().any(|t| t == super::capabilities::TOOL)
        {
            let focus = routing_names(prompt, |name| specs.iter().any(|s| s.name == name));
            if !focus.is_empty() && specs.iter().any(|s| s.name == super::capabilities::TOOL) {
                let first_read = outcome.steps == 1 && focus == ["read_file", "edit_file"];
                specs.retain(|s| {
                    let name = s.name.as_str();
                    matches!(name, super::capabilities::TOOL | super::PLAN | "read_result" | "read_request")
                        || (focus.contains(&name) && !(first_read && name == "edit_file"))
                        || (name == super::SUBAGENTS && focus.contains(&super::DELEGATE))
                });
                // Show one accepted form for nested schemas. The full catalog
                // remains available via tool_status or the next ordinary step.
                for spec in &mut specs {
                    match spec.name.as_str() {
                        super::DELEGATE => {
                            spec.description = "Delegate complete instructions and wait for results.".into();
                            spec.parameters = serde_json::json!({
                                "type":"object", "required":["tasks"], "additionalProperties":false,
                                "properties":{"tasks":{"type":"array","minItems":1,"items":{"type":"string"}}}
                            });
                        }
                        super::WRITE_SKILL => {
                            spec.description =
                                "Save one skill. Include name, description and body together.".into();
                            spec.parameters = serde_json::json!({
                                "type":"object","required":["name","description","body"],
                                "properties":{"name":{"type":"string"},"description":{"type":"string"},"body":{"type":"string"}}
                            });
                        }
                        "edit_file" => {
                            if let Some(tool) = self.tools.get("edit_file") {
                                let mut full = tool.spec();
                                spec.description = "Replace a unique literal substring from the file. Omit displayed line numbers.".into();
                                spec.parameters = serde_json::json!({
                                    "type":"object","required":["path","edits"],
                                    "properties":{"path":{"type":"string"},"edits":full.parameters["properties"]["edits"].take()}
                                });
                            }
                        }
                        _ => {}
                    }
                }
                return (specs, true);
            }
        }
        (specs, false)
    }

    pub(super) fn small_local_coder(&self) -> bool {
        self.native_tools() && small_coder(self.provider.id()) && self.rook.config.agent.lazy_tools
    }

    pub(super) fn focus_allowed(&self) -> bool {
        self.small_local_coder()
            && !self.checking
            && !self.review_only
            && !self.team_tasks
            && !self.turn_checklist
            && self.continued_request.is_none()
    }
}

pub(super) fn preparing_edit(prompt: &str) -> bool {
    routing_names(prompt, |_| true) == ["read_file", "edit_file"]
}

fn small_coder(route: &str) -> bool {
    route
        .strip_prefix("ollama/qwen2.5-coder:")
        .is_some_and(|tag| matches!(tag.split('-').next(), Some("0.5b" | "1.5b" | "3b" | "7b")))
}

// Suggest capabilities, never synthesize calls or copy arguments from the prompt.
fn routing_names(prompt: &str, offered: impl Fn(&str) -> bool) -> Vec<&'static str> {
    let lower = prompt.to_lowercase();
    let words: Vec<_> =
        lower.split(|c: char| !c.is_alphanumeric() && c != '_').filter(|w| !w.is_empty()).collect();
    let has = |keys: &[&str]| keys.iter().any(|key| words.contains(key));
    let explicit = [
        "read_file",
        "edit_file",
        "write_file",
        "move_file",
        "run_command",
        "delegate",
        "verify",
        "load_skill",
        "write_skill",
        "remember",
        "recall",
    ];
    let hints: &[&str] = if let Some(i) = explicit.iter().position(|name| words.contains(name)) {
        &explicit[i..=i]
    } else if has(&["rename", "move", "переименуй", "перемести"]) {
        &["move_file"]
    } else if has(&["run", "execute", "выполни", "запусти"]) {
        &["run_command"]
    } else if has(&["skill", "навык", "скилл"]) {
        &["load_skill"]
    } else if has(&["change", "edit", "fix", "replace", "измени", "исправь", "замени"]) {
        &["read_file", "edit_file"]
    } else if has(&["запомни"]) {
        &["remember"]
    } else if has(&["вспомни", "помнишь", "previously"]) {
        &["recall"]
    } else if lower.split_whitespace().any(|w| {
        w.trim_matches(|c: char| !c.is_alphanumeric())
            .rsplit_once('.')
            .is_some_and(|(_, ext)| !ext.is_empty() && ext.len() <= 8 && ext.chars().all(char::is_alphabetic))
    }) {
        &["read_file"]
    } else if super::scope::Scope::lookup(prompt) && has(&["project", "проекта"]) {
        &[super::RECALL]
    } else {
        return Vec::new();
    };
    hints.iter().copied().filter(|n| offered(n)).collect()
}

pub(super) fn routing_hint(prompt: &str, offered: impl Fn(&str) -> bool) -> Option<String> {
    let names = routing_names(prompt, offered);
    if names.is_empty() {
        return None;
    }
    let advice = match names.as_slice() {
        ["read_file", "edit_file"] => {
            "First call read_file. Wait for its result. Copy the exact old text into edit_file. After a successful edit verify the new text."
        }
        ["read_file"] => "Read the named file and base your answer on the returned text.",
        ["recall"] => {
            "Search saved facts by the subject of the question. Answer from matching facts without changing them."
        }
        ["load_skill"] => "After loading the skill, answer the question directly from its text.",
        ["write_skill"] => {
            "Call write_skill with name, description and body all filled in the same call. Use a short Markdown procedure for body."
        }
        ["verify"] => {
            "Send the claim and what evidence settles it. Report the returned verdict and evidence."
        }
        ["delegate"] => {
            "Write one complete sentence per task, including the exact relative path and what to report. Do not send tool names as tasks. Wait for the result and copy exact values from the child report."
        }
        ["move_file"] => "Rename with the original and new paths. Do not rewrite the contents.",
        _ => "Use the result to answer.",
    };
    Some(format!(
        "Relevant tools if needed and authorized: {}. {advice} Make native calls. Never invent results or print tool JSON. Call tool_status for more tools if available.",
        names.join(", ")
    ))
}

#[cfg(test)]
mod routing_tests {
    use super::*;
    #[test]
    fn small_model_hints_only_name_available_tools() {
        assert!(small_coder("ollama/qwen2.5-coder:3b-instruct"));
        for other in ["other/qwen2.5-coder:3b", "ollama/qwen2.5-coder:13b", "ollama/qwen2.5-coder:32b"] {
            assert!(!small_coder(other));
        }
        let hint = routing_hint("Измени secret.rs", |n| n == "read_file").unwrap();
        assert!(hint.contains("read_file") && !hint.contains("secret") && !hint.contains("edit_file"));
        assert!(routing_hint("rename a.md", |_| false).is_none());
        assert!(routing_hint("delegate a read of path.md", |_| true).unwrap().contains("delegate"));
        assert!(routing_hint("Tell me more.", |_| true).is_none());
    }
}
