use crate::files::{FILE_LIMIT, read_utf8, read_utf8_with_limit, xdg_path};
use crate::groups::{Catalog, Change as GroupChange};
use crate::launcher::Launcher;
use serde::{Deserialize, Serialize};
use std::fs::{DirBuilder, OpenOptions};
use std::io::Write;
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

// Recovery metadata has its own budget and cannot crowd out picker preferences.
const WORKSPACE_LIMIT: usize = 8 * 1024 * 1024;

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct State {
    pub pins: Vec<Pin>,
    /// Legacy history is preserved on disk, but never displayed or updated.
    pub recent: Vec<Recent>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub launcher: Option<Launcher>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub remember_workspaces: bool,
    // Accept legacy embedded records, but migrate them out on the next update.
    #[serde(default, skip_serializing)]
    pub workspaces: Vec<SavedWorkspace>,
    /// Hosts where recording may still be enabled; retained until Disable succeeds.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub workspace_recorders: Vec<WorkspaceHost>,
    #[serde(skip)]
    pub groups: Catalog,
    #[serde(skip)]
    pub computers: ComputerPreferences,
    #[serde(skip)]
    pub storage_errors: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Pin {
    #[serde(rename = "computer")]
    pub worker: String,
    pub session: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Recent {
    #[serde(rename = "computer")]
    pub worker: String,
    pub session: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WorkspaceHost {
    pub key: String,
    pub name: String,
    pub destination: Option<String>,
}

impl WorkspaceHost {
    pub fn from_worker(worker: &crate::workers::Worker) -> Self {
        Self {
            key: worker.key.clone(),
            name: worker.name.clone(),
            destination: worker.destination.clone(),
        }
    }

    pub fn matches(&self, worker: &crate::workers::Worker) -> bool {
        self.key == worker.key && self.destination == worker.destination
    }

    pub fn worker(&self) -> crate::workers::Worker {
        crate::workers::Worker {
            key: self.key.clone(),
            name: self.name.clone(),
            destination: self.destination.clone(),
            online: None,
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ComputerPreferences {
    pub used: Vec<WorkspaceHost>,
    pub hidden: Vec<WorkspaceHost>,
}

impl ComputerPreferences {
    fn validate(&self) -> Result<(), String> {
        for host in self.used.iter().chain(&self.hidden) {
            if host.key.is_empty() || host.key.len() > 1024 || host.name.len() > 1024 {
                return Err("Invalid saved computer".into());
            }
            if let Some(destination) = &host.destination {
                crate::workers::validate_destination(destination)?;
            }
        }
        if self.hidden.iter().any(|host| host.destination.is_none()) {
            return Err("The local computer cannot be hidden".into());
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SavedWorkspace {
    pub host: WorkspaceHost,
    pub record: crate::workspaces::Record,
}

#[derive(Clone, Copy)]
pub(crate) enum StateChange<'a> {
    Groups(GroupChange<'a>),
    UseComputer(&'a WorkspaceHost),
    HideComputer(&'a WorkspaceHost),
    RestoreComputer(&'a WorkspaceHost),
    TogglePin {
        worker: &'a str,
        session: &'a str,
    },
    /// Follows a confirmed session rename. The renamed session's pin replaces
    /// any stale pin for its new name, keeping the original pin's position.
    RenamePin {
        worker: &'a str,
        from: &'a str,
        to: &'a str,
    },
    SetLauncher(&'a Launcher),
    SetWorkspacesEnabled(bool),
    RememberWorkspaceHost(&'a WorkspaceHost),
    WorkspaceRecorderDisabled(&'a WorkspaceHost),
    MergeWorkspaces {
        host: &'a WorkspaceHost,
        records: &'a [crate::workspaces::Record],
    },
    ForgetWorkspace {
        host: &'a WorkspaceHost,
        id: &'a str,
    },
}

/// Uses XDG_STATE_HOME, falling back to ~/.local/state.
pub fn default_state_path() -> Result<String, String> {
    xdg_path("XDG_STATE_HOME", ".local/state", "state.json")
}

/// Missing state is empty; malformed or oversized state is never silently discarded.
pub fn load_state(path: &str) -> Result<State, String> {
    read_state(path).map_err(|error| {
        format!("{path}: unreadable picker state ({error}); preserve a backup before resetting the named file")
    })
}

pub(crate) fn load_picker_state(path: &str) -> Result<State, String> {
    if let Ok(state) = load_state(path) {
        return Ok(state);
    }
    let target = write_target(Path::new(path))?;
    let path = target.to_str().ok_or("State path is not valid UTF-8")?;
    let mut state = match read_preferences(path) {
        Ok(state) => state,
        Err(error) => State {
            storage_errors: vec![format!("{path}: {error}")],
            ..State::default()
        },
    };
    if let Err(error) = read_recovery(path, &mut state) {
        state.workspaces.clear();
        state.storage_errors.push(error);
    }
    match read_groups(&format!("{path}.groups.json")) {
        Ok(groups) => state.groups = groups,
        Err(error) => state.storage_errors.push(error),
    }
    match read_computers(&format!("{path}.computers.json")) {
        Ok(computers) => state.computers = computers,
        Err(error) => state.storage_errors.push(error),
    }
    Ok(state)
}

fn read_state(path: &str) -> Result<State, String> {
    let target = write_target(Path::new(path))?;
    let path = target
        .to_str()
        .ok_or_else(|| "State path is not valid UTF-8".to_owned())?;
    let mut state = read_legacy_state(path)?;
    state.groups = read_groups(&format!("{path}.groups.json"))?;
    state.computers = read_computers(&format!("{path}.computers.json"))?;
    Ok(state)
}

fn read_groups(path: &str) -> Result<Catalog, String> {
    let target = write_target(Path::new(path))?;
    let target = target
        .to_str()
        .ok_or_else(|| "Group catalog path is not valid UTF-8".to_owned())?;
    let Some(raw) = read_utf8(target, "Group catalog")? else {
        return Ok(Catalog::default());
    };
    let catalog: Catalog = serde_json::from_str(&raw)
        .map_err(|error| format!("{target}: invalid group catalog: {error}"))?;
    catalog
        .validate()
        .map_err(|error| format!("{target}: invalid group catalog: {error}"))?;
    Ok(catalog)
}

fn read_computers(path: &str) -> Result<ComputerPreferences, String> {
    let target = write_target(Path::new(path))?;
    let target = target
        .to_str()
        .ok_or_else(|| "Computer preferences path is not valid UTF-8".to_owned())?;
    let Some(raw) = read_utf8(target, "Computer preferences")? else {
        return Ok(ComputerPreferences::default());
    };
    let computers: ComputerPreferences = serde_json::from_str(&raw)
        .map_err(|error| format!("{target}: invalid computer preferences: {error}"))?;
    computers
        .validate()
        .map_err(|error| format!("{target}: invalid computer preferences: {error}"))?;
    Ok(computers)
}

fn read_legacy_state(path: &str) -> Result<State, String> {
    let mut state = read_preferences(path)?;
    read_recovery(path, &mut state)?;
    Ok(state)
}

fn read_recovery(path: &str, state: &mut State) -> Result<(), String> {
    let catalog = format!("{path}.workspaces.json");
    if let Some(raw) = read_utf8_with_limit(&catalog, &catalog, WORKSPACE_LIMIT)? {
        state.workspaces = serde_json::from_str(&raw)
            .map_err(|error| format!("{catalog}: invalid workspace catalog: {error}"))?;
    }
    validate_workspaces(state)
}

fn read_preferences(path: &str) -> Result<State, String> {
    let Some(raw) = read_utf8(path, "Picker state")? else {
        return Ok(State::default());
    };
    let fields: serde_json::Map<String, serde_json::Value> =
        serde_json::from_str(&raw).map_err(|error| format!("Invalid picker state: {error}"))?;
    for name in ["pins", "recent"] {
        if !fields.get(name).is_some_and(|value| {
            value
                .as_array()
                .is_some_and(|entries| entries.iter().all(serde_json::Value::is_object))
        }) {
            return Err(format!("Picker state '{name}' must be an array of objects"));
        }
    }
    if fields
        .get("launcher")
        .is_some_and(|value| !value.is_null() && !value.is_object())
    {
        return Err("Picker state 'launcher' must be an object or null".into());
    }
    let state: State = serde_json::from_value(serde_json::Value::Object(fields))
        .map_err(|error| format!("Invalid picker state: {error}"))?;
    if let Some(launcher) = &state.launcher {
        launcher
            .validate()
            .map_err(|error| format!("Invalid saved launcher: {error}"))?;
    }
    Ok(state)
}

fn validate_workspaces(state: &State) -> Result<(), String> {
    if state.workspaces.len() > 1024 || state.workspace_recorders.len() > 256 {
        return Err("Too many remembered workspaces or recording computers".into());
    }
    for host in state
        .workspace_recorders
        .iter()
        .chain(state.workspaces.iter().map(|w| &w.host))
    {
        if host.key.is_empty() || host.key.len() > 1024 || host.name.len() > 1024 {
            return Err("Invalid remembered workspace computer".into());
        }
        if let Some(destination) = &host.destination {
            crate::workers::validate_destination(destination)?;
        }
    }
    for saved in &state.workspaces {
        saved.record.validate()?;
    }
    Ok(())
}

/// Applies one operation to fresh state under a stable, cross-process lock.
pub(crate) fn update_state(path: &str, change: StateChange<'_>) -> Result<State, String> {
    if matches!(
        change,
        StateChange::MergeWorkspaces { .. } | StateChange::ForgetWorkspace { .. }
    ) {
        let target = write_target(Path::new(path))?;
        let target = target.to_str().ok_or("State path is not valid UTF-8")?;
        return locked_update_with_limit(
            &format!("{target}.workspaces.json"),
            WORKSPACE_LIMIT,
            |catalog_target| {
                let mut state = load_picker_state(target)?;
                if let Some(raw) =
                    read_utf8_with_limit(catalog_target, catalog_target, WORKSPACE_LIMIT)?
                {
                    state.workspaces = serde_json::from_str(&raw).map_err(|error| {
                        format!("{catalog_target}: invalid workspace catalog: {error}")
                    })?;
                }
                validate_workspaces(&state)?;
                state.apply(change)?;
                validate_workspaces(&state)?;
                let raw =
                    serde_json::to_vec(&state.workspaces).map_err(|error| error.to_string())?;
                Ok((state, raw))
            },
        );
    }
    if let StateChange::Groups(change) = change {
        let target = write_target(Path::new(path))?;
        let target = target
            .to_str()
            .ok_or_else(|| "State path is not valid UTF-8".to_owned())?;
        return locked_update(&format!("{target}.groups.json"), |catalog_target| {
            let mut state = load_picker_state(target)?;
            state.groups = read_groups(catalog_target)?;
            state.apply(StateChange::Groups(change))?;
            let mut raw = serde_json::to_vec_pretty(&state.groups)
                .map_err(|error| format!("Serialize group catalog: {error}"))?;
            raw.push(b'\n');
            Ok((state, raw))
        });
    }
    if matches!(
        change,
        StateChange::UseComputer(_)
            | StateChange::HideComputer(_)
            | StateChange::RestoreComputer(_)
    ) {
        let target = write_target(Path::new(path))?;
        let target = target.to_str().ok_or("State path is not valid UTF-8")?;
        return locked_update(&format!("{target}.computers.json"), |catalog_target| {
            let mut state = load_picker_state(target)?;
            state.computers = read_computers(catalog_target)?;
            state.apply(change)?;
            state.computers.validate()?;
            let mut raw = serde_json::to_vec_pretty(&state.computers)
                .map_err(|error| format!("Serialize computer preferences: {error}"))?;
            raw.push(b'\n');
            Ok((state, raw))
        });
    }
    locked_update(path, |target| {
        let mut state = read_preferences(target)?;
        let has_legacy_records = !state.workspaces.is_empty();
        let recovery_change = matches!(
            change,
            StateChange::RememberWorkspaceHost(_)
                | StateChange::WorkspaceRecorderDisabled(_)
                | StateChange::SetWorkspacesEnabled(_)
        );
        if let Err(error) = read_recovery(target, &mut state) {
            if recovery_change || has_legacy_records {
                return Err(error);
            }
            state.workspaces.clear();
            state.storage_errors.push(error);
        }
        match read_groups(&format!("{target}.groups.json")) {
            Ok(groups) => state.groups = groups,
            Err(error) => state.storage_errors.push(error),
        }
        match read_computers(&format!("{target}.computers.json")) {
            Ok(computers) => state.computers = computers,
            Err(error) => state.storage_errors.push(error),
        }
        if let StateChange::SetLauncher(launcher) = change {
            launcher.validate()?;
        }
        state.apply(change)?;
        validate_workspaces(&state)?;
        let mut raw = serde_json::to_vec_pretty(&state)
            .map_err(|error| format!("Serialize picker state: {error}"))?;
        raw.push(b'\n');
        if raw.len() > FILE_LIMIT {
            return Err("Picker preferences exceed 64 KiB; nothing was written".into());
        }
        let catalog = format!("{target}.workspaces.json");
        if !state.workspaces.is_empty() && !Path::new(&catalog).exists() {
            state.workspaces =
                locked_update_with_limit(&catalog, WORKSPACE_LIMIT, |catalog_target| {
                    let records = if let Some(raw) =
                        read_utf8_with_limit(catalog_target, catalog_target, WORKSPACE_LIMIT)?
                    {
                        serde_json::from_str::<Vec<SavedWorkspace>>(&raw).map_err(|error| {
                            format!("{catalog_target}: invalid workspace catalog: {error}")
                        })?
                    } else {
                        state.workspaces.clone()
                    };
                    let checked = State {
                        workspaces: records,
                        ..State::default()
                    };
                    validate_workspaces(&checked)?;
                    let raw = serde_json::to_vec(&checked.workspaces)
                        .map_err(|error| error.to_string())?;
                    Ok((checked.workspaces, raw))
                })?;
        }
        Ok((state, raw))
    })
}

/// Shared by picker state and CLI host mappings: `update` reads the resolved target fresh
/// and returns its replacement while a persistent `.lock` beside that target is held, so
/// independent writers never lose each other's changes or expose a partial file.
/// Reading the resolved target, not `path`, keeps a symlink repointed meanwhile from
/// mixing one file's contents into another.
pub(crate) fn locked_update<T>(
    path: &str,
    update: impl FnOnce(&str) -> Result<(T, Vec<u8>), String>,
) -> Result<T, String> {
    locked_update_with_limit(path, FILE_LIMIT, update)
}

pub(crate) fn locked_update_with_limit<T>(
    path: &str,
    limit: usize,
    update: impl FnOnce(&str) -> Result<(T, Vec<u8>), String>,
) -> Result<T, String> {
    let target = write_target(Path::new(path))?;
    let target_path = target
        .to_str()
        .ok_or_else(|| format!("{} is not valid UTF-8", target.display()))?;
    create_parent(&target)?;
    let mut lock_path = target.as_os_str().to_owned();
    lock_path.push(".lock");
    let lock_path = PathBuf::from(lock_path);
    // The lock file is never renamed or removed: all writers must lock the same inode.
    let lock = OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW)
        .open(&lock_path)
        .map_err(|error| format!("open {}: {error}", lock_path.display()))?;
    loop {
        match rustix::fs::flock(&lock, rustix::fs::FlockOperation::LockExclusive) {
            Ok(()) => break,
            Err(rustix::io::Errno::INTR) => continue,
            Err(error) => return Err(format!("lock {}: {error}", lock_path.display())),
        }
    }
    let (value, raw) = update(target_path)?;
    atomic_write_target(&target, &raw, limit)?;
    Ok(value)
}

/// Preserve existing symlinks; dangling or unresolvable links are not safe to replace.
fn write_target(path: &Path) -> Result<PathBuf, String> {
    match std::fs::symlink_metadata(path) {
        Ok(metadata) if metadata.file_type().is_symlink() => std::fs::canonicalize(path)
            .map_err(|error| format!("resolve {}: {error}", path.display())),
        Ok(_) => Ok(path.to_owned()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(path.to_owned()),
        Err(error) => Err(format!("inspect {}: {error}", path.display())),
    }
}

fn create_parent(target: &Path) -> Result<&Path, String> {
    let parent = target
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(parent)
        .map_err(|error| format!("create {}: {error}", parent.display()))?;
    Ok(parent)
}

fn atomic_write_target(target: &Path, raw: &[u8], limit: usize) -> Result<(), String> {
    static NEXT_TEMP: AtomicU64 = AtomicU64::new(0);
    if raw.len() > limit {
        return Err(format!(
            "{} would exceed {} KiB; nothing was written",
            target.display(),
            limit / 1024
        ));
    }
    let parent = create_parent(target)?;
    let (temp, mut file) = loop {
        let sequence = NEXT_TEMP.fetch_add(1, Ordering::Relaxed);
        let temp = parent.join(format!(".delux-{}-{sequence}.tmp", std::process::id()));
        match OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&temp)
        {
            Ok(file) => break (temp, file),
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(error) => return Err(format!("create {}: {error}", temp.display())),
        }
    };
    let result = (|| {
        file.write_all(raw)
            .map_err(|error| format!("write {}: {error}", temp.display()))?;
        file.sync_all()
            .map_err(|error| format!("sync {}: {error}", temp.display()))?;
        std::fs::rename(&temp, target)
            .map_err(|error| format!("rename {}: {error}", target.display()))
    })();
    if result.is_err() {
        let _ = std::fs::remove_file(&temp);
    }
    result
}

impl State {
    pub(crate) fn apply(&mut self, change: StateChange<'_>) -> Result<(), String> {
        match change {
            StateChange::Groups(change) => self.groups.apply(change)?,
            StateChange::UseComputer(host) | StateChange::HideComputer(host) => {
                let entries = if matches!(change, StateChange::HideComputer(_)) {
                    if host.destination.is_none() {
                        return Err("The local computer cannot be hidden".into());
                    }
                    &mut self.computers.hidden
                } else {
                    &mut self.computers.used
                };
                if let Some(saved) = entries
                    .iter_mut()
                    .find(|saved| saved.key == host.key && saved.destination == host.destination)
                {
                    saved.clone_from(host);
                } else {
                    entries.push(host.clone());
                }
            }
            StateChange::RestoreComputer(host) => {
                self.computers
                    .hidden
                    .retain(|saved| saved.key != host.key || saved.destination != host.destination);
            }
            StateChange::TogglePin { worker, session } => {
                self.toggle_pin(worker, session);
            }
            StateChange::RenamePin { worker, from, to } => {
                let mut moved = false;
                self.pins.retain_mut(|pin| {
                    if pin.worker != worker || (pin.session != from && pin.session != to) {
                        return true;
                    }
                    if pin.session == from && !moved {
                        to.clone_into(&mut pin.session);
                        moved = true;
                        return true;
                    }
                    false
                });
            }
            StateChange::SetLauncher(launcher) => {
                self.launcher = Some(launcher.normalized());
            }
            StateChange::SetWorkspacesEnabled(enabled) => self.remember_workspaces = enabled,
            StateChange::RememberWorkspaceHost(host) => {
                if !self
                    .workspace_recorders
                    .iter()
                    .any(|h| h.key == host.key && h.destination == host.destination)
                {
                    self.workspace_recorders.push(host.clone());
                }
            }
            StateChange::WorkspaceRecorderDisabled(host) => {
                self.workspace_recorders
                    .retain(|h| h.key != host.key || h.destination != host.destination);
            }
            StateChange::MergeWorkspaces { host, records } => {
                // A successful remote snapshot is authoritative for this host,
                // including records forgotten by another Delux client.
                self.workspaces.retain(|saved| {
                    saved.host.key != host.key
                        || saved.host.destination != host.destination
                        || records.iter().any(|record| record.id == saved.record.id)
                });
                for record in records {
                    if let Some(saved) = self.workspaces.iter_mut().find(|saved| {
                        saved.host.key == host.key
                            && saved.host.destination == host.destination
                            && saved.record.id == record.id
                    }) {
                        saved.record.clone_from(record);
                        saved.host.clone_from(host);
                    } else {
                        self.workspaces.push(SavedWorkspace {
                            host: host.clone(),
                            record: record.clone(),
                        });
                    }
                }
            }
            StateChange::ForgetWorkspace { host, id } => {
                self.workspaces.retain(|saved| {
                    saved.host.key != host.key
                        || saved.host.destination != host.destination
                        || saved.record.id != id
                });
            }
        }
        Ok(())
    }

    pub fn is_pinned(&self, worker: &str, session: &str) -> bool {
        self.pins
            .iter()
            .any(|pin| pin.worker == worker && pin.session == session)
    }

    /// Toggles one computer/session-name pair, preserving insertion order.
    pub fn toggle_pin(&mut self, worker: &str, session: &str) -> bool {
        if self.is_pinned(worker, session) {
            self.pins
                .retain(|pin| pin.worker != worker || pin.session != session);
            false
        } else {
            self.pins.push(Pin {
                worker: worker.into(),
                session: session.into(),
            });
            true
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::groups::{GroupId, SessionKey};
    use crate::launcher::LaunchMode;
    use crate::test_support::{EnvVar, TempDir, env_read, env_write};
    use std::io::Read;
    use std::os::unix::fs::{PermissionsExt, symlink};
    use std::process::{Command, Stdio};

    #[test]
    fn computer_preferences_keep_exact_routes_and_organization_on_restart() {
        let dir = TempDir::new();
        let path = dir.path().join("state.json");
        let path = path.to_str().unwrap();
        let host = WorkspaceHost {
            key: "box".into(),
            name: "Box".into(),
            destination: Some("alice@box".into()),
        };
        let alternate = WorkspaceHost {
            destination: Some("bob@box".into()),
            ..host.clone()
        };
        assert_eq!(
            load_state(path).unwrap().computers,
            ComputerPreferences::default()
        );
        update_state(
            path,
            StateChange::TogglePin {
                worker: "box",
                session: "work",
            },
        )
        .unwrap();
        update_state(path, StateChange::RememberWorkspaceHost(&host)).unwrap();
        update_state(path, StateChange::Groups(GroupChange::SetEnabled(true))).unwrap();
        update_state(
            path,
            StateChange::MergeWorkspaces {
                host: &host,
                records: &[workspace_record(1)],
            },
        )
        .unwrap();
        update_state(
            path,
            StateChange::Groups(GroupChange::Create {
                name: "Project",
                sessions: &[SessionKey {
                    worker: "box".into(),
                    session: "work".into(),
                }],
            }),
        )
        .unwrap();
        let before = load_state(path).unwrap();
        let preferences = std::fs::read(path).unwrap();
        update_state(path, StateChange::UseComputer(&host)).unwrap();
        update_state(path, StateChange::HideComputer(&host)).unwrap();
        update_state(path, StateChange::HideComputer(&alternate)).unwrap();
        let hidden = load_state(path).unwrap();
        assert_eq!(hidden.computers.used, vec![host.clone()]);
        assert_eq!(
            hidden.computers.hidden,
            vec![host.clone(), alternate.clone()]
        );
        assert_eq!(hidden.pins, before.pins);
        assert_eq!(hidden.groups, before.groups);
        assert_eq!(hidden.workspace_recorders, before.workspace_recorders);
        assert_eq!(std::fs::read(path).unwrap(), preferences);
        update_state(path, StateChange::RestoreComputer(&alternate)).unwrap();
        let restored = load_state(path).unwrap();
        assert_eq!(restored.computers.used, vec![host.clone()]);
        assert_eq!(restored.computers.hidden, vec![host.clone()]);
        let renamed = WorkspaceHost {
            name: "Renamed".into(),
            ..host.clone()
        };
        update_state(path, StateChange::UseComputer(&renamed)).unwrap();
        update_state(path, StateChange::RestoreComputer(&renamed)).unwrap();
        let restored = load_state(path).unwrap();
        assert_eq!(restored.computers.used, vec![renamed]);
        assert!(restored.computers.hidden.is_empty());
        update_state(
            path,
            StateChange::TogglePin {
                worker: "other",
                session: "new",
            },
        )
        .unwrap();
        assert_eq!(load_state(path).unwrap().computers, restored.computers);
        let raw: serde_json::Value = serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap();
        assert!(raw.get("computers").is_none());
        assert_eq!(load_state(path).unwrap().workspaces, before.workspaces);
    }

    #[test]
    fn computer_preferences_reject_hiding_local_without_writing() {
        let dir = TempDir::new();
        let path = dir.path().join("state.json");
        let path = path.to_str().unwrap();
        let local = WorkspaceHost::from_worker(&crate::workers::local_worker());
        assert!(
            State::default()
                .apply(StateChange::HideComputer(&local))
                .is_err()
        );
        assert!(update_state(path, StateChange::HideComputer(&local)).is_err());
        assert!(!Path::new(&format!("{path}.computers.json")).exists());
        assert!(load_state(path).unwrap().computers.hidden.is_empty());
    }

    #[test]
    fn malformed_computer_preferences_are_preserved_and_isolated() {
        let dir = TempDir::new();
        let path = dir.path().join("state.json");
        let path = path.to_str().unwrap();
        let catalog = format!("{path}.computers.json");
        let host = WorkspaceHost {
            key: "box".into(),
            name: "Box".into(),
            destination: Some("user@box".into()),
        };
        for raw in [
            "{broken",
            r#"{"used":[]}"#,
            r#"{"used":[],"hidden":[{"key":"local","name":"Local","destination":null}]}"#,
            r#"{"used":[{"key":"box","name":"Box","destination":"-option"}],"hidden":[]}"#,
        ] {
            std::fs::write(&catalog, raw).unwrap();
            assert!(load_state(path).is_err());
            let loaded = load_picker_state(path).unwrap();
            assert!(
                loaded
                    .storage_errors
                    .iter()
                    .any(|error| error.contains(&catalog))
            );
            for change in [
                StateChange::UseComputer(&host),
                StateChange::HideComputer(&host),
                StateChange::RestoreComputer(&host),
            ] {
                assert!(update_state(path, change).is_err());
                assert_eq!(std::fs::read_to_string(&catalog).unwrap(), raw);
            }
            update_state(path, StateChange::SetLauncher(&Launcher::default())).unwrap();
            update_state(path, StateChange::Groups(GroupChange::SetEnabled(true))).unwrap();
            assert_eq!(std::fs::read_to_string(&catalog).unwrap(), raw);
        }
        std::fs::remove_file(&catalog).unwrap();
        std::fs::write(path, "{broken preferences").unwrap();
        let saved = update_state(path, StateChange::UseComputer(&host)).unwrap();
        assert_eq!(saved.computers.used, vec![host.clone()]);
        assert_eq!(
            std::fs::read_to_string(path).unwrap(),
            "{broken preferences"
        );
        assert_eq!(load_picker_state(path).unwrap().computers.used, vec![host]);
    }
    #[test]
    fn legacy_state_defaults_to_shell_without_rewriting_history() {
        let dir = TempDir::new();
        let path = dir.path().join("state.json");
        let path = path.to_str().unwrap();
        let raw = r#"{"pins":[{"computer":"local","session":"work"}],"recent":[{"computer":"old","session":"past"}]}"#;
        std::fs::write(path, raw).unwrap();
        let legacy = load_state(path).unwrap();
        assert_eq!(legacy.launcher, None);
        assert_eq!(
            legacy.launcher.clone().unwrap_or_default().mode,
            LaunchMode::Shell
        );
        assert_eq!(std::fs::read_to_string(path).unwrap(), raw);
        let launcher = Launcher {
            mode: LaunchMode::ResumeOmp,
            profile: "work".into(),
            command: "discarded command".into(),
        };
        let saved = update_state(path, StateChange::SetLauncher(&launcher)).unwrap();
        assert_eq!(saved.pins, legacy.pins);
        assert_eq!(saved.recent, legacy.recent);
        assert_eq!(saved.launcher, Some(launcher.normalized()));
        assert_eq!(load_state(path).unwrap(), saved);
        let saved = update_state(
            path,
            StateChange::TogglePin {
                worker: "remote",
                session: "other",
            },
        )
        .unwrap();
        assert_eq!(saved.launcher, Some(launcher.normalized()));
        assert_eq!(saved.recent, legacy.recent);
        assert!(saved.is_pinned("local", "work"));
        assert!(saved.is_pinned("remote", "other"));
        let shell = Launcher::default();
        let shell_saved = update_state(path, StateChange::SetLauncher(&shell)).unwrap();
        assert_eq!(shell_saved.launcher, Some(shell));
        assert_eq!(shell_saved.pins, saved.pins);
        assert_eq!(shell_saved.recent, saved.recent);
        assert_eq!(load_state(path).unwrap(), shell_saved);
    }

    #[test]
    fn malformed_saved_launchers_refuse_load_and_all_updates() {
        let dir = TempDir::new();
        let path = dir.path().join("state.json");
        let path = path.to_str().unwrap();
        let mut invalid = vec![
            serde_json::json!({}),
            serde_json::json!([]),
            serde_json::json!(["omp", "", ""]),
            serde_json::json!("omp"),
            serde_json::json!({"mode": "unknown"}),
            serde_json::json!({"mode": "omp", "profile": "../escape"}),
            serde_json::json!({"mode": "omp", "profile": "$(touch marker)"}),
            serde_json::json!({"mode": "omp", "profile": "a\nb"}),
            serde_json::json!({"mode": "omp", "profile": null}),
            serde_json::json!({"mode": "omp", "unexpected": true}),
            serde_json::json!({"mode": "custom", "command": ""}),
            serde_json::json!({"mode": "custom", "command": "   "}),
            serde_json::json!({"mode": "custom", "command": "a\nb"}),
            serde_json::json!({"mode": "custom", "command": "a\u{0}b"}),
            serde_json::json!({"mode": "custom", "command": false}),
        ];
        invalid.push(serde_json::json!({"mode": "omp", "profile": "a".repeat(65)}));
        invalid.push(serde_json::json!({"mode": "custom", "command": "a".repeat(4097)}));
        for launcher in invalid {
            let raw = serde_json::to_vec(&serde_json::json!({
                "pins": [{"computer": "local", "session": "work"}],
                "recent": [{"computer": "old", "session": "past"}],
                "launcher": launcher,
            }))
            .unwrap();
            std::fs::write(path, &raw).unwrap();
            assert!(load_state(path).is_err(), "accepted {launcher}");
            for change in [
                StateChange::TogglePin {
                    worker: "remote",
                    session: "other",
                },
                StateChange::SetLauncher(&Launcher::default()),
            ] {
                assert!(update_state(path, change).is_err());
                assert_eq!(std::fs::read(path).unwrap(), raw);
            }
        }
    }

    #[test]
    fn invalid_launcher_updates_preserve_existing_state() {
        let dir = TempDir::new();
        let path = dir.path().join("state.json");
        let path = path.to_str().unwrap();
        let saved = update_state(
            path,
            StateChange::TogglePin {
                worker: "local",
                session: "work",
            },
        )
        .unwrap();
        let raw = std::fs::read(path).unwrap();
        for launcher in [
            Launcher {
                mode: LaunchMode::Custom,
                ..Launcher::default()
            },
            Launcher {
                mode: LaunchMode::Omp,
                profile: "../escape".into(),
                command: String::new(),
            },
        ] {
            assert!(update_state(path, StateChange::SetLauncher(&launcher)).is_err());
            assert_eq!(std::fs::read(path).unwrap(), raw);
            assert_eq!(load_state(path).unwrap(), saved);
        }
    }

    #[test]
    fn session_rename_moves_pins_in_place_without_duplicates_or_touching_groups() {
        let dir = TempDir::new();
        let path = dir.path().join("state.json");
        let path = path.to_str().unwrap();
        let raw = serde_json::json!({
            "pins": [
                {"computer": "local", "session": "first"},
                {"computer": "local", "session": "new"},
                {"computer": "remote", "session": "old"},
                {"computer": "local", "session": "old"},
            ],
            "recent": [{"computer": "local", "session": "old"}],
        });
        std::fs::write(path, serde_json::to_vec(&raw).unwrap()).unwrap();
        let groups = format!("{path}.groups.json");
        let rename = |from, to| StateChange::RenamePin {
            worker: "local",
            from,
            to,
        };
        let saved = update_state(path, rename("old", "new")).unwrap();
        let pins: Vec<_> = saved
            .pins
            .iter()
            .map(|pin| (pin.worker.as_str(), pin.session.as_str()))
            .collect();
        assert_eq!(
            pins,
            [("local", "first"), ("remote", "old"), ("local", "new")]
        );
        assert_eq!(saved.recent, load_state(path).unwrap().recent);
        assert_eq!(saved.recent[0].session, "old");
        assert!(!Path::new(&groups).exists());
        // An unpinned session clears a stale pin for its new name.
        let saved = update_state(path, rename("missing", "first")).unwrap();
        assert!(!saved.is_pinned("local", "first"));
        assert!(saved.is_pinned("local", "new") && saved.is_pinned("remote", "old"));
        assert_eq!(load_state(path).unwrap(), saved);
    }

    #[test]
    fn default_path_uses_xdg_then_home() {
        let _env = env_write();
        let home = TempDir::new();
        let xdg = home.path().join("xdg");
        let _home = EnvVar::set("HOME", home.path());
        let _xdg = EnvVar::set("XDG_STATE_HOME", &xdg);
        assert_eq!(
            default_state_path().unwrap(),
            xdg.join("delux/state.json").to_str().unwrap()
        );
        let _empty_xdg = EnvVar::set("XDG_STATE_HOME", "");
        assert_eq!(
            default_state_path().unwrap(),
            home.path()
                .join(".local/state/delux/state.json")
                .to_str()
                .unwrap()
        );
        let _no_xdg = EnvVar::remove("XDG_STATE_HOME");
        assert_eq!(
            default_state_path().unwrap(),
            home.path()
                .join(".local/state/delux/state.json")
                .to_str()
                .unwrap()
        );
        let _no_home = EnvVar::remove("HOME");
        assert!(default_state_path().is_err());
        let _xdg_without_home = EnvVar::set("XDG_STATE_HOME", &xdg);
        assert_eq!(
            default_state_path().unwrap(),
            xdg.join("delux/state.json").to_str().unwrap()
        );
    }

    #[test]
    fn state_rejects_invalid_shapes_and_accepts_bounded_utf8() {
        let dir = TempDir::new();
        let path = dir.path().join("state.json");
        let path = path.to_str().unwrap();
        assert_eq!(load_state(path).unwrap(), State::default());
        let mut invalid: Vec<Vec<u8>> = [
            "",
            "null",
            "[]",
            "[[],[]]",
            "42",
            "{} {}",
            r#"{"pins":[],"recent":[],"unknown":true}"#,
            r#"{"pins":{},"recent":[]}"#,
            r#"{"pins":null,"recent":[]}"#,
            r#"{"pins":[],"recent":null}"#,
            r#"{"pins":[{"computer":"example","session":"work","unknown":true}],"recent":[]}"#,
            r#"{"pins":[],"recent":[{"computer":"example","session":"work","unknown":true}]}"#,
            r#"{"pins":[],"recent":[{"computer":"example","session":"work","at":1}]}"#,
            r#"{"pins":[["example","work"]],"recent":[]}"#,
            r#"{"pins":[],"recent":[["example","work"]]}"#,
            r#"{"pins":[{"computer":null,"session":"work"}],"recent":[]}"#,
            r#"{"pins":[],"recent":[{"computer":"example","session":null}]}"#,
            r#"{"favorites":[],"recent":[]}"#,
            r#"{"pins":[{"worker":"example","session":"work"}],"recent":[]}"#,
            r#"{"pins":[],"recent":[{"worker":"example","session":"work"}]}"#,
        ]
        .iter()
        .map(|raw| raw.as_bytes().to_vec())
        .collect();
        invalid.push(b"{\"pins\":[\"\xff\"],\"recent\":[]}".to_vec());
        invalid.push(format!("{}{{}}", " ".repeat(64 * 1024)).into_bytes());
        for (index, raw) in invalid.iter().enumerate() {
            std::fs::write(path, raw).unwrap();
            assert!(
                load_state(path).is_err(),
                "accepted invalid state case {index}"
            );
        }
        let raw = r#"{"pins":[],"recent":[]}"#;
        std::fs::write(path, format!("{raw}{}", " ".repeat(64 * 1024 - raw.len()))).unwrap();
        assert_eq!(load_state(path).unwrap(), State::default());
    }

    #[test]
    fn state_round_trip_is_private_and_atomic() {
        let dir = TempDir::new();
        let parent = dir.path().join("nested/delux");
        let path = parent.join("state.json");
        let path = path.to_str().unwrap();
        update_state(
            path,
            StateChange::TogglePin {
                worker: "local",
                session: "work name",
            },
        )
        .unwrap();
        let state = update_state(
            path,
            StateChange::TogglePin {
                worker: "remote",
                session: "日本語",
            },
        )
        .unwrap();
        assert_eq!(load_state(path).unwrap(), state);
        let serialized: serde_json::Value =
            serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap();
        assert_eq!(
            serialized,
            serde_json::json!({
                "pins": [
                    {"computer": "local", "session": "work name"},
                    {"computer": "remote", "session": "日本語"},
                ],
                "recent": [],
            }),
        );
        assert!(std::fs::read(path).unwrap().ends_with(b"\n"));
        assert_eq!(
            std::fs::metadata(path).unwrap().permissions().mode() & 0o777,
            0o600
        );
        for directory in [&parent, &dir.path().join("nested")] {
            assert_eq!(
                std::fs::metadata(directory).unwrap().permissions().mode() & 0o777,
                0o700
            );
        }
        let state = update_state(
            path,
            StateChange::TogglePin {
                worker: "local",
                session: "work name",
            },
        )
        .unwrap();
        assert_eq!(load_state(path).unwrap(), state);
    }

    #[test]
    fn failed_atomic_write_removes_its_temporary_file() {
        let dir = TempDir::new();
        let target = dir.path().join("directory");
        std::fs::create_dir(&target).unwrap();
        assert!(atomic_write_target(&target, b"unused", FILE_LIMIT).is_err());
        assert!(target.is_dir());
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 1);
    }

    #[test]
    fn symlinked_configuration_and_state_update_the_destination() {
        let dir = TempDir::new();
        let stored = dir.path().join("stored");
        std::fs::create_dir(&stored).unwrap();
        for (filename, raw) in [
            ("cli.json", r#"{"hosts":{},"ignore":[]}"#),
            ("state.json", r#"{"pins":[],"recent":[]}"#),
        ] {
            let target = stored.join(filename);
            let link = dir.path().join(filename);
            let relative = Path::new("stored").join(filename);
            std::fs::write(&target, raw).unwrap();
            symlink(&relative, &link).unwrap();
            let mut original = std::fs::File::open(&target).unwrap();
            let path = link.to_str().unwrap();
            if filename == "cli.json" {
                crate::workers::save_host_mapping(path, "node", "node", "alice@host").unwrap();
                let config = crate::workers::load_config(target.to_str().unwrap()).unwrap();
                assert_eq!(config.hosts["node"], "alice@host");
            } else {
                let state = update_state(
                    path,
                    StateChange::TogglePin {
                        worker: "node",
                        session: "main",
                    },
                )
                .unwrap();
                assert!(state.is_pinned("node", "main"));
                assert_eq!(load_state(target.to_str().unwrap()).unwrap(), state);
            }
            assert_eq!(std::fs::read_link(&link).unwrap(), relative);
            let mut old_contents = String::new();
            original.read_to_string(&mut old_contents).unwrap();
            assert_eq!(old_contents, raw);
        }
    }

    #[test]
    fn updates_refuse_unresolvable_symlinks() {
        let dir = TempDir::new();
        for (name, destination) in [("dangling", "missing"), ("loop", "loop")] {
            let link = dir.path().join(name);
            symlink(destination, &link).unwrap();
            let replaced = locked_update(link.to_str().unwrap(), |_| {
                Ok(((), b"replacement".to_vec()))
            });
            assert!(replaced.is_err());
            assert_eq!(std::fs::read_link(&link).unwrap(), Path::new(destination));
        }
        assert!(!dir.path().join("missing").exists());
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 2);
    }

    #[test]
    fn updates_keep_reading_and_writing_the_resolved_symlink_target() {
        let dir = TempDir::new();
        let first = dir.path().join("first.json");
        let second = dir.path().join("second.json");
        let first_raw = r#"{"pins":[{"computer":"first","session":"main"}],"recent":[]}"#;
        let second_raw = r#"{"pins":[{"computer":"second","session":"main"}],"recent":[]}"#;
        std::fs::write(&first, first_raw).unwrap();
        std::fs::write(&second, second_raw).unwrap();
        let link = dir.path().join("state.json");
        symlink("first.json", &link).unwrap();
        let state = locked_update(link.to_str().unwrap(), |target| {
            // Repoint after resolution but before reading: the transaction must
            // read and replace the original target, never mix the two files.
            let next = dir.path().join("next");
            symlink("second.json", &next).unwrap();
            std::fs::rename(&next, &link).unwrap();
            let mut state = load_state(target)?;
            state.toggle_pin("added", "main");
            let raw = serde_json::to_vec(&state).unwrap();
            Ok((state, raw))
        })
        .unwrap();
        assert_eq!(std::fs::read_to_string(&second).unwrap(), second_raw);
        let saved = load_state(first.to_str().unwrap()).unwrap();
        assert_eq!(saved, state);
        assert_eq!(saved.pins.len(), 2);
        assert!(saved.is_pinned("first", "main") && saved.is_pinned("added", "main"));
    }

    #[test]
    fn updates_refuse_state_that_became_unreadable() {
        let dir = TempDir::new();
        let path = dir.path().join("state.json");
        let path = path.to_str().unwrap();
        assert_eq!(load_state(path).unwrap(), State::default());
        let raw = r#"{"pins":"damaged","recent":[]}"#;
        std::fs::write(path, raw).unwrap();
        let change = StateChange::TogglePin {
            worker: "node",
            session: "main",
        };
        assert!(update_state(path, change).is_err());
        assert_eq!(std::fs::read_to_string(path).unwrap(), raw);
        std::fs::remove_file(path).unwrap();
        std::fs::create_dir(path).unwrap();
        assert!(update_state(path, change).is_err());
        assert!(Path::new(path).is_dir());
    }

    #[test]
    fn updates_never_write_state_that_loading_would_refuse() {
        let dir = TempDir::new();
        let path = dir.path().join("state.json");
        let path = path.to_str().unwrap();
        let pin = StateChange::TogglePin {
            worker: "node",
            session: "main",
        };
        let saved = update_state(path, pin).unwrap();
        let raw = std::fs::read(path).unwrap();
        let oversized = "x".repeat(FILE_LIMIT);
        let change = StateChange::TogglePin {
            worker: "node",
            session: &oversized,
        };
        assert!(update_state(path, change).is_err());
        assert_eq!(std::fs::read(path).unwrap(), raw);
        assert_eq!(load_state(path).unwrap(), saved);
        assert!(!update_state(path, pin).unwrap().is_pinned("node", "main"));
    }

    #[test]
    #[ignore = "subprocess fixture for concurrent_processes_preserve_pins_through_symlinks"]
    fn concurrent_state_writer_process() {
        let _env = env_read();
        let path = std::env::var_os("DELUX_STATE_TEST_PATH").expect("writer fixture path");
        let worker = std::env::var("DELUX_STATE_TEST_WORKER").unwrap();
        std::io::stdin().read_exact(&mut [0]).unwrap();
        let launcher = Launcher {
            mode: LaunchMode::Omp,
            profile: "concurrent".into(),
            command: String::new(),
        };
        for index in 0..8 {
            update_state(
                path.to_str().unwrap(),
                StateChange::TogglePin {
                    worker: &worker,
                    session: &index.to_string(),
                },
            )
            .unwrap();
            if worker == "0" {
                update_state(path.to_str().unwrap(), StateChange::SetLauncher(&launcher)).unwrap();
            }
            let host = WorkspaceHost {
                key: format!("{worker}-{index}"),
                name: worker.clone(),
                destination: Some(format!("user@host-{worker}")),
            };
            update_state(path.to_str().unwrap(), StateChange::UseComputer(&host)).unwrap();
            update_state(path.to_str().unwrap(), StateChange::HideComputer(&host)).unwrap();
        }
    }

    #[test]
    fn concurrent_processes_preserve_pins_through_symlinks() {
        let _env = env_read();
        let dir = TempDir::new();
        let path = dir.path().join("state.json");
        update_state(
            path.to_str().unwrap(),
            StateChange::TogglePin {
                worker: "original",
                session: "main",
            },
        )
        .unwrap();
        let alias = dir.path().join("alias.json");
        symlink("state.json", &alias).unwrap();
        let mut children: Vec<_> = (0..4)
            .map(|index| {
                Command::new(std::env::current_exe().unwrap())
                    .args([
                        "--exact",
                        "state::tests::concurrent_state_writer_process",
                        "--test-threads=1",
                        "--ignored",
                    ])
                    .env(
                        "DELUX_STATE_TEST_PATH",
                        if index % 2 == 0 { &path } else { &alias },
                    )
                    .env("DELUX_STATE_TEST_WORKER", index.to_string())
                    .stdin(Stdio::piped())
                    .stdout(Stdio::null())
                    .stderr(Stdio::piped())
                    .spawn()
                    .unwrap()
            })
            .collect();
        for child in &mut children {
            child.stdin.take().unwrap().write_all(b"x").unwrap();
        }
        for child in children {
            let output = child.wait_with_output().unwrap();
            assert!(
                output.status.success(),
                "{}",
                String::from_utf8_lossy(&output.stderr)
            );
        }
        let state = load_state(path.to_str().unwrap()).unwrap();
        assert_eq!(state.pins.len(), 33);
        assert!(state.is_pinned("original", "main"));
        assert!(state.recent.is_empty());
        for worker in 0..4 {
            for index in 0..8 {
                let host = WorkspaceHost {
                    key: format!("{worker}-{index}"),
                    name: worker.to_string(),
                    destination: Some(format!("user@host-{worker}")),
                };
                assert!(state.computers.used.contains(&host));
                assert!(state.computers.hidden.contains(&host));
            }
        }
        assert_eq!(
            state.launcher,
            Some(Launcher {
                mode: LaunchMode::Omp,
                profile: "concurrent".into(),
                command: String::new(),
            })
        );
        for index in 0..4 {
            let worker = index.to_string();
            for session in 0..8 {
                assert!(state.is_pinned(&worker, &session.to_string()));
            }
        }
        assert!(
            std::fs::symlink_metadata(alias)
                .unwrap()
                .file_type()
                .is_symlink()
        );
    }

    #[test]
    fn toggling_pins_preserves_insertion_order() {
        let mut state = State::default();
        assert!(!state.is_pinned("a", "one"));
        assert!(state.toggle_pin("a", "one"));
        assert!(state.toggle_pin("b", "one"));
        assert!(state.toggle_pin("a", "two"));
        assert!(state.is_pinned("a", "one"));
        assert!(!state.toggle_pin("a", "one"));
        assert!(!state.is_pinned("a", "one"));
        assert!(state.toggle_pin("a", "one"));
        let pairs: Vec<_> = state
            .pins
            .iter()
            .map(|pin| (pin.worker.as_str(), pin.session.as_str()))
            .collect();
        assert_eq!(pairs, [("b", "one"), ("a", "two"), ("a", "one")]);
        state.pins.push(state.pins[2].clone());
        assert!(!state.toggle_pin("a", "one"));
        assert_eq!(state.pins.len(), 2);
    }

    #[test]
    fn legacy_recents_survive_pin_updates_without_becoming_pins() {
        let dir = TempDir::new();
        let path = dir.path().join("state.json");
        let path = path.to_str().unwrap();
        let raw = r#"{"pins":[],"recent":[{"computer":"old","session":"work"}]}"#;
        std::fs::write(path, raw).unwrap();
        let original = load_state(path).unwrap();
        let saved = update_state(
            path,
            StateChange::TogglePin {
                worker: "new",
                session: "main",
            },
        )
        .unwrap();
        assert_eq!(saved.recent, original.recent);
        assert!(!saved.is_pinned("old", "work"));
        assert!(saved.is_pinned("new", "main"));
        assert_eq!(load_state(path).unwrap(), saved);
    }

    fn workspace_record(index: usize) -> crate::workspaces::Record {
        use crate::workspaces::{Identity, Pane, Record, Window};
        Record {
            id: format!("{index:064x}"),
            name: format!("work-{index}"),
            session: Identity {
                id: format!("${index}"),
                server_pid: 12,
                server_start: 34,
                socket_path: "/tmp/tmux-test/default".into(),
                created: 56,
            },
            windows: vec![Window {
                name: "shell".into(),
                layout: "b25e,80x24,0,0,0".into(),
                active: true,
                panes: vec![Pane {
                    id: "%0".into(),
                    directory: "/tmp".into(),
                    active: true,
                    omp: None,
                }],
            }],
            updated: 78,
            lineage: None,
        }
    }

    #[test]
    fn workspace_catalog_exceeding_preferences_budget_preserves_pin_updates() {
        let dir = TempDir::new();
        let path = dir.path().join("state.json");
        let path = path.to_str().unwrap();
        let host = WorkspaceHost {
            key: "box".into(),
            name: "Box".into(),
            destination: None,
        };
        let records: Vec<_> = (0..64)
            .map(|index| {
                let mut record = workspace_record(index);
                record.windows[0].panes[0].directory = format!("/tmp/{}", "x".repeat(2048));
                record
            })
            .collect();
        update_state(
            path,
            StateChange::MergeWorkspaces {
                host: &host,
                records: &records,
            },
        )
        .unwrap();
        let catalog = format!("{path}.workspaces.json");
        let metadata = std::fs::metadata(&catalog).unwrap();
        assert!(metadata.len() > FILE_LIMIT as u64);
        assert_eq!(metadata.permissions().mode() & 0o777, 0o600);
        update_state(
            path,
            StateChange::TogglePin {
                worker: "box",
                session: "important",
            },
        )
        .unwrap();
        let saved = load_state(path).unwrap();
        assert!(saved.is_pinned("box", "important"));
        assert_eq!(
            saved
                .workspaces
                .iter()
                .map(|saved| &saved.record)
                .collect::<Vec<_>>(),
            records.iter().collect::<Vec<_>>()
        );
        assert!(std::fs::metadata(path).unwrap().len() < FILE_LIMIT as u64);
    }

    #[test]
    fn workspace_catalog_migrates_legacy_records_through_state_symlinks() {
        let dir = TempDir::new();
        let path = dir.path().join("state.json");
        let alias = dir.path().join("alias.json");
        let saved = SavedWorkspace {
            host: WorkspaceHost {
                key: "box".into(),
                name: "Box".into(),
                destination: None,
            },
            record: workspace_record(1),
        };
        std::fs::write(
            &path,
            serde_json::to_vec(&serde_json::json!({
                "pins": [], "recent": [], "workspaces": [&saved],
            }))
            .unwrap(),
        )
        .unwrap();
        symlink(&path, &alias).unwrap();
        update_state(
            alias.to_str().unwrap(),
            StateChange::SetWorkspacesEnabled(true),
        )
        .unwrap();
        let loaded = load_state(path.to_str().unwrap()).unwrap();
        assert!(loaded.remember_workspaces);
        assert_eq!(loaded.workspaces, vec![saved]);
        assert_eq!(load_state(alias.to_str().unwrap()).unwrap(), loaded);
        let preferences: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        assert!(preferences.get("workspaces").is_none());
    }

    #[test]
    fn workspace_snapshot_removes_only_records_forgotten_on_that_host() {
        let dir = TempDir::new();
        let path = dir.path().join("state.json");
        let path = path.to_str().unwrap();
        let first = WorkspaceHost {
            key: "first".into(),
            name: "First".into(),
            destination: None,
        };
        let other = WorkspaceHost {
            key: "other".into(),
            name: "Other".into(),
            destination: Some("other".into()),
        };
        let records = [workspace_record(1), workspace_record(2)];
        update_state(
            path,
            StateChange::MergeWorkspaces {
                host: &first,
                records: &records,
            },
        )
        .unwrap();
        update_state(
            path,
            StateChange::MergeWorkspaces {
                host: &other,
                records: &records[..1],
            },
        )
        .unwrap();
        update_state(
            path,
            StateChange::MergeWorkspaces {
                host: &first,
                records: &records[1..],
            },
        )
        .unwrap();
        assert_eq!(
            load_state(path).unwrap().workspaces,
            vec![
                SavedWorkspace {
                    host: first,
                    record: records[1].clone()
                },
                SavedWorkspace {
                    host: other,
                    record: records[0].clone()
                },
            ]
        );
    }

    #[test]
    fn workspace_opt_in_and_pending_disable_survive_other_preference_updates() {
        let dir = TempDir::new();
        let path = dir.path().join("state.json");
        let path = path.to_str().unwrap();
        let host = WorkspaceHost {
            key: "box".into(),
            name: "Box".into(),
            destination: Some("alice@box".into()),
        };
        update_state(path, StateChange::SetWorkspacesEnabled(true)).unwrap();
        update_state(path, StateChange::RememberWorkspaceHost(&host)).unwrap();
        update_state(
            path,
            StateChange::TogglePin {
                worker: "box",
                session: "work",
            },
        )
        .unwrap();
        let saved = load_state(path).unwrap();
        assert!(saved.remember_workspaces && saved.is_pinned("box", "work"));
        assert_eq!(saved.workspace_recorders, vec![host.clone()]);
        update_state(path, StateChange::SetWorkspacesEnabled(false)).unwrap();
        assert_eq!(
            load_state(path).unwrap().workspace_recorders,
            vec![host.clone()]
        );
        update_state(path, StateChange::WorkspaceRecorderDisabled(&host)).unwrap();
        let saved = load_state(path).unwrap();
        assert!(!saved.remember_workspaces);
        assert!(saved.workspace_recorders.is_empty() && saved.is_pinned("box", "work"));
    }

    #[test]
    fn experimental_groups_toggle_is_durable_and_preserves_local_organization() {
        let dir = TempDir::new();
        let path = dir.path().join("state.json");
        let path = path.to_str().unwrap();
        let clean = load_state(path).unwrap();
        assert!(!clean.groups.enabled);
        assert!(!Path::new(&format!("{path}.groups.json")).exists());
        update_state(
            path,
            StateChange::TogglePin {
                worker: "box",
                session: "work",
            },
        )
        .unwrap();
        let preferences = std::fs::read(path).unwrap();
        update_state(path, StateChange::Groups(GroupChange::SetEnabled(true))).unwrap();
        let enabled = update_state(
            path,
            StateChange::Groups(GroupChange::Create {
                name: "Project",
                sessions: &[SessionKey {
                    worker: "box".into(),
                    session: "work".into(),
                }],
            }),
        )
        .unwrap();
        let id = enabled.groups.groups[0].id;
        let saved =
            update_state(path, StateChange::Groups(GroupChange::ToggleCollapsed(id))).unwrap();
        assert!(load_state(path).unwrap().groups.enabled);
        update_state(path, StateChange::Groups(GroupChange::SetEnabled(false))).unwrap();
        let disabled = load_state(path).unwrap();
        assert!(!disabled.groups.enabled);
        assert_eq!(disabled.groups.groups, saved.groups.groups);
        assert_eq!(disabled.groups.memberships, saved.groups.memberships);
        assert_eq!(disabled.groups.collapsed, saved.groups.collapsed);
        assert!(disabled.is_pinned("box", "work"));
        assert!(!disabled.remember_workspaces);
        let restored =
            update_state(path, StateChange::Groups(GroupChange::SetEnabled(true))).unwrap();
        assert_eq!(restored.groups, saved.groups);
        assert_eq!(std::fs::read(path).unwrap(), preferences);
    }

    #[test]
    fn disabled_groups_reject_a_stale_clients_mutations_under_the_catalog_lock() {
        let dir = TempDir::new();
        let path = dir.path().join("state.json");
        let path = path.to_str().unwrap();
        update_state(path, StateChange::Groups(GroupChange::SetEnabled(true))).unwrap();
        let stale = update_state(
            path,
            StateChange::Groups(GroupChange::Create {
                name: "Project",
                sessions: &[],
            }),
        )
        .unwrap();
        let id = stale.groups.groups[0].id;
        let other_path = path.to_owned();
        std::thread::spawn(move || {
            update_state(
                &other_path,
                StateChange::Groups(GroupChange::SetEnabled(false)),
            )
            .unwrap();
        })
        .join()
        .unwrap();
        assert!(stale.groups.enabled);
        let catalog = format!("{path}.groups.json");
        let before = std::fs::read(&catalog).unwrap();
        for change in [
            GroupChange::Create {
                name: "New",
                sessions: &[],
            },
            GroupChange::Rename {
                id,
                name: "Renamed",
            },
            GroupChange::Delete(id),
            GroupChange::Assign {
                sessions: &[SessionKey {
                    worker: "box".into(),
                    session: "work".into(),
                }],
                group: Some(id),
            },
            GroupChange::ToggleCollapsed(id),
        ] {
            assert!(update_state(path, StateChange::Groups(change)).is_err());
            assert_eq!(std::fs::read(&catalog).unwrap(), before);
        }
        assert!(!load_state(path).unwrap().groups.enabled);
    }

    #[test]
    fn failed_group_toggle_preserves_the_effective_setting_on_restart() {
        let dir = TempDir::new();
        let path = dir.path().join("state.json");
        let path = path.to_str().unwrap();
        update_state(path, StateChange::Groups(GroupChange::SetEnabled(true))).unwrap();
        let catalog = format!("{path}.groups.json");
        let before = std::fs::read(&catalog).unwrap();
        let lock = format!("{catalog}.lock");
        std::fs::remove_file(&lock).unwrap();
        std::fs::create_dir(&lock).unwrap();
        assert!(update_state(path, StateChange::Groups(GroupChange::SetEnabled(false))).is_err());
        assert_eq!(std::fs::read(&catalog).unwrap(), before);
        assert!(load_state(path).unwrap().groups.enabled);
    }

    #[test]
    fn group_changes_preserve_legacy_bytes_and_preferences_preserve_group_catalog() {
        let dir = TempDir::new();
        let path = dir.path().join("state.json");
        let path = path.to_str().unwrap();
        let raw = r#"{
  "pins": [{"computer":"old","session":"pinned"}],
  "recent": [{"computer":"old","session":"history"}],
  "launcher": {"mode":"shell","profile":"","command":""},
  "remember_workspaces": true,
  "workspaces": [],
  "workspace_recorders": [{"key":"old","name":"Old","destination":null}]
}"#;
        std::fs::write(path, raw).unwrap();
        let legacy = load_state(path).unwrap();
        update_state(path, StateChange::Groups(GroupChange::SetEnabled(true))).unwrap();
        let sessions = [
            SessionKey {
                worker: "local".into(),
                session: "main".into(),
            },
            SessionKey {
                worker: "remote".into(),
                session: "main".into(),
            },
        ];
        let saved = update_state(
            path,
            StateChange::Groups(GroupChange::Create {
                name: "Project",
                sessions: &sessions,
            }),
        )
        .unwrap();
        let id = saved.groups.groups[0].id;
        update_state(path, StateChange::Groups(GroupChange::ToggleCollapsed(id))).unwrap();
        update_state(
            path,
            StateChange::Groups(GroupChange::Rename {
                id,
                name: "Renamed",
            }),
        )
        .unwrap();
        assert_eq!(std::fs::read_to_string(path).unwrap(), raw);
        assert!(!Path::new(&format!("{path}.workspaces.json")).exists());
        let loaded = load_state(path).unwrap();
        assert_eq!(loaded.pins, legacy.pins);
        assert_eq!(loaded.recent, legacy.recent);
        assert_eq!(loaded.launcher, legacy.launcher);
        assert_eq!(loaded.workspace_recorders, legacy.workspace_recorders);
        assert!(loaded.remember_workspaces);
        assert_eq!(loaded.groups.group(id).unwrap().name, "Renamed");
        assert_eq!(loaded.groups.group_for("local", "main"), Some(id));
        assert_eq!(loaded.groups.group_for("remote", "main"), Some(id));
        assert!(loaded.groups.collapsed.contains(&id));
        let catalog = format!("{path}.groups.json");
        let group_raw = std::fs::read(&catalog).unwrap();
        update_state(
            path,
            StateChange::TogglePin {
                worker: "new",
                session: "pin",
            },
        )
        .unwrap();
        assert_eq!(std::fs::read(&catalog).unwrap(), group_raw);
        assert_eq!(load_state(path).unwrap().groups, loaded.groups);
        let preferences: serde_json::Value =
            serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap();
        assert!(preferences.get("groups").is_none());
        update_state(path, StateChange::Groups(GroupChange::Delete(id))).unwrap();
        let deleted = load_state(path).unwrap();
        assert!(deleted.groups.group_for("remote", "main").is_none());
        assert!(deleted.groups.collapsed.is_empty());
        let saved = update_state(
            path,
            StateChange::Groups(GroupChange::Create {
                name: "Project",
                sessions: &[],
            }),
        )
        .unwrap();
        assert!(saved.groups.groups[0].id > id);
    }

    #[test]
    fn legacy_layouts_migrate_without_losing_memberships_or_collapsed_groups() {
        for (layout, ungrouped_collapsed) in [("computers", false), ("groups", true)] {
            let dir = TempDir::new();
            let path = dir.path().join("state.json");
            let path = path.to_str().unwrap();
            let catalog = format!("{path}.groups.json");
            let legacy = serde_json::to_vec(&serde_json::json!({
                "layout": layout,
                "groups": [{"id": 7, "name": "Project"}],
                "memberships": {"local": {"main": 7}, "remote": {"main": 7}},
                "collapsed": [7],
                "ungrouped_collapsed": ungrouped_collapsed,
                "next_id": 8,
            }))
            .unwrap();
            std::fs::write(&catalog, &legacy).unwrap();
            let loaded = load_state(path).unwrap();
            assert!(!loaded.groups.enabled);
            let id = GroupId(7);
            assert_eq!(loaded.groups.group(id).unwrap().name, "Project");
            assert_eq!(loaded.groups.group_for("local", "main"), Some(id));
            assert_eq!(loaded.groups.group_for("remote", "main"), Some(id));
            assert!(loaded.groups.collapsed.contains(&id));
            assert_eq!(std::fs::read(&catalog).unwrap(), legacy);
            update_state(path, StateChange::Groups(GroupChange::SetEnabled(true))).unwrap();

            let saved = update_state(
                path,
                StateChange::Groups(GroupChange::Rename {
                    id,
                    name: "Renamed",
                }),
            )
            .unwrap();
            let serialized: serde_json::Value =
                serde_json::from_slice(&std::fs::read(&catalog).unwrap()).unwrap();
            assert_eq!(
                serialized,
                serde_json::json!({
                    "enabled": true,
                    "groups": [{"id": 7, "name": "Renamed"}],
                    "memberships": {"local": {"main": 7}, "remote": {"main": 7}},
                    "collapsed": [7],
                    "next_id": 8,
                })
            );
            assert_eq!(load_state(path).unwrap().groups, saved.groups);
        }
    }

    #[test]
    fn groups_without_preferences_are_private_and_atomically_replaced() {
        let dir = TempDir::new();
        let parent = dir.path().join("nested");
        let path = parent.join("state.json");
        let path = path.to_str().unwrap();
        update_state(path, StateChange::Groups(GroupChange::SetEnabled(true))).unwrap();
        update_state(
            path,
            StateChange::Groups(GroupChange::Create {
                name: "First",
                sessions: &[],
            }),
        )
        .unwrap();
        assert!(!Path::new(path).exists());
        let catalog = format!("{path}.groups.json");
        let original = std::fs::read_to_string(&catalog).unwrap();
        let mut old_file = std::fs::File::open(&catalog).unwrap();
        let saved = update_state(
            path,
            StateChange::Groups(GroupChange::Create {
                name: "Second",
                sessions: &[],
            }),
        )
        .unwrap();
        let mut old_contents = String::new();
        old_file.read_to_string(&mut old_contents).unwrap();
        assert_eq!(old_contents, original);
        assert_eq!(load_state(path).unwrap(), saved);
        assert_eq!(
            std::fs::metadata(&catalog).unwrap().permissions().mode() & 0o777,
            0o600
        );
        assert_eq!(
            std::fs::metadata(&parent).unwrap().permissions().mode() & 0o777,
            0o700
        );
        assert!(!Path::new(path).exists());
    }

    #[test]
    fn malformed_group_catalogs_refuse_load_and_updates_without_overwrite() {
        let dir = TempDir::new();
        let path = dir.path().join("state.json");
        let path = path.to_str().unwrap();
        let preferences = r#"{"pins":[],"recent":[]}"#;
        std::fs::write(path, preferences).unwrap();
        let catalog = format!("{path}.groups.json");
        let base = serde_json::json!({
            "groups": [{"id": 1, "name": "Project"}],
            "memberships": {"local": {"main": 1}},
            "collapsed": [1], "next_id": 2,
        });
        let mut invalid = vec![
            b"not json".to_vec(),
            b"null".to_vec(),
            b"{}".to_vec(),
            vec![0xff],
        ];
        for (field, value) in [
            ("next_id", serde_json::json!(0)),
            ("next_id", serde_json::json!(1)),
            ("next_id", serde_json::Value::Null),
            ("memberships", serde_json::json!({"local": {"main": 99}})),
            ("memberships", serde_json::json!({"": {"main": 1}})),
            (
                "memberships",
                serde_json::json!({"local": {"bad\nname": 1}}),
            ),
            ("memberships", serde_json::json!({"local": {}})),
            ("collapsed", serde_json::json!([99])),
            (
                "groups",
                serde_json::json!([{"id": 1, "name": "Ungrouped"}]),
            ),
            (
                "groups",
                serde_json::json!([{"id": 1, "name": " Project "}]),
            ),
            (
                "groups",
                serde_json::json!([{"id": 1, "name": "x".repeat(129)}]),
            ),
            (
                "groups",
                serde_json::json!([{"id": 1, "name": "Bad\u{1b}name"}]),
            ),
            ("groups", serde_json::json!([{"id": 0, "name": "Project"}])),
            (
                "groups",
                serde_json::json!([{"id": 1, "name": "One"}, {"id": 1, "name": "Two"}]),
            ),
            ("unknown", serde_json::json!(true)),
        ] {
            let mut value_with_error = base.clone();
            value_with_error[field] = value;
            invalid.push(serde_json::to_vec(&value_with_error).unwrap());
        }
        for field in ["groups", "memberships", "collapsed", "next_id"] {
            let mut missing_field = base.clone();
            missing_field.as_object_mut().unwrap().remove(field);
            invalid.push(serde_json::to_vec(&missing_field).unwrap());
        }
        let mut duplicate_names = base.clone();
        duplicate_names["next_id"] = serde_json::json!(3);
        duplicate_names["groups"] = serde_json::json!([
            {"id": 1, "name": "Straße"}, {"id": 2, "name": "STRASSE"},
        ]);
        invalid.push(serde_json::to_vec(&duplicate_names).unwrap());
        invalid.push(vec![b' '; FILE_LIMIT + 1]);
        for raw in invalid {
            std::fs::write(&catalog, &raw).unwrap();
            assert!(load_state(path).is_err());
            assert!(
                update_state(
                    path,
                    StateChange::Groups(GroupChange::Create {
                        name: "New",
                        sessions: &[],
                    }),
                )
                .is_err()
            );
            assert_eq!(std::fs::read(&catalog).unwrap(), raw);
            assert_eq!(std::fs::read_to_string(path).unwrap(), preferences);
        }
        std::fs::remove_file(&catalog).unwrap();
        std::fs::create_dir(&catalog).unwrap();
        assert!(load_state(path).is_err());
        assert!(
            update_state(
                path,
                StateChange::Groups(GroupChange::Create {
                    name: "New",
                    sessions: &[],
                })
            )
            .is_err()
        );
        assert!(Path::new(&catalog).is_dir());
    }

    #[test]
    fn invalid_or_oversized_group_updates_preserve_saved_catalog() {
        let dir = TempDir::new();
        let path = dir.path().join("state.json");
        let path = path.to_str().unwrap();
        update_state(path, StateChange::Groups(GroupChange::SetEnabled(true))).unwrap();
        let saved = update_state(
            path,
            StateChange::Groups(GroupChange::Create {
                name: "Project",
                sessions: &[],
            }),
        )
        .unwrap();
        let id = saved.groups.groups[0].id;
        let catalog = format!("{path}.groups.json");
        let original = std::fs::read(&catalog).unwrap();
        let large: Vec<_> = (0..128)
            .map(|index| SessionKey {
                worker: "local".into(),
                session: format!("{index}{}", "x".repeat(1000)),
            })
            .collect();
        for change in [
            GroupChange::Create {
                name: "PROJECT",
                sessions: &[],
            },
            GroupChange::Rename {
                id,
                name: "Ungrouped",
            },
            GroupChange::Assign {
                sessions: &large,
                group: Some(id),
            },
            GroupChange::Delete(GroupId(99)),
        ] {
            assert!(update_state(path, StateChange::Groups(change)).is_err());
            assert_eq!(std::fs::read(&catalog).unwrap(), original);
            assert_eq!(load_state(path).unwrap(), saved);
        }
    }

    #[test]
    fn group_catalogs_follow_preferences_and_catalog_symlinks() {
        let dir = TempDir::new();
        let stored = dir.path().join("stored");
        std::fs::create_dir(&stored).unwrap();
        let target = stored.join("state.json");
        let alias = dir.path().join("alias.json");
        std::fs::write(&target, r#"{"pins":[],"recent":[]}"#).unwrap();
        symlink("stored/state.json", &alias).unwrap();
        update_state(
            alias.to_str().unwrap(),
            StateChange::Groups(GroupChange::SetEnabled(true)),
        )
        .unwrap();
        let first = update_state(
            alias.to_str().unwrap(),
            StateChange::Groups(GroupChange::Create {
                name: "First",
                sessions: &[],
            }),
        )
        .unwrap();
        let catalog = stored.join("state.json.groups.json");
        let real_catalog = stored.join("groups.json");
        std::fs::rename(&catalog, &real_catalog).unwrap();
        symlink("groups.json", &catalog).unwrap();
        let id = first.groups.groups[0].id;
        let saved = update_state(
            alias.to_str().unwrap(),
            StateChange::Groups(GroupChange::Rename {
                id,
                name: "Renamed",
            }),
        )
        .unwrap();
        assert_eq!(load_state(target.to_str().unwrap()).unwrap(), saved);
        assert_eq!(load_state(alias.to_str().unwrap()).unwrap(), saved);
        assert_eq!(
            std::fs::read_link(&alias).unwrap(),
            Path::new("stored/state.json")
        );
        assert_eq!(
            std::fs::read_link(&catalog).unwrap(),
            Path::new("groups.json")
        );
        assert!(!dir.path().join("alias.json.groups.json").exists());
        let real: Catalog = serde_json::from_slice(&std::fs::read(real_catalog).unwrap()).unwrap();
        assert_eq!(real.group(id).unwrap().name, "Renamed");
    }

    #[test]
    fn group_updates_refuse_dangling_looping_and_lock_symlinks() {
        let dir = TempDir::new();
        let path = dir.path().join("state.json");
        let path = path.to_str().unwrap();
        let catalog = format!("{path}.groups.json");
        for destination in ["missing", "state.json.groups.json"] {
            symlink(destination, &catalog).unwrap();
            assert!(load_state(path).is_err());
            assert!(
                update_state(
                    path,
                    StateChange::Groups(GroupChange::Create {
                        name: "New",
                        sessions: &[],
                    })
                )
                .is_err()
            );
            assert_eq!(
                std::fs::read_link(&catalog).unwrap(),
                Path::new(destination)
            );
            std::fs::remove_file(&catalog).unwrap();
        }
        assert!(!dir.path().join("missing").exists());
        let unrelated = dir.path().join("unrelated");
        std::fs::write(&unrelated, b"untouched").unwrap();
        symlink("unrelated", format!("{catalog}.lock")).unwrap();
        assert!(
            update_state(
                path,
                StateChange::Groups(GroupChange::Create {
                    name: "New",
                    sessions: &[],
                })
            )
            .is_err()
        );
        assert_eq!(std::fs::read(unrelated).unwrap(), b"untouched");
        assert!(!Path::new(&catalog).exists());
    }

    #[test]
    #[ignore = "subprocess fixture for concurrent_group_and_preference_updates_preserve_both_catalogs"]
    fn concurrent_group_writer_process() {
        let _env = env_read();
        let path = std::env::var("DELUX_GROUP_TEST_PATH").expect("group writer fixture path");
        let worker = std::env::var("DELUX_GROUP_TEST_WORKER").unwrap();
        std::io::stdin().read_exact(&mut [0]).unwrap();
        for index in 0..4 {
            let session = format!("session-{index}");
            let name = format!("{worker}-{index}");
            update_state(
                &path,
                StateChange::Groups(GroupChange::Create {
                    name: &name,
                    sessions: &[SessionKey {
                        worker: worker.clone(),
                        session: session.clone(),
                    }],
                }),
            )
            .unwrap();
            update_state(
                &path,
                StateChange::TogglePin {
                    worker: &worker,
                    session: &session,
                },
            )
            .unwrap();
        }
    }

    #[test]
    fn concurrent_group_and_preference_updates_preserve_both_catalogs() {
        let _env = env_read();
        let dir = TempDir::new();
        let path = dir.path().join("state.json");
        let alias = dir.path().join("alias.json");
        std::fs::write(
            &path,
            r#"{"pins":[],"recent":[{"computer":"old","session":"history"}]}"#,
        )
        .unwrap();
        symlink("state.json", &alias).unwrap();
        update_state(
            path.to_str().unwrap(),
            StateChange::Groups(GroupChange::SetEnabled(true)),
        )
        .unwrap();
        let mut children: Vec<_> = (0..4)
            .map(|index| {
                Command::new(std::env::current_exe().unwrap())
                    .args([
                        "--exact",
                        "state::tests::concurrent_group_writer_process",
                        "--test-threads=1",
                        "--ignored",
                    ])
                    .env(
                        "DELUX_GROUP_TEST_PATH",
                        if index % 2 == 0 { &path } else { &alias },
                    )
                    .env("DELUX_GROUP_TEST_WORKER", index.to_string())
                    .stdin(Stdio::piped())
                    .stdout(Stdio::null())
                    .stderr(Stdio::piped())
                    .spawn()
                    .unwrap()
            })
            .collect();
        for child in &mut children {
            child.stdin.take().unwrap().write_all(b"x").unwrap();
        }
        for child in children {
            let output = child.wait_with_output().unwrap();
            assert!(
                output.status.success(),
                "{}",
                String::from_utf8_lossy(&output.stderr)
            );
        }
        let saved = load_state(path.to_str().unwrap()).unwrap();
        assert_eq!(saved, load_state(alias.to_str().unwrap()).unwrap());
        assert_eq!(saved.pins.len(), 16);
        assert_eq!(saved.groups.groups.len(), 16);
        assert_eq!(
            saved.recent,
            vec![Recent {
                worker: "old".into(),
                session: "history".into()
            }]
        );
        let mut ids = std::collections::BTreeSet::new();
        for worker in 0..4 {
            let worker = worker.to_string();
            for index in 0..4 {
                let session = format!("session-{index}");
                assert!(saved.is_pinned(&worker, &session));
                let id = saved.groups.group_for(&worker, &session).unwrap();
                assert!(ids.insert(id));
                assert_eq!(
                    saved.groups.group(id).unwrap().name,
                    format!("{worker}-{index}")
                );
            }
        }
    }

    #[test]
    fn damaged_sidecars_do_not_hide_or_block_independent_preferences() {
        let dir = TempDir::new();
        let path = dir.path().join("state.json");
        let path = path.to_str().unwrap();
        update_state(
            path,
            StateChange::TogglePin {
                worker: "local",
                session: "first",
            },
        )
        .unwrap();
        std::fs::write(format!("{path}.groups.json"), b"broken groups").unwrap();
        std::fs::write(format!("{path}.workspaces.json"), b"broken recovery").unwrap();
        let loaded = load_picker_state(path).unwrap();
        assert!(loaded.is_pinned("local", "first"));
        assert_eq!(loaded.storage_errors.len(), 2);
        let saved = update_state(
            path,
            StateChange::TogglePin {
                worker: "local",
                session: "second",
            },
        )
        .unwrap();
        assert!(saved.is_pinned("local", "first") && saved.is_pinned("local", "second"));
        assert_eq!(
            std::fs::read(format!("{path}.groups.json")).unwrap(),
            b"broken groups"
        );
        assert_eq!(
            std::fs::read(format!("{path}.workspaces.json")).unwrap(),
            b"broken recovery"
        );
    }

    #[test]
    fn damaged_preferences_do_not_block_recovery() {
        let dir = TempDir::new();
        let path = dir.path().join("state.json");
        let path = path.to_str().unwrap();
        std::fs::write(path, b"broken preferences").unwrap();
        let host = WorkspaceHost {
            key: "local".into(),
            name: "Laptop".into(),
            destination: None,
        };
        let record = workspace_record(1);
        let state = update_state(
            path,
            StateChange::MergeWorkspaces {
                host: &host,
                records: std::slice::from_ref(&record),
            },
        )
        .unwrap();
        assert_eq!(state.workspaces[0].record, record);
        assert_eq!(std::fs::read(path).unwrap(), b"broken preferences");
        assert!(
            load_picker_state(path)
                .unwrap()
                .workspaces
                .iter()
                .any(|saved| saved.record == record)
        );
    }
}
