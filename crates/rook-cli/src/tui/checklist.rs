//! Read the same latest execution as MCP without loading the chat transcript.
use super::*;
use crate::source::Source;
use rook_core::execution::TaskProgress;
use std::sync::mpsc::{Receiver, TryRecvError, sync_channel};
use std::time::Instant;

type Owner = (u64, Option<u128>);
type Snapshot = Option<TaskProgress>;

#[derive(Default)]
pub(super) struct Pane {
    owner: Option<Owner>,
    pending: Option<(Owner, Receiver<Result<Snapshot>>)>,
    next: Option<Instant>,
    progress: Snapshot,
    note: String,
    scroll: ParagraphScroll,
    refresh: bool,
    open_only: bool,
}

impl App {
    pub(super) fn open_checklist(&mut self) {
        self.overlay = Some(Overlay::Checklist);
        self.checklist.scroll.jump(0);
        self.checklist.refresh = true;
        self.checklist.poll(&self.source, self.connection_epoch, self.chat.session);
    }
}

fn read(source: &Source, session: u128) -> Result<Receiver<Result<Snapshot>>> {
    let source = source.panel_reader()?;
    let (send, receive) = sync_channel(1);
    std::thread::Builder::new().name("rook-checklist".into()).spawn(move || {
        let result = match source {
            Source::Local(rook) => rook.task_progress(session).map_err(Into::into),
            Source::Daemon(d) => d.request_bounded(
                &format!("/api/sessions/{}/tasks", rook_store::format_session_id(session)),
                None,
                32768,
            ),
        };
        let _ = send.send(result);
    })?;
    Ok(receive)
}

impl Pane {
    pub(super) fn poll(&mut self, source: &Source, epoch: u64, session: Option<u128>) {
        let owner = (epoch, session);
        if self.owner != Some(owner) {
            self.owner = Some(owner);
            self.progress = None;
            self.scroll.jump(0);
            self.refresh = true;
            self.note = if session.is_some() {
                "Reading checklist..."
            } else {
                "Start or resume a session to see its plan."
            }
            .into();
        }
        if let Some((origin, rx)) = self.pending.take() {
            let result = match rx.try_recv() {
                Err(TryRecvError::Empty) => {
                    self.pending = Some((origin, rx));
                    return;
                }
                Err(TryRecvError::Disconnected) => Err(anyhow::anyhow!("checklist reader interrupted")),
                Ok(result) => result,
            };
            if origin == owner && !self.refresh {
                self.finish(result);
            }
        }
        let Some(id) = session else { return };
        if !std::mem::take(&mut self.refresh) && self.next.is_some_and(|at| Instant::now() < at) {
            return;
        }
        match read(source, id) {
            Ok(rx) => self.pending = Some((owner, rx)),
            Err(error) => self.finish(Err(error)),
        }
    }

    fn finish(&mut self, result: Result<Snapshot>) {
        self.next = Some(Instant::now() + Duration::from_secs(2));
        match result {
            Ok(snapshot) => {
                if self.progress.as_ref().map(|p| &p.turn) != snapshot.as_ref().map(|p| &p.turn) {
                    self.scroll.jump(0);
                }
                self.progress = snapshot;
                self.note = "No recorded turn yet.".into();
            }
            Err(error) => {
                self.progress = None;
                self.note =
                    format!("Could not read checklist. {}", rook_llm::truncate(&error.to_string(), 256));
            }
        }
    }

    pub(super) fn scroll(&mut self, by: i16) {
        self.scroll.moves.push(by);
    }

    pub(super) fn key(&mut self, key: KeyCode) -> bool {
        match key {
            KeyCode::Esc | KeyCode::Char('q') => return true,
            KeyCode::Char('r') => self.refresh = true,
            KeyCode::Char('o') => {
                self.open_only = !self.open_only;
                self.scroll.jump(0);
            }
            KeyCode::Down | KeyCode::Char('j') => self.scroll(1),
            KeyCode::Up | KeyCode::Char('k') => self.scroll(-1),
            KeyCode::PageUp => self.scroll(-12),
            KeyCode::PageDown => self.scroll(12),
            KeyCode::Home => self.scroll.jump(0),
            KeyCode::End => self.scroll.jump(u16::MAX),
            _ => {}
        }
        false
    }

    pub(super) fn draw(&mut self, frame: &mut Frame, area: Rect, epoch: u64, session: Option<u128>) {
        let (title, rows) = if self.owner != Some((epoch, session)) {
            (" checklist ".into(), vec![Line::from("Reading checklist...")])
        } else if let Some(p) = &self.progress {
            let done = p.steps.iter().filter(|s| s.done).count();
            let filter = if self.open_only { "open only" } else { "all" };
            (
                format!(
                    " checklist · {}/{} done · {} · {} · rev {} ",
                    done,
                    p.steps.len(),
                    p.status,
                    filter,
                    p.revision
                ),
                lines(p, self.open_only),
            )
        } else {
            (" checklist ".into(), vec![Line::from(self.note.as_str())])
        };
        let body = Paragraph::new(rows).wrap(Wrap { trim: false });
        let offset = self.scroll.offset(&body, area);
        frame.render_widget(body.block(bordered(&title)).scroll((offset, 0)), area);
    }
}

fn lines(progress: &TaskProgress, open_only: bool) -> Vec<Line<'static>> {
    fn sanitize(text: &str) -> String {
        text.chars().filter(|c| !c.is_control()).collect()
    }

    let mut out: Vec<Line<'static>> = Vec::new();
    if progress.steps.is_empty() {
        out.push(Line::from(
            "No plan recorded. Enable agent.turn_checklist for future requests.".to_string().dim(),
        ));
    }
    for step in &progress.steps {
        if open_only && step.done {
            continue;
        }
        let mark = if step.done { "[x]" } else { "[ ]" };
        let label = match step.kind {
            rook_core::execution::StepKind::Action => "",
            rook_core::execution::StepKind::Requirement => "requirement: ",
            rook_core::execution::StepKind::Assumption => "assumption: ",
        };
        let text = format!("{}. {} {label}{}", step.index, mark, sanitize(&step.step));
        let span = if step.done { text.dim() } else { text.cyan() };
        out.push(Line::from(span));
    }

    if out.is_empty() {
        out.push(Line::from(format!("All {} steps marked done.", progress.steps.len()).dim()));
    }

    if progress.review_state() == "required" {
        out.insert(
            0,
            Line::from(
                "Inspect unresolved effects before retrying: rook session recovery <ID> --family".yellow(),
            ),
        );
    }
    for id in &progress.evidence.uncertain_calls {
        out.push(Line::from(format!("Call #{id} has unknown effects. Inspect before retry.").yellow()));
    }
    if !open_only && !progress.evidence.results.is_empty() {
        out.push(Line::from("Recent tool results (sample)".dim()));
        for r in &progress.evidence.results {
            let text = format!("#{}  {}  {}", r.result_id, r.kind.name(), r.status());
            out.push(Line::from(if r.failed == Some(true) { text.yellow() } else { text.dim() }));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn legacy_steps_and_typed_open_items_keep_original_indices() {
        let v: TaskProgress = serde_json::from_value(serde_json::json!({
            "turn":"turn-1","revision":2,"status":"incomplete","steps":[
                {"index":1,"step":"old action","done":false},
                {"index":2,"step":"keep format","kind":"requirement","done":true},
                {"index":3,"step":"has newline","kind":"assumption","done":false}
            ]
        }))
        .unwrap();
        let all = lines(&v, false);
        assert!(all[0].to_string().contains("1. [ ] old action"));
        assert!(all[1].to_string().contains("2. [x] requirement: keep format"));
        let open = lines(&v, true);
        assert!(open[1].to_string().contains("3. [ ] assumption: has newline"));
    }

    #[test]
    fn session_review_without_a_visible_call_stays_above_the_plan() {
        let v: TaskProgress = serde_json::from_value(serde_json::json!({
            "turn":"turn-1","revision":0,"status":"running","steps":[],
            "evidence":{"goal_event":null,"partial":false,"uncertain_calls":[],
                "results":[],"review_required":true}
        }))
        .unwrap();
        for filter in [true, false] {
            assert!(lines(&v, filter)[0].to_string().contains("rook session recovery"));
        }
    }

    #[test]
    fn result_ids_without_a_plan_and_uncertainty_survive_filtering() {
        let v: TaskProgress = serde_json::from_value(serde_json::json!({
            "turn":"turn-1","revision":0,"status":"incomplete","steps":[],
            "evidence":{"goal_event":1,"partial":false,"uncertain_calls":[13],
                "results":[{"result_id":12,"kind":"command","failed":true}]}
        }))
        .unwrap();
        assert!(lines(&v, false).iter().any(|l| l.to_string().contains("#12  command  failed")));
        let open = lines(&v, true);
        assert!(open.iter().any(|l| l.to_string().contains("Call #13")));
        assert!(!open.iter().any(|l| l.to_string().contains("#12")));
    }

    fn local(home: &std::path::Path) -> rook_core::Rook {
        rook_core::Rook::from_parts(
            rook_store::Store::open(home.join("store")).unwrap(),
            Default::default(),
            rook_skills::Environment::bare("test", "test", "1"),
            Default::default(),
            home.into(),
        )
    }

    fn wait(pane: &mut Pane, source: &Source, epoch: u64, session: u128) {
        let until = Instant::now() + Duration::from_secs(8);
        while pane.pending.is_some() {
            assert!(Instant::now() < until, "checklist read stalled");
            pane.poll(source, epoch, Some(session));
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    fn screen(app: &mut App) -> String {
        let mut terminal = ratatui::Terminal::new(ratatui::backend::TestBackend::new(100, 24)).unwrap();
        terminal.draw(|f| app.draw(f)).unwrap();
        (0..24)
            .flat_map(|y| (0..100).map(move |x| (x, y)))
            .map(|xy| terminal.backend().buffer()[xy].symbol())
            .collect()
    }

    #[test]
    fn reopened_receipt_is_visible_from_palette_and_command_without_touching_draft() {
        let home = tempfile::tempdir().unwrap();
        let id = {
            let rook = local(home.path());
            let session = rook.start_session("persisted").unwrap();
            let receipt = serde_json::json!({
                "version":1,"session":rook_store::format_session_id(session),"turn":"saved-turn",
                "owner":"fixture","pid":0,"started_at":1,"updated_at":2,"status":"incomplete",
                "task":"PRIVATE_PROMPT","start_seq":0,"completed_operations":0,
                "background":[],"unknown":[],"checklist_revision":7,
                "checklist":"- [x] Read source\n- [ ] Verify change"
            });
            rook.store
                .kv_set(&format!("execution/{session:032x}"), &serde_json::to_vec(&receipt).unwrap())
                .unwrap();
            rook.store.flush().unwrap();
            session
        };
        let source = Source::Local(Arc::new(local(home.path())));
        let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
        let mut app = App::new(source, runtime, true);
        app.chat.session = Some(id);
        app.chat.input.set("draft");
        app.overlay = Some(Overlay::Palette);
        app.palette.set("checklist");
        let key = |code| crossterm::event::KeyEvent::new(code, KeyModifiers::NONE);
        app.on_palette_key(key(KeyCode::Enter));
        assert!(app.overlay == Some(Overlay::Checklist));
        wait(&mut app.checklist, &app.source, app.connection_epoch, id);
        let full = screen(&mut app);
        for needle in ["1/2 done", "incomplete", "rev 7", "1. [x] Read source", "2. [ ] Verify change"] {
            assert!(full.contains(needle), "{needle} absent: {full}");
        }
        assert!(!full.contains("PRIVATE_PROMPT"));
        app.on_key(key(KeyCode::Char('o')));
        app.on_key(key(KeyCode::End));
        let filtered = screen(&mut app);
        assert!(filtered.contains("2. [ ] Verify change") && !filtered.contains("Read source"));
        app.on_key(key(KeyCode::Esc));
        assert!(app.overlay.is_none());
        app.command("checklist");
        assert!(app.overlay == Some(Overlay::Checklist));
        wait(&mut app.checklist, &app.source, app.connection_epoch, id);
        assert_eq!(app.chat.input.as_str(), "draft");
        app.chat.session = None;
        assert!(!screen(&mut app).contains("Verify change"));
    }

    #[test]
    fn daemon_read_is_scoped_and_late_results_are_discarded() {
        use std::io::{BufRead, Write};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let source = Source::panel_fixture(format!("http://{}", listener.local_addr().unwrap()));
        let mut pane = Pane::default();
        pane.poll(&source, 1, Some(42));
        listener.set_nonblocking(true).unwrap();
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
        let mut lines = std::io::BufReader::new(&socket).lines();
        assert_eq!(
            lines.next().unwrap().unwrap(),
            format!("GET /api/sessions/{}/tasks HTTP/1.1", rook_store::format_session_id(42))
        );
        for line in lines {
            if line.unwrap().is_empty() {
                break;
            }
        }
        let body = r#"{"turn":"first","status":"running","revision":1,"steps":[{"index":1,"step":"Inspect","done":false}]}"#;
        write!(
            socket,
            "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        )
        .unwrap();
        wait(&mut pane, &source, 1, 42);
        assert_eq!(pane.progress.as_ref().unwrap().steps[0].step, "Inspect");
        let (send, receive) = sync_channel(1);
        pane.pending = Some(((1, Some(42)), receive));
        pane.poll(&source, 2, None);
        assert!(pane.progress.is_none());
        send.send(Ok(serde_json::from_str(body).unwrap())).unwrap();
        pane.poll(&source, 2, None);
        assert!(pane.progress.is_none() && pane.pending.is_none());
    }

    #[test]
    fn checklist_scroll_clamp_end_up_resize_and_open_only() {
        let steps = (1..=12)
            .map(|index| rook_core::execution::TaskStep {
                index,
                kind: Default::default(),
                step: format!("step {index}"),
                done: index % 3 == 0,
            })
            .collect();
        let mut pane = Pane {
            owner: Some((1, Some(42))),
            progress: Some(TaskProgress {
                evidence: Default::default(),
                turn: "turn-1".into(),
                status: "running".into(),
                revision: 7,
                steps,
            }),
            ..Default::default()
        };
        let draw = |pane: &mut Pane, height| {
            let mut terminal =
                ratatui::Terminal::new(ratatui::backend::TestBackend::new(40, height)).unwrap();
            terminal.draw(|f| pane.draw(f, f.area(), 1, Some(42))).unwrap();
            pane.scroll.row
        };
        assert_eq!(draw(&mut pane, 6), 0);
        for _ in 0..180 {
            pane.scroll(3);
        }
        pane.scroll(-3);
        assert_eq!(draw(&mut pane, 6), 5);
        pane.key(KeyCode::End);
        pane.key(KeyCode::Up);
        assert_eq!(draw(&mut pane, 6), 7);
        pane.scroll(-1);
        assert_eq!(draw(&mut pane, 10), 3);
        pane.scroll(3);
        pane.key(KeyCode::Char('o'));
        assert_eq!(draw(&mut pane, 6), 0);
        pane.key(KeyCode::End);
        assert_eq!(draw(&mut pane, 6), 4);
    }

    #[test]
    fn refresh_during_read_discards_old_result_and_fetches_again() {
        let home = tempfile::tempdir().unwrap();
        let rook = local(home.path());
        let id = rook.start_session("new").unwrap();
        let source = Source::Local(Arc::new(rook));
        let owner = (1, Some(id));
        let (send, receive) = sync_channel(1);
        let mut pane = Pane { owner: Some(owner), pending: Some((owner, receive)), ..Default::default() };
        pane.key(KeyCode::Char('r'));
        send.send(Ok(Some(TaskProgress {
            evidence: Default::default(),
            turn: "obsolete".into(),
            status: "running".into(),
            revision: 1,
            steps: vec![],
        })))
        .unwrap();
        pane.poll(&source, 1, Some(id));
        assert!(pane.progress.is_none() && pane.pending.is_some());
        wait(&mut pane, &source, 1, id);
        assert!(pane.progress.is_none());
    }

    #[test]
    fn open_only_filters_but_keeps_original_numbering() {
        let progress: TaskProgress = serde_json::from_value(serde_json::json!({
            "turn": "turn-1",
            "status": "running",
            "revision": 7,
            "steps": [
                { "index": 1, "step": "first\u{0007} step", "done": true },
                { "index": 2, "step": "second step", "done": false }
            ]
        }))
        .expect("valid TaskProgress");

        assert_eq!(lines(&progress, false)[0].to_string(), "1. [x] first step");
        let rendered = lines(&progress, true);
        assert_eq!(rendered.len(), 1);

        let text: String = rendered[0].spans.iter().map(|s| s.content.as_ref()).collect();
        assert!(text.contains("2."), "original index preserved: {text}");
        assert!(text.contains("[ ]"), "open mark shown: {text}");
        assert!(text.contains("second step"));
        assert!(!text.contains("first"), "done step filtered: {text}");
        assert!(!text.contains('\u{0007}'), "control chars stripped: {text}");
    }
}
