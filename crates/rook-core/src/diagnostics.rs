//! Local, bounded support reports. Conversation payloads are excluded by default.
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock};

use rook_store::{EventKind, Kind, NewEvent, Store};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::{CoreError, Result, Rook};

pub(crate) const TIMING_LABEL: &str = "rook:timing:v1";
const MAX_REPORT: usize = 1024 * 1024;
const MAX_TIMING: u64 = 1024;
/// Per-session raw metadata admission for support readers, including API routing.
pub const MAX_SESSION_METADATA: usize = 64 * 1024;
const MAX_EVENT_METADATA: usize = 4096;

#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Phase {
    ModelRequest,
    CheckRequest,
    CompactionRequest,
    ToolDispatch,
    AcpRequest,
}
#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Status {
    Completed,
    Failed,
    Cancelled,
}
#[derive(Debug, Serialize, Deserialize)]
struct Timing {
    phase: Phase,
    status: Status,
    duration_ms: u64,
    result_seq: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    trace: Option<rook_llm::TraceContext>,
}
impl Timing {
    fn valid(&self) -> bool {
        self.trace.as_ref().is_none_or(|trace| {
            rook_llm::TraceContext::bounded(&trace.trace_id, &trace.span_id, trace.parent_span_id.as_deref())
                .is_some()
        })
    }
}

/// Cancellation drops the future before ordinary completion code can run.
/// A drop receipt says cancelled, never that the operation itself was undone.
pub(crate) struct Timer {
    store: Arc<Store>,
    session: u128,
    phase: Phase,
    started: tokio::time::Instant,
    finished: bool,
    trace: Option<rook_llm::TraceContext>,
}
impl Timer {
    pub(crate) fn start(rook: &Rook, session: u128, phase: Phase) -> Self {
        Self {
            store: rook.store.clone(),
            session,
            phase,
            started: tokio::time::Instant::now(),
            finished: false,
            trace: crate::correlation::operation(
                &rook.store,
                session,
                &rook_store::format_session_id(rook_store::new_session_id()),
            ),
        }
    }
    pub(crate) fn trace(&self) -> Option<rook_llm::TraceContext> {
        self.trace.clone()
    }
    pub(crate) fn finish(&mut self, status: Status, result_seq: Option<u64>) {
        if self.finished {
            return;
        }
        self.finished = true;
        let sample = Timing {
            phase: self.phase,
            status,
            duration_ms: self.started.elapsed().as_millis().min(u64::MAX as u128) as u64,
            result_seq,
            trace: self.trace.clone(),
        };
        if let Ok(body) = serde_json::to_vec(&sample)
            && let Err(error) = self.store.append_event(
                self.session,
                NewEvent::new(EventKind::Note, Kind::Message, &body).label(TIMING_LABEL),
            )
        {
            tracing::warn!("timing could not be recorded: {error}");
        }
    }
}
impl Drop for Timer {
    fn drop(&mut self) {
        self.finish(Status::Cancelled, None);
    }
}

pub(crate) const DISPATCH_LOOKAHEAD: usize = 16;

/// Decode an already scanned timing record. Never derive a dispatch
/// status from tool output or include trace data in model evidence.
pub(crate) fn dispatch_sample(
    rook: &Rook,
    event: &rook_store::Event,
) -> Result<Option<(u64, crate::transcript::ToolMeasurement)>> {
    stored_dispatch_sample(&rook.store, event)
}

pub(crate) fn stored_dispatch_sample(
    store: &Store,
    event: &rook_store::Event,
) -> Result<Option<(u64, crate::transcript::ToolMeasurement)>> {
    if event.record.kind != EventKind::Note || event.record.label != TIMING_LABEL {
        return Ok(None);
    }
    let Some(meta) = store.stat_object(&event.record.body)? else { return Ok(None) };
    if meta.size_raw > MAX_TIMING || meta.size_stored > MAX_TIMING * 2 {
        return Ok(None);
    }
    let bytes = store.get_range(&event.record.body, 0, MAX_TIMING as usize)?;
    let Ok(sample) = serde_json::from_slice::<Timing>(&bytes) else { return Ok(None) };
    let Some(seq) = sample.result_seq else { return Ok(None) };
    if !sample.valid()
        || !matches!(sample.phase, Phase::ToolDispatch)
        || seq >= event.seq
        || event.seq - seq > DISPATCH_LOOKAHEAD as u64
    {
        return Ok(None);
    }
    let failed = match sample.status {
        Status::Completed => false,
        Status::Failed => true,
        Status::Cancelled => return Ok(None),
    };
    Ok(Some((
        seq,
        crate::transcript::ToolMeasurement { failed, duration_ms: sample.duration_ms, timing_seq: event.seq },
    )))
}

/// Read existing v1 timing notes without another storage format or index.
/// Concurrent input receipts can appear between the result and its timing;
/// inspect at most sixteen following records, and match the exact result seq.
/// Missing, malformed, cancelled or out-of-window measurements stay unknown.
pub(crate) fn tool_measurement(
    rook: &Rook,
    result: &rook_store::Event,
) -> Result<Option<crate::transcript::ToolMeasurement>> {
    tool_measurement_bounded(rook, result, usize::MAX, None)
}

pub(crate) fn tool_measurement_bounded(
    rook: &Rook,
    result: &rook_store::Event,
    metadata_bytes: usize,
    before: Option<u64>,
) -> Result<Option<crate::transcript::ToolMeasurement>> {
    if result.record.kind != EventKind::ToolResult {
        return Ok(None);
    }
    let Some(from) = result.seq.checked_add(1) else { return Ok(None) };
    let events = match before {
        Some(before) => rook.store.events_range_bounded(
            result.session,
            from,
            before,
            DISPATCH_LOOKAHEAD,
            metadata_bytes,
        )?,
        None => rook.store.events_bounded(result.session, from, DISPATCH_LOOKAHEAD, metadata_bytes)?,
    };
    for event in events {
        if let Some((seq, measurement)) = dispatch_sample(rook, &event)?
            && seq == result.seq
        {
            return Ok(Some(measurement));
        }
    }
    Ok(None)
}

#[derive(Debug, Serialize, Deserialize)]
pub struct Report {
    pub version: u32,
    pub agent_version: String,
    pub platform: String,
    pub architecture: String,
    pub generated_at: i64,
    pub session: Value,
    pub execution: Value,
    pub settings: Value,
    pub events: Vec<Value>,
    pub timings: Vec<Value>,
    #[serde(default)]
    pub traces: Vec<Value>,
    pub logs: Vec<Value>,
    pub notices: Vec<String>,
    #[serde(default)]
    pub activity: Option<rook_proto::activity::Snapshot>,
    #[serde(default)]
    pub runtime: Option<crate::runtime_diagnostics::Snapshot>,
}

impl Report {
    /// Also used before serving over HTTP: escaping must not bypass the cap.
    pub fn json(&self) -> Result<String> {
        struct Bounded(Vec<u8>);
        impl Write for Bounded {
            fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
                if bytes.len() > MAX_REPORT.saturating_sub(self.0.len()) {
                    return Err(std::io::Error::other(
                        "diagnostic report exceeds 1 MiB; reduce telemetry.diagnostic_events or telemetry.diagnostic_log_bytes",
                    ));
                }
                self.0.extend_from_slice(bytes);
                Ok(bytes.len())
            }
            fn flush(&mut self) -> std::io::Result<()> {
                Ok(())
            }
        }
        let mut writer = Bounded(Vec::new());
        serde_json::to_writer_pretty(&mut writer, self)?;
        String::from_utf8(writer.0).map_err(|e| CoreError::Other(e.to_string()))
    }

    /// Export is explicit and never overwrites an existing file or symlink.
    pub fn save(&self, path: &Path) -> Result<PathBuf> {
        let body = self.json()?;
        let parent = path.parent().filter(|p| !p.as_os_str().is_empty()).unwrap_or(Path::new("."));
        let mut temporary = tempfile::NamedTempFile::new_in(parent)
            .map_err(|source| CoreError::Io { path: path.into(), source })?;
        temporary
            .write_all(body.as_bytes())
            .and_then(|_| temporary.as_file().sync_all())
            .map_err(|source| CoreError::Io { path: path.into(), source })?;
        temporary
            .persist_noclobber(path)
            .map_err(|error| CoreError::Io { path: path.into(), source: error.error })?;
        Ok(path.into())
    }
}

impl Rook {
    /// Safe fields are selected explicitly; session titles, prompts, model URLs,
    /// configuration secrets and tool arguments never enter the default report.
    pub fn diagnostics(&self, session: u128, include_logs: bool) -> Result<Report> {
        let meta = self
            .store
            .get_session_limited(session, MAX_SESSION_METADATA)?
            .ok_or_else(|| CoreError::NoSession(rook_store::format_session_id(session)))?;
        let limit = self.config.telemetry.diagnostic_events.clamp(1, 2048);
        let from = meta.next_seq.saturating_sub(limit as u64);
        let mut report = Report {
            version: 1,
            agent_version: crate::AGENT_VERSION.into(),
            platform: std::env::consts::OS.into(),
            architecture: std::env::consts::ARCH.into(),
            generated_at: rook_store::now_unix(),
            session: json!({"id":rook_store::format_session_id(session), "created_at":meta.created_at,
                "updated_at":meta.updated_at,"events":meta.event_count,"next_seq":meta.next_seq,
                "tokens_in":meta.tokens_in,"tokens_out":meta.tokens_out,"tail_from":from}),
            execution: Value::Null,
            settings: json!({"context_window_override":self.config.agent.context_window,
                "compact_at":self.config.agent.compact_at,"max_steps":self.config.agent.max_steps,
                "stream_idle_timeout_secs":self.config.agent.stream_idle().as_secs()}),
            events: Vec::new(),
            timings: Vec::new(),
            traces: Vec::new(),
            logs: Vec::new(),
            notices: Vec::new(),
            activity: None,
            runtime: crate::runtime_diagnostics::snapshot(),
        };
        match crate::activity::load(&self.store, session) {
            Ok(state) => report.activity = state,
            Err(_) => report.notices.push("activity observation could not be read".into()),
        }
        report.session["trace"] = serde_json::to_value(crate::correlation::session_bounded(
            &self.store,
            session,
            MAX_SESSION_METADATA,
        ))?;
        if report.session["trace"].is_null() {
            report.notices.push(
                "session ancestry is missing, cyclic, exceeds 64 levels or has oversized metadata; correlation is unavailable".into(),
            );
        }
        report.settings["propagate_trace"] = json!(self.config.telemetry.propagate_trace);
        match crate::execution::diagnostic_state(&self.store, session) {
            Ok(state) => report.execution = state,
            Err(_) => report.notices.push("execution receipt could not be read".into()),
        }
        if from > 0 {
            report.notices.push("only the bounded recent event tail is included".into());
        }
        let (events, omitted) = event_tail(&self.store, session, from, meta.next_seq, limit)?;
        if omitted {
            report.notices.push(
                "some event metadata is oversized or unreadable; those tail records are omitted".into(),
            );
        }
        for event in events {
            let size = self.store.stat_object(&event.record.body)?.map(|m| m.size_raw).unwrap_or(0);
            report.events.push(json!({"seq":event.seq,"at":event.record.ts,
                "kind":event.record.kind.as_str(),"bytes":size}));
            if event.record.kind == EventKind::Note && event.record.label == crate::model_attempt::LABEL {
                let attempt = if size <= crate::model_route::MAX_BYTES as u64 {
                    self.store
                        .get(&event.record.body)
                        .ok()
                        .and_then(|body| crate::model_attempt::Record::read(&body).ok())
                } else {
                    None
                };
                if let Some(attempt) = attempt {
                    let mut row = json!({"seq":event.seq,"at":event.record.ts,
                        "attempt_id":attempt.id,"purpose":attempt.purpose,"state":attempt.state,
                        "trace":attempt.trace,"provider_request_ids":attempt.provider_request_ids});
                    if let Some(shape) = attempt.request_shape {
                        row["request_shape"] = json!(shape);
                    }
                    if let Some(wire) = attempt.wire_request {
                        row["wire_request"] = json!(wire);
                    }
                    if let Some(usage) = attempt.observed_usage {
                        row["observed_usage"] = json!(usage);
                    }
                    report.traces.push(row);
                } else if !report.notices.iter().any(|n| n == "some correlation records could not be read") {
                    report.notices.push("some correlation records could not be read".into());
                }
            }
            if event.record.kind == EventKind::Note && event.record.label == TIMING_LABEL {
                let sample = if size <= MAX_TIMING {
                    self.store
                        .get(&event.record.body)
                        .ok()
                        .and_then(|bytes| serde_json::from_slice::<Timing>(&bytes).ok())
                        .filter(Timing::valid)
                } else {
                    None
                };
                if let Some(sample) = sample {
                    report.timings.push(json!({"seq":event.seq,"at":event.record.ts,"measurement":sample}));
                } else if !report.notices.iter().any(|n| n == "some timing records could not be read") {
                    report.notices.push("some timing records could not be read".into());
                }
            }
        }
        if report.timings.is_empty() {
            report.notices.push("no measured timings in the selected tail".into());
        }
        if include_logs {
            report.notices.push("log tails are redacted heuristically and can contain private application text; inspect before sharing".into());
            let cap = self.config.telemetry.diagnostic_log_bytes.min(64 * 1024);
            for name in ["rook.log", crate::telemetry::PANICS] {
                report.logs.push(log_tail(&crate::paths::logs_dir(), name, cap, Path::new(&meta.workspace)));
            }
        }
        report.json()?;
        Ok(report)
    }
}

/// Keep the normal tail read to one transaction. Oversized/corrupt metadata is
/// exceptional: inspect exact captured slots independently to preserve readable
/// neighbors without decoding the refused record or admitting future appends.
fn event_tail(
    store: &Store,
    session: u128,
    from: u64,
    before: u64,
    limit: usize,
) -> Result<(Vec<rook_store::Event>, bool)> {
    match store.events_range_bounded(session, from, before, limit, MAX_EVENT_METADATA) {
        Ok(events) => return Ok((events, false)),
        Err(rook_store::StoreError::Encoding(_)) => {}
        Err(error) => return Err(error.into()),
    }
    let mut events = Vec::new();
    let mut omitted = false;
    for seq in (from..before).take(limit) {
        match store.events_range_bounded(session, seq, seq + 1, 1, MAX_EVENT_METADATA) {
            Ok(mut admitted) => events.append(&mut admitted),
            Err(rook_store::StoreError::Encoding(_)) => omitted = true,
            Err(error) => return Err(error.into()),
        }
    }
    Ok((events, omitted))
}

fn log_tail(root: &Path, name: &str, cap: usize, workspace: &Path) -> Value {
    let read = || -> std::io::Result<(String, usize, bool)> {
        let mut file = rook_contain::files::open(root, Path::new(name))?;
        let meta = file.metadata()?;
        if !meta.is_file() {
            return Err(std::io::Error::other("not a regular file"));
        }
        let from = meta.len().saturating_sub(cap as u64);
        file.seek(SeekFrom::Start(from))?;
        let mut bytes = Vec::new();
        file.take(cap as u64).read_to_end(&mut bytes)?;
        let read = bytes.len();
        let start =
            if from > 0 { bytes.iter().position(|b| *b == b'\n').map_or(bytes.len(), |n| n + 1) } else { 0 };
        Ok((redact(&String::from_utf8_lossy(&bytes[start..]), workspace), read, from > 0))
    };
    match read() {
        Ok((text, bytes, truncated)) => {
            json!({"name":name,"text":text,"bytes_read":bytes,"truncated":truncated})
        }
        Err(_) => json!({"name":name,"unavailable":true}),
    }
}

fn redact(text: &str, workspace: &Path) -> String {
    static FIELDS: LazyLock<regex::Regex> = LazyLock::new(|| {
        regex::Regex::new(
        r#"(?im)((?:[a-z0-9_-]*(?:token|secret|password|api[_-]?key)|authorization)["']?\s*[:=]\s*)(?:"(?:\\.|[^"\\])*"|'[^']*'|[^\r\n,;}]+)"#).expect("built-in diagnostic redaction pattern is valid")
    });
    static TOKENS: LazyLock<regex::Regex> = LazyLock::new(|| {
        regex::Regex::new(r"(?i)\b(?:bearer\s+[^\s\x22',;}]+|(?:sk-|gh[pousr]_|github_pat_)[a-z0-9_-]+)")
            .expect("built-in diagnostic redaction pattern is valid")
    });
    static URLS: LazyLock<regex::Regex> = LazyLock::new(|| {
        regex::Regex::new(r#"(?i)\b(?:https?|socks5h?)://[^\s"'<>]+"#)
            .expect("built-in diagnostic redaction pattern is valid")
    });
    let text = FIELDS.replace_all(text, "${1}<redacted>");
    let text = TOKENS.replace_all(&text, "<redacted>");
    let mut text = URLS.replace_all(&text, "<url>").into_owned();
    for path in [workspace.to_path_buf(), crate::paths::home(), crate::paths::user_home()] {
        let raw = path.to_string_lossy();
        if raw.len() > 1 {
            text = text
                .replace(raw.as_ref(), "<local-path>")
                .replace(&raw.replace('\\', "\\\\"), "<local-path>");
        }
    }
    text
}

#[cfg(test)]
mod frozen_measurement_tests {
    use super::*;

    #[test]
    fn a_page_measurement_cannot_admit_future_notes_outside_its_captured_head() {
        let dir = tempfile::tempdir().unwrap();
        let rook = Rook::from_parts(
            Store::open(dir.path().join("store")).unwrap(),
            crate::Config::default(),
            rook_skills::Environment::bare("test", "test", "test"),
            rook_skills::SkillIndex::default(),
            dir.path().into(),
        );
        let session = rook.start_session("frozen measurement").unwrap();
        let seq = rook.log(session, EventKind::ToolResult, "run_command", "saved result").unwrap();
        let first_head = rook.store.get_session(session).unwrap().unwrap().next_seq;
        let timing_seq = rook
            .log(
                session,
                EventKind::Note,
                TIMING_LABEL,
                &format!(
                    r#"{{"phase":"tool_dispatch","status":"completed","duration_ms":42,"result_seq":{seq}}}"#
                ),
            )
            .unwrap();
        let measured_head = rook.store.get_session(session).unwrap().unwrap().next_seq;
        rook.log(session, EventKind::Note, &"x".repeat(20 * 1024), "later unrelated note").unwrap();
        let event = rook.store.events(session, seq, 1).unwrap().remove(0);
        assert_eq!(tool_measurement_bounded(&rook, &event, 16 * 1024, Some(first_head)).unwrap(), None);
        let expected = crate::transcript::ToolMeasurement { failed: false, duration_ms: 42, timing_seq };
        assert_eq!(
            tool_measurement_bounded(&rook, &event, 16 * 1024, Some(measured_head)).unwrap(),
            Some(expected)
        );
        assert!(tool_measurement_bounded(&rook, &event, 16 * 1024, None).is_err());
        assert_eq!(tool_measurement(&rook, &event).unwrap(), Some(expected));
    }
}
