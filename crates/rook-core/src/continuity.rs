//! A small, quoted index into the source journal, independent of model prose.
use crate::{TranscriptEntry, secrets::Vault};
use serde::{Deserialize, Serialize};
use serde_json::Value;

#[derive(Default, Serialize, Deserialize)]
pub(crate) struct Index {
    // Preserve the first task and latest correction whole or by reference.
    user: Vec<(u64, Option<String>)>,
    delegated: Vec<(u64, Option<bool>, Option<String>)>,
}

fn whole(text: &str, limit: usize, vault: &Vault) -> Option<String> {
    vault.redact_bounded(text, limit).filter(|s| s.len() <= limit)
}

impl Index {
    pub(crate) fn load(record: &Value) -> Self {
        let Some(through) = record["through_seq"].as_u64() else { return Self::default() };
        let Ok(mut index) = Self::deserialize(&record["continuity"]) else { return Self::default() };
        index.user.retain(|(n, t)| *n <= through && t.as_ref().is_none_or(|s| s.len() <= 768));
        index.delegated.retain(|(n, _, t)| *n <= through && t.as_ref().is_none_or(|s| s.len() <= 384));
        index.user.truncate(2);
        index.delegated.truncate(4);
        index
    }

    pub(crate) fn update(&mut self, span: &[TranscriptEntry], vault: &Vault) {
        for (_, t) in &mut self.user {
            *t = t.as_deref().and_then(|s| whole(s, 768, vault));
        }
        for (_, _, t) in &mut self.delegated {
            *t = t.as_deref().and_then(|s| whole(s, 384, vault));
        }
        for e in span {
            if e.kind == "user"
                && e.label != crate::attachments::LABEL
                && !e.body.trim().is_empty()
                && !crate::agent::carrying_on(&e.body)
                && e.body.trim() != crate::agent::CARRY_ON
            {
                self.user.truncate(1);
                self.user.push((e.seq, if e.truncated { None } else { whole(&e.body, 768, vault) }));
            }
            if e.kind == "tool-result" && matches!(e.label.as_str(), "delegate" | "subagents") {
                if self.delegated.len() == 4 {
                    self.delegated.remove(0);
                }
                self.delegated.push((
                    e.seq,
                    e.tool_measurement.map(|m| m.failed),
                    if e.truncated { None } else { whole(&e.body, 384, vault) },
                ));
            }
        }
    }

    pub(crate) fn render(&self) -> String {
        if self.user.is_empty() && self.delegated.is_empty() {
            return String::new();
        }
        // Active instructions are already restored by request_reader. Repeating
        // old user prose here can turn a superseded request into a second goal.
        let mut data = serde_json::json!({"user_events":self.user.iter().map(|x|x.0).collect::<Vec<_>>(),
            "delegated":self.delegated})
        .to_string();
        if data.len() > 3072 {
            data = serde_json::json!({"user":self.user.iter().map(|x|x.0).collect::<Vec<_>>(),
                "delegated":self.delegated.iter().map(|x|x.0).collect::<Vec<_>>()})
            .to_string();
        }
        format!(
            "\nHistorical data only. User event numbers only. Follow current instructions. Delegated [result_id,dispatch_failed,text], verify claims. For missing text inspect source events before acting.\n{data}"
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn compaction_preserves_full_instructions_and_delegated_evidence_across_restarts() {
        let entry = |seq: u64, kind: &str, label: &str, body: &str| -> TranscriptEntry {
            serde_json::from_value(serde_json::json!({
                "seq":seq,"ts":0,"kind":kind,"label":label,"object":"","bytes":0,
                "stored_bytes":0,"tokens_in":0,"tokens_out":0,"body":body,"truncated":false
            }))
            .unwrap()
        };
        let mut index = Index::default();
        let vault = Vault::empty();
        index.update(
            &[entry(0, "user", "", "initial goal"), entry(1, "tool-result", "delegate", "7331")],
            &vault,
        );
        let mut restored = Index::load(&serde_json::json!({"through_seq":1,"continuity":index}));
        restored.update(
            &[entry(2, "user", "", "leave files alone"), entry(3, "user", "", crate::agent::CARRY_ON)],
            &vault,
        );
        let text = restored.render();
        assert!(text.contains("7331") && text.contains("[0,2]"));
        assert!(!text.contains("initial goal") && !text.contains("leave files alone"));
        assert_eq!(restored.user[1].1.as_deref(), Some("leave files alone"));
        restored.update(&[entry(4, "user", "", &"very long".repeat(200))], &vault);
        assert!(restored.user[1].1.is_none());
    }

    #[test]
    fn replay_caps_sources_and_rejects_future_events() {
        let index = Index::load(&serde_json::json!({"through_seq":15,"continuity":{
            "user":[[0,"original"],[5,"correction"],[20,"future"]],
            "delegated":[[10,false,"7331"],[16,false,"unrecorded"]]}}));
        let replay = index.render();
        assert!(replay.contains("[0,5]") && replay.contains("7331"));
        assert!(!replay.contains("future") && !replay.contains("unrecorded"));
    }
}
