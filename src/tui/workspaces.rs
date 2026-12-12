//! Opt-in recovery UI. Observations never imply a restart, and failed probes never imply absence.
use std::collections::HashMap;
use std::time::{Duration, Instant};

use ratatui::Frame;
use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseEvent, MouseEventKind};
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, BorderType, Clear, Paragraph, Wrap};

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
    ChooseProfile {
        saved: SavedWorkspace,
        pane_id: String,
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

struct PendingRequest {
    host: WorkspaceHost,
    background: bool,
    cancel: Cancel,
}

#[derive(Default)]
pub(super) struct WorkspaceUi {
    pub panel: Option<Panel>,
    epoch: u64,
    pending: Option<PendingRequest>,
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
    pub(super) fn blocks_hiding(&self, worker: &Worker) -> bool {
        self.pending
            .as_ref()
            .is_some_and(|request| request.host.matches(worker) && !request.background)
    }

    pub(super) fn cancel_checks_for(&mut self, worker: &Worker) {
        if self
            .pending
            .as_ref()
            .is_some_and(|request| request.host.matches(worker) && request.background)
        {
            self.pending.take().unwrap().cancel.cancel();
            self.epoch = self.epoch.wrapping_add(1);
        }
    }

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
        if let Some(request) = &self.pending {
            request.cancel.cancel();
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
        if let Action::Restart(record) | Action::ChooseOmp { record, .. } | Action::Stop(record) =
            &action
        {
            let saved = self
                .state
                .workspaces
                .iter()
                .find(|saved| saved.host.matches(&worker) && saved.record == *record);
            let required = if matches!(action, Action::Restart(_) | Action::ChooseOmp { .. }) {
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
        self.workspace_ui.pending = Some(PendingRequest {
            host: WorkspaceHost::from_worker(&worker),
            background: matches!(action, Action::Scan | Action::Inspect | Action::Disable),
            cancel: cancel.clone(),
        });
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
                Some(
                    Panel::Confirm { .. }
                        | Panel::ForgetLocal { .. }
                        | Panel::Profile { .. }
                        | Panel::ChooseProfile { .. }
                )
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
        let pending = self.workspace_ui.pending.take()?;
        if pending.background && self.computer_hidden(&worker) {
            return None;
        }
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
                if matches!(action, Action::Restart(_) | Action::ChooseOmp { .. })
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
                Panel::Confirm { .. } | Panel::ForgetLocal { .. } | Panel::ChooseProfile { .. } => {
                    Some(Panel::Workspaces)
                }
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
            Panel::ChooseProfile {
                saved,
                pane_id,
                mut text,
            } => {
                match event.code {
                    KeyCode::Backspace => {
                        text.pop();
                    }
                    KeyCode::Char(ch) if !ch.is_control() && text.len() < 64 => text.push(ch),
                    KeyCode::Enter => {
                        let launcher = crate::launcher::Launcher {
                            mode: crate::launcher::LaunchMode::ResumeOmp,
                            profile: text.clone(),
                            command: String::new(),
                        };
                        if let Err(error) = launcher.validate() {
                            self.workspace_ui.message = error;
                            return None;
                        }
                        let profile = text.trim().to_owned();
                        let pane = saved
                            .record
                            .windows
                            .iter()
                            .flat_map(|window| &window.panes)
                            .find(|pane| pane.id == pane_id && pane.omp.is_none())?;
                        let description = format!(
                            "Choose conversation for {} on {}?\nNo exact OMP identity was recorded. Delux cannot infer the old conversation.\nLaunch omp --resume in saved pane {} at {} with profile {}. You choose the conversation in OMP; nothing is selected automatically.\nPrepare Delux's private recorder and load it for this launch so the chosen conversation can be captured; global profile extensions are unchanged. Recreate the saved layout; other panes open shells only. No process memory or arbitrary commands are restored. No automatic retry.",
                            display(&saved.record.name, 100),
                            display(&saved.host.name, 100),
                            pane.id,
                            display(&pane.directory, 4096),
                            if profile.is_empty() {
                                "default"
                            } else {
                                &profile
                            },
                        );
                        self.workspace_ui.scroll = 0;
                        self.workspace_ui.message.clear();
                        self.workspace_ui.panel = Some(Panel::Confirm {
                            worker: saved.host.worker(),
                            action: Action::ChooseOmp {
                                record: saved.record,
                                pane_id,
                                profile,
                            },
                            description,
                        });
                        return None;
                    }
                    _ => {}
                }
                self.workspace_ui.panel = Some(Panel::ChooseProfile {
                    saved,
                    pane_id,
                    text,
                });
            }
            Panel::Confirm { worker, action, .. } => {
                self.workspace_ui.scroll = match event.code {
                    KeyCode::Up => self.workspace_ui.scroll.saturating_sub(1),
                    KeyCode::Down => self.workspace_ui.scroll.saturating_add(1),
                    KeyCode::PageUp => self.workspace_ui.scroll.saturating_sub(10),
                    KeyCode::PageDown => self.workspace_ui.scroll.saturating_add(10),
                    _ => self.workspace_ui.scroll,
                };
                let recovery = matches!(action, Action::Restart(_) | Action::ChooseOmp { .. });
                if (event.code == KeyCode::Char('y') || (recovery && event.code == KeyCode::Enter))
                    && self.workspace_ui.pending.is_none()
                {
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
                    KeyCode::Enter
                    | KeyCode::Tab
                    | KeyCode::Char('l')
                    | KeyCode::Char('f')
                    | KeyCode::Char('x') => {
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
                                if omp == 0 && event.code != KeyCode::Char('l') {
                                    let pane = saved.record.windows.iter().find(|window| window.active)?
                                        .panes.iter().find(|pane| pane.active && pane.omp.is_none())?;
                                    let text = self.continuity.catalog.work.iter()
                                        .find(|work| work.host.matches(&worker)
                                            && self.saved_work(work).is_some_and(|current| current == &saved))
                                        .and_then(|work| work.origin.as_ref())
                                        .filter(|origin| matches!(origin.mode.as_str(), "OMP" | "Resume OMP" | "Resume OMP…"))
                                        .map_or_else(String::new, |origin| origin.profile.clone());
                                    self.workspace_ui.message.clear();
                                    self.workspace_ui.panel = Some(Panel::ChooseProfile {
                                        pane_id: pane.id.clone(), saved, text,
                                    });
                                    return None;
                                }
                                if omp != 0 && event.code == KeyCode::Char('l') {
                                    return None;
                                }
                                let mut description = if omp == 0 {
                                    format!("Restore shell layout for {} on {}?\nRecreate {} windows and {total} panes in saved directories. Shells only: no agent conversations will resume. No process memory or arbitrary commands are restored. No automatic retry.", display(&saved.record.name, 100), display(&worker.name, 100), saved.record.windows.len())
                                } else {
                                    format!("Resume conversation(s) for {} on {}?\nRecreate {} windows and {total} panes; resume {omp} recorded OMP conversations by exact identity and captured profile. Prepare and load Delux's private recorder for these launches; global profile extensions are unchanged. Other panes open shells in their saved directories; arbitrary commands and unsaved process memory are NOT restored. Existing name/conversation conflicts or missing history will stop recovery. No automatic retry.", display(&saved.record.name, 100), display(&worker.name, 100), saved.record.windows.len())
                                };
                                for pane in saved.record.windows.iter().flat_map(|window| &window.panes) {
                                    if let Some(omp) = &pane.omp {
                                        description.push_str(&format!("\nPane {}: conversation {}\nFile: {}\nProfile: {}\nCwd: {}",
                                            pane.id, omp.session_id, omp.session_file, if omp.profile.is_empty() { "default" } else { &omp.profile }, omp.cwd));
                                    }
                                }
                                self.workspace_ui.scroll = 0;
                                self.workspace_ui.message.clear();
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
        if let Some(
            Panel::Profile { text: profile, .. } | Panel::ChooseProfile { text: profile, .. },
        ) = &mut self.workspace_ui.panel
        {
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
        if let Panel::Confirm {
            action: action @ (Action::Restart(_) | Action::ChooseOmp { .. }),
            description,
            ..
        } = panel
        {
            let (title, confirm) = match action {
                Action::ChooseOmp { .. } => {
                    (" Choose conversation ", " Enter choose conversation ")
                }
                Action::Restart(record)
                    if record
                        .windows
                        .iter()
                        .flat_map(|window| &window.panes)
                        .any(|pane| pane.omp.is_some()) =>
                {
                    (" Resume conversations ", " Enter resume ")
                }
                _ => (" Restore shell layout ", " Enter restore shells "),
            };
            let width = area
                .width
                .saturating_sub(if area.width >= 24 { 4 } else { 0 })
                .min(88);
            let content_width = width.saturating_sub(4);
            let paragraph = Paragraph::new(
                description
                    .lines()
                    .map(|line| Line::raw(display(line, 65536)))
                    .collect::<Vec<_>>(),
            )
            .wrap(Wrap { trim: false });
            let status = Paragraph::new(self.workspace_ui.message.as_str())
                .style(theme::warning())
                .wrap(Wrap { trim: false });
            let status_height = if self.workspace_ui.message.is_empty() {
                0
            } else {
                status.line_count(content_width)
            };
            let mut actions = vec![Line::from(Span::styled(confirm, self.tint.selected()))];
            if confirm.len() + "  Esc cancel".len() <= usize::from(content_width) {
                actions[0].spans.push(Span::raw("  Esc cancel"));
            } else {
                actions.push(Line::raw("Esc cancel"));
            }
            actions.push(Line::styled("↑↓/PgUp/PgDn scroll", theme::muted()));
            let footer = Paragraph::new(actions).wrap(Wrap { trim: false });
            let footer_height = footer.line_count(content_width);
            let status_gap = usize::from(status_height > 0);
            let height = (paragraph.line_count(content_width)
                + status_height
                + footer_height
                + 3
                + status_gap)
                .min(usize::from(
                    area.height
                        .saturating_sub(if area.height >= 12 { 4 } else { 0 }),
                )) as u16;
            let popup = Rect::new(
                area.x + (area.width - width) / 2,
                area.y + (area.height - height) / 2,
                width,
                height,
            );
            let block = Block::bordered()
                .border_type(BorderType::Rounded)
                .title(title)
                .border_style(self.tint.accent())
                .padding(ratatui::widgets::Padding::horizontal(1));
            let inner = block.inner(popup);
            let [content, _, message, _, actions] = Layout::vertical([
                Constraint::Min(0),
                Constraint::Length(1),
                Constraint::Length(status_height as u16),
                Constraint::Length(status_gap as u16),
                Constraint::Length(footer_height as u16),
            ])
            .areas(inner);
            let max = paragraph
                .line_count(content.width)
                .saturating_sub(content.height as usize)
                .min(u16::MAX as usize) as u16;
            self.workspace_ui.scroll = self.workspace_ui.scroll.min(max);
            frame.render_widget(Clear, popup);
            frame.render_widget(block, popup);
            frame.render_widget(paragraph.scroll((self.workspace_ui.scroll, 0)), content);
            frame.render_widget(status, message);
            frame.render_widget(footer, actions);
            return;
        }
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
                        "No automatic restart or command replay. Recorded OMP launches and explicit recovery load a private recorder without changing global profile extensions.",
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
            Panel::ChooseProfile {
                saved,
                pane_id,
                text,
            } => {
                let directory = saved
                    .record
                    .windows
                    .iter()
                    .flat_map(|window| &window.panes)
                    .find(|pane| pane.id == *pane_id)
                    .map_or("", |pane| pane.directory.as_str());
                frame.render_widget(Paragraph::new(format!(
                    "Choose conversation · {}\nComputer: {}\nSaved directory: {}\n\nConversation identity not recorded; Delux cannot guess it.\nOMP profile (blank = default): {text}▏\n\nUse the profile that holds your conversation history. Enter reviews launching OMP's --resume chooser and setting up recording. Nothing launches yet.",
                    display(&saved.record.name, 100), display(&saved.host.name, 100),
                    display(directory, 4096),
                )).wrap(Wrap { trim: false }), content);
                "Type profile · Enter review · Esc cancel"
            }
            Panel::Confirm { description, .. } | Panel::ForgetLocal { description, .. } => {
                let lines: Vec<_> = description
                    .lines()
                    .map(|line| Line::raw(display(line, 65536)))
                    .collect();
                let paragraph = Paragraph::new(lines).wrap(Wrap { trim: false });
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
