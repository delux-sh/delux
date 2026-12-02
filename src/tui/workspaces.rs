//! Opt-in recovery UI. Observations never imply a restart, and failed probes never imply absence.
use std::collections::HashMap;
use std::time::{Duration, Instant};

use ratatui::Frame;
use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers, MouseEvent, MouseEventKind};
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::text::Line;
use ratatui::widgets::{Block, List, ListItem, ListState, Paragraph, Wrap};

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
    list: ListState,
    selected: Option<(HostKey, String)>,
    area: Rect,
    message: String,
    opening: bool,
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
            .and_then(|row| self.entries.get(row.entry))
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
        if !self.state.remember_workspaces {
            return;
        }
        self.workspace_ui.panel = Some(Panel::Workspaces);
        self.terminal_focused = false;
        self.select_workspace(0);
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
                self.state_error.clear();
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
        if self.workspace_ui.pending.is_some() || self.workspace_ui.opening {
            self.workspace_ui.message =
                "Waiting for the previous workspace request; no second request sent.".into();
            return None;
        }
        if !matches!(action, Action::Disable) && !self.state.remember_workspaces {
            return None;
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
        let worker = if self.state.remember_workspaces {
            self.entries
                .iter()
                .filter(|entry| entry.status() == Status::Ready)
                .map(|entry| &entry.worker)
                .find(|worker| due(worker))
                .cloned()
        } else {
            // Persisted queue survives quitting while a remote computer is offline.
            self.state
                .workspace_recorders
                .iter()
                .map(WorkspaceHost::worker)
                .filter(|worker| {
                    self.entries.iter().any(|entry| {
                        entry.worker.key == worker.key
                            && entry.worker.destination == worker.destination
                    })
                })
                .find(due)
        }?;
        let action = if self.state.remember_workspaces {
            Action::Scan
        } else {
            Action::Disable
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
                if !matches!(action, Action::Scan) {
                    self.workspace_ui.message.clear();
                }
                let mut saved = true;
                if matches!(action, Action::Disable) {
                    saved =
                        self.save_workspace_state(StateChange::WorkspaceRecorderDisabled(&host));
                } else if self.state.remember_workspaces {
                    if let Action::Forget(id) = &action {
                        saved = self
                            .save_workspace_state(StateChange::ForgetWorkspace { host: &host, id });
                    }
                    saved = self.save_workspace_state(StateChange::MergeWorkspaces {
                        host: &host,
                        records: &reply.snapshot.records,
                    }) && saved;
                }
                if saved && !reply.detail.is_empty() {
                    self.workspace_ui.message = display(&reply.detail, 1000);
                }
                self.workspace_ui.observations.insert(
                    key(&worker),
                    Observation {
                        at: now,
                        snapshot: Ok(reply.snapshot),
                    },
                );
                self.select_workspace(0);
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
                if self.state.remember_workspaces
                    && matches!(action, Action::Restart(_))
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
        if !self.state.remember_workspaces
            || !matches!(self.workspace_ui.panel, Some(Panel::Workspaces))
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
        if ready && let Some(session) = session {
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

    fn select_workspace(&mut self, step: isize) {
        if self.state.workspaces.is_empty() {
            self.workspace_ui.selected = None;
            self.workspace_ui.list.select(None);
            return;
        }
        let index = self
            .selected_workspace_index()
            .unwrap_or(0)
            .saturating_add_signed(step)
            .min(self.state.workspaces.len() - 1);
        let saved = &self.state.workspaces[index];
        self.workspace_ui.selected = Some((
            (saved.host.key.clone(), saved.host.destination.clone()),
            saved.record.id.clone(),
        ));
        self.workspace_ui.list.select(Some(index));
    }

    fn workspace_status(&self, saved: &SavedWorkspace) -> &'static str {
        let Some(entry) = self
            .entries
            .iter()
            .find(|entry| saved.host.matches(&entry.worker))
        else {
            return "Unavailable";
        };
        if self.scanning || entry.status() == Status::Scanning {
            return "Checking";
        }
        if entry.status() != Status::Ready {
            return "Unavailable";
        }
        let Some(observation) = self.workspace_ui.observations.get(&key(&entry.worker)) else {
            return "Unknown";
        };
        if self
            .clock
            .unwrap_or_else(Instant::now)
            .saturating_duration_since(observation.at)
            > FRESH
        {
            return "Unknown";
        }
        let Ok(snapshot) = &observation.snapshot else {
            return "Unknown";
        };
        if snapshot.live.contains(&saved.record.session) {
            "Running"
        } else {
            "Missing"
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
                    KeyCode::Down | KeyCode::Tab => cursor = (cursor + 1) % 4,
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
                        1 if self.state.remember_workspaces => {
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
                    self.workspace_ui.panel = Some(Panel::Workspaces);
                    self.workspace_ui.message = "Local copy removed. The remote record may return when this computer reconnects.".into();
                    self.select_workspace(0);
                }
            }
            Panel::Workspaces => {
                match event.code {
                    KeyCode::Up | KeyCode::Char('k') => self.select_workspace(-1),
                    KeyCode::Down | KeyCode::Char('j') => self.select_workspace(1),
                    KeyCode::PageUp => self.select_workspace(-5),
                    KeyCode::PageDown => self.select_workspace(5),
                    KeyCode::F(2) => self.open_workspace_settings(),
                    KeyCode::Char('r') => {
                        self.workspace_ui.attempts.clear();
                        self.workspace_ui.observations.clear();
                        self.workspace_ui.message.clear();
                        return Some(self.rescan(false));
                    }
                    KeyCode::Enter | KeyCode::Tab | KeyCode::Char('f') | KeyCode::Char('x') => {
                        if self.workspace_ui.pending.is_some() || self.workspace_ui.opening {
                            self.workspace_ui.message =
                                "Waiting for workspace request to finish.".into();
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
                                let description = format!("Restart {} on {}?\nRecreate {} windows and {total} panes; resume {omp} recorded OMP conversations. Other panes open shells in their saved directories; arbitrary commands and unsaved process memory are NOT restored. Existing name/conversation conflicts or missing history will stop recovery. No automatic retry.", display(&saved.record.name, 100), display(&worker.name, 100), saved.record.windows.len());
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
        if matches!(self.workspace_ui.panel, Some(Panel::Workspaces))
            && self
                .workspace_ui
                .area
                .contains((event.column, event.row).into())
        {
            match event.kind {
                MouseEventKind::ScrollUp => self.select_workspace(-1),
                MouseEventKind::ScrollDown => self.select_workspace(1),
                _ => {}
            }
        }
    }

    pub(super) fn render_workspaces(&mut self, frame: &mut Frame<'_>, area: Rect) {
        let panel = self.workspace_ui.panel.as_ref().expect("workspace panel");
        let title = if matches!(panel, Panel::Settings { .. }) {
            " Settings · Experimental "
        } else {
            " Workspaces · Experimental "
        };
        let block = Block::bordered()
            .title(title)
            .border_style(self.tint.accent());
        let inner = block.inner(area);
        frame.render_widget(block, area);
        let [content, message, footer] = Layout::vertical([
            Constraint::Min(0),
            Constraint::Length(if self.workspace_ui.message.is_empty() {
                0
            } else {
                3
            }),
            Constraint::Length(2),
        ])
        .areas(inner);
        self.workspace_ui.area = content;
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
                ];
                let mut lines: Vec<Line<'static>> = labels
                    .into_iter()
                    .enumerate()
                    .map(|(i, label)| {
                        Line::styled(
                            format!("{} {label}", if *cursor == i { ">" } else { " " }),
                            if *cursor == i {
                                self.tint.accent()
                            } else {
                                theme::muted()
                            },
                        )
                    })
                    .collect();
                lines.extend([
                    Line::raw(""),
                    Line::raw("Default off. Remembers discovered tmux sessions and directories on each computer (Python 3 required)."),
                    Line::raw("No automatic restart or command replay. OMP recovery requires explicit extension installation per profile."),
                    Line::raw("Records stay on disk after disabling. Remote recording stops when that computer can be reached."),
                    Line::raw(format!("Pending recorder shutdowns: {}", if self.state.remember_workspaces { 0 } else { self.state.workspace_recorders.len() })),
                ]);
                frame.render_widget(Paragraph::new(lines).wrap(Wrap { trim: false }), content);
                "↑↓ select · Enter/Space change · Esc back"
            }
            Panel::Profile { worker, text } => {
                frame.render_widget(Paragraph::new(format!("OMP recovery on {}\nProfile (blank = default): {text}▏\n\nEnter reviews the installation; nothing is installed yet.", display(&worker.name, 100))).wrap(Wrap { trim: false }), content);
                "Type profile · Enter review · Esc cancel"
            }
            Panel::Confirm { description, .. } | Panel::ForgetLocal { description, .. } => {
                frame.render_widget(
                    Paragraph::new(description.as_str()).wrap(Wrap { trim: false }),
                    content,
                );
                "Cancel is default · y confirm · Esc cancel"
            }
            Panel::Workspaces => {
                if self.state.workspaces.is_empty() {
                    frame.render_widget(Paragraph::new("No remembered workspaces yet. Reachable computers are checked in the background. Start or browse a tmux session; optional OMP setup remembers exact conversations even while Delux is closed.").wrap(Wrap { trim: false }), content);
                } else {
                    let items: Vec<_> = self
                        .state
                        .workspaces
                        .iter()
                        .map(|saved| {
                            let omp = saved
                                .record
                                .windows
                                .iter()
                                .flat_map(|w| &w.panes)
                                .filter(|p| p.omp.is_some())
                                .count();
                            let recovery = if omp == 0 {
                                "terminal structure only".into()
                            } else {
                                format!("{omp} exact OMP conversation(s)")
                            };
                            ListItem::new(vec![
                                Line::raw(format!(
                                    "{} · {} · {}",
                                    display(&saved.record.name, 80),
                                    display(&saved.host.name, 60),
                                    self.workspace_status(saved)
                                )),
                                Line::styled(format!("  {recovery}"), theme::muted()),
                            ])
                        })
                        .collect();
                    frame.render_stateful_widget(
                        List::new(items)
                            .highlight_symbol("> ")
                            .highlight_style(self.tint.accent()),
                        content,
                        &mut self.workspace_ui.list,
                    );
                }
                "↑↓ select · Enter open/restart · x stop · f forget · r refresh · F2 settings · Esc back"
            }
        };
        let status = if self.workspace_ui.pending.is_some() || self.workspace_ui.opening {
            "Working… "
        } else {
            ""
        };
        frame.render_widget(
            Paragraph::new(format!("{status}{}", self.workspace_ui.message))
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
