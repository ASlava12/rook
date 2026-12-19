use super::*;
use crate::source::Source;
use rook_core::config::edit::Editor;
use rook_core::model_selection::{Receipt, Request as SelectionRequest, View};
use rook_core::models::Answered;
use rook_llm::Effort;
use std::sync::mpsc::{Receiver, TryRecvError, sync_channel};
use std::time::Instant;

pub(super) fn picker_rates(input: Option<f64>, output: Option<f64>) -> String {
    fn one(v: Option<f64>) -> String {
        match v {
            Some(x) if x.is_finite() && x >= 0.0 => {
                if x == 0.0 {
                    "0".to_string()
                } else if !(1e-3..1e6).contains(&x) {
                    format!("{:.2e}", x)
                } else {
                    x.to_string()
                }
            }
            _ => "?".to_string(),
        }
    }

    let i = one(input);
    let o = one(output);
    if i == "?" && o == "?" {
        return String::new();
    }
    format!("USD/M in {} out {}", i, o)
}

type Answers = Result<Vec<Answered>>;

struct SelectionWrite {
    epoch: u64,
    session: u128,
    answer: Receiver<Result<Receipt>>,
}

fn checked_receipt(request: &SelectionRequest, receipt: Receipt) -> Result<Receipt> {
    anyhow::ensure!(
        receipt.id == request.id
            && receipt.model == request.model
            && receipt.effort == request.effort
            && receipt.expected_revision == request.expected_revision
            && request.expected_revision.checked_add(1) == Some(receipt.revision)
            && receipt.status == "queued",
        "model selection acknowledgement did not match the request"
    );
    Ok(receipt)
}

struct SettingsRead {
    owner: (u64, u128),
    answer: Receiver<Result<View>>,
    obsolete: bool,
}

fn read_selection(source: &Source, session: u128) -> Result<Receiver<Result<View>>> {
    let reader = source.panel_reader()?;
    let (send, receive) = sync_channel(1);
    std::thread::Builder::new().name("model-selection-read".into()).spawn(move || {
        let _ = send.send(reader.model_selection(session));
    })?;
    Ok(receive)
}

#[derive(Default)]
pub(super) struct Picker {
    // An explicit choice before the first prompt belongs only to that new chat.
    pub(super) initial: Option<(String, Option<Effort>)>,
    saving: Option<SelectionWrite>,
    // A lost response can follow a committed selection. Keep the draft
    // scoped to its session until another explicit pick is acknowledged.
    pub(super) unconfirmed: std::collections::BTreeSet<u128>,
    settings: Option<SettingsRead>,
    queued_settings: Option<(u64, u128)>,
    pending: Option<CatalogRead>,
    pub(super) revision: Option<(u64, u128, u64)>,
    pub(super) navigated: bool,
    reading_revision: Option<(u64, u128, Receiver<Result<View>>)>,
    received: Option<Instant>,
    pub(super) page: usize,
    size: usize,
    cursor: Option<usize>,
    filter: Option<CatalogFilter>,
    lost_selection: bool,
    draft: Option<Draft>,
    pub(super) effort: Option<rook_llm::Effort>,
}

struct CatalogRead {
    epoch: u64,
    obsolete: bool,
    answer: Receiver<Answers>,
}

impl CatalogRead {
    fn new(epoch: u64, answer: Receiver<Answers>) -> Self {
        Self { epoch, obsolete: false, answer }
    }
}

struct CatalogFilter {
    query: String,
    indices: Vec<usize>,
}

fn matches_for(ids: &[String], query: &str) -> Vec<usize> {
    let tokens: Vec<_> = query.split_whitespace().map(str::to_lowercase).collect();
    if tokens.is_empty() {
        return (0..ids.len()).collect();
    }
    ids.iter()
        .enumerate()
        .filter_map(|(i, id)| {
            let lower = id.to_lowercase();
            tokens.iter().all(|t| lower.contains(t)).then_some(i)
        })
        .collect()
}

struct Draft {
    source: String,
    endpoint: String,
    id: String,
    alias: String,
    preview: Option<Editor>,
    note: String,
}

impl Draft {
    fn prepare(&mut self, path: std::path::PathBuf) -> Result<(), String> {
        let mut editor = Editor::open(path)?;
        editor.add_advertised(&self.source, &self.endpoint, &self.id, &self.alias)?;
        self.preview = Some(editor);
        Ok(())
    }
}

impl Picker {
    pub(super) fn filtering(&self) -> bool {
        self.filter.is_some() && self.draft.is_none()
    }

    fn index(&self, rank: usize) -> Option<usize> {
        match &self.filter {
            None => Some(rank),
            Some(filter) => filter.indices.get(rank).copied(),
        }
    }

    fn leave_catalog(&mut self) {
        self.cursor = None;
        self.filter = None;
        self.lost_selection = false;
    }

    pub(super) fn editing(&self) -> bool {
        self.draft.is_some()
    }

    pub(super) fn draw_draft(&self, f: &mut Frame, area: Rect) -> bool {
        let Some(draft) = &self.draft else { return false };
        let action = if draft.preview.is_some() {
            "y saves this alias to config.toml · Esc cancels"
        } else {
            "Type a new alias · Enter previews · Esc cancels"
        };
        let text = format!(
            "{action}\n\nAlias     {}\nEndpoint  {}\nModel     {:?}\n\n{}",
            draft.alias, draft.endpoint, draft.id, draft.note
        );
        f.render_widget(Paragraph::new(text).wrap(Wrap { trim: false }).block(bordered(" add model ")), area);
        true
    }
}

fn recheck(source: Source, offline: bool) -> Answers {
    match source {
        Source::Daemon(daemon) if offline => daemon.offline_models(),
        Source::Daemon(daemon) => daemon.recheck_models(),
        Source::Local(rook) => {
            let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build()?;
            let vault = rook_core::Vault::load().unwrap_or_else(|_| rook_core::Vault::empty());
            if offline {
                return Ok(rook_core::models::offline_catalog(
                    &rook.config,
                    &vault,
                    &rook_core::paths::home().join("cache"),
                ));
            }
            Ok(runtime.block_on(rook_core::models::recheck(&rook.config, &vault)))
        }
    }
}

fn refresh(source: &Source, offline: bool) -> Result<Receiver<Answers>> {
    let source = source.reader()?;
    let (tx, rx) = sync_channel(1);
    std::thread::Builder::new().name("rook-models-refresh".into()).spawn(move || {
        let _ = tx.send(recheck(source, offline));
    })?;
    Ok(rx)
}

pub(super) fn cycle_level(current: Effort, allowed: Option<&[Effort]>) -> Option<Effort> {
    let all = Effort::ALL;
    let start = all.iter().position(|&e| e == current)?;
    (1..=all.len())
        .map(|offset| all[(start + offset) % all.len()])
        .find(|candidate| allowed.is_none_or(|levels| levels.contains(candidate)))
}

fn levels(answer: Option<&Answered>) -> Option<&[Effort]> {
    let answer = answer?;
    if answer.configured_reasoning == Some(false) {
        return Some(&[]);
    }
    answer.configured_levels.as_deref()
}

impl App {
    fn pending_effort(&self, answer: Option<&Answered>) -> Option<Effort> {
        self.picker.effort.filter(|level| levels(answer).is_none_or(|list| list.contains(level)))
    }

    pub(super) fn preview_effort(&mut self) {
        if self.picker.cursor.is_some() {
            self.endpoint_note = "Tab to change effort for a configured alias".into();
            return;
        }
        let answer = self.catalog_answer();
        let current = self.pending_effort(answer).unwrap_or_else(|| self.shared.effort.get());
        self.picker.effort = cycle_level(current, levels(answer));
        // Previewing effort is an explicit choice of the highlighted alias.
        self.picker.navigated |= self.picker.effort.is_some();
    }

    pub(super) fn effort_label(&self) -> String {
        let answer = self.catalog_answer();
        if answer.is_some_and(|a| a.configured_reasoning == Some(false)) {
            return "unavailable".into();
        }
        if levels(answer) == Some(&[][..]) {
            return "no adjustable levels".into();
        }
        if let Some(level) = self.pending_effort(answer) {
            return format!("{} (Enter to save)", level.as_str());
        }
        let requested = self.shared.effort.get();
        if levels(answer).is_some_and(|list| !list.contains(&requested)) {
            return format!("{} requested (not listed)", requested.as_str());
        }
        requested.as_str().into()
    }

    fn catalog_answer(&self) -> Option<&Answered> {
        self.endpoint_state
            .selected()
            .and_then(|i| self.endpoints.get(i))
            .and_then(|name| self.endpoint_says.get(name))
    }

    // Background settings and snapshot updates can reorder aliases without
    // delivering a fresh catalog. Never use an old filter against another alias.
    pub(super) fn replace_aliases(&mut self, names: Vec<String>) {
        if self.endpoints != names {
            let present = names.iter().collect::<std::collections::HashSet<_>>();
            self.endpoint_says.retain(|name, _| present.contains(name));
            if let Some(read) = &mut self.picker.pending {
                // Keep one worker in flight, but never let its reply roll back
                // a newer alias list. A pure reorder preserves model identity.
                read.obsolete |= self.endpoints.len() != names.len()
                    || self.endpoints.iter().any(|name| !present.contains(name));
            }
        }
        let current = self.endpoint_state.selected().and_then(|i| self.endpoints.get(i));
        let next = current.and_then(|name| names.iter().position(|n| n == name));
        if current.is_some() && next.is_none() && self.overlay == Some(Overlay::Models) {
            self.picker.leave_catalog();
            self.picker.draft = None;
            self.picker.page = 0;
            self.picker.lost_selection = true;
            self.picker.effort = None;
            self.endpoint_note = "Alias removed. Navigate to a model before selecting.".into();
        }
        self.endpoint_state.select(next);
        self.endpoints = names;
    }

    pub(super) fn filter_text(&mut self, text: &str) {
        let Some(filter) = self.picker.filter.as_ref().filter(|_| !self.picker.editing()) else {
            return;
        };
        let mut query = filter.query.clone();
        if text.is_empty() {
            query.pop();
        } else {
            for c in text.chars() {
                if query.len() + c.len_utf8() > 256 {
                    break;
                }
                query.push(if c.is_control() { ' ' } else { c });
            }
        }
        self.set_filter(query);
    }

    fn set_filter(&mut self, query: String) {
        let Some(answer) = self.catalog_answer() else { return };
        let indices = matches_for(&answer.serving, &query);
        self.picker.filter = Some(CatalogFilter { query, indices });
        self.picker.cursor = Some(0);
        self.picker.page = 0;
        self.picker.navigated = true;
        self.picker.lost_selection = false;
    }

    pub(super) fn catalog_key(&mut self, key: KeyCode) -> bool {
        if self.picker.filtering() {
            match key {
                KeyCode::Char(c) => {
                    self.filter_text(&c.to_string());
                    return true;
                }
                KeyCode::Backspace => {
                    self.filter_text("");
                    return true;
                }
                KeyCode::Esc => {
                    let at = self.picker.cursor.and_then(|rank| self.picker.index(rank));
                    self.picker.filter = None;
                    self.picker.cursor = Some(at.unwrap_or(0));
                    return true;
                }
                _ => {}
            }
        } else if key == KeyCode::Char('/') {
            if self.picker.size > 0 && self.catalog_answer().is_some_and(|a| !a.serving.is_empty()) {
                self.set_filter(String::new());
            } else {
                self.endpoint_note = "Load a catalog with o or r first, or enlarge the window".into();
            }
            return true;
        }
        if self.picker.lost_selection {
            if key == KeyCode::Enter {
                self.endpoint_note = "Catalog changed. Navigate to a model before selecting.".into();
                return true;
            }
            if matches!(
                key,
                KeyCode::Up
                    | KeyCode::Down
                    | KeyCode::Char('j' | 'k')
                    | KeyCode::Tab
                    | KeyCode::Home
                    | KeyCode::PageUp
                    | KeyCode::PageDown
                    | KeyCode::End
            ) {
                self.picker.lost_selection = false;
            }
        }
        if matches!(key, KeyCode::Tab | KeyCode::Left | KeyCode::Right) {
            self.picker.navigated = true;
        }
        if key == KeyCode::Tab {
            if self.picker.cursor.is_some() {
                self.picker.leave_catalog();
            } else if self.picker.size > 0 && self.catalog_answer().is_some_and(|a| !a.serving.is_empty()) {
                self.picker.cursor = Some(self.picker.page.saturating_mul(self.picker.size));
            } else {
                self.endpoint_note = "Press r to refresh or enlarge the window".into();
            }
            return true;
        }
        let Some(at) = self.picker.cursor else { return false };
        if key == KeyCode::Esc {
            self.picker.leave_catalog();
            return true;
        }
        let Some(answer) = self.catalog_answer() else {
            self.picker.leave_catalog();
            return true;
        };
        let len = self.picker.filter.as_ref().map_or(answer.serving.len(), |f| f.indices.len());
        let size = self.picker.size;
        if size == 0 || at >= len {
            return true;
        }
        let next = match key {
            KeyCode::Up | KeyCode::Char('k') => at.saturating_sub(1),
            KeyCode::Down | KeyCode::Char('j') => (at + 1).min(len - 1),
            KeyCode::Left | KeyCode::PageUp => at.saturating_sub(size),
            KeyCode::Right | KeyCode::PageDown => (at + size).min(len - 1),
            KeyCode::Home => 0,
            KeyCode::End => len - 1,
            KeyCode::Enter => {
                if self.chat.busy || self.chat.prompt_retry.pending() {
                    self.endpoint_note =
                        "Finish the active turn or resolve the pending submission first".into();
                    return true;
                }
                if self.picker.pending.is_some() {
                    self.endpoint_note = "Wait for the refresh to finish".into();
                    return true;
                }
                let Some(id) = self.picker.index(at).and_then(|i| answer.serving.get(i)) else { return true };
                let existing = if answer.configured_model == *id {
                    self.endpoint_state.selected()
                } else {
                    self.endpoints.iter().position(|name| {
                        self.endpoint_says.get(name).is_some_and(|a| {
                            a.configured_model == *id
                                && (a.name == answer.name
                                    || (!a.endpoint.is_empty() && a.endpoint == answer.endpoint))
                        })
                    })
                };
                if let Some(i) = existing {
                    self.endpoint_state.select(Some(i));
                    self.picker.leave_catalog();
                    self.endpoint_note = "Already configured · Enter selects the highlighted alias".into();
                } else if answer.endpoint.is_empty() {
                    self.endpoint_note =
                        "Adding an alias requires a named [endpoints] entry and a current daemon".into();
                } else {
                    self.picker.draft = Some(Draft {
                        source: answer.name.clone(),
                        endpoint: answer.endpoint.clone(),
                        id: id.clone(),
                        alias: String::new(),
                        preview: None,
                        note: String::new(),
                    });
                }
                return true;
            }
            KeyCode::Char('r' | 'e' | 'q') => return false,
            _ => return true,
        };
        self.picker.cursor = Some(next);
        true
    }

    pub(super) fn alias_key(&mut self, key: KeyCode) {
        let Some(mut draft) = self.picker.draft.take() else { return };
        match key {
            KeyCode::Esc => return,
            KeyCode::Char('y') if draft.preview.is_some() => {
                if self.chat.busy || self.chat.prompt_retry.pending() {
                    draft.note = "Finish the turn or resolve the saved submission first.".into();
                    self.picker.draft = Some(draft);
                    return;
                }
                let Some(mut editor) = draft.preview.take() else { return };
                match editor.save() {
                    Err(_) => {
                        draft.note = "Could not save. Check the configuration and preview again.".into()
                    }
                    Ok(()) => {
                        if let Source::Local(rook) = &self.source {
                            let mut updated = rook.for_workspace(rook.workspace.clone());
                            updated.config.models.insert(
                                draft.alias.clone(),
                                rook_core::config::ModelSource {
                                    endpoint: draft.endpoint,
                                    model: draft.id,
                                    ..Default::default()
                                },
                            );
                            self.source = Source::Local(Arc::new(updated));
                            self.refresh = super::refresh::Refresh::new(&self.source);
                        }
                        self.picker.leave_catalog();
                        self.picker.page = 0;
                        self.endpoints.retain(|name| name != &draft.alias);
                        self.endpoints.push(draft.alias.clone());
                        self.endpoint_state.select(Some(self.endpoints.len() - 1));
                        self.endpoint_note = format!("Saved {} · Enter selects it", draft.alias);
                        self.chat.push("stat", &self.endpoint_note);
                        return;
                    }
                }
            }
            _ if draft.preview.is_some() => {}
            KeyCode::Enter => {
                draft.note = draft.prepare(rook_core::paths::config_file()).err().unwrap_or_default();
            }
            KeyCode::Char(c)
                if draft.alias.len() < 64 && (c.is_ascii_alphanumeric() || matches!(c, '-' | '_')) =>
            {
                draft.alias.push(c);
                draft.note.clear();
            }
            KeyCode::Backspace => {
                draft.alias.pop();
            }
            _ => {}
        }
        self.picker.draft = Some(draft);
    }

    // Pin what this window saw before the user browses. Reading a fresh
    // revision on Enter would overwrite a choice made in another window.
    fn read_picker_revision(&mut self) {
        self.picker.revision = None;
        let Some(session) = self.chat.session else { return };
        if let Source::Local(rook) = &self.source {
            match rook.model_selection(session) {
                Ok(view) => self.apply_picker_view(session, view),
                Err(error) => self.endpoint_note = error.to_string(),
            }
            return;
        }
        if self
            .picker
            .reading_revision
            .as_ref()
            .is_some_and(|(epoch, id, _)| *epoch == self.connection_epoch && *id == session)
        {
            return;
        }
        match read_selection(&self.source, session) {
            Ok(rx) => self.picker.reading_revision = Some((self.connection_epoch, session, rx)),
            Err(error) => self.endpoint_note = error.to_string(),
        }
    }

    pub(super) fn picker_revision(&self, session: u128) -> Result<u64> {
        self.picker
            .revision
            .filter(|(epoch, id, _)| *epoch == self.connection_epoch && *id == session)
            .map(|(_, _, rev)| rev)
            .ok_or_else(|| {
                anyhow::anyhow!("Session selection unavailable. Wait for the daemon or reopen the picker.")
            })
    }

    // A daemon supplies its own settings on attach. A local session has
    // no handshake, so restore its queued choice before the next prompt.
    pub(super) fn restore_local_selection(&mut self, session: u128) {
        let Source::Local(rook) = &self.source else { return };
        let selection = match rook.model_selection(session) {
            Ok(view) => Some(view),
            Err(error) => {
                self.chat.push("err", &format!("Could not restore model selection: {error}"));
                None
            }
        };
        let alias = selection.as_ref().and_then(|view| view.selected.as_deref());
        self.model = rook.config.agent.model.clone();
        let name = alias.unwrap_or(&self.model);
        self.context_window = rook
            .config
            .models
            .get(name)
            .and_then(|m| m.context_window)
            .or(rook.config.agent.context_window)
            .unwrap_or(0);
        self.chat.carried = 0;
        self.chat.spent = None;
        self.chat.last_effort = None;
        self.shared.effort.set(
            selection
                .as_ref()
                .and_then(|view| view.selected_effort)
                .unwrap_or_else(|| rook.config.agent.effort()),
        );
        *self.shared.model.borrow_mut() = selection.and_then(|view| view.selected);
        self.endpoint_note.clear();
    }

    pub(super) fn open_models(&mut self) {
        self.picker.navigated = false;
        self.picker.leave_catalog();
        self.picker.draft = None;
        let running = self.shared.model.borrow();
        let name = running.as_ref().unwrap_or(&self.model);
        let current = self.endpoints.iter().position(|n| n == name);
        if running.is_some() && current.is_none() {
            self.picker.lost_selection = true;
            self.endpoint_note = format!("{name} is unavailable. Navigate to a model before selecting.");
        }
        self.endpoint_state.select(current.or_else(|| (!self.endpoints.is_empty()).then_some(0)));
        self.picker.page = 0;
        self.picker.effort = None;
        self.overlay = Some(Overlay::Models);
        drop(running);
        if !self.saving_model() {
            self.read_picker_revision();
        }
    }

    fn apply_picker_view(&mut self, session: u128, view: View) {
        if self.chat.session != Some(session) || self.overlay != Some(Overlay::Models) {
            return;
        }
        self.invalidate_settings_read();
        self.picker.revision = Some((self.connection_epoch, session, view.revision));
        if let Some(effort) = view.selected_effort {
            self.shared.effort.set(effort);
        }
        if let Some(alias) = view.selected {
            self.endpoint_note = format!("selected {alias}, revision {}", view.revision);
            if !self.picker.navigated {
                let current = self.endpoints.iter().position(|name| name == &alias);
                self.endpoint_state.select(current);
                self.picker.lost_selection = current.is_none();
                if self.picker.lost_selection {
                    self.endpoint_note =
                        format!("{alias} is unavailable. Navigate to a model before selecting.");
                }
            }
            *self.shared.model.borrow_mut() = Some(alias);
        }
    }

    pub(super) fn load_catalog(&mut self, offline: bool) {
        if self.picker.pending.is_some() {
            return;
        }
        match refresh(&self.source, offline) {
            Ok(rx) => {
                self.picker.pending = Some(CatalogRead::new(self.connection_epoch, rx));
                self.endpoint_note = if offline { "reading cache…" } else { "refreshing…" }.into();
            }
            Err(error) => self.endpoint_note = error.to_string(),
        }
    }

    pub(super) fn invalidate_settings_read(&mut self) {
        if let Some(read) = &mut self.picker.settings {
            read.obsolete = true;
        }
        self.picker.queued_settings = None;
    }

    // Display the socket settings immediately. A persisted choice may supersede
    // them, but a slow HTTP read must never hold up keyboard or mouse events.
    pub(super) fn settings_selection(&mut self) -> Option<View> {
        self.invalidate_settings_read();
        let session = self.chat.session?;
        if let Source::Local(rook) = &self.source {
            return rook.model_selection(session).ok();
        }
        let owner = (self.connection_epoch, session);
        if self.picker.settings.is_some() {
            self.picker.queued_settings = Some(owner);
        } else if let Ok(answer) = read_selection(&self.source, session) {
            self.picker.settings = Some(SettingsRead { owner, answer, obsolete: false });
        }
        None
    }

    fn poll_settings(&mut self) {
        let Some(read) = &self.picker.settings else { return };
        let result = read.answer.try_recv();
        if matches!(result, Err(TryRecvError::Empty)) {
            return;
        }
        let owner = self.chat.session.map(|session| (self.connection_epoch, session));
        if !read.obsolete
            && Some(read.owner) == owner
            && let Ok(Ok(view)) = result
        {
            if let Some(alias) = view.selected {
                *self.shared.model.borrow_mut() = Some(alias);
            }
            if let Some(effort) = view.selected_effort {
                self.shared.effort.set(effort);
            }
        }
        self.picker.settings = None;
        if let Some(next) = self.picker.queued_settings.take()
            && Some(next) == owner
        {
            self.settings_selection();
        }
    }

    pub(super) fn saving_model(&self) -> bool {
        self.picker.saving.as_ref().is_some_and(|write| self.chat.session == Some(write.session))
    }

    pub(super) fn choose_model(&mut self, name: &str) {
        if let Some(session) = self.chat.session
            && self.overlay == Some(Overlay::Models)
            && self.picker.unconfirmed.contains(&session)
            && self.picker_revision(session).is_err()
        {
            self.endpoint_note = "Checking current selection. Confirm the model again after refresh.".into();
            self.read_picker_revision();
            return;
        }
        let effort = if self.overlay == Some(Overlay::Models) {
            self.pending_effort(self.endpoint_says.get(name))
        } else {
            None
        };
        if let Some(session) = self.chat.session
            && matches!(self.source, Source::Daemon(_))
        {
            if let Err(error) = self.begin_selection(session, name, effort) {
                self.endpoint_note = error.to_string();
                self.chat.push("err", &self.endpoint_note);
            }
        } else if self.run_on_with_effort(name, effort) {
            self.picker.effort = None;
            self.overlay = None;
        }
    }

    fn begin_selection(&mut self, session: u128, name: &str, effort: Option<rook_llm::Effort>) -> Result<()> {
        anyhow::ensure!(self.picker.saving.is_none(), "Another model selection is still pending");
        let pinned =
            if self.overlay == Some(Overlay::Models) { Some(self.picker_revision(session)?) } else { None };
        let model = name.to_owned();
        let source = self.source.panel_reader()?;
        let (send, answer) = sync_channel(1);
        std::thread::Builder::new().name("model-selection-save".into()).spawn(move || {
            let save = || {
                // A direct command has no earlier view. Picker choices must
                // preserve the revision seen before the operator started browsing.
                let expected_revision = match pinned {
                    Some(revision) => revision,
                    None => source.model_selection(session)?.revision,
                };
                let request = SelectionRequest {
                    model,
                    expected_revision,
                    effort,
                    id: rook_store::format_session_id(rook_store::new_session_id()),
                };
                checked_receipt(&request, source.select_model(session, &request)?)
            };
            let _ = send.send(save());
        })?;
        self.picker.unconfirmed.insert(session);
        self.picker.saving = Some(SelectionWrite { epoch: self.connection_epoch, session, answer });
        if pinned.is_some() {
            self.endpoint_note = format!("Saving {name} ... Esc hides this panel");
        } else {
            self.chat.push("stat", &format!("Saving model {name} ..."));
        }
        Ok(())
    }

    fn poll_selection(&mut self) {
        let Some(write) = self.picker.saving.take() else { return };
        let result = match write.answer.try_recv() {
            Err(TryRecvError::Empty) => {
                self.picker.saving = Some(write);
                return;
            }
            Err(TryRecvError::Disconnected) => Err(anyhow::anyhow!("selection worker interrupted")),
            Ok(result) => result,
        };
        if self.chat.session != Some(write.session) {
            return;
        }
        if self.connection_epoch != write.epoch {
            if self.overlay == Some(Overlay::Models) {
                self.read_picker_revision();
            }
            return;
        }
        match result {
            Ok(receipt) => {
                self.picker.revision = Some((write.epoch, write.session, receipt.revision));
                self.accept_selection(receipt);
                if self.overlay == Some(Overlay::Models) {
                    self.picker.effort = None;
                    self.overlay = None;
                }
            }
            Err(error) => {
                // A timeout may follow a committed write. Never replay it automatically.
                self.picker.revision = None;
                self.endpoint_note = format!("Selection unconfirmed. Select again with /model. {error}");
                self.chat.push("err", &self.endpoint_note);
            }
        }
    }

    pub(super) fn poll_models(&mut self) {
        self.poll_selection();
        self.poll_settings();
        if let Some((epoch, id, rx)) = self.picker.reading_revision.take()
            && epoch == self.connection_epoch
            && self.chat.session == Some(id)
            && self.overlay == Some(Overlay::Models)
        {
            match rx.try_recv() {
                Err(TryRecvError::Empty) => self.picker.reading_revision = Some((epoch, id, rx)),
                Ok(Ok(view)) => self.apply_picker_view(id, view),
                Ok(Err(error)) => self.endpoint_note = error.to_string(),
                Err(TryRecvError::Disconnected) => {
                    self.endpoint_note = "Session selection read interrupted".into()
                }
            }
        }
        let Some(read) = &self.picker.pending else { return };
        let result = match read.answer.try_recv() {
            Err(TryRecvError::Empty) => return,
            Err(TryRecvError::Disconnected) => Err(anyhow::anyhow!("model refresh interrupted")),
            Ok(result) => result,
        };
        let obsolete = read.obsolete || read.epoch != self.connection_epoch;
        self.picker.pending = None;
        if obsolete {
            if self.overlay == Some(Overlay::Models) && !self.picker.lost_selection {
                self.endpoint_note =
                    "Catalog changed during refresh. Press r to reload or o for cache.".into();
            }
            return;
        }
        match result {
            Err(error) => {
                self.endpoint_note = format!("refresh failed · previous results retained · {error}")
            }
            Ok(answers) => {
                let current = self.endpoint_state.selected().and_then(|i| self.endpoints.get(i)).cloned();
                let focused = self.picker.cursor.is_some();
                let before = self.catalog_answer();
                let old_id = self
                    .picker
                    .cursor
                    .and_then(|rank| self.picker.index(rank))
                    .and_then(|i| before?.serving.get(i));
                let same = answers.iter().position(|a| Some(&a.name) == current.as_ref());
                let answer = same.and_then(|i| answers.get(i));
                let changed_alias = before.zip(answer).is_some_and(|(old, new)| {
                    old.endpoint != new.endpoint || old.configured_model != new.configured_model
                });
                let kept = answer
                    .filter(|a| before.is_some_and(|b| b.endpoint == a.endpoint))
                    .and_then(|a| a.serving.iter().position(|id| Some(id) == old_id));
                if let Some(filter) = &mut self.picker.filter {
                    filter.indices =
                        answer.map(|a| matches_for(&a.serving, &filter.query)).unwrap_or_default();
                }
                let rank = kept.and_then(|i| match &self.picker.filter {
                    Some(filter) => filter.indices.iter().position(|&index| index == i),
                    None => Some(i),
                });
                self.endpoints = answers.iter().map(|a| a.name.clone()).collect();
                self.endpoint_state.select(same.or_else(|| (!self.endpoints.is_empty()).then_some(0)));
                self.picker.page = 0;
                if focused {
                    if answer.is_none_or(|a| a.serving.is_empty()) {
                        self.picker.leave_catalog();
                    } else {
                        self.picker.cursor = Some(rank.unwrap_or(0));
                    }
                }
                self.picker.lost_selection |= (focused && rank.is_none())
                    || (current.is_some() && same.is_none())
                    || (!focused && changed_alias);
                self.picker.received = Some(Instant::now());
                let answering = answers.iter().filter(|a| a.answering()).count();
                self.endpoint_note = if answers.first().is_some_and(|a| a.offline) {
                    "offline · reachability unknown".into()
                } else {
                    format!("{answering} of {} answering", answers.len())
                };
                if self.picker.lost_selection {
                    self.picker.effort = None;
                    self.endpoint_note = "Catalog changed. Navigate to a model before selecting.".into();
                }
                self.endpoint_says = answers.into_iter().map(|a| (a.name.clone(), a)).collect();
            }
        }
    }

    pub(super) fn draw_catalog(&mut self, f: &mut Frame, area: Rect) -> Rect {
        self.picker.size = 0;
        let Some(answer) = self
            .endpoint_state
            .selected()
            .and_then(|i| self.endpoints.get(i))
            .and_then(|name| self.endpoint_says.get(name))
        else {
            return area;
        };
        if area.height < 9 || answer.serving.is_empty() {
            return area;
        }
        let len = self.picker.filter.as_ref().map_or(answer.serving.len(), |f| f.indices.len());
        let count = usize::from((area.height / 2).saturating_sub(2)).min(len.max(1));
        let [aliases, catalog] =
            Layout::vertical([Constraint::Min(3), Constraint::Length(count as u16 + 2)]).areas(area);
        self.picker.size = count;
        if let Some(i) = self.picker.cursor {
            self.picker.page = i / count;
        }
        let pages = len.div_ceil(count).max(1);
        self.picker.page = self.picker.page.min(pages - 1);
        let age = self.picker.received.map(|at| at.elapsed().as_secs()).unwrap_or_default();
        let origin = if answer.stale {
            "stale cache"
        } else if answer.offline {
            "cache"
        } else {
            "advertised"
        };
        let age = age.saturating_add(answer.cache_age_secs.unwrap_or_default());
        let title = match &self.picker.filter {
            Some(filter) => format!(
                " /{} · {len} matches · Esc clears · {}/{} ",
                filter.query,
                self.picker.page + 1,
                pages
            ),
            None => format!(
                " {origin} · observed {age}s ago · / search · Tab focus · {}/{} ",
                self.picker.page + 1,
                pages
            ),
        };
        if len == 0 {
            f.render_widget(Paragraph::new("No matches").block(bordered(&title)), catalog);
            return aliases;
        }
        let lines = (count * self.picker.page..len).take(count).filter_map(|rank| {
            let i = self.picker.index(rank)?;
            let id = answer.serving.get(i)?;
            let detail = answer.details.get(i);
            let ctx = detail.and_then(|m| m.context).map(|w| w.to_string()).unwrap_or_else(|| "?".into());
            let flag = |value| match value {
                Some(true) => "yes",
                Some(false) => "no",
                None => "?",
            };
            let tools = flag(detail.and_then(|m| m.tools));
            let reasoning = flag(detail.and_then(|m| m.reasoning));
            let name: String = id.chars().take(256).map(|c| if c.is_control() { ' ' } else { c }).collect();
            let source = if answer.endpoint.is_empty() { &answer.name } else { &answer.endpoint };
            let item = ListItem::new(format!(
                "{source} · {name}   ctx {ctx}   tools {tools}   reasoning {reasoning}"
            ));
            Some(if self.picker.cursor == Some(rank) && !self.picker.lost_selection {
                item.style(Style::default().add_modifier(Modifier::REVERSED))
            } else {
                item
            })
        });
        f.render_widget(List::new(lines).block(bordered(&title)), catalog);
        aliases
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Write};

    #[test]
    fn effort_preview_respects_the_destination_and_preserves_session_preferences() {
        let (_home, mut app, _, _) = super::super::tests::follow_up_window(4096);
        app.chat.busy = false;
        app.endpoints = vec!["first".into(), "second".into()];
        app.shared.effort.set(Effort::Low);
        app.open_models();
        let key = |code| event::KeyEvent::new(code, KeyModifiers::NONE);
        let mut answer: Answered = serde_json::from_value(serde_json::json!({
            "name":"first", "serving":[], "took_ms":1
        }))
        .unwrap();
        answer.configured_levels = Some(vec![Effort::Low, Effort::XHigh]);
        app.endpoint_says.insert("first".into(), answer.clone());
        answer.configured_reasoning = Some(false);
        answer.name = "second".into();
        app.endpoint_says.insert("second".into(), answer);
        app.on_key(key(KeyCode::Char('e')));
        assert_eq!(app.picker.effort, Some(Effort::XHigh));
        app.on_key(key(KeyCode::Down));
        assert_eq!(app.effort_label(), "unavailable");
        assert_eq!(app.pending_effort(app.catalog_answer()), None);
        app.on_key(key(KeyCode::Char('e')));
        assert_eq!(app.picker.effort, None);
        assert_eq!(app.shared.effort.get(), Effort::Low);
        assert_eq!(cycle_level(Effort::Max, None), Some(Effort::Low));
        assert_eq!(cycle_level(Effort::XHigh, Some(&[Effort::Low, Effort::XHigh])), Some(Effort::Low));
        assert_eq!(cycle_level(Effort::High, Some(&[])), None);
    }

    #[test]
    fn late_catalog_cannot_restore_removed_aliases() {
        let (_home, mut app, _, _) = super::super::tests::follow_up_window(4096);
        let response = |name: &str| -> Answered {
            serde_json::from_value(serde_json::json!({
                "name":name, "endpoint":"lab", "configured_model":"m1", "serving":["vendor/qwen"], "took_ms":1
            }))
            .unwrap()
        };
        app.chat.busy = false;
        app.endpoints = vec!["first".into(), "second".into()];
        app.endpoint_says.insert("first".into(), response("first"));
        app.open_models();
        app.endpoint_state.select(Some(1));
        let epoch = app.connection_epoch;
        let (send, rx) = sync_channel(1);
        app.picker.pending = Some(CatalogRead::new(app.connection_epoch, rx));
        app.replace_aliases(vec!["second".into()]);
        send.send(Ok(vec![response("first"), response("second")])).unwrap();
        app.poll_models();
        assert_eq!(app.connection_epoch, epoch);
        assert_eq!(app.endpoints, ["second"]);
        assert_eq!(app.endpoint_state.selected(), Some(0));
        assert!(!app.endpoint_says.contains_key("first"));
        assert!(app.picker.pending.is_none());
    }

    #[test]
    fn late_catalog_from_previous_connection_is_ignored() {
        let (_home, mut app, _, _) = super::super::tests::follow_up_window(4096);
        app.endpoints = vec!["active".into()];
        app.open_models();
        let (send, rx) = sync_channel(1);
        app.picker.pending = Some(CatalogRead::new(app.connection_epoch, rx));
        app.connection_epoch = app.connection_epoch.wrapping_add(1);
        send.send(Ok(vec![])).unwrap();
        app.poll_models();
        assert_eq!(app.endpoints, ["active"]);
        assert!(app.picker.pending.is_none());
    }

    #[test]
    fn late_selection_does_not_move_an_effort_preview_to_another_alias() {
        let (_home, mut app, _, _) = super::super::tests::follow_up_window(4096);
        app.chat.busy = false;
        app.endpoints = vec!["first".into(), "second".into()];
        app.open_models();
        app.endpoint_state.select(Some(0));
        app.preview_effort();
        let chosen = app.picker.effort.unwrap();
        app.chat.session = Some(42);
        app.apply_picker_view(
            42,
            View {
                revision: 5,
                selected: Some("second".into()),
                selected_effort: Some(Effort::Low),
                last_effective: None,
                last_effective_effort: None,
                pending: false,
            },
        );
        assert_eq!(app.endpoint_state.selected(), Some(0));
        assert_eq!(app.picker.effort, Some(chosen));
        assert_eq!(app.shared.model.borrow().as_deref(), Some("second"));
        assert_eq!(app.picker_revision(42).unwrap(), 5);
    }

    #[test]
    fn catalog_search_keeps_source_indices_for_unicode_and_multiple_terms() {
        let ids = ["qwen", "vendor/Модель-Про", "vendor/Pro"].map(str::to_string);
        assert_eq!(matches_for(&ids, " ПРО  модель "), vec![1]);
        assert_eq!(matches_for(&ids, "pro VEN"), vec![2]);
        assert!(matches_for(&ids, "unknown").is_empty());
    }

    #[test]
    fn catalog_search_keeps_identity_after_reordering_and_blocks_a_missing_model() {
        let (_home, mut app, _, _) = super::super::tests::follow_up_window(4096);
        app.chat.busy = false;
        app.chat.input.set("draft");
        app.endpoints = vec!["first".into()];
        let response = |ids: &[&str]| -> Answered {
            serde_json::from_value(serde_json::json!({
                "name":"first","endpoint":"lab","configured_model":"m1","serving":ids,"took_ms":1
            }))
            .unwrap()
        };
        app.endpoint_says.insert("first".into(), response(&["m1", "vendor/qwen"]));
        app.open_models();
        let key = |code| event::KeyEvent::new(code, KeyModifiers::NONE);
        let mut terminal = ratatui::Terminal::new(ratatui::backend::TestBackend::new(100, 24)).unwrap();
        terminal.draw(|f| app.draw_models(f, f.area())).unwrap();
        app.on_key(key(KeyCode::Char('/')));
        app.on_paste("VeNdOr ");
        app.replace_aliases(vec!["other".into(), "first".into()]);
        assert_eq!(app.endpoint_state.selected(), Some(1));
        for c in "qwenx".chars() {
            app.on_key(key(KeyCode::Char(c)));
        }
        terminal.draw(|f| app.draw_models(f, f.area())).unwrap();
        app.on_key(key(KeyCode::Enter));
        assert!(app.picker.filtering() && !app.picker.editing());
        assert!(app.picker.pending.is_none());
        assert!(app.picker.effort.is_none());
        app.on_key(key(KeyCode::Backspace));
        app.on_key(key(KeyCode::Enter));
        assert_eq!(app.picker.draft.as_ref().unwrap().id, "vendor/qwen");
        app.on_key(key(KeyCode::Esc));
        app.on_key(key(KeyCode::Esc));
        assert_eq!(app.picker.cursor, Some(1));
        for ids in [["vendor/qwen", "m1"], ["other", "m1"]] {
            let (send, rx) = sync_channel(1);
            app.picker.pending = Some(CatalogRead::new(app.connection_epoch, rx));
            send.send(Ok(vec![response(&ids)])).unwrap();
            app.poll_models();
            terminal.draw(|f| app.draw_models(f, f.area())).unwrap();
            app.on_key(key(KeyCode::Enter));
            if ids[0] == "vendor/qwen" {
                assert_eq!(app.picker.draft.as_ref().unwrap().id, ids[0]);
                app.on_key(key(KeyCode::Esc));
            } else {
                assert!(!app.picker.editing());
                assert!(app.picker.lost_selection);
                app.on_key(key(KeyCode::Home));
                app.on_key(key(KeyCode::Enter));
                assert_eq!(app.picker.draft.as_ref().unwrap().id, "other");
            }
        }
        app.replace_aliases(vec!["second".into()]);
        assert!(app.picker.draft.is_none() && app.picker.cursor.is_none());
        app.on_key(key(KeyCode::Enter));
        assert!(app.picker.lost_selection);
        assert!(app.overlay == Some(Overlay::Models));
        assert_eq!(app.chat.input.as_str(), "draft");
    }

    fn local_choices() -> (tempfile::TempDir, App, Arc<rook_core::Rook>, u128) {
        let (_home, mut app, rook, first) = super::super::tests::follow_up_window(4096);

        let mut local = rook.for_workspace(rook.workspace.clone());
        for name in ["A", "lab-alternate"] {
            local.config.models.insert(
                name.into(),
                rook_core::ModelSource {
                    model: name.into(),
                    api: "openai".into(),
                    url: "http://127.0.0.1:9/v1".into(),
                    ..Default::default()
                },
            );
        }
        local.config.agent.model = "A".into();
        let local = Arc::new(local);
        app.source = Source::Local(local.clone());
        app.chat.busy = false;

        (_home, app, local, first)
    }

    #[test]
    fn retry_keeps_stale_prompt_pending_until_its_session_returns() {
        let (_home, mut app, _, _) = local_choices();
        app.source = Source::panel_fixture("http://127.0.0.1:9".into());

        let frame = ClientMessage::Prompt {
            session: Some(rook_store::format_session_id(42)),
            text: "private draft".into(),
            id: Some("same-id".into()),
            target: None,
            options: rook_proto::TurnOptions {
                attachments: vec![rook_proto::Attachment::Text {
                    name: "private.txt".into(),
                    text: "source".into(),
                }],
                ..Default::default()
            },
        };
        app.chat.prompt_retry.remember(&frame).unwrap();
        app.detach_daemon_observer();

        // A different session is now active, with an unrelated draft in the editor.
        app.chat.session = Some(43);
        app.chat.input.set("new text");
        let (sender, mut rx) = tokio::sync::mpsc::unbounded_channel();
        app.chat.remote = Some(sender);

        app.command("retry");

        // Nothing may be written to the wrong session, and nothing may be consumed.
        assert!(rx.try_recv().is_err(), "stale prompt leaked into another session");
        assert!(!app.chat.busy);
        assert_eq!(
            app.chat.prompt_retry.frame().map(|f| serde_json::to_value(f).unwrap()),
            Some(serde_json::to_value(&frame).unwrap()),
            "retry must leave the original frame pending"
        );
        assert_eq!(app.chat.input.as_str(), "new text");

        // Back on the owning session the exact original frame is replayed.
        app.chat.session = Some(42);
        app.command("retry");
        assert_eq!(
            serde_json::to_value(rx.try_recv().unwrap()).unwrap(),
            serde_json::to_value(&frame).unwrap()
        );
    }

    #[test]
    fn new_prompt_before_started_returns_to_the_corrected_model_after_navigation() {
        let (_home, mut app, _, _) = local_choices();
        app.source = Source::panel_fixture("http://127.0.0.1:9".into());
        app.chat.session = None;
        app.choose_model("missing");
        let (sender, mut first) = tokio::sync::mpsc::unbounded_channel();
        app.chat.remote = Some(sender);
        app.send_to_daemon("pending prompt".into());
        let original = first.try_recv().unwrap();
        app.chat.prompt_retry.disconnected();
        app.chat.remote = None;
        assert!(app.run_on_with_effort("lab-alternate", Some(Effort::High)));
        app.detach_daemon_observer();
        app.chat.session = Some(43);
        app.picker.initial = None;
        app.shared.effort.set(Effort::Low);
        let (sender, mut other) = tokio::sync::mpsc::unbounded_channel();
        app.chat.remote = Some(sender);
        app.command("retry");
        assert!(other.try_recv().is_err());
        assert!(app.chat.prompt_retry.pending());
        app.command("new");
        assert_eq!(app.shared.model.borrow().as_deref(), Some("lab-alternate"));
        assert_eq!(app.shared.effort.get(), Effort::High);
        let frame = app.chat.prompt_retry.frame().unwrap();
        assert_eq!(serde_json::to_value(&frame).unwrap(), serde_json::to_value(original).unwrap());
        let (send, mut settings) = tokio::sync::mpsc::unbounded_channel();
        app.send_opening_settings(&send, &frame);
        assert!(
            matches!(settings.try_recv().unwrap(), ClientMessage::Setting {name,value} if name=="model" && value=="lab-alternate")
        );
    }

    #[test]
    fn restoring_a_local_draft_requires_its_original_session() {
        let (_home, mut app, _, first) = local_choices();
        app.chat.unsent = Some(super::super::UnsentDraft {
            session: Some(first),
            prompt: "original".into(),
            attachments: vec![rook_proto::Attachment::Text {
                name: "source".into(),
                text: "sensitive".into(),
            }],
        });
        app.chat.session = Some(43);
        app.command("retry");
        assert!(app.chat.input.as_str().is_empty());
        assert!(app.shared.output.borrow().attachments.is_empty());
        app.chat.session = Some(first);
        app.command("retry");
        assert_eq!(app.chat.input.as_str(), "original");
        assert_eq!(app.shared.output.borrow().attachments.len(), 1);
    }

    #[test]
    fn send_with_missing_model_restores_draft_and_keeps_selection() {
        let (_home, mut app, local, _) = local_choices();

        app.chat.session = None;
        app.choose_model("missing");
        app.chat.input.set("draft");
        app.chat.history = vec!["draft".into()];

        let sessions_before = local.store.list_sessions().unwrap().len();

        app.shared.output.borrow_mut().attachments =
            vec![rook_proto::Attachment::Text { name: "context.txt".into(), text: "original".into() }];
        app.send();
        app.runtime.block_on(async {
            tokio::task::yield_now().await;
        });
        app.drain_turn_events();

        assert!(!app.chat.busy);
        assert_eq!(app.chat.input.as_str(), "draft");
        assert!(matches!(app.shared.output.borrow().attachments.as_slice(),
        [rook_proto::Attachment::Text {text,..}] if text=="original"));
        assert!(app.chat.session.is_none());
        assert_eq!(app.picker.initial.as_ref().unwrap().0, "missing");
        assert_eq!(local.store.list_sessions().unwrap().len(), sessions_before);
        app.endpoints = vec!["A".into()];
        app.open_models();
        let key = |code| event::KeyEvent::new(code, KeyModifiers::NONE);
        app.on_key(key(KeyCode::Enter));
        assert!(app.overlay == Some(Overlay::Models));
        assert_eq!(app.picker.initial.as_ref().unwrap().0, "missing");
        app.on_key(key(KeyCode::Home));
        app.on_key(key(KeyCode::Enter));
        assert_eq!(app.picker.initial.as_ref().unwrap().0, "A");
        assert_eq!(app.chat.input.as_str(), "draft");
    }

    #[test]
    fn failed_preparation_never_mixes_attachments_with_new_input() {
        let (_home, mut app, _, _) = local_choices();
        app.chat.session = None;
        app.choose_model("missing");
        app.chat.input.set("original request");
        app.chat.history = vec!["original request".into()];
        app.shared.output.borrow_mut().attachments = vec![rook_proto::Attachment::Text {
            name: "original.txt".into(),
            text: "original context".into(),
        }];
        app.send();
        app.chat.input.set("a different draft");
        app.runtime.block_on(async { tokio::task::yield_now().await });
        app.drain_turn_events();
        assert_eq!(app.chat.input.as_str(), "a different draft");
        assert!(app.shared.output.borrow().attachments.is_empty());
        app.command("retry");
        assert_eq!(app.chat.input.as_str(), "a different draft");
        app.chat.input.clear();
        app.command("retry");
        assert_eq!(app.chat.input.as_str(), "original request");
        assert_eq!(app.shared.output.borrow().attachments.len(), 1);
        assert!(app.chat.unsent.is_none() && !app.chat.busy);
    }

    #[test]
    fn first_picker_choice_is_saved_once_without_a_placeholder_session() {
        let (_home, mut app, local, first) = local_choices();
        app.chat.session = None;
        app.endpoints = vec!["A".into(), "lab-alternate".into()];
        app.open_models();
        app.picker.effort = Some(Effort::High);
        app.choose_model("lab-alternate");
        assert_eq!(local.store.list_sessions().unwrap().len(), 1);
        assert!(app.chat.session.is_none());
        app.command("new first prompt");
        let id = app.chat.session.unwrap();
        assert_ne!(id, first);
        assert_eq!(local.store.list_sessions().unwrap().len(), 2);
        assert_eq!(local.store.get_session(id).unwrap().unwrap().title, "first prompt");
        let view = local.model_selection(id).unwrap();
        assert_eq!(view.selected.as_deref(), Some("lab-alternate"));
        assert_eq!(view.selected_effort, Some(Effort::High));
        assert_eq!(view.revision, 1);
        assert!(app.picker.initial.is_none());
        app.command("new another");
        assert!(local.model_selection(app.chat.session.unwrap()).unwrap().selected.is_none());
        assert_eq!(local.store.list_sessions().unwrap().len(), 3);

        app.chat.session = None;
        app.command(&format!("session {}", rook_store::format_session_id(id)));
        assert_eq!(local.store.list_sessions().unwrap().len(), 3);
        assert_eq!(app.shared.model.borrow().as_deref(), Some("lab-alternate"));
    }

    #[test]
    fn explicit_alias_precedes_only_new_socket_prompts() {
        let (_home, mut app, _, _) = local_choices();
        app.chat.session = None;
        app.choose_model("lab-alternate");
        let (send, mut received) = tokio::sync::mpsc::unbounded_channel();
        app.heard_from_daemon(ChatEvent::Settings {
            mode: "assist".into(),
            effort: "low".into(),
            model: "default".into(),
            models: vec!["default".into()],
            stances: vec![],
            efforts: vec![],
        });
        assert_eq!(app.shared.model.borrow().as_deref(), Some("lab-alternate"));
        app.send_opening_settings(&send, &ClientMessage::Attach { session: "existing".into() });
        assert!(received.try_recv().is_err());
        for session in [Some("existing".into()), None] {
            let new = session.is_none();
            app.send_opening_settings(
                &send,
                &ClientMessage::Prompt {
                    session,
                    text: "test".into(),
                    id: None,
                    target: None,
                    options: Default::default(),
                },
            );
            if new {
                assert!(
                    matches!(received.try_recv().unwrap(), ClientMessage::Setting {name,value} if name=="model" && value=="lab-alternate")
                );
            }
            for expected in ["mode", "effort"] {
                assert!(
                    matches!(received.try_recv().unwrap(), ClientMessage::Setting {name,..} if name==expected)
                );
            }
            assert!(received.try_recv().is_err());
        }
    }

    #[test]
    fn continue_known_restores_each_session_selection_and_keeps_draft() {
        let (_home, mut app, local, first) = local_choices();
        let second = local.start_session("second").unwrap();
        let third = local.start_session("third").unwrap();

        local
            .select_model(
                first,
                &SelectionRequest {
                    id: first.to_string(),
                    expected_revision: 0,
                    model: "A".into(),
                    effort: Some(Effort::Low),
                },
            )
            .unwrap();
        local
            .select_model(
                second,
                &SelectionRequest {
                    id: second.to_string(),
                    expected_revision: 0,
                    model: "lab-alternate".into(),
                    effort: Some(Effort::High),
                },
            )
            .unwrap();

        app.chat.input.set("unsent draft");
        app.chat.carried = 7100;
        app.context_window = 99999;
        let mut terminal = ratatui::Terminal::new(ratatui::backend::TestBackend::new(80, 24)).unwrap();

        app.continue_known(second, String::new(), 0);
        assert_eq!(app.shared.model.borrow().as_deref(), Some("lab-alternate"));
        assert_eq!(app.shared.effort.get(), Effort::High);
        assert_eq!(app.chat.input.as_str(), "unsent draft");

        assert_eq!(app.chat.carried, 0);
        assert_ne!(app.context_window, 99999);
        terminal.draw(|frame| app.draw(frame)).unwrap();
        let screen = terminal.backend().buffer();
        let footer: String = (0..80).map(|x| screen[(x, 23)].symbol()).collect();
        assert!(footer.contains("lab-alternate") && footer.contains("/high"), "{footer}");

        app.continue_known(third, String::new(), 0);
        assert_eq!(app.shared.model.borrow().as_deref(), None);
        assert_eq!(app.shared.effort.get(), local.config.agent.effort());
        assert_eq!(app.chat.input.as_str(), "unsent draft");

        app.continue_known(first, String::new(), 0);
        assert_eq!(app.shared.model.borrow().as_deref(), Some("A"));
        assert_eq!(app.shared.effort.get(), Effort::Low);
        assert_eq!(app.chat.input.as_str(), "unsent draft");

        app.command(&format!("session {}", rook_store::format_session_id(second)));
        assert_eq!(app.chat.session, Some(second));
        assert_eq!(app.shared.model.borrow().as_deref(), Some("lab-alternate"));
        assert_eq!(app.shared.effort.get(), Effort::High);
        assert_eq!(local.model_selection(second).unwrap().revision, 1);
    }

    #[test]
    fn catalog_preview_cancel_save_and_select_are_separate_operations() {
        let home = tempfile::tempdir().unwrap();
        let file = home.path().join("config.toml");
        let text = "[endpoints.lab]\napi='openai'\nurl='http://127.0.0.1:8080/v1'\n[models.first]\nendpoint='lab'\nmodel='m1'\n";
        std::fs::write(&file, text).unwrap();
        let rook = Arc::new(rook_core::Rook::from_parts(
            rook_store::Store::open(home.path().join("store")).unwrap(),
            rook_core::Config::load_from(file.clone()).unwrap(),
            rook_skills::Environment::bare("windows", "x86_64", "0.1.0"),
            rook_skills::SkillIndex::default(),
            home.path().to_path_buf(),
        ));
        let session = rook.start_session("picker").unwrap();
        let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
        let mut app = App::new(Source::Local(rook.clone()), runtime, true);
        app.chat.session = Some(session);
        app.chat.input.set("draft");
        app.endpoints = vec!["first".into()];
        app.endpoint_says.insert("first".into(), serde_json::from_value(serde_json::json!({
            "name":"first","endpoint":"lab","configured_model":"m1","serving":["m1","vendor/m2"],"took_ms":1
        })).unwrap());
        app.open_models();
        let key = |code| crossterm::event::KeyEvent::new(code, KeyModifiers::NONE);
        let mut terminal = ratatui::Terminal::new(ratatui::backend::TestBackend::new(100, 24)).unwrap();
        terminal.draw(|f| app.draw_models(f, f.area())).unwrap();
        app.on_key(key(KeyCode::Tab));
        app.on_key(key(KeyCode::Enter));
        assert!(!app.picker.editing(), "existing model focuses its configured alias");
        app.on_key(key(KeyCode::Tab));
        app.on_key(key(KeyCode::Down));
        for confirm in [false, true] {
            app.on_key(key(KeyCode::Enter));
            for c in "second".chars() {
                app.on_key(key(KeyCode::Char(c)));
            }
            let draft = app.picker.draft.as_mut().unwrap();
            assert_eq!(draft.id, "vendor/m2");
            draft.prepare(file.clone()).unwrap();
            assert_eq!(std::fs::read_to_string(&file).unwrap(), text);
            app.on_key(key(if confirm { KeyCode::Char('y') } else { KeyCode::Esc }));
            assert!(!app.picker.editing());
            assert_eq!(rook.model_selection(session).unwrap().revision, 0);
            if !confirm {
                assert_eq!(std::fs::read_to_string(&file).unwrap(), text);
            }
        }
        let saved = rook_core::Config::load_from(file).unwrap();
        assert_eq!(saved.models["second"].model, "vendor/m2");
        assert_eq!(saved.models["second"].endpoint, "lab");
        app.on_key(key(KeyCode::Enter));
        assert_eq!(rook.model_selection(session).unwrap().selected.as_deref(), Some("second"));
        assert_eq!(app.chat.input.as_str(), "draft");
        assert!(app.overlay.is_none());

        // The other window wins while this one is still browsing.
        app.open_models();
        rook.select_model(
            session,
            &rook_core::model_selection::Request {
                id: "elsewhere".into(),
                expected_revision: 1,
                model: "first".into(),
                effort: None,
            },
        )
        .unwrap();
        app.on_key(key(KeyCode::Enter));
        assert!(app.overlay == Some(Overlay::Models));
        assert!(app.endpoint_note.contains("selection changed"));
        app.on_key(key(KeyCode::Esc));
        app.send();
        assert_eq!(app.chat.input.as_str(), "draft");
        assert!(!app.chat.busy);
        assert_eq!(rook.model_selection(session).unwrap().selected.as_deref(), Some("first"));
        app.open_models();
        assert_eq!(app.endpoint_state.selected(), Some(0));
        assert_eq!(app.shared.model.borrow().as_deref(), Some("first"));
        app.on_key(key(KeyCode::Char('j')));
        assert_eq!(app.endpoint_state.selected(), Some(1));
        let (tx, rx) = sync_channel(1);
        app.picker.reading_revision = Some((app.connection_epoch, session, rx));
        tx.send(Ok(rook.model_selection(session).unwrap())).unwrap();
        app.poll_models();
        assert_eq!(app.endpoint_state.selected(), Some(1));
        app.on_key(key(KeyCode::Enter));
        assert!(!app.picker.unconfirmed.contains(&session));
        assert_eq!(app.chat.input.as_str(), "draft");
    }

    #[test]
    fn formats_rates() {
        assert_eq!(picker_rates(Some(0.1), Some(2.0)), "USD/M in 0.1 out 2");
        assert_eq!(picker_rates(Some(0.0), None), "USD/M in 0 out ?");
        assert_eq!(picker_rates(None, Some(3.5)), "USD/M in ? out 3.5");
        assert_eq!(picker_rates(None, None), "");
        assert_eq!(picker_rates(Some(-1.0), Some(f64::NAN)), "");
        assert_eq!(picker_rates(Some(f64::INFINITY), None), "");
        assert_eq!(picker_rates(Some(1e-9), Some(2.0)), "USD/M in 1.00e-9 out 2");
    }

    #[test]
    fn offline_key_uses_owner_and_draws_cached_models_without_live_latency() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let source = Source::panel_fixture(format!("http://{}", listener.local_addr().unwrap()));
        let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
        // Isolate the picker request from startup's session and panel reads.
        let home = tempfile::tempdir().unwrap();
        let local = rook_core::Rook::from_parts(
            rook_store::Store::open(home.path().join("store")).unwrap(),
            rook_core::Config::default(),
            rook_skills::Environment::bare("windows", "x86_64", "0.1.0"),
            rook_skills::SkillIndex::default(),
            home.path().to_path_buf(),
        );
        let mut app = App::new(Source::Local(local.into()), runtime, true);
        app.source = source;
        app.open_models();
        app.on_key(crossterm::event::KeyEvent::new(KeyCode::Char('o'), KeyModifiers::NONE));
        assert!(app.picker.pending.is_some());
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
        let mut request = String::new();
        std::io::BufRead::read_line(&mut std::io::BufReader::new(&socket), &mut request).unwrap();
        assert_eq!(request, "GET /api/models/offline HTTP/1.1\r\n");
        let body = r#"{"items":[{"name":"desk","endpoint":"lab","offline":true,"cache_age_secs":3600,"stale":true,"serving":["vendor/model"],"input_usd_per_million":0.25,"took_ms":0}]}"#;
        write!(socket,"HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",body.len()).unwrap();
        while app.picker.pending.is_some() {
            app.poll_models();
            assert!(start.elapsed() < Duration::from_secs(8));
            std::thread::sleep(Duration::from_millis(5));
        }
        let mut terminal = ratatui::Terminal::new(ratatui::backend::TestBackend::new(100, 24)).unwrap();
        terminal.draw(|f| app.draw_models(f, f.area())).unwrap();
        let text = (0..24)
            .flat_map(|y| (0..100).map(move |x| (x, y)))
            .map(|xy| terminal.backend().buffer()[xy].symbol())
            .collect::<String>();
        assert!(text.contains("USD/M in 0.25 out ?"), "{text}");
        assert!(text.contains("stale cache") && text.contains("lab · vendor/model"));
        assert!(!text.contains("0 ms") && !text.contains("answering"));
    }

    #[test]
    fn recheck_uses_the_connected_daemon_and_accepts_older_responses() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let source = Source::panel_fixture(format!("http://{}", listener.local_addr().unwrap()));
        let server = std::thread::spawn(move || {
            let (mut socket, _) = listener.accept().unwrap();
            socket.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
            let mut input = [0; 4096];
            let mut len = 0;
            while !input[..len].windows(4).any(|w| w == b"\r\n\r\n") {
                let read = socket.read(&mut input[len..]).unwrap();
                assert_ne!(read, 0);
                len += read;
            }
            assert!(input.starts_with(b"POST /api/models/recheck HTTP/1.1"));
            let body = r#"{"items":[{"name":"old","serving":["legacy"],"took_ms":1},{"name":"new","serving":["remote"],"details":[{"context":16384,"tools":true}],"took_ms":7}]}"#;
            write!(socket,"HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",body.len()).unwrap();
        });
        let answers = refresh(&source, false).unwrap().recv_timeout(Duration::from_secs(6)).unwrap().unwrap();
        server.join().unwrap();
        assert!(answers[0].details.is_empty());
        assert_eq!(answers[1].details[0].context, Some(16384));
        assert_eq!(answers[1].details[0].tools, Some(true));
    }
    #[test]
    fn async_settings_from_stale_session_keep_fallback_model() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let source = Source::panel_fixture(format!("http://{}", listener.local_addr().unwrap()));
        let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
        // Isolate the picker request from startup's session and panel reads.
        let home = tempfile::tempdir().unwrap();
        let local = rook_core::Rook::from_parts(
            rook_store::Store::open(home.path().join("store")).unwrap(),
            rook_core::Config::default(),
            rook_skills::Environment::bare("windows", "x86_64", "0.1.0"),
            rook_skills::SkillIndex::default(),
            home.path().to_path_buf(),
        );
        let mut app = App::new(Source::Local(local.into()), runtime, true);
        app.source = source;
        app.chat.session = Some(42);
        app.heard_from_daemon(ChatEvent::Settings {
            mode: "assist".to_string(),
            effort: "low".to_string(),
            model: "fallback".to_string(),
            models: vec![],
            stances: vec![],
            efforts: vec![],
        });
        assert!(app.picker.settings.is_some());
        assert_eq!(app.shared.model.borrow().as_deref(), Some("fallback"));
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
        let mut reader = std::io::BufReader::new(&socket);
        let mut request = String::new();
        std::io::BufRead::read_line(&mut reader, &mut request).unwrap();
        assert!(request.contains("/model-selection"), "unexpected request: {request}");
        loop {
            let mut header = String::new();
            std::io::BufRead::read_line(&mut reader, &mut header).unwrap();
            if header == "\r\n" || header.is_empty() {
                break;
            }
        }
        drop(reader);
        // The daemon's fallback is authoritative until a response for this session lands.
        assert_eq!(app.shared.model.borrow().as_deref(), Some("fallback"));
        app.on_chat_key(crossterm::event::KeyEvent::new(KeyCode::Char('x'), KeyModifiers::NONE));
        assert_eq!(app.chat.input.as_str(), "x");
        // The operator moved on while the settings read was in flight.
        app.chat.session = Some(43);
        let body = r#"{"revision":1,"selected":"late","last_effective":null,"selected_effort":null,"last_effective_effort":null,"pending":true}"#;
        write!(socket,"HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",body.len()).unwrap();
        while app.picker.settings.is_some() {
            app.poll_models();
            assert_eq!(app.shared.model.borrow().as_deref(), Some("fallback"));
            assert!(start.elapsed() < Duration::from_secs(8));
            std::thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(app.shared.model.borrow().as_deref(), Some("fallback"));

        // The same reply is valid for the active connection, never across a reconnect.
        for (epoch, expected) in
            [(app.connection_epoch.wrapping_add(1), "fallback"), (app.connection_epoch, "late")]
        {
            let (tx, answer) = sync_channel(1);
            app.picker.settings = Some(SettingsRead { owner: (epoch, 43), answer, obsolete: false });
            tx.send(Ok(serde_json::from_str(body).unwrap())).unwrap();
            app.poll_models();
            assert_eq!(app.shared.model.borrow().as_deref(), Some(expected));
        }
    }
    #[test]
    fn async_model_selection_write_survives_overlay_dismiss_and_keeps_draft() {
        check_save(false, false);
    }

    #[test]
    fn direct_command_reads_revision_in_background_before_saving() {
        check_save(true, false);
    }

    #[test]
    fn a_mismatched_selection_receipt_cannot_change_the_model() {
        check_save(false, true);
    }

    fn check_save(direct: bool, wrong_id: bool) {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let source = Source::panel_fixture(format!("http://{}", listener.local_addr().unwrap()));
        let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
        // Isolate the selection write from startup's session and panel reads.
        let home = tempfile::tempdir().unwrap();
        let local = rook_core::Rook::from_parts(
            rook_store::Store::open(home.path().join("store")).unwrap(),
            rook_core::Config::default(),
            rook_skills::Environment::bare("windows", "x86_64", "0.1.0"),
            rook_skills::SkillIndex::default(),
            home.path().to_path_buf(),
        );
        let mut app = App::new(Source::Local(local.into()), runtime, true);
        app.source = source;
        app.chat.session = Some(42);
        app.endpoints = vec!["second".into()];
        let original = app.shared.model.borrow().clone();
        if direct {
            app.command("model second");
        } else {
            app.overlay = Some(Overlay::Models);
            app.picker.revision = Some((app.connection_epoch, 42, 3));
            app.endpoint_state.select(Some(0));
            for _ in 0..2 {
                app.on_key(crossterm::event::KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
            }
        }
        assert!(app.picker.saving.is_some());
        listener.set_nonblocking(true).unwrap();
        let start = Instant::now();
        let accept = || {
            let socket = loop {
                if let Ok((socket, _)) = listener.accept() {
                    break socket;
                }
                assert!(start.elapsed() < Duration::from_secs(5));
                std::thread::sleep(Duration::from_millis(5));
            };
            socket.set_nonblocking(false).unwrap();
            socket.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
            socket
        };
        if direct {
            let mut socket = accept();
            let mut reader = std::io::BufReader::new(&socket);
            let mut request = String::new();
            std::io::BufRead::read_line(&mut reader, &mut request).unwrap();
            assert!(request.starts_with("GET ") && request.contains("/model-selection"));
            loop {
                let mut header = String::new();
                std::io::BufRead::read_line(&mut reader, &mut header).unwrap();
                if header == "\r\n" || header.is_empty() {
                    break;
                }
            }
            let body = r#"{"revision":3,"pending":false}"#;
            write!(
                socket,
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            )
            .unwrap();
        }
        let mut socket = accept();
        let mut reader = std::io::BufReader::new(&socket);
        let mut request = String::new();
        std::io::BufRead::read_line(&mut reader, &mut request).unwrap();
        assert!(request.starts_with("POST "), "unexpected request: {request}");
        assert!(request.contains("/model-selection"), "unexpected request: {request}");
        let mut length = 0usize;
        loop {
            let mut header = String::new();
            std::io::BufRead::read_line(&mut reader, &mut header).unwrap();
            if header == "\r\n" || header.is_empty() {
                break;
            }
            let lower = header.to_ascii_lowercase();
            if let Some(value) = lower.strip_prefix("content-length:") {
                length = value.trim().parse().unwrap();
            }
        }
        assert!(length > 0, "selection write carried no body");
        let mut raw = vec![0u8; length];
        std::io::Read::read_exact(&mut reader, &mut raw).unwrap();
        drop(reader);
        let sent: serde_json::Value = serde_json::from_slice(&raw).unwrap();
        assert_eq!(sent["model"].as_str(), Some("second"));
        assert_eq!(sent["expected_revision"].as_u64(), Some(3));
        // The operator dismissed the overlay and kept typing while the write was in flight.
        if !direct {
            app.on_key(crossterm::event::KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
        }
        app.on_chat_key(crossterm::event::KeyEvent::new(KeyCode::Char('x'), KeyModifiers::NONE));
        assert_eq!(app.chat.input.as_str(), "x");
        app.send();
        assert_eq!(app.chat.input.as_str(), "x");
        let receipt = serde_json::json!({
            "id": if wrong_id {serde_json::json!("unrelated")} else {sent["id"].clone()}, "model": sent["model"], "expected_revision": 3,
            "revision": 4,
            "status": "queued",
            "effort": null,
        })
        .to_string();
        write!(socket,"HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{receipt}",receipt.len()).unwrap();
        let start = Instant::now();
        while app.picker.saving.is_some() {
            app.poll_models();
            assert!(start.elapsed() < Duration::from_secs(6));
            std::thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(app.chat.input.as_str(), "x");
        if wrong_id {
            assert_eq!(*app.shared.model.borrow(), original);
            assert!(app.picker.revision.is_none());
            assert!(app.endpoint_note.contains("unconfirmed"));
            for draft in ["x", "/continue", "/btw question", "/goal task", "/followup next", "/retry"] {
                app.chat.input.set(draft);
                app.send();
                assert_eq!(app.chat.input.as_str(), draft);
                assert!(!app.chat.busy);
            }
        } else {
            assert_eq!(app.shared.model.borrow().as_deref(), Some("second"));
            assert_eq!(app.picker_revision(42).unwrap(), 4);
            app.connection_epoch = app.connection_epoch.wrapping_add(1);
            assert!(app.picker_revision(42).is_err());
        }
        assert!(app.overlay.is_none());
        // The receipt is terminal: no follow-up selection write is issued.
        match listener.accept() {
            Err(err) if err.kind() == std::io::ErrorKind::WouldBlock => {}
            other => panic!("unexpected second request: {other:?}"),
        }
        drop(socket);
    }
}
