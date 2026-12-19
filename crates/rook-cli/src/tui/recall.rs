//! Daemon reads for the live chat pane. One running request and one
//! replacement per kind, even when the user changes sessions rapidly.
use super::*;
use crate::source::Source;
use std::sync::mpsc::{Receiver, TryRecvError, sync_channel};

const RECALLED: usize = 60;

type Job<T> = Box<dyn FnOnce() -> Result<T> + Send>;

pub(super) type SwitchRead = Read<rook_store::SessionMeta, (u64, Option<u128>)>;

pub(super) struct Read<T, O = u128> {
    pending: Option<Receiver<Result<T>>>,
    queued: Option<Job<T>>,
    owner: Option<O>,
}

impl<T, O> Default for Read<T, O> {
    fn default() -> Self {
        Self { pending: None, queued: None, owner: None }
    }
}

impl<T: Send + 'static, O: PartialEq> Read<T, O> {
    pub(super) fn request(
        &mut self,
        source: &Source,
        session: O,
        read: impl FnOnce(Source) -> Result<T> + Send + 'static,
    ) {
        let reader = source.panel_reader();
        self.owner = Some(session);
        self.queued = Some(Box::new(move || read(reader?)));
        self.dispatch();
    }

    fn dispatch(&mut self) {
        if self.pending.is_some() {
            return;
        }
        let Some(job) = self.queued.take() else { return };
        let (send, receive) = sync_channel(1);
        // A failed spawn drops the sender and is reported on the next poll.
        let _ = std::thread::Builder::new().name("chat-reader".into()).spawn(move || {
            let _ = send.send(job());
        });
        self.pending = Some(receive);
    }

    pub(super) fn cancel(&mut self) {
        self.owner = None;
        self.queued = None;
    }

    pub(super) fn poll(&mut self, session: Option<O>) -> Option<Result<T>> {
        let result = match self.pending.as_ref()?.try_recv() {
            Err(TryRecvError::Empty) => return None,
            Err(TryRecvError::Disconnected) => Err(anyhow::anyhow!("chat reader interrupted")),
            Ok(result) => result,
        };
        self.pending = None;
        if self.queued.is_some() {
            self.dispatch();
            return None;
        }
        let owner = self.owner.take()?;
        (session == Some(owner)).then_some(result)
    }
}

#[derive(Default)]
pub(super) struct Reads {
    history: Read<Vec<TranscriptEntry>>,
    extensions: Read<ChatEvent>,
}

impl Reads {
    pub(super) fn cancel(&mut self) {
        self.history.cancel();
        self.extensions.cancel();
    }
}

fn resolve(source: &Source, spec: &str) -> Result<rook_store::SessionMeta> {
    let id = source.session_named(spec, source.workspace())?;
    source.session_metadata(id)
}

impl App {
    pub(super) fn switching(&self) -> bool {
        self.switch_read.owner == Some((self.connection_epoch, self.chat.session))
    }

    pub(super) fn select_session_by_name(&mut self, spec: &str) {
        if self.source.daemon_base().is_some() {
            let spec = spec.to_owned();
            self.switch_read.request(
                &self.source,
                (self.connection_epoch, self.chat.session),
                move |source| resolve(&source, &spec),
            );
        } else {
            self.finish_lookup(resolve(&self.source, spec));
        }
    }

    fn finish_lookup(&mut self, result: Result<rook_store::SessionMeta>) {
        match result {
            Ok(meta) => {
                self.session_state.select(self.sessions.iter().position(|s| s.meta.id == meta.id));
                self.continue_known(meta.id, meta.title, meta.next_seq);
                self.reload();
            }
            Err(error) => self.chat.push("err", &error.to_string()),
        }
    }

    pub(super) fn refresh_extension_ui(&mut self) {
        let Some(session) = self.chat.session else { return };
        if self.source.daemon_base().is_some() {
            self.chat.reads.extensions.request(&self.source, session, move |source| {
                source.extension_ui_snapshot(session, source.workspace())
            });
        } else if let Ok(ChatEvent::Agent { extension_ui: Some(ui), .. }) =
            self.source.extension_ui_snapshot(session, self.source.workspace())
        {
            self.chat.extension_ui(ui);
        }
    }

    pub(super) fn recall_conversation(&mut self, session: u128, next_seq: Option<u64>) {
        self.chat.extensions = Default::default();
        self.chat.extension_prefix = None;
        self.chat.clear_log();
        self.chat.scroll = 0;
        self.refresh_extension_ui();
        let end =
            next_seq.or_else(|| self.sessions.iter().find(|s| s.meta.id == session).map(|s| s.meta.next_seq));
        let from = end.unwrap_or_default().saturating_sub(RECALLED as u64);
        if self.source.daemon_base().is_some() {
            self.chat.reads.history.request(&self.source, session, move |source| {
                let mut entries = source.transcript(session, from, RECALLED, 4000)?;
                // The live socket may have appended events since session selection.
                entries.retain(|entry| entry.seq >= from && end.is_none_or(|end| entry.seq < end));
                entries.truncate(RECALLED);
                Ok(entries)
            });
        } else {
            let entries = self.source.transcript(session, from, RECALLED, 4000).unwrap_or_default();
            self.chat.render_history(session, entries);
        }
    }

    pub(super) fn poll_chat_reads(&mut self) {
        if !self.switching() {
            self.switch_read.cancel();
        }
        if let Some(result) = self.switch_read.poll(Some((self.connection_epoch, self.chat.session))) {
            self.finish_lookup(result);
        }
        let session = self.chat.session;
        if let Some(Ok(ChatEvent::Agent { extension_ui: Some(ui), .. })) =
            self.chat.reads.extensions.poll(session)
        {
            self.chat.extension_ui(ui);
        }
        if let Some(result) = self.chat.reads.history.poll(session)
            && let Some(id) = session
        {
            match result {
                Ok(entries) => self.chat.prepend_history(id, entries),
                Err(error) => self.chat.push(
                    "err",
                    &format!("Session history unavailable: {}", rook_llm::truncate(&error.to_string(), 256)),
                ),
            }
        }
    }
}

impl Chat {
    // Live socket output can arrive before history. Preserve its row metadata
    // and distance from the bottom when the saved prefix is inserted.
    fn prepend_history(&mut self, session: u128, entries: Vec<TranscriptEntry>) {
        let mut prefix = Chat::default();
        prefix.render_history(session, entries);
        let shift = prefix.log.len();
        prefix.log.append(&mut self.log);
        self.log = prefix.log;
        self.layout = Default::default();
        prefix
            .tool_results
            .extend(std::mem::take(&mut self.tool_results).into_iter().map(|(i, v)| (i + shift, v)));
        self.tool_results = prefix.tool_results;
        self.tool_selected = self.tool_selected.map(|i| i + shift);
        self.receipt_lines =
            std::mem::take(&mut self.receipt_lines).into_iter().map(|(i, v)| (i + shift, v)).collect();
        self.trim();
    }

    fn render_history(&mut self, session: u128, entries: Vec<TranscriptEntry>) {
        for entry in entries {
            match entry.kind.as_str() {
                "user" => self.push("you", &entry.body),
                "assistant" => self.push("text", &entry.body),
                // What it was doing, the same words as while it was running.
                "tool-call" => {
                    self.push("tool", &format!("  · {}", rook_core::calls::within(&entry.doing, 72)))
                }
                "tool-result" => {
                    let measured = entry
                        .tool_measurement
                        .map(|m| {
                            format!(
                                "saved {} · dispatch {} ms · timing #{}",
                                if m.failed { "failure" } else { "completion" },
                                m.duration_ms,
                                m.timing_seq
                            )
                        })
                        .unwrap_or_else(|| "saved status/duration unavailable".into());
                    self.push(
                        "tool",
                        &format!(
                            "  · {} · saved result #{} · {measured}{}",
                            entry.label,
                            entry.seq,
                            entry
                                .tool_details
                                .as_ref()
                                .map(|d| format!(" · {}", d.text()))
                                .unwrap_or_default()
                        ),
                    );
                    self.tool_results.insert(self.log.len().saturating_sub(1), (session, entry.seq));
                }
                // What the session says happened to it, which is what somebody
                // reopening one has come to find out.
                "note" if rook_core::agent::note_is_for_a_person(&entry.label) => {
                    self.push("stat", &format!("  [{}] {}", entry.label, entry.body.trim()))
                }
                _ => {}
            }
        }
        if self.log.is_empty() {
            self.push("stat", "  (nothing said in this session yet)");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn late_reads_only_publish_the_latest_request_even_when_returning_to_the_same_session() {
        let (_home, app, _, _) = super::super::tests::follow_up_window(4096);
        let mut read = Read::default();
        let (release, hold) = sync_channel(1);
        read.request(&app.source, 1, move |_| {
            hold.recv_timeout(Duration::from_secs(5))?;
            Ok("old")
        });
        read.cancel();
        read.request(&app.source, 2, |_| panic!("skipped selection must not run"));
        read.cancel();
        read.request(&app.source, 1, |_| Ok("current"));
        assert!(read.poll(Some(1)).is_none());
        release.send(()).unwrap();
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        loop {
            if let Some(result) = read.poll(Some(1)) {
                assert_eq!(result.unwrap(), "current");
                break;
            }
            assert!(std::time::Instant::now() < deadline);
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    #[test]
    fn cancelled_session_lookup_keeps_draft_and_ignores_late_metadata() {
        use std::io::{BufRead, BufReader, Write};
        let (_home, mut app, _, old) = super::super::tests::follow_up_window(4096);
        app.chat.busy = false;
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        app.source = Source::panel_fixture(format!("http://{}", listener.local_addr().unwrap()));
        let (release, hold) = sync_channel(1);
        let server = std::thread::spawn(move || {
            let (mut socket, _) = listener.accept().unwrap();
            socket.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
            for line in BufReader::new(&socket).lines() {
                if line.unwrap().is_empty() {
                    break;
                }
            }
            hold.recv_timeout(Duration::from_secs(5)).unwrap();
            let body =
                serde_json::to_string(&rook_store::SessionMeta::new(42, "late", "/workspace", 0)).unwrap();
            write!(socket,"HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\nContent-Type: application/json\r\n\r\n{body}",body.len()).unwrap();
        });
        app.command(&format!("session {}", rook_store::format_session_id(42)));
        assert!(app.switching());
        app.chat.input.set("draft");
        app.send();
        assert_eq!(app.chat.input.as_str(), "draft");
        app.on_key(crossterm::event::KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
        assert!(!app.switching());
        release.send(()).unwrap();
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        while app.switch_read.pending.is_some() {
            app.poll_chat_reads();
            assert!(std::time::Instant::now() < deadline);
            std::thread::sleep(Duration::from_millis(5));
        }
        server.join().unwrap();
        assert_eq!(app.chat.session, Some(old));
        assert_eq!(app.chat.input.as_str(), "draft");
    }

    #[test]
    fn delayed_daemon_history_precedes_live_rows_and_preserves_links_and_draft() {
        use std::io::{BufRead, BufReader, Write};
        let (_home, mut app, rook, session) = super::super::tests::follow_up_window(4096);
        let seq = rook.log(session, rook_store::EventKind::UserMessage, "", "saved question").unwrap();
        rook.log(session, rook_store::EventKind::AssistantMessage, "", "duplicate live row").unwrap();
        let body =
            serde_json::to_string(&rook_proto::Page::new(rook.transcript(session, seq, 2, 4000).unwrap()))
                .unwrap();
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        app.source = Source::panel_fixture(format!("http://{}", listener.local_addr().unwrap()));
        let (release, hold) = sync_channel(1);
        let server = std::thread::spawn(move || {
            // Neither HTTP response can arrive until the UI processes live input.
            hold.recv_timeout(Duration::from_secs(5)).unwrap();
            for _ in 0..2 {
                let (mut socket, _) = listener.accept().unwrap();
                socket.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
                let mut reader = BufReader::new(&socket);
                let mut path = String::new();
                reader.read_line(&mut path).unwrap();
                for line in reader.lines() {
                    if line.unwrap().is_empty() {
                        break;
                    }
                }
                let data = if path.contains("/transcript?") {
                    body.as_str()
                } else {
                    r#"{"type":"error","message":"no extensions"}"#
                };
                write!(socket,"HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\nContent-Type: application/json\r\n\r\n{data}",data.len()).unwrap();
            }
        });
        app.recall_conversation(session, Some(seq + 1));
        app.chat.input.set("draft");
        app.chat.push("text", "live answer");
        app.chat.tool_done("read_file", false, Some(91));
        app.chat.tool_selected = Some(1);
        release.send(()).unwrap();
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        while app.chat.reads.history.pending.is_some() || app.chat.reads.extensions.pending.is_some() {
            app.poll_chat_reads();
            assert!(std::time::Instant::now() < deadline);
            std::thread::sleep(Duration::from_millis(5));
        }
        server.join().unwrap();
        assert_eq!(app.chat.log.len(), 3, "{:?}", app.chat.log);
        assert_eq!(app.chat.log[0].1, "saved question");
        assert_eq!(app.chat.log[1].1, "live answer");
        assert_eq!(app.chat.selected_tool(), Some((2, session, 91)));
        assert_eq!(app.chat.input.as_str(), "draft");
    }
}
