//! Live input counts only. Never infer pending input from a saved stage.
use super::*;
use rook_core::attention::{Live, Page, Query};
use std::{collections::BTreeMap, time::Instant};

#[derive(Default)]
pub(super) struct Waiting {
    panel: recall::Read<Page, u64>,
    command: recall::Read<Page, u64>,
    epoch: Option<u64>,
    refresh: Option<Instant>,
    counts: BTreeMap<u128, Live>,
    notice: &'static str,
}

impl Waiting {
    fn apply(&mut self, page: Result<Page>) {
        self.counts.clear();
        let Ok(page) = page else {
            self.notice = " · input unknown";
            return;
        };
        self.notice = if page.next.is_some() { " · more /attention" } else { "" };
        for item in page.items {
            if item.owner_checked
                && let Some(live) = item.live
                && (live.questions > 0 || live.approvals > 0 || live.secrets > 0)
                && let Some(id) = rook_store::parse_session_id(&item.session)
            {
                self.counts.insert(id, live);
            }
        }
    }

    pub(super) fn title(&self, expanded: bool) -> String {
        let mode = if expanded { "" } else { " · x tree" };
        if self.counts.is_empty() {
            format!(" sessions{}{mode} ", self.notice)
        } else {
            format!(" sessions · w {} waiting{}{mode} ", self.counts.len(), self.notice)
        }
    }

    pub(super) fn contains(&self, id: u128) -> bool {
        self.counts.contains_key(&id)
    }

    pub(super) fn badge(&self, id: u128) -> Span<'static> {
        let Some(live) = self.counts.get(&id) else { return Span::raw("") };
        let mut text = String::new();
        for (count, label) in
            [(live.approvals, "approve"), (live.questions, "ask"), (live.secrets, "private")]
        {
            if count > 0 {
                text.push_str(&format!("{label}×{count} "));
            }
        }
        Span::styled(text, Style::default().fg(Color::Yellow).add_modifier(Modifier::BOLD))
    }
}

impl App {
    pub(super) fn next_waiting(&mut self) {
        let start = self.session_state.selected().map_or(0, |i| i.saturating_add(1).min(self.sessions.len()));
        let next = (start..self.sessions.len())
            .chain(0..start)
            .find(|&i| self.waiting.contains(self.sessions[i].meta.id));
        if let Some(i) = next {
            if self.session_state.selected() != Some(i) {
                self.session_state.select(Some(i));
                self.load_transcript();
            }
        } else if !self.waiting.counts.is_empty() {
            // New sessions may have appeared since the last list refresh.
            self.reload();
        }
    }

    fn local_waiting(&self) -> BTreeMap<u128, Live> {
        let mut live = BTreeMap::new();
        if let Some(id) = self.chat.session.filter(|_| self.chat.busy) {
            let state = Live {
                generation: format!("local-{}", self.connection_epoch),
                questions: self.asker.pending_count(),
                approvals: self.approver.pending_count(),
                secrets: self.asker.private_input().map_or(0, |input| input.pending_count()),
            };
            if state.questions > 0 || state.approvals > 0 || state.secrets > 0 {
                live.insert(id, state);
            }
        }
        live
    }

    pub(super) fn request_attention(&mut self, query: Query) {
        let local = self.local_waiting();
        self.waiting.command.request(&self.source, self.connection_epoch, move |source| {
            if let Some(rook) = source.here() {
                Ok(rook.live_attention_page(&query, &local)?)
            } else {
                source.attention(&query)
            }
        });
    }

    pub(super) fn poll_attention(&mut self) {
        let epoch = self.connection_epoch;
        if let Some(result) = self.waiting.command.poll(Some(epoch)) {
            let said =
                result.map(|page| rook_core::attention::describe(&page)).unwrap_or_else(|e| e.to_string());
            self.chat.push("stat", &said);
        }
        if self.overlay != Some(Overlay::Sessions) || self.waiting.epoch != Some(epoch) {
            if self.waiting.epoch.take().is_some() {
                self.waiting.panel.cancel();
                self.waiting.counts.clear();
                self.waiting.notice = "";
                self.waiting.refresh = None;
            }
            if self.overlay != Some(Overlay::Sessions) {
                return;
            }
        }
        if self.source.here().is_some() {
            self.waiting.epoch = Some(epoch);
            self.waiting.counts = self.local_waiting();
            return;
        }
        if let Some(page) = self.waiting.panel.poll(Some(epoch)) {
            self.waiting.apply(page);
            self.waiting.refresh = Some(Instant::now());
        }
        if self.waiting.epoch.is_none()
            || self.waiting.refresh.is_some_and(|at| at.elapsed() >= Duration::from_secs(5))
        {
            self.waiting.epoch = Some(epoch);
            self.waiting.refresh = None;
            self.waiting.panel.request(&self.source, epoch, |source| {
                source.attention(&Query { after: None, limit: Some(256) })
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{BufRead, Write};

    fn page() -> Page {
        let item = |id, checked| rook_core::attention::Item {
            session: rook_store::format_session_id(id),
            parent: None,
            title: "synthetic".into(),
            owner_checked: checked,
            live: Some(Live { approvals: 1, questions: 1, secrets: 1, ..Default::default() }),
            depth: 0,
            prefix: String::new(),
            saved_stage: None,
        };
        Page { items: vec![item(3, true), item(2, false)], scanned: 2, next: None }
    }

    #[test]
    fn waiting_children_are_visible_navigable_and_never_derived_from_unchecked_input() {
        let (_home, mut app, _, _) = super::super::tests::follow_up_window(4096);
        app.overlay = Some(Overlay::Sessions);
        app.sessions = [(1, None), (2, Some(1)), (3, Some(2)), (4, None)]
            .into_iter()
            .map(|(id, parent)| {
                let mut meta = rook_store::SessionMeta::new(id, format!("test-{id}"), "workspace", 1);
                meta.parent = parent;
                SessionSummary { meta, goal: None, forked_at: None }
            })
            .collect();
        app.session_rows = rook_core::session_list::rows(&app.sessions);
        app.session_state.select(Some(0));
        app.waiting.apply(Ok(page()));
        let mut terminal = ratatui::Terminal::new(ratatui::backend::TestBackend::new(150, 24)).unwrap();
        terminal.draw(|f| app.draw_sessions(f, f.area())).unwrap();
        let screen = terminal.backend().buffer().content().iter().map(|c| c.symbol()).collect::<String>();
        assert!(screen.contains("approve×1 ask×1 private×1"));
        assert!(screen.contains("test-3"));
        assert!(!screen.contains("test-2"));
        app.move_selection(1);
        assert_eq!(app.session_state.selected(), Some(2));
        app.move_selection(1);
        assert_eq!(app.session_state.selected(), Some(3));
        app.move_selection(-1);
        assert_eq!(app.session_state.selected(), Some(2));
        app.move_selection(1);
        let original = app.chat.session;
        app.on_key(crossterm::event::KeyEvent::new(KeyCode::Char('w'), KeyModifiers::NONE));
        assert_eq!(app.session_state.selected(), Some(2), "wrap to the waiting child");
        assert_eq!(app.chat.session, original, "highlight only");
        assert!(app.overlay == Some(Overlay::Sessions));
        app.waiting.apply(Err(anyhow::anyhow!("offline")));
        assert!(!app.waiting.contains(3));
        app.move_selection(-1);
        assert_eq!(app.session_state.selected(), Some(0));
        app.move_selection(1);
        assert_eq!(app.session_state.selected(), Some(3));
    }

    #[test]
    fn daemon_waiting_read_does_not_block_input_and_closing_discards_counts() {
        let (_home, mut app, _, _) = super::super::tests::follow_up_window(4096);
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        app.source =
            crate::source::Source::panel_fixture(format!("http://{}", listener.local_addr().unwrap()));
        app.overlay = Some(Overlay::Sessions);
        app.poll_attention();
        let start = Instant::now();
        let mut socket = loop {
            if let Ok((socket, _)) = listener.accept() {
                break socket;
            }
            assert!(start.elapsed() < Duration::from_secs(5));
            std::thread::sleep(Duration::from_millis(5));
        };
        socket.set_nonblocking(false).unwrap();
        socket.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        let mut headers = std::io::BufReader::new(&socket).lines();
        assert!(headers.next().unwrap().unwrap().contains("/api/attention?limit=256"));
        for line in headers {
            if line.unwrap().is_empty() {
                break;
            }
        }
        app.poll_attention();
        app.chat.input.set("draft");
        assert!(!app.waiting.contains(3));
        let body = serde_json::to_string(&page()).unwrap();
        write!(socket,"HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",body.len()).unwrap();
        while !app.waiting.contains(3) {
            app.poll_attention();
            assert!(start.elapsed() < Duration::from_secs(5), "{}", app.waiting.notice);
            std::thread::sleep(Duration::from_millis(5));
        }
        app.overlay = None;
        app.poll_attention();
        assert!(!app.waiting.contains(3));
        assert_eq!(app.chat.input.as_str(), "draft");
        assert!(listener.accept().is_err());
    }
}
