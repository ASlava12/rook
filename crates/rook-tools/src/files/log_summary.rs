//! Project logs. Export only event fields or aggregates, never message bodies.
use crate::{Result, ToolContext, ToolOutcome};
use chrono::{DateTime, TimeDelta, Utc};
use regex::Regex;
use std::{collections::BTreeMap, path::Path, sync::LazyLock, time::SystemTime};

pub(super) async fn read(ctx: &ToolContext, path: &Path) -> Result<ToolOutcome> {
    let source = ctx.read_text_limited(path, 8 * 1024 * 1024).await?;
    let limit = ctx.max_output_bytes;
    tokio::task::spawn_blocking(move || match aggregate(&source, SystemTime::now().into(), limit) {
        Ok(body) => ToolOutcome::ok(body),
        Err(message) => ToolOutcome::error(message),
    })
    .await
    .map_err(|_| crate::ToolError::Denied("Log aggregation interrupted".into()))
}

const FORMAT: &str = "Unsupported log. Expected zoned timestamp LEVEL CODE, JSON Lines or key=value fields (timestamp, level, optional code). No summary available.";

/// Only this exact format error is eligible for another read. Permission,
/// size, output and transport errors must never trigger the text parser.
pub fn unsupported_log(message: &str) -> bool {
    message == FORMAT
}

const TEXT_ERROR: &str = "Cannot identify every log event or trace. No partial data returned.";
const TOO_LARGE: &str = "Log evidence exceeds the output budget. No partial data returned.";

static TIME: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)\b\d{4}-\d\d-\d\d[T ]\d\d:\d\d:\d\d(?:[.,]\d{1,9})?(?:Z|[+-]\d\d:?\d\d)\b").unwrap()
});

// No implicit local zone. Keep the original label even for offset formats.
fn instant(stamp: &str) -> Option<DateTime<Utc>> {
    if !stamp.is_ascii() || stamp.len() > 35 || !TIME.find(stamp).is_some_and(|m| m.as_str() == stamp) {
        return None;
    }
    if let Ok(at) = DateTime::parse_from_rfc3339(stamp) {
        return Some(at.to_utc());
    }
    let normalized = stamp.replace(',', ".").replace(' ', "T");
    DateTime::parse_from_str(&normalized, "%Y-%m-%dT%H:%M:%S%.f%z")
        .or_else(|_| DateTime::parse_from_rfc3339(&normalized))
        .ok()
        .map(|at| at.to_utc())
}

#[derive(Default, PartialEq, Eq)]
enum Trace {
    #[default]
    None,
    Error,
    Java,
    PythonHeader,
    PythonFrame,
    PythonSource,
}

impl Trace {
    fn incomplete(&self) -> bool {
        matches!(self, Self::PythonHeader | Self::PythonFrame | Self::PythonSource)
    }

    fn continuation(&mut self, line: &str) -> bool {
        static JAVA_FRAME: LazyLock<Regex> =
            LazyLock::new(|| Regex::new(r"^\s+at [\w.$/<>\-]+\([^()\r\n]+\)$").unwrap());
        static JAVA_CAUSE: LazyLock<Regex> = LazyLock::new(|| {
            Regex::new(r"^(?:(?:Caused by|Suppressed): )?(?:[\w$]+\.)*[\w$]+(?:Exception|Error)(?::.*)?$")
                .unwrap()
        });
        static PY_FILE: LazyLock<Regex> =
            LazyLock::new(|| Regex::new(r#"^\s+File "[^"]+", line [0-9]+(?:, in .+)?$"#).unwrap());
        static PY_END: LazyLock<Regex> = LazyLock::new(|| {
            Regex::new(r"^(?:\w+\.)*\w*(?:Error|Exception|Interrupt|Exit)(?::.*)?$").unwrap()
        });
        if *self == Self::None || TIME.is_match(line) {
            return false;
        }
        let text = line.trim();
        if self.incomplete() {
            if PY_FILE.is_match(line) {
                *self = Self::PythonFrame;
            } else if *self != Self::PythonHeader && PY_END.is_match(line) {
                *self = Self::None;
            } else if *self == Self::PythonFrame && line.starts_with("    ") {
                *self = Self::PythonSource;
            } else {
                return *self == Self::PythonSource
                    && text.contains('^')
                    && text.bytes().all(|b| matches!(b, b'~' | b'^' | b' '));
            }
        } else if *self == Self::Error && text == "Traceback (most recent call last):" {
            *self = Self::PythonHeader;
        } else if JAVA_FRAME.is_match(line) || JAVA_CAUSE.is_match(text) {
            *self = Self::Java;
        } else {
            return *self == Self::Java
                && text
                    .strip_prefix("... ")
                    .and_then(|r| r.strip_suffix(" more"))
                    .is_some_and(|n| n.parse::<u32>().is_ok());
        }
        true
    }
}

// Prose records carry the timestamp and severity at variable positions.
// Avoid guessing codes from prose, URL fragments, assignment values or emails.
fn text_event(line: &str) -> Option<Entry> {
    static LEVEL: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(concat!(
            r"(?i)\b(?:error|fatal|critical|trace|debug|info|warn|warning|",
            r"ошибка|критическая|предупреждение)\b"
        ))
        .unwrap()
    });
    static CODE: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"^(?:[A-Z]{1,24}[_-][A-Za-z0-9_-]+|[A-Z]{1,16}[0-9][A-Za-z0-9_-]*|[0-9]{3,6})$").unwrap()
    });
    if line.starts_with('{')
        || line.starts_with('[') && line.contains("\":")
        || line.split_whitespace().next()?.contains('=')
    {
        return None;
    }
    let mut times = TIME.find_iter(line);
    let stamp = times.next()?.as_str();
    if times.next().is_some() {
        return None;
    }
    let mut levels = LEVEL.find_iter(line);
    let found = levels.next()?;
    if levels.next().is_some() || line[..found.start()].ends_with(['=', '"', '\'', '/', '@']) {
        return None;
    }
    let level = match found.as_str().to_lowercase().as_str() {
        "ошибка" => "ERROR".to_owned(),
        "критическая" => "CRITICAL".to_owned(),
        "предупреждение" => "WARN".to_owned(),
        s => s.to_ascii_uppercase(),
    };
    let code = if matches!(level.as_str(), "ERROR" | "FATAL" | "CRITICAL") {
        let before = line[..found.start()].split_whitespace().next_back().unwrap_or("").to_lowercase();
        if ["no", "not", "without", "без", "не"].contains(&before.as_str()) {
            return None;
        }
        let tail = line[found.end()..].trim();
        if tail.is_empty() || tail.starts_with(": ") || tail.starts_with("- ") {
            return Some(Entry { timestamp: stamp.into(), level, code: None });
        }
        let mut words =
            line[found.end()..].trim_start_matches([' ', '\t', ':', '=', ']', '-']).split_whitespace();
        let mut token = words.next()?;
        if matches!(token.to_ascii_lowercase().trim_end_matches(':'), "code" | "код") {
            token = words.next()?;
        }
        let code = token.trim_matches(['[', ']', '(', ')']).trim_end_matches(['.', ':', ',', ';']);
        if code.len() > 64 || !CODE.is_match(code) {
            return None;
        }
        Some(code.to_owned())
    } else {
        None
    };
    Some(Entry { timestamp: stamp.into(), level, code })
}

// Keep one row per distinct code. Large runs of identical errors must not
// exhaust the result budget or make a partial report appear complete.
#[derive(serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct Evidence {
    lines: usize,
    errors: Vec<(Option<String>, usize, String)>,
}

fn project(text: &str, budget: usize) -> std::result::Result<String, &'static str> {
    let events = collect(text, SystemTime::now().into(), text_event)
        .map_err(|why| if why == FORMAT { TEXT_ERROR } else { why })?;
    if events.lines == 0 {
        return Err(TEXT_ERROR);
    }
    let body = serde_json::to_string(&events).map_err(|_| TEXT_ERROR)?;
    if body.len() > budget || render(events, budget).is_err() {
        return Err(TOO_LARGE);
    }
    Ok(body)
}

pub(super) async fn events(ctx: &ToolContext, path: &Path) -> Result<ToolOutcome> {
    let source = ctx.read_text_limited(path, 8 * 1024 * 1024).await?;
    let limit = ctx.max_output_bytes.min(16384);
    tokio::task::spawn_blocking(move || match project(&source, limit) {
        Ok(body) => ToolOutcome::ok(body),
        Err(message) => ToolOutcome::error(message),
    })
    .await
    .map_err(|_| crate::ToolError::Denied("Log reading interrupted".into()))
}

pub fn summarize_log_events(body: &str) -> Option<String> {
    if body.len() > 16384 {
        return None;
    }
    let events: Evidence = serde_json::from_str(body).ok()?;
    if !(1..=8 * 1024 * 1024).contains(&events.lines) || events.errors.len() > 1024 {
        return None;
    }
    let mut remaining = events.lines;
    let mut previous = None;
    for (code, count, time) in &events.errors {
        if *count == 0
            || code.as_deref().is_some_and(|s| !valid_code(s))
            || previous.is_some_and(|prior| code <= prior)
            || instant(time).is_none()
        {
            return None;
        }
        remaining = remaining.checked_sub(*count)?;
        previous = Some(code);
    }
    render(events, 16384).ok()
}

// Serde rejects duplicate known fields, including conflicting aliases.
#[derive(serde::Deserialize, Default)]
struct Entry {
    #[serde(alias = "ts", alias = "time", alias = "@timestamp")]
    timestamp: String,
    #[serde(alias = "severity")]
    level: String,
    #[serde(alias = "error_code")]
    code: Option<String>,
}

fn entry(line: &str) -> Option<Entry> {
    let mut rest = line.trim();
    if rest.starts_with('{') {
        return serde_json::from_str(rest).ok();
    }
    if let Some(time) =
        TIME.find(rest).filter(|m| m.start() == 0 || (m.start() == 1 && rest.starts_with('[')))
    {
        let tail = &rest[time.end()..];
        let tail = if rest.starts_with('[') { tail.strip_prefix(']')? } else { tail };
        if !tail.starts_with(char::is_whitespace) {
            return None;
        }
        let mut fields = tail.split_ascii_whitespace();
        let raw_level = fields.next().unwrap_or_default();
        let message_only = raw_level.ends_with(':');
        let raw_level = raw_level.strip_suffix(':').unwrap_or(raw_level);
        let level =
            if let Some(inner) = raw_level.strip_prefix('[') { inner.strip_suffix(']')? } else { raw_level };
        let code = match fields.next() {
            _ if message_only => None,
            Some("-" | "—") | None => None,
            Some(value) => Some(
                if let Some(inner) = value.strip_prefix('[') { inner.strip_suffix(']')? } else { value }
                    .to_owned(),
            ),
        };
        return Some(Entry { timestamp: time.as_str().into(), level: level.into(), code });
    }
    if !rest.split_ascii_whitespace().next()?.contains('=') {
        return None;
    }
    let mut timestamp = None;
    let mut level = None;
    let mut code = None;
    while !rest.is_empty() {
        let (key, tail) = rest.split_once('=')?;
        if key.is_empty() || !key.bytes().all(|b| b.is_ascii_alphanumeric() || b"@_.-".contains(&b)) {
            return None;
        }
        // Consume a whole quoted message, even when it contains fake fields.
        let value = if tail.starts_with('"') {
            let mut reader = serde_json::Deserializer::from_str(tail).into_iter::<String>();
            let value = reader.next()?.ok()?;
            rest = &tail[reader.byte_offset()..];
            if !rest.is_empty() && !rest.as_bytes()[0].is_ascii_whitespace() {
                return None;
            }
            value
        } else {
            let n = tail.find(|c: char| c.is_ascii_whitespace()).unwrap_or(tail.len());
            rest = &tail[n..];
            if tail[..n].contains('"') {
                return None;
            }
            tail[..n].to_owned()
        };
        rest = rest.trim_ascii_start();
        let slot = match key {
            "timestamp" | "ts" | "time" | "@timestamp" => &mut timestamp,
            "level" | "severity" => &mut level,
            "code" | "error_code" => &mut code,
            _ => continue,
        };
        if slot.replace(value).is_some() {
            return None;
        }
    }
    Some(Entry { timestamp: timestamp?, level: level?, code })
}

fn aggregate(text: &str, now: DateTime<Utc>, budget: usize) -> std::result::Result<String, &'static str> {
    render(collect(text, now, entry)?, budget)
}

const LIMIT: &str = "Too many errors for one summary. No partial counts returned.";

fn valid_code(code: &str) -> bool {
    !code.is_empty()
        && code.len() <= 64
        && code.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.'))
}

fn collect(
    text: &str,
    now: DateTime<Utc>,
    parse: fn(&str) -> Option<Entry>,
) -> std::result::Result<Evidence, &'static str> {
    let mut lines = 0;
    let mut groups = BTreeMap::new();
    let start = now - TimeDelta::hours(24);
    let mut trace = Trace::None;
    for line in text.lines().filter(|l| !l.trim().is_empty()) {
        if trace.continuation(line.trim_end()) {
            continue;
        }
        if trace.incomplete() {
            return Err(FORMAT);
        }
        lines += 1;
        let Entry { timestamp: stamp, level, code } = parse(line.trim()).ok_or(FORMAT)?;
        let at = instant(&stamp).ok_or(FORMAT)?;
        let level = level.to_ascii_uppercase();
        trace = match level.as_str() {
            "ERROR" | "FATAL" | "CRITICAL" => Trace::Error,
            _ => Trace::None,
        };
        if at < start || at > now {
            continue;
        }
        match level.as_str() {
            "ERROR" | "FATAL" | "CRITICAL" => (),
            "TRACE" | "DEBUG" | "INFO" | "WARN" | "WARNING" => continue,
            _ => return Err(FORMAT),
        }
        if code.as_deref().is_some_and(|s| !valid_code(s)) {
            return Err(FORMAT);
        }
        let (count, last, label) = groups.entry(code).or_insert_with(|| (0usize, at, stamp.clone()));
        *count += 1;
        if at > *last {
            *last = at;
            *label = stamp;
        }
        if groups.len() > 1024 {
            return Err(LIMIT);
        }
    }
    if trace.incomplete() {
        return Err(FORMAT);
    }
    Ok(Evidence {
        lines,
        errors: groups.into_iter().map(|(code, (count, _, stamp))| (code, count, stamp)).collect(),
    })
}

fn render(events: Evidence, budget: usize) -> std::result::Result<String, &'static str> {
    let mut body = String::new();
    for (code, count, stamp) in events.errors {
        if !body.is_empty() {
            body.push('\n');
        }
        let code = code.as_deref().unwrap_or("Без кода");
        body.push_str(&format!("{code} — случаев: {count}, последний: {stamp}"));
        if body.len() > budget {
            return Err(LIMIT);
        }
    }
    if body.is_empty() {
        body.push_str("За последние 24 часа ошибок нет.");
    }
    if body.len() > budget {
        return Err(LIMIT);
    }
    Ok(body)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn traces_count_headers_only_and_preserve_offset_labels() {
        let now = "2026-01-03T00:00:00Z".parse().unwrap();
        let log = r#"2026-01-02 23:51:01,015+0300 ERROR: private
java.lang.RuntimeException: secret
    at com.example.App.main(App.java:20)
Caused by: java.io.IOException: token=private
    at com.example.Loader.load(Loader.java:31)
    ... 1 more
2026-01-02T21:03:00Z ERROR E7 timeout
Traceback (most recent call last):
  File "private.py", line 7, in run
    raise ValueError('secret')
    ^^^^^^^^^^^^^^^^^^^^^^^^^^
ValueError: customer data
ts=2026-01-02T22:00:00Z level=ERROR msg="code=NOT_REAL"
{"ts":"2026-01-02T22:30:00Z","level":"error","message":"secret"}
2026-01-03 01:59:59,999+0200 FATAL - hidden detail
2026-01-02T17:01:00Z ERROR E7 earlier"#;
        assert_eq!(
            aggregate(log, now, 1024).unwrap(),
            "Без кода — случаев: 4, последний: 2026-01-03 01:59:59,999+0200\nE7 — случаев: 2, последний: 2026-01-02T21:03:00Z"
        );
        let text = "At 2026-01-02 23:12:34,987+0000 failure ERROR: private\n    at com.example.App.main(App.java:20)";
        let evidence = collect(text, now, text_event).unwrap();
        assert_eq!(evidence.lines, 1);
        assert_eq!(evidence.errors, vec![(None, 1, "2026-01-02 23:12:34,987+0000".to_owned())]);
        let raw = serde_json::to_string(&evidence).unwrap();
        assert_eq!(
            summarize_log_events(&raw).unwrap(),
            "Без кода — случаев: 1, последний: 2026-01-02 23:12:34,987+0000"
        );
        assert!(
            summarize_log_events(
                r#"{"lines":2,"errors":[[null,1,"2026-01-02T22:00:00Z"],[null,1,"2026-01-02T22:00:00Z"]]}"#
            )
            .is_none()
        );
    }

    #[test]
    fn reject_broken_traces_ambiguous_time_and_orphan_details() {
        let now = "2026-01-03T00:00:00Z".parse().unwrap();
        let header = "2026-01-02T22:00:00Z ERROR E42";
        for bad in [
            "    at com.example.App.main(App.java:20)".to_owned(),
            "2026-01-02T22:00:00Z INFO ready\n    at sample.main(Test.java:1)".to_owned(),
            "2026-01-02 23:00:00,013 ERROR E42".to_owned(),
            format!("{header}\n    arbitrary secret"),
            format!("{header}\nError: unrelated event"),
            format!("{header}\nTraceback (most recent call last):"),
            format!(
                "{header}\nTraceback (most recent call last):\n  File \"x.py\", line 1\n    secret\n{header}"
            ),
            format!("{header}\n    at app.run(invalid 2026-01-02T22:01:00Z ERROR E9)"),
            format!("{header}\n2026-01-02T22:01:00Z ERROR [broken"),
        ] {
            assert_eq!(aggregate(&bad, now, 1024), Err(FORMAT), "{bad}");
        }
    }

    #[test]
    fn prose_evidence_does_not_export_message_bodies_or_partial_counts() {
        let stamp = DateTime::<Utc>::from(SystemTime::now()).to_rfc3339();
        let log = format!(
            "At {stamp} error QUEUE_93. token=private\nОшибка QUEUE_93 в {stamp}, user=secret\nInfo at {stamp} email=a@b.c"
        );
        let body = project(&log, 1024).unwrap();
        assert_eq!(
            summarize_log_events(&body).unwrap(),
            format!("QUEUE_93 — случаев: 2, последний: {stamp}")
        );
        for word in ["secret", "private", "email", "token", "user", "a@b.c"] {
            assert!(!body.contains(word));
        }
        assert_eq!(project(&log, 50), Err(TOO_LARGE));
        let many = project(&format!("At {stamp} ERROR A42 token=private\n").repeat(5000), 128).unwrap();
        assert_eq!(summarize_log_events(&many).unwrap(), format!("A42 — случаев: 5000, последний: {stamp}"));
        assert!(summarize_log_events(&many.replace("A42", "bad code")).is_none());
        assert!(summarize_log_events(&many.replacen("5000,", "1,", 1)).is_none());
        for bad in [
            "no error E42",
            "msg=error E42",
            "user@example.org/error E42",
            "error API_KEY=value",
            "error E42 and fatal E99",
            "error E42@example.org",
            "error token=private",
            "warning error E42",
            "unknown",
            "error E42/secret",
        ] {
            assert_eq!(project(&format!("{log}\nAt {stamp} {bad}"), 1024), Err(TEXT_ERROR));
        }
        assert_eq!(project(&format!("At {stamp} error E42 since {stamp}"), 1024), Err(TEXT_ERROR));
        assert!(summarize_log_events("[[\"x\",\"ERROR\",\"E42\"]]").is_none());
        assert!(summarize_log_events("[]").is_none());
        assert!(summarize_log_events(&body[..body.len() - 1]).is_none());
    }

    #[test]
    fn named_fields_never_count_message_content_or_guess_ambiguous_values() {
        let now = "2026-01-03T00:00:00Z".parse().unwrap();
        let log = r#"{"time":"2026-01-02T22:00:00Z","severity":"error","error_code":"QUEUE_4","msg":"secret","details":{"code":"BAD"}}
code="QUEUE_4" msg="customer \"code=NOT_REAL\" level=INFO" ts=2026-01-02T22:30:00Z level=Fatal
{"@timestamp":"2026-01-02T23:00:00Z","level":"info","message":"ERROR QUEUE_4"}"#;
        assert_eq!(
            aggregate(log, now, 1024).unwrap(),
            "QUEUE_4 — случаев: 2, последний: 2026-01-02T22:30:00Z"
        );
        for bad in [
            r#"{"ts":"2026-01-02T00:00:00Z","level":"ERROR","code":"X","error_code":"Y"}"#,
            r#"ts=2026-01-02T00:00:00Z level=ERROR code=one code=two"#,
            r#"ts=2026-01-02T00:00:00Z level=ERROR code="" msg="broken"#,
            r#"ts=2026-01-02T00:00:00Z level=ERROR code=X msg="hidden"code=Y"#,
        ] {
            assert_eq!(aggregate(&format!("{log}\n{bad}"), now, 1024), Err(FORMAT));
        }
    }

    #[test]
    fn bracketed_fields_must_be_balanced() {
        let now = "2026-01-03T00:00:00Z".parse().unwrap();
        let log = "[2026-01-02T22:00:00Z] [ERROR] [E-1] private\n2026-01-02T22:01:00Z [error] E-1 [secret]";
        assert_eq!(aggregate(log, now, 1024).unwrap(), "E-1 — случаев: 2, последний: 2026-01-02T22:01:00Z");
        for bad in ["[ERROR E-1", "[ERROR] [E-1", "ERROR E-1]", "[ERROR] []"] {
            assert_eq!(aggregate(&format!("2026-01-02T22:01:00Z {bad}"), now, 1024), Err(FORMAT));
        }
    }

    #[test]
    fn exact_window_counts_out_of_order_without_messages() {
        let now = "2026-01-03T00:00:00Z".parse().unwrap();
        let log = "2026-01-01T23:59:59Z ERROR OLD\n2026-01-03T00:00:01Z ERROR FUTURE\n2026-01-03T00:00:00Z INFO ERROR A\n2026-01-02T22:00:00Z ERROR A token=private\n2026-01-03T00:59:00+03:00 ERROR A email=secret\n2026-01-02T00:00:00Z FATAL B";
        assert_eq!(
            aggregate(log, now, 1024).unwrap(),
            "A — случаев: 2, последний: 2026-01-02T22:00:00Z\nB — случаев: 1, последний: 2026-01-02T00:00:00Z"
        );
        assert!(aggregate(log, now, 64).is_err());
        assert!(aggregate(&format!("{log}\nmalformed secret"), now, 1024).is_err());
        assert!(aggregate("2026-01-02T00:00:00Z ERROR user@example.org", now, 1024).is_err());
        assert!(aggregate("", now, 1024).unwrap().contains("ошибок нет"));
    }
}
