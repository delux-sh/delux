use crate::files::read_utf8_with_limit;
use crate::state::{SavedWorkspace, WorkspaceHost, locked_update_with_limit};
use crate::tmux::Session;
use crate::workers::Worker;
use crate::workspaces::Identity;
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;

const CONTINUITY_LIMIT: usize = 8 * 1024 * 1024;
const HOST_LIMIT: usize = 256;
const WORK_LIMIT: usize = 1024;
const CAPACITY_ERROR: &str = "Continuity catalog is full; nothing was discarded. Select old work, then Details -> Forget local observation, and refresh.";

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Catalog {
    pub hosts: Vec<Host>,
    pub work: Vec<Work>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Host {
    pub host: WorkspaceHost,
    pub last_seen: Option<i64>,
    #[serde(default)]
    pub aliases: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Work {
    pub host: WorkspaceHost,
    pub id: WorkId,
    #[serde(with = "RuntimeIdentity")]
    pub runtime: Identity,
    pub name: String,
    pub directory: String,
    pub program: String,
    pub last_seen: Option<i64>,
    #[serde(default)]
    pub missing: bool,
    pub origin: Option<Origin>,
    #[serde(default)]
    pub intent: Intent,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workspace_updated: Option<i64>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WorkId {
    Runtime(#[serde(with = "RuntimeIdentity")] Identity),
    Workspace(String),
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Intent {
    #[default]
    Open,
    Kept,
    Complete,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Origin {
    pub mode: String,
    pub profile: String,
    pub directory: String,
    pub submitted: i64,
}

#[derive(Serialize, Deserialize)]
#[serde(remote = "Identity", deny_unknown_fields)]
struct RuntimeIdentity {
    id: String,
    server_pid: i64,
    server_start: i64,
    socket_path: String,
    created: i64,
}

#[derive(Serialize)]
struct Stored<'a> {
    version: u8,
    hosts: &'a [Host],
    work: &'a [Work],
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct StoredCatalog {
    version: u8,
    hosts: Vec<Host>,
    work: Vec<Work>,
}

#[derive(Clone, Copy, Debug)]
pub enum Change<'a> {
    Observe {
        worker: &'a Worker,
        sessions: &'a [Session],
        now: i64,
    },
    Seed(&'a [SavedWorkspace]),
    Aliases {
        worker: &'a Worker,
        aliases: &'a [String],
    },
    Intent {
        host: &'a WorkspaceHost,
        id: &'a WorkId,
        intent: Intent,
    },
    Forget {
        host: &'a WorkspaceHost,
        id: &'a WorkId,
    },
    Origin {
        host: &'a WorkspaceHost,
        runtime: &'a Identity,
        origin: &'a Origin,
    },
}

pub fn load(path: &str) -> Result<Catalog, String> {
    let read = || {
        let Some(raw) = read_utf8_with_limit(path, "Continuity catalog", CONTINUITY_LIMIT)? else {
            match std::fs::symlink_metadata(path) {
                Ok(_) => return Err("Continuity catalog exists but cannot be read".into()),
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                Err(error) => return Err(format!("Inspect continuity catalog: {error}")),
            }
            return Ok(Catalog::default());
        };
        let stored: StoredCatalog = serde_json::from_str(&raw)
            .map_err(|error| format!("Invalid continuity catalog: {error}"))?;
        if stored.version != 1 {
            return Err("Unsupported continuity catalog version".into());
        }
        let catalog = Catalog {
            hosts: stored.hosts,
            work: stored.work,
        };
        catalog.validate()?;
        Ok(catalog)
    };
    read().map_err(|error: String| {
        format!("{path}: {error}; preserve a backup before repairing the catalog")
    })
}

pub fn update(path: &str, change: Change<'_>) -> Result<Catalog, String> {
    locked_update_with_limit(path, CONTINUITY_LIMIT, |target| {
        let mut catalog = load(target)?;
        catalog.apply(change)?;
        let raw = catalog.encode()?;
        Ok((catalog, raw))
    })
}

impl Catalog {
    pub fn observe(
        &mut self,
        worker: &Worker,
        sessions: &[Session],
        now: i64,
    ) -> Result<(), String> {
        self.change(Change::Observe {
            worker,
            sessions,
            now,
        })
    }

    pub fn seed(&mut self, saved: &[SavedWorkspace]) -> Result<(), String> {
        self.change(Change::Seed(saved))
    }

    pub fn set_aliases(&mut self, worker: &Worker, aliases: &[String]) -> Result<(), String> {
        self.change(Change::Aliases { worker, aliases })
    }

    pub fn set_intent(
        &mut self,
        host: &WorkspaceHost,
        id: &WorkId,
        intent: Intent,
    ) -> Result<(), String> {
        self.change(Change::Intent { host, id, intent })
    }

    pub fn forget(&mut self, host: &WorkspaceHost, id: &WorkId) -> Result<(), String> {
        self.change(Change::Forget { host, id })
    }

    pub fn set_origin(
        &mut self,
        host: &WorkspaceHost,
        runtime: &Identity,
        origin: Origin,
    ) -> Result<(), String> {
        self.change(Change::Origin {
            host,
            runtime,
            origin: &origin,
        })
    }

    fn change(&mut self, change: Change<'_>) -> Result<(), String> {
        let mut next = self.clone();
        next.apply(change)?;
        next.encode()?;
        *self = next;
        Ok(())
    }

    fn apply(&mut self, change: Change<'_>) -> Result<(), String> {
        match change {
            Change::Observe {
                worker,
                sessions,
                now,
            } => self.observe_inner(worker, sessions, now),
            Change::Seed(saved) => self.seed_inner(saved),
            Change::Aliases { worker, aliases } => {
                let host = WorkspaceHost::from_worker(worker);
                validate_host(&host)?;
                validate_aliases(aliases)?;
                let index = self.remember_host(&host, None);
                aliases.clone_into(&mut self.hosts[index].aliases);
                Ok(())
            }
            Change::Intent { host, id, intent } => {
                let work = self
                    .work
                    .iter_mut()
                    .find(|work| same_host(&work.host, host) && &work.id == id)
                    .ok_or("Work is no longer in the continuity catalog; refresh first")?;
                work.intent = intent;
                Ok(())
            }
            Change::Forget { host, id } => {
                let index = self
                    .work
                    .iter()
                    .position(|work| same_host(&work.host, host) && &work.id == id)
                    .ok_or("Work is no longer in the continuity catalog; refresh first")?;
                self.work.remove(index);
                Ok(())
            }
            Change::Origin {
                host,
                runtime,
                origin,
            } => {
                validate_origin(origin)?;
                let work = self
                    .work
                    .iter_mut()
                    .find(|work| same_host(&work.host, host) && &work.runtime == runtime)
                    .ok_or("Launch runtime is not in the continuity catalog; refresh first")?;
                if work
                    .origin
                    .as_ref()
                    .is_none_or(|previous| origin.submitted > previous.submitted)
                {
                    work.origin = Some(origin.clone());
                }
                Ok(())
            }
        }
    }

    fn observe_inner(
        &mut self,
        worker: &Worker,
        sessions: &[Session],
        now: i64,
    ) -> Result<(), String> {
        let incoming = WorkspaceHost::from_worker(worker);
        validate_host(&incoming)?;
        validate_time(Some(now))?;
        if self.hosts.iter().any(|host| {
            same_host(&host.host, &incoming) && host.last_seen.is_some_and(|seen| seen > now)
        }) {
            return Ok(());
        }
        if sessions.len() > WORK_LIMIT {
            return Err(CAPACITY_ERROR.into());
        }
        let host_index = self.remember_host(&incoming, Some(now));
        let host = &self.hosts[host_index].host;
        let mut identities = BTreeSet::new();
        for session in sessions {
            let runtime = Identity {
                id: session.id.clone(),
                server_pid: session.server_pid,
                server_start: session.server_start,
                socket_path: session.socket_path.clone(),
                created: session.created,
            };
            runtime.validate()?;
            if !identities.insert((
                session.id.as_str(),
                session.server_pid,
                session.server_start,
                session.socket_path.as_str(),
                session.created,
            )) {
                return Err("Duplicate runtime in observed inventory".into());
            }
            validate_text("work name", &session.name, 256, false)?;
            validate_text("directory", &session.path, 4096, true)?;
            validate_text("program", &session.command, 256, true)?;
            if let Some(work) = self
                .work
                .iter_mut()
                .find(|work| same_host(&work.host, host) && work.runtime == runtime)
            {
                if work.last_seen.is_none_or(|seen| seen <= now) {
                    work.name.clone_from(&session.name);
                    work.directory.clone_from(&session.path);
                    work.program.clone_from(&session.command);
                    work.last_seen = Some(now);
                }
            } else {
                self.work.push(Work {
                    host: host.clone(),
                    id: WorkId::Runtime(runtime.clone()),
                    runtime,
                    name: session.name.clone(),
                    directory: session.path.clone(),
                    // Session.command comes from pane_current_command, never launch command text.
                    program: session.command.clone(),
                    last_seen: Some(now),
                    origin: None,
                    intent: Intent::Open,
                    workspace_updated: None,
                    missing: false,
                });
            }
        }
        for work in &mut self.work {
            if same_host(&work.host, host) {
                let runtime = &work.runtime;
                work.missing = !identities.contains(&(
                    runtime.id.as_str(),
                    runtime.server_pid,
                    runtime.server_start,
                    runtime.socket_path.as_str(),
                    runtime.created,
                ));
            }
        }
        Ok(())
    }

    fn seed_inner(&mut self, saved: &[SavedWorkspace]) -> Result<(), String> {
        if saved.len() > WORK_LIMIT {
            return Err(CAPACITY_ERROR.into());
        }
        for saved in saved {
            validate_host(&saved.host)?;
            saved.record.validate()?;
            let host_index = self.remember_host(&saved.host, None);
            let host = &self.hosts[host_index].host;
            let id = WorkId::Workspace(saved.record.id.clone());
            let stable = self
                .work
                .iter()
                .position(|work| same_host(&work.host, host) && work.id == id);
            let observed = self.work.iter().position(|work| {
                same_host(&work.host, host) && work.runtime == saved.record.session
            });
            if let Some(index) = stable {
                if self.work[index].runtime == saved.record.session {
                    self.work[index].workspace_updated = self.work[index]
                        .workspace_updated
                        .max(Some(saved.record.updated));
                    continue;
                }
                let current = &self.work[index];
                let causal_restore = saved
                    .record
                    .lineage
                    .as_ref()
                    .is_some_and(|lineage| lineage.previous == current.runtime);
                if !causal_restore
                    && !current
                        .workspace_updated
                        .is_some_and(|updated| saved.record.updated > updated)
                {
                    continue;
                }
                let incoming = &saved.record.session;
                let mut restored = self.work[index].clone();
                restored.runtime = incoming.clone();
                restored.missing = false;
                // Keep the high-water mark even when a causal restore moves the
                // remote clock backwards, so an older snapshot cannot undo it.
                restored.workspace_updated =
                    restored.workspace_updated.max(Some(saved.record.updated));
                restored.last_seen = None;
                restored.name.clone_from(&saved.record.name);
                restored.directory = saved_directory(saved).to_owned();
                restored.program.clear();
                if let Some(observed) = observed {
                    let live = &self.work[observed];
                    if !matches!(live.id, WorkId::Runtime(_)) {
                        return Err("Runtime is bound to another saved workspace".into());
                    }
                    if live.intent != Intent::Open && live.intent != restored.intent {
                        return Err("Conflicting work intent; reopen the runtime entry before binding its saved workspace".into());
                    }
                    restored.name.clone_from(&live.name);
                    restored.directory.clone_from(&live.directory);
                    restored.program.clone_from(&live.program);
                    restored.last_seen = live.last_seen;
                    restored.missing = live.missing;
                    if let Some(origin) = &live.origin
                        && restored
                            .origin
                            .as_ref()
                            .is_none_or(|old| origin.submitted > old.submitted)
                    {
                        restored.origin = Some(origin.clone());
                    }
                }
                self.work[index] = restored;
                if let Some(observed) = observed {
                    self.work.remove(observed);
                }
            } else if let Some(index) = observed {
                if !matches!(self.work[index].id, WorkId::Runtime(_)) {
                    return Err("Runtime is bound to another saved workspace".into());
                }
                self.work[index].id = id;
                self.work[index].workspace_updated = Some(saved.record.updated);
            } else {
                self.work.push(Work {
                    host: host.clone(),
                    id,
                    runtime: saved.record.session.clone(),
                    name: saved.record.name.clone(),
                    directory: saved_directory(saved).to_owned(),
                    program: String::new(),
                    last_seen: None,
                    origin: None,
                    intent: Intent::Open,
                    workspace_updated: Some(saved.record.updated),
                    missing: false,
                });
            }
        }
        Ok(())
    }

    fn remember_host(&mut self, incoming: &WorkspaceHost, now: Option<i64>) -> usize {
        if let Some(index) = self
            .hosts
            .iter()
            .position(|host| same_host(&host.host, incoming))
        {
            let host = &mut self.hosts[index];
            if now.is_some() || (incoming.name != incoming.key && host.host.name == host.host.key) {
                host.host.name.clone_from(&incoming.name);
                for work in &mut self.work {
                    if same_host(&work.host, &host.host) {
                        work.host.name.clone_from(&host.host.name);
                    }
                }
            }
            if let Some(now) = now {
                host.last_seen = Some(now);
            }
            index
        } else {
            self.hosts.push(Host {
                host: incoming.clone(),
                last_seen: now,
                aliases: Vec::new(),
            });
            self.hosts.len() - 1
        }
    }

    fn validate(&self) -> Result<(), String> {
        if self.hosts.len() > HOST_LIMIT || self.work.len() > WORK_LIMIT {
            return Err(CAPACITY_ERROR.into());
        }
        let mut hosts = BTreeSet::new();
        for host in &self.hosts {
            validate_host(&host.host)?;
            validate_time(host.last_seen)?;
            validate_aliases(&host.aliases)?;
            if !hosts.insert(host_key(&host.host)) {
                return Err("Duplicate continuity computer identity".into());
            }
        }
        let mut runtimes = BTreeSet::new();
        let mut workspaces = BTreeSet::new();
        for work in &self.work {
            validate_host(&work.host)?;
            let host = host_key(&work.host);
            if !hosts.contains(&host) {
                return Err("Continuity work refers to an unknown computer".into());
            }
            work.runtime.validate()?;
            let runtime = &work.runtime;
            if !runtimes.insert((
                host,
                runtime.id.as_str(),
                runtime.server_pid,
                runtime.server_start,
                runtime.socket_path.as_str(),
                runtime.created,
            )) {
                return Err("Duplicate continuity runtime identity".into());
            }
            match &work.id {
                WorkId::Runtime(id) if id != runtime => {
                    return Err("Continuity runtime ID does not match its work".into());
                }
                WorkId::Workspace(id) => {
                    if id.len() != 64
                        || !id
                            .bytes()
                            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
                        || !workspaces.insert((host, id.as_str()))
                    {
                        return Err("Invalid or duplicate continuity workspace ID".into());
                    }
                }
                WorkId::Runtime(_) => {}
            }
            validate_text("work name", &work.name, 256, false)?;
            validate_text("directory", &work.directory, 4096, true)?;
            validate_text("program", &work.program, 256, true)?;
            validate_time(work.last_seen)?;
            validate_time(work.workspace_updated)?;
            if let Some(origin) = &work.origin {
                validate_origin(origin)?;
            }
        }
        Ok(())
    }

    fn encode(&self) -> Result<Vec<u8>, String> {
        self.validate()?;
        let raw = serde_json::to_vec(&Stored {
            version: 1,
            hosts: &self.hosts,
            work: &self.work,
        })
        .map_err(|error| format!("Serialize continuity catalog: {error}"))?;
        if raw.len() > CONTINUITY_LIMIT {
            return Err(CAPACITY_ERROR.into());
        }
        Ok(raw)
    }
}

fn host_key(host: &WorkspaceHost) -> (&str, Option<&str>) {
    (&host.key, host.destination.as_deref())
}

fn same_host(left: &WorkspaceHost, right: &WorkspaceHost) -> bool {
    host_key(left) == host_key(right)
}

fn validate_text(label: &str, value: &str, limit: usize, empty: bool) -> Result<(), String> {
    if (!empty && value.is_empty()) || value.len() > limit || value.chars().any(char::is_control) {
        Err(format!(
            "Invalid continuity {label}; use at most {limit} bytes without controls"
        ))
    } else {
        Ok(())
    }
}

fn validate_time(value: Option<i64>) -> Result<(), String> {
    if value.is_some_and(|value| value < 0) {
        Err("Invalid continuity timestamp".into())
    } else {
        Ok(())
    }
}

fn validate_host(host: &WorkspaceHost) -> Result<(), String> {
    validate_text("computer key", &host.key, 1024, false)?;
    validate_text("computer name", &host.name, 1024, false)?;
    if let Some(destination) = &host.destination {
        crate::workers::validate_destination(destination)?;
    }
    Ok(())
}

fn validate_aliases(aliases: &[String]) -> Result<(), String> {
    if aliases.len() > 16 {
        return Err("Continuity computer accepts at most 16 discovery aliases".into());
    }
    let mut unique = BTreeSet::new();
    for alias in aliases {
        validate_text("discovery alias", alias, 1024, false)?;
        if !unique.insert(alias) {
            return Err("Duplicate continuity discovery alias".into());
        }
    }
    Ok(())
}

fn validate_origin(origin: &Origin) -> Result<(), String> {
    validate_text("launch mode", &origin.mode, 64, false)?;
    validate_text("launch profile", &origin.profile, 64, true)?;
    validate_text("launch directory", &origin.directory, 4096, true)?;
    validate_time(Some(origin.submitted))
}

fn saved_directory(saved: &SavedWorkspace) -> &str {
    saved
        .record
        .windows
        .iter()
        .find(|window| window.active)
        .and_then(|window| window.panes.iter().find(|pane| pane.active))
        .map_or("", |pane| pane.directory.as_str())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::TempDir;
    use std::os::unix::fs::PermissionsExt;
    use std::sync::{Arc, Barrier};

    fn worker() -> Worker {
        Worker {
            key: "peer-id".into(),
            name: "Build computer".into(),
            destination: Some("me@build".into()),
            online: None,
        }
    }

    fn session(index: i64) -> Session {
        Session {
            id: format!("${index}"),
            name: format!("work-{index}"),
            windows: 1,
            attached: 0,
            server_pid: 12,
            server_start: 34,
            socket_path: "/tmp/tmux-test/default".into(),
            created: 56,
            activity: 78,
            output: 90,
            command: "zsh".into(),
            path: "/project".into(),
            agent: None,
        }
    }

    fn origin(submitted: i64) -> Origin {
        Origin {
            mode: "omp".into(),
            profile: "work".into(),
            directory: "/project".into(),
            submitted,
        }
    }

    fn saved(worker: &Worker, runtime: &Identity) -> SavedWorkspace {
        SavedWorkspace {
            host: WorkspaceHost::from_worker(worker),
            record: serde_json::from_value(serde_json::json!({
                "id": "a".repeat(64),
                "name": "saved-name",
                "session": runtime,
                "windows": [{
                    "name": "shell", "layout": "b25e,80x24,0,0,0", "active": true,
                    "panes": [{"id": "%0", "directory": "/saved", "active": true, "omp": null}]
                }],
                "updated": 999999
            }))
            .unwrap(),
        }
    }

    #[test]
    fn persists_compact_metadata_and_explicit_intent() {
        let dir = TempDir::new();
        let path = dir.path().join("continuity.json");
        let path = path.to_str().unwrap();
        let worker = worker();
        assert_eq!(load(path).unwrap(), Catalog::default());
        assert!(!std::path::Path::new(path).exists());
        let catalog = update(
            path,
            Change::Observe {
                worker: &worker,
                sessions: &[session(0)],
                now: 100,
            },
        )
        .unwrap();
        let work = &catalog.work[0];
        update(
            path,
            Change::Intent {
                host: &work.host,
                id: &work.id,
                intent: Intent::Kept,
            },
        )
        .unwrap();
        let expected = update(
            path,
            Change::Origin {
                host: &work.host,
                runtime: &work.runtime,
                origin: &origin(99),
            },
        )
        .unwrap();
        assert_eq!(load(path).unwrap(), expected);
        assert_eq!(expected.work[0].intent, Intent::Kept);
        assert_eq!(expected.work[0].program, "zsh");
        assert_eq!(expected.work[0].last_seen, Some(100));
        assert_eq!(expected.work[0].origin, Some(origin(99)));
        assert_eq!(
            std::fs::metadata(path).unwrap().permissions().mode() & 0o777,
            0o600
        );
        let raw: serde_json::Value = serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap();
        assert_eq!(raw["version"], 1);
        assert!(raw["work"][0].get("command").is_none());
        assert!(raw["work"][0].get("output").is_none());
    }

    #[test]
    fn invalid_observation_and_empty_inventory_preserve_known_work() {
        let worker = worker();
        let mut catalog = Catalog::default();
        catalog.observe(&worker, &[session(0)], 100).unwrap();
        let prior = catalog.clone();
        let mut invalid = session(2);
        invalid.path = "secret\noutput".into();
        assert!(
            catalog
                .observe(&worker, &[session(1), invalid], 101)
                .is_err()
        );
        assert_eq!(catalog, prior);
        assert!(catalog.observe(&worker, &[session(1)], -1).is_err());
        assert_eq!(catalog, prior);
        assert!(
            catalog
                .observe(&worker, &[session(1), session(1)], 101)
                .is_err()
        );
        assert_eq!(catalog, prior);
        catalog.observe(&worker, &[], 99).unwrap();
        assert_eq!(catalog, prior);
        catalog.observe(&worker, &[], 102).unwrap();
        let mut expected = prior.work;
        expected[0].missing = true;
        assert_eq!(catalog.work, expected);
        assert_eq!(catalog.hosts[0].last_seen, Some(102));
    }

    #[test]
    fn confirmed_absence_survives_reload_and_outage_metadata_updates() {
        let dir = TempDir::new();
        let path = dir.path().join("continuity.json");
        let path = path.to_str().unwrap();
        let worker = worker();
        let catalog = update(
            path,
            Change::Observe {
                worker: &worker,
                sessions: &[session(0)],
                now: 100,
            },
        )
        .unwrap();
        let saved = saved(&worker, &catalog.work[0].runtime);
        let catalog = update(path, Change::Seed(std::slice::from_ref(&saved))).unwrap();
        let work = &catalog.work[0];
        update(
            path,
            Change::Intent {
                host: &work.host,
                id: &work.id,
                intent: Intent::Kept,
            },
        )
        .unwrap();
        let catalog = update(
            path,
            Change::Origin {
                host: &work.host,
                runtime: &work.runtime,
                origin: &origin(99),
            },
        )
        .unwrap();
        let mut expected = catalog.work;
        expected[0].missing = true;
        update(
            path,
            Change::Observe {
                worker: &worker,
                sessions: &[],
                now: 101,
            },
        )
        .unwrap();
        assert_eq!(load(path).unwrap().work, expected);
        // An outage supplies no successful inventory, only cached saved work.
        update(path, Change::Seed(&[saved])).unwrap();
        update(
            path,
            Change::Aliases {
                worker: &worker,
                aliases: &["build.example".into()],
            },
        )
        .unwrap();
        let reloaded = load(path).unwrap();
        assert_eq!(reloaded.work, expected);
        assert_eq!(reloaded.hosts[0].last_seen, Some(101));
    }

    #[test]
    fn equal_timestamp_inventories_apply_absence_and_reappearance_in_order() {
        let worker = worker();
        let mut catalog = Catalog::default();
        catalog.observe(&worker, &[session(0)], 100).unwrap();
        let expected = catalog.work[0].clone();
        catalog.observe(&worker, &[], 100).unwrap();
        assert!(catalog.work[0].missing);
        catalog.observe(&worker, &[session(0)], 100).unwrap();
        assert_eq!(catalog.work, [expected]);
        catalog.observe(&worker, &[], 100).unwrap();
        assert!(catalog.work[0].missing);
    }

    #[test]
    fn stale_inventory_cannot_revive_missing_work_but_reappearance_can() {
        let worker = worker();
        let mut catalog = Catalog::default();
        catalog.observe(&worker, &[session(0)], 100).unwrap();
        catalog.observe(&worker, &[], 102).unwrap();
        let prior = catalog.clone();
        catalog.observe(&worker, &[session(0)], 101).unwrap();
        assert_eq!(catalog, prior);
        let mut returning = session(0);
        returning.name = "renamed".into();
        catalog.observe(&worker, &[returning], 103).unwrap();
        assert_eq!(catalog.work.len(), 1);
        assert!(!catalog.work[0].missing);
        assert_eq!(catalog.work[0].runtime, prior.work[0].runtime);
        assert_eq!(catalog.work[0].name, "renamed");
        assert_eq!(catalog.work[0].last_seen, Some(103));
    }

    #[test]
    fn same_name_replacement_marks_only_the_old_lifetime_missing() {
        let worker = worker();
        let mut catalog = Catalog::default();
        catalog.observe(&worker, &[session(0)], 100).unwrap();
        let original = catalog.work[0].clone();
        catalog
            .set_intent(&original.host, &original.id, Intent::Kept)
            .unwrap();
        let mut replacement = session(0);
        replacement.created += 1;
        catalog.observe(&worker, &[replacement], 101).unwrap();
        assert_eq!(catalog.work.len(), 2);
        assert!(catalog.work[0].missing);
        assert_eq!(catalog.work[0].runtime, original.runtime);
        assert_eq!(catalog.work[0].intent, Intent::Kept);
        assert!(!catalog.work[1].missing);
        assert_eq!(catalog.work[1].name, original.name);
        assert_eq!(
            catalog.work[1].runtime.created,
            original.runtime.created + 1
        );
        assert_eq!(catalog.work[1].intent, Intent::Open);
    }

    #[test]
    fn empty_inventory_preserves_other_host_keys_and_routes() {
        let worker = worker();
        let mut rerouted = worker.clone();
        rerouted.destination = Some("me@other".into());
        let mut other = worker.clone();
        other.key = "other-peer".into();
        let mut catalog = Catalog::default();
        for worker in [&worker, &rerouted, &other] {
            catalog.observe(worker, &[session(0)], 100).unwrap();
        }
        let prior = catalog.clone();
        catalog.observe(&worker, &[], 101).unwrap();
        assert!(catalog.work[0].missing);
        assert_eq!(catalog.work[1..], prior.work[1..]);
        assert_eq!(catalog.hosts[1..], prior.hosts[1..]);
        catalog.observe(&rerouted, &[], 101).unwrap();
        assert!(catalog.work[0].missing);
        assert!(catalog.work[1].missing);
        assert_eq!(catalog.work[2], prior.work[2]);
    }

    #[test]
    fn legacy_catalog_without_missing_field_retains_unknown_liveness() {
        let dir = TempDir::new();
        let path = dir.path().join("continuity.json");
        let mut catalog = Catalog::default();
        catalog.observe(&worker(), &[session(0)], 100).unwrap();
        let mut raw: serde_json::Value =
            serde_json::from_slice(&catalog.encode().unwrap()).unwrap();
        raw["work"][0].as_object_mut().unwrap().remove("missing");
        std::fs::write(&path, serde_json::to_vec(&raw).unwrap()).unwrap();
        let loaded = load(path.to_str().unwrap()).unwrap();
        assert!(!loaded.work[0].missing);
        assert_eq!(loaded, catalog);
    }

    #[test]
    fn friendly_names_and_newer_observations_survive_stale_inventory() {
        let mut worker = worker();
        let mut catalog = Catalog::default();
        catalog.observe(&worker, &[session(0)], 100).unwrap();
        catalog.observe(&worker, &[session(0)], 101).unwrap();
        assert_eq!(catalog.hosts[0].host.name, "Build computer");
        assert_eq!(catalog.work[0].host.name, "Build computer");
        let prior = catalog.clone();
        worker.name = "Stale name".into();
        let mut stale = session(0);
        stale.name = "stale-work".into();
        catalog.observe(&worker, &[stale, session(1)], 99).unwrap();
        assert_eq!(catalog, prior);
        worker.name = "Configured name".into();
        catalog.observe(&worker, &[session(0)], 102).unwrap();
        assert_eq!(catalog.hosts[0].host.name, "Configured name");
        assert_eq!(catalog.work[0].host.name, "Configured name");
        let mut fallback = worker.clone();
        fallback.name = fallback.key.clone();
        catalog.set_aliases(&fallback, &[]).unwrap();
        let imported = saved(&fallback, &catalog.work[0].runtime);
        catalog.seed(&[imported]).unwrap();
        assert_eq!(catalog.hosts[0].host.name, "Configured name");
        assert_eq!(catalog.work[0].host.name, "Configured name");
        worker.name = worker.key.clone();
        catalog.observe(&worker, &[session(0)], 103).unwrap();
        assert_eq!(catalog.hosts[0].host.name, worker.key);
        assert_eq!(catalog.work[0].host.name, worker.key);
    }

    #[test]
    fn names_routes_and_runtime_reuse_do_not_transfer_intent() {
        let worker = worker();
        let mut catalog = Catalog::default();
        catalog.observe(&worker, &[session(0)], 100).unwrap();
        let original = catalog.work[0].clone();
        catalog
            .set_intent(&original.host, &original.id, Intent::Complete)
            .unwrap();
        catalog
            .set_origin(&original.host, &original.runtime, origin(90))
            .unwrap();
        for change in 0..5 {
            let mut reused = session(0);
            match change {
                0 => reused.id = "$1".into(),
                1 => reused.server_pid += 1,
                2 => reused.server_start += 1,
                3 => reused.socket_path.push_str("-other"),
                _ => reused.created += 1,
            }
            catalog.observe(&worker, &[reused], 101 + change).unwrap();
        }
        let mut rerouted = worker.clone();
        rerouted.destination = Some("me@other".into());
        catalog.observe(&rerouted, &[session(0)], 110).unwrap();
        let mut other_key = worker.clone();
        other_key.key = "other-peer-id".into();
        catalog.observe(&other_key, &[session(0)], 110).unwrap();
        assert_eq!(catalog.work.len(), 8);
        assert_eq!(catalog.work[0].intent, Intent::Complete);
        assert!(
            catalog.work[1..]
                .iter()
                .all(|work| work.intent == Intent::Open && work.origin.is_none())
        );
        assert!(
            catalog
                .set_intent(
                    &WorkspaceHost::from_worker(&rerouted),
                    &WorkId::Runtime(Identity {
                        socket_path: "/unknown".into(),
                        ..original.runtime
                    }),
                    Intent::Kept
                )
                .is_err()
        );
    }

    #[test]
    fn seed_promotes_exact_runtime_and_restore_preserves_intent() {
        let worker = worker();
        let mut catalog = Catalog::default();
        catalog.observe(&worker, &[session(0)], 100).unwrap();
        let original = catalog.work[0].clone();
        catalog
            .set_intent(&original.host, &original.id, Intent::Kept)
            .unwrap();
        catalog
            .set_origin(&original.host, &original.runtime, origin(99))
            .unwrap();
        let mut saved = saved(&worker, &original.runtime);
        catalog.seed(&[saved.clone()]).unwrap();
        assert_eq!(catalog.work.len(), 1);
        assert_eq!(
            catalog.work[0].id,
            WorkId::Workspace(saved.record.id.clone())
        );
        assert_eq!(catalog.work[0].last_seen, Some(100));
        assert_eq!(catalog.work[0].name, "work-0");
        assert_eq!(catalog.work[0].intent, Intent::Kept);
        assert_eq!(catalog.work[0].origin, Some(origin(99)));
        saved.record.session.created -= 10;
        saved.record.session.id = "$7".into();
        saved.record.lineage = Some(Box::new(crate::workspaces::Lineage {
            previous: original.runtime,
            restored_at: 200,
        }));
        catalog.seed(&[saved.clone()]).unwrap();
        assert_eq!(catalog.work.len(), 1);
        assert_eq!(catalog.work[0].runtime, saved.record.session);
        assert_eq!(catalog.work[0].last_seen, None);
        assert_eq!(catalog.work[0].intent, Intent::Kept);
        assert_eq!(catalog.work[0].origin, Some(origin(99)));
        let mut imported = Catalog::default();
        imported.seed(&[saved]).unwrap();
        assert_eq!(imported.hosts[0].last_seen, None);
        assert_eq!(imported.work[0].last_seen, None);
        assert_eq!(imported.work[0].directory, "/saved");
        assert_eq!(imported.work[0].program, "");
        assert!(!imported.work[0].missing);
    }

    #[test]
    fn seed_preserves_absence_only_for_the_same_lifetime() {
        let worker = worker();
        let mut catalog = Catalog::default();
        catalog.observe(&worker, &[session(0)], 100).unwrap();
        catalog.observe(&worker, &[], 101).unwrap();
        let mut saved = saved(&worker, &catalog.work[0].runtime);
        catalog.seed(&[saved.clone()]).unwrap();
        assert!(catalog.work[0].missing);
        assert_eq!(
            catalog.work[0].id,
            WorkId::Workspace(saved.record.id.clone())
        );
        saved.record.updated += 1;
        catalog.seed(&[saved.clone()]).unwrap();
        assert!(catalog.work[0].missing);
        saved.record.session.id = "$1".into();
        saved.record.updated += 1;
        catalog.seed(&[saved.clone()]).unwrap();
        assert_eq!(catalog.work[0].runtime, saved.record.session);
        assert!(!catalog.work[0].missing);
        assert_eq!(catalog.work[0].last_seen, None);
        catalog.observe(&worker, &[session(1)], 102).unwrap();
        assert_eq!(catalog.work.len(), 1);
        assert!(!catalog.work[0].missing);
        assert_eq!(catalog.work[0].last_seen, Some(102));
    }

    #[test]
    fn seed_restore_preserves_confirmed_absence_of_merged_runtime() {
        let worker = worker();
        let mut catalog = Catalog::default();
        catalog.observe(&worker, &[session(0)], 100).unwrap();
        let mut saved = saved(&worker, &catalog.work[0].runtime);
        catalog.seed(&[saved.clone()]).unwrap();
        catalog.observe(&worker, &[session(1)], 101).unwrap();
        saved.record.session = catalog.work[1].runtime.clone();
        saved.record.updated += 1;
        catalog.observe(&worker, &[], 102).unwrap();
        catalog.seed(&[saved.clone()]).unwrap();
        assert_eq!(catalog.work.len(), 1);
        assert_eq!(catalog.work[0].runtime, saved.record.session);
        assert!(catalog.work[0].missing);
        assert_eq!(catalog.work[0].last_seen, Some(101));
    }

    #[test]
    fn restore_merges_observed_runtime_without_duplicates() {
        let worker = worker();
        let mut catalog = Catalog::default();
        catalog.observe(&worker, &[session(0)], 100).unwrap();
        let mut saved = saved(&worker, &catalog.work[0].runtime);
        catalog.seed(&[saved.clone()]).unwrap();
        let work = catalog.work[0].clone();
        catalog
            .set_intent(&work.host, &work.id, Intent::Kept)
            .unwrap();
        let mut restored = session(1);
        restored.created += 10;
        catalog.observe(&worker, &[restored], 110).unwrap();
        saved.record.session = catalog.work[1].runtime.clone();
        saved.record.updated += 1;
        catalog.seed(&[saved.clone()]).unwrap();
        assert_eq!(catalog.work.len(), 1);
        assert_eq!(catalog.work[0].runtime, saved.record.session);
        assert_eq!(catalog.work[0].last_seen, Some(110));
        assert_eq!(catalog.work[0].intent, Intent::Kept);
        assert_eq!(catalog.work[0].name, "work-1");
        assert!(!catalog.work[0].missing);
    }

    #[test]
    fn seed_never_joins_a_matching_name_or_changed_destination() {
        let worker = worker();
        let mut catalog = Catalog::default();
        catalog.observe(&worker, &[session(0)], 100).unwrap();
        let original = catalog.work[0].clone();
        catalog
            .set_intent(&original.host, &original.id, Intent::Kept)
            .unwrap();
        let mut saved = saved(&worker, &original.runtime);
        saved.record.name = original.name.clone();
        saved.record.session.socket_path.push_str("-other");
        catalog.seed(&[saved.clone()]).unwrap();
        saved.host.destination = Some("another-host".into());
        saved.record.session = original.runtime;
        catalog.seed(&[saved]).unwrap();
        assert_eq!(catalog.work.len(), 3);
        assert_eq!(catalog.work[0].intent, Intent::Kept);
        assert_eq!(catalog.work[1].intent, Intent::Open);
        assert_eq!(catalog.work[2].intent, Intent::Open);
        assert_eq!(catalog.work[1].last_seen, None);
        assert_eq!(catalog.work[2].last_seen, None);
    }

    #[test]
    fn stale_seed_after_causal_restore_preserves_concurrent_intent_and_observations() {
        for updated in [100, 90] {
            let dir = TempDir::new();
            let path = dir.path().join("continuity.json");
            let path = path.to_str().unwrap();
            let worker = worker();
            let initial = update(
                path,
                Change::Observe {
                    worker: &worker,
                    sessions: &[session(0)],
                    now: 100,
                },
            )
            .unwrap();
            let mut stale = saved(&worker, &initial.work[0].runtime);
            stale.record.updated = 100;
            let catalog = update(path, Change::Seed(&[stale.clone()])).unwrap();
            let work = &catalog.work[0];
            update(
                path,
                Change::Origin {
                    host: &work.host,
                    runtime: &work.runtime,
                    origin: &origin(99),
                },
            )
            .unwrap();
            let mut live = session(1);
            live.created -= 10;
            live.path = "/restored".into();
            live.command = "omp".into();
            let observed = update(
                path,
                Change::Observe {
                    worker: &worker,
                    sessions: &[live],
                    now: 200,
                },
            )
            .unwrap();
            let mut restored = stale.clone();
            restored.record.session = observed.work[1].runtime.clone();
            restored.record.updated = updated;
            restored.record.lineage = Some(Box::new(crate::workspaces::Lineage {
                previous: stale.record.session.clone(),
                restored_at: 200,
            }));
            let mut expected = update(path, Change::Seed(&[restored.clone()])).unwrap();
            assert_eq!(expected.work.len(), 1);
            assert_eq!(expected.work[0].runtime, restored.record.session);
            assert_eq!(expected.work[0].workspace_updated, Some(100));
            assert_eq!(expected.work[0].directory, "/restored");
            assert_eq!(expected.work[0].program, "omp");
            assert_eq!(expected.work[0].last_seen, Some(200));
            assert_eq!(expected.work[0].origin, Some(origin(99)));
            let barrier = Arc::new(Barrier::new(2));
            std::thread::scope(|scope| {
                let barrier_seed = Arc::clone(&barrier);
                let stale = &stale;
                scope.spawn(move || {
                    barrier_seed.wait();
                    update(path, Change::Seed(std::slice::from_ref(stale))).unwrap();
                });
                let work = &expected.work[0];
                scope.spawn(move || {
                    barrier.wait();
                    update(
                        path,
                        Change::Intent {
                            host: &work.host,
                            id: &work.id,
                            intent: Intent::Complete,
                        },
                    )
                    .unwrap();
                });
            });
            expected.work[0].intent = Intent::Complete;
            assert_eq!(load(path).unwrap(), expected);
            assert_eq!(update(path, Change::Seed(&[restored])).unwrap(), expected);
        }
    }

    #[test]
    fn same_runtime_seed_advances_watermark_without_replacing_observed_facts() {
        let worker = worker();
        let mut catalog = Catalog::default();
        catalog.observe(&worker, &[session(0)], 100).unwrap();
        let mut saved = saved(&worker, &catalog.work[0].runtime);
        saved.record.updated = 100;
        catalog.seed(&[saved.clone()]).unwrap();
        saved.record.updated = 110;
        catalog.seed(&[saved.clone()]).unwrap();
        assert_eq!(catalog.work[0].workspace_updated, Some(110));
        assert_eq!(catalog.work[0].name, "work-0");
        assert_eq!(catalog.work[0].directory, "/project");
        assert_eq!(catalog.work[0].last_seen, Some(100));
        let prior = catalog.clone();
        saved.record.session.id = "$1".into();
        saved.record.updated = 105;
        catalog.seed(&[saved.clone()]).unwrap();
        assert_eq!(catalog, prior);
        saved.record.updated = 111;
        catalog.seed(&[saved.clone()]).unwrap();
        assert_eq!(catalog.work[0].runtime, saved.record.session);
        assert_eq!(catalog.work[0].workspace_updated, Some(111));
        assert_eq!(catalog.work[0].last_seen, None);
    }

    #[test]
    fn concurrent_deltas_preserve_intent_origin_and_observation() {
        let dir = TempDir::new();
        let path = dir.path().join("continuity.json");
        let path = path.to_str().unwrap().to_owned();
        let worker = worker();
        let initial = update(
            &path,
            Change::Observe {
                worker: &worker,
                sessions: &[session(0)],
                now: 100,
            },
        )
        .unwrap();
        let work = &initial.work[0];
        let barrier = Arc::new(Barrier::new(3));
        std::thread::scope(|scope| {
            for operation in 0..3 {
                let barrier = Arc::clone(&barrier);
                let path = &path;
                let worker = &worker;
                scope.spawn(move || {
                    barrier.wait();
                    let sessions = [session(0)];
                    let origin = origin(105);
                    let change = match operation {
                        0 => Change::Intent {
                            host: &work.host,
                            id: &work.id,
                            intent: Intent::Complete,
                        },
                        1 => Change::Origin {
                            host: &work.host,
                            runtime: &work.runtime,
                            origin: &origin,
                        },
                        _ => Change::Observe {
                            worker,
                            sessions: &sessions,
                            now: 110,
                        },
                    };
                    update(path, change).unwrap();
                });
            }
        });
        let catalog = load(&path).unwrap();
        assert_eq!(catalog.work[0].intent, Intent::Complete);
        assert_eq!(catalog.work[0].origin, Some(origin(105)));
        assert_eq!(catalog.work[0].last_seen, Some(110));
    }

    #[test]
    fn rejected_observation_preserves_persisted_metadata() {
        let dir = TempDir::new();
        let path = dir.path().join("continuity.json");
        let path = path.to_str().unwrap();
        let worker = worker();
        let previous = update(
            path,
            Change::Observe {
                worker: &worker,
                sessions: &[session(0)],
                now: 100,
            },
        )
        .unwrap();
        let bytes = std::fs::read(path).unwrap();
        let mut invalid = session(2);
        invalid.socket_path = "relative-socket".into();
        assert!(
            update(
                path,
                Change::Observe {
                    worker: &worker,
                    sessions: &[session(1), invalid],
                    now: 101,
                }
            )
            .is_err()
        );
        assert_eq!(std::fs::read(path).unwrap(), bytes);
        assert_eq!(load(path).unwrap(), previous);
    }

    #[test]
    fn dangling_catalog_link_is_not_treated_as_missing() {
        let dir = TempDir::new();
        let path = dir.path().join("continuity.json");
        let target = dir.path().join("missing.json");
        std::os::unix::fs::symlink(&target, &path).unwrap();
        assert!(load(path.to_str().unwrap()).is_err());
        assert!(
            update(
                path.to_str().unwrap(),
                Change::Observe {
                    worker: &worker(),
                    sessions: &[],
                    now: 100,
                }
            )
            .is_err()
        );
        assert_eq!(std::fs::read_link(&path).unwrap(), target);
        assert!(!target.exists());
    }

    #[test]
    fn malformed_and_oversized_catalogs_are_never_overwritten() {
        let dir = TempDir::new();
        let path = dir.path().join("continuity.json");
        let path = path.to_str().unwrap();
        let worker = worker();
        let mut valid = Catalog::default();
        valid.observe(&worker, &[session(0)], 100).unwrap();
        let raw: serde_json::Value = serde_json::from_slice(&valid.encode().unwrap()).unwrap();
        let mut nested_unknown = raw.clone();
        nested_unknown["work"][0]["runtime"]["command"] = "do not retain".into();
        let mut control = raw.clone();
        control["work"][0]["name"] = "bad\u{1b}name".into();
        let mut duplicate = raw.clone();
        duplicate["work"]
            .as_array_mut()
            .unwrap()
            .push(raw["work"][0].clone());
        let mut future = raw.clone();
        future["version"] = 2.into();
        let invalid = vec![
            b"{".to_vec(),
            b"null".to_vec(),
            b"{}".to_vec(),
            vec![b' '; CONTINUITY_LIMIT + 1],
            vec![0xff],
            serde_json::to_vec(&nested_unknown).unwrap(),
            serde_json::to_vec(&control).unwrap(),
            serde_json::to_vec(&duplicate).unwrap(),
            serde_json::to_vec(&future).unwrap(),
        ];
        for bytes in invalid {
            std::fs::write(path, &bytes).unwrap();
            assert!(load(path).is_err());
            assert!(
                update(
                    path,
                    Change::Observe {
                        worker: &worker,
                        sessions: &[],
                        now: 200
                    }
                )
                .is_err()
            );
            assert!(
                update(
                    path,
                    Change::Forget {
                        host: &valid.work[0].host,
                        id: &valid.work[0].id,
                    }
                )
                .is_err()
            );
            assert_eq!(std::fs::read(path).unwrap(), bytes);
        }
    }

    #[test]
    fn capacity_rejection_preserves_open_work_and_previous_file() {
        let dir = TempDir::new();
        let path = dir.path().join("continuity.json");
        let path = path.to_str().unwrap();
        let worker = worker();
        let mut catalog = update(
            path,
            Change::Observe {
                worker: &worker,
                sessions: &[session(0)],
                now: 100,
            },
        )
        .unwrap();
        let prior = catalog.clone();
        let bytes = std::fs::read(path).unwrap();
        let sessions: Vec<_> = (1..=1000)
            .map(|index| {
                let mut session = session(index);
                session.path = format!("/{}", "\"".repeat(4095));
                session
            })
            .collect();
        assert!(catalog.observe(&worker, &sessions, 101).is_err());
        assert_eq!(catalog, prior);
        assert!(
            update(
                path,
                Change::Observe {
                    worker: &worker,
                    sessions: &sessions,
                    now: 101
                }
            )
            .is_err()
        );
        assert_eq!(std::fs::read(path).unwrap(), bytes);
        assert_eq!(load(path).unwrap().work[0].intent, Intent::Open);
        let too_many: Vec<_> = (0..=WORK_LIMIT)
            .map(|index| session(index as i64))
            .collect();
        assert!(catalog.observe(&worker, &too_many, 102).is_err());
        assert_eq!(catalog, prior);
    }

    #[test]
    fn realistic_observations_exceed_picker_budget_and_persist() {
        let dir = TempDir::new();
        let path = dir.path().join("continuity.json");
        let path = path.to_str().unwrap();
        let worker = worker();
        let sessions: Vec<_> = (0..256)
            .map(|index| {
                let mut session = session(index);
                session.name = format!("project-{index}-development");
                session.path = format!("/home/developer/projects/project-{index}/worktree");
                session.command = "omp".into();
                session
            })
            .collect();
        update(
            path,
            Change::Observe {
                worker: &worker,
                sessions: &sessions,
                now: 100,
            },
        )
        .unwrap();
        let catalog = load(path).unwrap();
        assert_eq!(catalog.work.len(), 256);
        for (work, session) in catalog.work.iter().zip(&sessions) {
            assert_eq!(work.runtime.id, session.id);
            assert_eq!(work.name, session.name);
            assert_eq!(work.directory, session.path);
            assert_eq!(work.program, "omp");
            assert_eq!(work.last_seen, Some(100));
            assert!(!work.missing);
        }
        assert!(std::fs::metadata(path).unwrap().len() > 64 * 1024);
    }

    #[test]
    fn explicit_forget_frees_capacity_and_preserves_other_routes_and_intent() {
        let dir = TempDir::new();
        let path = dir.path().join("continuity.json");
        let path = path.to_str().unwrap();
        let worker = worker();
        let sessions: Vec<_> = (0..WORK_LIMIT - 1)
            .map(|index| session(index as i64))
            .collect();
        let catalog = update(
            path,
            Change::Observe {
                worker: &worker,
                sessions: &sessions,
                now: 100,
            },
        )
        .unwrap();
        let selected = catalog.work[0].clone();
        let kept = &catalog.work[1];
        update(
            path,
            Change::Intent {
                host: &kept.host,
                id: &kept.id,
                intent: Intent::Kept,
            },
        )
        .unwrap();
        update(
            path,
            Change::Aliases {
                worker: &worker,
                aliases: &["build.example".into()],
            },
        )
        .unwrap();
        let mut rerouted = worker.clone();
        rerouted.destination = Some("me@other".into());
        let catalog = update(
            path,
            Change::Observe {
                worker: &rerouted,
                sessions: &[session(0)],
                now: 100,
            },
        )
        .unwrap();
        let other = catalog.work.last().unwrap();
        let full = update(
            path,
            Change::Intent {
                host: &other.host,
                id: &other.id,
                intent: Intent::Complete,
            },
        )
        .unwrap();
        let bytes = std::fs::read(path).unwrap();
        let incoming = [session(WORK_LIMIT as i64)];
        let observe = Change::Observe {
            worker: &worker,
            sessions: &incoming,
            now: 101,
        };
        assert!(update(path, observe).is_err());
        assert_eq!(std::fs::read(path).unwrap(), bytes);
        assert_eq!(load(path).unwrap(), full);

        let mut expected = full.clone();
        expected.work.remove(0);
        let mut in_memory = full;
        in_memory.forget(&selected.host, &selected.id).unwrap();
        assert_eq!(in_memory, expected);
        let forget = Change::Forget {
            host: &selected.host,
            id: &selected.id,
        };
        assert_eq!(update(path, forget).unwrap(), expected);
        assert_eq!(load(path).unwrap(), expected);
        let bytes = std::fs::read(path).unwrap();
        assert!(update(path, forget).is_err());
        assert_eq!(std::fs::read(path).unwrap(), bytes);

        let admitted = update(path, observe).unwrap();
        for work in &mut expected.work[..WORK_LIMIT - 2] {
            work.missing = true;
        }
        assert_eq!(&admitted.work[..WORK_LIMIT - 1], expected.work);
        assert_eq!(admitted.work.last().unwrap().runtime.id, "$1024");
        assert_eq!(admitted.work[0].intent, Intent::Kept);
        assert_eq!(admitted.work[WORK_LIMIT - 2].intent, Intent::Complete);
        assert_eq!(admitted.hosts[0].aliases, ["build.example"]);
        assert_eq!(admitted.hosts[1], expected.hosts[1]);
        assert_eq!(load(path).unwrap(), admitted);
    }

    #[test]
    fn forgetting_saved_work_preserves_host_and_other_local_work() {
        let worker = worker();
        let mut catalog = Catalog::default();
        catalog
            .observe(&worker, &[session(0), session(1)], 100)
            .unwrap();
        let saved = saved(&worker, &catalog.work[0].runtime);
        catalog.seed(&[saved]).unwrap();
        let selected = catalog.work[0].clone();
        let mut expected = catalog.clone();
        expected.work.remove(0);
        catalog.forget(&selected.host, &selected.id).unwrap();
        assert_eq!(catalog, expected);
        assert!(catalog.forget(&selected.host, &selected.id).is_err());
        assert_eq!(catalog, expected);
    }

    #[test]
    fn accepted_aliases_persist_without_becoming_identity_or_display_authority() {
        let dir = TempDir::new();
        let path = dir.path().join("continuity.json");
        let path = path.to_str().unwrap();
        let worker = worker();
        let aliases = vec!["build".into(), "build.example".into()];
        let catalog = update(
            path,
            Change::Aliases {
                worker: &worker,
                aliases: &aliases,
            },
        )
        .unwrap();
        assert_eq!(catalog.hosts[0].last_seen, None);
        assert_eq!(catalog.hosts[0].aliases, aliases);
        let mut catalog = update(
            path,
            Change::Observe {
                worker: &worker,
                sessions: &[session(0)],
                now: 100,
            },
        )
        .unwrap();
        let saved = saved(&worker, &catalog.work[0].runtime);
        update(path, Change::Seed(&[saved])).unwrap();
        assert_eq!(load(path).unwrap().hosts[0].aliases, aliases);
        let prior = catalog.clone();
        assert!(
            catalog
                .set_aliases(&worker, &["bad\nalias".into()])
                .is_err()
        );
        assert_eq!(catalog, prior);
        assert!(
            catalog
                .set_aliases(&worker, &vec!["alias".into(); 17])
                .is_err()
        );
        assert_eq!(catalog, prior);
        let mut rerouted = worker.clone();
        rerouted.destination = Some("different-host".into());
        catalog.observe(&rerouted, &[], 101).unwrap();
        assert!(catalog.hosts[1].aliases.is_empty());
        assert_eq!(catalog.hosts[0].aliases, aliases);
        catalog.set_aliases(&worker, &["new-alias".into()]).unwrap();
        assert_eq!(catalog.hosts[0].aliases, ["new-alias"]);
        assert_eq!(catalog.hosts[0].host.name, "Build computer");
    }

    #[test]
    fn conflicting_restore_intent_does_not_discard_either_entry() {
        let worker = worker();
        let mut catalog = Catalog::default();
        catalog.observe(&worker, &[session(0)], 100).unwrap();
        let mut saved = saved(&worker, &catalog.work[0].runtime);
        catalog.seed(&[saved.clone()]).unwrap();
        let stable = catalog.work[0].clone();
        catalog
            .set_intent(&stable.host, &stable.id, Intent::Complete)
            .unwrap();
        catalog.observe(&worker, &[session(1)], 110).unwrap();
        let runtime = catalog.work[1].clone();
        catalog
            .set_intent(&runtime.host, &runtime.id, Intent::Kept)
            .unwrap();
        saved.record.session = runtime.runtime;
        saved.record.updated += 1;
        let prior = catalog.clone();
        assert!(catalog.seed(&[saved]).is_err());
        assert_eq!(catalog, prior);
    }

    #[test]
    fn computer_capacity_keeps_existing_history() {
        let worker = worker();
        let mut catalog = Catalog::default();
        for index in 0..HOST_LIMIT {
            let mut worker = worker.clone();
            worker.key = format!("peer-{index}");
            catalog.observe(&worker, &[], index as i64).unwrap();
        }
        let prior = catalog.clone();
        assert!(catalog.observe(&worker, &[], 1000).is_err());
        assert_eq!(catalog, prior);
        assert_eq!(catalog.hosts[0].last_seen, Some(0));
    }

    #[test]
    fn origin_rejects_controls_and_does_not_replace_newer_submission() {
        let worker = worker();
        let mut catalog = Catalog::default();
        catalog.observe(&worker, &[session(0)], 100).unwrap();
        let work = catalog.work[0].clone();
        catalog
            .set_origin(&work.host, &work.runtime, origin(99))
            .unwrap();
        let prior = catalog.clone();
        catalog
            .set_origin(&work.host, &work.runtime, origin(90))
            .unwrap();
        assert_eq!(catalog, prior);
        let mut invalid = origin(101);
        invalid.profile.push('\n');
        assert!(
            catalog
                .set_origin(&work.host, &work.runtime, invalid)
                .is_err()
        );
        assert_eq!(catalog, prior);
    }
}
