//! Experimental durable workspace protocol; all mutations execute once on the owning computer.
use std::collections::HashSet;
use std::time::Duration;

use serde::{Deserialize, Serialize};

use crate::cancel::Cancel;
use crate::process::{CommandError, run_command_with_input};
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
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lineage: Option<Box<Lineage>>,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub(crate) struct Lineage {
    pub previous: Identity,
    pub restored_at: i64,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub(crate) struct Snapshot {
    pub records: Vec<Record>,
    pub live: Vec<Identity>,
    pub recording: bool,
    #[serde(default)]
    pub pending_restarts: Vec<String>,
}

#[derive(Clone, Debug)]
pub(crate) enum Action {
    Scan,
    Inspect,
    Disable,
    Restart(Record),
    ChooseOmp {
        record: Record,
        pane_id: String,
        profile: String,
    },
    Stop(Record),
    Forget(String),
    PrepareOmp,
    InstallOmp {
        profile: String,
    },
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub(crate) struct Reply {
    pub snapshot: Snapshot,
    pub restored: Option<Identity>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub recorder_path: Option<String>,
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
    value.len() == 64
        && value
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

impl Identity {
    pub(crate) fn validate(&self) -> Result<(), String> {
        self.validate_fields()
    }

    pub(crate) fn from_session(session: &crate::tmux::Session) -> Self {
        Self {
            id: session.id.clone(),
            server_pid: session.server_pid,
            server_start: session.server_start,
            socket_path: session.socket_path.clone(),
            created: session.created,
        }
    }

    fn validate_fields(&self) -> Result<(), String> {
        if tmux_id(&self.id, '$')
            && self.server_pid > 0
            && self.server_start > 0
            && self.created > 0
            && path(&self.socket_path)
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
        if let Some(lineage) = &self.lineage {
            lineage.previous.validate()?;
            if lineage.restored_at < 0 {
                return Err("Invalid workspace restoration time.".into());
            }
        }
        let invalid = || "Invalid saved workspace metadata.".to_owned();
        if !workspace_id(&self.id)
            || !text(&self.name, 256, false)
            || self.name.contains([':', '.'])
            || self.updated < 0
            || self.windows.is_empty()
            || self.windows.len() > 32
            || self.windows.iter().filter(|window| window.active).count() != 1
        {
            return Err(invalid());
        }
        let mut ids = HashSet::new();
        for window in &self.windows {
            if !text(&window.name, 256, false)
                || !text(&window.layout, 32768, false)
                || !window
                    .layout
                    .bytes()
                    .all(|byte| byte.is_ascii_hexdigit() || b",x{}[]".contains(&byte))
                || window.panes.is_empty()
                || window.panes.len() > 128
                || window.panes.iter().filter(|pane| pane.active).count() != 1
            {
                return Err(invalid());
            }
            for pane in &window.panes {
                if !tmux_id(&pane.id, '%') || !ids.insert(&pane.id) || !path(&pane.directory) {
                    return Err(invalid());
                }
                if let Some(omp) = &pane.omp
                    && (!text(&omp.session_id, 256, false)
                        || !path(&omp.session_file)
                        || !path(&omp.cwd)
                        || !text(&omp.profile, 64, true)
                        || !omp.profile.bytes().all(|byte| {
                            byte.is_ascii_lowercase()
                                || byte.is_ascii_digit()
                                || b"._-".contains(&byte)
                        }))
                {
                    return Err(invalid());
                }
            }
        }
        if ids.len() > 128 {
            return Err(invalid());
        }
        Ok(())
    }
}

pub(crate) fn execute(cancel: &Cancel, worker: &Worker, action: &Action) -> Result<Reply, String> {
    let source = include_str!("../adapters/workspaces.py");
    let request = match action {
        Action::Scan => serde_json::json!({"action": "scan"}),
        Action::Inspect => serde_json::json!({"action": "inspect"}),
        Action::Disable => serde_json::json!({"action": "disable"}),
        Action::PrepareOmp => serde_json::json!({
            "action": "prepare_omp",
            "extension": include_str!("../adapters/pi/delux-workspaces.ts"),
        }),
        Action::Restart(record) => {
            record.validate()?;
            serde_json::json!({
                "action": "restart", "record": record,
                "extension": include_str!("../adapters/pi/delux-workspaces.ts"),
            })
        }
        Action::ChooseOmp {
            record,
            pane_id,
            profile,
        } => {
            record.validate()?;
            if !record
                .windows
                .iter()
                .flat_map(|window| &window.panes)
                .any(|pane| pane.id == *pane_id && pane.omp.is_none())
            {
                return Err(
                    "Choose an unrecorded pane; exact conversations cannot be replaced.".into(),
                );
            }
            let launcher = crate::launcher::Launcher {
                mode: crate::launcher::LaunchMode::ResumeOmp,
                profile: profile.clone(),
                command: String::new(),
            };
            launcher.validate()?;
            serde_json::json!({
                "action": "choose_omp", "record": record, "pane_id": pane_id,
                "profile": profile.trim(),
                "extension": include_str!("../adapters/pi/delux-workspaces.ts"),
            })
        }
        Action::Stop(record) => {
            record.validate()?;
            serde_json::json!({"action": "stop", "record": record})
        }
        Action::Forget(id) => {
            if !workspace_id(id) {
                return Err("Invalid workspace id.".into());
            }
            serde_json::json!({"action": "forget", "id": id})
        }
        Action::InstallOmp { profile } => serde_json::json!({
            "action": "install_omp", "profile": profile,
            "extension": include_str!("../adapters/pi/delux-workspaces.ts"),
        }),
    };
    // Keep the worker and request out of argv: large inline scripts exceed SSH
    // mux packet/exec limits and expose identities to process inventory scans.
    let payload = serde_json::to_vec(&(source, request)).map_err(|error| error.to_string())?;
    if payload.len() > 768 * 1024 {
        return Err("Workspace request exceeds size limit.".into());
    }
    let bootstrap = "import json,sys\n\
        _DELUX_SOURCE, request = json.load(sys.stdin.buffer)\n\
        sys.argv = [sys.argv[0], json.dumps(request)]\n\
        exec(_DELUX_SOURCE)";
    let script = format!("python3 -c {}", shell_quote(bootstrap));
    let command = crate::app::computer_command(worker, &script, false, false);
    let result = run_command_with_input(cancel, &command, Duration::from_secs(25), &payload);
    if (matches!(result, Err(CommandError::Timeout(_)))
        || result.as_ref().is_ok_and(|result| result.code == 255))
        && command.iter().any(|arg| arg == "ControlMaster=auto")
        && let Some(destination) = worker.destination.as_deref()
    {
        crate::ssh_mux::reset_destination(destination);
    }
    let result =
        result.map_err(|error| format!("{error}. Outcome unknown; rescan before retrying."))?;
    if result.code != 0 {
        let detail: String = result.stderr.trim().chars().take(1500).collect();
        return Err(format!(
            "Workspace operation exited {}: {}. No operation was retried; inspect the computer before retrying a stop or restart.",
            result.code,
            detail.trim_end_matches('.')
        ));
    }
    let malformed = || "Invalid workspace response; computer state is unknown.".to_owned();
    let reply: Reply = serde_json::from_str(&result.stdout).map_err(|_| malformed())?;
    if reply.snapshot.records.len() > 128
        || reply.snapshot.live.len() > 128
        || reply.snapshot.pending_restarts.len() > 128
        || reply
            .snapshot
            .pending_restarts
            .iter()
            .any(|id| !workspace_id(id))
        || !text(&reply.detail, 8192, true)
    {
        return Err(malformed());
    }
    let mut ids = HashSet::new();
    for record in &reply.snapshot.records {
        record.validate()?;
        if !ids.insert(&record.id) {
            return Err(malformed());
        }
    }
    let mut live = HashSet::new();
    for identity in &reply.snapshot.live {
        identity.validate()?;
        if !live.insert((
            &identity.socket_path,
            &identity.id,
            identity.server_pid,
            identity.server_start,
            identity.created,
        )) {
            return Err(malformed());
        }
    }
    if matches!(action, Action::PrepareOmp) != reply.recorder_path.is_some()
        || reply
            .recorder_path
            .as_deref()
            .is_some_and(|value| !path(value))
    {
        return Err(malformed());
    }
    if let Some(identity) = &reply.restored {
        identity.validate()?;
        if !matches!(action, Action::Restart(_) | Action::ChooseOmp { .. })
            || !reply.snapshot.live.contains(identity)
        {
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
            lineage: None,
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
