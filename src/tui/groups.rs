use std::collections::{BTreeMap, HashSet};

use ratatui::Frame;
use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::layout::Rect;
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, List, ListItem, ListState, Paragraph, Wrap};

use super::{
    Command, Entry, GroupChange, GroupId, Picker, Row, RowKind, Selection, SessionKey, StateChange,
    Status, View, WorkSection, Worker,
};
use crate::crt::{Screen, Signal};
use crate::display::display;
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
    CreationGroup {
        cursor: usize,
        target: CreationTarget,
        directory: String,
    },
    Computer {
        worker: Option<String>,
        group: Option<GroupId>,
        directory: String,
    },
}

pub(super) enum CreationTarget {
    ChooseComputer(Option<String>),
    Computer(Worker),
}

impl Picker {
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
        if let RowKind::Unavailable(index) = row.kind {
            return self.unavailable.get(index).cloned();
        }
        let session = self.session(row)?;
        Some(SessionKey {
            worker: self.entries[row.entry].worker.key.clone(),
            session: session.name.clone(),
        })
    }

    pub(super) fn row_marked(&self, row: Row) -> bool {
        if matches!(row.kind, RowKind::Cached(_, _)) {
            return self
                .session_key(row)
                .is_some_and(|key| self.marked.contains(&key));
        }
        if let RowKind::Unavailable(index) = row.kind {
            return self.marked.contains(&self.unavailable[index]);
        }
        self.session(row).is_some_and(|session| {
            self.marked.iter().any(|key| {
                key.worker == self.entries[row.entry].worker.key && key.session == session.name
            })
        })
    }

    pub(super) fn persist_group(&mut self, change: GroupChange<'_>) -> bool {
        if !self.state_writable {
            self.notice =
                "Groups cannot be changed because saved preferences could not be read.".into();
            return false;
        }
        match (self.services.update_state)(StateChange::Groups(change)) {
            Ok(state) => {
                self.state = state;
                self.state_error.clear();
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

    pub(super) fn append_group_rows(&mut self, query: &str) {
        let matches =
            |text: &str| query.is_empty() || caseless::default_case_fold_str(text).contains(query);
        let mut children: BTreeMap<GroupId, Vec<Row>> = BTreeMap::new();
        let mut live = HashSet::new();
        for (i, entry) in self.entries.iter().enumerate() {
            for (j, session) in entry.sessions().iter().enumerate() {
                let Some(group) = self
                    .state
                    .groups
                    .group_for(&entry.worker.key, &session.name)
                else {
                    continue;
                };
                live.insert((entry.worker.key.as_str(), session.name.as_str()));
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
        for (index, work) in self.continuity.catalog.work.iter().enumerate() {
            if !self.work_is_cached(work) {
                continue;
            }
            live.insert((work.host.key.as_str(), work.name.as_str()));
            let Some(group) = self.state.groups.group_for(&work.host.key, &work.name) else {
                continue;
            };
            if matches(self.group_name(Some(group)))
                || matches(&work.name)
                || matches(&work.host.name)
                || matches(&work.host.key)
                || work.host.destination.as_deref().is_some_and(matches)
            {
                children.entry(group).or_default().push(Row::new(
                    RowKind::Cached(index, WorkSection::Group(group)),
                    usize::MAX,
                    0,
                ));
            }
        }
        self.unavailable.clear();
        for (worker, sessions) in &self.state.groups.memberships {
            if !self.host_in_scope(
                &self
                    .entries
                    .iter()
                    .find(|entry| entry.worker.key == *worker)
                    .map(|entry| entry.worker.clone())
                    .unwrap_or(crate::workers::Worker {
                        key: worker.clone(),
                        name: worker.clone(),
                        destination: Some(worker.clone()),
                        online: None,
                    }),
            ) {
                continue;
            }
            let entry = self
                .entries
                .iter()
                .find(|entry| entry.worker.key == *worker);
            if entry.is_some_and(|entry| entry.status() == Status::Ready) {
                continue;
            }
            for (session, group) in sessions {
                if live.contains(&(worker.as_str(), session.as_str())) {
                    continue;
                }
                if !matches(self.group_name(Some(*group)))
                    && !matches(session)
                    && !matches(worker)
                    && !entry.is_some_and(|entry| {
                        matches(&entry.worker.name)
                            || entry.worker.destination.as_deref().is_some_and(matches)
                    })
                {
                    continue;
                }
                let index = self.unavailable.len();
                self.unavailable.push(SessionKey {
                    worker: worker.clone(),
                    session: session.clone(),
                });
                children.entry(*group).or_default().push(Row::new(
                    RowKind::Unavailable(index),
                    0,
                    0,
                ));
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
        if let RowKind::GroupHeader(group) = row.kind {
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

    pub(super) fn start_group_creation(&mut self) {
        let row = self.current_row();
        let entry = row
            .and_then(|row| self.row_entry(row))
            .or_else(|| self.entries.first());
        let target = match (row, entry) {
            (
                Some(Row {
                    kind: RowKind::CreateSession,
                    ..
                }),
                Some(entry),
            ) => CreationTarget::Computer(entry.worker.clone()),
            _ => CreationTarget::ChooseComputer(entry.map(|entry| entry.worker.key.clone())),
        };
        let directory = row
            .and_then(|row| self.session(row))
            .map_or_else(String::new, |session| session.path.clone());
        self.group_dialog = Some(Dialog::CreationGroup {
            cursor: self.group_cursor(),
            target,
            directory,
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
                    if self.selection == Selection::Group(*id) {
                        self.selection = Selection::CreateGroup;
                    }
                    self.rebuild();
                    return None;
                }
            }
            Dialog::CreationGroup {
                cursor,
                target,
                directory,
            } => {
                move_choice(cursor, self.state.groups.groups.len() + 1, key.code);
                if key.code == KeyCode::Enter {
                    let group = cursor
                        .checked_sub(1)
                        .and_then(|index| self.state.groups.groups.get(index))
                        .map(|group| group.id);
                    match target {
                        CreationTarget::ChooseComputer(worker) => {
                            dialog = Dialog::Computer {
                                worker: worker.take(),
                                group,
                                directory: std::mem::take(directory),
                            };
                        }
                        CreationTarget::Computer(worker) => {
                            self.creation_group = Some(group);
                            return self.create_on(worker.clone(), std::mem::take(directory));
                        }
                    }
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
                            self.creation_group = Some(*group);
                            return self.create_on(worker, std::mem::take(directory));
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
        let (label, detail, hint) = match row.kind {
            RowKind::Cached(index, _) => {
                let work = &self.continuity.catalog.work[index];
                (
                    display(&work.name, 160),
                    format!("{} · Cached observation", display(&work.host.name, 120)),
                    "i details · w Resume · r refresh. Cached work never authorizes a restart.",
                )
            }
            RowKind::CreateSession => (
                "Create session".into(),
                display(&self.entries[row.entry].worker.name, 160),
                "Enter, Tab, or n to create a session on this computer.",
            ),
            RowKind::GroupHeader(group) => (
                display(self.group_name(Some(group)), 160),
                "Session group".into(),
                "Enter collapse/expand · n new session (choose computer) · m manage groups",
            ),
            RowKind::CreateGroup => (
                "Create new group".into(),
                "Organize sessions across computers".into(),
                "Enter to name a group. No session will be created or attached. Computers remain available below.",
            ),
            RowKind::Unavailable(index) => {
                let key = &self.unavailable[index];
                (
                    display(&key.session, 160),
                    self.unavailable_detail(key),
                    "Membership is saved. r rescan · m move group. Select its computer below to connect. This row cannot attach.",
                )
            }
            _ => return None,
        };
        Some(Screen {
            label,
            detail,
            lines: vec![Line::styled(hint, theme::muted())],
            signal: Signal::Standby,
        })
    }

    fn unavailable_detail(&self, key: &SessionKey) -> String {
        match self
            .entries
            .iter()
            .find(|entry| entry.worker.key == key.worker)
        {
            Some(entry) => format!("{} · {}", display(&entry.worker.name, 120), entry.status()),
            None => format!("{} · computer unavailable", display(&key.worker, 120)),
        }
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
            RowKind::CreateSession => Some(ListItem::new(Line::styled(
                fit("Create session…", width),
                style,
            ))),
            RowKind::GroupsHeader => Some(ListItem::new(Line::styled(
                "Groups",
                if inactive {
                    style
                } else {
                    self.tint.secondary()
                },
            ))),
            RowKind::CreateGroup => Some(ListItem::new(Line::styled(
                fit("Create new group…", width),
                style,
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
            RowKind::Unavailable(index) => {
                let key = &self.unavailable[index];
                let host = self
                    .entries
                    .iter()
                    .find(|entry| entry.worker.key == key.worker)
                    .map_or(key.worker.as_str(), |entry| entry.worker.name.as_str());
                let room = width.saturating_sub(19);
                Some(ListItem::new(Line::styled(
                    format!(
                        "{} ? {} · {} unavailable",
                        if self.row_marked(row) { "+" } else { " " },
                        fit(&key.session, room / 2),
                        fit(host, room - room / 2)
                    ),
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
            Dialog::CreationGroup { cursor, target, .. } => {
                items.push(ListItem::new("Ungrouped"));
                items.extend(
                    self.state
                        .groups
                        .groups
                        .iter()
                        .map(|group| ListItem::new(display(&group.name, 160))),
                );
                (
                    "New session · choose group".into(),
                    match target {
                        CreationTarget::ChooseComputer(_) => {
                            "↑↓ choose group · Enter choose computer · Esc back"
                        }
                        CreationTarget::Computer(_) => {
                            "↑↓ choose group · Enter continue · Esc back"
                        }
                    },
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
                items.push(ListItem::new(format!("Name: {}▏", display(text, 200))));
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
        let inner = if area.width >= 3 && area.height >= 3 {
            let inner = block.inner(area);
            frame.render_widget(block, area);
            inner
        } else {
            area
        };
        let footer_height = inner.height.saturating_sub(1).min(3);
        let body = Rect::new(
            inner.x,
            inner.y,
            inner.width,
            inner.height.saturating_sub(footer_height),
        );
        let footer = Rect::new(inner.x, body.bottom(), inner.width, footer_height);
        let mut state = ListState::default().with_selected(cursor);
        frame.render_stateful_widget(
            List::new(items)
                .highlight_symbol("❯ ")
                .highlight_style(self.tint.selected()),
            body,
            &mut state,
        );
        let mut lines = vec![Line::styled(hint, self.tint.accent())];
        if !self.state_error.is_empty() {
            lines.push(Line::styled(
                display(&self.state_error, 400),
                theme::warning(),
            ));
        }
        if !self.notice.is_empty() {
            lines.push(Line::styled(display(&self.notice, 400), theme::warning()));
        }
        frame.render_widget(Paragraph::new(lines).wrap(Wrap { trim: false }), footer);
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
