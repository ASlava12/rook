//! Bounded saved-answer selection shared by clipboard and scripted consumers.
use crate::{CoreError, Result, Rook};
use rook_store::EventKind;
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Answer {
    pub session: String,
    pub seq: u64,
    pub text: String,
    pub summary: bool,
    pub truncated: bool,
    pub scanned: usize,
}

impl Rook {
    /// Select only the current branch's saved prose; streamed drafts are not records.
    pub fn last_answer(&self, session: u128, summary: bool) -> Result<Answer> {
        let meta = self
            .store
            .get_session(session)?
            .ok_or_else(|| CoreError::NoSession(rook_store::format_session_id(session)))?;
        let events = self.store.events_before(session, meta.next_seq, 512)?;
        let kind = if summary { EventKind::Compaction } else { EventKind::AssistantMessage };
        let mut drafts = std::collections::BTreeSet::new();
        for event in events.iter().rev() {
            if !summary
                && event.record.kind == EventKind::Note
                && event.record.label == crate::completion::PROGRESS_DRAFT
            {
                // A rejection follows its draft and stores the decimal sequence as its body.
                drafts.insert(event.record.body);
                continue;
            }
            if event.record.kind != kind
                || (!drafts.is_empty()
                    && drafts.contains(&rook_store::ObjectId::of(event.seq.to_string().as_bytes())))
            {
                continue;
            }
            let entry =
                self.transcript(session, event.seq, 1, 65536)?.into_iter().next().ok_or_else(|| {
                    CoreError::Other("saved answer disappeared; refresh the session".into())
                })?;
            if entry.seq != event.seq {
                return Err(CoreError::Other("saved answer source changed".into()));
            }
            let mut text = if summary {
                // Parsing an incomplete JSON prefix must never copy its internal fields.
                if entry.truncated {
                    return Err(CoreError::Other(
                        "summary exceeds the 64 KiB copy limit; inspect it in session history".into(),
                    ));
                }
                let Ok(value) = serde_json::from_str(&entry.body) else { continue };
                let Some((_, text)) = Self::valid_compaction(event.seq, &value) else { continue };
                text.to_owned()
            } else {
                entry.body
            };
            if text.len() > 65536 {
                let mut end = 65536;
                while !text.is_char_boundary(end) {
                    end -= 1;
                }
                text.truncate(end);
            }
            if !rook_llm::has_visible_text(&text) {
                continue;
            }
            return Ok(Answer {
                session: rook_store::format_session_id(session),
                seq: event.seq,
                text,
                summary,
                truncated: entry.truncated,
                scanned: events.len(),
            });
        }
        Err(CoreError::Other(
            "no saved answer in the latest 512 events; inspect older session history".into(),
        ))
    }
}
