//! Opt-in recovery UI. Observations never imply a restart, and failed probes never imply absence.
use std::collections::HashMap;
use std::time::{Duration, Instant};

use ratatui::Frame;
use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseEvent, MouseEventKind};
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::text::Line;
use ratatui::widgets::{Block, Paragraph, Wrap};

use super::{Command, Picker};
use crate::app::{Inventory, Status};
use crate::cancel::Cancel;
use crate::display::display;
use crate::state::{SavedWorkspace, StateChange, WorkspaceHost};
use crate::theme;
use crate::tmux::Session;
use crate::workers::Worker;
use crate::workspaces::{Action, Identity, Reply, Snapshot};

const REFRESH: Duration = Duration::from_secs(5);
const FRESH: Duration = Duration::from_secs(15);
type HostKey = (String, Option<String>);

#[derive(Clone)]
pub(super) enum Panel {
    Settings {
        cursor: usize,
        computer: Option<HostKey>,
    },
    Workspaces,
    Profile {
        worker: Worker,
        text: String,
    },
    Confirm {
        worker: Worker,
        action: Action,
        description: String,
    },
    ForgetLocal {
        host: WorkspaceHost,
        id: String,
        description: String,
    },
}

struct Observation {
    at: Instant,
    snapshot: Result<Snapshot, String>,
}

#[derive(Default)]
pub(super) struct WorkspaceUi {
    pub panel: Option<Panel>,
    epoch: u64,
    pending: Option<Cancel>,
    attempts: HashMap<HostKey, Instant>,
    observations: HashMap<HostKey, Observation>,
    selected: Option<(HostKey, String)>,
    pub(super) message: String,
    opening: bool,
    scroll: u16,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Decision {
    Running,
    Review,
    Blocked(&'static str),
}

impl WorkspaceUi {
    pub(super) fn progress(&self) -> Option<&'static str> {
        if self.opening {
            Some("Workspace request in progress. Checking the exact session before attaching.")
        } else if self.pending.is_some() {
            Some("Workspace request in progress. Press Enter again after completion.")
        } else {
            None
        }
    }

    pub(super) fn select_saved(&mut self, saved: &SavedWorkspace) {
        self.selected = Some((
            (saved.host.key.clone(), saved.host.destination.clone()),
            saved.record.id.clone(),
        ));
        self.scroll = 0;
    }
}

impl Drop for WorkspaceUi {
    fn drop(&mut self) {
        if let Some(cancel) = &self.pending {
            cancel.cancel();
        }
    }
}

fn key(worker: &Worker) -> HostKey {
    (worker.key.clone(), worker.destination.clone())
}

fn matches(identity: &Identity, session: &Session) -> bool {
    identity.id == session.id
        && identity.server_pid == session.server_pid
        && identity.server_start == session.server_start
        && identity.socket_path == session.socket_path
        && identity.created == session.created
}

impl Picker {
    pub(super) fn open_workspace_settings(&mut self) {
        let computer = self
            .current_row()
            .and_then(|row| self.row_entry(row))
            .or_else(|| self.entries.first())
            .map(|entry| key(&entry.worker));
        self.workspace_ui.panel = Some(Panel::Settings {
            cursor: 0,
            computer,
        });
        self.terminal_focused = false;
    }

    fn workspace_settings_computer(&self, computer: &Option<HostKey>) -> Option<usize> {
        let (name, destination) = computer.as_ref()?;
        self.entries
            .iter()
            .position(|entry| entry.worker.key == *name && entry.worker.destination == *destination)
    }

    pub(super) fn open_workspaces(&mut self) {
        self.open_resume();
    }

    pub(super) fn refresh_workspace_observations(&mut self) {
        self.workspace_ui.attempts.clear();
        self.workspace_ui.observations.clear();
        self.workspace_ui.message.clear();
    }

    /// Recovery settings must really be durable before enabling remote recording.
    fn save_workspace_state(&mut self, change: StateChange<'_>) -> bool {
        if !self.state_writable {
            self.workspace_ui.message =
                "Picker state is unreadable; repair it before enabling recovery.".into();
            return false;
        }
        match (self.services.update_state)(change) {
            Ok(state) => {
                self.state = state;
                self.state_error = self.state.storage_errors.join("\n");
                self.rebuild();
                true
            }
            Err(error) => {
                self.workspace_ui.message = format!(
                    "Could not save workspace settings: {}",
                    display(&error, 500)
                );
                self.state_error.clone_from(&self.workspace_ui.message);
                false
            }
        }
    }

    fn workspace_command(&mut self, worker: Worker, action: Action) -> Option<Command> {
        if self.workspace_ui.progress().is_some() {
            return None;
        }
        if let Err(error) = self.validate_current_scope(&worker) {
            self.workspace_ui.message = error;
            return None;
        }
        if matches!(action, Action::Scan | Action::InstallOmp { .. })
            && !self.state.remember_workspaces
        {
            return None;
        }
        if let Action::Restart(record) | Action::Stop(record) = &action {
            let saved = self
                .state
                .workspaces
                .iter()
                .find(|saved| saved.host.matches(&worker) && saved.record == *record);
            let required = if matches!(action, Action::Restart(_)) {
                Decision::Review
            } else {
                Decision::Running
            };
            if saved.is_none_or(|saved| self.workspace_decision(saved) != required) {
                self.workspace_ui.message = "Recovery evidence changed or expired. Reconnect and refresh; no operation sent.".into();
                return None;
            }
        }
        if matches!(action, Action::Scan | Action::InstallOmp { .. }) {
            let host = WorkspaceHost::from_worker(&worker);
            if !self
                .state
                .workspace_recorders
                .iter()
                .any(|h| h.matches(&worker))
                && !self.save_workspace_state(StateChange::RememberWorkspaceHost(&host))
            {
                return None;
            }
        }
        self.workspace_ui.epoch = self.workspace_ui.epoch.wrapping_add(1);
        let cancel = self.cancel.child();
        self.workspace_ui.pending = Some(cancel.clone());
        self.workspace_ui
            .attempts
            .insert(key(&worker), self.clock.unwrap_or_else(Instant::now));
        Some(Command::Workspace {
            epoch: self.workspace_ui.epoch,
            worker,
            action,
            cancel,
        })
    }

    pub(super) fn workspace_tick(&mut self, now: Instant) -> Option<Command> {
        if self.quit
            || self.scanning
            || self.workspace_ui.pending.is_some()
            || self.workspace_ui.opening
            || self.creation_pending.is_some()
            || self.ending_pending.is_some()
            || matches!(
                self.workspace_ui.panel,
                Some(Panel::Confirm { .. } | Panel::ForgetLocal { .. } | Panel::Profile { .. })
            )
        {
            return None;
        }
        let due = |worker: &Worker| {
            self.workspace_ui
                .attempts
                .get(&key(worker))
                .is_none_or(|at| now.saturating_duration_since(*at) >= REFRESH)
        };
        let ready = |worker: &Worker| {
            self.host_in_scope(worker)
                && self.entries.iter().any(|entry| {
                    entry.worker.key == worker.key
                        && entry.worker.destination == worker.destination
                        && entry.status() == Status::Ready
                })
        };
        let (worker, action) = if self.state.remember_workspaces {
            (
                self.entries
                    .iter()
                    .map(|entry| &entry.worker)
                    .find(|worker| ready(worker) && due(worker))
                    .cloned()?,
                Action::Scan,
            )
        } else if let Some(worker) = self
            .state
            .workspace_recorders
            .iter()
            .map(WorkspaceHost::worker)
            .find(|worker| ready(worker) && due(worker))
        {
            (worker, Action::Disable)
        } else {
            (
                self.state
                    .workspaces
                    .iter()
                    .map(|saved| saved.host.worker())
                    .find(|worker| ready(worker) && due(worker))?,
                Action::Inspect,
            )
        };
        self.workspace_command(worker, action)
    }

    pub(super) fn workspace_result(
        &mut self,
        epoch: u64,
        worker: Worker,
        action: Action,
        result: Result<Reply, String>,
    ) -> Option<Command> {
        if epoch != self.workspace_ui.epoch {
            return None;
        }
        self.workspace_ui.pending.take()?;
        let host = WorkspaceHost::from_worker(&worker);
        let now = self.clock.unwrap_or_else(Instant::now);
        match result {
            Err(error) => {
                self.workspace_ui.message = format!(
                    "{}: {}. Press r to refresh.",
                    display(&worker.name, 80),
                    display(error.trim_end_matches('.'), 600)
                );
                self.workspace_ui.observations.insert(
                    key(&worker),
                    Observation {
                        at: now,
                        snapshot: Err(error),
                    },
                );
            }
            Ok(reply) => {
                if !matches!(action, Action::Scan | Action::Inspect) {
                    self.workspace_ui.message.clear();
                }
                let mut saved = true;
                if matches!(action, Action::Disable) {
                    saved =
                        self.save_workspace_state(StateChange::WorkspaceRecorderDisabled(&host));
                } else {
                    if let Action::Forget(id) = &action {
                        saved = self
                            .save_workspace_state(StateChange::ForgetWorkspace { host: &host, id });
                    }
                    saved = self.save_workspace_state(StateChange::MergeWorkspaces {
                        host: &host,
                        records: &reply.snapshot.records,
                    }) && saved;
                }
                self.seed_continuity();
                if saved && matches!(action, Action::Scan | Action::Inspect) {
                    self.workspace_ui.message =
                        format!("Check complete for {}.", display(&worker.name, 80));
                    if !reply.detail.is_empty() {
                        self.workspace_ui.message.push('\n');
                        self.workspace_ui
                            .message
                            .push_str(&display(&reply.detail, 1000));
                    }
                } else if saved && !reply.detail.is_empty() {
                    self.workspace_ui.message = display(&reply.detail, 1000);
                }
                self.workspace_ui.observations.insert(
                    key(&worker),
                    Observation {
                        at: now,
                        snapshot: Ok(reply.snapshot),
                    },
                );
                if let Action::Stop(record) = &action {
                    if self.active.as_ref().is_some_and(|active| {
                        active.worker.key == worker.key
                            && active.worker.destination == worker.destination
                            && active
                                .session
                                .as_ref()
                                .is_some_and(|s| matches(&record.session, s))
                    }) {
                        self.active = None;
                        self.terminal_focused = false;
                        self.terminal_visible = false;
                    }
                    return Some(self.rescan(false));
                }
                if matches!(action, Action::Restart(_))
                    && matches!(self.workspace_ui.panel, Some(Panel::Workspaces))
                    && let Some(identity) = reply.restored
                {
                    self.workspace_ui.opening = true;
                    return Some(Command::OpenWorkspace {
                        worker,
                        identity,
                        cancel: self.cancel.child(),
                    });
                }
            }
        }
        None
    }

    pub(super) fn workspace_opened(
        &mut self,
        worker: Worker,
        identity: Identity,
        inventory: Inventory,
    ) -> Option<Command> {
        self.workspace_ui.opening = false;
        if !matches!(self.workspace_ui.panel, Some(Panel::Workspaces))
            || self.validate_current_scope(&worker).is_err()
        {
            return None;
        }
        let current = self.entries.iter_mut().find(|entry| {
            entry.worker.key == worker.key && entry.worker.destination == worker.destination
        });
        let Some(entry) = current else {
            self.workspace_ui.message =
                "Computer configuration changed; rescan before opening. Nothing else was started."
                    .into();
            return None;
        };
        let session = inventory
            .sessions
            .iter()
            .find(|session| matches(&identity, session))
            .cloned();
        let ready = inventory.status == Status::Ready;
        entry.update_inventory(inventory, false);
        if ready {
            let sessions = entry.sessions().to_vec();
            self.observe_work(&worker, &sessions);
        }
        if ready && let Some(session) = session {
            self.continuity.panel = None;
            self.workspace_ui.panel = None;
            self.show_session(&worker.key, &session.id);
            return self.activate();
        }
        self.workspace_ui.message = "The captured session is unavailable or changed; no replacement was selected. Refresh before retrying.".into();
        self.rebuild();
        None
    }

    fn selected_workspace_index(&self) -> Option<usize> {
        let (host, id) = self.workspace_ui.selected.as_ref()?;
        self.state.workspaces.iter().position(|saved| {
            saved.host.key == host.0 && saved.host.destination == host.1 && saved.record.id == *id
        })
    }

    pub(super) fn workspace_decision(&self, saved: &SavedWorkspace) -> Decision {
        if !self.continuity.scope_valid || !self.host_in_scope(&saved.host.worker()) {
            return Decision::Blocked("Out of scope");
        }
        let Some(entry) = self
            .entries
            .iter()
            .find(|entry| saved.host.matches(&entry.worker))
        else {
            return Decision::Blocked("Unavailable");
        };
        if self.scanning || entry.status() == Status::Scanning {
            return Decision::Blocked("Checking");
        }
        if entry.status() != Status::Ready {
            return Decision::Blocked("Unavailable");
        }
        let Some(observation) = self.workspace_ui.observations.get(&key(&entry.worker)) else {
            return Decision::Blocked("Unknown");
        };
        if self
            .clock
            .unwrap_or_else(Instant::now)
            .saturating_duration_since(observation.at)
            > FRESH
        {
            return Decision::Blocked("Unknown");
        }
        let Ok(snapshot) = &observation.snapshot else {
            return Decision::Blocked("Unknown");
        };
        if snapshot.pending_restarts.contains(&saved.record.id) {
            return Decision::Blocked("Uncertain restart; inspect computer");
        }
        if !snapshot.records.contains(&saved.record) {
            return Decision::Blocked("Saved record changed; refresh");
        }
        if snapshot.live.contains(&saved.record.session) {
            Decision::Running
        } else {
            Decision::Review
        }
    }

    pub(super) fn workspace_status(&self, saved: &SavedWorkspace) -> &'static str {
        match self.workspace_decision(saved) {
            Decision::Running => "Running",
            Decision::Review => "Missing",
            Decision::Blocked(reason) => reason,
        }
    }

    pub(super) fn workspace_key(&mut self, event: KeyEvent) -> Option<Command> {
        let panel = self.workspace_ui.panel.clone()?;
        if event.code == KeyCode::Esc
            || event.code == KeyCode::BackTab
            || (event.code == KeyCode::Char('c') && event.modifiers.contains(KeyModifiers::CONTROL))
        {
            self.workspace_ui.panel = match panel {
                Panel::Confirm {
                    worker,
                    action: Action::InstallOmp { .. },
                    ..
                }
                | Panel::Profile { worker, .. } => Some(Panel::Settings {
                    cursor: 2,
                    computer: Some(key(&worker)),
                }),
                Panel::Confirm { .. } | Panel::ForgetLocal { .. } => Some(Panel::Workspaces),
                _ => None,
            };
            if matches!(self.workspace_ui.panel, Some(Panel::Workspaces)) {
                self.open_resume();
            }
            return None;
        }
        if event
            .modifiers
            .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT)
        {
            return None;
        }
        match panel {
            Panel::Settings {
                mut cursor,
                mut computer,
            } => {
                let selected = self.workspace_settings_computer(&computer);
                match event.code {
                    KeyCode::Up => cursor = cursor.saturating_sub(1),
                    KeyCode::Down | KeyCode::Tab => cursor = (cursor + 1) % 5,
                    KeyCode::Left if cursor == 2 => {
                        computer = self
                            .entries
                            .get(selected.unwrap_or(0).saturating_sub(1))
                            .map(|entry| key(&entry.worker));
                    }
                    KeyCode::Right if cursor == 2 => {
                        let index = selected.map_or(0, |index| {
                            (index + 1).min(self.entries.len().saturating_sub(1))
                        });
                        computer = self.entries.get(index).map(|entry| key(&entry.worker));
                    }
                    KeyCode::Enter | KeyCode::Char(' ') => match cursor {
                        0 => {
                            if self.workspace_ui.pending.is_some() || self.workspace_ui.opening {
                                self.workspace_ui.message =
                                    "Wait for the current request before changing recording."
                                        .into();
                            } else {
                                let enabled = !self.state.remember_workspaces;
                                if self.save_workspace_state(StateChange::SetWorkspacesEnabled(
                                    enabled,
                                )) {
                                    self.workspace_ui.attempts.clear();
                                    self.workspace_ui.observations.clear();
                                    self.workspace_ui.message = if enabled {
                                        "Enabled. Remembering discovered sessions; no extensions installed and no sessions restarted."
                                    } else {
                                        "Disabled locally. Disabling remote recorders as computers become reachable; saved records and OMP history are retained."
                                    }.into();
                                }
                            }
                        }
                        1 => {
                            self.open_workspaces();
                            return None;
                        }
                        2 => {
                            let index =
                                selected.map_or(0, |index| (index + 1) % self.entries.len().max(1));
                            computer = self.entries.get(index).map(|entry| key(&entry.worker));
                        }
                        3 if self.state.remember_workspaces => {
                            if let Some(entry) = selected.and_then(|index| self.entries.get(index))
                            {
                                self.workspace_ui.panel = Some(Panel::Profile {
                                    worker: entry.worker.clone(),
                                    text: String::new(),
                                });
                                return None;
                            }
                        }
                        4 => {
                            let enabled = !self.state.groups.enabled;
                            self.workspace_ui.message = if self
                                .persist_group(super::GroupChange::SetEnabled(enabled))
                            {
                                if enabled {
                                    "Groups enabled. Saved groups are available; workspace recording is unchanged."
                                } else {
                                    "Groups disabled. Names, memberships and collapsed groups are retained; sessions and workspace recording are unchanged."
                                }.into()
                            } else {
                                self.state_error.clone()
                            };
                        }
                        _ => {}
                    },
                    _ => {}
                }
                self.workspace_ui.panel = Some(Panel::Settings { cursor, computer });
            }
            Panel::Profile { worker, mut text } => {
                match event.code {
                    KeyCode::Backspace => {
                        text.pop();
                    }
                    KeyCode::Char(ch) if !ch.is_control() && text.len() < 64 => text.push(ch),
                    KeyCode::Enter => {
                        let launcher = crate::launcher::Launcher {
                            mode: crate::launcher::LaunchMode::Omp,
                            profile: text.clone(),
                            command: String::new(),
                        };
                        if let Err(error) = launcher.validate() {
                            self.workspace_ui.message = error;
                            return None;
                        }
                        let description = format!(
                            "Install Delux's OMP workspace recorder on {} for profile {}?\nWrites delux-workspaces.ts in that profile's extensions directory. It records tmux structure and conversation IDs, not transcripts. Python 3 is required. Existing OMP processes must be restarted/resumed at a safe point; this does not restart them.",
                            display(&worker.name, 100),
                            if text.is_empty() { "default" } else { &text }
                        );
                        self.workspace_ui.panel = Some(Panel::Confirm {
                            worker,
                            action: Action::InstallOmp { profile: text },
                            description,
                        });
                        return None;
                    }
                    _ => {}
                }
                self.workspace_ui.panel = Some(Panel::Profile { worker, text });
            }
            Panel::Confirm { worker, action, .. } => {
                self.workspace_ui.scroll = match event.code {
                    KeyCode::Up => self.workspace_ui.scroll.saturating_sub(1),
                    KeyCode::Down => self.workspace_ui.scroll.saturating_add(1),
                    KeyCode::PageUp => self.workspace_ui.scroll.saturating_sub(10),
                    KeyCode::PageDown => self.workspace_ui.scroll.saturating_add(10),
                    _ => self.workspace_ui.scroll,
                };
                // Enter never approves a destructive/remote action accidentally.
                if event.code == KeyCode::Char('y') && self.workspace_ui.pending.is_none() {
                    let computer =
                        matches!(&action, Action::InstallOmp { .. }).then(|| key(&worker));
                    let command = self.workspace_command(worker, action.clone());
                    if command.is_some() {
                        self.workspace_ui.panel =
                            Some(if matches!(action, Action::InstallOmp { .. }) {
                                Panel::Settings {
                                    cursor: 3,
                                    computer,
                                }
                            } else {
                                Panel::Workspaces
                            });
                        if matches!(self.workspace_ui.panel, Some(Panel::Workspaces)) {
                            self.continuity.panel = Some(super::continuity::Panel::Resume);
                        }
                    }
                    return command;
                }
            }
            Panel::ForgetLocal { host, id, .. } => {
                if event.code == KeyCode::Char('y')
                    && self.workspace_ui.pending.is_none()
                    && self.save_workspace_state(StateChange::ForgetWorkspace {
                        host: &host,
                        id: &id,
                    })
                {
                    self.open_resume();
                    self.workspace_ui.message = "Local copy removed. The remote record may return when this computer reconnects.".into();
                    self.notice.clear();
                }
            }
            Panel::Workspaces => {
                match event.code {
                    KeyCode::Enter | KeyCode::Tab | KeyCode::Char('f') | KeyCode::Char('x') => {
                        if self.workspace_ui.progress().is_some() {
                            return None;
                        }
                        let saved = self
                            .state
                            .workspaces
                            .get(self.selected_workspace_index()?)?
                            .clone();
                        let worker = saved.host.worker();
                        if event.code == KeyCode::Char('x') {
                            if self.workspace_status(&saved) != "Running" {
                                self.workspace_ui.message = "Only a confirmed running workspace can be stopped. Refresh first.".into();
                                return None;
                            }
                            let description = format!(
                                "Stop {} on {} and free its process memory?\nDelux first saves the current terminal structure and known OMP identities, then ends this exact tmux session. All panes close; unsaved data and in-flight work may be lost. This is not process hibernation. The workspace record is retained for explicit restart.",
                                display(&saved.record.name, 100),
                                display(&worker.name, 100)
                            );
                            self.workspace_ui.panel = Some(Panel::Confirm {
                                worker,
                                action: Action::Stop(saved.record),
                                description,
                            });
                            return None;
                        }
                        if event.code == KeyCode::Char('f') {
                            if !self.entries.iter().any(|entry| {
                                saved.host.matches(&entry.worker) && entry.status() == Status::Ready
                            }) {
                                self.workspace_ui.panel = Some(Panel::ForgetLocal {
                                    description: format!(
                                        "Remove only the local copy of {}? This computer is unavailable. Its remote record and recording are unchanged, so the workspace may reappear after reconnecting. Running processes and OMP history are not deleted.",
                                        display(&saved.record.name, 100)
                                    ),
                                    host: saved.host,
                                    id: saved.record.id,
                                });
                                return None;
                            }
                            self.workspace_ui.panel = Some(Panel::Confirm {
                                worker,
                                action: Action::Forget(saved.record.id),
                                description: format!(
                                    "Permanently forget workspace {}? Running processes and OMP history are not deleted. This abandons its saved recovery record; it does not retry an interrupted restart. This runtime will no longer be automatically remembered.",
                                    display(&saved.record.name, 100)
                                ),
                            });
                        } else {
                            match self.workspace_status(&saved) {
                            "Running" => {
                                self.workspace_ui.opening = true;
                                return Some(Command::OpenWorkspace { worker, identity: saved.record.session, cancel: self.cancel.child() });
                            }
                            "Missing" => {
                                let panes = saved.record.windows.iter().flat_map(|w| &w.panes);
                                let total = panes.clone().count();
                                let omp = panes.filter(|p| p.omp.is_some()).count();
                                let mut description = format!("Restart {} on {}?\nRecreate {} windows and {total} panes; resume {omp} recorded OMP conversations. Other panes open shells in their saved directories; arbitrary commands and unsaved process memory are NOT restored. Existing name/conversation conflicts or missing history will stop recovery. No automatic retry.", display(&saved.record.name, 100), display(&worker.name, 100), saved.record.windows.len());
                                if omp == 0 {
                                    description.push_str("\nLayout only: shells only. No agent conversations will resume.");
                                }
                                for pane in saved.record.windows.iter().flat_map(|window| &window.panes) {
                                    if let Some(omp) = &pane.omp {
                                        description.push_str(&format!("\nPane {}: conversation {}\nFile: {}\nProfile: {}\nCwd: {}",
                                            pane.id, omp.session_id, omp.session_file, if omp.profile.is_empty() { "default" } else { &omp.profile }, omp.cwd));
                                    }
                                }
                                self.workspace_ui.scroll = 0;
                                self.workspace_ui.panel = Some(Panel::Confirm { worker, action: Action::Restart(saved.record), description });
                            }
                            _ => self.workspace_ui.message = "Cannot prove this session stopped. Reconnect the computer and press r; no restart was sent.".into(),
                        }
                        }
                    }
                    _ => {}
                }
            }
        }
        None
    }

    pub(super) fn workspace_paste(&mut self, text: &str) {
        if let Some(Panel::Profile { text: profile, .. }) = &mut self.workspace_ui.panel {
            profile.extend(
                text.chars()
                    .filter(|c| c.is_ascii_alphanumeric() || "._-".contains(*c))
                    .take(64usize.saturating_sub(profile.len())),
            );
        }
    }

    pub(super) fn workspace_mouse(&mut self, event: MouseEvent) {
        self.workspace_ui.scroll = match event.kind {
            MouseEventKind::ScrollUp => self.workspace_ui.scroll.saturating_sub(3),
            MouseEventKind::ScrollDown => self.workspace_ui.scroll.saturating_add(3),
            _ => self.workspace_ui.scroll,
        };
    }

    pub(super) fn render_workspaces(&mut self, frame: &mut Frame<'_>, area: Rect) {
        if matches!(self.workspace_ui.panel, Some(Panel::Workspaces)) {
            self.continuity.panel = Some(super::continuity::Panel::Resume);
            self.render_continuity(frame, area);
            return;
        }
        let panel = self.workspace_ui.panel.as_ref().expect("workspace panel");
        let title = if matches!(panel, Panel::Settings { .. }) {
            " Settings · Experimental "
        } else {
            " Resume work "
        };
        let block = Block::bordered()
            .title(title)
            .border_style(self.tint.accent());
        let inner = block.inner(area);
        frame.render_widget(block, area);
        let [content, message, footer] = Layout::vertical([
            Constraint::Min(0),
            Constraint::Length(
                if self.workspace_ui.message.is_empty() && self.workspace_ui.progress().is_none() {
                    0
                } else {
                    3
                },
            ),
            Constraint::Length(2),
        ])
        .areas(inner);
        let footer_text = match panel {
            Panel::Settings { cursor, computer } => {
                let computer = self
                    .workspace_settings_computer(computer)
                    .and_then(|index| self.entries.get(index))
                    .map_or("No computer selected".into(), |entry| {
                        display(&entry.worker.name, 100)
                    });
                let labels = [
                    format!(
                        "[{}] Remember workspaces (experimental)",
                        if self.state.remember_workspaces {
                            "x"
                        } else {
                            " "
                        }
                    ),
                    format!("Saved workspaces ({})", self.state.workspaces.len()),
                    format!("Computer: {computer}  [Left/Right]"),
                    "Set up exact OMP recovery on this computer…".into(),
                    format!(
                        "[{}] Groups (experimental)",
                        if self.state.groups.enabled { "x" } else { " " }
                    ),
                ];
                // Each option wraps on its own so the selected one is a full-width bar.
                let mut rest = content;
                for (i, label) in labels.into_iter().enumerate() {
                    let option =
                        Paragraph::new(label)
                            .wrap(Wrap { trim: false })
                            .style(if *cursor == i {
                                self.tint.selected()
                            } else {
                                theme::muted()
                            });
                    let height = (option.line_count(rest.width) as u16).min(rest.height);
                    let [row, below] =
                        Layout::vertical([Constraint::Length(height), Constraint::Min(0)])
                            .areas(rest);
                    frame.render_widget(option, row);
                    rest = below;
                }
                let lines = vec![
                    Line::raw(""),
                    Line::raw(
                        "Default off. Remembers discovered tmux sessions and directories on each computer (Python 3 required).",
                    ),
                    Line::raw(
                        "No automatic restart or command replay. OMP recovery requires explicit extension installation per profile.",
                    ),
                    Line::raw(
                        "Reinstall existing OMP recorders explicitly to preserve restored lineage with older installations.",
                    ),
                    Line::raw(
                        "Records stay on disk after disabling. Remote recording stops when that computer can be reached.",
                    ),
                    Line::raw(format!(
                        "Pending recorder shutdowns: {}",
                        if self.state.remember_workspaces {
                            0
                        } else {
                            self.state.workspace_recorders.len()
                        }
                    )),
                    Line::raw(
                        "Groups are local organization only, default off. Disabling keeps group metadata and running sessions.",
                    ),
                ];
                frame.render_widget(Paragraph::new(lines).wrap(Wrap { trim: false }), rest);
                "↑↓ select · Enter/Space change · Esc back"
            }
            Panel::Profile { worker, text } => {
                frame.render_widget(Paragraph::new(format!("OMP recovery on {}\nProfile (blank = default): {text}▏\n\nEnter reviews the installation; nothing is installed yet.", display(&worker.name, 100))).wrap(Wrap { trim: false }), content);
                "Type profile · Enter review · Esc cancel"
            }
            Panel::Confirm { description, .. } | Panel::ForgetLocal { description, .. } => {
                let paragraph =
                    Paragraph::new(display(description, 65536)).wrap(Wrap { trim: false });
                let max = paragraph
                    .line_count(content.width)
                    .saturating_sub(content.height as usize)
                    .min(u16::MAX as usize) as u16;
                self.workspace_ui.scroll = self.workspace_ui.scroll.min(max);
                frame.render_widget(paragraph.scroll((self.workspace_ui.scroll, 0)), content);
                "Cancel is default · y confirm · ↑↓/PgUp/PgDn scroll · Esc cancel"
            }
            Panel::Workspaces => unreachable!("Resume renders the continuity catalog"),
        };
        let status = if let Some(progress) = self.workspace_ui.progress() {
            format!("{progress}\n{}", self.workspace_ui.message)
        } else {
            self.workspace_ui.message.clone()
        };
        frame.render_widget(
            Paragraph::new(status)
                .style(theme::warning())
                .wrap(Wrap { trim: false }),
            message,
        );
        frame.render_widget(
            Paragraph::new(footer_text)
                .style(theme::muted())
                .wrap(Wrap { trim: false }),
            footer,
        );
    }
}
