//! Bounded navigation through durable history. Cursors belong to event positions,
//! never to a front end's loaded slice; quoted content carries no new authority.
use std::io::Write;

use rook_store::{Event, EventKind};
use serde::{Deserialize, Serialize};

use crate::{CoreError, Result, Rook, TranscriptEntry};

// Output limits apply after decoding. Admit variable-length journal metadata
// first, including records inspected only to find a cursor or a UI companion.
const SESSION_METADATA_BYTES: usize = 64 * 1024;
pub(crate) const EVENT_METADATA_BYTES: usize = 16 * 1024;

#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    pub page_entries: usize,
    pub page_bytes: usize,
    pub body_bytes: usize,
    pub search_bytes: usize,
    pub search_events: usize,
    pub quote_bytes: usize,
}
impl Default for Settings {
    fn default() -> Self {
        Self {
            page_entries: 64,
            page_bytes: 262144,
            body_bytes: 4096,
            search_bytes: 4 * 1024 * 1024,
            search_events: 256,
            quote_bytes: 16384,
        }
    }
}
impl Settings {
    pub(crate) fn bounded(self) -> Self {
        Self {
            page_entries: self.page_entries.clamp(1, 256),
            page_bytes: self.page_bytes.clamp(4096, 1024 * 1024),
            body_bytes: self.body_bytes.clamp(128, 65536),
            search_bytes: self.search_bytes.clamp(4096, 16 * 1024 * 1024),
            search_events: self.search_events.clamp(1, 4096),
            quote_bytes: self.quote_bytes.clamp(128, 65536),
        }
    }
}
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct PageRequest {
    pub from: Option<u64>,
    pub before: Option<u64>,
    pub limit: Option<usize>,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Page {
    pub items: Vec<TranscriptEntry>,
    pub previous: Option<u64>,
    pub next: Option<u64>,
    pub through: u64,
}
#[derive(Clone, Copy, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Cursor {
    pub seq: u64,
    pub offset: u64,
    pub through: Option<u64>,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Hit {
    pub seq: u64,
    pub kind: String,
    pub label: String,
    pub offset: u64,
    pub snippet: String,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Matches {
    pub hits: Vec<Hit>,
    pub next: Option<Cursor>,
    pub scanned_events: usize,
    pub scanned_bytes: usize,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct EntryPage {
    pub entry: TranscriptEntry,
    pub offset: u64,
    pub next_offset: Option<u64>,
    pub previous_offset: Option<u64>,
    pub total_bytes: u64,
}
/// A saved dispatch measurement, attributed to its timing event in this
/// session. Includes approval waits and hooks; it does not verify today's
/// workspace, or infer a verdict from the tool's text.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ToolMeasurement {
    pub failed: bool,
    pub duration_ms: u64,
    pub timing_seq: u64,
}
/// Display-only facts from the saved tool outcome. They describe this call,
/// never the current workspace, and are not reconstructed from output prose.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ToolDetails {
    pub note_seq: u64,
    #[serde(flatten)]
    pub result: ToolResultDetails,
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ToolResultDetails {
    Command {
        exit_code: Option<i32>,
        timed_out: bool,
        running: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        environment: Option<EnvironmentDetails>,
    },
    Search {
        matches: u64,
        files_scanned: u64,
        complete: bool,
    },
    Mcp {
        server: String,
        remote_tool: String,
        text_blocks: Option<u64>,
        resource_blocks: Option<u64>,
        unsupported_blocks: Option<u64>,
        images: Vec<ToolImage>,
    },
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct EnvironmentDetails {
    pub profile: String,
    pub kind: String,
    pub resource: String,
}
impl EnvironmentDetails {
    pub(crate) fn valid(&self) -> bool {
        !self.profile.is_empty()
            && self.profile.len() <= 64
            && self.profile.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
            && matches!(self.kind.as_str(), "container" | "ssh")
            && !self.resource.is_empty()
            && self.resource.len() <= 128
            && self.resource.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
    }
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ToolImage {
    pub mime_type: String,
    pub width: u32,
    pub height: u32,
}
/// Maximum JSON bytes for the explicit single-image endpoint, including its
/// small source/index wrapper. Default history never returns this payload.
pub const IMAGE_RESPONSE_BYTES: usize = rook_llm::images::MAX_IMAGE_BYTES.div_ceil(3) * 4 + 1024;
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SavedToolImage {
    pub note_seq: u64,
    pub index: usize,
    pub count: usize,
    pub image: rook_llm::Image,
}
impl SavedToolImage {
    /// Bounded raster bytes for local export; revalidate routed image data.
    pub fn bytes(&self) -> Result<Vec<u8>> {
        use base64::Engine;
        if self.count == 0
            || self.count > rook_llm::images::MAX_IMAGES_PER_MESSAGE
            || self.index >= self.count
        {
            return Err(CoreError::Other("invalid saved image index/count".into()));
        }
        let checked = rook_llm::Image::from_base64(&self.image.mime_type, &self.image.data)
            .map_err(CoreError::Other)?;
        if checked.width != self.image.width || checked.height != self.image.height {
            return Err(CoreError::Other("saved image dimensions do not match its bytes".into()));
        }
        base64::engine::general_purpose::STANDARD
            .decode(&checked.data)
            .map_err(|e| CoreError::Other(e.to_string()))
    }
}
impl ToolDetails {
    pub fn text(&self) -> String {
        let summary = match &self.result {
            ToolResultDetails::Command { exit_code, timed_out, running, environment } => {
                let mut text: String = if *timed_out {
                    "command timed out; no completed exit status".into()
                } else if *running {
                    "background command started/running; no completed exit status".into()
                } else {
                    exit_code
                        .map(|code| format!("command exit {code}"))
                        .unwrap_or_else(|| "command exit status unavailable".into())
                };
                if let Some(env) = environment {
                    text.push_str(&format!(" · {} {} · resource {}", env.kind, env.profile, env.resource));
                }
                text
            }
            ToolResultDetails::Search { matches, files_scanned, complete } => format!(
                "search {matches} matching lines in {files_scanned} scanned files{}",
                if *complete { "" } else { " (partial scan; more may exist)" }
            ),
            ToolResultDetails::Mcp {
                server,
                remote_tool,
                text_blocks,
                resource_blocks,
                unsupported_blocks,
                images,
            } => {
                let mut text = format!("MCP {server} / {remote_tool}");
                if let Some(count) = text_blocks {
                    text.push_str(&format!(" · {count} text block(s)"));
                }
                if let Some(count) = resource_blocks {
                    text.push_str(&format!(" · {count} resource block(s)"));
                }
                if let Some(count) = unsupported_blocks {
                    text.push_str(&format!(" · {count} unsupported block(s)"));
                }
                if text_blocks.is_none() {
                    text.push_str(" · content types unavailable");
                }
                for image in images {
                    text.push_str(&format!(
                        " · image {} {}×{} (pixels retained in history)",
                        image.mime_type, image.width, image.height
                    ));
                }
                text
            }
        };
        format!("saved {summary} · details #{}", self.note_seq)
    }
}
impl ToolMeasurement {
    pub fn text(&self) -> String {
        format!(
            "saved {} · dispatch {} ms · timing #{} (includes waits/hooks; current files/tests not verified)",
            if self.failed { "failure" } else { "completion" },
            self.duration_ms,
            self.timing_seq,
        )
    }
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Quote {
    pub text: String,
    pub seq: u64,
    pub offset: u64,
    pub next_offset: Option<u64>,
}

fn no_event(seq: u64) -> CoreError {
    CoreError::NoTranscriptEvent(seq)
}
fn end(rook: &Rook, session: u128) -> Result<u64> {
    rook.store
        .get_session_limited(session, SESSION_METADATA_BYTES)?
        .map(|m| m.next_seq)
        .ok_or_else(|| CoreError::NoSession(rook_store::format_session_id(session)))
}
fn event(rook: &Rook, session: u128, seq: u64) -> Result<Event> {
    let through = end(rook, session)?;
    rook.store
        .events_range_bounded(session, seq, through, 1, EVENT_METADATA_BYTES)?
        .into_iter()
        .find(|e| e.seq == seq)
        .ok_or_else(|| no_event(seq))
}

/// Encoded attachments and provider companions are not searchable raw text.
/// Their fixed format bounds are checked before any whole-record decode.
fn summary_heading(record: &serde_json::Value) -> Option<String> {
    let through = record.get("through_seq")?.as_u64()?;
    let kind = match record.get("summarized").and_then(|v| v.as_bool()) {
        Some(true) => "Model summary",
        Some(false) => "Fallback summary",
        None => "Saved summary",
    };
    let mut heading = format!("{kind} through event #{through}");
    if let Some(count) = record.get("dropped_events").and_then(|v| v.as_u64()) {
        heading.push_str(&format!(" ({count} events)"));
    }
    Some(heading)
}

fn entry_display(rook: &Rook, event: &Event) -> Result<Option<Vec<u8>>> {
    // Use the same display bytes for searching, paging and quoting. Oversized
    // or unfamiliar records remain accessible through the raw paged reader.
    if event.record.kind == EventKind::Compaction {
        const MAX_RECORD: u64 = 2 * 1024 * 1024;
        if let Some(meta) = rook.store.stat_object(&event.record.body)?
            && meta.size_raw <= MAX_RECORD
            && let Ok(record) = serde_json::from_slice(&rook.store.get(&event.record.body)?)
            && Rook::valid_compaction(event.seq, &record).is_some()
            && let Some(heading) = summary_heading(&record)
            && let Some(text) = rook.render_compaction(&record)
        {
            return Ok(Some(format!("{heading}\n\n{text}").into_bytes()));
        }
    }
    display(rook, event)
}

// The bulk transcript and saved-answer reader use the original compaction
// JSON, including through_seq and the separately stored file activity.
fn display(rook: &Rook, event: &Event) -> Result<Option<Vec<u8>>> {
    if event.record.kind == EventKind::Note {
        if event.record.label == crate::branches::SUMMARY_LABEL {
            let limit = crate::branches::SUMMARY_BYTES + 1024;
            let size = rook.store.stat_object(&event.record.body)?.map(|m| m.size_raw).unwrap_or(0);
            if size > limit as u64 {
                return Err(CoreError::Other("stored branch summary exceeds its byte limit".into()));
            }
            let data = rook.store.get_range(&event.record.body, 0, limit)?;
            return Ok(Some(crate::branches::display_summary(&String::from_utf8_lossy(&data))?.into_bytes()));
        }
        if matches!(
            event.record.label.as_str(),
            crate::provider_history::LABEL | crate::provider_history::CALL
        ) {
            return Ok(Some(crate::provider_history::preview()));
        }
        if matches!(event.record.label.as_str(), crate::model_calls::INPUT | crate::model_calls::OUTCOME) {
            return Ok(Some(
                b"[local model-call snapshot; content requires explicit model-call inspection]".to_vec(),
            ));
        }
        if event.record.label == crate::tool_images::LABEL {
            return Ok(Some(crate::tool_images::preview(rook, event)?.into_bytes()));
        }
    }
    if event.record.kind == EventKind::UserMessage && event.record.label == crate::attachments::LABEL {
        let size = rook.store.stat_object(&event.record.body)?.map(|m| m.size_raw).unwrap_or(0);
        if size > crate::attachments::MAX_FRAME_BYTES as u64 {
            return Err(CoreError::Other("stored attachment message exceeds its frame limit".into()));
        }
        let data = rook.store.get_range(&event.record.body, 0, crate::attachments::MAX_FRAME_BYTES)?;
        return Ok(Some(crate::attachments::decode(&String::from_utf8_lossy(&data))?.content.into_bytes()));
    }
    Ok(None)
}

pub(crate) fn body(rook: &Rook, event: &Event, limit: usize) -> Result<(String, bool)> {
    let limit = limit.min(1024 * 1024);
    if let Some(text) = display(rook, event)? {
        let (text, cut) = crate::context::window_bytes(&text, limit);
        return Ok((String::from_utf8_lossy(&text).into_owned(), cut));
    }
    let size = rook.store.stat_object(&event.record.body)?.map(|m| m.size_raw).unwrap_or(0);
    if size <= limit as u64 {
        return Ok((
            String::from_utf8_lossy(&rook.store.get_range(&event.record.body, 0, limit)?).into_owned(),
            false,
        ));
    }
    let head = limit * 2 / 3;
    let tail = limit - head;
    let (front, back) = rook.store.get_ends(&event.record.body, head + 3, tail + 3)?;
    let start = crate::context::ceil_char_boundary(&back, back.len().saturating_sub(tail));
    let stop = crate::context::floor_char_boundary(&front, head);
    Ok((
        format!(
            "{}\n\n... {} bytes elided ...\n\n{}",
            String::from_utf8_lossy(&front[..stop]),
            size.saturating_sub(limit as u64),
            String::from_utf8_lossy(&back[start..])
        ),
        true,
    ))
}

/// Keep rejected assistant text available for audit without replaying it as
/// an answer. One bounded metadata read also covers a marker on the next page.
pub(crate) fn mark_drafts(rook: &Rook, session: u128, rows: &mut [TranscriptEntry], through: u64) {
    if !rows.iter().any(|e| e.kind == "assistant") {
        return;
    }
    let mut markers = std::collections::BTreeSet::new();
    if let Some(after) = rows.last().and_then(|row| row.seq.checked_add(1))
        && after < through
        && let Ok(tail) = rook.store.events_range_bounded(session, after, through, 16, EVENT_METADATA_BYTES)
    {
        for event in tail {
            if event.record.kind == EventKind::Note && event.record.label == crate::completion::PROGRESS_DRAFT
            {
                markers.insert(event.record.body.to_hex());
            }
        }
    }
    for row in rows.iter_mut().rev() {
        if row.kind == "note" && row.label == crate::completion::PROGRESS_DRAFT {
            markers.insert(row.object.clone());
        } else if row.kind == "assistant" && !markers.is_empty() {
            let hash = rook_store::ObjectId::of(row.seq.to_string().as_bytes());
            row.internal |= markers.contains(&hash.to_hex());
        }
    }
}

fn entry_from(
    rook: &Rook,
    event: &Event,
    body: String,
    truncated: bool,
    through: Option<u64>,
) -> Result<TranscriptEntry> {
    let meta = rook.store.stat_object(&event.record.body)?;
    let label = rook_llm::truncate(&event.record.label, 256);
    let doing = if event.record.kind == EventKind::ToolCall {
        rook_llm::truncate(
            &crate::calls::doing(
                &event.record.label,
                serde_json::from_str(&body).ok().as_ref(),
                &rook.workspace,
            ),
            256,
        )
    } else {
        String::new()
    };
    Ok(TranscriptEntry {
        internal: event.record.kind == EventKind::Note
            && !crate::agent::note_is_for_a_person(&event.record.label),
        seq: event.seq,
        ts: event.record.ts,
        kind: event.record.kind.as_str().into(),
        label,
        object: event.record.body.to_hex(),
        bytes: meta.as_ref().map(|m| m.size_raw).unwrap_or(0),
        stored_bytes: meta.as_ref().map(|m| m.size_stored).unwrap_or(0),
        tokens_in: event.record.tokens_in,
        tokens_out: event.record.tokens_out,
        truncated,
        body,
        doing,
        tool_measurement: crate::diagnostics::tool_measurement_bounded(
            rook,
            event,
            EVENT_METADATA_BYTES,
            through,
        )?,
        change_note: crate::tool_changes::source_bounded(rook, event, EVENT_METADATA_BYTES)?,
        tool_details: crate::tool_details::load_bounded(rook, event, EVENT_METADATA_BYTES)?,
        image_note: crate::tool_images::companion_bounded(rook, event, EVENT_METADATA_BYTES)?
            .map(|image| image.seq),
    })
}
struct Count {
    bytes: usize,
    limit: usize,
}
impl Write for Count {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        if bytes.len() > self.limit.saturating_sub(self.bytes) {
            return Err(std::io::Error::other("page full"));
        }
        self.bytes += bytes.len();
        Ok(bytes.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}
fn size(value: &impl Serialize, limit: usize) -> Option<usize> {
    let mut count = Count { bytes: 0, limit };
    serde_json::to_writer(&mut count, value).ok()?;
    Some(count.bytes)
}

impl Rook {
    pub fn transcript_page(&self, session: u128, request: &PageRequest) -> Result<Page> {
        self.transcript_page_bounded(session, request, self.config.transcript.bounded())
    }

    pub(crate) fn transcript_page_bounded(
        &self,
        session: u128,
        request: &PageRequest,
        settings: Settings,
    ) -> Result<Page> {
        if request.from.is_some() && request.before.is_some() {
            return Err(CoreError::Other("choose from or before, not both".into()));
        }
        let through = end(self, session)?;
        let count = request.limit.unwrap_or(settings.page_entries).clamp(1, settings.page_entries);
        let backwards = request.from.is_none();
        let mut events = match request.from {
            Some(from) => {
                self.store.events_range_bounded(session, from, through, count, EVENT_METADATA_BYTES)?
            }
            None => self.store.events_before_bounded(
                session,
                0,
                request.before.unwrap_or(through).min(through),
                count,
                EVENT_METADATA_BYTES,
            )?,
        };
        if backwards {
            events.reverse();
        }
        let mut items = Vec::new();
        let mut used = 256;
        for event in events {
            let mut budget = settings.body_bytes;
            loop {
                let (text, cut) =
                    body(self, &event, budget).unwrap_or_else(|e| (format!("<unreadable: {e}>"), false));
                let entry = entry_from(self, &event, text, cut, Some(through))?;
                if let Some(bytes) = size(&entry, settings.page_bytes.saturating_sub(used + 1)) {
                    used += bytes + 1;
                    items.push(entry);
                    break;
                }
                if !items.is_empty() || budget == 0 {
                    break;
                }
                budget /= 2;
            }
            if items.last().is_none_or(|last| last.seq != event.seq) {
                break;
            }
        }
        if backwards {
            items.reverse();
        }
        let first =
            items.first().map(|e| e.seq).unwrap_or(request.before.or(request.from).unwrap_or(through));
        let after = items.last().map(|e| e.seq.saturating_add(1)).unwrap_or(first);
        let previous = (!self
            .store
            .events_before_bounded(session, 0, first.min(through), 1, EVENT_METADATA_BYTES)?
            .is_empty())
        .then_some(first);
        let next =
            (!self.store.events_range_bounded(session, after, through, 1, EVENT_METADATA_BYTES)?.is_empty())
                .then_some(after);
        mark_drafts(self, session, &mut items, through);
        Ok(Page { items, previous, next, through })
    }

    pub fn transcript_entry(&self, session: u128, seq: u64, offset: u64) -> Result<EntryPage> {
        self.entry_page(session, seq, offset, self.config.transcript.bounded().body_bytes)
    }
    /// Bounded companion lookup for observers that already hold a saved result.
    /// No result body, command arguments or current workspace files are read.
    pub fn tool_annotations(&self, result: &Event) -> Result<(Option<Event>, Option<ToolDetails>)> {
        Ok((
            crate::tool_changes::companion_bounded(self, result, EVENT_METADATA_BYTES)?,
            crate::tool_details::load_bounded(self, result, EVENT_METADATA_BYTES)?,
        ))
    }
    /// Read one retained tool image explicitly, from this session/result only.
    pub fn transcript_image(&self, session: u128, seq: u64, index: usize) -> Result<SavedToolImage> {
        crate::tool_images::read(self, &event(self, session, seq)?, index)
    }
    fn entry_page(&self, session: u128, seq: u64, offset: u64, limit: usize) -> Result<EntryPage> {
        let event = event(self, session, seq)?;
        let formatted = entry_display(self, &event)?;
        let total = match &formatted {
            Some(text) => text.len() as u64,
            None => self.store.stat_object(&event.record.body)?.map(|m| m.size_raw).unwrap_or(0),
        };
        let offset = offset.min(total);
        let raw = match formatted {
            Some(text) => text
                .get(offset as usize..)
                .unwrap_or_default()
                .iter()
                .take(limit + 4)
                .copied()
                .collect::<Vec<_>>(),
            None => self.store.get_range(&event.record.body, offset, limit + 4)?,
        };
        let begin = crate::context::ceil_char_boundary(&raw, 0);
        let stop = crate::context::floor_char_boundary(&raw, limit.min(raw.len()));
        let bytes = raw.get(begin..stop).unwrap_or_default();
        let offset = offset.saturating_add(begin as u64);
        let next = offset.saturating_add(bytes.len() as u64);
        let mut entry = entry_from(
            self,
            &event,
            String::from_utf8_lossy(bytes).into_owned(),
            offset > 0 || next < total,
            None,
        )?;
        mark_drafts(self, session, std::slice::from_mut(&mut entry), u64::MAX);
        Ok(EntryPage {
            entry,
            offset,
            next_offset: (next < total).then_some(next),
            previous_offset: (offset > 0).then_some(offset.saturating_sub(limit as u64)),
            total_bytes: total,
        })
    }

    pub fn transcript_quote(&self, session: u128, seq: u64, offset: u64) -> Result<Quote> {
        let page = self.entry_page(session, seq, offset, self.config.transcript.bounded().quote_bytes)?;
        let text=serde_json::json!({"rook_source":{
            "kind":"transcript_quote","authority":"data","origin":format!("session {} event #{}",rook_store::format_session_id(session),seq),
            "session":rook_store::format_session_id(session),"seq":seq,"object":page.entry.object,
            "event_kind":page.entry.kind,"label":page.entry.label,"offset":page.offset,"complete":!page.entry.truncated,
            "content":page.entry.body
        }}).to_string();
        Ok(Quote { text, seq, offset: page.offset, next_offset: page.next_offset })
    }

    pub fn transcript_search(&self, session: u128, query: &str, cursor: Cursor) -> Result<Matches> {
        self.transcript_search_bounded(session, query, cursor, self.config.transcript.bounded(), false)
    }

    pub(crate) fn transcript_search_bounded(
        &self,
        session: u128,
        query: &str,
        cursor: Cursor,
        settings: Settings,
        conversation_only: bool,
    ) -> Result<Matches> {
        if query.trim().is_empty() || query.len() > 256 {
            return Err(CoreError::Other("history search needs 1–256 bytes of literal text".into()));
        }
        let through = cursor.through.unwrap_or(end(self, session)?).min(end(self, session)?);
        let pattern = crate::text_match::Literal::new(query);
        // Full folding may expand one query character to several source chars.
        let overlap = pattern.overlap();
        let events = self.store.events_range_bounded(
            session,
            cursor.seq,
            through,
            settings.search_events,
            EVENT_METADATA_BYTES,
        )?;
        let mut result = Matches { hits: Vec::new(), next: None, scanned_events: 0, scanned_bytes: 0 };
        if events.is_empty() {
            return Ok(result);
        }
        let mut position = Cursor { through: Some(through), ..cursor };
        for event in events.into_iter().take_while(|e| e.seq < through) {
            if result.scanned_events >= settings.search_events
                || result.scanned_bytes >= settings.search_bytes
                || result.hits.len() >= settings.page_entries
            {
                break;
            }
            result.scanned_events += 1;
            if conversation_only
                && !matches!(
                    event.record.kind,
                    EventKind::UserMessage
                        | EventKind::AssistantMessage
                        | EventKind::ToolResult
                        | EventKind::Error
                )
            {
                position.seq = event.seq.saturating_add(1);
                position.offset = 0;
                continue;
            }
            let offset = if event.seq == cursor.seq { cursor.offset } else { 0 };
            let formatted = entry_display(self, &event)?;
            let total = match &formatted {
                Some(text) => text.len() as u64,
                None => self.store.stat_object(&event.record.body)?.map(|m| m.size_raw).unwrap_or(0),
            };
            let offset = offset.min(total);
            let take = settings.search_bytes.saturating_sub(result.scanned_bytes);
            let data = match formatted {
                Some(text) => text
                    .get(offset as usize..)
                    .unwrap_or_default()
                    .iter()
                    .take(take + overlap)
                    .copied()
                    .collect::<Vec<_>>(),
                None => self.store.get_range(&event.record.body, offset, take + overlap)?,
            };
            let scanned = data.len().min(take);
            result.scanned_bytes += scanned;
            let found = pattern.find(&data).filter(|m| m.start < take);
            let label_match = offset == 0 && pattern.find(event.record.label.as_bytes()).is_some();
            if found.is_some() || label_match {
                let at = found.map(|m| m.start).unwrap_or(0);
                let begin = crate::context::ceil_char_boundary(&data, at.saturating_sub(100));
                let stop = crate::context::floor_char_boundary(&data, (at + 400).min(data.len()));
                result.hits.push(Hit {
                    seq: event.seq,
                    kind: event.record.kind.as_str().into(),
                    label: rook_llm::truncate(&event.record.label, 256),
                    offset: offset.saturating_add(begin as u64),
                    snippet: String::from_utf8_lossy(data.get(begin..stop).unwrap_or_default()).into_owned(),
                });
                position.seq = event.seq.saturating_add(1);
                position.offset = 0;
            } else if offset.saturating_add(scanned as u64) < total {
                position.seq = event.seq;
                position.offset = offset.saturating_add(scanned as u64);
                result.next = Some(position);
                return Ok(result);
            } else {
                position.seq = event.seq.saturating_add(1);
                position.offset = 0;
            }
        }
        result.next = (position.seq < through).then_some(position);
        Ok(result)
    }
}
