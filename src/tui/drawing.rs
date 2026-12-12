//! Picker widgets, preview content, and display text.

use std::collections::HashMap;

use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, BorderType, List, ListItem, Padding, Paragraph, Wrap};
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

use super::{Entry, Picker, Row, RowKind, SPINNER, View, diagnostic_lines, host_part, layout};
use crate::app::Status;
use crate::crt::{self, Effects, Screen, Signal};
use crate::display::display;
use crate::theme;
use crate::tmux::{AgentState, AgentStatus, Session};

impl Picker {
    fn counts(&self) -> (usize, usize, usize) {
        let sessions = self
            .entries
            .iter()
            .map(|entry| entry.sessions().len())
            .sum();
        let setup = self
            .entries
            .iter()
            .filter(|entry| entry.needs_setup())
            .count();
        (sessions, self.entries.len(), setup)
    }

    pub(super) fn render(&mut self, frame: &mut Frame<'_>) {
        self.sync_shell();
        self.render_content(frame);
        if let Some(help) = &mut self.help {
            let area = frame.area();
            frame
                .buffer_mut()
                .set_style(area, Style::default().add_modifier(Modifier::DIM));
            help.render(frame, area, self.tint);
        }
    }

    fn render_content(&mut self, frame: &mut Frame<'_>) {
        let area = frame.area();
        let tint = self.tint;
        self.terminal_visible = false;
        self.list_area = Rect::default();
        self.view_area = Rect::default();
        self.setup_area = Rect::default();
        self.shell_visible = false;
        self.shell_area = Rect::default();
        self.shell_action_area = Rect::default();
        self.shell_close_area = Rect::default();
        if self.computer_ui.manager.is_some() {
            self.preview_visible = false;
            self.list_height = 0;
            self.render_hidden_computers(frame, area);
            return;
        }
        if self.continuity.panel.is_some() {
            self.preview_visible = false;
            self.list_height = 0;
            self.render_continuity(frame, area);
            return;
        }
        if self.group_dialog.is_some() {
            self.preview_visible = false;
            self.list_height = 0;
            self.render_group_dialog(frame, area);
            return;
        }
        if self.workspace_ui.panel.is_some() {
            if matches!(
                &self.workspace_ui.panel,
                Some(super::workspaces::Panel::Confirm {
                    action: crate::workspaces::Action::Restart(_)
                        | crate::workspaces::Action::ChooseOmp { .. },
                    ..
                })
            ) {
                let panel = self.workspace_ui.panel.take();
                self.render_content(frame);
                self.workspace_ui.panel = panel;
                frame
                    .buffer_mut()
                    .set_style(area, Style::default().add_modifier(Modifier::DIM));
            }
            self.preview_visible = false;
            self.list_height = 0;
            self.render_workspaces(frame, area);
            return;
        }
        if let Some(setup) = &mut self.reporting_setup {
            self.preview_visible = false;
            self.list_height = 0;
            setup.render(frame, area, tint);
            return;
        }
        if let Some(confirmation) = &mut self.ending {
            self.preview_visible = false;
            self.list_height = 0;
            confirmation.render(frame, area, tint);
            return;
        }
        if let Some(form) = &mut self.creation
            && form.confirming_directory()
        {
            self.preview_visible = false;
            self.list_height = 0;
            form.render_directory_confirmation(frame, area, tint);
            return;
        }
        let signing_in = self.input.as_ref().is_some_and(|input| input.connect);
        let creating = self.creation.is_some();
        if creating && area.height < 5 {
            self.preview_visible = false;
            self.list_height = 0;
            if let Some(form) = &self.creation {
                form.render(frame, area, tint);
            }
            return;
        }
        if signing_in && area.height < 5 {
            self.preview_visible = false;
            self.list_height = 0;
            self.render_sign_in(frame, area);
            return;
        }
        if self.active.is_some()
            && self.terminal_focused
            && !self.terminal_expanded
            && area.height < 5
        {
            self.preview_visible = false;
            self.list_height = 0;
            self.render_panels(frame, area, self.active.is_some());
            return;
        }
        let mut status_lines: Vec<Line<'static>> = Vec::new();
        if let Some(input) = &self.input
            && !input.connect
        {
            status_lines.push(Line::styled(
                format!(
                    "SSH user for {}: {}▏  (saved as user@{} in cli.json)",
                    display(&input.name, 80),
                    display(&input.text, 64),
                    display(host_part(&input.destination), 120)
                ),
                tint.accent(),
            ));
        }
        if let Some(text) = &self.add_input {
            status_lines.push(Line::styled(
                format!(
                    "Add SSH destination/alias: {}▏  (e.g. alice@build-box or ~/.ssh/config alias)",
                    display(text, 1024),
                ),
                tint.accent(),
            ));
        }
        status_lines.extend(self.rename_lines(tint));
        if !self.terminal_expanded && (self.filtering || !self.filter.is_empty()) {
            status_lines.push(Line::from(vec![
                Span::styled("/", tint.accent()),
                Span::raw(display(&self.filter, 200)),
                Span::styled(if self.filtering { "▏" } else { "" }, tint.accent()),
            ]));
        }
        for warning in [&self.warning, &self.state_error, &self.continuity.error] {
            if !warning.is_empty() {
                status_lines.push(Line::styled(
                    format!("! {}", display(warning, 600)),
                    theme::warning(),
                ));
            }
        }
        if !self.notice.is_empty() {
            status_lines.push(Line::styled(self.notice.clone(), theme::warning()));
        }
        let setup_line = (self.view == View::Attention).then_some(status_lines.len());
        if self.view == View::Attention && !self.terminal_expanded {
            let coverage = self.coverage();
            status_lines.push(Line::styled(
                "s Set up reporting · inspect computers and reporter files",
                tint.accent(),
            ));
            status_lines.push(Line::styled(
                format!(
                    "{} checked · {} checking · {} unavailable{}",
                    coverage.checked,
                    coverage.checking,
                    coverage.unavailable,
                    if coverage.discovery_incomplete {
                        " · discovery incomplete"
                    } else {
                        ""
                    },
                ),
                theme::muted(),
            ));
            if coverage.unreported > 0 {
                status_lines.push(Line::styled(
                    format!(
                        "{} sessions without reported status · r rescan",
                        coverage.unreported
                    ),
                    theme::muted(),
                ));
            }
        }
        if self.terminal_expanded {
            self.preview_visible = false;
            self.list_height = 0;
            let [body, status, footer] = layout::expanded_terminal(area, status_lines.len());
            self.render_panels(frame, body, true);
            frame.render_widget(Paragraph::new(status_lines), status);
            frame.render_widget(Paragraph::new(self.footer_line(footer.width)), footer);
            return;
        }
        let [header, body, status, footer] = layout::chrome(area, status_lines.len());
        let (sessions, computers, setup) = self.counts();
        frame.render_widget(
            Paragraph::new(self.header_line(sessions, computers, setup)),
            header,
        );
        frame.render_widget(Paragraph::new(status_lines), status);
        if let Some(line) = setup_line.filter(|line| *line < usize::from(status.height)) {
            self.setup_area = Rect::new(status.x, status.y + line as u16, status.width, 1);
        }

        let layout::Panes {
            list: list_area,
            preview: preview_area,
        } = layout::panes(
            body,
            self.rows.len(),
            self.active.is_some(),
            signing_in || creating || (self.active.is_some() && self.terminal_focused),
        );
        let show_terminal = !signing_in && !creating && self.shows_terminal();
        self.preview_visible = !signing_in && !creating && !show_terminal && preview_area.is_some();
        self.list_height = list_area.height;

        let sidebar_inactive = self.terminal_focused || signing_in || creating;
        let items = self.render_rows(list_area.width, sidebar_inactive);
        let mut block = Block::bordered()
            .border_type(BorderType::Rounded)
            .border_style(if sidebar_inactive {
                theme::inactive_sidebar()
            } else {
                tint.border()
            })
            .title(Line::from(vec![
                Span::styled(
                    if self.view == View::Browse {
                        " Browse "
                    } else {
                        " Attention "
                    },
                    if sidebar_inactive {
                        theme::muted()
                    } else {
                        tint.selected()
                    },
                ),
                Span::styled(
                    if self.view == View::Browse {
                        " v View all attention "
                    } else {
                        " v Browse "
                    },
                    theme::muted(),
                ),
            ]));
        if sidebar_inactive {
            block = block.style(theme::inactive_sidebar());
        } else if let Some(background) = tint.background() {
            block = block.style(Style::default().bg(background));
        }
        let items = if !items.is_empty() {
            items
        } else {
            vec![ListItem::new(Line::styled(
                self.empty_message(),
                if sidebar_inactive {
                    theme::inactive_sidebar()
                } else {
                    tint.secondary()
                },
            ))]
        };
        self.list_area = block.inner(list_area);
        self.view_area = Rect::new(
            list_area.x + 1,
            list_area.y,
            list_area.width.saturating_sub(2).min(42),
            u16::from(list_area.height > 0),
        );
        self.list_state.select(self.cursor);
        let list = List::new(items)
            .block(block)
            .highlight_style(if sidebar_inactive {
                theme::inactive_selection()
            } else {
                tint.selected()
            });
        frame.render_stateful_widget(list, list_area, &mut self.list_state);
        // List highlighting otherwise overwrites semantic marker colours.
        let marker_x = self.list_area.x;
        if marker_x < self.list_area.right() {
            let now = (self.services.now)();
            for (y, row) in self
                .rows
                .iter()
                .skip(self.list_state.offset())
                .take(usize::from(self.list_area.height))
                .enumerate()
            {
                let marker = match row.shortcut {
                    Some(shortcut) => shortcut_marker(shortcut),
                    None => match self.session(*row) {
                        Some(session) if visible_agent(session, now).is_some() => {
                            agent_marker(session, now, tint, sidebar_inactive)
                        }
                        _ => continue,
                    },
                };
                frame.buffer_mut()[(marker_x, self.list_area.y + y as u16)]
                    .set_style(marker.style.remove_modifier(Modifier::REVERSED));
            }
        }
        if let Some(area) = preview_area {
            if let Some(form) = &self.creation {
                self.terminal_area = Block::bordered().inner(area);
                form.render(frame, area, tint);
            } else if signing_in {
                self.render_sign_in(frame, area);
            } else {
                self.render_panels(frame, area, show_terminal);
            }
        }
        if self.show_scroll_hint
            && let Some(hint) = self.inactive_scroll_hint()
        {
            let area = self.terminal_area;
            if area.width >= 4 && area.height >= 3 {
                let width = (hint.width() as u16 + 6).min(area.width);
                let height = 5.min(area.height);
                let overlay = Rect::new(
                    area.x + (area.width - width) / 2,
                    area.y + (area.height - height) / 2,
                    width,
                    height,
                );
                let block = Block::bordered()
                    .border_type(BorderType::Rounded)
                    .border_style(tint.accent())
                    .title(" Scroll ")
                    .padding(Padding::new(1, 1, u16::from(height >= 5), 0));
                frame.render_widget(ratatui::widgets::Clear, overlay);
                frame.render_widget(
                    Paragraph::new(hint)
                        .style(tint.heading())
                        .centered()
                        .wrap(Wrap { trim: true })
                        .block(block),
                    overlay,
                );
            }
        }
        frame.render_widget(Paragraph::new(self.footer_line(footer.width)), footer);
    }

    fn render_sign_in(&mut self, frame: &mut Frame<'_>, area: Rect) {
        let Some(input) = &self.input else {
            return;
        };
        let block = Block::bordered()
            .border_type(BorderType::Rounded)
            .border_style(self.tint.accent())
            .title(Line::styled(
                format!(" Sign in · {} ", display(&input.name, 80)),
                self.tint.heading(),
            ));
        let content = if area.width < 3 || area.height < 3 {
            area
        } else {
            let content = block.inner(area);
            frame.render_widget(block, area);
            content
        };
        self.terminal_area = content;
        let lines = vec![
            Line::styled(
                format!("Remote username: {}▏", display(&input.text, 64)),
                self.tint.accent(),
            ),
            Line::raw(""),
            Line::raw(if input.lookup.is_some() {
                "Reading SSH settings…"
            } else {
                "Confirm the account name on this computer."
            }),
            Line::styled(
                if input.ssh_user.as_deref() == Some(input.text.as_str()) {
                    "SSH settings/default; a key does not prove the username."
                } else {
                    "Type a username or Ctrl-U to change it."
                },
                theme::muted(),
            ),
            Line::raw(""),
            Line::raw("Enter  Confirm and sign in"),
            Line::raw("Ctrl-U Clear / change username"),
            Line::raw("Esc    Back"),
        ];
        frame.render_widget(Paragraph::new(lines).wrap(Wrap { trim: false }), content);
    }

    fn render_panels(&mut self, frame: &mut Frame<'_>, area: Rect, show_terminal: bool) {
        let (main, shell) =
            if self.terminal_expanded && self.shell_focused && self.has_session_shell() {
                (Rect::default(), area)
            } else if self.terminal_expanded || !show_terminal || !self.has_session_shell() {
                (area, Rect::default())
            } else if area.width >= 80 {
                let left = area.width / 2;
                (
                    Rect::new(area.x, area.y, left, area.height),
                    Rect::new(area.x + left, area.y, area.width - left, area.height),
                )
            } else if area.height >= 8 {
                let top = area.height / 2;
                (
                    Rect::new(area.x, area.y, area.width, top),
                    Rect::new(area.x, area.y + top, area.width, area.height - top),
                )
            } else if self.terminal_focused && self.shell_focused {
                (Rect::default(), area)
            } else {
                (area, Rect::default())
            };
        if !main.is_empty() {
            if show_terminal {
                self.render_terminal(frame, main);
            } else {
                if self.help.is_none() {
                    self.terminal_area = Block::bordered().inner(main);
                }
                self.render_preview(frame, main);
            }
        } else {
            if self.help.is_none() {
                self.terminal_area = Rect::default();
            }
            self.preview_visible = false;
        }
        let Some(terminal) = &mut self.shell else {
            return;
        };
        if shell.is_empty() {
            return;
        }
        let focused = self.terminal_focused && self.shell_focused && self.help.is_none();
        let style = if focused {
            self.tint.accent()
        } else {
            theme::muted()
        };
        let mut block = Block::bordered()
            .border_type(BorderType::Rounded)
            .border_style(style)
            .title(Line::styled(
                format!(
                    " Shell · {} / {} · {} ",
                    display(&terminal.worker.name, 80),
                    display(&terminal.session.name, 80),
                    if focused { "Active" } else { "F4 to interact" },
                ),
                style,
            ));
        if !self.terminal_expanded && shell.width >= 9 && shell.height >= 3 {
            let label = if shell.width >= 15 {
                " Close shell "
            } else {
                " Close "
            };
            self.shell_close_area =
                Rect::new(shell.x + 1, shell.bottom() - 1, label.width() as u16, 1);
            block = block.title_bottom(Line::styled(label, self.tint.accent()));
        }
        let content = if self.terminal_expanded || shell.width < 3 || shell.height < 3 {
            shell
        } else {
            let content = block.inner(shell);
            frame.render_widget(block, shell);
            content
        };
        if self.help.is_none() {
            self.shell_area = content;
        }
        self.shell_visible = !content.is_empty();
        if !self.shell_visible {
            return;
        }
        if self.help.is_none()
            && let Err(error) = terminal.terminal.resize(content.height, content.width)
        {
            self.shell_error = Some(error.to_string());
            self.shell_visible = false;
            return;
        }
        terminal.terminal.render(frame, content, focused);
    }

    fn render_terminal(&mut self, frame: &mut Frame<'_>, area: Rect) {
        let has_shell = self.has_session_shell();
        let focused = self.terminal_focused && !self.shell_focused && self.help.is_none();
        let Some(active) = &mut self.active else {
            return;
        };
        let title = match &active.session {
            Some(session) => format!(
                " {} · {} / {} ",
                if focused {
                    "Active · Shift-Tab for list"
                } else if has_shell {
                    "Connected · F4 or click"
                } else {
                    "Connected · Tab to interact"
                },
                display(&active.worker.name, 80),
                display(&session.name, 80),
            ),
            None => format!(
                " {} · {} · sign in ",
                display(&active.worker.name, 80),
                display(
                    active
                        .worker
                        .destination
                        .as_deref()
                        .and_then(|destination| destination.rsplit_once('@'))
                        .map_or("SSH config", |(user, _)| user),
                    64,
                ),
            ),
        };
        let mut block = Block::bordered()
            .border_type(BorderType::Rounded)
            .border_style(if focused {
                self.tint.accent()
            } else {
                theme::muted()
            })
            .title(Line::styled(
                title,
                if focused {
                    self.tint.heading()
                } else {
                    theme::muted()
                },
            ));
        if !self.terminal_expanded
            && active.session.is_some()
            && area.width >= 8
            && area.height >= 3
        {
            let label = if has_shell && area.width >= 14 {
                " Shell · F4 "
            } else if area.width >= 25 {
                " Open shell · F4 "
            } else {
                " F4 "
            };
            self.shell_action_area =
                Rect::new(area.x + 1, area.bottom() - 1, label.width() as u16, 1);
            block = block.title_bottom(Line::styled(label, self.tint.accent()));
        }
        let content = if self.terminal_expanded || area.width < 3 || area.height < 3 {
            area
        } else {
            let content = block.inner(area);
            frame.render_widget(block, area);
            content
        };
        if self.help.is_none() {
            self.terminal_area = content;
        }
        self.terminal_visible = content.width > 0 && content.height > 0;
        if !self.terminal_visible {
            return;
        }
        if self.help.is_none()
            && let Err(error) = active.terminal.resize(content.height, content.width)
        {
            self.terminal_error = Some(error.to_string());
            self.terminal_visible = false;
            return;
        }
        active.terminal.render(frame, content, focused);
    }

    fn header_line(&self, sessions: usize, computers: usize, setup: usize) -> Line<'static> {
        let mut spans = vec![
            Span::styled(" delux", self.tint.accent()),
            Span::styled(
                format!(
                    "  {} · {}",
                    plural(sessions as i64, "session"),
                    plural(computers as i64, "computer")
                ),
                theme::muted(),
            ),
        ];
        if setup > 0 {
            spans.push(Span::styled(
                format!(" · {setup} need{} setup", if setup == 1 { "s" } else { "" }),
                theme::warning(),
            ));
        }
        if self.state.groups.enabled && !self.marked.is_empty() {
            spans.push(Span::styled(
                format!(" · {} selected", self.marked.len()),
                self.tint.accent(),
            ));
        }
        if self.scanning {
            let progress = if self.pending.is_empty() {
                format!(" · {} discovering", SPINNER[self.frame])
            } else {
                format!(
                    " · {} checking {} computer{}",
                    SPINNER[self.frame],
                    self.pending.len(),
                    if self.pending.len() == 1 { "" } else { "s" }
                )
            };
            spans.push(Span::styled(progress, theme::muted()));
        }
        let waiting = self.attention_count(AgentState::Waiting);
        if waiting > 0 {
            spans.push(Span::styled(
                format!(" · {waiting} waiting"),
                theme::warning(),
            ));
        }
        Line::from(spans)
    }

    pub(super) fn footer_line(&self, width: u16) -> Line<'static> {
        let hints: &[(&str, &str)] = if self.creation.is_some() {
            &[
                ("tab", "complete dir / next"),
                ("↑↓", "fields / options"),
                ("enter", "next / activate"),
                ("space", "select / toggle"),
                ("esc", "back"),
                ("ctrl-u", "clear"),
                ("ctrl-c/shift-tab", "back"),
            ]
        } else if self.terminal_focused && self.shell_focused {
            &[
                ("shift-←/f4", "agent"),
                ("shift-tab", "list"),
                ("exit", "close shell"),
            ]
        } else if self.terminal_focused
            && self
                .active
                .as_ref()
                .is_some_and(|active| active.session.is_none())
        {
            &[
                ("shift-tab", "list · sign-in focused"),
                ("ctrl-c", "cancel sign-in"),
            ]
        } else if self.terminal_focused && width < 80 {
            &[("shift-tab", "list"), ("tmux prefix d", "detach")]
        } else if self.terminal_focused {
            &[
                ("shift-tab", "list · terminal focused"),
                (
                    if self.has_session_shell() {
                        "shift-→/f4"
                    } else {
                        "f4"
                    },
                    "shell",
                ),
                ("tmux prefix d", "detach"),
            ]
        } else if self.renaming.is_some() {
            &[("enter", "rename"), ("ctrl-u", "clear"), ("esc", "cancel")]
        } else if self.input.is_some() || self.add_input.is_some() {
            if self.input.as_ref().is_some_and(|input| input.connect) {
                &[
                    ("enter", "sign in"),
                    ("ctrl-u", "change username"),
                    ("esc", "back"),
                ]
            } else {
                &[("enter", "save"), ("esc", "cancel")]
            }
        } else if self.filtering {
            &[
                ("type", "to filter"),
                ("↑↓", "move"),
                ("enter", "done"),
                ("esc", "clear"),
            ]
        } else if self
            .current_row()
            .is_some_and(|row| row.kind == RowKind::OtherHeader)
        {
            &[
                ("enter", "collapse/expand"),
                ("/", "filter"),
                ("H", "hidden computers"),
                ("r", "refresh"),
            ]
        } else if self
            .current_row()
            .is_some_and(|row| row.kind == RowKind::ManageHidden)
        {
            &[("enter/H", "manage hidden"), ("↑↓", "move"), ("q", "quit")]
        } else if self.current_row().is_none() {
            &[
                ("↑↓", "select"),
                ("/", "filter"),
                ("r", "rescan"),
                ("q", "quit"),
            ]
        } else if self
            .current_row()
            .is_some_and(|row| matches!(row.kind, RowKind::Reconnect { .. }))
        {
            &[
                ("enter/tab", "reconnect"),
                ("i", "computer details"),
                ("/", "filter"),
                ("r", "rescan"),
                ("q", "quit"),
            ]
        } else if let Some(Row {
            kind: RowKind::Cached(index, _),
            ..
        }) = self.current_row()
        {
            &[
                self.cached_work_action(&self.continuity.catalog.work[index])
                    .map_or(("", "request pending"), |action| ("enter", action.label())),
                ("/", "filter"),
                ("f", "pin"),
                ("r", "rescan"),
                ("q", "quit"),
            ]
        } else if self.current_row().is_some_and(|row| {
            matches!(
                row.kind,
                RowKind::CreateSession | RowKind::CreateGroupSession(_)
            )
        }) {
            &[
                ("enter/tab/n", "create session"),
                ("/", "filter"),
                ("r", "rescan"),
                ("q", "quit"),
            ]
        } else if self
            .current_row()
            .is_some_and(|row| row.kind == RowKind::CreateGroup)
        {
            &[
                ("enter", "create group"),
                ("a", "add computer"),
                ("r", "rescan"),
                ("q", "quit"),
            ]
        } else if self.current_row().is_some_and(|row| {
            matches!(
                row.kind,
                RowKind::GroupHeader(_)
                    | RowKind::SessionHistory(_)
                    | RowKind::OrganizedSessions(_)
            )
        }) {
            &[
                ("enter", "collapse/expand"),
                ("/", "filter"),
                ("r", "rescan"),
                ("q", "quit"),
            ]
        } else if self.current_row().is_some_and(|row| {
            row.kind == RowKind::Computer
                && self
                    .row_entry(row)
                    .is_some_and(|entry| !self.can_probe(&entry.worker))
        }) {
            &[
                ("r", "rediscover"),
                ("a", "add computer"),
                ("u", "ssh user"),
                ("q", "quit"),
            ]
        } else if self
            .current_row()
            .is_some_and(|row| row.kind == RowKind::Computer)
        {
            &[
                (
                    "enter",
                    self.current_row()
                        .and_then(|row| self.row_entry(row))
                        .map_or("retry", |entry| match entry.status() {
                            Status::Ready => "new session",
                            Status::AuthRequired | Status::HostTrust => "sign in",
                            Status::Scanning => "checking",
                            _ => "retry",
                        }),
                ),
                ("q", "quit"),
                ("/", "filter"),
                ("a", "add"),
                ("u", "ssh user"),
                ("r", "rescan"),
                ("↑↓", "move"),
                ("n", "new session"),
                ("p", "tint"),
            ]
        } else {
            &[
                (
                    if self.active.is_some() {
                        "enter"
                    } else {
                        "enter/tab"
                    },
                    "open",
                ),
                ("q", "quit"),
                ("x", "end session…"),
                ("/", "filter"),
                ("a", "add"),
                ("f", "pin"),
                ("r", "rescan"),
                ("R", "rename"),
                ("↑↓", "move"),
                ("n", "new session"),
                ("u", "ssh user"),
                ("p", "tint"),
            ]
        };
        let mut spans = Vec::new();
        let mut used = 0;
        let browsing = !self.terminal_focused
            && self.input.is_none()
            && self.creation.is_none()
            && self.add_input.is_none()
            && self.renaming.is_none()
            && !self.filtering;
        let terminal_view_hint = (self.terminal_focused
            && self
                .active
                .as_ref()
                .is_some_and(|active| active.session.is_some()))
        .then_some((
            "f6",
            if self.terminal_expanded {
                "restore sidebar"
            } else {
                "full terminal"
            },
        ));
        let focus = (browsing
            && self.active.is_some()
            && !self
                .current_row()
                .is_some_and(|row| matches!(row.kind, RowKind::Reconnect { .. })))
        .then_some((
            "tab",
            if width < 80 {
                "terminal"
            } else {
                "terminal · list focused"
            },
        ));
        let setup_hint =
            (browsing && self.view == View::Attention).then_some(("s", "reporting setup"));
        // Digits only act in normal sidebar mode, so advertise them only there.
        let shortcut_hint = (browsing && self.rows.iter().any(|row| row.shortcut.is_some()))
            .then_some(("1–9", "needs input"));
        let settings_hint = browsing.then_some(("f2", "settings"));
        let groups_hint = (browsing && self.state.groups.enabled).then_some(("m", "groups"));
        let group_creation_hint = (browsing
            && self
                .current_row()
                .is_some_and(|row| matches!(row.kind, RowKind::GroupHeader(_))))
        .then_some(("n", "new session"));
        let mark_hint = (browsing
            && self.state.groups.enabled
            && self.current_row().is_some_and(|row| {
                self.session(row).is_some() || matches!(row.kind, RowKind::Cached(_, _))
            }))
        .then_some(("space", "select"));
        let workspace_hint = browsing.then_some(("w", "Resume"));
        let details_hint = (browsing
            && self.current_row().is_some_and(|row| {
                self.row_entry(row).is_some() || matches!(row.kind, RowKind::Cached(_, _))
            }))
        .then_some(("i", "details"));
        let hide_hint = (browsing
            && self
                .current_row()
                .is_some_and(|row| self.row_entry(row).is_some()))
        .then_some(("h", "hide computer"));
        let hidden_hint = browsing.then_some(("H", "hidden computers"));
        let diagnostics_hint = browsing.then_some(("d", "diagnostics"));
        // Hints are priority ordered. Never leave a partial key or description.
        // The open/connect action stays ahead of the digit shortcuts on narrow footers.
        let signing_in = self.terminal_focused
            && self
                .active
                .as_ref()
                .is_some_and(|active| active.session.is_none());
        let (primary, rest) = hints.split_at(if signing_in {
            hints.len()
        } else {
            usize::from(!hints.is_empty())
        });
        let prioritize_action = signing_in
            || self.current_row().is_none_or(|row| {
                matches!(
                    row.kind,
                    RowKind::Cached(_, _)
                        | RowKind::SessionHistory(_)
                        | RowKind::OrganizedSessions(_)
                        | RowKind::Reconnect { .. }
                        | RowKind::OtherHeader
                        | RowKind::ManageHidden
                )
            });
        let help_hint = ("f1", "help");
        let (early_primary, late_primary) = if prioritize_action {
            (primary, &[][..])
        } else {
            (&[][..], primary)
        };
        for (key, description) in terminal_view_hint
            .iter()
            .chain(early_primary.iter())
            .chain(std::iter::once(&help_hint))
            .chain(setup_hint.iter())
            .chain(focus.iter())
            .chain(details_hint.iter())
            .chain(diagnostics_hint.iter())
            .chain(workspace_hint.iter())
            .chain(groups_hint.iter())
            .chain(late_primary.iter())
            .chain(hide_hint.iter())
            .chain(hidden_hint.iter())
            .chain(group_creation_hint.iter())
            .chain(mark_hint.iter())
            .chain(shortcut_hint.iter())
            .chain(settings_hint.iter())
            .chain(rest.iter())
        {
            let gap = if spans.is_empty() { 1 } else { 2 };
            let needed = gap + key.width() + 1 + description.width();
            if used + needed > usize::from(width) {
                continue;
            }
            spans.push(Span::raw(if spans.is_empty() { " " } else { "  " }));
            spans.push(Span::styled(*key, self.tint.accent()));
            spans.push(Span::styled(format!(" {description}"), theme::muted()));
            used += needed;
        }
        Line::from(spans)
    }

    fn empty_message(&self) -> String {
        if self.view == View::Attention {
            return self.attention_empty().into();
        }
        if !self.filter.is_empty() {
            "Nothing matches the filter.".into()
        } else if self.scanning {
            "Discovering computers…".into()
        } else if self.state.groups.enabled {
            "No computers found. m manage groups · a add computer".into()
        } else {
            "No computers found. a add computer".into()
        }
    }

    fn render_preview(&self, frame: &mut Frame<'_>, area: Rect) {
        let static_seed = match (self.static_until, self.clock) {
            (Some(until), Some(now)) if now < until => Some(self.static_seed),
            _ => None,
        };
        crt::render(frame, area, &self.screen(), Effects { static_seed });
    }

    /// What the preview shows for the current selection.
    pub(super) fn screen(&self) -> Screen {
        let Some(row) = self.current_row() else {
            return Screen {
                label: "standby".into(),
                detail: String::new(),
                lines: vec![Line::styled("Select a session to tune in.", theme::muted())],
                signal: Signal::Standby,
            };
        };
        if let Some(screen) = self.computer_controls_screen(row) {
            return screen;
        }
        if let Some(screen) = self.group_screen(row) {
            return screen;
        }
        let entry = &self.entries[row.entry];
        if let Some(session) = self.session(row) {
            let key = (entry.worker.key.clone(), session.id.clone());
            let updating = self
                .preview_inflight
                .as_ref()
                .is_some_and(|(inflight, _)| *inflight == key);
            let cached = self
                .cached_preview(&key, session)
                .map(|entry| &entry.result);
            let (lines, signal) = match cached {
                Some(Ok(text)) => (
                    crate::ansi::styled_lines(text),
                    if updating {
                        Signal::Updating
                    } else {
                        Signal::Live
                    },
                ),
                Some(Err(error)) => (
                    vec![Line::styled(display(error, 400), theme::error())],
                    Signal::Lost,
                ),
                None => (Vec::new(), Signal::Tuning),
            };
            return Screen {
                label: format!(
                    "Preview · Enter to attach · {} / {}",
                    entry.worker.name, session.name
                ),
                detail: session_details(session, (self.services.now)()),
                lines,
                signal,
            };
        }
        self.computer_screen(entry)
    }

    fn computer_screen(&self, entry: &Entry) -> Screen {
        let status = entry.status();
        if !self.can_probe(&entry.worker) {
            return Screen {
                label: format!("{} · availability unknown", entry.worker.name),
                detail: entry
                    .worker
                    .destination
                    .clone()
                    .unwrap_or_else(|| "local".into()),
                lines: vec![
                    Line::raw(
                        "Remembered computer. Current discovery has not accepted this route.",
                    ),
                    Line::styled(
                        "Press r to rediscover, or configure this computer before reconnecting.",
                        theme::muted(),
                    ),
                ],
                signal: Signal::Lost,
            };
        }
        if let Some(error) = self.status_errors.get(&entry.worker.key) {
            return Screen {
                label: format!("{} · status unavailable", entry.worker.name),
                detail: String::new(),
                lines: vec![
                    Line::styled(display(error, 400), theme::error()),
                    Line::styled("Enter or r to rescan; v for Browse.", theme::muted()),
                ],
                signal: Signal::Lost,
            };
        }
        let label = format!("{} · {status}", entry.worker.name);
        let mut lines: Vec<Line<'static>> = Vec::new();
        if let Some(destination) = &entry.worker.destination {
            lines.push(Line::styled(
                format!("ssh {}", display(destination, 200)),
                theme::muted(),
            ));
            lines.push(Line::raw(""));
        }
        let signal = match status {
            Status::NotChecked => {
                lines.push(Line::raw("This discovered computer has not been checked."));
                lines.push(Line::styled(
                    "Enter to check; h to hide and stop checks.",
                    theme::muted(),
                ));
                Signal::Standby
            }
            Status::Scanning => Signal::Tuning,
            Status::Ready => {
                lines.push(Line::raw("No tmux sessions on this computer yet."));
                lines.push(Line::styled(
                    "Press Enter or n to create a session here.",
                    theme::muted(),
                ));
                Signal::Ready
            }
            _ => {
                if let Some(inventory) = &entry.inventory {
                    let (messages, banners) = diagnostic_lines(&inventory.detail);
                    lines.extend(
                        messages
                            .into_iter()
                            .map(|line| Line::raw(display(line, 400))),
                    );
                    lines.extend(
                        banners
                            .into_iter()
                            .map(|line| Line::styled(display(line, 400), theme::muted())),
                    );
                }
                let hint = access_hint(status, entry.worker.destination.is_some());
                if !hint.is_empty() {
                    lines.push(Line::raw(""));
                    lines.push(Line::styled(hint, theme::muted()));
                }
                Signal::Lost
            }
        };
        if entry.worker.destination.is_some() {
            lines.push(Line::raw(""));
            lines.push(Line::styled(
                "h: hide and stop checks (sessions are kept). H: Manage hidden computers.",
                theme::muted(),
            ));
        }
        Screen {
            label,
            detail: String::new(),
            lines,
            signal,
        }
    }

    /// Session details live in the preview; rows use names and short ages.
    ///
    /// `width` includes the sidebar border, so rows get `width - 2` columns;
    /// selection is a full-width bar, so no column goes to a caret.
    /// Session rows lead with two one-character columns: the agent status and
    /// the pin, each followed by a gap, so names start at offset 4. Attention
    /// rows lead with the digit shortcut (or the status) and one gap.
    fn render_rows(&self, width: u16, inactive: bool) -> Vec<ListItem<'static>> {
        let content_width = usize::from(width.saturating_sub(2));
        // Status, pin, their gaps, then the name, two spaces and a 4-wide age.
        let name_width = content_width.saturating_sub(10);
        let tint = self.tint;
        let (heading, text, secondary) = if inactive {
            let muted = theme::inactive_sidebar();
            (muted, muted, muted)
        } else {
            (tint.heading(), tint.text(), tint.secondary())
        };
        let now = (self.services.now)();
        let details = |session: &Session| format!("{:>4}", short_age(now, session.output));
        // Pad session names within each computer, and pins as their own group.
        let group = |row: Row| match row.kind {
            RowKind::Pinned => (usize::MAX, false),
            _ => (row.entry, row.nested),
        };
        // Pinned rows share the room with their computer, taking at most half.
        let pinned_room = content_width.saturating_sub(12);
        let host_width = self
            .rows
            .iter()
            .filter(|row| row.kind == RowKind::Pinned)
            .map(|row| {
                let host = fit_name(&self.entries[row.entry].worker.name, pinned_room);
                UnicodeWidthStr::width(host.as_str())
            })
            .max()
            .unwrap_or(0)
            .min(pinned_room / 2);
        let pinned_name_width = name_width.min(pinned_room - host_width);
        let name_of = |row: Row| {
            let width = match row.kind {
                RowKind::Pinned => pinned_name_width,
                RowKind::Session => name_width.saturating_sub(if row.nested { 2 } else { 0 }),
                _ => return None,
            };
            self.session(row).map(|session| {
                let annotation = self.work_annotation(row);
                if annotation.is_empty() {
                    fit_name(&session.name, width)
                } else {
                    fit_name(&format!("{} [{annotation}]", session.name), width)
                }
            })
        };
        let mut widths: HashMap<(usize, bool), usize> = HashMap::new();
        for row in self.rows.iter().copied() {
            if let Some(name) = name_of(row) {
                let current = widths.entry(group(row)).or_default();
                *current = (*current).max(UnicodeWidthStr::width(name.as_str()));
            }
        }
        let padded = |row: Row| {
            let name = name_of(row).unwrap_or_default();
            let width = widths.get(&group(row)).copied().unwrap_or(0);
            let padding = width.saturating_sub(UnicodeWidthStr::width(name.as_str()));
            format!("{name}{}", " ".repeat(padding))
        };
        let marker = |row: Row| match row.shortcut {
            Some(shortcut) => shortcut_marker(shortcut),
            None => self.session(row).map_or_else(
                || Span::raw(" "),
                |session| agent_marker(session, now, tint, inactive),
            ),
        };
        self.rows
            .iter()
            .copied()
            .map(|row| {
                if let RowKind::Cached(index, _) = row.kind {
                    let work = &self.continuity.catalog.work[index];
                    let age = work
                        .last_seen
                        .map_or("unknown".into(), |at| short_age(now, at));
                    let annotation = self.work_annotation(row);
                    let label = format!(
                        "Cached · {} · {} · {age} {annotation}",
                        work.name, work.host.name
                    );
                    return ListItem::new(Line::styled(fit_name(&label, content_width), secondary));
                }
                if let Some(item) = self.render_group_row(row, content_width, inactive) {
                    return item;
                }
                match row.kind {
                    RowKind::OrganizedSessions(count) => {
                        return ListItem::new(Line::styled(
                            fit_name(
                                &format!(
                                    "  {} Grouped / pinned ({count})",
                                    if self
                                        .computer_ui
                                        .organized_expanded
                                        .contains(&self.entries[row.entry].worker.key,)
                                    {
                                        "▾"
                                    } else {
                                        "▸"
                                    }
                                ),
                                content_width,
                            ),
                            if inactive {
                                theme::inactive_sidebar()
                            } else {
                                self.tint.text()
                            },
                        ));
                    }
                    RowKind::OtherHeader => {
                        return ListItem::new(Line::styled(
                            format!(
                                "{} Other computers",
                                if self.computer_ui.other_expanded || !self.filter.is_empty() {
                                    "▾"
                                } else {
                                    "▸"
                                }
                            ),
                            secondary,
                        ));
                    }
                    RowKind::ManageHidden => {
                        return ListItem::new(Line::styled("Manage hidden computers", secondary));
                    }
                    RowKind::NeedsInputHeader => {
                        return ListItem::new(Line::styled("Needs input", secondary));
                    }
                    RowKind::AttentionEmpty => {
                        return ListItem::new(Line::styled(self.attention_empty(), secondary));
                    }
                    RowKind::ErrorsHeader => {
                        return ListItem::new(Line::styled(
                            format!(
                                "{} Errors ({}) · e toggle",
                                if self.errors_expanded { "▾" } else { "▸" },
                                self.attention_count(AgentState::Error)
                            ),
                            secondary,
                        ));
                    }
                    RowKind::CoverageHeader => {
                        return ListItem::new(Line::styled(
                            format!(
                                "{} Computer checks · c toggle",
                                if self.checks_expanded { "▾" } else { "▸" }
                            ),
                            secondary,
                        ));
                    }
                    RowKind::Separator => return ListItem::new(Line::default()),
                    _ => {}
                }
                let entry = &self.entries[row.entry];
                let spans = match row.kind {
                    RowKind::PinnedHeader => vec![Span::styled("Pinned sessions", secondary)],
                    RowKind::Separator => Vec::new(),
                    RowKind::ComputersHeader => vec![Span::styled("Computers", secondary)],
                    RowKind::OtherHeader | RowKind::ManageHidden => {
                        unreachable!("computer controls render without an entry")
                    }
                    RowKind::ComputerHeading => vec![Span::styled(
                        fit_name(&entry.worker.name, content_width),
                        secondary,
                    )],
                    RowKind::Pinned => {
                        let mut spans = vec![
                            marker(row),
                            Span::styled(if self.row_marked(row) { " + " } else { " ★ " }, heading),
                            Span::styled(padded(row), text),
                        ];
                        let detail = self.session(row).map(|session| {
                            Span::styled(format!("  {}", details(session)), secondary)
                        });
                        let host = fit_name(&entry.worker.name, host_width);
                        spans.extend(detail);
                        spans.push(Span::styled(format!("  {host}"), secondary));
                        spans
                    }
                    RowKind::Session => {
                        let session = self.session(row);
                        let pinned = session.is_some_and(|session| {
                            self.state.is_pinned(&entry.worker.key, &session.name)
                        });
                        let mut spans = Vec::with_capacity(if row.nested { 5 } else { 4 });
                        if row.nested {
                            spans.push(Span::raw("  "));
                        }
                        spans.extend([
                            marker(row),
                            Span::styled(
                                if self.row_marked(row) {
                                    " + "
                                } else if pinned {
                                    " ★ "
                                } else {
                                    "   "
                                },
                                heading,
                            ),
                            Span::styled(padded(row), text),
                        ]);
                        if let Some(session) = session {
                            spans.push(Span::styled(format!("  {}", details(session)), secondary));
                        }
                        spans
                    }
                    RowKind::AttentionSession => {
                        let session = self.session(row).expect("attention session row");
                        let name_width = UnicodeWidthStr::width(session.name.as_str())
                            .min(content_width.saturating_sub(4) / 2);
                        let host_width = UnicodeWidthStr::width(entry.worker.name.as_str())
                            .min(content_width.saturating_sub(name_width + 4));
                        vec![
                            marker(row),
                            Span::raw(if self.row_marked(row) { "+" } else { " " }),
                            Span::styled(
                                fit_name(
                                    &session.name,
                                    content_width.saturating_sub(host_width + 4),
                                ),
                                text,
                            ),
                            Span::styled(
                                format!("  {}", fit_name(&entry.worker.name, host_width)),
                                secondary,
                            ),
                        ]
                    }
                    RowKind::Computer => {
                        let status = entry.status();
                        let offline = entry.worker.online == Some(false);
                        let dot = if offline {
                            "○"
                        } else if status == Status::Scanning {
                            SPINNER[self.frame]
                        } else {
                            "●"
                        };
                        let status_text = if self.status_errors.contains_key(&entry.worker.key) {
                            "status unavailable"
                        } else if offline {
                            "offline"
                        } else {
                            match status {
                                Status::NotChecked => "not checked",
                                Status::Scanning => "probing…",
                                Status::Ready => "no sessions",
                                Status::AuthRequired => "Sign in",
                                Status::HostTrust => "Trust key",
                                Status::MissingTmux => "no tmux",
                                Status::MissingTools => "missing tools",
                                Status::ProbeFailed => "probe failed",
                                Status::Unreachable => "unreachable",
                            }
                        };
                        let style = if inactive {
                            theme::inactive_sidebar()
                        } else if offline {
                            theme::muted()
                        } else {
                            theme::status(status)
                        };
                        let name_width =
                            content_width.saturating_sub(UnicodeWidthStr::width(status_text) + 4);
                        vec![
                            Span::styled(fit_name(&entry.worker.name, name_width), heading),
                            Span::styled(format!("  {dot} "), style),
                            Span::styled(status_text, style),
                        ]
                    }
                    RowKind::AttentionEmpty
                    | RowKind::ErrorsHeader
                    | RowKind::CoverageHeader
                    | RowKind::NeedsInputHeader
                    | RowKind::GroupsHeader
                    | RowKind::CreateGroup
                    | RowKind::CreateSession
                    | RowKind::CreateGroupSession(_)
                    | RowKind::GroupHeader(_)
                    | RowKind::Cached(_, _)
                    | RowKind::SessionHistory(_)
                    | RowKind::OrganizedSessions(_)
                    | RowKind::GroupSession(_)
                    | RowKind::Reconnect { .. } => {
                        unreachable!(
                            "group rows and attention headings are rendered before computer lookup"
                        )
                    }
                };
                ListItem::new(Line::from(spans))
            })
            .collect()
    }
}

/// Keep the action or age visible even beside wide Unicode names.
pub(super) fn fit_name(value: &str, width: usize) -> String {
    if width == 0 {
        return String::new();
    }
    let mut name = display(value, width);
    let mut used = 0;
    let mut end = 0;
    for (index, character) in name.char_indices() {
        used += character.width().unwrap_or(0);
        if used > width {
            name.truncate(end);
            name.push('…');
            break;
        }
        if used < width {
            end = index + character.len_utf8();
        }
    }
    name
}

fn visible_agent(session: &Session, now: i64) -> Option<AgentStatus> {
    session.agent.filter(|agent| {
        agent.state != AgentState::Working
            || now.saturating_sub(agent.since.unwrap_or(0).max(session.output)) <= 600
    })
}

/// Status column: `?` waiting, `●` working, `✓` done, `✗` error.
pub(super) fn agent_marker(
    session: &Session,
    now: i64,
    tint: theme::Tint,
    inactive: bool,
) -> Span<'static> {
    let state = visible_agent(session, now).map(|agent| agent.state);
    let style = match state {
        Some(AgentState::Waiting) => attention_style(),
        Some(AgentState::Error) => theme::error().remove_modifier(Modifier::BOLD | Modifier::DIM),
        _ if inactive => theme::inactive_sidebar().remove_modifier(Modifier::BOLD | Modifier::DIM),
        Some(AgentState::Working) => tint.secondary().remove_modifier(Modifier::BOLD),
        Some(AgentState::Done) => theme::success().remove_modifier(Modifier::BOLD | Modifier::DIM),
        None => tint.secondary(),
    };
    Span::styled(
        match state {
            Some(AgentState::Waiting) => "?",
            Some(AgentState::Working) => "●",
            Some(AgentState::Done) => "✓",
            Some(AgentState::Error) => "✗",
            None => " ",
        },
        style,
    )
}

/// The digit that opens a needs-input session, in the waiting colour so the
/// number reads as the row's status rather than a separate column.
fn shortcut_marker(shortcut: u8) -> Span<'static> {
    Span::styled(
        ["1", "2", "3", "4", "5", "6", "7", "8", "9"][usize::from(shortcut - 1)],
        attention_style(),
    )
}

/// Waiting sessions and their shortcuts stay bright even when the sidebar is inactive.
fn attention_style() -> Style {
    theme::warning().add_modifier(Modifier::BOLD)
}

/// The active pane's command, its directory, activity age, windows and clients.
fn session_details(session: &Session, now: i64) -> String {
    let mut details = Vec::new();
    if let Some(agent) = visible_agent(session, now) {
        let state = match agent.state {
            AgentState::Waiting => "waiting",
            AgentState::Working => "working",
            AgentState::Done => "done",
            AgentState::Error => "error",
        };
        let age = agent
            .since
            .map(|since| format!(" {}", short_age(now, since)))
            .unwrap_or_default();
        details.push(format!("agent {state}{age}"));
    }
    if !session.command.is_empty() {
        details.push(display(&session.command, 40));
    }
    if let Some(directory) = directory_name(&session.path) {
        details.push(display(directory, 60));
    }
    details.push(format!("output {}", age(now, session.output)));
    details.push(format!("used {}", age(now, session.activity)));
    if session.windows > 1 {
        details.push(plural(session.windows, "window"));
    }
    details.push(if session.attached > 0 {
        format!("{} attached", session.attached)
    } else {
        "detached".to_owned()
    });
    details.join(" · ")
}

/// The last component of a pane's working directory.
fn directory_name(path: &str) -> Option<&str> {
    if path.is_empty() {
        return None;
    }
    Some(
        path.rsplit('/')
            .find(|part| !part.is_empty())
            .unwrap_or("/"),
    )
}

/// A compact relative age, e.g. "now", "45s ago", "12m ago", "3h ago", "2d ago".
fn age(now: i64, then: i64) -> String {
    match short_age(now, then).as_str() {
        "now" => "now".to_owned(),
        short => format!("{short} ago"),
    }
}

/// The shortest relative age, for list rows: "now", "45s", "12m", "3h", "2d".
pub(super) fn short_age(now: i64, then: i64) -> String {
    let seconds = now.saturating_sub(then).max(0);
    match seconds {
        0..5 => "now".to_owned(),
        5..60 => format!("{seconds}s"),
        60..3_600 => format!("{}m", seconds / 60),
        3_600..86_400 => format!("{}h", seconds / 3_600),
        _ => format!("{}d", (seconds / 86_400).min(999)),
    }
}

fn access_hint(status: Status, remote: bool) -> &'static str {
    match status {
        Status::AuthRequired if remote => {
            "Wrong user or key? Press u to set the SSH user, or set User/IdentityFile in ~/.ssh/config; enter connects interactively."
        }
        Status::HostTrust if remote => {
            "Press enter to connect interactively and verify the host key."
        }
        _ => "Press Enter to retry this computer, or r to refresh.",
    }
}

fn plural(count: i64, word: &str) -> String {
    format!("{count} {word}{}", if count == 1 { "" } else { "s" })
}
