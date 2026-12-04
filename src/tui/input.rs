//! Keyboard, mouse, paste, and computer/right-panel form handling.

use std::io;

use ratatui::crossterm::event::{
    KeyCode, KeyEvent, KeyEventKind, KeyModifiers, MouseButton, MouseEvent, MouseEventKind,
};

use super::confirmation::{ConfirmationAction, EndConfirmation};
use super::{Command, Picker, RowKind, UserInput, View};
use crate::app::{Choice, Status};
use crate::display::display;
use crate::exit_codes;
use crate::session_form::{FormAction, SessionForm};
use crate::workers::{validate_destination, with_user};

impl Picker {
    pub(super) fn key(&mut self, key: KeyEvent) -> Option<Command> {
        if key.kind == KeyEventKind::Release {
            return None;
        }
        self.show_scroll_hint = false;
        if self.workspace_ui.panel.is_some() {
            return self.workspace_key(key);
        }
        if self.reporting_setup.is_some() {
            return self.reporting_key(key);
        }
        if self.ending.is_some() {
            return self.ending_key(key);
        }
        if self.creation.is_some() {
            return self.creation_key(key);
        }
        if key.code == KeyCode::F(4)
            && key.modifiers.is_empty()
            && self.input.is_none()
            && self.add_input.is_none()
            && !self.filtering
        {
            self.open_shell();
            return None;
        }
        if key.code == KeyCode::BackTab
            || (key.code == KeyCode::Tab && key.modifiers.contains(KeyModifiers::SHIFT))
        {
            if self.input.as_ref().is_some_and(|input| input.connect) {
                self.input = None;
                self.notice.clear();
            }
            self.terminal_focused = false;
            return None;
        }
        if self.terminal_focused {
            if key.modifiers == KeyModifiers::SHIFT
                && matches!(key.code, KeyCode::Left | KeyCode::Right)
                && self.has_session_shell()
                && self.input.is_none()
                && self.add_input.is_none()
                && !self.filtering
            {
                self.shell_focused = key.code == KeyCode::Right;
                return None;
            }
            if key.code == KeyCode::Char('c')
                && key.modifiers.contains(KeyModifiers::CONTROL)
                && !self.shell_focused
                && self
                    .active
                    .as_ref()
                    .is_some_and(|active| active.session.is_none())
            {
                return self.finish_terminal(Ok(exit_codes::INTERRUPTED));
            }
            if self.input_terminal_visible()
                && let Some(terminal) = self.input_terminal()
                && let Err(error) = terminal.send_key(key)
            {
                if error.kind() == io::ErrorKind::WouldBlock {
                    self.notice = format!("Input not sent: {}", display(&error.to_string(), 200));
                    return None;
                }
                return self.finish_input_terminal(error.to_string());
            }
            return None;
        }
        if self.input.as_ref().is_some_and(|input| input.connect)
            && key.code == KeyCode::Char('c')
            && key.modifiers.contains(KeyModifiers::CONTROL)
        {
            self.input = None;
            self.notice.clear();
            return None;
        }
        if key.code == KeyCode::Char('c') && key.modifiers.contains(KeyModifiers::CONTROL) {
            self.code = exit_codes::INTERRUPTED;
            self.quit();
            return None;
        }
        if self.input.is_some() {
            return self.input_key(key);
        }
        if self.add_input.is_some() {
            return self.add_input_key(key);
        }
        if self.filtering {
            match key.code {
                KeyCode::Enter => {
                    // Accepting the filter commits its row; only cancelling
                    // returns to the row selected before filtering.
                    self.filtering = false;
                    self.remember();
                    return None;
                }
                KeyCode::Esc => {
                    self.filtering = false;
                    self.filter.clear();
                    self.rebuild();
                    return None;
                }
                KeyCode::Backspace => {
                    if self.filter.pop().is_some() {
                        self.rebuild();
                    }
                    return None;
                }
                KeyCode::Up | KeyCode::Down | KeyCode::PageUp | KeyCode::PageDown => {}
                _ => {
                    if let KeyCode::Char(ch) = key.code
                        && !key
                            .modifiers
                            .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT)
                    {
                        self.filter.push(ch);
                        self.rebuild();
                    }
                    return None;
                }
            }
        }
        // Modified keys are not the corresponding normal-mode shortcuts.
        if key
            .modifiers
            .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT)
        {
            return None;
        }
        match key.code {
            KeyCode::F(2) => self.open_workspace_settings(),
            KeyCode::Char('w') if self.state.remember_workspaces => self.open_workspaces(),
            KeyCode::Char(ch @ '1'..='9') if key.modifiers.is_empty() => {
                if let Some(index) = self
                    .rows
                    .iter()
                    .position(|row| row.shortcut == Some(ch as u8 - b'0'))
                {
                    self.cursor = Some(index);
                    self.remember();
                    return self.activate();
                }
            }
            KeyCode::Up | KeyCode::Char('k') => self.move_cursor(-1),
            KeyCode::Down | KeyCode::Char('j') => self.move_cursor(1),
            KeyCode::PageUp => self.move_cursor(-self.page()),
            KeyCode::PageDown => self.move_cursor(self.page()),
            KeyCode::Home | KeyCode::Char('g') => self.move_cursor(-(self.rows.len() as isize)),
            KeyCode::End | KeyCode::Char('G') => self.move_cursor(self.rows.len() as isize),
            KeyCode::Tab => {
                if self
                    .current_row()
                    .is_some_and(|row| self.session(row).is_some())
                {
                    return self.activate();
                } else if self.active.is_some() {
                    self.shell_focused = false;
                    self.terminal_focused = true;
                }
            }
            KeyCode::Char('v') => self.switch_view(),
            KeyCode::Char('s') if self.view == View::Attention => {
                return Some(self.start_reporting_setup());
            }
            KeyCode::Char('e') if self.view == View::Attention => {
                self.errors_expanded = !self.errors_expanded;
                self.rebuild();
            }
            KeyCode::Char('c') if self.view == View::Attention => {
                self.checks_expanded = !self.checks_expanded;
                self.rebuild();
            }
            KeyCode::Char('/') => self.filtering = true,
            KeyCode::Esc => {
                if !self.filter.is_empty() {
                    self.filter.clear();
                    self.rebuild();
                }
            }
            KeyCode::Char('f') => self.toggle_pin(),
            KeyCode::Char('n') => return self.start_creation(),
            KeyCode::Char('x') => self.start_ending(),
            KeyCode::Char('u') => return self.start_user_input(false),
            KeyCode::Char('a') => {
                if let Some(reason) = self.services.add_computer_unavailable {
                    self.notice = reason.into();
                } else {
                    self.add_input = Some(String::new());
                    self.notice.clear();
                }
            }
            KeyCode::Char('p') => {
                self.tint = self.tint.next();
                self.notice = format!("Selector tint: {}.", self.tint.label());
            }
            KeyCode::Char('r') => {
                self.notice.clear();
                return Some(self.rescan(true));
            }
            KeyCode::Char('q') => self.quit(),
            KeyCode::Enter => return self.activate(),
            _ => {}
        }
        None
    }

    fn stop_directory_completion(&mut self) {
        if let Some(cancel) = self.directory_completion_pending.take() {
            cancel.cancel();
        }
    }

    fn stop_launcher_lookup(&mut self) {
        if let Some(cancel) = self.launcher_lookup_pending.take() {
            cancel.cancel();
        }
    }

    pub(super) fn start_creation(&mut self) -> Option<Command> {
        if self.ending_pending.is_some() {
            self.notice = "Waiting for the end-session request to settle…".into();
            return None;
        }
        if self.creation_pending.is_some() {
            self.notice = "Waiting for the previous creation request to stop…".into();
            return None;
        }
        let Some(row) = self.current_row() else {
            self.notice = "Select a computer before creating a session.".into();
            return None;
        };
        let entry = &self.entries[row.entry];
        if entry.status() != Status::Ready {
            self.notice = if entry.worker.destination.is_some() {
                "Connect to this computer with Enter before creating a session.".into()
            } else {
                "This computer is not ready; check tmux and press r to rescan.".into()
            };
            return None;
        }
        let directory = self
            .session(row)
            .map_or("", |session| session.path.as_str());
        let directory = directory.to_owned();
        let worker = entry.worker.clone();
        self.stop_directory_completion();
        self.stop_launcher_lookup();
        self.creation = Some(SessionForm::new(
            worker,
            directory,
            self.state.launcher.clone().unwrap_or_default(),
        ));
        self.terminal_focused = false;
        self.notice.clear();
        self.launcher_lookup_tick()
    }

    fn creation_key(&mut self, key: KeyEvent) -> Option<Command> {
        let action = self.creation.as_mut()?.key(key);
        if !self.creation.as_ref()?.directory_completion_pending() {
            self.stop_directory_completion();
        }
        match action? {
            FormAction::Cancel => {
                self.stop_directory_completion();
                self.stop_launcher_lookup();
                self.creation = None;
                if let Some(cancel) = &self.creation_pending {
                    cancel.cancel();
                    self.notice =
                        "Stopping creation; a session may already have been created.".into();
                } else {
                    self.notice.clear();
                }
                None
            }
            FormAction::Submit(request) => {
                self.stop_directory_completion();
                let form = self.creation.as_mut()?;
                if self.scanning {
                    form.busy = false;
                    form.error = "Wait for the rescan to finish before creating a session.".into();
                    return None;
                }
                if !self.entries.iter().any(|entry| {
                    entry.worker.key == form.worker.key
                        && entry.worker.destination == form.worker.destination
                        && entry.status() == Status::Ready
                }) {
                    form.busy = false;
                    form.error = "Computer is no longer ready. Esc to return and reconnect.".into();
                    return None;
                }
                let worker = form.worker.clone();
                self.stop_launcher_lookup();
                let cancel = self.cancel.child();
                self.creation_pending = Some(cancel.clone());
                Some(Command::Create {
                    worker,
                    request,
                    cancel,
                })
            }
            FormAction::CompleteDirectory(path) => {
                let worker = self.creation.as_ref()?.worker.clone();
                self.stop_directory_completion();
                if !self.entries.iter().any(|entry| {
                    entry.worker.key == worker.key
                        && entry.worker.destination == worker.destination
                        && entry.status() == Status::Ready
                }) {
                    self.creation.as_mut()?.complete_directory(
                        &path,
                        Err(
                            "Computer is no longer ready. Check the connection and try again."
                                .into(),
                        ),
                    );
                    return None;
                }
                self.directory_completion_epoch = self.directory_completion_epoch.wrapping_add(1);
                let cancel = self.cancel.child();
                self.directory_completion_pending = Some(cancel.clone());
                Some(Command::CompleteDirectory {
                    epoch: self.directory_completion_epoch,
                    worker,
                    path,
                    cancel,
                })
            }
        }
    }

    fn start_closing_shell(&mut self) {
        if self.ending_pending.is_some() || self.creation_pending.is_some() {
            self.notice = "Waiting for the previous session request to settle…".into();
            return;
        }
        if self.has_session_shell()
            && let Some(shell) = &self.shell
        {
            self.ending = Some(EndConfirmation::shell(
                shell.worker.clone(),
                shell.session.clone(),
            ));
            self.notice.clear();
        }
    }

    fn start_ending(&mut self) {
        if self.ending_pending.is_some() || self.creation_pending.is_some() {
            self.notice = "Waiting for the previous session request to settle…".into();
            return;
        }
        let Some((worker, session)) = self.selected_session() else {
            self.notice = "Select a session before choosing End session…".into();
            return;
        };
        self.ending = Some(EndConfirmation::new(worker, session));
        self.terminal_focused = false;
        self.notice.clear();
    }

    fn ending_key(&mut self, key: KeyEvent) -> Option<Command> {
        match self.ending.as_mut()?.key(key)? {
            ConfirmationAction::Cancel => {
                self.ending = None;
                if let Some(cancel) = &self.ending_pending {
                    cancel.cancel();
                    self.notice =
                        "Stopping request; the session may already have ended. Waiting to rescan."
                            .into();
                } else {
                    self.notice.clear();
                }
                None
            }
            ConfirmationAction::End => {
                if self.ending.as_ref()?.shell_only {
                    let confirmation = self.ending.take()?;
                    self.close_session_shell(&confirmation.worker, &confirmation.session);
                    self.terminal_focused = self.active.is_some();
                    return None;
                }
                let confirmation = self.ending.as_mut()?;
                if self.scanning {
                    confirmation.error =
                        "Wait for the rescan to finish before ending a session.".into();
                    return None;
                }
                if !self.entries.iter().any(|entry| {
                    entry.worker.key == confirmation.worker.key
                        && entry.worker.destination == confirmation.worker.destination
                        && entry.status() == Status::Ready
                }) {
                    confirmation.error =
                        "Computer changed or is no longer ready. Cancel and rescan.".into();
                    return None;
                }
                confirmation.busy = true;
                confirmation.error.clear();
                let cancel = self.cancel.child();
                self.ending_pending = Some(cancel.clone());
                Some(Command::End {
                    worker: confirmation.worker.clone(),
                    session: confirmation.session.clone(),
                    cancel,
                })
            }
        }
    }

    pub(super) fn terminal_mouse_event(&self, mut event: MouseEvent) -> Option<MouseEvent> {
        let area = if self.shell_focused {
            self.shell_area
        } else {
            self.terminal_area
        };
        if !matches!(
            event.kind,
            MouseEventKind::ScrollUp
                | MouseEventKind::ScrollDown
                | MouseEventKind::ScrollLeft
                | MouseEventKind::ScrollRight
        ) || !self.terminal_focused
            || !self.input_terminal_visible()
            || self.input.is_some()
            || self.creation.is_some()
            || self.ending.is_some()
            || self.add_input.is_some()
            || self.filtering
            || !area.contains((event.column, event.row).into())
        {
            return None;
        }
        event.column -= area.x;
        event.row -= area.y;
        Some(event)
    }

    pub(super) fn mouse(&mut self, event: MouseEvent) -> Option<Command> {
        self.show_scroll_hint = false;
        if self.workspace_ui.panel.is_some() {
            self.workspace_mouse(event);
            return None;
        }
        if let Some(setup) = &mut self.reporting_setup {
            setup.mouse(event);
            return None;
        }
        if event.kind == MouseEventKind::Down(MouseButton::Left)
            && self.input.is_none()
            && self.creation.is_none()
            && self.ending.is_none()
            && self.add_input.is_none()
            && !self.filtering
        {
            let position = (event.column, event.row).into();
            if self.shell_visible && self.shell_close_area.contains(position) {
                self.start_closing_shell();
                return None;
            }
            if self.shell_action_area.contains(position) {
                self.open_shell();
                return None;
            }
            if self.shell_visible && self.shell_area.contains(position) {
                self.shell_focused = true;
                self.terminal_focused = true;
                return None;
            }
            if self.terminal_visible && self.terminal_area.contains(position) {
                self.shell_focused = false;
                self.terminal_focused = true;
                return None;
            }
        }
        if event.kind == MouseEventKind::Down(MouseButton::Left)
            && self.input.is_none()
            && self.creation.is_none()
            && self.ending.is_none()
            && self.add_input.is_none()
            && !self.filtering
            && self.setup_area.contains((event.column, event.row).into())
        {
            return Some(self.start_reporting_setup());
        }
        if event.kind == MouseEventKind::Down(MouseButton::Left)
            && self.input.is_none()
            && self.creation.is_none()
            && self.ending.is_none()
            && self.add_input.is_none()
            && !self.filtering
            && self.view_area.contains((event.column, event.row).into())
        {
            self.switch_view();
            return None;
        }
        if event.kind == MouseEventKind::Down(MouseButton::Left)
            && self.input.is_none()
            && self.creation.is_none()
            && self.ending.is_none()
            && self.add_input.is_none()
            && !self.filtering
        {
            let position = (event.column, event.row).into();
            if self.terminal_visible && self.terminal_area.contains(position) {
                self.terminal_focused = true;
                return None;
            }
            if self.preview_visible
                && self.terminal_area.contains(position)
                && self
                    .current_row()
                    .is_some_and(|row| self.session(row).is_some())
            {
                return self.activate();
            }
            if self.list_area.contains(position) {
                self.terminal_focused = false;
            }
        }
        if let Some(event) = self.terminal_mouse_event(event) {
            let shell = self.shell_focused;
            match self.input_terminal()?.scroll(event) {
                Ok(true) => {}
                Ok(false) => {
                    self.notice.clear();
                    self.notice.push_str(if shell {
                        "This shell does not accept mouse-wheel input."
                    } else {
                        "Scroll: tmux prefix+[ for copy mode, or set -g mouse on on that computer."
                    });
                }
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                    self.notice = format!("Scroll not sent: {}", display(&error.to_string(), 200));
                }
                Err(error) => return self.finish_input_terminal(error.to_string()),
            }
        } else if !self.terminal_focused
            && self.input.is_none()
            && self.creation.is_none()
            && self.ending.is_none()
            && self.add_input.is_none()
            && self.list_area.contains((event.column, event.row).into())
        {
            match event.kind {
                MouseEventKind::ScrollUp => self.move_cursor(-1),
                MouseEventKind::ScrollDown => self.move_cursor(1),
                _ => {}
            }
        } else if matches!(
            event.kind,
            MouseEventKind::ScrollUp
                | MouseEventKind::ScrollDown
                | MouseEventKind::ScrollLeft
                | MouseEventKind::ScrollRight
        ) && self
            .terminal_area
            .contains((event.column, event.row).into())
            && self.inactive_scroll_hint().is_some()
        {
            self.show_scroll_hint = true;
        }
        None
    }

    pub(super) fn inactive_scroll_hint(&self) -> Option<&'static str> {
        if self.terminal_focused
            || self.input.is_some()
            || self.creation.is_some()
            || self.ending.is_some()
            || self.add_input.is_some()
            || self.filtering
        {
            return None;
        }
        if self.terminal_visible {
            Some("Press Tab to interact")
        } else if self.preview_visible {
            Some(
                if self
                    .current_row()
                    .is_some_and(|row| self.session(row).is_some())
                {
                    "Press Enter to attach"
                } else {
                    "Select a session first"
                },
            )
        } else {
            None
        }
    }

    pub(super) fn paste(&mut self, text: &str) -> Option<Command> {
        if self.workspace_ui.panel.is_some() {
            self.workspace_paste(text);
            return None;
        }
        if self.reporting_setup.is_some() {
            return None;
        }
        if self.ending.is_some() {
            return None;
        }
        if let Some(form) = &mut self.creation {
            form.paste(text);
            if !form.directory_completion_pending() {
                self.stop_directory_completion();
            }
            return None;
        }
        if self.terminal_focused {
            if self.input_terminal_visible()
                && let Some(terminal) = self.input_terminal()
                && let Err(error) = terminal.paste(text)
            {
                if error.kind() == io::ErrorKind::WouldBlock {
                    self.notice = format!("Paste not sent: {}", display(&error.to_string(), 200));
                    return None;
                }
                return self.finish_input_terminal(error.to_string());
            }
        } else if let Some(input) = &mut self.input {
            input.stop_lookup();
            input.text.extend(
                text.chars()
                    .filter(|ch| !ch.is_control())
                    .take(64usize.saturating_sub(input.text.chars().count())),
            );
        } else if let Some(input) = &mut self.add_input {
            input.extend(text.chars().filter(|ch| !ch.is_control()));
        } else if self.filtering {
            self.filter
                .extend(text.chars().filter(|ch| !ch.is_control()));
            self.rebuild();
        }
        None
    }

    fn add_input_key(&mut self, key: KeyEvent) -> Option<Command> {
        let text = self.add_input.as_mut()?;
        match key.code {
            KeyCode::Esc => {
                self.add_input = None;
                self.notice.clear();
            }
            KeyCode::Backspace => {
                text.pop();
            }
            KeyCode::Char('u') if key.modifiers.contains(KeyModifiers::CONTROL) => text.clear(),
            KeyCode::Enter => {
                if let Err(error) = validate_destination(text) {
                    self.notice = display(&error, 400);
                    return None;
                }
                // "local" is reserved even when --no-local hides its row.
                if text.as_str() == "local"
                    || self.entries.iter().any(|entry| {
                        entry.worker.name == *text
                            || entry.worker.key == *text
                            || entry.worker.destination.as_deref() == Some(text.as_str())
                    })
                {
                    self.notice =
                        "That computer name or SSH destination already exists; choose another."
                            .into();
                    return None;
                }
                // Like --host DEST, the destination itself is the computer's name.
                if let Err(error) = (self.services.add_mapping)(text, text) {
                    self.notice = format!("Could not save cli.json: {}", display(&error, 400));
                    return None;
                }
                self.notice = format!("Saved {} in cli.json; rescanning.", display(text, 200));
                self.select_added = self.add_input.take();
                return Some(self.rescan(false));
            }
            KeyCode::Char(ch)
                if !key
                    .modifiers
                    .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT)
                    && !ch.is_control() =>
            {
                text.push(ch);
            }
            _ => {}
        }
        None
    }

    fn input_key(&mut self, key: KeyEvent) -> Option<Command> {
        let input = self.input.as_mut()?;
        match key.code {
            KeyCode::Esc => {
                self.input = None;
                self.notice.clear();
            }
            KeyCode::Backspace => {
                input.stop_lookup();
                input.text.pop();
            }
            KeyCode::Char('u') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                input.stop_lookup();
                input.text.clear();
            }
            KeyCode::Enter => {
                if input.lookup.is_some() {
                    self.notice =
                        "Reading SSH settings; wait or type a username to override.".into();
                    return None;
                }
                if input.connect && input.text.trim().is_empty() {
                    self.notice = "Enter the username on the remote computer.".into();
                    return None;
                }
                let using_ssh_user =
                    input.connect && input.ssh_user.as_deref() == Some(input.text.as_str());
                let destination = if using_ssh_user {
                    input.destination.clone()
                } else {
                    match with_user(&input.destination, input.text.trim()) {
                        Ok(destination) => destination,
                        Err(error) => {
                            self.notice = display(&error, 400);
                            return None;
                        }
                    }
                };
                let entry_index = if input.connect {
                    let Some(index) = self.entries.iter().position(|entry| {
                        entry.worker.key == input.key
                            && entry.worker.destination.as_deref() == Some(&input.destination)
                    }) else {
                        self.notice =
                            "Computer configuration changed; cancel and try again.".into();
                        return None;
                    };
                    Some(index)
                } else {
                    None
                };
                if (destination != input.destination || !input.connect)
                    && let Err(error) =
                        (self.services.save_mapping)(&input.key, &input.name, &destination)
                {
                    self.notice = format!("Could not save cli.json: {}", display(&error, 400));
                    return None;
                }
                let input = self.input.take()?;
                if let Some(index) = entry_index {
                    let entry = &mut self.entries[index];
                    entry.worker.destination = Some(destination);
                    if let Some(inventory) = &mut entry.inventory {
                        inventory.worker = entry.worker.clone();
                        inventory.sessions.clear();
                    }
                    let worker = entry.worker.clone();
                    self.previews.retain(|(key, _), _| *key != worker.key);
                    self.notice = format!(
                        "Signing in as {}. Verify any host fingerprint through a trusted channel.",
                        display(&input.text, 64),
                    );
                    return Some(Command::Launch(Choice {
                        worker,
                        session: None,
                    }));
                }
                self.notice = format!(
                    "Saved {} → {} in cli.json; rescanning.",
                    display(&input.name, 80),
                    display(&destination, 200)
                );
                return Some(self.rescan(false));
            }
            KeyCode::Char(ch)
                if !key
                    .modifiers
                    .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT)
                    && input.text.chars().count() < 64 =>
            {
                input.stop_lookup();
                input.text.push(ch);
            }
            _ => {}
        }
        None
    }

    pub(super) fn start_user_input(&mut self, connect: bool) -> Option<Command> {
        let row = self.current_row()?;
        if !matches!(
            row.kind,
            RowKind::Computer | RowKind::Session | RowKind::Pinned | RowKind::AttentionSession
        ) {
            return None;
        }
        let worker = &self.entries[row.entry].worker;
        let Some(destination) = &worker.destination else {
            self.notice = "The local computer uses your own account; nothing to map.".into();
            return None;
        };
        let current = destination
            .rsplit_once('@')
            .map(|(user, _)| user.to_owned())
            .unwrap_or_default();
        let lookup = (connect && current.is_empty()).then(|| self.cancel.child());
        let command = lookup.as_ref().map(|cancel| Command::ResolveUser {
            worker: worker.clone(),
            cancel: cancel.clone(),
        });
        self.input = Some(UserInput {
            key: worker.key.clone(),
            name: worker.name.clone(),
            destination: destination.clone(),
            text: current,
            connect,
            ssh_user: None,
            lookup,
        });
        self.notice.clear();
        command
    }
}
