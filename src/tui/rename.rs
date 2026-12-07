//! Inline rename of one captured live session; its pin and group follow it.

use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::text::Line;

use super::{Command, Picker, Selection, same_session};
use crate::app::{Inventory, RenameError, Status};
use crate::display::display;
use crate::groups::{Change as GroupChange, SessionKey};
use crate::state::StateChange;
use crate::theme::{self, Tint};
use crate::tmux::Session;
use crate::workers::Worker;

/// The name field for one computer and one tmux lifetime, captured when opened.
pub(super) struct RenameDialog {
    pub worker: Worker,
    pub session: Session,
    pub text: String,
    pub error: String,
}

impl Picker {
    pub(super) fn start_renaming(&mut self) {
        if self.ending_pending.is_some()
            || self.creation_pending.is_some()
            || self.renaming_pending.is_some()
        {
            self.notice = "Waiting for the previous session request to settle…".into();
            return;
        }
        let Some((worker, session)) = self.selected_session() else {
            self.notice = "Select a live session to rename.".into();
            return;
        };
        self.renaming = Some(RenameDialog {
            text: session.name.clone(),
            worker,
            session,
            error: String::new(),
        });
        self.notice.clear();
    }

    pub(super) fn rename_key(&mut self, key: KeyEvent) -> Option<Command> {
        if key.code == KeyCode::Esc
            || (key.code == KeyCode::Char('c') && key.modifiers.contains(KeyModifiers::CONTROL))
        {
            self.renaming = None;
            if let Some(cancel) = &self.renaming_pending {
                cancel.cancel();
                self.notice =
                    "Stopped waiting; the session may already be renamed. Waiting to rescan."
                        .into();
            } else {
                self.notice.clear();
            }
            return None;
        }
        if self.renaming_pending.is_some() {
            return None;
        }
        let dialog = self.renaming.as_mut()?;
        if key.modifiers.contains(KeyModifiers::CONTROL) && key.code == KeyCode::Char('u') {
            dialog.text.clear();
            dialog.error.clear();
            return None;
        }
        if key
            .modifiers
            .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT)
        {
            return None;
        }
        match key.code {
            KeyCode::Enter => return self.submit_rename(),
            KeyCode::Backspace => {
                dialog.text.pop();
                dialog.error.clear();
            }
            KeyCode::Char(ch) if !ch.is_control() => {
                dialog.text.push(ch);
                dialog.error.clear();
            }
            _ => {}
        }
        None
    }

    pub(super) fn rename_paste(&mut self, text: &str) {
        if self.renaming_pending.is_none()
            && let Some(dialog) = &mut self.renaming
        {
            dialog
                .text
                .extend(text.chars().filter(|ch| !ch.is_control()));
            dialog.error.clear();
        }
    }

    fn submit_rename(&mut self) -> Option<Command> {
        let dialog = self.renaming.as_ref()?;
        let error = if let Err(error) = crate::tmux::validate_rename(&dialog.session, &dialog.text)
        {
            error
        } else if self.scanning {
            "Wait for the rescan to finish before renaming.".into()
        } else if !self.entries.iter().any(|entry| {
            entry.worker.key == dialog.worker.key
                && entry.worker.destination == dialog.worker.destination
                && entry.sessions().iter().any(|current| {
                    same_session(current, &dialog.session) && current.name == dialog.session.name
                })
        }) {
            "Session or computer changed. Esc, then select the session again.".into()
        } else {
            let cancel = self.cancel.child();
            self.renaming_pending = Some(cancel.clone());
            return Some(Command::Rename {
                worker: dialog.worker.clone(),
                session: dialog.session.clone(),
                name: dialog.text.clone(),
                cancel,
            });
        };
        self.renaming.as_mut()?.error = error;
        None
    }

    pub(super) fn renamed(
        &mut self,
        worker: Worker,
        session: Session,
        result: Result<(Session, Vec<Session>), RenameError>,
    ) -> Option<Command> {
        self.renaming_pending.take()?;
        let old = display(&session.name, 120);
        let computer = display(&worker.name, 120);
        let (renamed, sessions) = match result {
            Ok(renamed) => renamed,
            Err(RenameError::Rejected(detail)) => {
                match &mut self.renaming {
                    Some(dialog) => dialog.error = display(&detail, 600),
                    None => {
                        self.notice = format!("{old} was not renamed: {}", display(&detail, 600))
                    }
                }
                return None;
            }
            Err(RenameError::Changed) => {
                self.renaming = None;
                self.notice = format!(
                    "Rename not confirmed: {old} on {computer} ended, was replaced, or was renamed elsewhere. Rescanning; no retry was sent."
                );
                return Some(self.rescan(false));
            }
            Err(RenameError::Uncertain(detail)) => {
                self.renaming = None;
                self.notice = format!(
                    "Rename {old}: {} No retry was sent; pins and groups were not moved.",
                    display(&detail, 600)
                );
                return Some(self.rescan(false));
            }
        };
        self.renaming = None;
        let new = display(&renamed.name, 120);
        let followed = self.selected_session().is_some_and(|(current, selected)| {
            current.key == worker.key
                && current.destination == worker.destination
                && same_session(&selected, &session)
        });
        let Some(entry) = self.entries.iter_mut().find(|entry| {
            entry.worker.key == worker.key && entry.worker.destination == worker.destination
        }) else {
            self.notice = format!(
                "Renamed {old} to {new}, but {computer} changed; pins and groups were not moved. Rescanning."
            );
            return Some(self.rescan(false));
        };
        // A scan started before the rename must not restore the old name.
        self.pending.remove(&worker.key);
        entry.update_inventory(
            Inventory {
                worker: worker.clone(),
                sessions,
                status: Status::Ready,
                detail: String::new(),
            },
            false,
        );
        self.observe_work(&worker, std::slice::from_ref(&renamed));
        // Terminals are bound to the lifetime; only their labels change.
        if let Some(active) = &mut self.active
            && active.matches(&worker, Some(&renamed))
            && let Some(current) = &mut active.session
        {
            current.name.clone_from(&renamed.name);
        }
        for shell in self.shell.iter_mut().chain(&mut self.parked_shells) {
            if shell.matches(&worker, &renamed) {
                shell.session.name.clone_from(&renamed.name);
            }
        }
        let (from, to) = (session.name.as_str(), renamed.name.as_str());
        let follow = |key: &mut SessionKey| {
            if key.worker == worker.key && key.session == from {
                to.clone_into(&mut key.session);
            }
        };
        for selection in [&mut self.selection, &mut self.other_selection] {
            if let Selection::Pinned(key) | Selection::Grouped { key, .. } = selection {
                follow(key);
            }
        }
        let mut marked = SessionKey {
            worker: worker.key.clone(),
            session: from.to_owned(),
        };
        if self.marked.remove(&marked) {
            follow(&mut marked);
            self.marked.insert(marked);
        }
        let unmoved = self.move_session_metadata(&worker.key, from, to);
        self.notice = if unmoved.is_empty() {
            format!("Renamed {old} to {new} on {computer}.")
        } else {
            format!(
                "Renamed {old} to {new} on {computer}. Not moved: {}. The session keeps its new name.",
                unmoved.join("; ")
            )
        };
        self.rebuild();
        if followed
            && !self.selected_session().is_some_and(|(current, selected)| {
                current.key == worker.key && same_session(&selected, &renamed)
            })
        {
            self.show_session(&worker.key, &renamed.id);
        }
        None
    }

    /// Moves saved pin and group membership through their locked update paths,
    /// which reread each file so another Delux process's changes also move.
    /// Returns what could not be moved.
    fn move_session_metadata(&mut self, worker: &str, from: &str, to: &str) -> Vec<String> {
        let changes = [
            (StateChange::RenamePin { worker, from, to }, "its pin"),
            (
                StateChange::Groups(GroupChange::RenameSession { worker, from, to }),
                "its group membership",
            ),
        ];
        let mut unmoved = Vec::new();
        for (change, label) in changes {
            let result = if self.state_writable {
                (self.services.update_state)(change)
            } else {
                Err("saved preferences could not be read".into())
            };
            match result {
                Ok(state) => {
                    self.state = state;
                    self.state_error = self.state.storage_errors.join("\n");
                }
                Err(error) => unmoved.push(format!("{label} ({})", display(&error, 300))),
            }
        }
        unmoved
    }

    pub(super) fn rename_lines(&self, tint: Tint) -> Vec<Line<'static>> {
        let Some(dialog) = &self.renaming else {
            return Vec::new();
        };
        let mut lines = vec![Line::styled(
            format!(
                "Rename {} on {}: {}▏",
                display(&dialog.session.name, 80),
                display(&dialog.worker.name, 80),
                display(&dialog.text, 200),
            ),
            tint.accent(),
        )];
        if self.renaming_pending.is_some() {
            lines.push(Line::styled(
                "Renaming… waiting for confirmation; do not retry.",
                tint.secondary(),
            ));
        } else if !dialog.error.is_empty() {
            lines.push(Line::styled(display(&dialog.error, 600), theme::error()));
        }
        lines
    }
}
