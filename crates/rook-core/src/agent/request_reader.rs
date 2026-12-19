//! Recover user instructions omitted from bounded reminders and goal checks.
use super::AgentLoop;
use crate::{CoreError, Result, execution::ContinuedRequest};
use rook_store::EventKind;
use serde_json::{Value, json};

pub(crate) const TOOL: &str = "read_request";
pub(super) const PREVIEW: usize = 4096;

// The parent supplies the only readable session and its masking context.
// Neither comes from the checker's tool arguments.
pub(super) struct ReviewInstructions {
    pub session: u128,
    pub request: std::sync::Arc<ContinuedRequest>,
    pub vault: std::sync::Arc<crate::Vault>,
}

impl ContinuedRequest {
    pub(super) fn recovery_event(&self) -> u64 {
        if self.task.len() > PREVIEW { self.first_seq } else { self.first_update.unwrap_or(self.first_seq) }
    }
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct Cursor {
    event: Option<u64>,
    #[serde(default)]
    offset: usize,
    limit: Option<usize>,
}

fn page(text: &str, offset: usize, limit: usize) -> Option<(&str, Option<usize>)> {
    if !text.is_char_boundary(offset) {
        return None;
    }
    let end =
        crate::context::floor_char_boundary(text.as_bytes(), offset.saturating_add(limit.clamp(4, 4096)));
    Some((&text[offset..end], (end < text.len()).then_some(end)))
}

fn invalid_cursor() -> CoreError {
    CoreError::Other("Use read_request with the current task's event and byte offset".into())
}

fn bounded_page(
    text: &str,
    seq: u64,
    cursor: Cursor,
    page_tokens: usize,
    next_event: impl FnOnce() -> Result<Option<u64>>,
) -> Result<String> {
    let requested = cursor.limit.map(|n| n.clamp(4, 4096));
    let mut limit = requested.unwrap_or(1024);
    if !text.is_char_boundary(cursor.offset) {
        return Err(invalid_cursor());
    }
    // Smaller candidates can only move the end back. Look ahead at most once.
    let following = if text.len() - cursor.offset <= limit { next_event()? } else { None };
    loop {
        let (content, offset) = page(text, cursor.offset, limit).ok_or_else(invalid_cursor)?;
        let next = offset.map(|at| (seq, at)).or_else(|| following.map(|id| (id, 0))).map(|(event, at)| {
            let mut args = json!({"event": event, "offset": at});
            if let Some(size) = requested {
                args["limit"] = json!(size);
            }
            args
        });
        let result = json!({"event":seq,"offset":cursor.offset,"content":content,"next":next}).to_string();
        if content.len() <= 4 || crate::results::page_fits(TOOL, &result, page_tokens) {
            return Ok(result);
        }
        limit = (content.len() / 2).max(4);
    }
}

impl AgentLoop<'_> {
    /// The work prompt only needs access through its compaction boundary.
    /// The reviewer also needs live corrections since then, including text
    /// elided by the independent completion-check budget.
    pub(super) fn review_request(
        &self,
        task: &str,
        latest: Option<&str>,
    ) -> Result<Option<std::sync::Arc<ContinuedRequest>>> {
        if self.review_only || self.checking || !self.equipment.allows(TOOL) {
            return Ok(None);
        }
        let prior = self.continued_request.as_ref();
        if task.len() <= PREVIEW
            && latest.is_none_or(|s| s.len() <= PREVIEW)
            && !prior.is_some_and(|r| r.excerpt)
        {
            return Ok(None);
        }
        let request = if let Some(journal) = self.execution.as_ref().and_then(std::sync::Weak::upgrade) {
            let end = self
                .rook
                .store
                .get_session(self.session)?
                .ok_or_else(|| CoreError::Other("checked session is unavailable".into()))?
                .next_seq;
            journal.original_request(Some(end))?.map(std::sync::Arc::new)
        } else {
            prior.cloned()
        };
        Ok(request.filter(|r| r.task == task && (r.excerpt || r.task.len() > PREVIEW)))
    }

    pub(super) fn readable_request(&self) -> Option<(u128, &ContinuedRequest, &crate::Vault)> {
        if self.review_only || !self.equipment.allows(TOOL) {
            return None;
        }
        let (session, request, vault) = if self.checking {
            let source = self.checker_evidence.as_ref()?.instructions.as_ref()?;
            (source.session, source.request.as_ref(), source.vault.as_ref())
        } else {
            (self.session, self.continued_request.as_deref()?, self.vault.as_ref())
        };
        let root_omitted =
            (self.checking || request.first_seq < self.began_at_seq) && request.task.len() > PREVIEW;
        (request.excerpt || root_omitted).then_some((session, request, vault))
    }

    fn next_update(&self, session: u128, mut from: u64, before: u64) -> Result<Option<rook_store::Event>> {
        while from < before {
            let events = self.rook.store.events_range_bounded(
                session,
                from,
                before,
                128,
                crate::transcript::EVENT_METADATA_BYTES,
            )?;
            let Some(last) = events.last() else { break };
            from = last.seq.saturating_add(1);
            if let Some(update) = events
                .into_iter()
                .find(|e| e.record.kind == EventKind::UserMessage && e.record.label == "while running")
            {
                return Ok(Some(update));
            }
        }
        Ok(None)
    }

    pub(super) fn read_request(&self, args: &Value) -> Result<String> {
        let (session, request, vault) = self.readable_request().ok_or_else(invalid_cursor)?;
        let cursor: Cursor = serde_json::from_value(args.clone()).map_err(|_| invalid_cursor())?;
        let seq = cursor.event.unwrap_or(request.first_seq);
        let text = if seq == request.first_seq {
            vault.redact(&request.task)
        } else {
            if seq <= request.first_seq || seq >= request.before {
                return Err(invalid_cursor());
            }
            let event = self.next_update(session, seq, seq + 1)?.ok_or_else(invalid_cursor)?;
            let bytes = self.rook.store.get(&event.record.body)?;
            vault.redact(std::str::from_utf8(&bytes).map_err(|_| invalid_cursor())?)
        };
        bounded_page(&text, seq, cursor, (self.budget.usable() / 4).max(128), || {
            if seq == request.first_seq {
                Ok(request.first_update)
            } else {
                Ok(self.next_update(session, seq + 1, request.before)?.map(|e| e.seq))
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn utf8_pages_keep_boundaries_and_make_progress() {
        let s = "aé😀z";
        assert_eq!(page(s, 0, 0), Some(("aé", Some(3))));
        assert_eq!(page(s, 3, 4), Some(("😀", Some(7))));
        assert_eq!(page(s, 7, usize::MAX), Some(("z", None)));
        assert_eq!(page(s, 2, 4), None);
        assert_eq!(page(s, 9, 4), None);
    }

    #[test]
    fn escaped_pages_fit_and_keep_the_requested_limit_across_events() {
        use serde_json::{Value, json};
        let text = "a\"\\\n\t\u{1F600}e\u{301}漢字🚀\u{0}z".repeat(96);
        let mut cur: Cursor = serde_json::from_value(json!({"event":null,"offset":0,"limit":512})).unwrap();
        let (mut out, mut at) = (String::new(), 0usize);
        while at < text.len() {
            let s = bounded_page(&text, 1, cur, 256, || Ok(Some(2))).unwrap();
            assert!(crate::results::page_fits(TOOL, &s, 256));
            let v: Value = serde_json::from_str(&s).unwrap();
            let c = v["content"].as_str().unwrap();
            let off = v["offset"].as_u64().unwrap() as usize;
            assert_eq!(off, at);
            let end = off + c.len();
            assert!(text.is_char_boundary(off) && text.is_char_boundary(end));
            assert_eq!(c, &text[off..end]);
            out.push_str(c);
            at = end;
            assert!(!c.is_empty() && c.len() < 512);
            cur = serde_json::from_value(v["next"].clone()).unwrap();
            assert_eq!(cur.limit, Some(512));
            assert_eq!(cur.event, Some(if at < text.len() { 1 } else { 2 }));
            assert_eq!(cur.offset, if at < text.len() { at } else { 0 });
        }
        assert_eq!(out, text);
        let last = bounded_page("done", 2, cur, 256, || Ok(None)).unwrap();
        let value: Value = serde_json::from_str(&last).unwrap();
        assert!(value["next"].is_null());
    }
}
