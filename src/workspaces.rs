//! Experimental durable workspace protocol; all mutations execute once on the owning computer.
use std::collections::HashSet;
use std::time::Duration;

use serde::{Deserialize, Serialize};

use crate::cancel::Cancel;
use crate::process::{CommandError, run_command};
use crate::tmux::shell_quote;
use crate::workers::Worker;

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub(crate) struct Identity {
    pub id: String,
    pub server_pid: i64,
    pub server_start: i64,
    pub socket_path: String,
    pub created: i64,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub(crate) struct Omp {
    pub session_id: String,
    pub session_file: String,
    pub profile: String,
    pub cwd: String,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub(crate) struct Pane {
    pub id: String,
    pub directory: String,
    pub active: bool,
    pub omp: Option<Omp>,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub(crate) struct Window {
    pub name: String,
    pub layout: String,
    pub active: bool,
    pub panes: Vec<Pane>,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub(crate) struct Record {
    pub id: String,
    pub name: String,
    pub session: Identity,
    pub windows: Vec<Window>,
    pub updated: i64,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub(crate) struct Snapshot {
    pub records: Vec<Record>,
    pub live: Vec<Identity>,
    pub recording: bool,
}

#[derive(Clone, Debug)]
pub(crate) enum Action {
    Scan,
    Disable,
    Restart(Record),
    Stop(Record),
    Forget(String),
    InstallOmp { profile: String },
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub(crate) struct Reply {
    pub snapshot: Snapshot,
    pub restored: Option<Identity>,
    pub detail: String,
}

fn text(value: &str, maximum: usize, empty: bool) -> bool {
    (empty || !value.is_empty()) && value.len() <= maximum && !value.chars().any(char::is_control)
}

fn path(value: &str) -> bool {
    value.starts_with('/') && text(value, 4096, false)
}

fn tmux_id(value: &str, prefix: char) -> bool {
    value.strip_prefix(prefix).is_some_and(|digits| {
        !digits.is_empty() && digits.len() <= 20 && digits.bytes().all(|byte| byte.is_ascii_digit())
    })
}

fn workspace_id(value: &str) -> bool {
    value.len() == 64 && value.bytes().all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

impl Identity {
    pub(crate) fn validate(&self) -> Result<(), String> {
        if tmux_id(&self.id, '$') && self.server_pid > 0 && self.server_start > 0
            && self.created > 0 && path(&self.socket_path)
        {
            Ok(())
        } else {
            Err("Invalid workspace tmux lifetime identity.".into())
        }
    }
}

impl Record {
    pub(crate) fn validate(&self) -> Result<(), String> {
        self.session.validate()?;
        let invalid = || "Invalid saved workspace metadata.".to_owned();
        if !workspace_id(&self.id) || !text(&self.name, 256, false)
            || self.name.contains([':', '.']) || self.updated < 0
            || self.windows.is_empty() || self.windows.len() > 32
            || self.windows.iter().filter(|window| window.active).count() != 1
        {
            return Err(invalid());
        }
        let mut ids = HashSet::new();
        for window in &self.windows {
            if !text(&window.name, 256, false) || !text(&window.layout, 32768, false)
                || !window.layout.bytes().all(|byte| byte.is_ascii_hexdigit() || b",x{}[]".contains(&byte))
                || window.panes.is_empty() || window.panes.len() > 128
                || window.panes.iter().filter(|pane| pane.active).count() != 1
            {
                return Err(invalid());
            }
            for pane in &window.panes {
                if !tmux_id(&pane.id, '%') || !ids.insert(&pane.id) || !path(&pane.directory) {
                    return Err(invalid());
                }
                if let Some(omp) = &pane.omp
                    && (!text(&omp.session_id, 256, false) || !path(&omp.session_file)
                        || !path(&omp.cwd) || !text(&omp.profile, 64, true)
                        || !omp.profile.bytes().all(|byte| byte.is_ascii_lowercase()
                            || byte.is_ascii_digit() || b"._-".contains(&byte)))
                {
                    return Err(invalid());
                }
            }
        }
        if ids.len() > 128 { return Err(invalid()); }
        Ok(())
    }
}

pub(crate) fn execute(cancel: &Cancel, worker: &Worker, action: &Action) -> Result<Reply, String> {
    let source = include_str!("../adapters/workspaces.py");
    let request = match action {
        Action::Scan => serde_json::json!({"action": "scan"}),
        Action::Disable => serde_json::json!({"action": "disable"}),
        Action::Restart(record) | Action::Stop(record) => {
            record.validate()?;
            serde_json::json!({"action": if matches!(action, Action::Restart(_)) { "restart" } else { "stop" }, "record": record})
        }
        Action::Forget(id) => {
            if !workspace_id(id) { return Err("Invalid workspace id.".into()); }
            serde_json::json!({"action": "forget", "id": id})
        }
        Action::InstallOmp { profile } => serde_json::json!({
            "action": "install_omp", "profile": profile,
            "extension": include_str!("../adapters/pi/delux-workspaces.ts"),
        }),
    };
    let payload = serde_json::to_string(&request).map_err(|error| error.to_string())?;
    if payload.len() > 768 * 1024 { return Err("Workspace request exceeds size limit.".into()); }
    // Keep one copy of the helper even when the installer embeds it in the
    // extension. This also stays below Linux's per-argument execve limit.
    let bootstrap = format!(
        "_DELUX_SOURCE = {}\nexec(_DELUX_SOURCE)",
        serde_json::to_string(source).map_err(|error| error.to_string())?,
    );
    let script = format!("python3 -c {} {}", shell_quote(&bootstrap), shell_quote(&payload));
    if script.len() > 120 * 1024 {
        return Err("Workspace request exceeds the safe transport argument limit; no operation was started.".into());
    }
    let command = crate::app::computer_command(worker, &script, false, false);
    let result = run_command(cancel, &command, Duration::from_secs(25), false);
    if (matches!(result, Err(CommandError::Timeout(_)))
        || result.as_ref().is_ok_and(|result| result.code == 255))
        && command.iter().any(|arg| arg == "ControlMaster=auto")
        && let Some(destination) = worker.destination.as_deref()
    {
        crate::ssh_mux::reset_destination(destination);
    }
    let result = result.map_err(|error| format!("{error}. Outcome unknown; rescan before retrying."))?;
    if result.code != 0 {
        let detail: String = result.stderr.trim().chars().take(1500).collect();
        return Err(format!("Workspace operation exited {}: {}. Outcome unknown; rescan before retrying.", result.code, detail));
    }
    let malformed = || "Invalid workspace response; computer state is unknown.".to_owned();
    let reply: Reply = serde_json::from_str(&result.stdout).map_err(|_| malformed())?;
    if reply.snapshot.records.len() > 128 || reply.snapshot.live.len() > 128
        || !text(&reply.detail, 8192, true)
    {
        return Err(malformed());
    }
    let mut ids = HashSet::new();
    for record in &reply.snapshot.records {
        record.validate()?;
        if !ids.insert(&record.id) { return Err(malformed()); }
    }
    let mut live = HashSet::new();
    for identity in &reply.snapshot.live {
        identity.validate()?;
        if !live.insert((&identity.socket_path, &identity.id, identity.server_pid, identity.server_start, identity.created)) {
            return Err(malformed());
        }
    }
    if let Some(identity) = &reply.restored {
        identity.validate()?;
        if !matches!(action, Action::Restart(_)) || !reply.snapshot.live.contains(identity) {
            return Err(malformed());
        }
    }
    Ok(reply)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn record() -> Record {
        Record {
            id: "a".repeat(64),
            name: "workspace".into(),
            session: Identity {
                id: "$0".into(),
                server_pid: 12,
                server_start: 34,
                socket_path: "/tmp/tmux-501/default".into(),
                created: 56,
            },
            windows: vec![Window {
                name: "shell".into(),
                layout: "b25e,80x24,0,0,0".into(),
                active: true,
                panes: vec![Pane {
                    id: "%0".into(),
                    directory: "/home/user".into(),
                    active: true,
                    omp: None,
                }],
            }],
            updated: 78,
        }
    }

    #[test]
    fn workspace_record_round_trips_without_process_or_command_replay_metadata() {
        let record = record();
        record.validate().unwrap();
        let encoded = serde_json::to_string(&record).unwrap();
        assert_eq!(serde_json::from_str::<Record>(&encoded).unwrap(), record);
        assert!(!encoded.contains("command"));
    }

    #[test]
    fn workspace_record_rejects_unsafe_ids_paths_and_duplicate_panes() {
        let mut value = record();
        value.id = "../escape".into();
        assert!(value.validate().is_err());
        let mut value = record();
        value.windows[0].panes[0].directory = "/tmp/path\ninjection".into();
        assert!(value.validate().is_err());
        let mut value = record();
        let mut duplicate = value.windows[0].panes[0].clone();
        duplicate.active = false;
        value.windows[0].panes.push(duplicate);
        assert!(value.validate().is_err());
        let mut value = record();
        value.session.server_start = 0;
        assert!(value.validate().is_err());
    }
}
