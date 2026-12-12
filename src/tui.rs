//! Progressive session picker with an embedded SSH/tmux client.
//! The selector remains available while the client runs in its own PTY.

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, mpsc};
use std::time::{Duration, Instant};

use ratatui::crossterm::event::{KeyEvent, MouseEvent};
use ratatui::layout::Rect;
use ratatui::widgets::ListState;

use crate::app::{AttachOutcome, Choice, CreateError, Inventory, RenameError, Status};
use crate::cancel::Cancel;
use crate::display::display;
use crate::embedded::EmbeddedTerminal;
use crate::exit_codes;
use crate::groups::{Change as GroupChange, GroupId, SessionKey};
use crate::session_form::SessionForm;
use crate::state::{State, StateChange};
use crate::theme::Tint;
use crate::tmux::{AgentState, AgentStatusRow, NewSession, Session};
use crate::workers::Worker;

mod attention;
mod computers;
mod confirmation;
mod continuity;
mod drawing;
mod groups;
mod help;
mod input;
mod layout;
mod rename;
mod reporting_setup;
mod retry;
mod runtime;
mod shell;
mod workspaces;

pub use runtime::run_picker;

#[cfg(test)]
mod tests;

use attention::View;
use confirmation::EndConfirmation;
use shell::ShellTerminal;

const SPINNER: [&str; 10] = ["⠋", "⠙", "⠹", "⠸", "⠼", "⠴", "⠦", "⠧", "⠇", "⠏"];
/// A selection must rest this long before its preview is fetched.
const PREVIEW_DEBOUNCE: Duration = Duration::from_millis(250);
/// A visible preview older than this is refetched while it stays selected.
const PREVIEW_REFRESH: Duration = Duration::from_secs(1);
const STATUS_REFRESH: Duration = Duration::from_secs(5);
/// How long the preview shows static after the selection changes.
const SELECTION_STATIC: Duration = Duration::from_millis(150);

type Discover =
    Arc<dyn Fn(&Cancel) -> Result<crate::workers::DiscoveryReport, String> + Send + Sync>;
type Scan = Arc<dyn Fn(&Cancel, Vec<Worker>) -> mpsc::Receiver<Inventory> + Send + Sync>;
type Preview = Arc<
    dyn Fn(&Cancel, &Worker, &Session) -> Result<crate::tmux::Preview, (Status, String)>
        + Send
        + Sync,
>;
type AgentStatuses =
    Arc<dyn Fn(&Cancel, &Worker) -> Result<Vec<AgentStatusRow>, String> + Send + Sync>;
type SaveMapping = Box<dyn FnMut(&str, &str, &str) -> Result<(), String>>;
type AddMapping = Box<dyn FnMut(&str, &str) -> Result<(), String>>;
type UpdateState = Box<dyn FnMut(StateChange<'_>) -> Result<State, String>>;

type ResolveUser = Arc<dyn Fn(&Cancel, &str) -> Result<String, String> + Send + Sync>;
type ReportingSetup = Arc<
    dyn Fn(&Cancel, &Worker, Option<&str>) -> Result<crate::reporting::Response, String>
        + Send
        + Sync,
>;

/// Discovery, access checks and persistence, injected for model tests.
struct Services {
    discover: Discover,
    scan: Scan,
    preview: Preview,
    agent_status: AgentStatuses,
    reporting_setup: ReportingSetup,
    resolve_user: ResolveUser,
    sharing_active: Box<dyn Fn(&str) -> bool>,
    save_mapping: SaveMapping,
    add_mapping: AddMapping,
    add_computer_unavailable: Option<&'static str>,
    update_state: UpdateState,
    /// Unix seconds, for activity ages.
    now: Box<dyn Fn() -> i64>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum WorkSection {
    Computer,
    Pinned,
    Group(GroupId),
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum RowKind {
    PinnedHeader,
    Separator,
    ComputersHeader,
    OtherHeader,
    ManageHidden,
    Pinned,
    /// A computer's heading above its sessions.
    ComputerHeading,
    GroupsHeader,
    GroupHeader(GroupId),
    GroupSession(GroupId),
    CreateGroup,
    CreateSession,
    CreateGroupSession(GroupId),
    Reconnect {
        count: usize,
        section: WorkSection,
    },
    SessionHistory(usize),
    OrganizedSessions(usize),
    Cached(usize, WorkSection),
    Session,
    Computer,
    AttentionSession,
    ErrorsHeader,
    AttentionEmpty,
    CoverageHeader,
    NeedsInputHeader,
}

#[derive(Clone, Copy)]
struct Row {
    kind: RowKind,
    entry: usize,
    session: usize,
    shortcut: Option<u8>,
    nested: bool,
}

impl Row {
    fn new(kind: RowKind, entry: usize, session: usize) -> Self {
        Self {
            kind,
            entry,
            session,
            shortcut: None,
            nested: false,
        }
    }
}

/// The selection by identity, so it survives row rebuilds.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
enum Selection {
    #[default]
    None,
    Computer(String),
    OtherComputers,
    ManageHidden,
    SessionHistory(String),
    OrganizedSessions(String),
    Group(GroupId),
    Grouped {
        group: GroupId,
        key: SessionKey,
    },
    Pinned(SessionKey),
    Reconnect {
        host: crate::state::WorkspaceHost,
        section: WorkSection,
    },
    CreateGroup,
    CreateSession(String),
    CreateGroupSession(GroupId),
    Cached(
        crate::state::WorkspaceHost,
        crate::continuity::WorkId,
        WorkSection,
    ),
    Attention(attention::Identity),
    Session {
        worker: String,
        session: String,
    },
}

struct Entry {
    worker: Worker,
    inventory: Option<Inventory>,
}

impl Entry {
    fn update_inventory(&mut self, mut inventory: Inventory, reorder: bool) {
        if reorder || self.inventory.is_none() {
            // Only waiting calls for attention ahead of activity, not failed agents.
            inventory.sessions.sort_by_key(|session| {
                (
                    !reorder
                        || !session
                            .agent
                            .is_some_and(|agent| agent.state == AgentState::Waiting),
                    std::cmp::Reverse(session.activity),
                )
            });
        } else {
            let positions: HashMap<&str, usize> = self
                .sessions()
                .iter()
                .enumerate()
                .map(|(index, session)| (session.id.as_str(), index))
                .collect();
            // Existing sessions keep their places; new sessions append newest first.
            inventory.sessions.sort_by_key(|session| {
                (
                    positions
                        .get(session.id.as_str())
                        .copied()
                        .unwrap_or(usize::MAX),
                    std::cmp::Reverse(session.activity),
                )
            });
        }
        self.inventory = Some(inventory);
    }

    fn status(&self) -> Status {
        self.inventory
            .as_ref()
            .map_or(Status::Scanning, |inventory| inventory.status)
    }

    fn sessions(&self) -> &[Session] {
        match &self.inventory {
            Some(inventory) if inventory.status == Status::Ready => &inventory.sessions,
            _ => &[],
        }
    }

    /// A remote failure the user can fix from Delux: set the user or trust the key.
    fn needs_setup(&self) -> bool {
        self.worker.destination.is_some()
            && matches!(self.status(), Status::AuthRequired | Status::HostTrust)
    }

    /// Sessions first, then fixable computers, probing, empty, failed, and offline.
    fn rank(&self) -> u8 {
        match self.status() {
            _ if !self.sessions().is_empty() => 0,
            _ if self.worker.online == Some(false) => 5,
            _ if self.needs_setup() => 1,
            Status::Scanning => 2,
            Status::Ready => 3,
            _ => 4,
        }
    }
}

struct PreviewEntry {
    fetched: Instant,
    /// The captured session; a replacement may reuse its tmux ID.
    session: Session,
    result: Result<String, String>,
}

/// Preview cache key: worker key and session ID.
type PreviewKey = (String, String);

struct ActiveTerminal {
    worker: Worker,
    session: Option<Session>,
    started: Instant,
    terminal: EmbeddedTerminal,
    // Fields drop in declaration order: release the master only after the client.
    attachment: crate::ssh_mux::AttachmentGuard,
}

impl ActiveTerminal {
    fn matches(&self, worker: &Worker, session: Option<&Session>) -> bool {
        self.worker.key == worker.key
            && self.worker.destination == worker.destination
            && match (&self.session, session) {
                (Some(active), Some(selected)) => same_session(active, selected),
                (None, None) => true,
                _ => false,
            }
    }
}

/// Whether two listings name the same session lifetime, not merely the same ID.
fn same_session(a: &Session, b: &Session) -> bool {
    a.id == b.id
        && a.created == b.created
        && a.server_pid == b.server_pid
        && a.server_start == b.server_start
        && a.socket_path == b.socket_path
}

struct UserInput {
    key: String,
    name: String,
    destination: String,
    text: String,
    connect: bool,
    ssh_user: Option<String>,
    lookup: Option<Cancel>,
}

impl UserInput {
    fn stop_lookup(&mut self) {
        if let Some(cancel) = self.lookup.take() {
            cancel.cancel();
        }
    }
}

impl Drop for UserInput {
    fn drop(&mut self) {
        self.stop_lookup();
    }
}

enum Message {
    Workspace {
        epoch: u64,
        worker: Worker,
        action: crate::workspaces::Action,
        result: Result<crate::workspaces::Reply, String>,
    },
    WorkspaceOpened {
        worker: Worker,
        identity: crate::workspaces::Identity,
        inventory: Inventory,
    },
    LaunchersFound {
        epoch: u64,
        worker: Worker,
        result: Result<crate::launcher::InstalledLaunchers, String>,
    },
    DirectoryCompleted {
        epoch: u64,
        worker: Worker,
        path: String,
        result: Result<crate::directory_completion::DirectoryCompletion, String>,
    },
    ReportingSetup {
        epoch: u64,
        worker: Worker,
        result: Result<crate::reporting::Response, String>,
    },
    SshUser {
        worker: Worker,
        cancel: Cancel,
        result: Result<String, String>,
    },
    Discovered {
        generation: u64,
        result: Result<crate::workers::DiscoveryReport, String>,
    },
    Inventory {
        generation: u64,
        inventory: Option<Inventory>,
    },
    AgentStatuses {
        generation: u64,
        results: Vec<(Worker, Result<Vec<AgentStatusRow>, String>)>,
    },
    Preview {
        generation: u64,
        destination: Option<String>,
        key: PreviewKey,
        session: Session,
        result: Result<crate::tmux::Preview, (Status, String)>,
    },
    Created {
        worker: Worker,
        result: Result<(Session, Vec<Session>), CreateError>,
    },
    Ended {
        worker: Worker,
        session: Session,
        result: Result<(), (Status, String)>,
    },
    Renamed {
        worker: Worker,
        session: Session,
        result: Result<(Session, Vec<Session>), RenameError>,
    },
    Attached(Result<AttachOutcome, String>),
    Checked(Inventory),
    Spinner,
    Tick(Instant),
    Key(KeyEvent),
    Mouse(MouseEvent),
    Paste(String),
}

enum Command {
    Workspace {
        epoch: u64,
        worker: Worker,
        action: crate::workspaces::Action,
        cancel: Cancel,
    },
    OpenWorkspace {
        worker: Worker,
        identity: crate::workspaces::Identity,
        cancel: Cancel,
    },
    InspectLaunchers {
        epoch: u64,
        worker: Worker,
        cancel: Cancel,
    },
    CompleteDirectory {
        epoch: u64,
        worker: Worker,
        path: String,
        cancel: Cancel,
    },
    ReportingSetup {
        epoch: u64,
        cancel: Cancel,
        workers: Vec<Worker>,
        token: Option<String>,
    },
    ResolveUser {
        worker: Worker,
        cancel: Cancel,
    },
    Discover {
        generation: u64,
        cancel: Cancel,
    },
    Scan {
        generation: u64,
        cancel: Cancel,
        workers: Vec<Worker>,
    },
    AgentStatuses {
        generation: u64,
        cancel: Cancel,
        workers: Vec<Worker>,
    },
    Preview {
        worker: Worker,
        session: Session,
        cancel: Cancel,
    },
    Create {
        worker: Worker,
        request: NewSession,
        record_omp: bool,
        cancel: Cancel,
    },
    End {
        worker: Worker,
        session: Session,
        cancel: Cancel,
    },
    Rename {
        worker: Worker,
        session: Session,
        name: String,
        cancel: Cancel,
    },
    Launch(Choice),
}

struct Picker {
    cancel: Cancel,
    services: Services,
    generation: u64,
    scan_cancel: Option<Cancel>,
    scanning: bool,
    probe_policy: retry::ProbePolicy,
    computer_ui: computers::ComputerUi,
    reorder_on_scan: bool,
    status_inflight: Option<u64>,
    status_cancel: Option<Cancel>,
    status_refreshed: Option<Instant>,
    pending: HashSet<String>,
    frame: usize,
    entries: Vec<Entry>,
    warning: String,
    notice: String,
    show_scroll_hint: bool,
    filter: String,
    view: View,
    other_selection: Selection,
    other_filter: String,
    attention_order: Vec<attention::Identity>,
    errors_expanded: bool,
    attention_waiting: usize,
    checks_expanded: bool,
    expanded_history: HashSet<String>,
    status_errors: HashMap<String, String>,
    status_pending: HashSet<String>,
    view_area: Rect,
    setup_area: Rect,
    setup_epoch: u64,
    reporting_setup: Option<reporting_setup::Setup>,
    workspace_ui: workspaces::WorkspaceUi,
    continuity: continuity::ContinuityUi,
    help: Option<help::Help>,
    filtering: bool,
    input: Option<UserInput>,
    creation: Option<SessionForm>,
    creation_group: Option<Option<GroupId>>,
    group_dialog: Option<groups::Dialog>,
    marked: HashSet<SessionKey>,
    creation_pending: Option<Cancel>,
    directory_completion_epoch: u64,
    directory_completion_pending: Option<Cancel>,
    launcher_lookup_epoch: u64,
    launcher_lookup_pending: Option<Cancel>,
    ending: Option<EndConfirmation>,
    ending_pending: Option<Cancel>,
    renaming: Option<rename::RenameDialog>,
    renaming_pending: Option<Cancel>,
    add_input: Option<String>,
    select_added: Option<String>,
    rows: Vec<Row>,
    cursor: Option<usize>,
    list_state: ListState,
    list_height: u16,
    list_area: Rect,
    selection: Selection,
    state: State,
    state_error: String,
    state_writable: bool,
    previews: HashMap<PreviewKey, PreviewEntry>,
    preview_inflight: Option<(PreviewKey, Cancel)>,
    preview_target: Option<(PreviewKey, Instant)>,
    preview_visible: bool,
    active: Option<ActiveTerminal>,
    shell: Option<ShellTerminal>,
    parked_shells: Vec<ShellTerminal>,
    shell_focused: bool,
    shell_visible: bool,
    shell_area: Rect,
    shell_action_area: Rect,
    shell_close_area: Rect,
    shell_error: Option<String>,
    terminal_focused: bool,
    terminal_expanded: bool,
    expanded_focus: (bool, bool),
    terminal_visible: bool,
    terminal_area: Rect,
    terminal_error: Option<String>,
    clock: Option<Instant>,
    tint: Tint,
    /// The selection the preview last tuned to; a change shows static.
    screen_selection: Selection,
    static_until: Option<Instant>,
    static_seed: u64,
    quit: bool,
    code: i32,
    error: Option<String>,
}

impl Picker {
    fn new(cancel: Cancel, services: Services, state: Result<State, String>) -> Self {
        let state_writable = state.is_ok();
        let (state, state_error) = match state {
            Ok(state) => {
                let error = state.storage_errors.join("\n");
                (state, error)
            }
            Err(error) => (State::default(), error),
        };
        Self {
            cancel: cancel.child(),
            services,
            generation: 0,
            scan_cancel: None,
            scanning: false,
            reorder_on_scan: false,
            probe_policy: retry::ProbePolicy::default(),
            computer_ui: computers::ComputerUi::default(),
            pending: HashSet::new(),
            status_inflight: None,
            status_cancel: None,
            status_refreshed: None,
            frame: 0,
            entries: Vec::new(),
            warning: String::new(),
            notice: String::new(),
            show_scroll_hint: false,
            filter: String::new(),
            view: View::Browse,
            other_selection: Selection::None,
            other_filter: String::new(),
            attention_order: Vec::new(),
            errors_expanded: false,
            attention_waiting: 0,
            checks_expanded: false,
            expanded_history: HashSet::new(),
            status_errors: HashMap::new(),
            status_pending: HashSet::new(),
            view_area: Rect::default(),
            setup_area: Rect::default(),
            setup_epoch: 0,
            reporting_setup: None,
            workspace_ui: workspaces::WorkspaceUi::default(),
            continuity: continuity::ContinuityUi::default(),
            help: None,
            filtering: false,
            input: None,
            creation: None,
            creation_group: None,
            group_dialog: None,
            marked: HashSet::new(),
            creation_pending: None,
            directory_completion_epoch: 0,
            directory_completion_pending: None,
            launcher_lookup_epoch: 0,
            launcher_lookup_pending: None,
            ending: None,
            ending_pending: None,
            renaming: None,
            renaming_pending: None,
            add_input: None,
            select_added: None,
            rows: Vec::new(),
            cursor: None,
            list_state: ListState::default(),
            list_height: 0,
            list_area: Rect::default(),
            selection: Selection::None,
            state,
            state_error,
            state_writable,
            previews: HashMap::new(),
            preview_inflight: None,
            preview_target: None,
            preview_visible: false,
            active: None,
            shell: None,
            parked_shells: Vec::new(),
            shell_focused: false,
            shell_visible: false,
            shell_area: Rect::default(),
            shell_action_area: Rect::default(),
            shell_close_area: Rect::default(),
            shell_error: None,
            terminal_focused: false,
            terminal_expanded: false,
            expanded_focus: (false, false),
            terminal_visible: false,
            terminal_area: Rect::default(),
            terminal_error: None,
            clock: None,
            tint: Tint::default(),
            screen_selection: Selection::None,
            static_until: None,
            static_seed: 0,
            quit: false,
            code: 0,
            error: None,
        }
    }

    fn rescan(&mut self, reorder: bool) -> Command {
        if let Some(cancel) = self.scan_cancel.take() {
            cancel.cancel();
        }
        if let Some((_, cancel)) = self.preview_inflight.take() {
            cancel.cancel();
        }
        if let Some(cancel) = self.status_cancel.take() {
            cancel.cancel();
        }
        self.preview_target = None;
        let cancel = self.cancel.child();
        self.scan_cancel = Some(cancel.clone());
        self.generation += 1;
        self.status_pending.clear();
        self.status_inflight = None;
        self.pending.clear();
        self.scanning = true;
        self.reorder_on_scan = reorder;
        Command::Discover {
            generation: self.generation,
            cancel,
        }
    }

    fn quit(&mut self) {
        self.cancel.cancel();
        self.quit = true;
    }

    fn update(&mut self, message: Message) -> Option<Command> {
        match message {
            Message::Workspace {
                epoch,
                worker,
                action,
                result,
            } => {
                return self.workspace_result(epoch, worker, action, result);
            }
            Message::WorkspaceOpened {
                worker,
                identity,
                inventory,
            } => {
                return self.workspace_opened(worker, identity, inventory);
            }
            Message::LaunchersFound {
                epoch,
                worker,
                result,
            } => {
                if epoch != self.launcher_lookup_epoch {
                    return None;
                }
                let pending = self.launcher_lookup_pending.take()?;
                if pending.is_cancelled() {
                    return None;
                }
                let form = self.creation.as_mut()?;
                if form.worker.key != worker.key || form.worker.destination != worker.destination {
                    return None;
                }
                let unchanged = self.entries.iter().any(|entry| {
                    entry.worker.key == worker.key
                        && entry.worker.destination == worker.destination
                        && entry.status() == Status::Ready
                });
                form.set_available_launchers(if unchanged {
                    result
                } else {
                    Err("Computer changed or is no longer ready. Reopen New session after reconnecting.".into())
                });
            }
            Message::DirectoryCompleted {
                epoch,
                worker,
                path,
                result,
            } => {
                if epoch != self.directory_completion_epoch {
                    return None;
                }
                let pending = self.directory_completion_pending.take()?;
                if pending.is_cancelled() {
                    return None;
                }
                let form = self.creation.as_mut()?;
                if form.worker.key != worker.key || form.worker.destination != worker.destination {
                    return None;
                }
                let unchanged = self.entries.iter().any(|entry| {
                    entry.worker.key == worker.key
                        && entry.worker.destination == worker.destination
                        && entry.status() == Status::Ready
                });
                form.complete_directory(
                    &path,
                    if unchanged {
                        result
                    } else {
                        Err("Computer changed or is no longer ready. Check the connection and try again.".into())
                    },
                );
            }
            Message::ReportingSetup {
                epoch,
                worker,
                result,
            } => {
                self.reporting_result(epoch, worker, result);
            }
            Message::SshUser {
                worker,
                cancel,
                result,
            } => {
                if cancel.is_cancelled() {
                    return None;
                }
                let input = self.input.as_mut()?;
                if input.lookup.is_none()
                    || input.key != worker.key
                    || Some(&input.destination) != worker.destination.as_ref()
                {
                    return None;
                }
                input.lookup = None;
                match result {
                    Ok(user) => {
                        input.text = user.clone();
                        input.ssh_user = Some(user);
                        self.notice.clear();
                    }
                    Err(error) => {
                        self.notice = format!(
                            "{} Enter the remote username manually.",
                            display(&error, 300),
                        );
                    }
                }
            }
            Message::Discovered { generation, result } => {
                if generation != self.generation {
                    return None;
                }
                let report = match result {
                    Ok(report) => report,
                    Err(error) => {
                        self.forget_discovery_requests();
                        self.warning = error;
                        self.continuity.scope_valid = false;
                        self.continuity.probe_targets.clear();
                        self.scanning = false;
                        self.pending.clear();
                        for entry in &mut self.entries {
                            entry.inventory = Some(Inventory {
                                worker: entry.worker.clone(),
                                sessions: Vec::new(),
                                status: Status::ProbeFailed,
                                detail: "Discovery unavailable; reconnect to check this computer."
                                    .into(),
                            });
                        }
                        self.rebuild();
                        return None;
                    }
                };
                self.warning = report.warning();
                if self.continuity.scope != report.scope {
                    self.notice.clear();
                }
                self.continuity.scope_initialized = true;
                self.continuity.scope_valid = true;
                self.continuity.scope = report.scope;
                self.continuity.diagnostics = report.diagnostics;
                let mut workers = report.workers;
                self.remember_computers(&mut workers);
                for worker in &workers {
                    if self.continuity.scope.explicitly_added(worker) {
                        self.mark_computer_used(worker);
                    }
                }
                let mut discovered: HashMap<&str, &Worker> = workers
                    .iter()
                    .map(|worker| (worker.key.as_str(), worker))
                    .collect();
                let remembered: Vec<_> = self
                    .continuity
                    .catalog
                    .hosts
                    .iter()
                    .filter(|known| {
                        self.host_in_scope(&known.host.worker())
                            && !workers.iter().any(|worker| worker.key == known.host.key)
                    })
                    .map(|known| &known.host)
                    .collect();
                self.entries.retain_mut(|entry| {
                    let Some(worker) = discovered.remove(entry.worker.key.as_str()) else {
                        if !remembered.iter().any(|host| host.matches(&entry.worker)) {
                            return false;
                        }
                        self.status_errors.remove(&entry.worker.key);
                        entry.inventory = Some(Inventory {
                            worker: entry.worker.clone(),
                            sessions: Vec::new(),
                            status: Status::ProbeFailed,
                            detail: "Remembered computer; current discovery has not accepted this route. Availability is unknown.".into(),
                        });
                        return true;
                    };
                    if entry.worker.destination != worker.destination {
                        self.status_errors.remove(&entry.worker.key);
                        entry.inventory = Some(Inventory {
                            worker: worker.clone(),
                            sessions: Vec::new(),
                            status: Status::NotChecked,
                            detail: "Connection route changed. Open this computer to check it.".into(),
                        });
                    }
                    entry.worker = worker.clone();
                    true
                });
                self.entries.extend(
                    workers
                        .iter()
                        .filter(|worker| discovered.contains_key(worker.key.as_str()))
                        .map(|worker| Entry {
                            worker: worker.clone(),
                            inventory: Some(Inventory {
                                worker: worker.clone(),
                                sessions: Vec::new(),
                                status: Status::NotChecked,
                                detail: "Not checked. Open this computer to check for sessions."
                                    .into(),
                            }),
                        }),
                );
                for known in &self.continuity.catalog.hosts {
                    let worker = known.host.worker();
                    if self.host_in_scope(&worker)
                        && !self
                            .entries
                            .iter()
                            .any(|entry| entry.worker.key == worker.key)
                    {
                        self.entries.push(Entry {
                            inventory: Some(Inventory {
                                worker: worker.clone(),
                                sessions: Vec::new(),
                                status: Status::ProbeFailed,
                                detail: "Remembered computer; current discovery has not accepted this route. Availability is unknown.".into(),
                            }),
                            worker,
                        });
                    }
                }
                if let Some(destination) = self.select_added.take() {
                    if self.view == View::Attention {
                        self.switch_view();
                    }
                    if let Some(entry) = self.entries.iter().find(|entry| {
                        entry.worker.destination.as_deref() == Some(destination.as_str())
                    }) {
                        let worker = entry.worker.clone();
                        self.mark_computer_used(&worker);
                        self.selection = Selection::Computer(worker.key);
                        self.filter.clear();
                        self.filtering = false;
                    } else {
                        self.notice = format!(
                            "Saved {} in cli.json, but discovery excluded it; check configured ignore entries.",
                            display(&destination, 200),
                        );
                    }
                }
                self.prepare_discovery_probes(&mut workers);
                self.rebuild();
                if workers.is_empty() {
                    self.scanning = false;
                    self.reorder_on_scan = false;
                } else if let Some(cancel) = &self.scan_cancel {
                    return Some(Command::Scan {
                        generation,
                        cancel: cancel.clone(),
                        workers,
                    });
                }
            }
            Message::Inventory {
                generation,
                inventory,
            } => {
                if generation != self.generation {
                    return None;
                }
                let Some(inventory) = inventory else {
                    for index in 0..self.entries.len() {
                        if self.pending.contains(&self.entries[index].worker.key) {
                            let inventory = Inventory {
                                worker: self.entries[index].worker.clone(),
                                sessions: Vec::new(),
                                status: Status::ProbeFailed,
                                detail: "No inventory received from the completed check.".into(),
                            };
                            self.record_probe_result(&inventory);
                            self.entries[index].inventory = Some(inventory);
                        }
                    }
                    self.scanning = false;
                    self.reorder_on_scan = false;
                    self.pending.clear();
                    self.rebuild();
                    return None;
                };
                if !self
                    .continuity
                    .probe_targets
                    .iter()
                    .any(|host| host.matches(&inventory.worker))
                {
                    return None;
                }
                if inventory.status == Status::Ready && self.pending.contains(&inventory.worker.key)
                {
                    self.observe_work(&inventory.worker, &inventory.sessions);
                }
                if self.pending.remove(&inventory.worker.key)
                    && let Some(index) = self.entries.iter().position(|entry| {
                        entry.worker.key == inventory.worker.key
                            && entry.worker.destination == inventory.worker.destination
                    })
                {
                    self.reconcile_shells(&inventory);
                    self.record_probe_result(&inventory);
                    self.status_errors.remove(&inventory.worker.key);
                    self.entries[index].update_inventory(inventory, self.reorder_on_scan);
                }
                if self.reorder_on_scan {
                    self.entries.sort_by_key(Entry::rank);
                }
                self.rebuild();
            }
            Message::AgentStatuses {
                generation,
                results,
            } => {
                if self.status_inflight == Some(generation) {
                    self.status_inflight = None;
                }
                if generation != self.generation || self.quit {
                    return None;
                }
                for (worker, result) in results {
                    self.status_pending.remove(&worker.key);
                    let Some(inventory) = self
                        .entries
                        .iter_mut()
                        .find(|entry| {
                            entry.worker.key == worker.key
                                && entry.worker.destination == worker.destination
                        })
                        .and_then(|entry| entry.inventory.as_mut())
                        .filter(|inventory| inventory.status == Status::Ready)
                    else {
                        continue;
                    };
                    let rows = match result {
                        Ok(rows) => {
                            self.status_errors.remove(&worker.key);
                            rows
                        }
                        Err(error) => {
                            self.status_errors.insert(worker.key, error);
                            for session in &mut inventory.sessions {
                                session.agent = None;
                            }
                            continue;
                        }
                    };
                    for session in &mut inventory.sessions {
                        let row = rows.iter().find(|row| {
                            session.id == row.session_id
                                && session.server_pid == row.server_pid
                                && session.server_start == row.server_start
                        });
                        session.agent = row.and_then(|row| row.agent);
                        if let Some(row) = row {
                            session.output = session.output.max(row.output);
                        }
                    }
                }
                self.rebuild();
            }
            Message::Preview {
                generation,
                destination,
                key,
                session,
                result,
            } => {
                if generation != self.generation || self.shows_terminal() {
                    return None;
                }
                if self
                    .preview_inflight
                    .as_ref()
                    .is_some_and(|(inflight, _)| *inflight == key)
                {
                    self.preview_inflight = None;
                }
                let inventory = self
                    .entries
                    .iter_mut()
                    .find(|entry| {
                        entry.worker.key == key.0 && entry.worker.destination == destination
                    })
                    .and_then(|entry| entry.inventory.as_mut())?;
                let current = inventory
                    .sessions
                    .iter_mut()
                    .find(|current| same_session(current, &session))?;
                if destination.is_some()
                    && let Err((status @ (Status::AuthRequired | Status::HostTrust), detail)) =
                        &result
                {
                    inventory.status = *status;
                    inventory.detail = detail.clone();
                    inventory.sessions.clear();
                    self.previews.retain(|(worker, _), _| *worker != key.0);
                    if matches!(&self.selection, Selection::Session { worker, .. } if *worker == key.0)
                    {
                        self.selection = Selection::Computer(key.0);
                        self.filter.clear();
                        self.filtering = false;
                    }
                    self.rebuild();
                    return None;
                }
                if let Ok(preview) = &result {
                    current.activity = preview.activity;
                    current.output = preview.output;
                }
                let result = result
                    .map(|preview| preview.text)
                    .map_err(|(_, detail)| detail);
                let fetched = self.clock.unwrap_or_else(Instant::now);
                self.previews.insert(
                    key,
                    PreviewEntry {
                        fetched,
                        session,
                        result,
                    },
                );
            }
            Message::Created { worker, result } => {
                let pending = self.creation_pending.take()?;
                let safe_failure = matches!(
                    &result,
                    Err(CreateError::MissingDirectory
                        | CreateError::Failed {
                            uncertain: false,
                            ..
                        })
                );
                let creation_group = self.creation_group.take();
                let submitted = self.continuity.submitted.take();
                if pending.is_cancelled() {
                    if safe_failure {
                        self.notice = "Creation cancelled.".into();
                        return None;
                    }
                    self.notice = "Creation stopped; it may already exist. Rescanning.".into();
                    return Some(self.rescan(false));
                }
                if let Err(error) = self.validate_current_scope(&worker) {
                    self.creation = None;
                    self.notice = error;
                    return Some(self.rescan(false));
                }
                let Some(index) = self.entries.iter().position(|entry| {
                    entry.worker.key == worker.key && entry.worker.destination == worker.destination
                }) else {
                    self.creation = None;
                    self.notice = "Computer changed; rescan before trying creation again.".into();
                    return (!safe_failure).then(|| self.rescan(false));
                };
                match result {
                    Ok((session, sessions)) => {
                        // A client's exit can start a scan while creation is
                        // running. Ignore its older inventory for this computer,
                        // but let the remaining computers finish refreshing.
                        self.pending.remove(&worker.key);
                        self.observe_work(&worker, &sessions);
                        self.entries[index].update_inventory(
                            Inventory {
                                worker: worker.clone(),
                                sessions,
                                status: Status::Ready,
                                detail: String::new(),
                            },
                            false,
                        );
                        if let Some(origin) = submitted {
                            let host = crate::state::WorkspaceHost::from_worker(&worker);
                            let runtime = crate::workspaces::Identity::from_session(&session);
                            self.save_continuity(crate::continuity::Change::Origin {
                                host: &host,
                                runtime: &runtime,
                                origin: &origin,
                            });
                        }
                        let launcher = self
                            .creation
                            .take()
                            .and_then(|form| form.launcher_to_save());
                        if let Some(launcher) = launcher {
                            self.persist_state(StateChange::SetLauncher(&launcher));
                        }
                        let assigned = creation_group.is_none_or(|group| {
                            if group.is_none()
                                && self
                                    .state
                                    .groups
                                    .group_for(&worker.key, &session.name)
                                    .is_none()
                            {
                                return true;
                            }
                            self.persist_group(GroupChange::Assign {
                                sessions: &[SessionKey {
                                    worker: worker.key.clone(),
                                    session: session.name.clone(),
                                }],
                                group,
                            })
                        });
                        self.show_session(&worker.key, &session.id);
                        if !assigned {
                            self.notice = "Session created, but its group could not be saved. The session is still available.".into();
                            return None;
                        }
                        self.notice.clear();
                        return Some(Command::Launch(Choice {
                            worker,
                            session: Some(session),
                        }));
                    }
                    Err(CreateError::MissingDirectory) => {
                        if let Some(form) = &mut self.creation {
                            form.confirm_missing_directory();
                        }
                    }
                    Err(CreateError::Failed {
                        status,
                        detail,
                        uncertain,
                    }) => {
                        let needs_sign_in = worker.destination.is_some()
                            && matches!(status, Status::AuthRequired | Status::HostTrust);
                        if needs_sign_in {
                            self.entries[index].inventory = Some(Inventory {
                                worker,
                                sessions: Vec::new(),
                                status,
                                detail: detail.clone(),
                            });
                        }
                        if let Some(form) = &mut self.creation {
                            form.busy = false;
                            form.error = display(&detail, 600);
                            if needs_sign_in {
                                form.error
                                    .push_str(" Esc to return, then Enter to sign in.");
                            }
                        }
                        self.rebuild();
                        if uncertain {
                            // The remote mutation may have committed despite the failure.
                            return Some(self.rescan(false));
                        }
                    }
                }
            }
            Message::Ended {
                worker,
                session,
                result,
            } => {
                self.ending_pending.take()?;
                self.ending = None;
                match result {
                    Ok(()) => {
                        self.close_session_shell(&worker, &session);
                        if self
                            .active
                            .as_ref()
                            .is_some_and(|active| active.matches(&worker, Some(&session)))
                        {
                            // Drop only this client; tmux may otherwise switch it
                            // to a surviving session when detach-on-destroy is off.
                            self.active = None;
                            self.sync_shell();
                            self.terminal_focused = false;
                            self.terminal_expanded = false;
                            self.terminal_visible = false;
                            self.terminal_error = None;
                        }
                        if let Some(inventory) = self
                            .entries
                            .iter_mut()
                            .find(|entry| {
                                entry.worker.key == worker.key
                                    && entry.worker.destination == worker.destination
                            })
                            .and_then(|entry| entry.inventory.as_mut())
                        {
                            inventory
                                .sessions
                                .retain(|current| !same_session(current, &session));
                        }
                        self.previews.remove(&(worker.key, session.id));
                        self.notice = format!(
                            "Ended {} on {}. Rescanning.",
                            display(&session.name, 120),
                            display(&worker.name, 120),
                        );
                        self.rebuild();
                    }
                    Err((_, detail)) => {
                        self.notice = format!(
                            "End session: {} Rescanning; no retry was sent.",
                            display(&detail, 600)
                        );
                    }
                }
                // A terminal exit may already have started a pre-mutation scan.
                // Its results must not put the ended session back in the list.
                return Some(self.rescan(false));
            }
            Message::Renamed {
                worker,
                session,
                result,
            } => return self.renamed(worker, session, result),
            Message::Attached(result) => {
                self.active = None;
                self.sync_shell();
                self.terminal_focused = false;
                self.terminal_expanded = false;
                self.terminal_visible = false;
                self.terminal_error = None;
                self.previews.clear();
                self.preview_target = None;
                self.notice = match result {
                    Err(error) => format!("Attach failed: {}", display(&error, 400)),
                    Ok(AttachOutcome::Switched) => {
                        self.quit();
                        return None;
                    }
                    Ok(AttachOutcome::Exited(0)) => String::new(),
                    Ok(AttachOutcome::Exited(exit_codes::SESSION_CHANGED)) => {
                        "Session changed; rescanning.".to_owned()
                    }
                    Ok(AttachOutcome::Exited(code)) => format!(
                        "Attachment ended with status {code}; no replacement session was created."
                    ),
                };
                return Some(self.rescan(false));
            }
            Message::Checked(inventory) => {
                if !self.entries.iter().any(|entry| {
                    entry.worker.key == inventory.worker.key
                        && entry.worker.destination == inventory.worker.destination
                }) || !self
                    .continuity
                    .probe_targets
                    .iter()
                    .any(|host| host.matches(&inventory.worker))
                {
                    self.notice = "Computer configuration changed; rescanning.".into();
                    return Some(self.rescan(false));
                }
                self.reconcile_shells(&inventory);
                self.record_probe_result(&inventory);
                if inventory.status == Status::Ready {
                    self.observe_work(&inventory.worker, &inventory.sessions);
                }
                let name = display(&inventory.worker.name, 80);
                let session = (inventory.status == Status::Ready)
                    .then(|| most_recent(&inventory.sessions).cloned())
                    .flatten();
                self.notice = match (&session, inventory.status) {
                    (Some(_), _) => format!("{name} is ready."),
                    (None, Status::Ready) => format!("{name} is ready but has no tmux sessions."),
                    (None, status) => format!("{name}: {status}"),
                };
                let worker = inventory.worker.key.clone();
                if let Some(entry) = self.entries.iter_mut().find(|entry| {
                    entry.worker.key == worker
                        && entry.worker.destination == inventory.worker.destination
                }) {
                    self.status_errors.remove(&worker);
                    entry.update_inventory(inventory, false);
                }
                // Do not steal selection from someone browsing during sign-in.
                if let Some(session) = session
                    && self.selection == Selection::Computer(worker.clone())
                {
                    self.show_session(&worker, &session.id);
                } else {
                    self.rebuild();
                }
            }
            Message::Spinner => self.frame = (self.frame + 1) % SPINNER.len(),
            Message::Tick(now) => return self.tick(now),
            Message::Key(key) => return self.key(key),
            Message::Mouse(event) => return self.mouse(event),
            Message::Paste(text) => return self.paste(&text),
        }
        None
    }

    /// Selects a newly available session under its computer.
    fn show_session(&mut self, worker: &str, session: &str) {
        if self.view == View::Attention {
            self.switch_view();
        }
        if self
            .entries
            .iter()
            .any(|entry| entry.worker.key == worker && !self.computer_used(&entry.worker))
        {
            self.computer_ui.other_expanded = true;
        }
        self.selection = Selection::Session {
            worker: worker.to_owned(),
            session: session.to_owned(),
        };
        self.filter.clear();
        self.filtering = false;
        self.rebuild();
    }

    /// Advances the preview, resumes suspended launcher discovery, then starts
    /// a due status refresh. Each tick carries one command.
    fn tick(&mut self, now: Instant) -> Option<Command> {
        self.clock = Some(now);
        self.static_seed = self.static_seed.wrapping_add(1);
        let refreshed = *self.status_refreshed.get_or_insert(now);
        self.preview_tick(now)
            .or_else(|| self.launcher_lookup_tick())
            .or_else(|| self.workspace_tick(now))
            .or_else(|| self.probe_tick(now))
            .or_else(|| self.status_tick(now, refreshed))
    }

    fn launcher_lookup_tick(&mut self) -> Option<Command> {
        // Submission cancels the probe because its timeout can reset the SSH
        // connection used for creation. Resume only after creation and its
        // mandatory uncertainty rescan have settled.
        if self.quit
            || self.scanning
            || self.creation_pending.is_some()
            || self.launcher_lookup_pending.is_some()
        {
            return None;
        }
        let form = self.creation.as_ref()?;
        if !form.needs_launcher_lookup()
            || !self.entries.iter().any(|entry| {
                entry.worker.key == form.worker.key
                    && entry.worker.destination == form.worker.destination
                    && entry.status() == Status::Ready
            })
        {
            return None;
        }
        let worker = form.worker.clone();
        self.launcher_lookup_epoch = self.launcher_lookup_epoch.wrapping_add(1);
        let cancel = self.cancel.child();
        self.launcher_lookup_pending = Some(cancel.clone());
        Some(Command::InspectLaunchers {
            epoch: self.launcher_lookup_epoch,
            worker,
            cancel,
        })
    }

    fn status_tick(&mut self, now: Instant, refreshed: Instant) -> Option<Command> {
        if self.quit
            || self.scanning
            || self.status_inflight.is_some()
            || (now.saturating_duration_since(refreshed) < STATUS_REFRESH
                && self.status_pending.is_empty())
        {
            return None;
        }
        self.status_refreshed = Some(now);
        let workers: Vec<_> = self
            .entries
            .iter()
            .filter(|entry| {
                entry.status() == Status::Ready
                    && self.computer_used(&entry.worker)
                    && self.can_probe(&entry.worker)
                    && (self.view == View::Attention || !entry.sessions().is_empty())
            })
            .map(|entry| entry.worker.clone())
            .collect();
        if workers.is_empty() {
            return None;
        }
        self.status_inflight = Some(self.generation);
        self.status_pending = workers.iter().map(|worker| worker.key.clone()).collect();
        let cancel = self.cancel.child();
        self.status_cancel = Some(cancel.clone());
        Some(Command::AgentStatuses {
            generation: self.generation,
            cancel,
            workers,
        })
    }

    /// Fetches the selected session's preview once the selection has rested,
    /// and refreshes it while it stays selected. Only one fetch runs at a time.
    fn preview_tick(&mut self, now: Instant) -> Option<Command> {
        let previewing = self.creation.is_none()
            && self.ending.is_none()
            && self.preview_visible
            && !self.shows_terminal();
        if previewing && self.selection != self.screen_selection {
            self.screen_selection = self.selection.clone();
            self.static_until = Some(now + SELECTION_STATIC);
        }
        let selected = if previewing {
            self.selected_session()
        } else {
            None
        };
        let Some((worker, session)) = selected else {
            self.preview_target = None;
            if let Some((_, cancel)) = self.preview_inflight.take() {
                cancel.cancel();
            }
            return None;
        };
        let key = (worker.key.clone(), session.id.clone());
        match &self.preview_target {
            Some((target, _)) if *target == key => {}
            _ => {
                self.preview_target = Some((key.clone(), now));
                if let Some((inflight, cancel)) = &self.preview_inflight
                    && *inflight != key
                {
                    cancel.cancel();
                    self.preview_inflight = None;
                }
            }
        }
        let rested = self
            .preview_target
            .as_ref()
            .is_some_and(|(_, since)| now.saturating_duration_since(*since) >= PREVIEW_DEBOUNCE);
        let fresh = self.cached_preview(&key, &session).is_some_and(|entry| {
            let shared = worker
                .destination
                .as_deref()
                .is_some_and(|destination| (self.services.sharing_active)(destination));
            now.saturating_duration_since(entry.fetched)
                < preview_refresh(worker.destination.is_none(), shared, entry.result.is_ok())
        });
        if !rested || fresh || self.preview_inflight.is_some() {
            return None;
        }
        let cancel = self.cancel.child();
        self.preview_inflight = Some((key, cancel.clone()));
        Some(Command::Preview {
            worker,
            session,
            cancel,
        })
    }

    fn toggle_pin(&mut self) {
        let Some(row) = self.current_row() else {
            return;
        };
        if let RowKind::Cached(index, _) = row.kind {
            let work = self.continuity.catalog.work[index].clone();
            self.persist_state(StateChange::TogglePin {
                worker: &work.host.key,
                session: &work.name,
            });
            self.rebuild();
            return;
        }
        let Some(session) = self.session(row).cloned() else {
            return;
        };
        let worker = self.entries[row.entry].worker.clone();
        self.persist_state(StateChange::TogglePin {
            worker: &worker.key,
            session: &session.name,
        });
        let pinned = self.state.is_pinned(&worker.key, &session.name);
        self.notice = format!(
            "{} {} on {}.",
            if pinned { "★ Pinned" } else { "Unpinned" },
            display(&session.name, 80),
            display(&worker.name, 80)
        );
        self.rebuild();
    }

    fn persist_state(&mut self, change: StateChange<'_>) {
        if !self.state_writable {
            if let Err(error) = self.state.apply(change) {
                self.state_error = error;
            }
            return;
        }
        match (self.services.update_state)(change) {
            Ok(state) => {
                self.state = state;
                self.rebuild();
                self.state_error = self.state.storage_errors.join("\n");
            }
            Err(error) => {
                self.state_error = match self.state.apply(change) {
                    Ok(()) => format!("Could not save picker preferences: {error}"),
                    Err(apply_error) => {
                        format!("Could not save picker preferences: {error}; {apply_error}")
                    }
                };
            }
        }
    }

    fn page(&self) -> isize {
        self.list_height.saturating_sub(2).max(1) as isize
    }

    fn current_row(&self) -> Option<Row> {
        self.rows.get(self.cursor?).copied()
    }

    fn selectable(row: Row) -> bool {
        matches!(
            row.kind,
            RowKind::Session
                | RowKind::GroupSession(_)
                | RowKind::CreateGroup
                | RowKind::CreateSession
                | RowKind::CreateGroupSession(_)
                | RowKind::Pinned
                | RowKind::AttentionSession
                | RowKind::Computer
                | RowKind::OtherHeader
                | RowKind::ManageHidden
                | RowKind::GroupHeader(_)
                | RowKind::Reconnect { .. }
                | RowKind::Cached(_, _)
                | RowKind::SessionHistory(_)
                | RowKind::OrganizedSessions(_)
        )
    }

    fn session(&self, row: Row) -> Option<&Session> {
        if !matches!(
            row.kind,
            RowKind::Session
                | RowKind::GroupSession(_)
                | RowKind::Pinned
                | RowKind::AttentionSession
        ) {
            return None;
        }
        self.entries[row.entry].sessions().get(row.session)
    }

    fn selected_session(&self) -> Option<(Worker, Session)> {
        let row = self.current_row()?;
        let session = self.session(row)?.clone();
        Some((self.entries[row.entry].worker.clone(), session))
    }

    fn shows_terminal(&self) -> bool {
        self.active.as_ref().is_some_and(|active| {
            self.terminal_focused
                || self.current_row().is_none()
                || self.current_row().is_some_and(|row| {
                    self.row_entry(row)
                        .is_some_and(|entry| active.matches(&entry.worker, self.session(row)))
                })
        })
    }

    fn move_cursor(&mut self, delta: isize) {
        let choices: Vec<usize> = self
            .rows
            .iter()
            .enumerate()
            .filter_map(|(i, row)| Self::selectable(*row).then_some(i))
            .collect();
        if choices.is_empty() {
            return;
        }
        let position = choices.iter().position(|i| Some(*i) == self.cursor);
        let position = match position {
            Some(position) => {
                (position as isize + delta).clamp(0, choices.len() as isize - 1) as usize
            }
            None if delta < 0 => choices.len() - 1,
            None => 0,
        };
        self.cursor = Some(choices[position]);
        self.remember();
    }

    fn selection_of(&self, row: Row) -> Selection {
        match row.kind {
            RowKind::OtherHeader => return Selection::OtherComputers,
            RowKind::ManageHidden => return Selection::ManageHidden,
            RowKind::Cached(index, section) => {
                let work = &self.continuity.catalog.work[index];
                return Selection::Cached(work.host.clone(), work.id.clone(), section);
            }
            RowKind::GroupHeader(group) => return Selection::Group(group),
            RowKind::CreateGroup => return Selection::CreateGroup,
            RowKind::CreateGroupSession(group) => return Selection::CreateGroupSession(group),
            RowKind::Reconnect { section, .. } => {
                return Selection::Reconnect {
                    host: crate::state::WorkspaceHost::from_worker(&self.entries[row.entry].worker),
                    section,
                };
            }
            RowKind::Pinned => {
                return self
                    .session_key(row)
                    .map_or(Selection::None, Selection::Pinned);
            }
            RowKind::GroupSession(group) => {
                return self
                    .session_key(row)
                    .map_or(Selection::None, |key| Selection::Grouped { group, key });
            }
            _ => {}
        }
        let Some(entry) = self.row_entry(row) else {
            return Selection::None;
        };
        let worker = &entry.worker;
        match row.kind {
            RowKind::Computer => Selection::Computer(worker.key.clone()),
            RowKind::SessionHistory(_) => Selection::SessionHistory(worker.key.clone()),
            RowKind::OrganizedSessions(_) => Selection::OrganizedSessions(worker.key.clone()),
            RowKind::CreateSession => Selection::CreateSession(worker.key.clone()),
            RowKind::AttentionSession => self.session(row).map_or(Selection::None, |session| {
                Selection::Attention(attention::Identity::new(worker, session))
            }),
            RowKind::Session => match self.session(row) {
                Some(session) => Selection::Session {
                    worker: worker.key.clone(),
                    session: session.id.clone(),
                },
                None => Selection::None,
            },
            _ => Selection::None,
        }
    }

    fn remember(&mut self) {
        if let Some(row) = self.current_row() {
            self.selection = self.selection_of(row);
        }
    }

    /// Finds the live session a saved pin names: worker key plus session name.
    fn resolve(&self, worker: &str, session: &str) -> Option<(usize, usize)> {
        self.entries.iter().enumerate().find_map(|(i, entry)| {
            if entry.worker.key != worker {
                return None;
            }
            let j = entry.sessions().iter().position(|s| s.name == session)?;
            Some((i, j))
        })
    }

    fn restore_work_selection(&mut self) -> bool {
        let reconnect = match &self.selection {
            Selection::Grouped { group, key }
                if self.resolve(&key.worker, &key.session).is_none() =>
            {
                self.reconnect_entry(&key.worker, &key.session)
                    .map(|entry| (entry, WorkSection::Group(*group)))
            }
            Selection::Pinned(key) if self.resolve(&key.worker, &key.session).is_none() => self
                .reconnect_entry(&key.worker, &key.session)
                .map(|entry| (entry, WorkSection::Pinned)),
            _ => None,
        };
        if let Some((entry, section)) = reconnect {
            self.selection = Selection::Reconnect {
                host: crate::state::WorkspaceHost::from_worker(&self.entries[entry].worker),
                section,
            };
        }
        if let Selection::Reconnect { host, section } = &self.selection {
            self.cursor = self.rows.iter().position(|row| {
                if !self
                    .row_entry(*row)
                    .is_some_and(|entry| host.matches(&entry.worker))
                {
                    return false;
                }
                match row.kind {
                    RowKind::Reconnect {
                        section: current, ..
                    } => current == *section,
                    RowKind::Pinned => *section == WorkSection::Pinned,
                    RowKind::GroupSession(group) => *section == WorkSection::Group(group),
                    _ => false,
                }
            });
            if self
                .current_row()
                .is_some_and(|row| self.session(row).is_some())
            {
                self.remember();
            }
            return self.cursor.is_some() || !self.filtering;
        }
        let cached = match &self.selection {
            Selection::Session { worker, session }
                if !self.entries.iter().any(|entry| {
                    entry.worker.key == *worker
                        && entry
                            .sessions()
                            .iter()
                            .any(|current| current.id == *session)
                }) =>
            {
                self.continuity
                    .catalog
                    .work
                    .iter()
                    .enumerate()
                    .filter(|(_, work)| {
                        work.host.key == *worker
                            && work.runtime.id == *session
                            && self.work_is_cached(work)
                    })
                    .max_by_key(|(_, work)| work.last_seen)
                    .map(|(index, _)| (index, WorkSection::Computer))
            }
            _ => None,
        };
        if let Some((index, section)) = cached {
            let work = &self.continuity.catalog.work[index];
            self.selection = Selection::Cached(work.host.clone(), work.id.clone(), section);
        }
        let Selection::Cached(host, id, section) = &self.selection else {
            return false;
        };
        self.cursor = self
            .continuity
            .catalog
            .work
            .iter()
            .position(|work| {
                work.host.key == host.key
                    && work.host.destination == host.destination
                    && work.id == *id
            })
            .and_then(|index| {
                let work = &self.continuity.catalog.work[index];
                self.rows.iter().position(|row| {
                    if let RowKind::Cached(current, current_section) = row.kind {
                        return current == index && current_section == *section;
                    }
                    let expected = match section {
                        WorkSection::Computer => RowKind::Session,
                        WorkSection::Pinned => RowKind::Pinned,
                        WorkSection::Group(group) => RowKind::GroupSession(*group),
                    };
                    if row.kind != expected {
                        return false;
                    }
                    self.session(*row).is_some_and(|session| {
                        work.host.matches(&self.entries[row.entry].worker)
                            && work.runtime.id == session.id
                            && work.runtime.server_pid == session.server_pid
                            && work.runtime.server_start == session.server_start
                            && work.runtime.socket_path == session.socket_path
                            && work.runtime.created == session.created
                    })
                })
            });
        true
    }

    fn rebuild(&mut self) {
        let hidden = &self.state.computers.hidden;
        self.entries
            .retain(|entry| !hidden.iter().any(|host| host.matches(&entry.worker)));
        self.clear_disabled_groups();
        self.update_attention_order();
        if self.view == View::Attention {
            self.rebuild_attention();
            return;
        }
        let query = caseless::default_case_fold_str(&self.filter);
        let matches = |text: &str| caseless::default_case_fold_str(text).contains(&query);
        self.rows.clear();
        self.cursor = None;
        self.append_attention_rows(AgentState::Waiting, &query, 9);
        let mut pinned = Vec::new();
        let mut seen = HashSet::new();
        for pin in &self.state.pins {
            if !seen.insert((&pin.worker, &pin.session)) {
                continue;
            }
            let group_match = self.matches_group(&pin.worker, &pin.session, &query);
            if let Some((entry, session)) = self.resolve(&pin.worker, &pin.session) {
                if query.is_empty() {
                    pinned.push(Row::new(RowKind::Pinned, entry, session));
                }
            } else if let Some(entry) = self.reconnect_entry(&pin.worker, &pin.session) {
                let worker = &self.entries[entry].worker;
                if matches(&pin.session)
                    || group_match
                    || matches(&worker.name)
                    || matches(&worker.key)
                    || worker.destination.as_deref().is_some_and(matches)
                {
                    Self::push_reconnect(&mut pinned, entry, WorkSection::Pinned);
                }
            }
        }
        if !pinned.is_empty() {
            if !self.rows.is_empty() {
                self.rows.push(Row::new(RowKind::Separator, 0, 0));
            }
            self.rows.push(Row::new(RowKind::PinnedHeader, 0, 0));
            self.rows.extend(pinned);
        }
        self.append_group_rows(&query);
        let selected_cached = match &self.selection {
            Selection::Cached(host, id, WorkSection::Computer) => {
                self.continuity.catalog.work.iter().find(|work| {
                    work.host.key == host.key
                        && work.host.destination == host.destination
                        && work.id == *id
                })
            }
            _ => None,
        };
        // Usage, not reachability, determines the section. Background checks
        // never promote an unfamiliar discovered computer.
        for other in [false, true] {
            let mut heading_added = false;
            for (i, entry) in self.entries.iter().enumerate() {
                if other == self.computer_used(&entry.worker) {
                    continue;
                }
                let worker_match = query.is_empty()
                    || matches(&entry.worker.name)
                    || entry.worker.destination.as_deref().is_some_and(matches);
                let sessions = entry.sessions();
                let groups = &self.state.groups;
                let mut visible = (0..sessions.len())
                    .filter(|&j| {
                        worker_match
                            || matches(&sessions[j].name)
                            || (groups.enabled
                                && groups
                                    .group_for(&entry.worker.key, &sessions[j].name)
                                    .and_then(|id| groups.group(id))
                                    .is_some_and(|group| matches(&group.name)))
                    })
                    .peekable();
                let cached_count = self
                    .continuity
                    .catalog
                    .work
                    .iter()
                    .filter(|work| {
                        work.host.matches(&entry.worker)
                            && self.work_is_cached(work)
                            && (worker_match
                                || matches(&work.name)
                                || self.matches_group(&work.host.key, &work.name, &query))
                    })
                    .count();
                if cached_count == 0
                    && ((sessions.is_empty() && !worker_match)
                        || (!sessions.is_empty() && visible.peek().is_none()))
                {
                    continue;
                }
                if !heading_added {
                    if !self.rows.is_empty() {
                        self.rows.push(Row::new(RowKind::Separator, i, 0));
                    }
                    let kind = if other {
                        RowKind::OtherHeader
                    } else {
                        RowKind::ComputersHeader
                    };
                    self.rows.push(Row::new(kind, i, 0));
                    heading_added = true;
                }
                if other && !self.computer_ui.other_expanded && query.is_empty() {
                    continue;
                }
                let kind = if sessions.is_empty() {
                    RowKind::Computer
                } else {
                    RowKind::ComputerHeading
                };
                self.rows.push(Row::new(kind, i, 0));
                let organized = |session: &Session| {
                    self.state.is_pinned(&entry.worker.key, &session.name)
                        || (groups.enabled
                            && groups.group_for(&entry.worker.key, &session.name).is_some())
                };
                let mut organized_count = 0;
                let mut expanded = self
                    .computer_ui
                    .organized_expanded
                    .contains(&entry.worker.key);
                for j in visible {
                    if query.is_empty() && organized(&sessions[j]) {
                        organized_count += 1;
                        if !expanded
                            && (matches!(
                                &self.selection,
                                Selection::Session { worker, session }
                                    if *worker == entry.worker.key && *session == sessions[j].id
                            ) || selected_cached.is_some_and(|work| {
                                let session = &sessions[j];
                                work.host.matches(&entry.worker)
                                    && work.runtime.id == session.id
                                    && work.runtime.server_pid == session.server_pid
                                    && work.runtime.server_start == session.server_start
                                    && work.runtime.socket_path == session.socket_path
                                    && work.runtime.created == session.created
                            }))
                        {
                            self.computer_ui
                                .organized_expanded
                                .insert(entry.worker.key.clone());
                            expanded = true;
                        }
                    } else {
                        self.rows.push(Row::new(RowKind::Session, i, j));
                    }
                }
                if query.is_empty() && entry.status() == Status::Ready {
                    self.rows.push(Row::new(RowKind::CreateSession, i, 0));
                }
                if organized_count > 0 {
                    self.rows
                        .push(Row::new(RowKind::OrganizedSessions(organized_count), i, 0));
                    if expanded {
                        self.rows.extend(
                            sessions
                                .iter()
                                .enumerate()
                                .filter(|(_, session)| organized(session))
                                .map(|(j, _)| Row {
                                    nested: true,
                                    ..Row::new(RowKind::Session, i, j)
                                }),
                        );
                    }
                }
                if cached_count == 0 {
                    continue;
                }
                if query.is_empty() {
                    self.rows
                        .push(Row::new(RowKind::SessionHistory(cached_count), i, 0));
                    if !self.expanded_history.contains(&entry.worker.key) {
                        continue;
                    }
                }
                for (index, work) in self.continuity.catalog.work.iter().enumerate() {
                    if work.host.matches(&entry.worker)
                        && self.work_is_cached(work)
                        && (worker_match
                            || matches(&work.name)
                            || self.matches_group(&work.host.key, &work.name, &query))
                    {
                        self.rows.push(Row::new(
                            RowKind::Cached(index, WorkSection::Computer),
                            i,
                            0,
                        ));
                    }
                }
            }
        }
        if query.is_empty() && !self.state.computers.hidden.is_empty() {
            if !self.rows.is_empty() {
                self.rows.push(Row::new(RowKind::Separator, 0, 0));
            }
            self.rows.push(Row::new(RowKind::ManageHidden, 0, 0));
        }
        if self.restore_work_selection() {
            return;
        }
        for (i, row) in self.rows.iter().copied().enumerate() {
            if Self::selectable(row)
                && !(self.filtering && !query.is_empty() && row.kind == RowKind::OtherHeader)
                && self.selection_of(row) == self.selection
            {
                self.cursor = Some(i);
                return;
            }
        }
        if let Selection::Computer(worker) = &self.selection
            && let Some(index) = self.rows.iter().position(|row| {
                matches!(row.kind, RowKind::Session | RowKind::OrganizedSessions(_))
                    && self.entries[row.entry].worker.key == *worker
            })
        {
            self.cursor = Some(index);
            self.remember();
            return;
        }
        let retained = match &self.selection {
            Selection::None => true,
            Selection::OtherComputers => self
                .entries
                .iter()
                .any(|entry| !self.computer_used(&entry.worker)),
            Selection::ManageHidden => !self.state.computers.hidden.is_empty(),
            Selection::Computer(worker)
            | Selection::SessionHistory(worker)
            | Selection::OrganizedSessions(worker) => {
                self.entries.iter().any(|entry| entry.worker.key == *worker)
            }
            Selection::Session { worker, session } => self.entries.iter().any(|entry| {
                entry.worker.key == *worker
                    && entry
                        .sessions()
                        .iter()
                        .any(|current| current.id == *session)
            }),
            Selection::Pinned(key) => {
                self.state.is_pinned(&key.worker, &key.session)
                    && self.resolve(&key.worker, &key.session).is_some()
            }
            Selection::Grouped { group, key } => {
                self.state.groups.group_for(&key.worker, &key.session) == Some(*group)
                    && self.resolve(&key.worker, &key.session).is_some()
            }
            Selection::Group(group) | Selection::CreateGroupSession(group) => {
                self.state.groups.group(*group).is_some()
            }
            Selection::Attention(identity) => self.attention_order.contains(identity),
            Selection::Cached(_, _, _) => false,
            Selection::Reconnect { host, .. } => self
                .entries
                .iter()
                .any(|entry| host.matches(&entry.worker) && self.can_probe(&entry.worker)),
            Selection::CreateGroup => true,
            Selection::CreateSession(worker) => self
                .entries
                .iter()
                .any(|entry| entry.worker.key == *worker && entry.status() == Status::Ready),
        };
        if self.selection == Selection::None || (self.filtering && retained) {
            self.cursor = self.rows.iter().copied().position(|row| {
                Self::selectable(row)
                    && !matches!(
                        row.kind,
                        RowKind::CreateSession | RowKind::CreateGroupSession(_)
                    )
                    && (row.kind != RowKind::OtherHeader || query.is_empty())
                    && (row.kind != RowKind::CreateGroup || self.entries.is_empty())
            });
            if self.selection == Selection::None
                && self.current_row().is_some_and(|row| {
                    self.row_entry(row)
                        .map_or(!self.scanning, |entry| entry.status() != Status::Scanning)
                })
            {
                self.remember();
            }
        }
    }

    fn activate(&mut self) -> Option<Command> {
        let row = self.current_row()?;
        match row.kind {
            RowKind::OtherHeader => return self.toggle_other_computers(),
            RowKind::OrganizedSessions(_) => {
                let worker = &self.entries[row.entry].worker.key;
                if !self.computer_ui.organized_expanded.remove(worker) {
                    self.computer_ui.organized_expanded.insert(worker.clone());
                }
                self.rebuild();
                return None;
            }
            RowKind::ManageHidden => {
                self.open_hidden_computers();
                return None;
            }
            RowKind::SessionHistory(_) => {
                let worker = &self.entries[row.entry].worker.key;
                if !self.expanded_history.remove(worker) {
                    self.expanded_history.insert(worker.clone());
                }
                self.rebuild();
                return None;
            }
            RowKind::Cached(index, _) => {
                if self
                    .saved_work(&self.continuity.catalog.work[index])
                    .is_some()
                {
                    return self.resume_work(index);
                }
                self.open_details();
                return None;
            }
            RowKind::CreateSession | RowKind::CreateGroupSession(_) => {
                return self.start_creation();
            }
            RowKind::CreateGroup => {
                self.group_dialog = Some(groups::Dialog::Name {
                    id: None,
                    text: String::new(),
                    sessions: Vec::new(),
                });
                self.notice.clear();
                return None;
            }
            RowKind::GroupHeader(group) => {
                if self.persist_group(GroupChange::ToggleCollapsed(group)) {
                    self.rebuild();
                }
                return None;
            }
            RowKind::Reconnect { .. } => {
                let entry = &self.entries[row.entry];
                let worker = entry.worker.clone();
                if let Selection::Reconnect { host, .. } = &self.selection
                    && !host.matches(&worker)
                {
                    self.notice = "Computer changed. Refresh before reconnecting.".into();
                    return None;
                }
                if let Err(error) = self.validate_current_scope(&worker) {
                    self.notice = error;
                    return None;
                }
                if self
                    .active
                    .as_ref()
                    .is_some_and(|active| active.matches(&worker, None))
                {
                    self.terminal_focused = true;
                    return None;
                }
                if entry.status() == Status::Scanning
                    || (self.scanning
                        && matches!(entry.status(), Status::AuthRequired | Status::HostTrust))
                {
                    self.notice = format!("Still probing {}…", display(&worker.name, 80));
                    return None;
                }
                if entry.status() == Status::Ready {
                    self.notice = "Computer is ready. Refresh to see its current sessions.".into();
                    return None;
                }
                if matches!(entry.status(), Status::AuthRequired | Status::HostTrust)
                    && worker.destination.is_some()
                {
                    return self.start_user_input(true);
                }
                return self.retry_computers(vec![worker]);
            }
            _ => {}
        }
        let entry = self.row_entry(row)?;
        let worker = entry.worker.clone();
        if let Some(session) = self.session(row).cloned() {
            self.shell_focused = false;
            if self
                .active
                .as_ref()
                .is_some_and(|active| active.matches(&worker, Some(&session)))
            {
                self.terminal_focused = true;
                return None;
            }
            self.notice.clear();
            return Some(Command::Launch(Choice {
                worker,
                session: Some(session),
            }));
        }
        if self
            .active
            .as_ref()
            .is_some_and(|active| active.matches(&worker, None))
        {
            self.shell_focused = false;
            self.terminal_focused = true;
            return None;
        }
        if let Err(error) = self.validate_current_scope(&worker) {
            self.notice = error;
            return None;
        }
        if self.status_errors.contains_key(&worker.key) {
            return self.retry_computers(vec![worker]);
        }
        let name = display(&worker.name, 80);
        match entry.status() {
            Status::Scanning => self.notice = format!("Still probing {name}…"),
            Status::Ready => {
                return self.start_creation();
            }
            Status::AuthRequired | Status::HostTrust if worker.destination.is_some() => {
                if self.scanning {
                    self.notice = format!("Still probing {name}…");
                    return None;
                }
                return self.start_user_input(true);
            }
            _ => return self.retry_computers(vec![worker]),
        }
        None
    }

    /// A cached preview, unless a replacement session reused the tmux ID.
    fn cached_preview(&self, key: &PreviewKey, session: &Session) -> Option<&PreviewEntry> {
        self.previews
            .get(key)
            .filter(|entry| same_session(&entry.session, session))
    }
}

impl Drop for Picker {
    fn drop(&mut self) {
        self.cancel.cancel_and_wait();
    }
}

fn preview_refresh(local: bool, sharing: bool, succeeded: bool) -> Duration {
    if succeeded && (local || sharing) {
        PREVIEW_REFRESH
    } else {
        Duration::from_secs(5)
    }
}

fn most_recent(sessions: &[Session]) -> Option<&Session> {
    sessions.iter().max_by_key(|session| session.activity)
}

fn add_computer_unavailable(opts: &crate::options::Options) -> Option<&'static str> {
    if opts.local_only {
        Some(
            "Cannot add a computer with --local: configured hosts are not scanned. Restart without --local.",
        )
    } else if !opts.hosts.is_empty() {
        Some(
            "Cannot add a computer with --host: only the requested hosts are scanned. Restart without --host.",
        )
    } else {
        None
    }
}

fn host_part(destination: &str) -> &str {
    destination
        .rsplit_once('@')
        .map_or(destination, |(_, host)| host)
}

/// OpenSSH prefixes advisory banners (such as the post-quantum key exchange
/// warning) with `** `. They are kept, but after the lines that explain a failure.
fn is_ssh_banner(line: &str) -> bool {
    line.starts_with("** ")
}

/// A diagnostic's non-empty lines, split into messages and OpenSSH banners.
fn diagnostic_lines(text: &str) -> (Vec<&str>, Vec<&str>) {
    text.lines()
        .map(str::trim_end)
        .filter(|line| !line.trim().is_empty())
        .partition(|line| !is_ssh_banner(line.trim_start()))
}
