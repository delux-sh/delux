use ratatui::Frame;
use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyEventKind, MouseEventKind};
use ratatui::layout::Rect;
use ratatui::style::Style;
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, BorderType, Clear};
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

use super::{Picker, View, continuity, groups, workspaces};
use crate::theme::{self, Tint};

#[derive(Clone, Copy)]
enum Context {
    Browse,
    Attention,
    Filter,
    Terminal,
    FullTerminal,
    SignIn,
    SshUser,
    AddComputer,
    NewSession,
    HiddenComputers,
    EndSession,
    RenameSession,
    Groups,
    GroupName,
    DeleteGroup,
    ChooseComputer,
    Resume,
    Details,
    ForgetObservation,
    ComputerDetails,
    Diagnostics,
    Settings,
    Profile,
    RecoveryConfirmation,
    ForgetWorkspace,
    SavedWorkspaces,
    Reporting,
}

impl Context {
    fn label(self) -> &'static str {
        match self {
            Self::Browse => "Browse",
            Self::Attention => "Attention",
            Self::Filter => "Filter",
            Self::Terminal => "Terminal",
            Self::FullTerminal => "Full terminal",
            Self::SignIn => "Sign in",
            Self::SshUser => "SSH username",
            Self::AddComputer => "Add computer",
            Self::NewSession => "New session",
            Self::HiddenComputers => "Manage hidden computers",
            Self::EndSession => "End session confirmation",
            Self::RenameSession => "Rename session",
            Self::Groups => "Groups",
            Self::GroupName => "Group name",
            Self::DeleteGroup => "Delete group confirmation",
            Self::ChooseComputer => "Choose computer",
            Self::Resume => "Resume",
            Self::Details => "Work details",
            Self::ForgetObservation => "Forget observation confirmation",
            Self::ComputerDetails => "Computer details",
            Self::Diagnostics => "Diagnostics",
            Self::Settings => "Settings",
            Self::Profile => "OMP recovery profile",
            Self::RecoveryConfirmation => "Workspace confirmation",
            Self::ForgetWorkspace => "Forget local workspace confirmation",
            Self::SavedWorkspaces => "Saved workspaces",
            Self::Reporting => "Reporting setup",
        }
    }

    fn capture(picker: &Picker) -> Self {
        if picker.computer_ui.manager.is_some() {
            return Self::HiddenComputers;
        }
        if let Some(panel) = &picker.continuity.panel {
            return match panel {
                continuity::Panel::Resume => Self::Resume,
                continuity::Panel::Details { .. } => Self::Details,
                continuity::Panel::ForgetObservation { .. } => Self::ForgetObservation,
                continuity::Panel::Computer(_) => Self::ComputerDetails,
                continuity::Panel::Diagnostics => Self::Diagnostics,
            };
        }
        if let Some(panel) = &picker.workspace_ui.panel {
            return match panel {
                workspaces::Panel::Settings { .. } => Self::Settings,
                workspaces::Panel::Workspaces => Self::SavedWorkspaces,
                workspaces::Panel::Profile { .. } | workspaces::Panel::ChooseProfile { .. } => {
                    Self::Profile
                }
                workspaces::Panel::Confirm { .. } => Self::RecoveryConfirmation,
                workspaces::Panel::ForgetLocal { .. } => Self::ForgetWorkspace,
            };
        }
        if picker.reporting_setup.is_some() {
            return Self::Reporting;
        }
        if picker.ending.is_some() {
            return Self::EndSession;
        }
        if picker.renaming.is_some() {
            return Self::RenameSession;
        }
        if picker.creation.is_some() {
            return Self::NewSession;
        }
        if let Some(dialog) = &picker.group_dialog {
            return match dialog {
                groups::Dialog::Manage { .. } => Self::Groups,
                groups::Dialog::Name { .. } => Self::GroupName,
                groups::Dialog::Delete(_) => Self::DeleteGroup,
                groups::Dialog::Computer { .. } => Self::ChooseComputer,
            };
        }
        if picker.terminal_focused {
            return if picker
                .active
                .as_ref()
                .is_some_and(|active| active.session.is_none())
            {
                Self::SignIn
            } else if picker.terminal_expanded {
                Self::FullTerminal
            } else {
                Self::Terminal
            };
        }
        if let Some(input) = &picker.input {
            return if input.connect {
                Self::SignIn
            } else {
                Self::SshUser
            };
        }
        if picker.add_input.is_some() {
            return Self::AddComputer;
        }
        if picker.filtering {
            return Self::Filter;
        }
        match picker.view {
            View::Browse => Self::Browse,
            View::Attention => Self::Attention,
        }
    }
}

struct Section {
    title: &'static str,
    scope: &'static str,
    shortcuts: &'static [(&'static str, &'static str)],
}

const SECTIONS: &[Section] = &[
    Section {
        title: "Terminal and focus",
        scope: "Connected session, with no form, filter or dialog open.",
        shortcuts: &[
            (
                "F6",
                "Expand the focused agent or companion shell / restore its layout and focus. Keeps both terminals connected.",
            ),
            (
                "F4 / Shift-Left / Shift-Right",
                "F4 opens or switches the companion shell. Shift-Left focuses the agent; Shift-Right focuses its shell.",
            ),
            (
                "Shift-Tab",
                "Return to the list and restore the sidebar. Does not detach the session.",
            ),
            (
                "Tab",
                "From the list, open the selected live session, reconnect summary or + New session… row; otherwise focus the connected terminal.",
            ),
            (
                "Other keys / paste",
                "When the terminal is focused, send input to the child. This includes ?, q and Ctrl-C.",
            ),
            (
                "tmux prefix then d",
                "Detach using tmux's configured prefix and detach binding. Remote bindings can differ.",
            ),
            (
                "Wheel",
                "Scroll the focused terminal when tmux/application mouse support is enabled; otherwise use tmux copy mode.",
            ),
        ],
    },
    Section {
        title: "Help",
        scope: "Delux handles these keys when they reach the picker, not when an outer terminal or tmux intercepts them.",
        shortcuts: &[
            (
                "F1",
                "Open help from any picker view. F1 or Esc closes help.",
            ),
            (
                "?",
                "Open help only in normal Browse / Attention. In terminals, filters and text fields it remains input.",
            ),
            (
                "Up/Down / PageUp/PageDown",
                "Scroll help. Home / End jump to the first / last page. The wheel also scrolls.",
            ),
            (
                "While help is open",
                "All keys, paste and mouse belong to help. Closing preserves the underlying view and form; background work continues.",
            ),
        ],
    },
    Section {
        title: "Browse and Attention",
        scope: "Normal list mode only. Ctrl/Alt-modified keys are not letter shortcuts. Forms and dialogs take precedence.",
        shortcuts: &[
            (
                "Up/Down or k/j",
                "Move the list selection. PageUp / PageDown move one page.",
            ),
            (
                "Home or g / End or G",
                "Select the first / last selectable row.",
            ),
            (
                "Enter",
                "Activate the selected row: open a live session, retry a computer, create, expand Other computers, grouped/pinned copies or history, manage hidden computers, or review cached work. Saved-session summaries do not promise sessions are still running.",
            ),
            (
                "1-9",
                "Open the needs-input session with that visible digit. Unmodified digits only.",
            ),
            ("v", "Switch Browse / Attention."),
            ("/", "Start editing the filter."),
            ("Esc", "Clear an accepted filter."),
            ("f", "Toggle the selected session or cached work's pin."),
            (
                "n",
                "Create a session in the selected context; choose a computer when needed.",
            ),
            (
                "x",
                "Review End session for a selected live session. Does not end it without confirmation.",
            ),
            (
                "R",
                "Rename the selected live session. Its pin and group membership follow it.",
            ),
            (
                "a",
                "Add an SSH computer, when the current discovery options allow it.",
            ),
            (
                "h / H",
                "h hides the selected computer and stops its checks without terminating sessions or deleting saved work. Local computers and computers with an active session or companion shell cannot be hidden. H opens Manage hidden computers.",
            ),
            ("u", "Edit the selected remote computer's SSH username."),
            (
                "r",
                "Rediscover and retry visible computers within the configured scope.",
            ),
            ("p", "Cycle the selector tint."),
            (
                "w / i / d",
                "Open Resume / selected work or computer details / discovery diagnostics.",
            ),
            ("F2", "Open settings."),
            (
                "q / Ctrl-C",
                "Quit the picker. Ctrl-C sets an interrupted exit status. Sessions are not ended.",
            ),
        ],
    },
    Section {
        title: "Other and hidden computers",
        scope: "Other computers holds unfamiliar discovered computers, collapsed by default. Computers holds local, explicitly added and previously attached computers even when unavailable.",
        shortcuts: &[
            (
                "Enter on Other computers",
                "Expand or collapse. Expanding checks computers that are not ready. Unfamiliar computers are not checked automatically.",
            ),
            (
                "/",
                "Filtering reveals matching Other computers without checking them or marking them used.",
            ),
            (
                "Enter on a computer",
                "Create a session on a ready computer, retry an unavailable computer, or open interactive sign-in for authentication and host trust.",
            ),
            (
                "Automatic retries",
                "Previously used computers retry transient timeouts and connection resets after 5 seconds, then 30 seconds, then 120 seconds. Authentication, host trust and missing tools require your action.",
            ),
            (
                "H / Manage hidden computers",
                "Review hidden identities. Hidden computers receive no checks; pins, groups and saved work are preserved.",
            ),
            (
                "Up/Down / Enter / Esc",
                "In Manage hidden computers: choose, restore, or close. Restore rediscovers within configured scope and does not override ignored computers.",
            ),
        ],
    },
    Section {
        title: "Attention only",
        scope: "Normal Attention list mode, not terminal input or filter editing.",
        shortcuts: &[
            ("s", "Inspect computers and set up reporting."),
            ("e", "Expand/collapse session errors."),
            ("c", "Expand/collapse check failures."),
        ],
    },
    Section {
        title: "Filter",
        scope: "While editing the list filter. Letters, digits and ? are literal input.",
        shortcuts: &[
            ("Type / paste / Backspace", "Edit the filter."),
            ("Up/Down / PageUp/PageDown", "Move through matching rows."),
            ("Enter", "Accept the filter and its selected row."),
            (
                "Esc",
                "Clear and cancel the filter, restoring the earlier selection.",
            ),
            ("Ctrl-C", "Quit the picker."),
        ],
    },
    Section {
        title: "New session",
        scope: "The session creation form owns input, even with a connected terminal in the background.",
        shortcuts: &[
            (
                "Enter / Tab / Down",
                "Next field; Enter activates the focused choice or Create. Tab in Directory requests completion.",
            ),
            (
                "Up",
                "Previous field. In a choice list, Up and Down move through choices instead.",
            ),
            (
                "Enter / Space",
                "Select a choice; Enter also advances. On Create, submit the session.",
            ),
            (
                "Left / Right / Space",
                "Toggle Save as default when that control is focused.",
            ),
            (
                "Type / paste / Backspace",
                "Edit the focused text field. ? remains literal input.",
            ),
            ("Ctrl-U", "Clear the focused text field."),
            (
                "Esc / Shift-Tab / Ctrl-C",
                "Cancel the form or stop a pending creation request. An already-created session may remain.",
            ),
        ],
    },
    Section {
        title: "SSH username and adding computers",
        scope: "Inline text fields. The live sign-in terminal uses terminal input instead.",
        shortcuts: &[
            (
                "Type / paste / Backspace",
                "Edit the username or SSH destination. ? is literal input.",
            ),
            (
                "Ctrl-U",
                "Clear the field; typing a username overrides pending SSH lookup.",
            ),
            (
                "Enter",
                "Save the SSH user/destination, or start sign-in from its username form.",
            ),
            ("Esc", "Cancel the field."),
            (
                "Shift-Tab",
                "Return list focus; cancel the sign-in username form only.",
            ),
            (
                "Ctrl-C",
                "Cancel sign-in, including its live terminal. In other inline fields, quit the picker.",
            ),
        ],
    },
    Section {
        title: "Groups and choosing a computer",
        scope: "Group management and the new-session computer chooser.",
        shortcuts: &[
            (
                "Space",
                "In Browse or Attention, mark/unmark a live session or cached work for grouping.",
            ),
            (
                "m",
                "In Browse or Attention, manage groups / assign marked sessions.",
            ),
            (
                "Esc",
                "Clear marked sessions after clearing any accepted filter.",
            ),
            ("Up/Down or k/j / Home/End", "Select a group or computer."),
            (
                "Enter",
                "Assign marked sessions to the selected group, choose Create group…, or use the selected ready computer.",
            ),
            (
                "n / r / d",
                "In group management, create / rename / review deletion of a group.",
            ),
            (
                "Type / paste / Backspace / Ctrl-U",
                "In the group-name field, edit / clear the name. Enter saves.",
            ),
            (
                "y",
                "Confirm group deletion. Sessions remain and become Ungrouped.",
            ),
            (
                "Esc / Shift-Tab / Ctrl-C",
                "Cancel the group dialog or computer chooser.",
            ),
        ],
    },
    Section {
        title: "End session confirmation",
        scope: "Ending a live session defaults to Cancel. The full warning must be visible before approval.",
        shortcuts: &[
            (
                "Tab / Shift-Tab / arrows",
                "Switch between Cancel and End session.",
            ),
            ("Enter", "Activate the selected choice."),
            (
                "Esc / Ctrl-C",
                "Cancel or stop the pending request; an already-ended session cannot be restored.",
            ),
        ],
    },
    Section {
        title: "Rename session",
        scope: "The inline name field for the live session selected when R was pressed.",
        shortcuts: &[
            (
                "Type / paste / Backspace",
                "Edit the name. ? is literal input.",
            ),
            ("Ctrl-U", "Clear the name."),
            (
                "Enter",
                "Rename once. Duplicate, invalid and unchanged names are refused in the field.",
            ),
            (
                "Esc / Ctrl-C",
                "Cancel, or stop waiting for a sent request; the session may already be renamed.",
            ),
        ],
    },
    Section {
        title: "Resume and saved work",
        scope: "Resume shows live and cached work. Recovery actions require suitable saved records and explicit review.",
        shortcuts: &[
            (
                "Up/Down or k/j",
                "Select work. PageUp / PageDown move five entries.",
            ),
            (
                "Enter / Tab",
                "Run the selected row's shown action: focus, attach, check, review exact conversation resume, choose an unrecorded conversation in OMP, or open details.",
            ),
            ("c", "Show/hide completed work."),
            ("i", "Open selected work details."),
            (
                "x / f",
                "Only when shown: review stopping a running saved workspace / forgetting its recovery record or local copy.",
            ),
            (
                "l",
                "Only when shown: review restoring a shell-only layout, without resuming conversations.",
            ),
            ("r", "Refresh workspace observations and rescan."),
            ("F2", "Open settings."),
            (
                "Esc / Shift-Tab",
                "Return to the list. Ctrl-C is not a Resume shortcut.",
            ),
        ],
    },
    Section {
        title: "Work details and diagnostics",
        scope: "Work details, computer details, diagnostics and local-observation confirmation.",
        shortcuts: &[
            (
                "Down or j / Up",
                "Scroll details. PageUp / PageDown move ten lines; Home returns to the top.",
            ),
            (
                "k / c / o",
                "In work details, mark work Kept / Complete / Open. k does not scroll up here.",
            ),
            (
                "d",
                "In work details, review forgetting the local observation.",
            ),
            (
                "y",
                "In that confirmation, forget the local observation only; saved organization and remote work remain.",
            ),
            (
                "r",
                "Refresh observations and rescan from work details, computer details or diagnostics.",
            ),
            (
                "Esc / Shift-Tab",
                "Go back. Ctrl-C is not a details shortcut.",
            ),
        ],
    },
    Section {
        title: "Settings and recovery",
        scope: "Workspace recording settings, recorder profile and workspace confirmations.",
        shortcuts: &[
            (
                "Up / Down / Tab",
                "In settings, select a control. Down / Tab wrap.",
            ),
            (
                "Left / Right",
                "On the settings computer control, choose a computer.",
            ),
            (
                "Enter / Space",
                "Activate a settings control. Installing a recorder requires a separate confirmation.",
            ),
            (
                "Type / paste / Backspace",
                "Edit the OMP profile (blank = default). Enter reviews recorder setup or the OMP conversation chooser; it never launches immediately.",
            ),
            (
                "Up/Down / PageUp/PageDown / wheel",
                "Scroll workspace action confirmations.",
            ),
            (
                "Enter",
                "In a recovery confirmation, launch the conversation chooser, resume recorded conversations, or restore the explicitly selected shell layout.",
            ),
            (
                "y",
                "Approve the displayed workspace action. Stopping, forgetting and recorder installation require y; Enter does not approve those actions.",
            ),
            (
                "Esc / Shift-Tab / Ctrl-C",
                "Cancel or return to the prior view.",
            ),
        ],
    },
    Section {
        title: "Reporting setup",
        scope: "Read-only inspection until a target is selected and installation is explicitly confirmed.",
        shortcuts: &[
            (
                "Up/Down or k/j",
                "Choose an inspection row when not confirming or installing.",
            ),
            (
                "Enter",
                "Review installation for an actionable target after inspection completes.",
            ),
            ("y", "Confirm the reviewed installation once."),
            ("r", "Reinspect when not confirming or installing."),
            (
                "PageUp / PageDown / wheel",
                "Scroll the report, including during confirmation or installation.",
            ),
            (
                "Esc",
                "Cancel the confirmation, or close reporting setup. Ctrl-C and Shift-Tab are not reporting shortcuts.",
            ),
        ],
    },
    Section {
        title: "Mouse and remote programs",
        scope: "Outside help, clicks and wheel follow the visible picker view. Remote applications and tmux have their own bindings.",
        shortcuts: &[
            (
                "Click a terminal / preview",
                "Focus the connected terminal, or open a selected live-session preview.",
            ),
            (
                "Click a list row",
                "Select that exact row. Click it again to activate. The first click from terminal focus only selects.",
            ),
            (
                "Click an action or disclosure row",
                "Activate creation, history, or an enabled group heading. Click the view label to switch Browse / Attention; click reporting setup in Attention to inspect.",
            ),
            (
                "Wheel over the list",
                "Move selection when list focus is active and no form/dialog owns input.",
            ),
            (
                "Remote keys",
                "This catalog covers Delux, not every terminal program or tmux binding. Configure those programs separately.",
            ),
        ],
    },
];

pub(super) struct Help {
    context: Context,
    groups_enabled: bool,
    scroll: usize,
    height: usize,
    width: u16,
    lines: Vec<Line<'static>>,
}

impl Help {
    pub(super) fn new(picker: &Picker) -> Self {
        Self {
            context: Context::capture(picker),
            groups_enabled: picker.state.groups.enabled,
            scroll: 0,
            height: 0,
            width: 0,
            lines: Vec::new(),
        }
    }

    fn end(&self) -> usize {
        self.lines.len().saturating_sub(self.height.max(1))
    }

    pub(super) fn key(&mut self, key: KeyEvent) -> bool {
        if key.kind == KeyEventKind::Release {
            return false;
        }
        if key.kind == KeyEventKind::Press
            && (key.code == KeyCode::Esc || (key.code == KeyCode::F(1) && key.modifiers.is_empty()))
        {
            return true;
        }
        let page = self.height.saturating_sub(1).max(1);
        self.scroll = match key.code {
            KeyCode::Up => self.scroll.saturating_sub(1),
            KeyCode::Down => self.scroll.saturating_add(1),
            KeyCode::PageUp => self.scroll.saturating_sub(page),
            KeyCode::PageDown => self.scroll.saturating_add(page),
            KeyCode::Home => 0,
            KeyCode::End => self.end(),
            _ => self.scroll,
        }
        .min(self.end());
        false
    }

    pub(super) fn mouse(&mut self, kind: MouseEventKind) {
        self.scroll = match kind {
            MouseEventKind::ScrollUp => self.scroll.saturating_sub(3),
            MouseEventKind::ScrollDown => self.scroll.saturating_add(3),
            _ => self.scroll,
        }
        .min(self.end());
    }

    pub(super) fn render(&mut self, frame: &mut Frame<'_>, area: Rect, tint: Tint) {
        if area.is_empty() {
            return;
        }
        let area = if area.width >= 24 && area.height >= 8 {
            let width = area.width.saturating_sub(4).min(90);
            let height = area.height.saturating_sub(4).min(30);
            let popup = Rect::new(
                area.x + (area.width - width) / 2,
                area.y + (area.height - height) / 2,
                width,
                height,
            );
            let block = Block::bordered()
                .border_type(BorderType::Rounded)
                .border_style(tint.accent());
            let inner = block.inner(popup);
            frame.render_widget(Clear, popup);
            frame.render_widget(block, popup);
            inner
        } else {
            frame.render_widget(Clear, area);
            area
        };
        if self.width != area.width {
            self.width = area.width;
            self.lines.clear();
            for section in SECTIONS {
                if !self.groups_enabled && section.title == "Groups and choosing a computer" {
                    continue;
                }
                wrap(&mut self.lines, section.title, area.width, tint.heading());
                wrap(&mut self.lines, section.scope, area.width, theme::muted());
                for &(keys, action) in section.shortcuts {
                    if keys.width() + 2 + action.width() <= usize::from(area.width) {
                        self.lines.push(Line::from(vec![
                            Span::styled(keys, tint.accent()),
                            Span::raw("  "),
                            Span::raw(action),
                        ]));
                    } else {
                        wrap(&mut self.lines, keys, area.width, tint.accent());
                        wrap(&mut self.lines, action, area.width, tint.text());
                    }
                }
                self.lines.push(Line::default());
            }
            self.lines.pop();
        }
        let heading = if area.width >= 33 {
            "Esc/F1 close | Keyboard shortcuts"
        } else if area.width >= 12 {
            "Esc/F1 close"
        } else {
            "Esc close"
        };
        frame.render_widget(
            Line::styled(heading, tint.heading()),
            Rect::new(area.x, area.y, area.width, 1),
        );
        let header_height = if area.height >= 4 { 2 } else { 1 };
        if header_height == 2 {
            frame.render_widget(
                Line::styled(
                    format!("Opened from: {}", self.context.label()),
                    theme::muted(),
                ),
                Rect::new(area.x, area.y + 1, area.width, 1),
            );
        }
        let footer_height = u16::from(area.height >= 3);
        self.height = usize::from(area.height.saturating_sub(header_height + footer_height));
        self.scroll = self.scroll.min(self.end());
        for (index, line) in self
            .lines
            .iter()
            .skip(self.scroll)
            .take(self.height)
            .enumerate()
        {
            frame.render_widget(
                line,
                Rect::new(area.x, area.y + header_height + index as u16, area.width, 1),
            );
        }
        if footer_height != 0 {
            frame.render_widget(
                Line::styled(
                    format!(
                        "Scroll {}/{} | Up/Down PgUp/PgDn Home/End wheel",
                        self.scroll + 1,
                        self.lines.len()
                    ),
                    theme::muted(),
                ),
                Rect::new(area.x, area.bottom() - 1, area.width, 1),
            );
        }
    }
}

fn wrap(lines: &mut Vec<Line<'static>>, mut text: &'static str, width: u16, style: Style) {
    while !text.is_empty() {
        let mut columns = 0;
        let end = text
            .char_indices()
            .find_map(|(index, ch)| {
                columns += ch.width().unwrap_or(0);
                (columns > usize::from(width)).then_some(index)
            })
            .unwrap_or(text.len());
        let end = if end < text.len() {
            text[..end]
                .rfind(' ')
                .filter(|index| *index > 0)
                .unwrap_or(end)
        } else {
            end
        };
        let (line, rest) = text.split_at(end);
        lines.push(Line::styled(line, style));
        text = rest.trim_start();
    }
}
