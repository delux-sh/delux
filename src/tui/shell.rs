use ratatui::layout::Rect;

use super::{Command, Picker, same_session};
use crate::app::{Inventory, Status};
use crate::display::display;
use crate::embedded::EmbeddedTerminal;
use crate::tmux::Session;
use crate::workers::Worker;

pub(super) struct ShellTerminal {
    pub(super) worker: Worker,
    pub(super) session: Session,
    pub(super) terminal: EmbeddedTerminal,
}

impl ShellTerminal {
    pub(super) fn matches(&self, worker: &Worker, session: &Session) -> bool {
        self.worker.key == worker.key
            && self.worker.destination == worker.destination
            && same_session(&self.session, session)
    }

    fn completion_notice(&self, result: Result<i32, String>) -> String {
        let host = display(&self.worker.name, 80);
        let session = display(&self.session.name, 80);
        let id = display(&self.session.id, 80);
        match result {
            Ok(0) => format!("Shell on {host} for {session} ({id}) closed."),
            Ok(code) => format!(
                "Shell on {host} for {session} ({id}) exited with status {code}: {}",
                display(&self.terminal.contents(), 400),
            ),
            Err(error) => {
                format!(
                    "Shell on {host} for {session} ({id}): {}",
                    display(&error, 400)
                )
            }
        }
    }
}

impl Picker {
    pub(super) fn has_session_shell(&self) -> bool {
        self.active.as_ref().is_some_and(|active| {
            active.session.as_ref().is_some_and(|session| {
                self.shell
                    .as_ref()
                    .is_some_and(|shell| shell.matches(&active.worker, session))
            })
        })
    }

    fn reset_shell_view(&mut self) {
        self.shell_focused = false;
        self.shell_visible = false;
        self.shell_area = Rect::default();
        self.shell_close_area = Rect::default();
        if self.ending.as_ref().is_some_and(|ending| ending.shell_only) {
            self.ending = None;
        }
        self.shell_error = None;
    }

    pub(super) fn sync_shell(&mut self) {
        if self.has_session_shell() {
            return;
        }
        let mut swapped = false;
        if let Some(shell) = self.shell.take() {
            self.parked_shells.push(shell);
            swapped = true;
        }
        if let Some(active) = &self.active
            && let Some(session) = &active.session
            && let Some(index) = self
                .parked_shells
                .iter()
                .position(|shell| shell.matches(&active.worker, session))
        {
            self.shell = Some(self.parked_shells.swap_remove(index));
            swapped = true;
        }
        if swapped {
            self.reset_shell_view();
            if self.active.is_none() {
                self.terminal_focused = false;
            }
        }
    }

    pub(super) fn reconcile_shells(&mut self, inventory: &Inventory) {
        if inventory.status != Status::Ready {
            return;
        }
        let worker = &inventory.worker;
        let absent = |shell: &ShellTerminal| {
            shell.worker.key == worker.key
                && shell.worker.destination == worker.destination
                && !inventory
                    .sessions
                    .iter()
                    .any(|session| same_session(&shell.session, session))
        };
        self.parked_shells.retain(|shell| !absent(shell));
        if self.shell.as_ref().is_some_and(absent) {
            self.finish_shell(Ok(0));
        }
    }

    pub(super) fn close_session_shell(&mut self, worker: &Worker, session: &Session) {
        self.parked_shells
            .retain(|shell| !shell.matches(worker, session));
        if self
            .shell
            .as_ref()
            .is_some_and(|shell| shell.matches(worker, session))
        {
            self.finish_shell(Ok(0));
        }
    }

    pub(super) fn open_shell(&mut self) {
        self.sync_shell();
        if self.shell.is_some() {
            self.shell_focused =
                !(self.terminal_focused && self.shell_focused) || self.active.is_none();
            self.terminal_focused = true;
            return;
        }
        let Some((active, session)) = self
            .active
            .as_ref()
            .and_then(|active| active.session.as_ref().map(|session| (active, session)))
        else {
            self.notice =
                "Open an agent session first, then press F4 for a shell on its computer.".into();
            return;
        };
        let worker = active.worker.clone();
        let session = session.clone();
        let args = crate::app::shell_command(&worker);
        match EmbeddedTerminal::spawn(
            &args,
            self.terminal_area.height.max(1),
            self.terminal_area.width.max(1),
        ) {
            Ok(terminal) => {
                self.shell = Some(ShellTerminal {
                    worker,
                    session,
                    terminal,
                });
                self.shell_error = None;
                self.shell_focused = true;
                self.terminal_focused = true;
                self.notice.clear();
            }
            Err(error) => {
                self.notice = format!(
                    "Open shell on {} for {} ({}) failed: {}",
                    display(&worker.name, 80),
                    display(&session.name, 80),
                    display(&session.id, 80),
                    display(&error.to_string(), 400),
                );
            }
        }
    }

    pub(super) fn poll_shell(&mut self) {
        self.sync_shell();
        if let Some(error) = self.shell_error.take() {
            self.finish_shell(Err(error));
        } else if let Some(shell) = &mut self.shell {
            match shell.terminal.poll() {
                Ok(None) => {}
                Ok(Some(code)) => self.finish_shell(Ok(code)),
                Err(error) => self.finish_shell(Err(error.to_string())),
            }
        }
        let mut index = 0;
        while index < self.parked_shells.len() {
            let result = match self.parked_shells[index].terminal.poll() {
                Ok(None) => {
                    index += 1;
                    continue;
                }
                Ok(Some(code)) => Ok(code),
                Err(error) => Err(error.to_string()),
            };
            let shell = self.parked_shells.swap_remove(index);
            if !matches!(&result, Ok(0)) {
                self.notice = shell.completion_notice(result);
            }
        }
    }

    pub(super) fn finish_shell(&mut self, result: Result<i32, String>) {
        let Some(shell) = self.shell.take() else {
            return;
        };
        if self.shell_focused && self.terminal_focused {
            self.terminal_focused = self.active.is_some();
        }
        self.reset_shell_view();
        self.notice = shell.completion_notice(result);
    }

    pub(super) fn input_terminal_visible(&self) -> bool {
        if self.shell_focused {
            self.shell_visible && self.has_session_shell()
        } else {
            self.terminal_visible && self.active.is_some()
        }
    }

    pub(super) fn input_terminal(&mut self) -> Option<&mut EmbeddedTerminal> {
        if self.shell_focused {
            if self.has_session_shell() {
                self.shell.as_mut().map(|shell| &mut shell.terminal)
            } else {
                None
            }
        } else {
            self.active.as_mut().map(|active| &mut active.terminal)
        }
    }

    pub(super) fn finish_input_terminal(&mut self, error: String) -> Option<Command> {
        if self.shell_focused {
            self.finish_shell(Err(error));
            None
        } else {
            self.finish_terminal(Err(error))
        }
    }
}
