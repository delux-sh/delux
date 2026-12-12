use std::borrow::Cow;
use std::time::{Duration, Instant};

use ratatui::Frame;
use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::text::Line;
use ratatui::widgets::{Block, List, ListItem, ListState, Paragraph, Wrap};

use super::workspaces::Decision;
use super::{Command, Picker, RowKind};
use crate::app::{Choice, Status};
use crate::continuity::{Catalog, Change, Intent, Origin, Work, WorkId};
use crate::display::display;
use crate::state::{SavedWorkspace, WorkspaceHost};
use crate::tmux::Session;
use crate::workers::{DiscoveryDiagnostic, DiscoveryScope, Worker};
use crate::workspaces::Identity;

#[derive(Clone)]
pub(super) enum Panel {
    Resume,
    Details {
        host: WorkspaceHost,
        id: WorkId,
        back: bool,
    },
    ForgetObservation {
        host: WorkspaceHost,
        id: WorkId,
        back: bool,
    },
    Computer(WorkspaceHost),
    Diagnostics,
}

#[derive(Clone, Copy)]
pub(super) enum PrimaryAction {
    Focus,
    Attach,
    Check,
    Review,
    Choose,
    Details,
}

impl PrimaryAction {
    pub(super) fn label(self) -> &'static str {
        match self {
            Self::Focus => "focus existing terminal",
            Self::Attach => "attach",
            Self::Check => "check again",
            Self::Review => "resume conversation(s)",
            Self::Choose => "choose conversation",
            Self::Details => "details",
        }
    }

    pub(super) fn hint(self) -> &'static str {
        match self {
            Self::Focus => "Enter focus existing terminal",
            Self::Attach => "Enter attach to this session",
            Self::Check => "Enter check again; no automatic attach",
            Self::Review => "Enter resume conversation(s); review exact identities",
            Self::Choose => "Enter choose conversation; select in OMP",
            Self::Details => "Enter details; r refresh to check",
        }
    }
}

#[derive(Clone, Copy)]
enum ForgetAction {
    Record,
    LocalCopy,
}

impl ForgetAction {
    fn label(self) -> &'static str {
        match self {
            Self::Record => "f forget record",
            Self::LocalCopy => "f forget local copy",
        }
    }
}

struct WorkActions {
    primary: Option<PrimaryAction>,
    stop: bool,
    forget: Option<ForgetAction>,
    shell_layout: bool,
}

#[derive(Default)]
pub(super) struct ContinuityUi {
    pub catalog: Catalog,
    pub path: Option<String>,
    pub error: String,
    pub scope: DiscoveryScope,
    pub scope_initialized: bool,
    pub scope_valid: bool,
    pub options: Option<crate::options::Options>,
    pub diagnostics: Vec<DiscoveryDiagnostic>,
    pub panel: Option<Panel>,
    pub submitted: Option<Origin>,
    pub probe_targets: Vec<WorkspaceHost>,
    checked: Vec<(WorkspaceHost, Instant)>,
    selected: Option<(WorkspaceHost, WorkId)>,
    list: ListState,
    completed: bool,
    scroll: u16,
}

impl Picker {
    pub(super) fn save_continuity(&mut self, change: Change<'_>) {
        let result = if let Some(path) = &self.continuity.path {
            crate::continuity::update(path, change)
        } else {
            let mut catalog = self.continuity.catalog.clone();
            let result = match change {
                Change::Observe {
                    worker,
                    sessions,
                    now,
                } => catalog.observe(worker, sessions, now),
                Change::Seed(saved) => catalog.seed(saved),
                Change::Intent { host, id, intent } => catalog.set_intent(host, id, intent),
                Change::Forget { host, id } => catalog.forget(host, id),
                Change::Origin {
                    host,
                    runtime,
                    origin,
                } => catalog.set_origin(host, runtime, origin.clone()),
                Change::Aliases { worker, aliases } => catalog.set_aliases(worker, aliases),
            };
            result.map(|()| catalog)
        };
        match result {
            Ok(catalog) => {
                let previous_catalog = &self.continuity.catalog;
                let rebound = |host: &WorkspaceHost, id: &WorkId| {
                    let previous = previous_catalog.work.iter().find(|work| {
                        work.host.key == host.key
                            && work.host.destination == host.destination
                            && work.id == *id
                    })?;
                    catalog.work.iter().find(|work| {
                        work.host.key == host.key
                            && work.host.destination == host.destination
                            && (work.id == *id || work.runtime == previous.runtime)
                    })
                };
                if let Some((host, id)) = &mut self.continuity.selected
                    && let Some(current) = rebound(host, id)
                {
                    *host = current.host.clone();
                    *id = current.id.clone();
                }
                if let Some(Panel::Details { host, id, .. }) = &mut self.continuity.panel
                    && let Some(current) = rebound(host, id)
                {
                    *host = current.host.clone();
                    *id = current.id.clone();
                }
                if let super::Selection::Cached(host, id, _) = &mut self.selection
                    && let Some(current) = rebound(host, id)
                {
                    *host = current.host.clone();
                    *id = current.id.clone();
                }
                if let super::Selection::Cached(host, id, _) = &mut self.other_selection
                    && let Some(current) = rebound(host, id)
                {
                    *host = current.host.clone();
                    *id = current.id.clone();
                }
                self.continuity.catalog = catalog;
                self.continuity.error.clear();
                self.rebuild();
            }
            Err(error) => self.continuity.error = error,
        }
    }

    pub(super) fn seed_continuity(&mut self) {
        let saved = self.state.workspaces.clone();
        if !saved.is_empty() {
            self.save_continuity(Change::Seed(&saved));
        }
    }

    pub(super) fn observe_work(&mut self, worker: &Worker, sessions: &[Session]) {
        let now = self.clock.unwrap_or_else(Instant::now);
        let host = WorkspaceHost::from_worker(worker);
        if let Some((_, at)) = self.continuity.checked.iter_mut().find(|(h, _)| *h == host) {
            *at = now;
        } else {
            self.continuity.checked.push((host, now));
        }
        self.save_continuity(Change::Observe {
            worker,
            sessions,
            now: (self.services.now)(),
        });
        self.seed_continuity();
    }

    pub(super) fn remember_computers(&mut self, workers: &mut Vec<Worker>) {
        for worker in workers.iter_mut() {
            if let Some(name) = self.continuity.scope.names.get(&worker.key) {
                worker.name.clone_from(name);
            } else if let Some(host) = self
                .continuity
                .catalog
                .hosts
                .iter()
                .find(|host| host.host.matches(worker) && host.host.name != host.host.key)
            {
                worker.name.clone_from(&host.host.name);
            }
        }
        for worker in workers.iter() {
            let aliases = self.continuity.scope.aliases_for(worker).to_vec();
            if !aliases.is_empty()
                || !self
                    .continuity
                    .catalog
                    .hosts
                    .iter()
                    .any(|known| known.host.matches(worker))
            {
                self.save_continuity(Change::Aliases {
                    worker,
                    aliases: &aliases,
                });
            }
        }
        self.seed_continuity();
        workers.retain(|worker| self.host_in_scope(worker));
        self.continuity.probe_targets = workers.iter().map(WorkspaceHost::from_worker).collect();
        self.continuity
            .checked
            .retain(|(host, _)| workers.iter().any(|worker| host.matches(worker)));
    }

    pub(super) fn host_in_scope(&self, worker: &Worker) -> bool {
        if self.computer_hidden(worker) || !self.continuity.scope_initialized {
            return false;
        }
        let fresh = self.continuity.scope.aliases_for(worker);
        let aliases = if !fresh.is_empty() {
            fresh
        } else {
            self.continuity
                .catalog
                .hosts
                .iter()
                .find(|known| known.host.matches(worker))
                .map_or(&[][..], |known| known.aliases.as_slice())
        };
        self.continuity.scope.allows_with_aliases(worker, aliases)
    }

    pub(super) fn can_probe(&self, worker: &Worker) -> bool {
        self.continuity.scope_valid
            && !self.computer_hidden(worker)
            && self
                .continuity
                .probe_targets
                .iter()
                .any(|host| host.matches(worker))
    }

    pub(super) fn validate_current_scope(&self, worker: &Worker) -> Result<(), String> {
        if !self.continuity.scope_valid || !self.host_in_scope(worker) {
            return Err(
                "Computer is outside the current scope or configuration is unavailable.".into(),
            );
        }
        if !self.can_probe(worker) {
            return Err(
                "Computer is remembered only; current discovery has not accepted this route. Refresh or configure the computer before reconnecting.".into(),
            );
        }
        if let Some(options) = &self.continuity.options {
            let config = crate::workers::load_config(&options.config_path)?;
            let scope = DiscoveryScope::new(&config, options)?;
            let aliases = self
                .continuity
                .catalog
                .hosts
                .iter()
                .find(|known| known.host.matches(worker))
                .map_or(&[][..], |known| known.aliases.as_slice());
            if !scope.allows_with_aliases(worker, aliases) {
                return Err(
                    "Computer configuration changed. Refresh before opening or recovering work."
                        .into(),
                );
            }
        }
        Ok(())
    }

    fn live_work(&self, work: &Work) -> Option<(&Worker, &Session)> {
        if !self.host_in_scope(&work.host.worker()) {
            return None;
        }
        let entry = self
            .entries
            .iter()
            .find(|entry| work.host.matches(&entry.worker))?;
        let session = entry
            .sessions()
            .iter()
            .find(|session| Identity::from_session(session) == work.runtime)?;
        Some((&entry.worker, session))
    }

    pub(super) fn work_is_cached(&self, work: &Work) -> bool {
        self.host_in_scope(&work.host.worker()) && self.live_work(work).is_none()
    }

    pub(super) fn work_annotation(&self, row: super::Row) -> String {
        let work = if let RowKind::Cached(index, _) = row.kind {
            self.continuity.catalog.work.get(index)
        } else {
            self.session(row).and_then(|session| {
                let worker = &self.entries[row.entry].worker;
                self.continuity.catalog.work.iter().find(|work| {
                    work.host.matches(worker) && work.runtime == Identity::from_session(session)
                })
            })
        };
        let Some(work) = work else {
            return String::new();
        };
        let mut parts = Vec::new();
        if work.intent != Intent::Open {
            parts.push(intent_label(work.intent));
        }
        if let Some(saved) = self.saved_work(work) {
            parts.push(self.workspace_status(saved));
            parts.push(self.work_recoverability(work, saved));
        }
        parts.join(" · ")
    }

    fn selected_work(&self) -> Option<usize> {
        let row = self.current_row()?;
        if let RowKind::Cached(index, _) = row.kind {
            return Some(index);
        }
        let session = self.session(row)?;
        let worker = &self.row_entry(row)?.worker;
        let runtime = Identity::from_session(session);
        self.continuity
            .catalog
            .work
            .iter()
            .position(|work| work.host.matches(worker) && work.runtime == runtime)
    }

    pub(super) fn saved_work(&self, work: &Work) -> Option<&SavedWorkspace> {
        self.state.workspaces.iter().find(|saved| {
            saved.host.matches(&work.host.worker())
                && match &work.id {
                    WorkId::Workspace(id) => saved.record.id == *id,
                    WorkId::Runtime(runtime) => saved.record.session == *runtime,
                }
        })
    }

    fn work_recoverability(&self, work: &Work, saved: &SavedWorkspace) -> &'static str {
        if saved
            .record
            .windows
            .iter()
            .flat_map(|window| &window.panes)
            .any(|pane| pane.omp.is_some())
        {
            "Conversations recorded"
        } else if work.program == "omp"
            || work.origin.as_ref().is_some_and(|origin| {
                matches!(origin.mode.as_str(), "OMP" | "Resume OMP" | "Resume OMP…")
            })
        {
            "OMP conversation not recorded"
        } else {
            "Shell-only record; conversations not recorded"
        }
    }

    fn work_actions(&self, work: &Work) -> WorkActions {
        let worker = work.host.worker();
        let saved = self.saved_work(work);
        let decision = saved.map(|saved| self.workspace_decision(saved));
        let idle = self.workspace_ui.progress().is_none();
        let in_scope =
            self.continuity.scope_valid && self.host_in_scope(&worker) && self.can_probe(&worker);
        let owned = self.active.as_ref().is_some_and(|active| {
            work.host.matches(&active.worker)
                && active
                    .session
                    .as_ref()
                    .is_some_and(|session| Identity::from_session(session) == work.runtime)
        });
        let primary = if owned {
            Some(PrimaryAction::Focus)
        } else if !idle {
            None
        } else if !in_scope {
            Some(PrimaryAction::Details)
        } else if self.live_work(work).is_some() {
            let fresh = !self.scanning
                && self.continuity.checked.iter().any(|(host, at)| {
                    host.matches(&worker)
                        && self
                            .clock
                            .unwrap_or_else(Instant::now)
                            .saturating_duration_since(*at)
                            <= Duration::from_secs(15)
                });
            Some(if fresh {
                PrimaryAction::Attach
            } else {
                PrimaryAction::Check
            })
        } else {
            Some(match decision {
                Some(Decision::Running) => PrimaryAction::Attach,
                Some(Decision::Review) => {
                    if saved.is_some_and(|saved| {
                        saved
                            .record
                            .windows
                            .iter()
                            .flat_map(|window| &window.panes)
                            .any(|pane| pane.omp.is_some())
                    }) {
                        PrimaryAction::Review
                    } else {
                        PrimaryAction::Choose
                    }
                }
                _ => PrimaryAction::Details,
            })
        };
        WorkActions {
            primary,
            shell_layout: idle
                && in_scope
                && decision == Some(Decision::Review)
                && saved.is_some_and(|saved| {
                    !saved
                        .record
                        .windows
                        .iter()
                        .flat_map(|window| &window.panes)
                        .any(|pane| pane.omp.is_some())
                }),
            stop: idle && in_scope && decision == Some(Decision::Running),
            forget: if !idle || saved.is_none() {
                None
            } else if !self
                .entries
                .iter()
                .any(|entry| work.host.matches(&entry.worker) && entry.status() == Status::Ready)
            {
                Some(ForgetAction::LocalCopy)
            } else if in_scope {
                Some(ForgetAction::Record)
            } else {
                None
            },
        }
    }

    pub(super) fn cached_work_action(&self, work: &Work) -> Option<PrimaryAction> {
        if self.saved_work(work).is_some() {
            self.work_actions(work).primary
        } else {
            Some(PrimaryAction::Details)
        }
    }

    fn resume_indices(&self) -> Vec<usize> {
        self.continuity
            .catalog
            .work
            .iter()
            .enumerate()
            .filter_map(|(index, work)| {
                if !self.host_in_scope(&work.host.worker()) {
                    return None;
                }
                let visible = if work.intent == Intent::Complete {
                    self.continuity.completed
                } else {
                    work.intent == Intent::Kept
                        || (self.live_work(work).is_none()
                            && self.saved_work(work).is_some_and(|saved| {
                                self.workspace_decision(saved) != Decision::Running
                            }))
                };
                visible.then_some(index)
            })
            .collect()
    }

    fn select_resume(&mut self, step: isize) {
        let indices = self.resume_indices();
        let current = self
            .continuity
            .selected
            .as_ref()
            .and_then(|(host, id)| {
                indices.iter().position(|&index| {
                    let work = &self.continuity.catalog.work[index];
                    work.host.matches(&host.worker()) && work.id == *id
                })
            })
            .unwrap_or(0);
        let position = current
            .saturating_add_signed(step)
            .min(indices.len().saturating_sub(1));
        self.continuity.selected = indices.get(position).map(|&index| {
            let work = &self.continuity.catalog.work[index];
            (work.host.clone(), work.id.clone())
        });
        self.continuity
            .list
            .select((!indices.is_empty()).then_some(position));
    }

    fn resume_selected(&self) -> Option<usize> {
        let (host, id) = self.continuity.selected.as_ref()?;
        self.continuity
            .catalog
            .work
            .iter()
            .position(|work| work.host.matches(&host.worker()) && work.id == *id)
    }

    pub(super) fn open_resume(&mut self) {
        self.seed_continuity();
        self.continuity.panel = Some(Panel::Resume);
        self.workspace_ui.panel = None;
        self.terminal_focused = false;
        self.select_resume(0);
    }

    pub(super) fn open_details(&mut self) {
        self.continuity.scroll = 0;
        self.terminal_focused = false;
        self.continuity.panel = if let Some(index) = self.selected_work() {
            let work = &self.continuity.catalog.work[index];
            Some(Panel::Details {
                host: work.host.clone(),
                id: work.id.clone(),
                back: false,
            })
        } else {
            self.current_row()
                .and_then(|row| self.row_entry(row))
                .map(|entry| Panel::Computer(WorkspaceHost::from_worker(&entry.worker)))
        };
    }

    pub(super) fn open_diagnostics(&mut self) {
        self.continuity.panel = Some(Panel::Diagnostics);
        self.continuity.scroll = 0;
        self.terminal_focused = false;
    }

    pub(super) fn resume_work(&mut self, index: usize) -> Option<Command> {
        let work = self.continuity.catalog.work.get(index)?.clone();
        let action = self.work_actions(&work).primary?;
        if matches!(
            action,
            PrimaryAction::Attach
                | PrimaryAction::Check
                | PrimaryAction::Review
                | PrimaryAction::Choose
        ) {
            if let Err(error) = self.validate_current_scope(&work.host.worker()) {
                self.notice = error;
                return None;
            }
            self.notice.clear();
        }
        match action {
            PrimaryAction::Focus => {
                self.continuity.panel = None;
                self.workspace_ui.panel = None;
                self.terminal_focused = true;
            }
            PrimaryAction::Details => {
                let back = matches!(self.continuity.panel, Some(Panel::Resume));
                self.continuity.panel = Some(Panel::Details {
                    host: work.host,
                    id: work.id,
                    back,
                });
                self.continuity.scroll = 0;
                self.terminal_focused = false;
            }
            PrimaryAction::Check => {
                self.notice = "Checking this work; press Enter again after refresh.".into();
                self.refresh_workspace_observations();
                return Some(self.rescan(false));
            }
            PrimaryAction::Attach => {
                if let Some((worker, session)) = self.live_work(&work) {
                    let choice = Choice {
                        worker: worker.clone(),
                        session: Some(session.clone()),
                    };
                    self.continuity.panel = None;
                    self.workspace_ui.panel = None;
                    return Some(Command::Launch(choice));
                }
                let saved = self.saved_work(&work)?.clone();
                return self.review_saved_work(&saved, KeyCode::Enter);
            }
            PrimaryAction::Review | PrimaryAction::Choose => {
                let saved = self.saved_work(&work)?.clone();
                return self.review_saved_work(&saved, KeyCode::Enter);
            }
        }
        None
    }

    fn review_saved_work(&mut self, saved: &SavedWorkspace, code: KeyCode) -> Option<Command> {
        self.notice.clear();
        if self.workspace_ui.progress().is_some() {
            return None;
        }
        self.workspace_ui.select_saved(saved);
        self.workspace_ui.panel = Some(super::workspaces::Panel::Workspaces);
        let command = self.workspace_key(KeyEvent::new(code, KeyModifiers::NONE));
        if matches!(
            self.workspace_ui.panel,
            Some(
                super::workspaces::Panel::Confirm { .. }
                    | super::workspaces::Panel::ForgetLocal { .. }
                    | super::workspaces::Panel::ChooseProfile { .. }
            )
        ) {
            self.continuity.panel = None;
        } else if command.is_some() {
            self.continuity.panel = Some(Panel::Resume);
        } else {
            self.workspace_ui.panel = None;
        }
        command
    }

    pub(super) fn continuity_key(&mut self, event: KeyEvent) -> Option<Command> {
        let panel = self.continuity.panel.clone()?;
        if event.code == KeyCode::Esc || event.code == KeyCode::BackTab {
            self.workspace_ui.panel = None;
            self.continuity.panel = match panel {
                Panel::ForgetObservation { host, id, back } => {
                    Some(Panel::Details { host, id, back })
                }
                Panel::Details { back: true, .. } => Some(Panel::Resume),
                _ => None,
            };
            self.select_resume(0);
            return None;
        }
        if event
            .modifiers
            .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT)
        {
            return None;
        }
        match panel {
            Panel::Resume => match event.code {
                KeyCode::Up | KeyCode::Char('k') => self.select_resume(-1),
                KeyCode::Down | KeyCode::Char('j') => self.select_resume(1),
                KeyCode::PageUp => self.select_resume(-5),
                KeyCode::PageDown => self.select_resume(5),
                KeyCode::Char('c') => {
                    self.continuity.completed = !self.continuity.completed;
                    self.select_resume(0);
                }
                KeyCode::Char('i') => {
                    let work = self.continuity.catalog.work.get(self.resume_selected()?)?;
                    self.continuity.panel = Some(Panel::Details {
                        host: work.host.clone(),
                        id: work.id.clone(),
                        back: true,
                    });
                    self.continuity.scroll = 0;
                }
                KeyCode::Enter | KeyCode::Tab => return self.resume_work(self.resume_selected()?),
                code @ (KeyCode::Char('x') | KeyCode::Char('f') | KeyCode::Char('l')) => {
                    let work = &self.continuity.catalog.work[self.resume_selected()?];
                    let actions = self.work_actions(work);
                    if (code == KeyCode::Char('x') && actions.stop)
                        || (code == KeyCode::Char('f') && actions.forget.is_some())
                        || (code == KeyCode::Char('l') && actions.shell_layout)
                    {
                        let saved = self.saved_work(work)?.clone();
                        return self.review_saved_work(&saved, code);
                    }
                }
                KeyCode::F(2) => {
                    self.continuity.panel = None;
                    self.workspace_ui.panel = None;
                    self.open_workspace_settings();
                }
                KeyCode::Char('r') => {
                    self.refresh_workspace_observations();
                    return Some(self.rescan(false));
                }
                _ => {}
            },
            Panel::Details { host, id, back } => {
                if event.code == KeyCode::Char('r') {
                    self.refresh_workspace_observations();
                    return Some(self.rescan(false));
                }
                if event.code == KeyCode::Char('d') {
                    self.continuity.panel = Some(Panel::ForgetObservation { host, id, back });
                    self.continuity.scroll = 0;
                    return None;
                }
                let intent = match event.code {
                    KeyCode::Char('k') => Some(Intent::Kept),
                    KeyCode::Char('c') => Some(Intent::Complete),
                    KeyCode::Char('o') => Some(Intent::Open),
                    _ => None,
                };
                if let Some(intent) = intent {
                    self.save_continuity(Change::Intent {
                        host: &host,
                        id: &id,
                        intent,
                    });
                    self.select_resume(0);
                } else {
                    self.scroll_details(event.code);
                }
            }
            Panel::ForgetObservation { host, id, back } => {
                if event.code == KeyCode::Char('y') {
                    self.save_continuity(Change::Forget {
                        host: &host,
                        id: &id,
                    });
                    if self.continuity.error.is_empty() {
                        self.continuity.panel = back.then_some(Panel::Resume);
                        self.select_resume(0);
                        self.notice = "Local observation forgotten. Saved or live observations may return. Pins, groups, remote records, conversation history and processes are unchanged.".into();
                    }
                } else {
                    self.scroll_details(event.code);
                }
            }
            Panel::Diagnostics | Panel::Computer(_) => {
                if event.code == KeyCode::Char('r') {
                    self.refresh_workspace_observations();
                    return Some(self.rescan(false));
                }
                self.scroll_details(event.code);
            }
        }
        None
    }

    fn scroll_details(&mut self, code: KeyCode) {
        self.continuity.scroll = match code {
            KeyCode::Down | KeyCode::Char('j') => self.continuity.scroll.saturating_add(1),
            KeyCode::PageDown => self.continuity.scroll.saturating_add(10),
            KeyCode::Up => self.continuity.scroll.saturating_sub(1),
            KeyCode::PageUp => self.continuity.scroll.saturating_sub(10),
            KeyCode::Home => 0,
            _ => self.continuity.scroll,
        };
    }

    fn computer_details(&self, host: &WorkspaceHost) -> Vec<String> {
        let last = self
            .continuity
            .catalog
            .hosts
            .iter()
            .find(|known| known.host.matches(&host.worker()))
            .and_then(|known| known.last_seen);
        let mut lines = vec![
            format!("Computer: {}", host.name),
            format!("Immutable key: {}", host.key),
            format!(
                "Destination: {}",
                host.destination.as_deref().unwrap_or("local")
            ),
            format!(
                "Last seen: {}",
                last.map_or("unknown".into(), |at| format!(
                    "{} ago (Unix {at})",
                    super::drawing::short_age((self.services.now)(), at)
                ))
            ),
        ];
        if let Some(entry) = self
            .entries
            .iter()
            .find(|entry| host.matches(&entry.worker))
        {
            lines.push(format!("Connection: {}", entry.status()));
            if let Some(inventory) = &entry.inventory {
                lines.push(inventory.detail.clone());
            }
        }
        lines
    }

    fn work_details(&self, work: &Work) -> Vec<String> {
        let mut lines = self.computer_details(&work.host);
        if matches!(
            self.work_actions(work).primary,
            Some(PrimaryAction::Details)
        ) {
            lines.push("Recovery is not available from this observation. Press r to refresh; no restart is sent.".into());
        }
        lines.extend([
            format!("Work: {}", work.name),
            format!(
                "Session status: {}",
                if self.live_work(work).is_some() {
                    "Live"
                } else {
                    "Cached observation; not confirmed live"
                }
            ),
            format!("Task state: {}", intent_label(work.intent)),
            format!(
                "Last observed: {}",
                work.last_seen
                    .map_or("unknown; imported recovery metadata".into(), |at| format!(
                        "{} ago (Unix {at})",
                        super::drawing::short_age((self.services.now)(), at)
                    ))
            ),
            format!(
                "Runtime: {} pid {} start {} created {}",
                work.runtime.id,
                work.runtime.server_pid,
                work.runtime.server_start,
                work.runtime.created
            ),
            format!("Socket: {}", work.runtime.socket_path),
            format!("Observed directory: {}", work.directory),
            format!("Observed program: {}", work.program),
        ]);
        if let Some(origin) = &work.origin {
            lines.push(format!(
                "Origin: launched by Delux at Unix {}",
                origin.submitted
            ));
            lines.push(format!("Submitted launcher: {}", origin.mode));
            lines.push(format!(
                "Submitted profile: {}",
                if origin.profile.is_empty() {
                    "default / none"
                } else {
                    &origin.profile
                }
            ));
            lines.push(format!("Submitted directory: {}", origin.directory));
        } else {
            lines.push("Origin: observed; launch origin unknown".into());
        }
        if let Some(saved) = self.saved_work(work) {
            lines.push(format!("Workspace ID: {}", saved.record.id));
            lines.push(format!("Recovery status: {}", self.workspace_status(saved)));
            let exact = saved
                .record
                .windows
                .iter()
                .flat_map(|window| &window.panes)
                .any(|pane| pane.omp.is_some());
            lines.push(format!(
                "Recovery fidelity: {}",
                self.work_recoverability(work, saved)
            ));
            if !exact {
                lines.push("The recorder did not capture an exact OMP identity for this work. Historical conversation identity cannot be reconstructed from its name or directory.".into());
                lines.push("When Missing is confirmed, Enter offers Choose conversation: review the profile, then explicitly launch OMP --resume on this computer in the saved active pane directory. Select the conversation yourself. l restores shells only.".into());
                lines.push("The chooser loads Delux's private recorder for this launch; global profile extensions are unchanged. For other existing OMP sessions, use F2 → Set up exact OMP recovery, then safely restart/resume OMP to load the recorder. Setup cannot retroactively recover missing identities.".into());
            }
            for window in &saved.record.windows {
                lines.push(format!("Window: {}", window.name));
                for pane in &window.panes {
                    lines.push(format!("  Pane {} directory {}", pane.id, pane.directory));
                    if let Some(omp) = &pane.omp {
                        lines.extend([
                            format!("  OMP conversation: {}", omp.session_id),
                            format!("  History file: {}", omp.session_file),
                            format!(
                                "  Profile: {}",
                                if omp.profile.is_empty() {
                                    "default"
                                } else {
                                    &omp.profile
                                }
                            ),
                            format!("  OMP cwd: {}", omp.cwd),
                        ]);
                    }
                }
            }
            if let Some(lineage) = &saved.record.lineage {
                lines.push(format!(
                    "Restored at Unix {} from {} pid {} start {} created {} socket {}",
                    lineage.restored_at,
                    lineage.previous.id,
                    lineage.previous.server_pid,
                    lineage.previous.server_start,
                    lineage.previous.created,
                    lineage.previous.socket_path
                ));
            } else {
                lines.push("Restored lineage: unknown".into());
            }
        } else {
            lines.push("Recovery fidelity: observation only; no saved recovery payload".into());
        }
        lines
    }

    fn resume_help(&self) -> String {
        let completed = if self.continuity.completed {
            "c hide completed"
        } else {
            "c include completed"
        };
        let Some(index) = self.resume_selected() else {
            return format!("Esc back\n{completed} · r refresh · F2 recording");
        };
        let actions = self.work_actions(&self.continuity.catalog.work[index]);
        let (prefix, primary) = actions
            .primary
            .map_or(("", "Request pending"), |action| ("Enter ", action.label()));
        let stop = if actions.stop { " · x stop" } else { "" };
        let layout = if actions.shell_layout {
            "l restore shell layout · "
        } else {
            ""
        };
        let (forget, separator) = actions
            .forget
            .map_or(("", ""), |action| (action.label(), " · "));
        format!(
            "↑↓ select · {prefix}{primary} · i details{stop} · Esc back\n{layout}{forget}{separator}{completed} · r refresh · F2 recording"
        )
    }

    pub(super) fn render_continuity(&mut self, frame: &mut Frame<'_>, area: Rect) {
        let panel = self.continuity.panel.clone().expect("continuity panel");
        if matches!(panel, Panel::Resume) {
            self.select_resume(0);
        }
        let (title, help): (&str, Cow<'static, str>) = match &panel {
            Panel::Resume => (" Resume work ", self.resume_help().into()),
            Panel::Details { host, id, .. } => {
                let intent = self
                    .continuity
                    .catalog
                    .work
                    .iter()
                    .find(|work| work.host.matches(&host.worker()) && work.id == *id)
                    .map(|work| work.intent);
                let actions = match intent {
                    Some(Intent::Open) => "k Keep for later · c Complete",
                    Some(Intent::Kept) => "c Complete · o Reopen",
                    Some(Intent::Complete) => "k Keep for later · o Reopen",
                    None => "",
                };
                (
                    " Details ",
                    format!("{actions} · d Forget local observation\n↑↓/PgUp/PgDn scroll · r refresh · Esc back").into(),
                )
            }
            Panel::ForgetObservation { .. } => (
                " Forget local observation? ",
                "y forget local observation · Esc cancel · ↑↓/PgUp/PgDn scroll".into(),
            ),
            Panel::Computer(_) => (
                " Computer details ",
                "↑↓/PgUp/PgDn scroll · r refresh · Esc back".into(),
            ),
            Panel::Diagnostics => (
                " Diagnostics ",
                "↑↓/PgUp/PgDn scroll · r refresh · Esc back".into(),
            ),
        };
        let block = Block::bordered()
            .title(title)
            .border_style(self.tint.accent());
        let inner = block.inner(area);
        frame.render_widget(block, area);
        let help = Paragraph::new(help)
            .style(crate::theme::muted())
            .wrap(Wrap { trim: false });
        let help_height = if matches!(panel, Panel::Resume) {
            help.line_count(inner.width).min(u16::MAX as usize) as u16
        } else {
            3
        };
        let [content, status, footer] = Layout::vertical([
            Constraint::Min(0),
            Constraint::Length(3),
            Constraint::Length(help_height),
        ])
        .areas(inner);
        if matches!(panel, Panel::Resume) {
            let items: Vec<_> = self
                .resume_indices()
                .iter()
                .map(|&index| {
                    let work = &self.continuity.catalog.work[index];
                    let state = if self.live_work(work).is_some() {
                        "Running"
                    } else {
                        "Cached / reconnect to check"
                    };
                    let state = self
                        .saved_work(work)
                        .map_or(state, |saved| self.workspace_status(saved));
                    ListItem::new(vec![
                        Line::raw(display(
                            &format!(
                                "{} · {} · {} · {}{}",
                                work.name,
                                work.host.name,
                                intent_label(work.intent),
                                state,
                                self.saved_work(work)
                                    .map_or_else(String::new, |saved| format!(
                                        " · {}",
                                        self.work_recoverability(work, saved)
                                    )),
                            ),
                            500,
                        )),
                        Line::raw(
                            self.work_actions(work).primary.map_or(
                                "Request pending; wait for completion",
                                PrimaryAction::hint,
                            ),
                        ),
                    ])
                })
                .collect();
            if items.is_empty() {
                let completed = if self.continuity.completed {
                    "Completed work is included."
                } else {
                    "Press c to include completed work."
                };
                frame.render_widget(
                    Paragraph::new(format!(
                        "No work to resume. Esc returns to Browse. Select work, press i, then k to Keep for later. {completed} Remembering work does not enable remote recording."
                    ))
                    .wrap(Wrap { trim: false }),
                    content,
                );
            } else {
                frame.render_stateful_widget(
                    List::new(items).highlight_style(self.tint.selected()),
                    content,
                    &mut self.continuity.list,
                );
            }
        } else {
            let mut lines = match panel {
                Panel::Details { host, id, .. } => self
                    .continuity
                    .catalog
                    .work
                    .iter()
                    .find(|work| {
                        work.host.matches(&host.worker())
                            && work.id == id
                            && self.host_in_scope(&host.worker())
                    })
                    .map_or_else(
                        || vec!["Work metadata unavailable.".into()],
                        |work| self.work_details(work),
                    ),
                Panel::ForgetObservation { host, id, .. } => {
                    let name = self
                        .continuity
                        .catalog
                        .work
                        .iter()
                        .find(|work| work.host.matches(&host.worker()) && work.id == id)
                        .map_or("Unavailable work", |work| work.name.as_str());
                    vec![
                        format!("Forget the local observation of {name} on {}?", host.name),
                        "Only this local observation and its task state are removed.".into(),
                        "Pins, groups, remote records, conversation history and processes are unchanged.".into(),
                        "Saved or live observations may return after refresh. This does not disable recording.".into(),
                        "Cancel is default. Press y to forget only this local observation.".into(),
                    ]
                }
                Panel::Computer(host) => {
                    if self.host_in_scope(&host.worker()) {
                        self.computer_details(&host)
                    } else {
                        vec!["Computer is outside the current scope.".into()]
                    }
                }
                Panel::Diagnostics => {
                    let mut lines = vec!["Delux never starts Tailscale or signs you in automatically.".into(),
                        "Discovery loss is not proof that work stopped. Active terminals are left connected.".into()];
                    for diagnostic in &self.continuity.diagnostics {
                        lines.push(format!("{:?}: {}", diagnostic.code, diagnostic.detail));
                        lines.push(format!("Manual action: {}", diagnostic.action));
                    }
                    if !self.warning.is_empty() {
                        lines.push(self.warning.clone());
                    }
                    for entry in &self.entries {
                        if entry.status() != Status::Ready {
                            lines.extend(
                                self.computer_details(&WorkspaceHost::from_worker(&entry.worker)),
                            );
                            lines.push(match entry.status() {
                                Status::HostTrust => "Inspect the SSH fingerprint manually. A changed key must be investigated; do not bypass trust.",
                                Status::AuthRequired => "Check the SSH username and credentials. Use u to edit the saved user.",
                                _ => "Check this computer's network and SSH access, then press r to refresh.",
                            }.into());
                        }
                    }
                    if !self.state_error.is_empty() {
                        lines.push(format!("Preferences/recovery: {}", self.state_error));
                    }
                    if !self.workspace_ui.message.is_empty() {
                        lines.push(format!("Recovery: {}", self.workspace_ui.message));
                    }
                    lines
                }
                Panel::Resume => unreachable!(),
            };
            if !self.continuity.error.is_empty() {
                lines.push(format!("Continuity storage: {}", self.continuity.error));
            }
            let text = lines
                .into_iter()
                .map(|line| display(&line, 8192))
                .collect::<Vec<_>>()
                .join("\n");
            let paragraph = Paragraph::new(text).wrap(Wrap { trim: false });
            let max = paragraph
                .line_count(content.width)
                .saturating_sub(content.height as usize)
                .min(u16::MAX as usize) as u16;
            self.continuity.scroll = self.continuity.scroll.min(max);
            frame.render_widget(paragraph.scroll((self.continuity.scroll, 0)), content);
        }
        let mut message = if !self.continuity.error.is_empty() {
            self.continuity.error.clone()
        } else {
            format!("{} {}", self.notice, self.workspace_ui.message)
        };
        if let Some(progress) = self.workspace_ui.progress() {
            message = format!("{progress} · {message}");
        }
        frame.render_widget(
            Paragraph::new(display(&message, 1000)).wrap(Wrap { trim: false }),
            status,
        );
        frame.render_widget(help, footer);
    }
}

fn intent_label(intent: Intent) -> &'static str {
    match intent {
        Intent::Open => "Open",
        Intent::Kept => "Kept",
        Intent::Complete => "Complete",
    }
}
