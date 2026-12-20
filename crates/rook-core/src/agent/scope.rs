//! Narrow ordinary model tools for standalone requests. These scopes only
//! subtract capabilities and never grant a permission or override a policy.
use super::{REMEMBER, VERIFY};

#[derive(Clone, Copy, PartialEq, Eq, Default)]
pub(super) enum Scope {
    #[default]
    Normal,
    Claim,
    Fact,
    Lookup,
}

impl Scope {
    pub(super) fn detect(prompt: &str) -> Self {
        Self::classify(prompt, false)
    }

    // Restrict short factual questions on small local models. Keep mixed
    // requests and open-ended work on the ordinary path.
    pub(super) fn lookup(prompt: &str) -> bool {
        let lower = prompt.trim().to_lowercase();
        let Some((question, follow)) = lower.split_once('?') else {
            return false;
        };
        let follow = follow.trim();
        !lower.contains(['\n', ';'])
            && !follow.contains('?')
            && ["what ", "which ", "where ", "how is ", "какой ", "какая ", "где ", "как устроен "]
                .iter()
                .any(|p| question.starts_with(p))
            && (follow.is_empty()
                || ["answer with ", "reply with ", "ответь ", "укажи "].iter().any(|p| follow.starts_with(p))
                || (follow.starts_with("load the skill ") && follow.ends_with("answer from it.")))
            && !lower.split_whitespace().any(|word| {
                matches!(
                    word,
                    "fix"
                        | "edit"
                        | "write"
                        | "create"
                        | "change"
                        | "remove"
                        | "delete"
                        | "save"
                        | "forget"
                        | "update"
                        | "run"
                        | "исправь"
                        | "сохрани"
                        | "удали"
                        | "запиши"
                        | "измени"
                        | "запусти"
                )
            })
    }

    fn classify(prompt: &str, prefix_only: bool) -> Self {
        let lower = prompt.to_lowercase();
        let words: Vec<_> =
            lower.split(|c: char| !c.is_alphanumeric() && c != '_').filter(|s| !s.is_empty()).collect();
        let text = words.join(" ");
        let text = text.strip_prefix("please ").or_else(|| text.strip_prefix("пожалуйста ")).unwrap_or(&text);
        let starts = |prefixes: &[&str]| {
            prefixes.iter().any(|p| if prefix_only { text == p.trim_end() } else { text.starts_with(p) })
        };
        let claim = starts(&[
            "use the verify tool to check this claim ",
            "use the verify tool ",
            "use verify ",
            "verify that ",
            "verify whether ",
            "verify the following claim ",
            "verify this claim ",
            "check if ",
            "check the following claim ",
            "verify the claim ",
            "check this claim ",
            "check the claim ",
            "check whether ",
            "check that ",
            "проверь утверждение ",
            "проверьте утверждение ",
            "проверь что ",
            "проверьте что ",
            "проверь верно ли ",
            "проверь правда ли ",
            "проверьте правда ли ",
            "проверь следующее утверждение ",
            "убедись что ",
            "используй verify ",
        ]);
        let fact = starts(&[
            "remember that ",
            "remember for later that ",
            "запомни что ",
            "запомните что ",
            "запомни на будущее что ",
        ]);
        if !claim && !fact {
            return Self::Normal;
        }
        // Match requests for a subsequent action, not identifiers like add or
        // write_file inside the claim being checked.
        let mixed = words.windows(2).any(|w| {
            matches!(w[0], "and" | "then" | "also" | "и" | "затем" | "потом")
                && matches!(
                    w[1],
                    "fix"
                        | "edit"
                        | "write"
                        | "update"
                        | "implement"
                        | "change"
                        | "generate"
                        | "create"
                        | "replace"
                        | "remove"
                        | "delete"
                        | "commit"
                        | "save"
                        | "patch"
                        | "modify"
                        | "remember"
                        | "исправь"
                        | "почини"
                        | "обнови"
                        | "создай"
                        | "измени"
                        | "удали"
                        | "запиши"
                        | "сохрани"
                        | "запомни"
                )
        });
        if mixed {
            return Self::Normal;
        }
        if claim { Self::Claim } else { Self::Fact }
    }

    pub(super) fn allows(self, name: &str) -> bool {
        match self {
            Self::Normal => true,
            Self::Lookup => matches!(
                name,
                super::RECALL
                    | super::LOAD_SKILL
                    | super::FIND_SKILL
                    | "list_dir"
                    | "search"
                    | "read_file"
                    | "read_pdf"
                    | "project_graph"
                    | "read_result"
                    | "read_request"
                    | super::capabilities::TOOL
            ),
            Self::Claim => matches!(
                name,
                VERIFY
                    | "read_file"
                    | "list_dir"
                    | "search"
                    | "read_pdf"
                    | "project_graph"
                    | "read_result"
                    | "read_request"
                    | super::capabilities::TOOL
                    | super::PLAN
            ),
            Self::Fact => {
                matches!(name, REMEMBER | super::RECALL | "read_request" | super::capabilities::TOOL)
            }
        }
    }

    // A verdict for a different question must not close this turn. If the
    // model paraphrased the request, let it synthesize a reply as usual.
    pub(super) fn same_subject(self, task: &str, args: &serde_json::Value) -> bool {
        let field = match self {
            Self::Claim => "claim",
            Self::Fact => "text",
            Self::Normal | Self::Lookup => return false,
        };
        let Some(subject) = args.get(field).and_then(|v| v.as_str()) else {
            return false;
        };
        let normalize = |s: &str| {
            s.to_lowercase()
                .split(|c: char| !c.is_alphanumeric())
                .filter(|w| !w.is_empty())
                .collect::<Vec<_>>()
                .join(" ")
        };
        let subject = normalize(subject);
        let task = normalize(task);
        !subject.is_empty()
            && task
                .strip_suffix(&subject)
                .is_some_and(|prefix| prefix.ends_with(' ') && Self::classify(prefix, true) == self)
    }

    // Only a committed fact or an evidence-backed verdict can close a simple
    // request. Never promote a tool error or an inconclusive check to success.
    pub(super) fn receipt(self, tool: &str, result: &str) -> Option<String> {
        match (self, tool) {
            (Self::Fact, REMEMBER)
                if result.starts_with("remembered as [") || result.starts_with("already remembered as [") =>
            {
                result.lines().next().map(str::to_owned)
            }
            (Self::Claim, VERIFY)
                if result.starts_with("checked in session ")
                    && matches!(super::checks::verdict_in(result), Some("holds" | "fails")) =>
            {
                Some(
                    result
                        .split_once("\n\nThat is the answer to report.")
                        .map_or(result, |(report, _)| report)
                        .to_owned(),
                )
            }
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn only_standalone_requests_are_narrowed() {
        for p in [
            "Verify that add returns a sum",
            "Проверь, что запись не меняется",
            "Use the verify tool to check this claim: x",
        ] {
            assert!(Scope::detect(p) == Scope::Claim);
        }
        for p in [
            "Verify that x and fix it",
            "Проверь утверждение и исправь код",
            "Implement this and verify that it works",
        ] {
            assert!(Scope::detect(p) == Scope::Normal);
        }
        assert!(Scope::detect("Remember that a is b") == Scope::Fact);
        assert!(
            !Scope::Claim.same_subject("Verify that a is red", &serde_json::json!({"claim":"b is blue"}))
        );
        assert!(Scope::Claim.receipt(VERIFY, "checked in session x:\nVERDICT: unproven").is_none());
        assert!(Scope::Fact.receipt(REMEMBER, "nothing saved").is_none());
    }
}
