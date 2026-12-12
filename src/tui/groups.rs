use std::collections::BTreeMap;

use ratatui::Frame;
use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::layout::Rect;
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, List, ListItem, ListState, Paragraph, Wrap};

use super::{
    Command, Entry, GroupChange, GroupId, Picker, Row, RowKind, Selection, SessionKey, StateChange,
    Status, View, WorkSection,
};
use crate::crt::{Screen, Signal};
use crate::display::{display, suffix};
use crate::theme;

pub(super) enum Dialog {
    Manage {
        cursor: usize,
        sessions: Vec<SessionKey>,
    },
    Name {
        id: Option<GroupId>,
        text: String,
        sessions: Vec<SessionKey>,
    },
    Delete(GroupId),
    Computer {
        worker: Option<String>,
        group: Option<GroupId>,
        directory: String,
    },
}

impl Picker {
    pub(super) fn matches_group(&self, worker: &str, session: &str, query: &str) -> bool {
        self.state.groups.enabled
            && self
                .state
                .groups
                .group_for(worker, session)
                .and_then(|id| self.state.groups.group(id))
                .is_some_and(|group| caseless::default_case_fold_str(&group.name).contains(query))
    }

    pub(super) fn clear_disabled_groups(&mut self) {
        if self.state.groups.enabled {
            return;
        }
        self.marked.clear();
        self.group_dialog = None;
        self.creation_group = None;
        if let Some(form) = &mut self.creation {
            form.disable_groups();
        }
        for selection in [&mut self.selection, &mut self.other_selection] {
            *selection = match selection {
                Selection::Grouped { key, .. } => self
                    .entries
                    .iter()
                    .find(|entry| entry.worker.key == key.worker)
                    .and_then(|entry| {
                        entry
                            .sessions()
                            .iter()
                            .find(|session| session.name == key.session)
                    })
                    .map_or_else(
                        || Selection::Computer(key.worker.clone()),
                        |session| Selection::Session {
                            worker: key.worker.clone(),
                            session: session.id.clone(),
                        },
                    ),
                Selection::Reconnect {
                    host,
                    section: WorkSection::Group(_),
                } => Selection::Computer(host.key.clone()),
                Selection::Cached(host, id, WorkSection::Group(_)) => {
                    Selection::Cached(host.clone(), id.clone(), WorkSection::Computer)
                }
                Selection::Group(_) | Selection::CreateGroupSession(_) | Selection::CreateGroup => {
                    Selection::None
                }
                _ => continue,
            };
        }
    }

    fn require_groups(&mut self) -> bool {
        if self.state.groups.enabled {
            true
        } else {
            self.notice = "Enable Groups in F2 Settings.".into();
            false
        }
    }

    pub(super) fn row_entry(&self, row: Row) -> Option<&Entry> {
        match row.kind {
            RowKind::Cached(index, _) => {
                let work = &self.continuity.catalog.work[index];
                self.entries
                    .iter()
                    .find(|entry| work.host.matches(&entry.worker))
            }
            RowKind::Computer
            | RowKind::ComputerHeading
            | RowKind::CreateSession
            | RowKind::SessionHistory(_)
            | RowKind::OrganizedSessions(_)
            | RowKind::Reconnect { .. }
            | RowKind::Session
            | RowKind::GroupSession(_)
            | RowKind::Pinned
            | RowKind::AttentionSession => self.entries.get(row.entry),
            _ => None,
        }
    }

    pub(super) fn session_key(&self, row: Row) -> Option<SessionKey> {
        if let RowKind::Cached(index, _) = row.kind {
            let work = &self.continuity.catalog.work[index];
            return Some(SessionKey {
                worker: work.host.key.clone(),
                session: work.name.clone(),
            });
        }
        let session = self.session(row)?;
        Some(SessionKey {
            worker: self.entries[row.entry].worker.key.clone(),
            session: session.name.clone(),
        })
    }

    pub(super) fn row_marked(&self, row: Row) -> bool {
        if !self.state.groups.enabled {
            return false;
        }
        if matches!(row.kind, RowKind::Cached(_, _)) {
            return self
                .session_key(row)
                .is_some_and(|key| self.marked.contains(&key));
        }
        self.session(row).is_some_and(|session| {
            self.marked.iter().any(|key| {
                key.worker == self.entries[row.entry].worker.key && key.session == session.name
            })
        })
    }

    pub(super) fn persist_group(&mut self, change: GroupChange<'_>) -> bool {
        if !matches!(change, GroupChange::SetEnabled(_)) && !self.require_groups() {
            return false;
        }
        if !self.state_writable {
            self.state_error =
                "Groups cannot be changed because saved preferences could not be read.".into();
            return false;
        }
        match (self.services.update_state)(StateChange::Groups(change)) {
            Ok(state) => {
                self.state = state;
                self.state_error = self.state.storage_errors.join("\n");
                self.rebuild();
                true
            }
            Err(error) => {
                self.state_error = format!("Could not save groups: {error}");
                false
            }
        }
    }

    pub(super) fn group_name(&self, group: Option<GroupId>) -> &str {
        group
            .and_then(|id| self.state.groups.group(id))
            .map_or("Ungrouped", |group| group.name.as_str())
    }

    pub(super) fn group_collapsed(&self, group: GroupId) -> bool {
        self.state.groups.collapsed.contains(&group)
    }

    pub(super) fn reconnect_entry(&self, worker: &str, name: &str) -> Option<usize> {
        self.entries.iter().position(|entry| {
            if entry.worker.key != worker
                || entry.status() == Status::Ready
                || !self.host_in_scope(&entry.worker)
                || !self.can_probe(&entry.worker)
            {
                return false;
            }
            let mut observed = false;
            for work in &self.continuity.catalog.work {
                if work.host.key == worker && work.name == name {
                    observed = true;
                    if work.host.matches(&entry.worker) && !work.missing {
                        return true;
                    }
                }
            }
            !observed
        })
    }

    pub(super) fn push_reconnect(rows: &mut Vec<Row>, entry: usize, section: WorkSection) {
        for row in rows.iter_mut() {
            if row.entry == entry
                && let RowKind::Reconnect {
                    count,
                    section: current,
                } = &mut row.kind
                && *current == section
            {
                *count += 1;
                return;
            }
        }
        rows.push(Row::new(RowKind::Reconnect { count: 1, section }, entry, 0));
    }

    pub(super) fn append_group_rows(&mut self, query: &str) {
        if !self.state.groups.enabled {
            return;
        }
        let matches =
            |text: &str| query.is_empty() || caseless::default_case_fold_str(text).contains(query);
        let mut children: BTreeMap<GroupId, Vec<Row>> = BTreeMap::new();
        for (i, entry) in self.entries.iter().enumerate() {
            for (j, session) in entry.sessions().iter().enumerate() {
                let Some(group) = self
                    .state
                    .groups
                    .group_for(&entry.worker.key, &session.name)
                else {
                    continue;
                };
                if matches(self.group_name(Some(group)))
                    || matches(&session.name)
                    || matches(&entry.worker.name)
                    || matches(&entry.worker.key)
                    || entry.worker.destination.as_deref().is_some_and(matches)
                {
                    children.entry(group).or_default().push(Row::new(
                        RowKind::GroupSession(group),
                        i,
                        j,
                    ));
                }
            }
        }
        for (worker, sessions) in &self.state.groups.memberships {
            for (session, group) in sessions {
                let Some(index) = self.reconnect_entry(worker, session) else {
                    continue;
                };
                let entry = &self.entries[index];
                if matches(self.group_name(Some(*group)))
                    || matches(session)
                    || matches(worker)
                    || matches(&entry.worker.name)
                    || entry.worker.destination.as_deref().is_some_and(matches)
                {
                    Self::push_reconnect(
                        children.entry(*group).or_default(),
                        index,
                        WorkSection::Group(*group),
                    );
                }
            }
        }
        let mut heading_added = false;
        for group in &self.state.groups.groups {
            let rows = children.remove(&group.id).unwrap_or_default();
            if !query.is_empty() && !matches(&group.name) && rows.is_empty() {
                continue;
            }
            if !heading_added {
                if !self.rows.is_empty() {
                    self.rows.push(Row::new(RowKind::Separator, 0, 0));
                }
                self.rows.push(Row::new(RowKind::GroupsHeader, 0, 0));
                heading_added = true;
            }
            self.rows
                .push(Row::new(RowKind::GroupHeader(group.id), 0, 0));
            if !self.group_collapsed(group.id) || !query.is_empty() {
                self.rows.extend(rows);
                if query.is_empty() {
                    self.rows
                        .push(Row::new(RowKind::CreateGroupSession(group.id), 0, 0));
                }
            }
        }
        if query.is_empty() {
            if !heading_added {
                if !self.rows.is_empty() {
                    self.rows.push(Row::new(RowKind::Separator, 0, 0));
                }
                self.rows.push(Row::new(RowKind::GroupsHeader, 0, 0));
            }
            self.rows.push(Row::new(RowKind::CreateGroup, 0, 0));
        }
    }

    pub(super) fn toggle_mark(&mut self) {
        if !self.require_groups() {
            return;
        }
        let Some(key) = self.current_row().and_then(|row| self.session_key(row)) else {
            return;
        };
        if !self.marked.remove(&key) {
            self.marked.insert(key);
        }
        self.notice = format!(
            "{} sessions selected · Space toggles · m assign groups · Esc clears selection",
            self.marked.len()
        );
    }

    fn selected_group(&self) -> Option<GroupId> {
        let row = self.current_row()?;
        if let RowKind::GroupHeader(group)
        | RowKind::CreateGroupSession(group)
        | RowKind::Reconnect {
            section: WorkSection::Group(group),
            ..
        } = row.kind
        {
            return Some(group);
        }
        let key = self.session_key(row)?;
        self.state.groups.group_for(&key.worker, &key.session)
    }

    fn group_cursor(&self) -> usize {
        self.selected_group()
            .and_then(|id| {
                self.state
                    .groups
                    .groups
                    .iter()
                    .position(|group| group.id == id)
            })
            .map_or(0, |index| index + 1)
    }

    pub(super) fn open_group_management(&mut self) {
        if !self.require_groups() {
            return;
        }
        if self.renaming_pending.is_some() {
            self.notice = "Waiting for the previous session request to settle…".into();
            return;
        }
        let mut sessions: Vec<_> = if self.marked.is_empty() {
            self.current_row()
                .and_then(|row| self.session_key(row))
                .into_iter()
                .collect()
        } else {
            self.marked.iter().cloned().collect()
        };
        sessions.sort();
        self.group_dialog = Some(Dialog::Manage {
            cursor: self.group_cursor(),
            sessions,
        });
        self.notice.clear();
    }

    pub(super) fn group_paste(&mut self, value: &str) {
        if let Some(Dialog::Name { text, .. }) = &mut self.group_dialog {
            text.extend(value.chars().filter(|ch| !ch.is_control()));
        }
    }

    pub(super) fn group_key(&mut self, key: KeyEvent) -> Option<Command> {
        let mut dialog = self.group_dialog.take()?;
        if key.code == KeyCode::Esc
            || key.code == KeyCode::BackTab
            || (key.code == KeyCode::Char('c') && key.modifiers.contains(KeyModifiers::CONTROL))
        {
            self.notice.clear();
            return None;
        }
        if let Dialog::Name { text, .. } = &mut dialog
            && key.code == KeyCode::Char('u')
            && key.modifiers.contains(KeyModifiers::CONTROL)
        {
            text.clear();
            self.group_dialog = Some(dialog);
            return None;
        }
        if key
            .modifiers
            .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT)
        {
            self.group_dialog = Some(dialog);
            return None;
        }
        match &mut dialog {
            Dialog::Manage { cursor, sessions } => {
                let count = self.state.groups.groups.len();
                move_choice(cursor, count + 2, key.code);
                let group = cursor
                    .checked_sub(1)
                    .and_then(|index| self.state.groups.groups.get(index));
                match key.code {
                    KeyCode::Char('n') => {
                        dialog = Dialog::Name {
                            id: None,
                            text: String::new(),
                            sessions: std::mem::take(sessions),
                        }
                    }
                    KeyCode::Enter if *cursor == count + 1 => {
                        dialog = Dialog::Name {
                            id: None,
                            text: String::new(),
                            sessions: std::mem::take(sessions),
                        }
                    }
                    KeyCode::Char('r') => {
                        if let Some(group) = group {
                            dialog = Dialog::Name {
                                id: Some(group.id),
                                text: group.name.clone(),
                                sessions: Vec::new(),
                            };
                        }
                    }
                    KeyCode::Char('d') => {
                        if let Some(group) = group {
                            dialog = Dialog::Delete(group.id);
                        }
                    }
                    KeyCode::Enter => {
                        let group = group.map(|group| group.id);
                        if sessions.is_empty() {
                            self.notice = "Select sessions with Space first, or use n / r / d to manage groups.".into();
                        } else if self.persist_group(GroupChange::Assign { sessions, group }) {
                            self.notice = format!(
                                "Assigned {} sessions to {}.",
                                sessions.len(),
                                display(self.group_name(group), 120)
                            );
                            self.marked.clear();
                            self.rebuild();
                            return None;
                        }
                    }
                    _ => {}
                }
            }
            Dialog::Name { id, text, sessions } => match key.code {
                KeyCode::Backspace => {
                    text.pop();
                }
                KeyCode::Enter => {
                    let change = match *id {
                        Some(id) => GroupChange::Rename { id, name: text },
                        None => GroupChange::Create {
                            name: text,
                            sessions,
                        },
                    };
                    if self.persist_group(change) {
                        if id.is_none() {
                            self.marked.clear();
                            if self.view == View::Attention {
                                self.switch_view();
                            }
                            if let Some(group) = self.state.groups.groups.iter().find(|group| {
                                caseless::default_case_fold_str(&group.name)
                                    == caseless::default_case_fold_str(text.trim())
                            }) {
                                self.selection = Selection::Group(group.id);
                            }
                            self.filter.clear();
                        }
                        self.notice = "Group saved.".into();
                        self.rebuild();
                        return None;
                    }
                }
                KeyCode::Char(ch) if !ch.is_control() => text.push(ch),
                _ => {}
            },
            Dialog::Delete(id) => {
                if key.code == KeyCode::Char('y') && self.persist_group(GroupChange::Delete(*id)) {
                    self.notice =
                        "Group deleted. Sessions were not ended; they are now Ungrouped.".into();
                    if matches!(
                        self.selection,
                        Selection::Group(group) | Selection::CreateGroupSession(group) if group == *id
                    ) {
                        self.selection = Selection::CreateGroup;
                    }
                    self.rebuild();
                    return None;
                }
            }
            Dialog::Computer {
                worker,
                group,
                directory,
            } => {
                let mut cursor = worker
                    .as_ref()
                    .and_then(|key| {
                        self.entries
                            .iter()
                            .position(|entry| entry.worker.key == *key)
                    })
                    .unwrap_or(0);
                if move_choice(&mut cursor, self.entries.len(), key.code) {
                    let selected = self
                        .entries
                        .get(cursor)
                        .map(|entry| entry.worker.key.clone());
                    if selected != *worker {
                        directory.clear();
                        *worker = selected;
                    }
                }
                if key.code == KeyCode::Enter {
                    if let Some(entry) = self
                        .entries
                        .iter()
                        .find(|entry| Some(&entry.worker.key) == worker.as_ref())
                    {
                        if entry.status() == Status::Ready {
                            let worker = entry.worker.clone();
                            return self.create_on(worker, std::mem::take(directory), *group);
                        }
                        self.notice = "Computer is not ready. Esc, then select it below and press Enter to connect, or r to rescan.".into();
                    } else {
                        self.notice =
                            "No computer selected. Esc, then a to add a computer or r to rescan."
                                .into();
                    }
                }
            }
        }
        self.group_dialog = Some(dialog);
        None
    }

    pub(super) fn group_screen(&self, row: Row) -> Option<Screen> {
        if let RowKind::Reconnect { count, .. } = row.kind {
            let entry = &self.entries[row.entry];
            let worker = &entry.worker;
            return Some(Screen {
                label: format!("{count} saved session{}", if count == 1 { "" } else { "s" }),
                detail: format!("{} · availability unknown", display(&worker.name, 120)),
                lines: vec![
                    Line::styled(
                        format!(
                            "Computer: {}",
                            display(worker.destination.as_deref().unwrap_or(&worker.name), 200)
                        ),
                        theme::muted(),
                    ),
                    Line::styled("Saved names, not confirmed live sessions.", theme::muted()),
                    Line::styled(
                        if entry.status() == Status::Scanning || self.pending.contains(&worker.key)
                        {
                            "Probing this computer; wait for results."
                        } else if worker.destination.is_some()
                            && matches!(entry.status(), Status::AuthRequired | Status::HostTrust)
                        {
                            "Enter/Tab: sign in and check. Sessions may have ended."
                        } else {
                            "Enter/Tab: retry this computer. Sessions may have ended."
                        },
                        theme::muted(),
                    ),
                    Line::styled(
                        "Session history keeps individual observations.",
                        theme::muted(),
                    ),
                ],
                signal: Signal::Standby,
            });
        }
        let (label, detail, hint) = match row.kind {
            RowKind::Cached(index, _) => {
                let work = &self.continuity.catalog.work[index];
                (
                    display(&work.name, 160),
                    format!("{} · Cached observation", display(&work.host.name, 120)),
                    self.cached_work_action(work).map_or(
                        "Request pending; wait for completion.",
                        super::continuity::PrimaryAction::hint,
                    ),
                )
            }
            RowKind::SessionHistory(count) => (
                format!("Session history ({count})"),
                display(&self.entries[row.entry].worker.name, 160),
                "Enter or click: expand/collapse history.",
            ),
            RowKind::CreateSession => (
                "New session".into(),
                display(&self.entries[row.entry].worker.name, 160),
                "Enter, Tab or n: new session here.",
            ),
            RowKind::CreateGroupSession(group) => (
                "New session".into(),
                format!("Group · {}", display(self.group_name(Some(group)), 160)),
                "Enter, Tab or n: choose a computer.",
            ),
            RowKind::GroupHeader(group) => (
                display(self.group_name(Some(group)), 160),
                "Session group".into(),
                "Enter: expand/collapse · n: new session",
            ),
            RowKind::CreateGroup => (
                "New group".into(),
                "Organize sessions across computers".into(),
                "Enter: name a group. No session is created.",
            ),
            _ => return None,
        };
        Some(Screen {
            label,
            detail,
            lines: vec![Line::styled(hint, theme::muted())],
            signal: Signal::Standby,
        })
    }

    pub(super) fn render_group_row(
        &self,
        row: Row,
        width: usize,
        inactive: bool,
    ) -> Option<ListItem<'static>> {
        let style = if inactive {
            theme::inactive_sidebar()
        } else {
            self.tint.text()
        };
        let fit = super::drawing::fit_name;
        match row.kind {
            RowKind::SessionHistory(count) => Some(ListItem::new(Line::styled(
                fit(
                    &format!(
                        "{} Session history ({count})",
                        if self
                            .expanded_history
                            .contains(&self.entries[row.entry].worker.key)
                        {
                            "▾"
                        } else {
                            "▸"
                        }
                    ),
                    width,
                ),
                style,
            ))),
            RowKind::CreateSession | RowKind::CreateGroupSession(_) | RowKind::CreateGroup => {
                let selected = self
                    .current_row()
                    .is_some_and(|current| current.kind == row.kind && current.entry == row.entry);
                Some(ListItem::new(Line::styled(
                    fit(
                        if row.kind == RowKind::CreateGroup {
                            "+ New group…"
                        } else {
                            "    + New session…"
                        },
                        width,
                    ),
                    if inactive || selected {
                        style
                    } else {
                        self.tint.secondary()
                    },
                )))
            }
            RowKind::GroupsHeader => Some(ListItem::new(Line::styled(
                "Groups",
                if inactive {
                    style
                } else {
                    self.tint.secondary()
                },
            ))),
            RowKind::GroupHeader(group) => Some(ListItem::new(Line::styled(
                format!(
                    "{} {}",
                    if self.group_collapsed(group) && self.filter.is_empty() {
                        "▸"
                    } else {
                        "▾"
                    },
                    fit(self.group_name(Some(group)), width.saturating_sub(2))
                ),
                if inactive { style } else { self.tint.heading() },
            ))),
            RowKind::Reconnect { count, .. } => {
                let worker = &self.entries[row.entry].worker;
                let full = format!("{count} saved session{}", if count == 1 { "" } else { "s" });
                let label = if width
                    >= full.len() + 3 + unicode_width::UnicodeWidthStr::width(worker.name.as_str())
                {
                    full
                } else {
                    format!("{count} saved")
                };
                let room = width.saturating_sub(label.len() + 3);
                Some(ListItem::new(Line::styled(
                    format!("{label} · {}", fit(&worker.name, room)),
                    style,
                )))
            }
            RowKind::GroupSession(_) => {
                let session = self.session(row)?;
                let worker = &self.entries[row.entry].worker;
                let room = width.saturating_sub(12);
                let host_width = room / 2;
                let now = (self.services.now)();
                Some(ListItem::new(Line::from(vec![
                    super::drawing::agent_marker(session, now, self.tint, inactive),
                    Span::styled(
                        if self.row_marked(row) {
                            " + "
                        } else if self.state.is_pinned(&worker.key, &session.name) {
                            " ★ "
                        } else {
                            "   "
                        },
                        style,
                    ),
                    Span::styled(
                        fit(
                            format!("{} {}", session.name, self.work_annotation(row)).trim(),
                            room - host_width,
                        ),
                        style,
                    ),
                    Span::styled(
                        format!(
                            "  {}  {:>4}",
                            fit(&worker.name, host_width),
                            super::drawing::short_age(now, session.output)
                        ),
                        style,
                    ),
                ])))
            }
            _ => None,
        }
    }

    pub(super) fn render_group_dialog(&self, frame: &mut Frame<'_>, area: Rect) {
        let Some(dialog) = &self.group_dialog else {
            return;
        };
        let bordered = area.width >= 3 && area.height >= 3;
        let content_width = area.width.saturating_sub(if bordered { 2 } else { 0 });
        let mut items = Vec::new();
        let (title, hint, cursor) = match dialog {
            Dialog::Manage { cursor, sessions } => {
                items.push(ListItem::new("Ungrouped"));
                items.extend(
                    self.state
                        .groups
                        .groups
                        .iter()
                        .map(|group| ListItem::new(display(&group.name, 160))),
                );
                items.push(ListItem::new("Create group…"));
                (
                    format!("Groups · {} selected", sessions.len()),
                    "↑↓ move · Enter assign · n new · r rename · d delete · Esc back",
                    Some(*cursor),
                )
            }
            Dialog::Computer { worker, group, .. } => {
                items.extend(self.entries.iter().map(|entry| {
                    ListItem::new(format!(
                        "{} · {}",
                        display(&entry.worker.name, 160),
                        entry.status()
                    ))
                }));
                if items.is_empty() {
                    items.push(ListItem::new(
                        "No computers. Esc then a to add or r to rescan.",
                    ));
                }
                (
                    format!(
                        "New session · {} · choose computer",
                        display(self.group_name(*group), 120)
                    ),
                    "↑↓ choose computer · Enter continue · Esc back",
                    self.entries
                        .iter()
                        .position(|entry| Some(&entry.worker.key) == worker.as_ref()),
                )
            }
            Dialog::Name { id, text, .. } => {
                let prefix = if content_width > 7 { "Name: " } else { "" };
                let rendered = display(text, usize::MAX);
                let width = usize::from(content_width).saturating_sub(prefix.len() + 1);
                items.push(ListItem::new(format!(
                    "{prefix}{}▏",
                    suffix(&rendered, width)
                )));
                (
                    if id.is_some() {
                        "Rename group"
                    } else {
                        "Create group"
                    }
                    .into(),
                    "Enter save · Ctrl-U clear · Esc cancel",
                    Some(0),
                )
            }
            Dialog::Delete(id) => {
                items.push(ListItem::new(format!(
                    "Delete {}?",
                    display(self.group_name(Some(*id)), 160)
                )));
                items.push(ListItem::new("Sessions will be Ungrouped, not ended."));
                ("Delete group".into(), "y confirm delete · Esc cancel", None)
            }
        };
        let block = Block::bordered()
            .title(title)
            .border_style(self.tint.border());
        let inner = if bordered {
            let inner = block.inner(area);
            frame.render_widget(block, area);
            inner
        } else {
            area
        };
        let mut lines = Vec::new();
        if !self.state_error.is_empty() {
            lines.push(Line::styled(
                display(&self.state_error, 400),
                theme::warning(),
            ));
        }
        if !self.notice.is_empty() {
            lines.push(Line::styled(display(&self.notice, 400), theme::warning()));
        }
        lines.push(Line::styled(hint, self.tint.accent()));
        let footer_text = Paragraph::new(lines).wrap(Wrap { trim: false });
        let footer_height = footer_text
            .line_count(inner.width)
            .min(usize::from(inner.height.saturating_sub(1))) as u16;
        let body = Rect::new(
            inner.x,
            inner.y,
            inner.width,
            inner.height.saturating_sub(footer_height),
        );
        let footer = Rect::new(inner.x, body.bottom(), inner.width, footer_height);
        let mut state = ListState::default().with_selected(cursor);
        frame.render_stateful_widget(
            List::new(items).highlight_style(self.tint.selected()),
            body,
            &mut state,
        );
        frame.render_widget(footer_text, footer);
    }
}

fn move_choice(cursor: &mut usize, count: usize, code: KeyCode) -> bool {
    match code {
        KeyCode::Up | KeyCode::Char('k') => *cursor = cursor.saturating_sub(1),
        KeyCode::Down | KeyCode::Char('j') => *cursor = (*cursor + 1).min(count.saturating_sub(1)),
        KeyCode::Home => *cursor = 0,
        KeyCode::End => *cursor = count.saturating_sub(1),
        _ => return false,
    }
    true
}
