use crate::cancel::Cancel;
use crate::files::{read_utf8, xdg_path};
use crate::options::Options;
use crate::process::{CommandError, CommandResult, run_command_with_env};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::time::Duration;

const DISCOVERY_OUTPUT_LIMIT: usize = 16 * 1024 * 1024;
const INVALID_CONFIG_SHAPE: &str = "Use a hosts object of key: SSH-destination pairs, a names object of nonempty key: display-name pairs, and an ignore array of names";
const INVALID_INVENTORY: &str = "Tailscale returned a malformed peer inventory";

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct Config {
    pub hosts: BTreeMap<String, String>,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub names: BTreeMap<String, String>,
    pub ignore: Vec<String>,
    pub lan: BTreeMap<String, crate::lan::Address>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Worker {
    pub key: String,
    pub name: String,
    pub destination: Option<String>,
    pub online: Option<bool>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum DiscoveryCode {
    TailscaleCliMissing,
    TailscaleUnavailable,
    TailscaleStopped,
    TailscaleNeedsLogin,
    TailscaleMalformed,
    TailscaleTimeout,
    TailscaleFailed,
    LanFailed,
    ConfigNameMigrationFailed,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct DiscoveryDiagnostic {
    pub code: DiscoveryCode,
    pub detail: String,
    pub action: String,
}

impl DiscoveryDiagnostic {
    fn new(code: DiscoveryCode, detail: &str) -> Self {
        let action = match code {
            DiscoveryCode::TailscaleCliMissing => {
                "Install the Tailscale CLI or add it to PATH, then refresh. Local, LAN and configured SSH computers remain available."
            }
            DiscoveryCode::TailscaleUnavailable => {
                "Open the Tailscale app or ask your administrator to start the Tailscale service, then refresh."
            }
            DiscoveryCode::TailscaleStopped => {
                "Connect Tailscale in its app or run tailscale up yourself, then refresh."
            }
            DiscoveryCode::TailscaleNeedsLogin => {
                "Sign in through the Tailscale app or run tailscale login yourself, then refresh."
            }
            DiscoveryCode::TailscaleMalformed => {
                "Check tailscale status --json and update or repair the Tailscale installation, then refresh."
            }
            DiscoveryCode::TailscaleTimeout => {
                "Check whether the Tailscale app or service is responding, then refresh."
            }
            DiscoveryCode::TailscaleFailed => {
                "Check tailscale status --json for the local failure, then refresh."
            }
            DiscoveryCode::LanFailed => {
                "Check local network and multicast access, then refresh. Configured SSH computers remain available."
            }
            DiscoveryCode::ConfigNameMigrationFailed => {
                "Check the CLI configuration and its file permissions, then refresh to save the discovered computer name."
            }
        };
        Self {
            code,
            detail: crate::display::display(detail.trim(), 400),
            action: action.into(),
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DiscoveryScope {
    pub names: BTreeMap<String, String>,
    local_only: bool,
    no_local: bool,
    selected: Option<Vec<Worker>>,
    hosts: BTreeMap<String, String>,
    ignore: Vec<String>,
    aliases: BTreeMap<String, BTreeMap<String, Vec<String>>>,
    node_ids: HashSet<String>,
}

impl DiscoveryScope {
    pub(crate) fn new(config: &Config, opts: &Options) -> Result<Self, String> {
        let selected = if !opts.local_only && !opts.hosts.is_empty() {
            Some(
                opts.hosts
                    .iter()
                    .map(|name| explicit_worker(name, config))
                    .collect::<Result<_, _>>()?,
            )
        } else {
            None
        };
        Ok(Self {
            names: config.names.clone(),
            local_only: opts.local_only,
            no_local: opts.no_local,
            selected,
            hosts: config.hosts.clone(),
            ignore: config.ignore.clone(),
            aliases: BTreeMap::new(),
            node_ids: HashSet::new(),
        })
    }

    pub(crate) fn explicitly_added(&self, worker: &Worker) -> bool {
        self.selected.as_ref().is_some_and(|selected| {
            selected
                .iter()
                .any(|entry| entry.key == worker.key && entry.destination == worker.destination)
        }) || std::iter::once(&worker.key)
            .chain(self.aliases_for(worker))
            .any(|key| {
                self.hosts
                    .get(key)
                    .is_some_and(|destination| worker.destination.as_ref() == Some(destination))
            })
    }

    pub fn aliases_for(&self, worker: &Worker) -> &[String] {
        worker
            .destination
            .as_ref()
            .and_then(|destination| self.aliases.get(&worker.key)?.get(destination))
            .map_or(&[], Vec::as_slice)
    }

    pub fn allows(&self, worker: &Worker) -> bool {
        self.allows_with_aliases(worker, self.aliases_for(worker))
    }

    pub fn allows_with_aliases(&self, worker: &Worker, aliases: &[String]) -> bool {
        if self.ignore.iter().any(|ignored| {
            ignored == &worker.key
                || worker.destination.as_ref() == Some(ignored)
                || aliases.contains(ignored)
        }) {
            return false;
        }
        if worker.destination.is_none() {
            return !self.no_local;
        }
        if self.local_only {
            return false;
        }
        if let Some(selected) = &self.selected {
            return selected.iter().any(|selected| {
                selected.key == worker.key && selected.destination == worker.destination
            });
        }
        let configured = self
            .hosts
            .get(&worker.key)
            .or_else(|| aliases.iter().find_map(|alias| self.hosts.get(alias)));
        configured.is_none_or(|destination| worker.destination.as_ref() == Some(destination))
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DiscoveryReport {
    pub workers: Vec<Worker>,
    pub diagnostics: Vec<DiscoveryDiagnostic>,
    pub scope: DiscoveryScope,
}

impl DiscoveryReport {
    pub fn warning(&self) -> String {
        self.diagnostics
            .iter()
            .map(|diagnostic| format!("{} {}", diagnostic.detail, diagnostic.action))
            .collect::<Vec<_>>()
            .join("; ")
    }
}

pub fn validate_destination(value: &str) -> Result<(), String> {
    if value.is_empty()
        || value.len() > 1024
        || value.starts_with('-')
        || !value
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || b"_.@:%+[]-".contains(&c))
    {
        return Err("SSH destination must be a host/alias or user@host, not a command".into());
    }
    Ok(())
}

/// Replaces or adds an SSH user without changing the host or IPv6 brackets.
pub fn with_user(destination: &str, user: &str) -> Result<String, String> {
    if user.is_empty()
        || user.len() > 64
        || user.starts_with('-')
        || !user
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || b"._-".contains(&c))
    {
        return Err(
            "SSH user must be 1–64 ASCII letters, digits, '.', '_', or '-', and not start with '-'"
                .into(),
        );
    }
    validate_destination(destination)?;
    let host = destination
        .rsplit_once('@')
        .map_or(destination, |(_, host)| host);
    let result = format!("{user}@{host}");
    validate_destination(&result)?;
    Ok(result)
}

pub fn default_config_path() -> Result<String, String> {
    xdg_path("XDG_CONFIG_HOME", ".config", "cli.json")
}

pub fn load_config(path: &str) -> Result<Config, String> {
    let Some(raw) = read_utf8(path, "CLI configuration")? else {
        return Ok(Config::default());
    };
    let fields: serde_json::Value = serde_json::from_str(&raw)
        .map_err(|_| "CLI configuration must be a JSON object".to_string())?;
    let fields = match fields {
        serde_json::Value::Object(fields) => fields,
        _ => return Err("CLI configuration must be a JSON object".into()),
    };
    if fields
        .keys()
        .any(|name| name != "hosts" && name != "names" && name != "ignore" && name != "lan")
    {
        return Err("CLI configuration accepts only 'hosts', 'names', 'ignore', and 'lan'".into());
    }
    let mut config = Config::default();
    if let Some(hosts) = fields.get("hosts") {
        let hosts = hosts.as_object().ok_or(INVALID_CONFIG_SHAPE)?;
        for (name, target) in hosts {
            let target = target.as_str().ok_or(INVALID_CONFIG_SHAPE)?;
            config.hosts.insert(name.clone(), target.into());
        }
    }
    if let Some(names) = fields.get("names") {
        let names = names.as_object().ok_or(INVALID_CONFIG_SHAPE)?;
        for (key, name) in names {
            let name = name.as_str().ok_or(INVALID_CONFIG_SHAPE)?;
            if key.is_empty() || name.is_empty() {
                return Err(INVALID_CONFIG_SHAPE.into());
            }
            config.names.insert(key.clone(), name.into());
        }
    }
    if let Some(ignored) = fields.get("ignore") {
        let ignored = ignored.as_array().ok_or(INVALID_CONFIG_SHAPE)?;
        for name in ignored {
            let name = name.as_str().ok_or(INVALID_CONFIG_SHAPE)?;
            config.ignore.push(name.into());
        }
    }
    if let Some(lan) = fields.get("lan") {
        config.lan = serde_json::from_value(lan.clone())
            .map_err(|_| "Use a lan object of SSH-destination: {hostname, port} pairs")?;
        for (destination, address) in &config.lan {
            validate_destination(destination)?;
            address.validate()?;
        }
    }
    for (name, target) in &config.hosts {
        if name.is_empty() {
            return Err(INVALID_CONFIG_SHAPE.into());
        }
        validate_destination(target)?;
    }
    if config.ignore.iter().any(String::is_empty) {
        return Err(INVALID_CONFIG_SHAPE.into());
    }
    Ok(config)
}

/// Atomically saves a host mapping under the configuration's persistent lock, merging
/// with the current file so concurrent savers keep each other's routes and display names.
/// Refuses invalid existing configuration and uses private directory/file modes.
pub fn save_host_mapping(
    path: &str,
    key: &str,
    name: &str,
    destination: &str,
) -> Result<(), String> {
    write_host_mapping(path, key, name, destination, false)
}

/// Inserts a new computer, checking the latest configuration under its lock.
pub(crate) fn add_host_mapping(path: &str, name: &str, destination: &str) -> Result<(), String> {
    write_host_mapping(path, name, name, destination, true)
}

fn write_host_mapping(
    path: &str,
    key: &str,
    name: &str,
    destination: &str,
    create_only: bool,
) -> Result<(), String> {
    #[derive(Serialize)]
    struct SavedConfig<'a> {
        hosts: &'a BTreeMap<String, String>,
        #[serde(skip_serializing_if = "BTreeMap::is_empty")]
        names: &'a BTreeMap<String, String>,
        ignore: &'a [String],
        lan: &'a BTreeMap<String, crate::lan::Address>,
    }
    if key.is_empty() || name.is_empty() {
        return Err("Host mapping key and name must not be empty".into());
    }
    validate_destination(destination)?;
    crate::state::locked_update(path, |target| {
        let mut config = load_config(target)?;
        if create_only
            && (key == "local"
                || config.hosts.contains_key(key)
                || config.hosts.values().any(|value| value == destination))
        {
            return Err(
                "That computer name or SSH destination already exists; choose another.".into(),
            );
        }
        config.hosts.insert(key.into(), destination.into());
        if name == key {
            config.names.remove(key);
        } else {
            config.names.insert(key.into(), name.into());
        }
        let mut raw = serde_json::to_vec_pretty(&SavedConfig {
            hosts: &config.hosts,
            names: &config.names,
            ignore: &config.ignore,
            lan: &config.lan,
        })
        .map_err(|error| format!("Serialize CLI configuration: {error}"))?;
        raw.push(b'\n');
        Ok(((), raw))
    })
}

#[cfg(target_os = "macos")]
fn local_network_name() -> Option<String> {
    use std::ffi::{CStr, c_char, c_void};

    #[link(name = "SystemConfiguration", kind = "framework")]
    unsafe extern "C" {
        fn SCDynamicStoreCopyLocalHostName(store: *const c_void) -> *const c_void;
    }
    #[link(name = "CoreFoundation", kind = "framework")]
    unsafe extern "C" {
        fn CFStringGetCString(
            string: *const c_void,
            buffer: *mut c_char,
            size: isize,
            encoding: u32,
        ) -> u8;
        fn CFRelease(value: *const c_void);
    }

    // SAFETY: a null store requests the system's current local network name.
    let name = unsafe { SCDynamicStoreCopyLocalHostName(std::ptr::null()) };
    if name.is_null() {
        return None;
    }
    let mut buffer = [0 as c_char; 256];
    // SAFETY: name is an owned CFString; the writable buffer has the given size.
    let converted = unsafe {
        let converted = CFStringGetCString(
            name,
            buffer.as_mut_ptr(),
            buffer.len() as isize,
            0x0800_0100, // kCFStringEncodingUTF8
        );
        CFRelease(name);
        converted != 0
    };
    if !converted {
        return None;
    }
    // SAFETY: successful CFStringGetCString conversion NUL-terminates the buffer.
    let name = unsafe { CStr::from_ptr(buffer.as_ptr()) }.to_str().ok()?;
    (!name.is_empty()).then(|| name.to_owned())
}

fn local_name() -> String {
    #[cfg(target_os = "macos")]
    if let Some(name) = local_network_name() {
        return name;
    }
    let system = rustix::system::uname();
    let hostname = system.nodename().to_bytes();
    String::from_utf8_lossy(hostname.strip_suffix(b".local").unwrap_or(hostname)).into_owned()
}

pub fn local_worker() -> Worker {
    Worker {
        key: "local".into(),
        name: local_name(),
        destination: None,
        online: Some(true),
    }
}

pub fn explicit_worker(name: &str, config: &Config) -> Result<Worker, String> {
    if name == "local" {
        return Ok(local_worker());
    }
    let target = config.hosts.get(name).map(String::as_str).unwrap_or(name);
    validate_destination(target)?;
    Ok(Worker {
        key: name.into(),
        name: config
            .names
            .get(name)
            .map(String::as_str)
            .unwrap_or(name)
            .into(),
        destination: Some(target.into()),
        online: None,
    })
}

pub fn tailscale_command() -> Option<String> {
    if let Some(path) = std::env::var_os("PATH") {
        for directory in std::env::split_paths(&path) {
            let candidate = directory.join("tailscale");
            if !candidate.is_file() {
                continue;
            }
            if rustix::fs::access(&candidate, rustix::fs::Access::EXEC_OK).is_err() {
                continue;
            }
            // Never execute a program found relative to the working directory.
            if candidate.is_absolute() {
                return Some(candidate.to_string_lossy().into_owned());
            }
            break;
        }
    }
    #[cfg(target_os = "macos")]
    {
        let bundled = std::path::Path::new("/Applications/Tailscale.app/Contents/MacOS/Tailscale");
        if bundled.is_file() {
            return Some(bundled.to_string_lossy().into_owned());
        }
    }
    None
}

fn field<'a, T: Deserialize<'a>>(
    fields: &'a serde_json::Map<String, serde_json::Value>,
    name: &str,
) -> Result<Option<T>, String> {
    fields
        .get(name)
        .map(T::deserialize)
        .transpose()
        .map_err(|_| INVALID_INVENTORY.into())
}

fn tagged(fields: &serde_json::Map<String, serde_json::Value>) -> Result<bool, String> {
    match fields.get("Tags") {
        None | Some(serde_json::Value::Null) => Ok(false),
        Some(value) => {
            let tags = value.as_array().ok_or(INVALID_INVENTORY)?;
            if tags.iter().any(|tag| !tag.is_string()) {
                return Err(INVALID_INVENTORY.into());
            }
            Ok(!tags.is_empty())
        }
    }
}

fn ignored_worker(name: &str, config: &Config) -> bool {
    config.ignore.iter().any(|ignored| name == ignored)
}

pub fn configured_workers(config: &Config, matched: &HashSet<String>) -> Vec<Worker> {
    config
        .hosts
        .iter()
        .filter(|(name, _)| {
            name.as_str() != "local" && !matched.contains(*name) && !ignored_worker(name, config)
        })
        .map(|(name, target)| Worker {
            key: name.clone(),
            name: config.names.get(name).unwrap_or(name).clone(),
            destination: Some(target.clone()),
            online: None,
        })
        .collect()
}

#[cfg(test)]
pub(crate) fn peer_workers(raw: &str, config: &Config) -> Result<Vec<Worker>, String> {
    let status = serde_json::from_str(raw).map_err(|_| INVALID_INVENTORY.to_string())?;
    parse_peers(&status, config).map(|inventory| inventory.workers)
}

struct PeerInventory {
    workers: Vec<Worker>,
    aliases: BTreeMap<String, BTreeMap<String, Vec<String>>>,
    names: BTreeMap<String, String>,
    node_ids: HashSet<String>,
}

fn parse_peers(
    status: &serde_json::Map<String, serde_json::Value>,
    config: &Config,
) -> Result<PeerInventory, String> {
    let (own_user, own_tagged) = match status.get("Self") {
        Some(value) => {
            let own = value.as_object().ok_or(INVALID_INVENTORY)?;
            (field::<u64>(own, "UserID")?, tagged(own)?)
        }
        None => (None, false),
    };
    let peers = status
        .get("Peer")
        .map(|value| value.as_object().ok_or(INVALID_INVENTORY))
        .transpose()?;
    if field::<&str>(status, "BackendState")? != Some("Running") {
        return Err(
            "Tailscale is not running and connected; use --host for explicit SSH computers".into(),
        );
    }
    let mut inventory = PeerInventory {
        workers: Vec::with_capacity(peers.map_or(0, serde_json::Map::len) + config.hosts.len()),
        aliases: BTreeMap::new(),
        names: BTreeMap::new(),
        node_ids: HashSet::new(),
    };
    let mut matched = HashSet::new();
    for peer in peers.into_iter().flat_map(serde_json::Map::values) {
        let peer = peer.as_object().ok_or(INVALID_INVENTORY)?;
        let id = field::<&str>(peer, "ID")?.unwrap_or("");
        let dns = field::<&str>(peer, "DNSName")?
            .unwrap_or("")
            .trim_end_matches('.');
        let host_name = field::<&str>(peer, "HostName")?.unwrap_or("");
        let os = field::<&str>(peer, "OS")?.unwrap_or("");
        let online = field::<bool>(peer, "Online")?;
        let shared = field::<bool>(peer, "ShareeNode")?.unwrap_or(false);
        let user = field::<u64>(peer, "UserID")?;
        let peer_tagged = tagged(peer)?;
        let restricted = shared
            || own_tagged
            || peer_tagged
            || !matches!((own_user, user), (Some(own), Some(peer)) if own != 0 && own == peer);
        let addresses = peer
            .get("TailscaleIPs")
            .map(|value| value.as_array().ok_or(INVALID_INVENTORY))
            .transpose()?;
        if addresses.is_some_and(|values| values.iter().any(|value| !value.is_string())) {
            return Err(INVALID_INVENTORY.into());
        }
        let short = dns.split_once('.').map(|(short, _)| short).unwrap_or(dns);
        let aliases = [id, dns, short, host_name];
        let mut mapping = "";
        let mut mapping_name = None;
        let mut ignored = false;
        // Restricted peers cannot claim local aliases through their names.
        let aliases = if restricted {
            &aliases[..2]
        } else {
            &aliases[..]
        };
        for &alias in aliases {
            if alias.is_empty() {
                continue;
            }
            if let Some(target) = config.hosts.get(alias) {
                matched.insert(alias.to_owned());
                if mapping.is_empty() {
                    mapping = target;
                    mapping_name = config.names.get(alias).map(String::as_str);
                }
            }
            if ignored_worker(alias, config) {
                ignored = true;
            }
        }
        if ignored || (mapping.is_empty() && (restricted || (os != "linux" && os != "macOS"))) {
            continue;
        }
        let mut target = if mapping.is_empty() { dns } else { mapping };
        if target.is_empty() {
            target = addresses
                .and_then(|values| values.first())
                .and_then(serde_json::Value::as_str)
                .unwrap_or("");
        }
        if target.is_empty() {
            continue;
        }
        validate_destination(target)?;
        let identity = if !id.is_empty() {
            id
        } else if !dns.is_empty() {
            dns
        } else {
            target
        };
        let name = if let Some(name) = config
            .names
            .get(identity)
            .map(String::as_str)
            .or(mapping_name)
        {
            name
        } else if !short.is_empty() {
            short
        } else if !host_name.is_empty() {
            host_name
        } else {
            target
        };
        inventory
            .aliases
            .entry(identity.into())
            .or_default()
            .insert(
                target.into(),
                aliases
                    .iter()
                    .filter(|alias| !alias.is_empty())
                    .map(|alias| (*alias).into())
                    .collect(),
            );
        if !id.is_empty() {
            inventory.node_ids.insert(id.into());
        }
        if config.names.contains_key(identity) || mapping_name.is_some() {
            inventory.names.insert(identity.into(), name.into());
        }
        inventory.workers.push(Worker {
            key: identity.into(),
            name: name.into(),
            destination: Some(target.into()),
            online,
        });
    }
    inventory
        .workers
        .extend(configured_workers(config, &matched));
    Ok(inventory)
}

pub fn discover(
    cancel: &Cancel,
    config: &Config,
    opts: &Options,
) -> Result<DiscoveryReport, String> {
    discover_with(cancel, config, opts, crate::lan::browse)
}

fn tailscale_result(
    result: Result<CommandResult, CommandError>,
    config: &Config,
    scope: &mut DiscoveryScope,
) -> Result<Vec<Worker>, DiscoveryDiagnostic> {
    use DiscoveryCode::*;
    let result = result.map_err(|error| {
        let code = match error {
            CommandError::Timeout(_) => TailscaleTimeout,
            CommandError::InvalidUtf8 | CommandError::OutputLimit(_) => TailscaleMalformed,
            _ => TailscaleFailed,
        };
        DiscoveryDiagnostic::new(code, &error.to_string())
    })?;
    let status =
        serde_json::from_str::<serde_json::Map<String, serde_json::Value>>(&result.stdout).ok();
    let state = status
        .as_ref()
        .and_then(|status| status.get("BackendState"))
        .and_then(serde_json::Value::as_str);
    match state {
        Some("Stopped") => {
            return Err(DiscoveryDiagnostic::new(
                TailscaleStopped,
                "Tailscale is stopped",
            ));
        }
        Some("NeedsLogin") => {
            return Err(DiscoveryDiagnostic::new(
                TailscaleNeedsLogin,
                "Tailscale needs sign-in",
            ));
        }
        Some("NoState" | "Starting") => {
            return Err(DiscoveryDiagnostic::new(
                TailscaleUnavailable,
                "Tailscale service is not ready",
            ));
        }
        Some("Running") | None => {}
        Some(_) => {
            return Err(DiscoveryDiagnostic::new(
                TailscaleFailed,
                "Tailscale is not connected",
            ));
        }
    }
    if result.code != 0 {
        let detail = if result.stderr.trim().is_empty() {
            format!("Tailscale discovery failed (exit status {})", result.code)
        } else {
            result.stderr
        };
        let lower = detail.to_ascii_lowercase();
        let unavailable = [
            "failed to connect to local tailscaled",
            "failed to connect to tailscaled",
            "cannot connect to tailscaled",
            "could not connect to tailscaled",
            "tailscale is not running",
            "tailscaled is not running",
            "connection refused",
            "socket: no such file",
        ]
        .iter()
        .any(|message| lower.contains(message));
        return Err(DiscoveryDiagnostic::new(
            if unavailable {
                TailscaleUnavailable
            } else {
                TailscaleFailed
            },
            &detail,
        ));
    }
    if state != Some("Running") {
        return Err(DiscoveryDiagnostic::new(
            TailscaleMalformed,
            INVALID_INVENTORY,
        ));
    }
    let inventory = parse_peers(
        status.as_ref().expect("Running state requires an object"),
        config,
    )
    .map_err(|error| DiscoveryDiagnostic::new(TailscaleMalformed, &error))?;
    scope.aliases = inventory.aliases;
    scope.node_ids = inventory.node_ids;
    scope.names.extend(inventory.names);
    Ok(inventory.workers)
}

fn migrate_peer_names(
    path: &str,
    config: &Config,
    workers: &[Worker],
    scope: &DiscoveryScope,
) -> Result<(), String> {
    let candidates: Vec<_> = workers
        .iter()
        .filter(|worker| {
            !config.names.contains_key(&worker.key)
                && worker.name != worker.key
                && worker.destination.as_ref() != Some(&worker.name)
                && config.hosts.get(&worker.key) == worker.destination.as_ref()
                && scope.node_ids.contains(&worker.key)
        })
        .collect();
    if candidates.is_empty() || path.is_empty() {
        return Ok(());
    }
    crate::state::locked_update(path, |target| {
        let mut current = load_config(target)?;
        for worker in candidates {
            if current.hosts.get(&worker.key) == worker.destination.as_ref()
                && !current.names.contains_key(&worker.key)
            {
                current
                    .names
                    .insert(worker.key.clone(), worker.name.clone());
            }
        }
        let mut raw = serde_json::to_vec_pretty(&current)
            .map_err(|error| format!("Serialize CLI configuration: {error}"))?;
        raw.push(b'\n');
        Ok(((), raw))
    })
}

fn discover_with(
    cancel: &Cancel,
    config: &Config,
    opts: &Options,
    browse: impl FnOnce(&Cancel) -> Result<Vec<crate::lan::Service>, String>,
) -> Result<DiscoveryReport, String> {
    discover_sources(cancel, config, opts, browse, |scope| {
        let Some(command) = tailscale_command() else {
            return Err(DiscoveryDiagnostic::new(
                DiscoveryCode::TailscaleCliMissing,
                "Tailscale CLI not found",
            ));
        };
        tailscale_result(
            run_command_with_env(
                cancel,
                &[command, "status".into(), "--json".into()],
                Duration::from_secs(5),
                false,
                &[("TAILSCALE_BE_CLI", "1")],
                DISCOVERY_OUTPUT_LIMIT,
            ),
            config,
            scope,
        )
    })
}

fn discover_sources(
    cancel: &Cancel,
    config: &Config,
    opts: &Options,
    browse: impl FnOnce(&Cancel) -> Result<Vec<crate::lan::Service>, String>,
    tailscale: impl FnOnce(&mut DiscoveryScope) -> Result<Vec<Worker>, DiscoveryDiagnostic>,
) -> Result<DiscoveryReport, String> {
    let mut report = DiscoveryReport {
        scope: DiscoveryScope::new(config, opts)?,
        ..DiscoveryReport::default()
    };
    if !opts.no_local {
        report.workers.push(local_worker());
    }
    if !opts.local_only {
        if let Some(selected) = &report.scope.selected {
            report.workers.extend(selected.iter().cloned());
            report.workers.retain(|worker| report.scope.allows(worker));
            crate::lan::merge(&mut report.workers, config, Vec::new());
        } else {
            match tailscale(&mut report.scope) {
                Ok(found) => {
                    if let Err(error) =
                        migrate_peer_names(&opts.config_path, config, &found, &report.scope)
                    {
                        report.diagnostics.push(DiscoveryDiagnostic::new(
                            DiscoveryCode::ConfigNameMigrationFailed,
                            &error,
                        ));
                    }
                    report.workers.extend(found);
                }
                Err(error) => {
                    report.diagnostics.push(error);
                    report
                        .workers
                        .extend(configured_workers(config, &HashSet::new()));
                }
            }
            report.workers.retain(|worker| report.scope.allows(worker));
            match browse(cancel) {
                Ok(services) => {
                    let start = report.workers.len();
                    crate::lan::merge(&mut report.workers, config, services);
                    for worker in &report.workers[start..] {
                        if let Some(destination) = &worker.destination {
                            report
                                .scope
                                .aliases
                                .entry(worker.key.clone())
                                .or_default()
                                .insert(
                                    destination.clone(),
                                    vec![worker.key.clone(), worker.name.clone()],
                                );
                        }
                    }
                }
                Err(error) => {
                    report
                        .diagnostics
                        .push(DiscoveryDiagnostic::new(DiscoveryCode::LanFailed, &error));
                    crate::lan::merge(&mut report.workers, config, Vec::new());
                }
            }
        }
    }
    report.workers.retain(|worker| report.scope.allows(worker));
    // Preserve discovery order while retaining the latest metadata per destination.
    let mut positions = HashMap::with_capacity(report.workers.len());
    let mut unique = Vec::with_capacity(report.workers.len());
    for worker in report.workers {
        let target = worker.destination.as_deref().unwrap_or("");
        if let Some(&index) = positions.get(target) {
            unique[index] = worker;
        } else {
            positions.insert(target.to_owned(), unique.len());
            unique.push(worker);
        }
    }
    report.workers = unique;
    Ok(report)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::{EnvVar, TempDir, env_write};

    #[test]
    fn structured_failures_classify_backend_before_exit_status_and_preserve_fallbacks() {
        use DiscoveryCode::*;
        let configured = config(&[("dev", "alice@dev"), ("hidden", "hidden")], &["hidden"]);
        let cases = [
            (
                Ok(CommandResult {
                    code: 1,
                    stdout: r#"{"BackendState":"Stopped"}"#.into(),
                    stderr: "generic process failure".into(),
                }),
                TailscaleStopped,
            ),
            (
                Ok(CommandResult {
                    code: 1,
                    stdout: r#"{"BackendState":"NeedsLogin"}"#.into(),
                    stderr: "generic process failure".into(),
                }),
                TailscaleNeedsLogin,
            ),
            (
                Ok(CommandResult {
                    code: 1,
                    stderr:
                        "failed to connect to local tailscaled; it doesn't appear to be running"
                            .into(),
                    ..CommandResult::default()
                }),
                TailscaleUnavailable,
            ),
            (
                Ok(CommandResult {
                    stdout: r#"{"BackendState":"Starting"}"#.into(),
                    ..CommandResult::default()
                }),
                TailscaleUnavailable,
            ),
            (
                Ok(CommandResult {
                    stdout: "{broken".into(),
                    ..CommandResult::default()
                }),
                TailscaleMalformed,
            ),
            (
                Ok(CommandResult {
                    stdout: r#"{"BackendState":"Running","Peer":[]}"#.into(),
                    ..CommandResult::default()
                }),
                TailscaleMalformed,
            ),
            (
                Err(CommandError::Timeout(Duration::from_secs(5))),
                TailscaleTimeout,
            ),
            (Err(CommandError::InvalidUtf8), TailscaleMalformed),
            (
                Ok(CommandResult {
                    code: 2,
                    stderr: "permission denied".into(),
                    ..CommandResult::default()
                }),
                TailscaleFailed,
            ),
        ];
        for (result, expected) in cases {
            let report = discover_sources(
                &Cancel::new(),
                &configured,
                &Options::default(),
                |_| Err("mDNS socket unavailable".into()),
                |scope| tailscale_result(result, &configured, scope),
            )
            .unwrap();
            assert_eq!(
                report.workers,
                [local_worker(), explicit_worker("dev", &configured).unwrap()]
            );
            assert_eq!(
                report
                    .diagnostics
                    .iter()
                    .map(|diagnostic| diagnostic.code)
                    .collect::<Vec<_>>(),
                [expected, LanFailed]
            );
            assert!(report.diagnostics[0].action.contains("refresh"));
            assert!(report.warning().contains("mDNS socket unavailable"));
        }
        let report = discover_sources(
            &Cancel::new(),
            &configured,
            &Options::default(),
            |_| Ok(Vec::new()),
            |_| {
                Err(DiscoveryDiagnostic::new(
                    TailscaleCliMissing,
                    "Tailscale CLI not found",
                ))
            },
        )
        .unwrap();
        assert_eq!(report.diagnostics[0].code, TailscaleCliMissing);
        assert_eq!(
            report.workers,
            [local_worker(), explicit_worker("dev", &configured).unwrap()]
        );
    }

    #[test]
    fn diagnostic_details_are_bounded_sanitized_and_serializable() {
        let result = Ok(CommandResult {
            code: 1,
            stderr: format!("\x1b[2J\u{202e}{}", "x".repeat(5000)),
            ..CommandResult::default()
        });
        let diagnostic =
            tailscale_result(result, &Config::default(), &mut DiscoveryScope::default())
                .unwrap_err();
        assert!(!diagnostic.detail.contains('\x1b'));
        assert!(!diagnostic.detail.contains('\u{202e}'));
        assert!(diagnostic.detail.len() < 500);
        let json = serde_json::to_value(&diagnostic).unwrap();
        assert_eq!(json["code"], "tailscale-failed");
        assert_eq!(json["action"], diagnostic.action);
    }

    #[test]
    fn cached_scope_requires_exact_selected_identity_and_current_route() {
        let mut configured = config(&[("node", "new@dev"), ("alias", "same@dev")], &["hidden"]);
        configured
            .names
            .insert("node".into(), "Explicit label".into());
        let current = explicit_worker("node", &configured).unwrap();
        let old = Worker {
            destination: Some("old@dev".into()),
            ..current.clone()
        };
        let hidden = explicit_worker("hidden", &configured).unwrap();
        let unrelated = Worker {
            key: "other".into(),
            ..current.clone()
        };
        let scope = DiscoveryScope::new(&configured, &Options::default()).unwrap();
        assert!(scope.allows(&current));
        assert!(!scope.allows(&old));
        assert!(!scope.allows(&hidden));
        assert_eq!(scope.names["node"], "Explicit label");
        let scoped = DiscoveryScope::new(
            &configured,
            &Options {
                hosts: vec!["node".into()],
                no_local: true,
                ..Options::default()
            },
        )
        .unwrap();
        assert!(scoped.allows(&current));
        assert!(!scoped.allows(&old));
        assert!(!scoped.allows(&unrelated));
        assert!(!scoped.allows(&local_worker()));
        let local = DiscoveryScope::new(
            &configured,
            &Options {
                local_only: true,
                ..Options::default()
            },
        )
        .unwrap();
        assert!(local.allows(&local_worker()));
        assert!(!local.allows(&current));
        let aliases = vec!["alias".into()];
        let aliased = Worker {
            key: "stable-id".into(),
            destination: Some("same@dev".into()),
            ..current
        };
        assert!(scope.allows_with_aliases(&aliased, &aliases));
        configured
            .hosts
            .insert("alias".into(), "changed@dev".into());
        let changed = DiscoveryScope::new(&configured, &Options::default()).unwrap();
        assert!(!changed.allows_with_aliases(&aliased, &aliases));
        configured.ignore.push("alias".into());
        let ignored = DiscoveryScope::new(&configured, &Options::default()).unwrap();
        assert!(!ignored.allows_with_aliases(&aliased, &aliases));
    }

    #[test]
    fn accepted_alias_scope_preserves_restricted_peer_ignore_rules() {
        for restricted in [false, true] {
            let configured = config(&[("node", "alice@dev")], &["dev", "hostname"]);
            let raw = format!(
                r#"{{"BackendState":"Running","Self":{{"UserID":1}},
                "Peer":{{"p":{{"ID":"node","DNSName":"dev.tail.test.","HostName":"hostname",
                "OS":"linux","UserID":1,"ShareeNode":{restricted}}}}}}}"#
            );
            let report = discover_sources(
                &Cancel::new(),
                &configured,
                &Options {
                    no_local: true,
                    ..Options::default()
                },
                |_| Ok(Vec::new()),
                |scope| {
                    tailscale_result(
                        Ok(CommandResult {
                            stdout: raw,
                            ..CommandResult::default()
                        }),
                        &configured,
                        scope,
                    )
                },
            )
            .unwrap();
            if restricted {
                let worker = &report.workers[0];
                assert_eq!(worker.name, "dev");
                assert_eq!(report.scope.aliases_for(worker), ["node", "dev.tail.test"]);
                assert!(report.scope.allows(worker));
                let outage_scope = DiscoveryScope::new(&configured, &Options::default()).unwrap();
                assert!(outage_scope.allows_with_aliases(worker, report.scope.aliases_for(worker)));
                let changed_route = Worker {
                    destination: Some("elsewhere".into()),
                    ..worker.clone()
                };
                assert!(report.scope.aliases_for(&changed_route).is_empty());
            } else {
                assert!(report.workers.is_empty());
            }
        }
    }

    #[test]
    fn fresh_exact_node_names_migrate_without_rewriting_routes_or_explicit_names() {
        let dir = TempDir::new();
        let path = dir.path().join("cli.json");
        let path = path.to_str().unwrap();
        let raw = r#"{"BackendState":"Running","Self":{"UserID":1},"Peer":{
            "a":{"ID":"node","DNSName":"friendly.tail.test.","OS":"linux","UserID":1},
            "b":{"DNSName":"dns.tail.test.","OS":"linux","UserID":1},
            "c":{"ID":"unknown","OS":"linux","UserID":1,"TailscaleIPs":["100.64.0.8"]},
            "d":{"ID":"foreign","DNSName":"trusted.foreign.","HostName":"trusted",
                "OS":"linux","UserID":1,"ShareeNode":true}}}"#;
        std::fs::write(path, r#"{"hosts":{"node":"alice@dev","dns.tail.test":"bob@dns","unknown":"carol@unknown","trusted":"safe@trusted"}}"#).unwrap();
        let configured = load_config(path).unwrap();
        let report = discover_sources(
            &Cancel::new(),
            &configured,
            &Options {
                config_path: path.into(),
                ..Options::default()
            },
            |_| Ok(Vec::new()),
            |scope| {
                tailscale_result(
                    Ok(CommandResult {
                        stdout: raw.into(),
                        ..CommandResult::default()
                    }),
                    &configured,
                    scope,
                )
            },
        )
        .unwrap();
        assert!(report.diagnostics.is_empty());
        let saved = load_config(path).unwrap();
        assert_eq!(saved.hosts, configured.hosts);
        assert_eq!(
            saved.names,
            BTreeMap::from([("node".into(), "friendly".into())])
        );
        std::fs::write(
            path,
            r#"{"hosts":{"node":"changed@dev","other":"other"},"names":{"node":"User label"}}"#,
        )
        .unwrap();
        migrate_peer_names(path, &configured, &report.workers, &report.scope).unwrap();
        let saved = load_config(path).unwrap();
        assert_eq!(saved.hosts["node"], "changed@dev");
        assert_eq!(saved.hosts["other"], "other");
        assert_eq!(saved.names["node"], "User label");
        std::fs::write(path, r#"{"hosts":{"node":"changed@dev"}}"#).unwrap();
        migrate_peer_names(path, &configured, &report.workers, &report.scope).unwrap();
        let saved = load_config(path).unwrap();
        assert!(saved.names.is_empty());
        assert_eq!(saved.hosts["node"], "changed@dev");
    }

    #[test]
    fn name_migration_merges_concurrent_explicit_name_under_configuration_lock() {
        use std::os::fd::AsRawFd;
        let dir = TempDir::new();
        let path = dir.path().join("cli.json");
        std::fs::write(&path, r#"{"hosts":{"node":"alice@dev"}}"#).unwrap();
        let configured = load_config(path.to_str().unwrap()).unwrap();
        let mut scope = DiscoveryScope::new(&configured, &Options::default()).unwrap();
        let workers = tailscale_result(
            Ok(CommandResult {
                stdout: r#"{"BackendState":"Running","Self":{"UserID":1},"Peer":{
                "a":{"ID":"node","DNSName":"friendly.tail.test.","OS":"linux","UserID":1}}}"#
                    .into(),
                ..CommandResult::default()
            }),
            &configured,
            &mut scope,
        )
        .unwrap();
        let lock = std::fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(false)
            .open(dir.path().join("cli.json.lock"))
            .unwrap();
        assert_eq!(unsafe { libc::flock(lock.as_raw_fd(), libc::LOCK_EX) }, 0);
        let target = path.clone();
        let saver = std::thread::spawn(move || {
            migrate_peer_names(target.to_str().unwrap(), &configured, &workers, &scope)
        });
        std::fs::write(
            &path,
            r#"{"hosts":{"node":"alice@dev"},"names":{"node":"Chosen by user"}}"#,
        )
        .unwrap();
        drop(lock);
        saver.join().unwrap().unwrap();
        let saved = load_config(path.to_str().unwrap()).unwrap();
        assert_eq!(saved.hosts["node"], "alice@dev");
        assert_eq!(saved.names["node"], "Chosen by user");
    }

    #[test]
    fn scoped_requests_never_browse_and_explicit_lan_config_survives_saves() {
        let dir = TempDir::new();
        let path = dir.path().join("cli.json");
        let path = path.to_str().unwrap();
        std::fs::write(
            path,
            r#"{"hosts":{"dev":"alice@dev"},"lan":{"alice@dev":{"hostname":"192.0.2.8"}}}"#,
        )
        .unwrap();
        save_host_mapping(path, "other", "other", "bob@other").unwrap();
        let config = load_config(path).unwrap();
        assert_eq!(config.lan["alice@dev"].port, 22);
        for opts in [
            Options {
                local_only: true,
                ..Options::default()
            },
            Options {
                hosts: vec!["dev".into()],
                no_local: true,
                ..Options::default()
            },
        ] {
            let result = super::discover_with(&Cancel::new(), &config, &opts, |_| {
                panic!("scoped request started LAN discovery")
            })
            .unwrap();
            assert_eq!(result.workers.len(), 1);
        }
        for value in [
            r#"{"lan":[]}"#,
            r#"{"lan":{"dev":"192.0.2.8"}}"#,
            r#"{"lan":{"dev":{"hostname":"alice@host"}}}"#,
            r#"{"lan":{"dev":{"hostname":"host","port":0}}}"#,
            r#"{"lan":{"dev":{"hostname":"host","port":65536}}}"#,
            r#"{"lan":{"dev":{"hostname":"host","extra":true}}}"#,
        ] {
            std::fs::write(path, value).unwrap();
            assert!(load_config(path).is_err(), "accepted {value}");
        }
    }

    // Existing Tailscale fixtures must not browse the developer's actual LAN.
    fn discover(
        cancel: &Cancel,
        config: &Config,
        opts: &Options,
    ) -> Result<DiscoveryReport, String> {
        super::discover_with(cancel, config, opts, |_| Ok(Vec::new()))
    }

    fn config(hosts: &[(&str, &str)], ignore: &[&str]) -> Config {
        Config {
            hosts: hosts
                .iter()
                .map(|(name, target)| ((*name).into(), (*target).into()))
                .collect(),
            names: BTreeMap::new(),
            ignore: ignore.iter().map(|name| (*name).into()).collect(),
            lan: BTreeMap::new(),
        }
    }

    #[test]
    fn destinations_reject_commands_and_accept_ssh_addresses() {
        for value in [
            "-oProxyCommand=id",
            "host\nname",
            "user@host;id",
            "$(id)",
            "host name",
            "",
            "é",
            &"a".repeat(1025),
        ] {
            assert!(
                validate_destination(value).is_err(),
                "accepted invalid SSH destination: {value:?}"
            );
        }
        for value in [
            "my-alias",
            "alice@host",
            "100.64.0.1",
            "user@fd7a:115c:a1e0::1",
            "user@[fe80::1%en0]",
            "name+suffix",
            &"a".repeat(1024),
        ] {
            assert!(validate_destination(value).is_ok());
        }
    }

    #[test]
    fn with_user_adds_replaces_and_preserves_ipv6() {
        for (target, user, expected) in [
            ("host", "alice", "alice@host"),
            ("bob@host", "alice", "alice@host"),
            ("[fe80::1%en0]", "alice", "alice@[fe80::1%en0]"),
            ("bob@[fe80::1%en0]", "alice", "alice@[fe80::1%en0]"),
            ("bob@fd7a:115c:a1e0::1", "alice", "alice@fd7a:115c:a1e0::1"),
            ("my-alias", "A.z_0-9", "A.z_0-9@my-alias"),
        ] {
            let result = with_user(target, user).unwrap();
            assert_eq!(result, expected);
            assert!(validate_destination(&result).is_ok());
        }
        assert!(with_user("host", &"a".repeat(64)).is_ok());
        for user in [
            "", "-alice", "a b", "a@b", "a:b", "a+b", "a/b", "é", "a\n", "a\0",
        ] {
            assert!(with_user("host", user).is_err(), "accepted user {user:?}");
        }
        assert!(with_user("host", &"a".repeat(65)).is_err());
        for target in ["", "-host", "host;id", "host name"] {
            assert!(with_user(target, "alice").is_err());
        }
        assert!(with_user(&"a".repeat(1024), "alice").is_err());
    }

    #[test]
    fn host_mapping_creates_private_config_and_preserves_existing_values() {
        use std::os::unix::fs::PermissionsExt;

        let dir = TempDir::new();
        let parent = dir.path().join("nested/delux");
        let path = parent.join("cli.json");
        let path = path.to_str().unwrap();
        save_host_mapping(path, "dev", "dev", "alice@[fe80::1%en0]").unwrap();
        assert_eq!(
            load_config(path).unwrap(),
            config(&[("dev", "alice@[fe80::1%en0]")], &[])
        );
        assert_eq!(
            std::fs::metadata(path).unwrap().permissions().mode() & 0o777,
            0o600
        );
        assert_eq!(
            std::fs::metadata(&parent).unwrap().permissions().mode() & 0o777,
            0o700
        );
        assert!(std::fs::read(path).unwrap().ends_with(b"\n"));
        std::fs::write(
            path,
            r#"{"hosts":{"dev":"old@dev","other":"bob@other"},"ignore":["phone","tablet"]}"#,
        )
        .unwrap();
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o644)).unwrap();
        save_host_mapping(path, "dev", "dev", "new@dev").unwrap();
        save_host_mapping(path, "third", "third", "third-alias").unwrap();
        assert_eq!(
            load_config(path).unwrap(),
            config(
                &[
                    ("dev", "new@dev"),
                    ("other", "bob@other"),
                    ("third", "third-alias")
                ],
                &["phone", "tablet"]
            )
        );
        assert_eq!(
            std::fs::metadata(path).unwrap().permissions().mode() & 0o777,
            0o600
        );
    }

    #[test]
    fn route_only_saves_preserve_the_legacy_configuration_format() {
        let dir = TempDir::new();
        let path = dir.path().join("cli.json");
        let path = path.to_str().unwrap();
        add_host_mapping(path, "dev", "alice@dev").unwrap();
        for (name, destination) in [
            ("dev", "alice@dev"),
            ("Development", "bob@dev"),
            ("dev", "carol@dev"),
        ] {
            save_host_mapping(path, "dev", name, destination).unwrap();
            let saved: serde_json::Value =
                serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap();
            assert_eq!(saved["hosts"]["dev"], destination);
            if name == "dev" {
                // Released CLI readers reject any field outside this wire schema.
                let legacy_fields = saved
                    .as_object()
                    .unwrap()
                    .keys()
                    .all(|key| matches!(key.as_str(), "hosts" | "ignore" | "lan"));
                assert!(
                    legacy_fields,
                    "route-only saves must remain readable by older CLIs"
                );
            } else {
                assert_eq!(saved["names"]["dev"], name);
            }
        }
    }

    #[test]
    fn saved_display_names_survive_offline_explicit_and_rediscovered_workers() {
        let dir = TempDir::new();
        let path = dir.path().join("cli.json");
        let path = path.to_str().unwrap();
        add_host_mapping(path, "alias", "bob@alias").unwrap();
        save_host_mapping(path, "node-123", "Build computer", "alice@build").unwrap();
        save_host_mapping(path, "later", "Later computer", "carol@later").unwrap();
        let config = load_config(path).unwrap();
        assert_eq!(config.hosts["node-123"], "alice@build");
        assert_eq!(config.names["node-123"], "Build computer");
        assert_eq!(config.names["later"], "Later computer");
        assert!(!config.names.contains_key("alias"));

        let expected = Worker {
            key: "node-123".into(),
            name: "Build computer".into(),
            destination: Some("alice@build".into()),
            online: None,
        };
        let fallback = configured_workers(&config, &HashSet::new());
        assert!(fallback.contains(&expected));
        assert_eq!(explicit_worker("node-123", &config).unwrap(), expected);
        let alias = explicit_worker("alias", &config).unwrap();
        assert_eq!(alias.key, "alias");
        assert_eq!(alias.name, "alias");
        assert_eq!(alias.destination.as_deref(), Some("bob@alias"));
        assert!(fallback.contains(&alias));

        let status = r#"{"BackendState":"Running","Self":{"UserID":1},"Peer":{
            "peer":{"ID":"node-123","UserID":1,"DNSName":"renamed.example.",
            "HostName":"new hostname","OS":"linux","Online":true}}}"#;
        let rediscovered = peer_workers(status, &config).unwrap();
        assert!(rediscovered.contains(&Worker {
            online: Some(true),
            ..expected
        }));
        assert!(rediscovered.contains(&alias));

        // A full-DNS mapping can predate the stable node identity.
        let mut dns_config = config.clone();
        dns_config.hosts.remove("node-123");
        let name = dns_config.names.remove("node-123").unwrap();
        dns_config
            .hosts
            .insert("renamed.example".into(), "alice@build".into());
        dns_config.names.insert("renamed.example".into(), name);
        let rediscovered = peer_workers(status, &dns_config).unwrap();
        let named = rediscovered
            .iter()
            .find(|worker| worker.key == "node-123")
            .unwrap();
        assert_eq!(named.name, "Build computer");
        assert_eq!(named.destination.as_deref(), Some("alice@build"));

        save_host_mapping(path, "node-123", "node-123", "alice@build").unwrap();
        let config = load_config(path).unwrap();
        assert!(!config.names.contains_key("node-123"));
        assert_eq!(config.names["later"], "Later computer");
        assert_eq!(
            explicit_worker("node-123", &config).unwrap().name,
            "node-123"
        );
    }

    #[test]
    fn host_mapping_refuses_invalid_existing_config_and_invalid_mapping() {
        let dir = TempDir::new();
        let path = dir.path().join("cli.json");
        let path = path.to_str().unwrap();
        for raw in [
            "{",
            r#"{"unknown":true}"#,
            r#"{"hosts":{"bad":"-invalid"}}"#,
            r#"{"ignore":[""]}"#,
            r#"{"names":[]}"#,
            r#"{"names":{"node":false}}"#,
            r#"{"names":{"":"Computer"}}"#,
            r#"{"names":{"node":""}}"#,
        ] {
            std::fs::write(path, raw).unwrap();
            assert!(save_host_mapping(path, "dev", "dev", "alice@dev").is_err());
            assert_eq!(std::fs::read_to_string(path).unwrap(), raw);
        }
        let raw = r#"{"hosts":{"dev":"alice@dev"},"ignore":[]}"#;
        std::fs::write(path, raw).unwrap();
        for (key, name, target) in [
            ("", "Computer", "host"),
            ("dev", "", "host"),
            ("dev", "Computer", ""),
            ("dev", "Computer", "-host"),
            ("dev", "Computer", "host;id"),
        ] {
            assert!(save_host_mapping(path, key, name, target).is_err());
            assert_eq!(std::fs::read_to_string(path).unwrap(), raw);
        }
    }

    #[test]
    fn adding_computer_preserves_hidden_or_concurrently_saved_mappings() {
        let dir = TempDir::new();
        let path = dir.path().join("cli.json");
        let path = path.to_str().unwrap();
        let raw = r#"{"hosts":{"hidden":"alice@box"},"ignore":["hidden"]}"#;
        std::fs::write(path, raw).unwrap();
        for (name, destination) in [
            ("hidden", "hidden"),
            ("alice@box", "alice@box"),
            ("local", "local"),
        ] {
            assert!(add_host_mapping(path, name, destination).is_err());
            assert_eq!(std::fs::read_to_string(path).unwrap(), raw);
        }
        add_host_mapping(path, "new", "bob@box").unwrap();
        let saved = load_config(path).unwrap();
        assert_eq!(saved.hosts["hidden"], "alice@box");
        assert_eq!(saved.hosts["new"], "bob@box");
        assert_eq!(saved.ignore, ["hidden"]);
    }

    #[test]
    fn concurrent_host_mappings_merge_under_the_configuration_lock() {
        use std::os::fd::AsRawFd;

        let dir = TempDir::new();
        let path = dir.path().join("cli.json");
        let lock = std::fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(false)
            .open(dir.path().join("cli.json.lock"))
            .unwrap();
        // SAFETY: lock owns this descriptor for the duration of the call.
        assert_eq!(unsafe { libc::flock(lock.as_raw_fd(), libc::LOCK_EX) }, 0);
        let savers: Vec<_> = [("a", "alice@a"), ("b", "bob@b")]
            .into_iter()
            .map(|(name, destination)| {
                let path = path.clone();
                std::thread::spawn(move || {
                    save_host_mapping(path.to_str().unwrap(), name, name, destination)
                })
            })
            .collect();
        // Another writer holding the lock: savers must merge with its result, not replace it.
        std::fs::write(&path, r#"{"hosts":{"c":"carol@c"},"ignore":["phone"]}"#).unwrap();
        drop(lock);
        for saver in savers {
            saver.join().unwrap().unwrap();
        }
        assert_eq!(
            load_config(path.to_str().unwrap()).unwrap(),
            config(
                &[("a", "alice@a"), ("b", "bob@b"), ("c", "carol@c")],
                &["phone"]
            )
        );
    }

    #[test]
    fn default_config_path_uses_xdg_on_every_platform() {
        let _env = env_write();
        let home = TempDir::new();
        let xdg = home.path().join("xdg");
        let _home = EnvVar::set("HOME", home.path());
        let _xdg = EnvVar::set("XDG_CONFIG_HOME", &xdg);
        assert_eq!(
            default_config_path().unwrap(),
            xdg.join("delux/cli.json").to_str().unwrap()
        );
        let unnormalized = home.path().join("linked/../xdg");
        let _unnormalized_xdg = EnvVar::set("XDG_CONFIG_HOME", &unnormalized);
        assert_eq!(
            default_config_path().unwrap(),
            unnormalized.join("delux/cli.json").to_str().unwrap()
        );
        let _empty_xdg = EnvVar::set("XDG_CONFIG_HOME", "");
        assert_eq!(
            default_config_path().unwrap(),
            home.path().join(".config/delux/cli.json").to_str().unwrap()
        );
    }

    #[test]
    fn configuration_rejects_invalid_shapes_and_accepts_bounded_utf8() {
        let dir = TempDir::new();
        let path = dir.path().join("cli.json");
        let path = path.to_str().unwrap();
        assert_eq!(load_config(path).unwrap(), Config::default());
        let mut invalid: Vec<Vec<u8>> = [
            "",
            "null",
            "[]",
            "42",
            "{} {}",
            r#"{"host":{"dev":"alice@dev"}}"#,
            r#"{"hosts":[]}"#,
            r#"{"hosts":null}"#,
            r#"{"hosts":{"dev":"-oProxyCommand=id"}}"#,
            r#"{"hosts":{"dev":7}}"#,
            r#"{"hosts":{"dev":null}}"#,
            r#"{"hosts":{"":"valid-host"}}"#,
            r#"{"ignore":"dev"}"#,
            r#"{"ignore":null}"#,
            r#"{"ignore":[42]}"#,
            r#"{"ignore":[null]}"#,
            r#"{"ignore":[""]}"#,
        ]
        .iter()
        .map(|raw| raw.as_bytes().to_vec())
        .collect();
        invalid.push(b"{\"hosts\":{\"\xff\":\"valid-host\"}}".to_vec());
        invalid.push(format!("{}{{}}", " ".repeat(64 * 1024)).into_bytes());
        for (index, raw) in invalid.iter().enumerate() {
            std::fs::write(path, raw).unwrap();
            assert!(
                load_config(path).is_err(),
                "accepted invalid configuration case {index}"
            );
        }
        std::fs::write(path, r#"{"hosts":{"node-1":"alice@dev","Dev Laptop":"my-alias"},"ignore":["phone","old.tail.test"]}"#).unwrap();
        assert_eq!(
            load_config(path).unwrap(),
            config(
                &[("node-1", "alice@dev"), ("Dev Laptop", "my-alias")],
                &["phone", "old.tail.test"]
            )
        );
        std::fs::write(path, format!("{{}}{}", " ".repeat(64 * 1024 - 2))).unwrap();
        assert!(load_config(path).is_ok(), "rejected exactly 64 KiB");
    }

    #[test]
    fn peer_mapping_precedence_and_offline_hint() {
        let status = r#"{"BackendState":"Running","Version":"1.90.0","Self":{"ID":"self","UserID":10},"Peer":{
            "nodekey:a":{"ID":"node-1","DNSName":"dev.tail.test.","HostName":"Dev Laptop","OS":"macOS","UserID":10,"Online":false,"TailscaleIPs":["100.64.0.1","fd7a:115c:a1e0::1"],"LastSeen":"2025-01-01T00:00:00Z"},
            "nodekey:b":{"ID":"node-2","DNSName":"phone.tail.test.","OS":"iOS","UserID":10},
            "nodekey:c":{"ID":"node-3","DNSName":"ignore.tail.test.","OS":"linux","UserID":10}
        }}"#;
        let aliases = ["node-1", "dev.tail.test", "dev", "Dev Laptop"];
        for first in 0..aliases.len() {
            let mut config = config(&[("extra", "bob@extra")], &["ignore"]);
            for alias in &aliases[first..] {
                config
                    .hosts
                    .insert((*alias).into(), "lower-priority".into());
            }
            config
                .hosts
                .insert(aliases[first].into(), "alice@dev-alias".into());
            let workers = peer_workers(status, &config).unwrap();
            assert_eq!(workers.len(), 2);
            assert_eq!(
                workers[0],
                Worker {
                    key: "node-1".into(),
                    name: "dev".into(),
                    destination: Some("alice@dev-alias".into()),
                    online: Some(false)
                }
            );
            assert_eq!(workers[1].key, "extra");
            assert_eq!(workers[1].destination.as_deref(), Some("bob@extra"));
            assert_eq!(workers[1].online, None);
        }
    }

    #[test]
    fn peer_filtering_and_explicit_opt_in() {
        let status = r#"{"BackendState":"Running","Self":{"UserID":10},"Peer":{
            "b":{"ID":"bsd","DNSName":"bsd.tail.test.","OS":"freebsd","UserID":10},
            "a":{"ID":"linux","DNSName":"linux.tail.test.","OS":"linux","UserID":10},
            "c":{"ID":"phone","DNSName":"phone.tail.test.","OS":"iOS","UserID":10},
            "d":{"ID":"mac","DNSName":"mac.tail.test.","OS":"macOS","UserID":10}
        }}"#;
        let workers = peer_workers(status, &Config::default()).unwrap();
        assert_eq!(workers.len(), 2);
        assert_eq!(workers[0].key, "linux");
        assert_eq!(workers[1].key, "mac");
        let config = config(&[("bsd", "dev@bsd")], &[]);
        let workers = peer_workers(status, &config).unwrap();
        assert_eq!(workers.len(), 3);
        assert_eq!(workers[1].key, "bsd");
        assert_eq!(workers[1].destination.as_deref(), Some("dev@bsd"));
        assert_eq!(
            explicit_worker("bsd", &config)
                .unwrap()
                .destination
                .as_deref(),
            Some("dev@bsd")
        );
    }

    #[test]
    fn discovery_requires_same_user_unshared_peers_unless_explicitly_configured() {
        let status = r#"{"BackendState":"Running","Self":{"UserID":10},"Peer":{
            "a":{"ID":"owned","DNSName":"owned.tail.test.","OS":"linux","UserID":10},
            "b":{"ID":"shared","DNSName":"shared.tail.test.","OS":"linux","UserID":10,"ShareeNode":true},
            "c":{"ID":"other","DNSName":"other.tail.test.","OS":"macOS","UserID":20},
            "d":{"ID":"unknown","DNSName":"unknown.tail.test.","OS":"macOS"}
        }}"#;
        let workers = peer_workers(status, &Config::default()).unwrap();
        let keys: Vec<_> = workers.iter().map(|worker| worker.key.as_str()).collect();
        assert_eq!(keys, ["owned"]);

        let configured = config(
            &[
                ("shared", "alice@shared-alias"),
                ("other", "alice@other-alias"),
            ],
            &[],
        );
        let workers = peer_workers(status, &configured).unwrap();
        let destinations: Vec<_> = workers
            .iter()
            .map(|worker| worker.destination.as_deref().unwrap())
            .collect();
        assert_eq!(
            destinations,
            ["owned.tail.test", "alice@shared-alias", "alice@other-alias"]
        );
        let ignored = config(&[("shared", "alice@shared-alias")], &["shared"]);
        assert!(
            peer_workers(status, &ignored)
                .unwrap()
                .iter()
                .all(|worker| worker.key != "shared")
        );

        let hosts = vec!["shared.tail.test".into(), "other.tail.test".into()];
        let DiscoveryReport {
            workers,
            diagnostics,
            ..
        } = discover(
            &Cancel::new(),
            &Config::default(),
            &Options {
                hosts: hosts.clone(),
                no_local: true,
                ..Options::default()
            },
        )
        .unwrap();
        assert!(diagnostics.is_empty());
        assert_eq!(
            workers.iter().map(|worker| &worker.key).collect::<Vec<_>>(),
            hosts.iter().collect::<Vec<_>>()
        );
    }

    #[test]
    fn discovery_requires_known_same_nonzero_user_ids() {
        for own in [
            "",
            r#","Self":{}"#,
            r#","Self":{"UserID":0}"#,
            r#","Self":{"UserID":10}"#,
        ] {
            let status = format!(
                r#"{{"BackendState":"Running"{own},"Peer":{{
                    "a":{{"ID":"unknown","DNSName":"unknown.tail.test.","OS":"linux"}},
                    "b":{{"ID":"owned","DNSName":"owned.tail.test.","OS":"linux","UserID":10}},
                    "c":{{"ID":"zero","DNSName":"zero.tail.test.","OS":"linux","UserID":0}},
                    "d":{{"ID":"shared","DNSName":"shared.tail.test.","OS":"linux","UserID":10,"ShareeNode":true}},
                    "e":{{"ID":"other","DNSName":"other.tail.test.","OS":"macOS","UserID":20}}
                }}}}"#
            );
            let workers = peer_workers(&status, &Config::default()).unwrap();
            let keys: Vec<_> = workers.iter().map(|worker| worker.key.as_str()).collect();
            let expected = if own == r#","Self":{"UserID":10}"# {
                vec!["owned"]
            } else {
                vec![]
            };
            assert_eq!(keys, expected, "local ownership: {own}");
        }
    }

    #[test]
    fn ignored_peer_aliases_do_not_reappear_as_configured_workers() {
        let status = r#"{"BackendState":"Running","Self":{"UserID":10},"Peer":{"key":{"ID":"stable","DNSName":"dev.tail.test.","HostName":"hostname","OS":"linux","UserID":10}}}"#;
        for alias in ["stable", "dev.tail.test", "dev", "hostname"] {
            let config = config(&[("stable", "ssh-alias"), ("dev", "other-alias")], &[alias]);
            assert!(
                peer_workers(status, &config).unwrap().is_empty(),
                "ignored alias {alias}"
            );
        }
    }

    #[test]
    fn peer_address_fallback_and_deterministic_ordering() {
        let status = r#"{"BackendState":"Running","Self":{"UserID":10},"Peer":{
            "z":{"OS":"linux","UserID":10,"TailscaleIPs":["100.64.0.2"]},
            "a":{"HostName":"visible name","OS":"macOS","UserID":10,"TailscaleIPs":["fd7a:115c:a1e0::1"]},
            "m":{"OS":"linux","UserID":10}
        }}"#;
        let config = config(
            &[
                ("z-extra", "z-host"),
                ("a-extra", "a-host"),
                ("local", "unused"),
            ],
            &[],
        );
        let workers = peer_workers(status, &config).unwrap();
        let names: Vec<_> = workers.iter().map(|worker| worker.name.as_str()).collect();
        assert_eq!(names, ["visible name", "100.64.0.2", "a-extra", "z-extra"]);
    }

    #[test]
    fn peer_inventory_rejects_malformed_data() {
        for raw in [
            "null",
            "[]",
            "{}",
            r#"{"BackendState":"Stopped"}"#,
            r#"{"BackendState":null}"#,
            r#"{"BackendState":"Running","Self":null}"#,
            r#"{"BackendState":"Running","Self":[]}"#,
            r#"{"BackendState":"Running","Self":{"UserID":null}}"#,
            r#"{"BackendState":"Running","Self":{"UserID":"10"}}"#,
            r#"{"BackendState":"Running","Peer":null}"#,
            r#"{"BackendState":"Running","Peer":[]}"#,
            r#"{"BackendState":"Running","Peer":{"key":null}}"#,
            r#"{"BackendState":"Running","Peer":{"key":[]}}"#,
            r#"{"BackendState":"Running","Peer":{"key":{"ID":null}}}"#,
            r#"{"BackendState":"Running","Peer":{"key":{"DNSName":null}}}"#,
            r#"{"BackendState":"Running","Peer":{"key":{"HostName":null}}}"#,
            r#"{"BackendState":"Running","Peer":{"key":{"OS":null}}}"#,
            r#"{"BackendState":"Running","Peer":{"key":{"Online":null}}}"#,
            r#"{"BackendState":"Running","Peer":{"key":{"ShareeNode":null}}}"#,
            r#"{"BackendState":"Running","Peer":{"key":{"ShareeNode":"true"}}}"#,
            r#"{"BackendState":"Running","Peer":{"key":{"UserID":null}}}"#,
            r#"{"BackendState":"Running","Peer":{"key":{"UserID":"10"}}}"#,
            r#"{"BackendState":"Running","Peer":{"key":{"TailscaleIPs":null}}}"#,
            r#"{"BackendState":"Running","Peer":{"key":{"TailscaleIPs":[null]}}}"#,
            r#"{"BackendState":"Running","Peer":{"key":{"TailscaleIPs":[42]}}}"#,
            r#"{"BackendState":"Running","Peer":{"key":{"DNSName":42}}}"#,
            r#"{"BackendState":"Running","Peer":{"key":{"Online":"yes"}}}"#,
            r#"{"BackendState":"Running","Self":{"UserID":10},"Peer":{"key":{"OS":"linux","UserID":10,"DNSName":"host;id"}}}"#,
            r#"{"BackendState":"Running"} {}"#,
        ] {
            assert!(
                peer_workers(raw, &Config::default()).is_err(),
                "accepted malformed inventory: {raw}"
            );
        }
        assert!(
            peer_workers(r#"{"BackendState":"Running"}"#, &Config::default())
                .unwrap()
                .is_empty()
        );
    }

    #[test]
    fn explicit_hosts_bypass_discovery_but_respect_ignore() {
        let config = config(
            &[("alias", "user@host"), ("unused", "unused-host")],
            &["alias", "user@host"],
        );
        let cancel = Cancel::new();
        let DiscoveryReport {
            workers,
            diagnostics,
            ..
        } = discover(
            &cancel,
            &config,
            &Options {
                hosts: vec!["alias".into(), "user@host".into(), "local".into()],
                ..Options::default()
            },
        )
        .unwrap();
        assert!(diagnostics.is_empty());
        assert_eq!(workers, [local_worker()]);
        let DiscoveryReport { workers, .. } = discover(
            &cancel,
            &config,
            &Options {
                hosts: vec!["alias".into()],
                no_local: true,
                ..Options::default()
            },
        )
        .unwrap();
        assert!(workers.is_empty());
        let DiscoveryReport { workers, .. } = discover(
            &cancel,
            &config,
            &Options {
                hosts: vec!["-invalid".into()],
                local_only: true,
                ..Options::default()
            },
        )
        .unwrap();
        assert_eq!(workers, [local_worker()]);
        let DiscoveryReport { workers, .. } = discover(
            &cancel,
            &config,
            &Options {
                local_only: true,
                no_local: true,
                ..Options::default()
            },
        )
        .unwrap();
        assert!(workers.is_empty());
        assert!(
            discover(
                &cancel,
                &config,
                &Options {
                    hosts: vec!["-invalid".into()],
                    ..Options::default()
                }
            )
            .is_err(),
            "invalid explicit computer silently fell back"
        );
    }

    #[test]
    fn discovery_failure_retains_configured_workers() {
        let _env = env_write();
        let dir = TempDir::new();
        let _path = EnvVar::set("PATH", dir.path());
        if tailscale_command().is_some() {
            eprintln!("skipped: macOS application fallback is installed");
            return;
        }
        let config = config(
            &[
                ("z", "same-host"),
                ("a", "same-host"),
                ("ignore", "ignored-host"),
                ("local", "unused"),
            ],
            &["ignore"],
        );
        let DiscoveryReport {
            workers,
            diagnostics,
            ..
        } = discover(&Cancel::new(), &config, &Options::default()).unwrap();
        assert_eq!(diagnostics[0].code, DiscoveryCode::TailscaleCliMissing);
        assert_eq!(workers.len(), 2);
        assert_eq!(workers[0].key, "local");
        assert_eq!(workers[1].key, "z");
        assert_eq!(workers[1].destination.as_deref(), Some("same-host"));
    }

    #[test]
    fn discovery_accepts_sixteen_mib_and_rejects_larger_output() {
        use std::os::unix::fs::PermissionsExt;

        let _env = env_write();
        let dir = TempDir::new();
        let command = dir.path().join("tailscale");
        let inventory = dir.path().join("tailscale.json");
        std::fs::write(&command, "#!/bin/sh\nexec /bin/cat \"$0.json\"\n").unwrap();
        std::fs::set_permissions(&command, std::fs::Permissions::from_mode(0o700)).unwrap();
        let _path = EnvVar::set("PATH", dir.path());
        let raw = r#"{"BackendState":"Running","Peer":{}}"#;
        let mut output = raw.to_owned();
        output.extend(std::iter::repeat_n(' ', DISCOVERY_OUTPUT_LIMIT - raw.len()));
        std::fs::write(&inventory, &output).unwrap();
        let DiscoveryReport {
            workers,
            diagnostics,
            ..
        } = discover(&Cancel::new(), &Config::default(), &Options::default()).unwrap();
        assert!(diagnostics.is_empty(), "{diagnostics:?}");
        assert_eq!(workers, [local_worker()]);

        output.push(' ');
        std::fs::write(&inventory, &output).unwrap();
        let DiscoveryReport { diagnostics, .. } =
            discover(&Cancel::new(), &Config::default(), &Options::default()).unwrap();
        assert_eq!(diagnostics[0].code, DiscoveryCode::TailscaleMalformed);
    }

    #[test]
    fn discover_preserves_safe_defaults_and_explicit_config_with_restricted_inventory() {
        use std::os::unix::fs::PermissionsExt;

        let _env = env_write();
        let dir = TempDir::new();
        let command = dir.path().join("tailscale");
        let inventory = dir.path().join("tailscale.json");
        std::fs::write(&command, "#!/bin/sh\nexec /bin/cat \"$0.json\"\n").unwrap();
        std::fs::set_permissions(&command, std::fs::Permissions::from_mode(0o700)).unwrap();
        let _path = EnvVar::set("PATH", dir.path());
        for (own, eligible) in [
            (r#","Self":{"UserID":10}"#, true),
            ("", false),
            (r#","Self":{}"#, false),
            (r#","Self":{"UserID":0}"#, false),
            (r#","Self":{"UserID":10,"Tags":["tag:client"]}"#, false),
        ] {
            let raw = format!(
                r#"{{"BackendState":"Running"{own},"Peer":{{
                    "a":{{"ID":"owned","DNSName":"owned.tail.test.","OS":"macOS","UserID":10,"Online":false}},
                    "b":{{"ID":"unknown-id","DNSName":"dev.foreign.test.","HostName":"dev","OS":"linux","Online":true}},
                    "c":{{"ID":"tagged-id","DNSName":"tagged.tail.test.","OS":"linux","UserID":10,"Tags":["tag:server"]}},
                    "d":{{"ID":"shared","DNSName":"shared.tail.test.","OS":"linux","UserID":10,"ShareeNode":true}},
                    "e":{{"ID":"other","DNSName":"other.tail.test.","OS":"linux","UserID":20}},
                    "f":{{"ID":"zero","DNSName":"zero.tail.test.","OS":"linux","UserID":0}},
                    "g":{{"ID":"ignored-id","DNSName":"ignored.tail.test.","OS":"linux"}}
                }}}}"#
            );
            std::fs::write(&inventory, raw).unwrap();
            let DiscoveryReport {
                workers,
                diagnostics,
                ..
            } = discover(&Cancel::new(), &Config::default(), &Options::default()).unwrap();
            assert!(diagnostics.is_empty(), "{diagnostics:?}");
            assert_eq!(workers.len(), 1 + usize::from(eligible), "{own}");
            assert_eq!(workers[0], local_worker());
            if eligible {
                assert_eq!(workers[1].key, "owned");
                assert_eq!(workers[1].destination.as_deref(), Some("owned.tail.test"));
                assert_eq!(workers[1].online, Some(false));
            }

            let configured = config(
                &[
                    ("unknown-id", "alice@unknown"),
                    ("tagged.tail.test", "alice@tagged"),
                    ("dev", "safe-alias"),
                    ("absent", "absent-alias"),
                    ("ignored-id", "ignored-alias"),
                ],
                &["ignored.tail.test"],
            );
            let DiscoveryReport {
                workers,
                diagnostics,
                ..
            } = discover(&Cancel::new(), &configured, &Options::default()).unwrap();
            assert!(diagnostics.is_empty(), "{diagnostics:?}");
            let mut expected = vec![local_worker()];
            if eligible {
                expected.push(Worker {
                    key: "owned".into(),
                    name: "owned".into(),
                    destination: Some("owned.tail.test".into()),
                    online: Some(false),
                });
            }
            expected.extend([
                Worker {
                    key: "unknown-id".into(),
                    name: "dev".into(),
                    destination: Some("alice@unknown".into()),
                    online: Some(true),
                },
                Worker {
                    key: "tagged-id".into(),
                    name: "tagged".into(),
                    destination: Some("alice@tagged".into()),
                    online: None,
                },
                explicit_worker("absent", &configured).unwrap(),
                explicit_worker("dev", &configured).unwrap(),
            ]);
            assert_eq!(workers, expected, "{own}");
        }
    }

    #[test]
    fn discovery_requires_untagged_local_and_peer_even_with_matching_owners() {
        for (own_tags, peer_tags, untagged) in [
            ("[]", "[]", true),
            ("null", "null", true),
            ("[]", r#"["tag:server"]"#, false),
            (r#"["tag:client"]"#, "[]", false),
            (r#"["tag:client"]"#, r#"["tag:server"]"#, false),
        ] {
            for user in [0, 10, 20] {
                for shared in [false, true] {
                    let status = format!(
                        r#"{{"BackendState":"Running","Self":{{"UserID":10,"Tags":{own_tags}}},
                        "Peer":{{"a":{{"ID":"node-id","DNSName":"dev.tail.test.","OS":"linux",
                        "UserID":{user},"Tags":{peer_tags},"ShareeNode":{shared}}}}}}}"#
                    );
                    let workers = peer_workers(&status, &Config::default()).unwrap();
                    assert_eq!(
                        workers.len(),
                        usize::from(untagged && user == 10 && !shared),
                        "{status}"
                    );
                    if let Some(worker) = workers.first() {
                        assert_eq!(worker.key, "node-id");
                        assert_eq!(worker.destination.as_deref(), Some("dev.tail.test"));
                    }
                }
            }
        }
    }

    #[test]
    fn restricted_peers_cannot_claim_hostname_or_short_dns_mapping_or_ignore() {
        for (own, restriction) in [
            (r#"{"UserID":10}"#, r#""UserID":20"#),
            (r#"{"UserID":10}"#, r#""UserID":10,"ShareeNode":true"#),
            (r#"{"UserID":10}"#, r#""UserID":10,"Tags":["tag:server"]"#),
            (r#"{"UserID":10}"#, r#""UserID":0"#),
            (r#"{"UserID":10}"#, r#""Tags":[]"#),
            (r#"{}"#, r#""UserID":10"#),
            (r#"{"UserID":0}"#, r#""UserID":0"#),
            (r#"{"UserID":10,"Tags":["tag:client"]}"#, r#""UserID":10"#),
        ] {
            let status = format!(
                r#"{{"BackendState":"Running","Self":{own},"Peer":{{
                "a":{{"ID":"node-id","DNSName":"dev.foreign.test.","HostName":"trusted",
                "OS":"linux",{restriction}}}}}}}"#
            );
            for alias in ["trusted", "dev"] {
                // An untrusted alias must not consume a separately configured host.
                let workers =
                    peer_workers(&status, &config(&[(alias, "safe-destination")], &[])).unwrap();
                assert_eq!(workers.len(), 1);
                assert_eq!(workers[0].key, alias);
                assert_eq!(workers[0].online, None);

                // Nor may that alias ignore an explicitly opted-in peer.
                let workers = peer_workers(
                    &status,
                    &config(&[("node-id", "explicit-destination")], &[alias]),
                )
                .unwrap();
                assert_eq!(workers.len(), 1);
                assert_eq!(workers[0].key, "node-id");
                assert_eq!(
                    workers[0].destination.as_deref(),
                    Some("explicit-destination")
                );
            }
            for alias in ["node-id", "dev.foreign.test"] {
                let workers =
                    peer_workers(&status, &config(&[(alias, "explicit-destination")], &[]))
                        .unwrap();
                assert_eq!(workers.len(), 1);
                assert_eq!(workers[0].key, "node-id");
                assert_eq!(
                    workers[0].destination.as_deref(),
                    Some("explicit-destination")
                );
                assert!(
                    peer_workers(
                        &status,
                        &config(&[("node-id", "explicit-destination")], &[alias]),
                    )
                    .unwrap()
                    .is_empty()
                );
            }
        }
    }

    #[test]
    fn malformed_tags_reject_inventory() {
        for tags in [r#""tag:server""#, "[1]", "{}"] {
            for location in ["Self", "Peer"] {
                let status = if location == "Self" {
                    format!(r#"{{"BackendState":"Running","Self":{{"Tags":{tags}}}}}"#)
                } else {
                    format!(r#"{{"BackendState":"Running","Peer":{{"a":{{"Tags":{tags}}}}}}}"#)
                };
                assert!(peer_workers(&status, &Config::default()).is_err());
            }
        }
    }
}
