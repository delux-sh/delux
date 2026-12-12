use std::collections::HashSet;

use ratatui::Frame;
use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use ratatui::layout::Rect;
use ratatui::text::Line;
use ratatui::widgets::{Block, List, ListItem, ListState, Paragraph, Wrap};

use super::{Command, Picker, Row, RowKind, Selection, StateChange, Status};
use crate::crt::{Screen, Signal};
use crate::display::display;
use crate::state::WorkspaceHost;
use crate::theme;
use crate::workers::Worker;

#[derive(Default)]
pub(super) struct ComputerUi {
    pub(super) other_expanded: bool,
    pub(super) organized_expanded: HashSet<String>,
    pub(super) manager: Option<usize>,
}

impl Picker {
    pub(super) fn toggle_other_computers(&mut self) -> Option<Command> {
        self.computer_ui.other_expanded = !self.computer_ui.other_expanded;
        self.selection = Selection::OtherComputers;
        self.rebuild();
        if !self.computer_ui.other_expanded {
            return None;
        }
        let workers = self
            .entries
            .iter()
            .filter(|entry| !self.computer_used(&entry.worker) && entry.status() != Status::Ready)
            .map(|entry| entry.worker.clone())
            .collect();
        self.retry_computers(workers)
    }

    pub(super) fn restore_other_selection(&mut self) {
        if !self.filter.is_empty() || self.computer_ui.other_expanded {
            return;
        }
        let selected_computer = match &self.selection {
            Selection::Computer(worker)
            | Selection::Session { worker, .. }
            | Selection::SessionHistory(worker)
            | Selection::OrganizedSessions(worker)
            | Selection::CreateSession(worker) => Some(worker),
            _ => None,
        };
        if selected_computer.is_some_and(|worker| {
            self.entries
                .iter()
                .any(|entry| entry.worker.key == *worker && !self.computer_used(&entry.worker))
        }) {
            self.selection = Selection::OtherComputers;
        }
    }

    pub(super) fn open_hidden_computers(&mut self) {
        self.computer_ui.manager = Some(0);
        self.notice.clear();
    }

    fn hide_refusal(&self, worker: &Worker) -> Option<&'static str> {
        if worker.destination.is_none() {
            return Some("The local computer cannot be hidden.");
        }
        if self.workspace_ui.blocks_hiding(worker) {
            return Some("Wait for the recovery operation to finish before hiding this computer.");
        }
        let matches =
            |other: &Worker| worker.key == other.key && worker.destination == other.destination;
        if self
            .active
            .as_ref()
            .is_some_and(|active| matches(&active.worker))
            || self
                .shell
                .as_ref()
                .is_some_and(|shell| matches(&shell.worker))
            || self
                .parked_shells
                .iter()
                .any(|shell| matches(&shell.worker))
        {
            return Some(
                "Detach the active session or sign-in and close its companion shells before hiding this computer. Hiding never terminates sessions.",
            );
        }
        None
    }

    pub(super) fn hide_computer(&mut self) {
        let Some(row) = self.current_row() else {
            self.notice = "Select a computer or session to hide its computer.".into();
            return;
        };
        let worker = match row.kind {
            RowKind::Cached(index, _) => self.continuity.catalog.work[index].host.worker(),
            _ => match self.row_entry(row) {
                Some(entry) => entry.worker.clone(),
                None => {
                    self.notice = "Select a computer or session to hide its computer.".into();
                    return;
                }
            },
        };
        if let Some(reason) = self.hide_refusal(&worker) {
            self.notice = reason.into();
            return;
        }
        self.forget_computer_requests(&worker);
        self.selection = Selection::None;
        self.persist_state(StateChange::HideComputer(&WorkspaceHost::from_worker(
            &worker,
        )));
        self.marked.retain(|key| key.worker != worker.key);
        self.rebuild();
        self.notice = format!(
            "Hidden {}. Checks stopped; sessions are not terminated. Pins, groups and saved work are kept. H: Manage hidden computers.",
            display(&worker.name, 80)
        );
    }

    pub(super) fn hidden_computers_key(&mut self, key: KeyEvent) -> Option<Command> {
        if key.code == KeyCode::Char('c') && key.modifiers.contains(KeyModifiers::CONTROL) {
            self.computer_ui.manager = None;
            return None;
        }
        if key
            .modifiers
            .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT)
        {
            return None;
        }
        let cursor = self.computer_ui.manager.as_mut()?;
        match key.code {
            KeyCode::Esc => self.computer_ui.manager = None,
            KeyCode::Up | KeyCode::Char('k') => *cursor = cursor.saturating_sub(1),
            KeyCode::Down | KeyCode::Char('j') => {
                *cursor = cursor
                    .saturating_add(1)
                    .min(self.state.computers.hidden.len().saturating_sub(1));
            }
            KeyCode::Home | KeyCode::Char('g') => *cursor = 0,
            KeyCode::End | KeyCode::Char('G') => {
                *cursor = self.state.computers.hidden.len().saturating_sub(1);
            }
            KeyCode::Enter if key.kind == KeyEventKind::Press => {
                let host = self.state.computers.hidden.get(*cursor)?.clone();
                self.persist_state(StateChange::RestoreComputer(&host));
                if let Some(cursor) = &mut self.computer_ui.manager {
                    *cursor = (*cursor).min(self.state.computers.hidden.len().saturating_sub(1));
                }
                self.notice = format!(
                    "Restored {}. Rediscovering within your configured scope; ignored computers stay excluded.",
                    display(&host.name, 80)
                );
                self.computer_ui.other_expanded = true;
                self.selection = Selection::Computer(host.key.clone());
                self.rebuild();
                return Some(self.refresh_restored_computer(&host.worker()));
            }
            _ => {}
        }
        None
    }

    pub(super) fn computer_controls_screen(&self, row: Row) -> Option<Screen> {
        if let RowKind::OrganizedSessions(count) = row.kind {
            return Some(Screen {
                label: format!("Grouped / pinned ({count})"),
                detail: display(&self.entries[row.entry].worker.name, 160),
                lines: vec![
                    Line::raw("Live sessions already listed in Groups or Pinned sessions."),
                    Line::raw("Enter or click: expand/collapse this computer's copies."),
                    Line::raw("Search reveals matching sessions without changing this disclosure."),
                ],
                signal: Signal::Standby,
            });
        }
        let (label, lines) = match row.kind {
            RowKind::OtherHeader => (
                "Other computers",
                vec![
                    Line::raw("Discovered computers you have not used or explicitly added."),
                    Line::raw(
                        "They are not checked until you expand this section or open a computer.",
                    ),
                    Line::raw(
                        "Enter: expand/collapse. Expanding checks computers that are not ready.",
                    ),
                    Line::raw("Filtering reveals matches without checking them."),
                    Line::raw("Attach to a session to keep its computer in Computers."),
                    Line::raw(
                        "h: hide a selected computer and stop its checks. H: Manage hidden computers.",
                    ),
                ],
            ),
            RowKind::ManageHidden => (
                "Manage hidden computers",
                vec![
                    Line::raw("Enter or H: review hidden computers and restore one."),
                    Line::raw(
                        "Hidden computers are not checked. Hiding never terminates sessions.",
                    ),
                    Line::raw("Pins, groups and saved work are preserved."),
                    Line::raw("Restoring rediscovers the computer within your configured scope."),
                ],
            ),
            _ => return None,
        };
        Some(Screen {
            label: label.into(),
            detail: String::new(),
            lines,
            signal: Signal::Standby,
        })
    }

    pub(super) fn render_hidden_computers(&self, frame: &mut Frame<'_>, area: Rect) {
        let block = Block::bordered()
            .title("Manage hidden computers")
            .border_style(self.tint.border());
        let inner = if area.width >= 3 && area.height >= 3 {
            let inner = block.inner(area);
            frame.render_widget(block, area);
            inner
        } else {
            area
        };
        let mut lines = vec![
            Line::raw(
                "Hidden computers are not checked. Sessions, pins, groups and saved work are kept.",
            ),
            Line::styled(
                "↑↓ select · Enter restore · Esc back · F1 help",
                self.tint.accent(),
            ),
        ];
        if !self.notice.is_empty() {
            lines.push(Line::raw(display(&self.notice, 400)));
        }
        if !self.state_error.is_empty() {
            lines.push(Line::styled(
                display(&self.state_error, 400),
                theme::warning(),
            ));
        }
        let footer = Paragraph::new(lines).wrap(Wrap { trim: false });
        let footer_height = footer
            .line_count(inner.width)
            .min(usize::from(inner.height.saturating_sub(1))) as u16;
        let body = Rect::new(
            inner.x,
            inner.y,
            inner.width,
            inner.height.saturating_sub(footer_height),
        );
        let items: Vec<_> = if self.state.computers.hidden.is_empty() {
            vec![ListItem::new("No hidden computers. Press Esc to return.")]
        } else {
            self.state
                .computers
                .hidden
                .iter()
                .map(|host| {
                    ListItem::new(format!(
                        "{} · {} · {}",
                        display(&host.name, 160),
                        display(host.destination.as_deref().unwrap_or("local"), 200),
                        display(&host.key, 160)
                    ))
                })
                .collect()
        };
        let mut state = ListState::default().with_selected(
            self.computer_ui
                .manager
                .filter(|_| !self.state.computers.hidden.is_empty()),
        );
        frame.render_stateful_widget(
            List::new(items).highlight_style(self.tint.selected()),
            body,
            &mut state,
        );
        frame.render_widget(
            footer,
            Rect::new(inner.x, body.bottom(), inner.width, footer_height),
        );
    }
}
