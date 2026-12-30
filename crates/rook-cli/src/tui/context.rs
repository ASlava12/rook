//! A bounded view of the current context estimate and a saved request attempt.

use std::fmt::Write;
use std::sync::mpsc::{Receiver, TryRecvError, sync_channel};

use ratatui::Frame;
use ratatui::crossterm::event::{KeyCode, KeyEvent};
use ratatui::layout::Rect;
use ratatui::widgets::{Paragraph, Wrap};
use rook_core::ContextUsage;

use crate::source::Source;

struct Snapshot {
    text: String,
    compaction_event: Option<u64>,
}

#[derive(Default)]
pub(super) struct ContextPane {
    owner: (u64, Option<u128>),
    window: Option<usize>,
    text: String,
    scroll: super::ParagraphScroll,
    compaction_event: Option<u64>,
    pending: Option<Receiver<anyhow::Result<Snapshot>>>,
    refresh: bool,
}

fn read(
    source: &Source,
    id: u128,
    window: Option<usize>,
) -> anyhow::Result<Receiver<anyhow::Result<Snapshot>>> {
    let source = source.panel_reader()?;
    let (send, receive) = sync_channel(1);
    std::thread::Builder::new().name("rook-context".into()).spawn(move || {
        let result = source
            .context_usage(id, window, source.workspace())
            .map(|usage| Snapshot { text: describe(&usage), compaction_event: usage.compaction_event });
        let _ = send.send(result);
    })?;
    Ok(receive)
}

impl ContextPane {
    pub(super) fn open(&mut self, source: &Source, epoch: u64, session: Option<u128>, window: Option<usize>) {
        self.owner = (epoch, session);
        self.window = window;
        self.scroll.jump(0);
        self.compaction_event = None;
        self.text = if session.is_some() {
            "Reading context...".into()
        } else {
            "Start or resume a conversation to inspect its context.".into()
        };
        self.refresh = true;
        self.poll(source, epoch, session);
    }

    pub(super) fn poll(&mut self, source: &Source, epoch: u64, session: Option<u128>) {
        if self.owner != (epoch, session) {
            self.open(source, epoch, session, self.window);
            return;
        }
        // Keep one in-flight read. A new open or refresh supersedes its
        // result, even if the session ID is unchanged but the window changed.
        if let Some(rx) = self.pending.take() {
            let result = match rx.try_recv() {
                Err(TryRecvError::Empty) => {
                    self.pending = Some(rx);
                    return;
                }
                Err(TryRecvError::Disconnected) => Err(anyhow::anyhow!("context reader interrupted")),
                Ok(result) => result,
            };
            if !self.refresh {
                let snapshot = result.unwrap_or_else(|e| Snapshot {
                    text: format!("Could not read session context. Press r to retry. {e}"),
                    compaction_event: None,
                });
                self.text = snapshot.text;
                self.compaction_event = snapshot.compaction_event;
            }
        }
        if std::mem::take(&mut self.refresh)
            && let Some(id) = session
        {
            self.compaction_event = None;
            match read(source, id, self.window) {
                Ok(rx) => self.pending = Some(rx),
                Err(e) => self.text = format!("Could not start context reader. Press r to retry. {e}"),
            }
        }
    }

    pub(super) fn summary(&self, epoch: u64, session: Option<u128>) -> Option<u64> {
        if self.owner != (epoch, session) || self.refresh || self.pending.is_some() {
            return None;
        }
        self.compaction_event
    }

    pub(super) fn scroll(&mut self, by: i16) {
        self.scroll.moves.push(by);
    }

    pub(super) fn key(&mut self, key: KeyEvent) -> bool {
        match key.code {
            KeyCode::Esc | KeyCode::Char('q') => return true,
            KeyCode::Char('r') => self.refresh = true,
            KeyCode::Down | KeyCode::Char('j') => self.scroll(1),
            KeyCode::Up | KeyCode::Char('k') => self.scroll(-1),
            KeyCode::PageDown | KeyCode::Char(' ') => self.scroll(12),
            KeyCode::PageUp => self.scroll(-12),
            KeyCode::Home => self.scroll.jump(0),
            KeyCode::End => self.scroll.jump(u16::MAX),
            _ => {}
        }
        false
    }

    pub(super) fn draw(&mut self, frame: &mut Frame, area: Rect, epoch: u64, session: Option<u128>) {
        let current = self.owner == (epoch, session);
        let text = if current { self.text.as_str() } else { "Reading context..." };
        let title = if self.pending.is_some() || self.refresh || !current {
            " context · refreshing... "
        } else {
            " context · r refreshes the recorded request "
        };
        let body = Paragraph::new(text).wrap(Wrap { trim: false });
        let offset = self.scroll.offset(&body, area);
        frame.render_widget(body.block(super::bordered(title)).scroll((offset, 0)), area);
    }
}

fn describe(usage: &ContextUsage) -> String {
    let mut text = String::new();
    let pct = usage.live_tokens as f64 / usage.usable.max(1) as f64 * 100.0;
    let _ = writeln!(
        text,
        "Current live estimate: ~{} of {} usable tokens ({pct:.0}%)",
        usage.live_tokens, usage.usable
    );
    let _ = writeln!(
        text,
        "Window {} · compact at {} · {} compactions",
        usage.window, usage.compact_at, usage.compactions
    );
    if usage.needs_compaction {
        let _ = writeln!(text, "Next turn will compact this context.");
    }
    if let Some([before, after, folded]) = usage.span_tokens {
        let saving =
            if before > after { format!("~{} saved", before - after) } else { "no estimated saving".into() };
        let _ = writeln!(
            text,
            "Last compacted span: ~{before} → ~{after} tokens ({saving}, {folded} duplicate reads folded)"
        );
    }
    let _ = writeln!(text, "Logged over session: ~{} tokens", usage.logged_tokens);
    if usage.replay_from > 0 {
        let _ = writeln!(text, "Live replay starts at event #{} after the last summary", usage.replay_from);
    }
    if let Some(seq) = usage.compaction_event {
        let _ = writeln!(text, "Press s to open the saved summary at event #{seq}.");
    }
    for (kind, row) in &usage.by_kind {
        let _ = writeln!(text, "  {kind:<16} {:>4} events · ~{} tokens", row.events, row.tokens);
    }
    if let Some(saved) = &usage.last_response {
        text.push('\n');
        text.push_str(&rook_core::model_route::describe(saved));
    }
    if let Some(coverage) = &usage.cost_coverage {
        text.push('\n');
        text.push_str(&coverage.describe());
    }
    let Some(saved) = &usage.last_request else {
        let extensions = usage.extension_ui.describe();
        if !extensions.is_empty() {
            text.push('\n');
            text.push_str(&extensions);
        }
        text.push_str("\nNo recorded request attempt in this session.\n");
        return text;
    };
    let request = &saved.catalog;
    let _ = writeln!(text, "\nLast request attempt · event #{} · historical snapshot", saved.event_seq);
    let _ = writeln!(
        text,
        "Provider {} · {} tools · {} schemas · ~{} tokens used",
        request.provider_id, request.delivery, request.detail, request.used_tokens
    );
    if let Some(allocation) = &request.allocation {
        let _ = writeln!(text, "{}", crate::fmt::input_allocation(allocation));
    }
    if let Some(budget) = &request.recall_budget {
        let _ = writeln!(text, "{}", crate::fmt::recall_budget(budget));
    }
    let _ = writeln!(text, "Offered tools ({} total):", request.tool_count);
    for tool in &request.tools {
        let _ = writeln!(text, "  {} · ~{} schema tokens", tool.name, tool.estimated_tokens);
    }
    if request.omitted_tools > 0 {
        let _ = writeln!(text, "  {} offered names omitted from this view", request.omitted_tools);
    }
    if request.mcp.discovered > 0 {
        let _ = writeln!(
            text,
            "MCP catalog: {} discovered · {} directly offered · {} deferred via mcp_tools / mcp_call",
            request.mcp.discovered, request.mcp.advertised, request.mcp.deferred
        );
        for name in &request.mcp.deferred_names {
            let _ = writeln!(text, "  {name}");
        }
        if request.mcp.omitted_deferred > 0 {
            let _ =
                writeln!(text, "  {} deferred names omitted from this view", request.mcp.omitted_deferred);
        }
    }
    let sources = &request.sources;
    let _ = writeln!(
        text,
        "Sources: {} skills discovered · {} applicable · {} advertised · {} loaded events",
        sources.discovered_skills,
        sources.applicable_skills,
        sources.advertised_skills,
        sources.loaded_skill_events
    );
    for source in &sources.sources {
        let state = if source.complete == Some(false) { " · partial" } else { "" };
        let _ = writeln!(
            text,
            "  {} · {} · {} · {} · ~{} tokens{state}",
            source.kind, source.name, source.inclusion, source.origin, source.estimated_tokens
        );
    }
    if sources.omitted_sources > 0 {
        let _ = writeln!(text, "  {} sources omitted from this view", sources.omitted_sources);
    }
    text.push_str("Recorded sources and tool names may differ from the current workspace or server.\n");
    let extensions = usage.extension_ui.describe();
    if !extensions.is_empty() {
        text.push('\n');
        text.push_str(&extensions);
    }
    text
}

#[cfg(test)]
mod tests {
    use super::*;

    fn wait(pane: &mut ContextPane, source: &Source, session: u128) {
        let until = std::time::Instant::now() + std::time::Duration::from_secs(8);
        while pane.pending.is_some() || pane.refresh {
            pane.poll(source, 1, Some(session));
            assert!(std::time::Instant::now() < until);
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
    }

    #[test]
    fn pane_reads_a_saved_request_with_deferred_tools_from_the_local_source() {
        let home = tempfile::tempdir().unwrap();
        let workspace = tempfile::tempdir().unwrap();
        let store = rook_store::Store::open(home.path().join("store")).unwrap();
        let rook = rook_core::Rook::from_parts(
            store,
            rook_core::Config::default(),
            rook_skills::Environment::bare("linux", "x86_64", "0.1.0"),
            rook_skills::SkillIndex::default(),
            workspace.path().to_path_buf(),
        );
        let session = rook.start_session("context panel").unwrap();
        let note = serde_json::json!({
            "provider_id":"scripted/test", "delivery":"native", "detail":"stub",
            "allocation":{"window":32000,"reserve_output":6000,"instructions":40,"schemas":20,
                          "task":30,"overhead":10,"memory":70,"results":25,"history":15,
                          "targets":{"memory":500,"results":19050,"history":6350}},
            "recall_budget":{"window":32000,"reserve_output":6000,"threshold":19500,
                             "messages":110,"native_schemas":20,"overhead":10,"allowance":500,"included":70},
            "used_tokens":210, "tool_count":1, "omitted_tools":0,
            "tools":[{"name":"mcp_tools","estimated_tokens":20}],
            "mcp":{"discovered":1,"advertised":0,"deferred":1,
                   "deferred_names":["camera__shot"],"omitted_deferred":0},
            "sources":{"discovered_skills":1,"applicable_skills":1,"advertised_skills":1,
                       "loaded_skill_events":1,"sources":[{"kind":"skill","name":"camera",
                       "origin":"project/SKILL.md","inclusion":"loaded","estimated_tokens":40,
                       "complete":true}],"omitted_sources":0}
        });
        rook.log(
            session,
            rook_store::EventKind::Note,
            rook_core::context::REQUEST_CATALOG_LABEL,
            &note.to_string(),
        )
        .unwrap();
        let rook = std::sync::Arc::new(rook);
        let source = Source::Local(rook.clone());
        let mut pane = ContextPane::default();
        pane.open(&source, 1, Some(session), None);
        wait(&mut pane, &source, session);
        assert!(pane.text.contains("Last request attempt · event #0 · historical snapshot"));
        assert!(pane.text.contains("Automatic memory ~70 of 500 tokens"));
        assert!(pane.text.contains("Memory 70 · results 25 · history 15"));
        assert!(pane.text.contains("Soft targets · memory 500 · results 19050 · history 6350"));
        assert!(pane.text.contains("110 message tokens · 20 native schema tokens · 10 overhead"));
        assert!(pane.text.contains("camera__shot"));
        assert!(pane.text.contains("1 deferred via mcp_tools / mcp_call"));
        assert!(pane.text.contains("skill · camera · loaded · project/SKILL.md"));
        assert!(pane.text.contains("may differ from the current workspace"));

        let response = serde_json::json!({"selected":"analysis","phase":"implementation","dispatch":{"provider":"physical","model":"target","input_includes_cache":true},"reported_model":"echo","usage":{"input_tokens":200,"output_tokens":7,"cache_read_tokens":80,"cache_write_tokens":10},"complete":true,"elapsed_ms":120});
        rook.log(session, rook_store::EventKind::Note, "rook:model-route:v1", &response.to_string()).unwrap();
        pane.key(KeyEvent::new(KeyCode::Char('r'), ratatui::crossterm::event::KeyModifiers::NONE));
        wait(&mut pane, &source, session);
        assert!(pane.text.contains("Selected: analysis · phase implementation"));
        assert!(pane.text.contains("Dispatched: physical / target"));
        assert!(pane.text.contains("Reported model: echo"));
        assert!(pane.text.contains("200 input · 7 output · 80 cache read · 10 cache write"));
        assert!(pane.text.contains("Monetary cost: unknown"));
        assert!(pane.text.contains("120 ms · completion confirmed: true"));
        assert!(pane.text.contains("input/output counters reported: false"));
        assert!(pane.text.contains("configured fallback if omitted by server"));
        assert!(pane.text.contains("Cost coverage · saved branch history"));
        assert!(pane.text.contains("Known subtotal: unknown (no priced receipts)"));
        assert!(pane.text.contains("Total cost is unknown"));
        assert!(pane.text.contains("Inherited receipts are historical, not new charges"));

        let mut ui_usage = rook.context_usage(session, None).unwrap();
        ui_usage.last_request = None;
        ui_usage.extension_ui = serde_json::from_value(serde_json::json!({"reports":[{
            "source":{"event":"prompt","ordinal":0,"digest":"a".repeat(64)},"event_seq":1,
            "item":{"kind":"progress","id":"build","label":"Extension checking","done":1,"total":3}
        }]}))
        .unwrap();
        let text = describe(&ui_usage);
        assert!(text.contains("Extension checking · 1/3"));
        assert!(text.contains("source aaaaaaaa · event #1"));
        assert!(text.contains("current files and tests are not verified"));

        // Refresh follows the newest saved attempt, including an older note
        // format that predates MCP provenance.
        let older_format = serde_json::json!({
            "provider_id":"scripted/next", "delivery":"prompt", "detail":"full",
            "used_tokens":300, "tool_count":0, "omitted_tools":0, "tools":[]
        });
        rook.log(
            session,
            rook_store::EventKind::Note,
            rook_core::context::REQUEST_CATALOG_LABEL,
            &older_format.to_string(),
        )
        .unwrap();
        pane.key(KeyEvent::new(KeyCode::Char('r'), ratatui::crossterm::event::KeyModifiers::NONE));
        wait(&mut pane, &source, session);
        assert!(pane.text.contains("Last request attempt · event #2 · historical snapshot"));
        assert!(pane.text.contains("scripted/next"));
        assert!(!pane.text.contains("Automatic memory"));
        assert!(!pane.text.contains("Soft targets"));
        assert!(!pane.text.contains("camera__shot"));
        assert_eq!(pane.summary(1, Some(session)), None);
    }
    #[test]
    fn context_pane_shows_error_then_recovers_on_retry() {
        use std::io::{BufRead, BufReader, Write};
        use std::net::TcpListener;
        use std::time::{Duration, Instant};

        use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let source = Source::panel_fixture(format!("http://{}", listener.local_addr().unwrap()));

        let serve = |status: &str, body: &str| -> String {
            let deadline = Instant::now() + Duration::from_secs(5);
            let mut stream = loop {
                match listener.accept() {
                    Ok((stream, _)) => break stream,
                    Err(err) if err.kind() == std::io::ErrorKind::WouldBlock => {
                        assert!(Instant::now() < deadline, "timed out waiting for context request");
                        std::thread::sleep(Duration::from_millis(10));
                    }
                    Err(err) => panic!("accept failed: {err}"),
                }
            };
            stream.set_nonblocking(false).unwrap();
            stream.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            let mut request = String::new();
            reader.read_line(&mut request).unwrap();
            loop {
                let mut header = String::new();
                reader.read_line(&mut header).unwrap();
                if header.is_empty() || header == "\r\n" || header == "\n" {
                    break;
                }
            }
            let response = format!(
                "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            stream.write_all(response.as_bytes()).unwrap();
            stream.flush().unwrap();
            drop(stream);
            request
        };

        let mut pane = ContextPane::default();
        pane.open(&source, 1, Some(42), Some(8192));
        assert!(pane.pending.is_some(), "open should start a pending request");

        let id = rook_store::format_session_id(42);
        let prefix = format!("GET /api/sessions/{id}/context?");

        let request = serve("503 Service Unavailable", "{\"error\":\"unavailable\"}");
        assert!(request.starts_with(&prefix), "unexpected request: {request}");
        assert!(request.contains("workspace="), "unexpected request: {request}");
        assert!(request.contains("window=8192"), "unexpected request: {request}");

        wait(&mut pane, &source, 42);
        assert!(pane.text.contains("Could not read"), "pane text: {}", pane.text);

        pane.key(KeyEvent::new(KeyCode::Char('r'), KeyModifiers::NONE));
        pane.poll(&source, 1, Some(42));

        let body = "{\"window\":8192,\"usable\":6144,\"compact_at\":4096,\"logged_tokens\":777,\"live_tokens\":500,\"needs_compaction\":false,\"compactions\":0,\"replay_from\":0,\"by_kind\":[]}";
        let request = serve("200 OK", body);
        assert!(request.starts_with(&prefix), "unexpected request: {request}");
        assert!(request.contains("workspace="), "unexpected request: {request}");
        assert!(request.contains("window=8192"), "unexpected request: {request}");

        wait(&mut pane, &source, 42);
        assert!(pane.text.contains("Window 8192"), "pane text: {}", pane.text);

        assert_eq!(pane.summary(1, Some(42)), None, "older daemon omitted the link");
        pane.open(&source, 1, Some(42), None);
        for _ in 0..50 {
            pane.key(KeyEvent::new(KeyCode::Char('r'), KeyModifiers::NONE));
            pane.poll(&source, 1, Some(42));
        }
        pane.open(&source, 2, Some(43), Some(4096));
        assert!(pane.key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE)));
        assert!(serve("200 OK", body).starts_with(&prefix));
        let deadline = Instant::now() + Duration::from_secs(5);
        while pane.refresh {
            pane.poll(&source, 2, Some(43));
            assert!(Instant::now() < deadline);
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(!pane.text.contains("Window 8192"));
        let current = body.replace("8192", "4096").replace(
            "\"compactions\":0,\"replay_from\":0",
            "\"compactions\":2,\"replay_from\":7,\"compaction_event\":21,\"span_tokens\":[900,250,2]",
        );
        let request = serve("200 OK", &current);
        assert!(request.contains(&rook_store::format_session_id(43)));
        assert!(request.contains("window=4096"));
        while pane.pending.is_some() {
            pane.poll(&source, 2, Some(43));
            assert!(Instant::now() < deadline);
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(pane.text.contains("Window 4096"));
        assert!(pane.text.contains("saved summary at event #21"));
        assert!(pane.text.contains("~650 saved"));
        assert_eq!(pane.summary(2, Some(43)), Some(21));
        assert_eq!(pane.summary(1, Some(42)), None);
        assert!(listener.accept().is_err());
    }

    #[test]
    fn scrolling_stops_at_the_last_rendered_row() {
        let mut pane = ContextPane {
            text: (1..=12).map(|i| format!("item {i}")).collect::<Vec<_>>().join("\n"),
            ..Default::default()
        };
        let mut terminal = ratatui::Terminal::new(ratatui::backend::TestBackend::new(40, 6)).unwrap();
        pane.scroll(300);
        terminal.draw(|frame| pane.draw(frame, frame.area(), 0, None)).unwrap();
        assert_eq!(pane.scroll.row, 8);
        pane.scroll(300);
        pane.scroll(-3);
        terminal.draw(|frame| pane.draw(frame, frame.area(), 0, None)).unwrap();
        assert_eq!(pane.scroll.row, 5);
        pane.scroll(-300);
        terminal.draw(|frame| pane.draw(frame, frame.area(), 0, None)).unwrap();
        assert_eq!(pane.scroll.row, 0);
    }
}
