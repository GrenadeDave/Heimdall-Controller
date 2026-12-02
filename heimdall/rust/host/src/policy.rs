//! Supervisor configuration and the pure restart, watchdog and schedule
//! policies. Nothing here touches a process; the supervisor drives it.

use crate::resolve;
use serde::Deserialize;
use std::collections::VecDeque;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

const MAX_CONFIG_BYTES: u64 = 64 * 1024;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SupervisorFile {
    schema: u32,
    state_dir: PathBuf,
    control_port: u16,
    #[serde(default = "default_retention")]
    run_retention: usize,
    #[serde(default)]
    timeouts: Timeouts,
    #[serde(default)]
    restart: RestartPolicy,
    #[serde(default)]
    watchdog: WatchdogPolicy,
    bridge: Option<BridgeFileSettings>,
    /// Folder holding the built Heimdall plugin DLLs (the bundle's `plugins\`).
    plugin_dir: Option<PathBuf>,
    /// The release `manifest.json`: Heimdall DLLs must match its SHA-256s.
    plugin_manifest: Option<PathBuf>,
    /// Player transfer for the whole cluster (L1-15), off by default. Needs
    /// `client_mod`; Start-Heimdall gives the Controller `--player-transfer`.
    #[serde(default)]
    player_transfer: bool,
    /// The owner's published Heimdall client mod (Steam Workshop ID). When set,
    /// every server serves it with the world, so every player downloads it
    /// (L4-23); player transfer additionally needs it.
    client_mod: Option<u64>,
    /// L1-17: the host name or IP address players type to join, shared by
    /// every server. Each server's join address is `public_host:<its game
    /// port>`, sent to the Controller at enrollment. Unset: the PC's primary
    /// LAN IPv4, with a warning (remote players need it set).
    public_host: Option<String>,
    /// The world ID of the Controller's sector plan: each server's Backup
    /// plugin reports its sun direction under it (`--atlas-sun`).
    sun_world: Option<String>,
    /// The operator HTTP API (loopback only).
    api: Option<ApiFileSettings>,
    /// `update.toml` for the update endpoints and `roll`.
    update_config: Option<PathBuf>,
    #[serde(default)]
    logs: LogsFileSettings,
    /// `[cpu]`: the core and priority planner (off by default).
    #[serde(default)]
    cpu: CpuSettings,
    #[serde(rename = "instance")]
    instances: Vec<InstanceEntry>,
}

/// `[cpu]`: where servers run and at what priority (`crate::cpu`).
#[derive(Deserialize, Clone, Debug)]
#[serde(deny_unknown_fields, default)]
pub struct CpuSettings {
    /// "off" (Windows schedules everything), "cpu-sets" (preferred cores,
    /// Windows can still borrow) or "affinity" (hard mask, opt-in fallback).
    pub planner: crate::cpu::Mode,
    /// Physical cores (both SMT siblings) left to Windows, the Controller and
    /// the supervisor.
    pub reserve_cores: usize,
}

impl Default for CpuSettings {
    fn default() -> Self {
        Self {
            planner: crate::cpu::Mode::Off,
            reserve_cores: 1,
        }
    }
}

/// `[logs]`: size-capped rotation and crash incident reports.
#[derive(Deserialize)]
#[serde(deny_unknown_fields, default)]
struct LogsFileSettings {
    /// Folder of Heimdall's own logs (`heimdall-host launch` output). The
    /// supervisor rotates each live `*.log` in it; incident reports go to
    /// `<dir>/incidents`. Without it, incidents go to `<state_dir>/incidents`.
    dir: Option<PathBuf>,
    /// Rotate a log once it is larger than this (KiB). Also caps each
    /// server's stdout and stderr.
    max_kb: u64,
    /// Rotated copies kept per log.
    keep: usize,
}

impl Default for LogsFileSettings {
    fn default() -> Self {
        Self {
            dir: None,
            max_kb: 10 * 1024,
            keep: 3,
        }
    }
}

#[derive(Debug, Clone)]
pub struct LogPolicy {
    pub dir: Option<PathBuf>,
    pub incidents: PathBuf,
    pub max_bytes: u64,
    pub keep: usize,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ApiFileSettings {
    /// Loopback `address:port`.
    listen: String,
    /// Operator credential; defaults to `[bridge] operator_token_file`.
    operator_token_file: Option<PathBuf>,
}

#[derive(Clone, Debug)]
pub struct ApiSettings {
    pub listen: std::net::SocketAddr,
    pub operator_token_file: PathBuf,
}

/// `[bridge]`: enroll every Keen boot with L1's Controller.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct BridgeFileSettings {
    /// Loopback `address:port` of the Controller.
    controller: String,
    /// File holding the operator credential, relative to this config.
    operator_token_file: PathBuf,
}

#[derive(Clone, Debug)]
pub struct BridgeSettings {
    pub controller: String,
    pub operator_token_file: PathBuf,
    /// L1-17: the host part of every server's join address.
    pub public_host: String,
    /// True when `public_host` was not set and the LAN address was used.
    pub public_host_guessed: bool,
}

impl BridgeSettings {
    /// `public_host:port`, as the client mod's move message accepts it.
    pub fn join_address(&self, port: u16) -> String {
        if self.public_host.contains(':') {
            format!("[{}]:{port}", self.public_host)
        } else {
            format!("{}:{port}", self.public_host)
        }
    }
}

/// `public_host`: a DNS name or an IPv4/IPv6 address, nothing else.
fn check_public_host(host: &str) -> Result<(), String> {
    let name = !host.is_empty()
        && host.len() <= 253
        && host
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'-'))
        && !host.starts_with(['.', '-'])
        && !host.ends_with(['.', '-']);
    if name || host.parse::<std::net::IpAddr>().is_ok() {
        Ok(())
    } else {
        Err(format!(
            "public_host {host:?} must be a host name or an IP address (no port; each server's game port is added)"
        ))
    }
}

/// The PC's primary LAN IPv4: the source address the OS picks for an
/// outside route. A UDP `connect` only selects the route; nothing is sent,
/// and no outside service is asked. 192.0.2.1 is TEST-NET-1 (never routed).
///
/// The socket is never bound by hand: an explicit bind on the wildcard
/// address can raise Windows Defender Firewall's "Allow access" prompt for
/// heimdall-host.exe. `connect` binds it implicitly, as any outgoing client
/// does, which the firewall treats as outbound.
pub fn lan_ipv4() -> Option<std::net::Ipv4Addr> {
    use socket2::{Domain, Socket, Type};
    let socket = Socket::new(Domain::IPV4, Type::DGRAM, None).ok()?;
    let route = std::net::SocketAddr::from((std::net::Ipv4Addr::new(192, 0, 2, 1), 9));
    socket.connect(&route.into()).ok()?;
    match socket.local_addr().ok()?.as_socket()?.ip() {
        std::net::IpAddr::V4(ip) if !ip.is_unspecified() => Some(ip),
        _ => None,
    }
}

fn default_retention() -> usize {
    10
}

#[derive(Deserialize, Clone, Debug)]
#[serde(deny_unknown_fields, default)]
pub struct Timeouts {
    pub ready_seconds: u64,
    pub save_seconds: u64,
    pub stop_seconds: u64,
}

impl Default for Timeouts {
    fn default() -> Self {
        Self {
            ready_seconds: 120,
            save_seconds: 60,
            stop_seconds: 60,
        }
    }
}

#[derive(Deserialize, Clone, Debug)]
#[serde(deny_unknown_fields, default)]
pub struct RestartPolicy {
    pub on_crash: bool,
    pub backoff_initial_seconds: u64,
    pub backoff_max_seconds: u64,
    pub crash_window_seconds: u64,
    pub crash_limit: usize,
    /// Countdown (seconds before) announced in chat before a restart the
    /// supervisor starts itself: an operator restart (app, API, ctl) or a
    /// passed `!vote restart`. Never empty: at least one line is said.
    pub announce_seconds: Vec<u64>,
    /// `{time}` is replaced by the remaining time.
    pub announce_message: String,
    /// Act on the Controller's restart request after a passed `!vote restart`.
    pub act_on_votes: bool,
}

impl Default for RestartPolicy {
    fn default() -> Self {
        Self {
            on_crash: true,
            backoff_initial_seconds: 10,
            backoff_max_seconds: 300,
            crash_window_seconds: 900,
            crash_limit: 3,
            announce_seconds: vec![30, 10],
            announce_message: default_message(),
            act_on_votes: true,
        }
    }
}

/// Seconds a restart waits when nothing was announced in time: the shortest
/// countdown mark, or this when there is none.
pub const LAST_CALL_SECONDS: u64 = 10;

#[derive(Deserialize, serde::Serialize, Clone, Copy, Debug, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum WatchdogMode {
    Off,
    Warn,
    Restart,
}

/// The tick watchdog.
#[derive(Deserialize, Clone, Debug)]
#[serde(deny_unknown_fields, default)]
pub struct WatchdogPolicy {
    pub mode: WatchdogMode,
    /// A hang is declared when the simulation clock has not advanced, or the
    /// Remote API has not answered, for this long.
    pub tick_timeout_seconds: u64,
    pub interval_seconds: u64,
}

impl Default for WatchdogPolicy {
    fn default() -> Self {
        Self {
            mode: WatchdogMode::Warn,
            tick_timeout_seconds: 60,
            interval_seconds: 5,
        }
    }
}

/// An `extra_plugins` / `extra_plugin_files` entry: a path, or a path with
/// the SHA-256 the DLL must have (L9-01 #12: a third-party DLL can be pinned
/// like Heimdall's own are by the release manifest).
#[derive(Deserialize, Clone, Debug)]
#[serde(untagged)]
enum ExtraEntry {
    Path(PathBuf),
    Pinned(PinnedExtra),
}

#[derive(Deserialize, Clone, Debug)]
#[serde(deny_unknown_fields)]
struct PinnedExtra {
    path: PathBuf,
    sha256: String,
}

/// Splits extra entries into absolute paths, recording each pin under the
/// lower-case file name (file names are unique; `check_extra` enforces it).
fn extra_paths(
    entries: &[ExtraEntry],
    directory: &Path,
    pins: &mut std::collections::BTreeMap<String, String>,
) -> Result<Vec<PathBuf>, String> {
    let mut paths = Vec::new();
    for entry in entries {
        let path = match entry {
            ExtraEntry::Path(path) => directory.join(path),
            ExtraEntry::Pinned(pinned) => {
                let path = directory.join(&pinned.path);
                let sha = pinned.sha256.to_ascii_lowercase();
                if sha.len() != 64 || !sha.bytes().all(|byte| byte.is_ascii_hexdigit()) {
                    return Err(format!(
                        "the sha256 of extra plugin {} must be 64 hexadecimal digits",
                        path.display()
                    ));
                }
                if let Some(name) = path.file_name().and_then(|name| name.to_str()) {
                    pins.insert(name.to_ascii_lowercase(), sha);
                }
                path
            }
        };
        paths.push(path);
    }
    Ok(paths)
}

#[derive(Deserialize, Clone, Debug)]
#[serde(deny_unknown_fields)]
struct InstanceEntry {
    spec: PathBuf,
    #[serde(default = "yes")]
    autostart: bool,
    watchdog_mode: Option<WatchdogMode>,
    schedule: Option<Schedule>,
    /// 32-hex world ID for bridge enrollment; derived when absent.
    world_id: Option<String>,
    /// The Atlas host ID this instance corresponds to (shown in status).
    atlas_host: Option<String>,
    /// Heimdall plugins to load: commands, backup, fence, destination, spawn.
    #[serde(default)]
    plugins: Vec<String>,
    /// Third-party plugin DLLs (SDK plugins), each loaded with `-plugin`.
    /// Relative paths are relative to this file. An entry is a path, or
    /// `{ path = '...', sha256 = '...' }` to pin its content.
    #[serde(default)]
    extra_plugins: Vec<ExtraEntry>,
    /// DLLs those plugins need next to them (not loaded as plugins).
    #[serde(default)]
    extra_plugin_files: Vec<ExtraEntry>,
    /// Backup archive folder (default `<instance>\heimdall\backups`).
    backup_dir: Option<PathBuf>,
    /// Transfers this server's Destination plugin receives at once (1-16,
    /// default 2).
    max_arrivals: Option<u32>,
    /// Optional `heimdall.backup.schedules/1` file.
    backup_schedules: Option<PathBuf>,
    /// Overrides `sun_world` for this server (an Atlas lobby has its own world).
    sun_world: Option<String>,
    /// home, sector, lobby or standalone (default): sets the default priority
    /// when the CPU planner is on.
    #[serde(default)]
    role: crate::cpu::Role,
    /// below-normal, normal or above-normal: overrides the role's priority.
    priority: Option<crate::cpu::Priority>,
}

fn yes() -> bool {
    true
}

/// `player_transfer = true` needs the client mod every player downloads with
/// the world; the switch is off (`None`) otherwise.
fn player_transfer_switch(
    on: bool,
    client_mod: Option<u64>,
) -> Result<Option<crate::plugins::PlayerTransfer>, String> {
    if !on {
        return Ok(None);
    }
    match client_mod {
        Some(id) if id != 0 => Ok(Some(crate::plugins::PlayerTransfer { client_mod: id })),
        _ => Err(
            "player_transfer = true needs client_mod = <your published Heimdall client mod's Workshop ID> (see client-mod\\PUBLISHING.md)"
                .into(),
        ),
    }
}

#[derive(Deserialize, Clone, Debug, Default)]
#[serde(deny_unknown_fields)]
pub struct Schedule {
    /// Restart this long after each time the world becomes ready.
    pub every_seconds: Option<u64>,
    /// Restart at these UTC wall-clock times, `"HH:MM"`.
    #[serde(default)]
    pub daily_utc: Vec<String>,
    /// Seconds before the restart at which to announce it in chat.
    #[serde(default = "default_countdown")]
    pub countdown_seconds: Vec<u64>,
    /// `{time}` is replaced by the remaining time, e.g. "5 minutes".
    #[serde(default = "default_message")]
    pub message: String,
}

fn default_countdown() -> Vec<u64> {
    vec![600, 300, 120, 60, 30, 10]
}

fn default_message() -> String {
    "Server restart in {time}. The world will be saved first.".into()
}

pub struct InstanceConfig {
    pub plugins: crate::plugins::PluginSettings,
    pub spec: PathBuf,
    pub world_id: Option<String>,
    pub atlas_host: Option<String>,
    pub autostart: bool,
    pub watchdog: WatchdogPolicy,
    pub schedule: Option<Schedule>,
    pub role: crate::cpu::Role,
    pub priority: Option<crate::cpu::Priority>,
}

pub struct SupervisorConfig {
    pub plugin_dir: Option<PathBuf>,
    pub api: Option<ApiSettings>,
    pub update_config: Option<PathBuf>,
    pub bridge: Option<BridgeSettings>,
    pub state_dir: PathBuf,
    pub control_port: u16,
    pub run_retention: usize,
    pub timeouts: Timeouts,
    pub restart: RestartPolicy,
    pub logs: LogPolicy,
    pub cpu: CpuSettings,
    pub instances: Vec<InstanceConfig>,
}

impl SupervisorConfig {
    pub fn load(path: &Path) -> Result<Self, String> {
        let path = resolve(path, "supervisor config", false)?;
        let text = read_small(&path)?;
        let file: SupervisorFile = toml::from_str(&text)
            .map_err(|error| format!("invalid supervisor config: {}", error.message()))?;
        if file.schema != 1 {
            return Err(format!("unsupported supervisor schema {}", file.schema));
        }
        let directory = path.parent().ok_or("the config has no parent directory")?;
        if file.control_port == 0 {
            return Err("control_port must be nonzero".into());
        }
        if file.instances.is_empty() {
            return Err("the supervisor config lists no instances".into());
        }
        let mut restart = file.restart;
        if restart.crash_limit == 0
            || restart.backoff_initial_seconds == 0
            || restart.backoff_max_seconds < restart.backoff_initial_seconds
            || restart.crash_window_seconds == 0
        {
            return Err(
                "restart policy needs crash_limit ≥ 1 and 0 < initial ≤ max backoff".into(),
            );
        }
        let watchdog = file.watchdog;
        if watchdog.interval_seconds == 0
            || watchdog.tick_timeout_seconds <= watchdog.interval_seconds
        {
            return Err("watchdog needs 0 < interval_seconds < tick_timeout_seconds".into());
        }
        let timeouts = file.timeouts;
        if timeouts.ready_seconds == 0 || timeouts.save_seconds == 0 || timeouts.stop_seconds == 0 {
            return Err("timeouts must be nonzero".into());
        }
        let player_transfer = player_transfer_switch(file.player_transfer, file.client_mod)?;
        // L4-23: client_mod alone gives every player the Heimdall client mod
        // (Redirect in inject mode on every server); player transfer is separate.
        if file.client_mod == Some(0) {
            return Err(
                "client_mod = 0 is not a Workshop ID: set your published Heimdall client mod's ID, or remove client_mod (see client-mod\\PUBLISHING.md)"
                    .into(),
            );
        }
        let client_mod = file.client_mod;
        let mut instances = Vec::new();
        for entry in file.instances {
            if let Some(schedule) = &entry.schedule {
                schedule.validate()?;
            }
            if let Some(host) = &entry.atlas_host
                && (host.is_empty()
                    || host.len() > 64
                    || !host.bytes().all(|byte| {
                        byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.')
                    }))
            {
                return Err("atlas_host must be 1–64 of [A-Za-z0-9._-]".into());
            }
            let mut policy = watchdog.clone();
            if let Some(mode) = entry.watchdog_mode {
                policy.mode = mode;
            }
            let mut enabled = Vec::new();
            for name in &entry.plugins {
                let plugin = crate::plugins::Plugin::parse(name)?;
                if enabled.contains(&plugin) {
                    return Err(format!("plugin {name} is listed twice"));
                }
                enabled.push(plugin);
            }
            // L9-02 follow-up: players are registered only from a server's
            // presence list, which the Commands plugin reports. A server
            // that loads Heimdall plugins under the switch must list it.
            if player_transfer.is_some()
                && !enabled.is_empty()
                && !enabled.contains(&crate::plugins::Plugin::Commands)
            {
                return Err(format!(
                    "player_transfer = true needs \"commands\" in the plugins of {} (it reports who is online; players are registered only from that list)",
                    entry.spec.display()
                ));
            }
            if !enabled.is_empty() && file.plugin_dir.is_none() {
                return Err("an instance enables plugins, so plugin_dir must be set".into());
            }
            let mut extra_pins = std::collections::BTreeMap::new();
            let extra = extra_paths(&entry.extra_plugins, directory, &mut extra_pins)?;
            let extra_files = extra_paths(&entry.extra_plugin_files, directory, &mut extra_pins)?;
            crate::plugins::check_extra(&extra, &extra_files)?;
            if let Some(cap) = entry.max_arrivals
                && !(1..=16).contains(&cap)
            {
                return Err(format!("max_arrivals must be 1-16, not {cap}"));
            }
            instances.push(InstanceConfig {
                plugins: crate::plugins::PluginSettings {
                    manifest: file
                        .plugin_manifest
                        .as_ref()
                        .map(|path| directory.join(path)),
                    extra,
                    extra_files,
                    extra_pins,
                    enabled,
                    backup_dir: entry.backup_dir.map(|path| directory.join(path)),
                    backup_schedules: entry.backup_schedules.map(|path| directory.join(path)),
                    player_transfer,
                    client_mod,
                    max_arrivals: entry.max_arrivals,
                    sun_world: match entry.sun_world.as_ref().or(file.sun_world.as_ref()) {
                        Some(world) => Some(check_sun_world(world)?),
                        None => None,
                    },
                },
                spec: directory.join(entry.spec),
                world_id: entry.world_id,
                atlas_host: entry.atlas_host,
                autostart: entry.autostart,
                watchdog: policy,
                schedule: entry.schedule,
                role: entry.role,
                priority: entry.priority,
            });
        }
        if let Some(host) = &file.public_host {
            check_public_host(host)?;
        }
        let bridge = file.bridge.map(|bridge| {
            let (public_host, public_host_guessed) = match &file.public_host {
                Some(host) => (host.clone(), false),
                None => (
                    lan_ipv4()
                        .unwrap_or(std::net::Ipv4Addr::LOCALHOST)
                        .to_string(),
                    true,
                ),
            };
            BridgeSettings {
                controller: bridge.controller,
                operator_token_file: directory.join(bridge.operator_token_file),
                public_host,
                public_host_guessed,
            }
        });
        if let Some(bridge) = &bridge {
            let address: std::net::SocketAddr = bridge
                .controller
                .parse()
                .map_err(|_| "bridge.controller must be a loopback address:port")?;
            if !address.ip().is_loopback() {
                return Err("bridge.controller must be a loopback address".into());
            }
        }
        let api = match file.api {
            None => None,
            Some(api) => {
                let listen: std::net::SocketAddr = api
                    .listen
                    .parse()
                    .map_err(|_| "api.listen must be a loopback address:port")?;
                if !listen.ip().is_loopback() {
                    return Err("api.listen must be a loopback address".into());
                }
                let token = api
                    .operator_token_file
                    .map(|path| directory.join(path))
                    .or_else(|| {
                        bridge
                            .as_ref()
                            .map(|bridge| bridge.operator_token_file.clone())
                    })
                    .ok_or("api needs operator_token_file (or a [bridge] one to share)")?;
                Some(ApiSettings {
                    listen,
                    operator_token_file: token,
                })
            }
        };
        if restart.announce_seconds.len() > 10
            || restart
                .announce_seconds
                .iter()
                .any(|&mark| mark == 0 || mark > 3600)
        {
            return Err("restart.announce_seconds: at most 10 marks of 1–3600 seconds".into());
        }
        if restart.announce_seconds.is_empty() {
            restart.announce_seconds = vec![LAST_CALL_SECONDS];
        }
        if file.logs.max_kb == 0 {
            return Err("logs.max_kb must be nonzero".into());
        }
        let state_dir = directory.join(&file.state_dir);
        let log_dir = file.logs.dir.map(|path| directory.join(path));
        let logs = LogPolicy {
            incidents: log_dir.as_ref().unwrap_or(&state_dir).join("incidents"),
            dir: log_dir,
            max_bytes: file.logs.max_kb.saturating_mul(1024),
            keep: file.logs.keep.min(20),
        };
        Ok(Self {
            logs,
            plugin_dir: file.plugin_dir.map(|path| directory.join(path)),
            api,
            update_config: file.update_config.map(|path| directory.join(path)),
            bridge,
            state_dir,
            control_port: file.control_port,
            run_retention: file.run_retention.max(1),
            timeouts,
            restart,
            cpu: file.cpu,
            instances,
        })
    }
}

/// The same rule the Backup plugin and the Controller's sector plan apply.
fn check_sun_world(world: &str) -> Result<String, String> {
    if world.is_empty()
        || world.len() > 64
        || !world
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-' || byte == b'_')
    {
        return Err("sun_world must be 1–64 of [A-Za-z0-9_-]".into());
    }
    Ok(world.to_string())
}

fn read_small(path: &Path) -> Result<String, String> {
    use std::io::Read;
    let file = fs::File::open(path).map_err(|error| format!("open {}: {error}", path.display()))?;
    let mut text = String::new();
    file.take(MAX_CONFIG_BYTES + 1)
        .read_to_string(&mut text)
        .map_err(|error| format!("read {}: {error}", path.display()))?;
    if text.len() as u64 > MAX_CONFIG_BYTES {
        return Err(format!("{} exceeds the size limit", path.display()));
    }
    Ok(text.trim_start_matches('\u{feff}').to_string())
}

/// What to do after an unexpected exit.
#[derive(Debug, PartialEq, Eq)]
pub enum CrashDecision {
    RetryAfter(Duration),
    /// The crash-loop limit was reached inside the window.
    Fault {
        crashes: usize,
    },
}

/// Bounded exponential backoff with crash-loop detection.
///
/// Crashes older than the window are forgotten. The n-th crash inside the
/// window waits `initial · 2^(n-1)`, capped at `max`. Reaching `limit`
/// crashes inside the window faults the instance.
pub struct CrashTracker {
    policy: RestartPolicy,
    crashes: VecDeque<Instant>,
}

impl CrashTracker {
    pub fn new(policy: RestartPolicy) -> Self {
        Self {
            policy,
            crashes: VecDeque::new(),
        }
    }

    pub fn record(&mut self, now: Instant) -> CrashDecision {
        let window = Duration::from_secs(self.policy.crash_window_seconds);
        while self
            .crashes
            .front()
            .is_some_and(|first| now.duration_since(*first) > window)
        {
            self.crashes.pop_front();
        }
        self.crashes.push_back(now);
        let count = self.crashes.len();
        if count >= self.policy.crash_limit {
            return CrashDecision::Fault { crashes: count };
        }
        let exponent = u32::try_from(count - 1).unwrap_or(u32::MAX).min(20);
        let seconds = self
            .policy
            .backoff_initial_seconds
            .saturating_mul(1u64 << exponent)
            .min(self.policy.backoff_max_seconds);
        CrashDecision::RetryAfter(Duration::from_secs(seconds))
    }

    pub fn recent(&self) -> usize {
        self.crashes.len()
    }

    pub fn reset(&mut self) {
        self.crashes.clear();
    }
}

/// Liveness verdict from one watchdog sample.
#[derive(Debug, PartialEq)]
pub enum Liveness {
    Healthy,
    /// Stalled or unresponsive for `for_seconds`, under the timeout.
    Lagging {
        for_seconds: u64,
    },
    Hung {
        reason: String,
    },
}

/// Tracks the simulation clock (`TotalTime` from `GET /v1/server`, which only
/// advances when the game thread ticks) and Remote API responsiveness.
pub struct TickMonitor {
    timeout: Duration,
    last_answer: Instant,
    last_clock: Option<f64>,
    last_advance: Instant,
    clock_seen: bool,
}

impl TickMonitor {
    pub fn new(timeout: Duration, now: Instant) -> Self {
        Self {
            timeout,
            last_answer: now,
            last_clock: None,
            last_advance: now,
            clock_seen: false,
        }
    }

    /// `sample` is `Some(clock)` after an answered request (`None` inside when
    /// the build reports no clock), or `None` when the API did not answer.
    pub fn observe(&mut self, now: Instant, sample: Option<Option<f64>>) -> Liveness {
        if let Some(clock) = sample {
            self.last_answer = now;
            if let Some(clock) = clock {
                self.clock_seen = true;
                if self.last_clock.is_none_or(|last| clock > last) {
                    self.last_advance = now;
                }
                self.last_clock = Some(clock);
            } else if !self.clock_seen {
                // No clock on this build: responsiveness is the only signal.
                self.last_advance = now;
            }
        }
        let silent = now.duration_since(self.last_answer);
        let stalled = now.duration_since(self.last_advance);
        if silent >= self.timeout {
            return Liveness::Hung {
                reason: format!("the Remote API has not answered for {} s", silent.as_secs()),
            };
        }
        if stalled >= self.timeout {
            return Liveness::Hung {
                reason: format!(
                    "the simulation clock has not advanced for {} s",
                    stalled.as_secs()
                ),
            };
        }
        let lag = silent.max(stalled);
        // Two missed one-second clock steps are normal sampling jitter.
        if lag >= Duration::from_secs(3) {
            Liveness::Lagging {
                for_seconds: lag.as_secs(),
            }
        } else {
            Liveness::Healthy
        }
    }
}

impl Schedule {
    fn validate(&self) -> Result<(), String> {
        if self.every_seconds.is_none() && self.daily_utc.is_empty() {
            return Err("a schedule needs every_seconds or daily_utc".into());
        }
        if self.every_seconds == Some(0) {
            return Err("every_seconds must be nonzero".into());
        }
        for time in &self.daily_utc {
            parse_hhmm(time)?;
        }
        if self.message.len() > 200 {
            return Err("the countdown message is limited to 200 bytes".into());
        }
        Ok(())
    }

    /// The next restart strictly after `now`, given when the world became ready.
    pub fn next_after(&self, now: SystemTime, ready_at: SystemTime) -> Option<SystemTime> {
        let mut candidates = Vec::new();
        if let Some(every) = self.every_seconds {
            candidates.push(ready_at + Duration::from_secs(every));
        }
        let now_secs = now.duration_since(UNIX_EPOCH).ok()?.as_secs();
        let day_start = now_secs - now_secs % 86_400;
        for time in &self.daily_utc {
            let offset = parse_hhmm(time).ok()?;
            let mut at = day_start + offset;
            if at <= now_secs {
                at += 86_400;
            }
            candidates.push(UNIX_EPOCH + Duration::from_secs(at));
        }
        candidates.into_iter().filter(|at| *at > now).min()
    }
}

fn parse_hhmm(text: &str) -> Result<u64, String> {
    let invalid = || format!("invalid daily_utc time {text:?}; use \"HH:MM\"");
    let (hours, minutes) = text.split_once(':').ok_or_else(invalid)?;
    let hours: u64 = hours.parse().map_err(|_| invalid())?;
    let minutes: u64 = minutes.parse().map_err(|_| invalid())?;
    if hours > 23 || minutes > 59 {
        return Err(invalid());
    }
    Ok(hours * 3600 + minutes * 60)
}

/// Emits each countdown mark once, skipping marks already passed when a
/// countdown starts late (only the nearest one is announced).
pub struct Countdown {
    marks: Vec<u64>,
    sent: usize,
}

/// What one countdown tick does.
#[derive(Debug, PartialEq, Eq)]
pub struct CountdownStep {
    /// The line to say now, in seconds.
    pub announce: Option<u64>,
    /// The new time left, when the restart had to move back to match the line.
    pub remaining: Option<Duration>,
    /// Restart now: time is up and nothing more needs saying.
    pub restart: bool,
}

impl Countdown {
    pub fn new(mut marks: Vec<u64>) -> Self {
        marks.sort_unstable_by(|a, b| b.cmp(a));
        marks.dedup();
        Self { marks, sent: 0 }
    }

    /// Whether any line has been announced yet.
    pub fn announced(&self) -> bool {
        self.sent > 0
    }

    /// The shortest mark, said as a last call when a late tick found the
    /// restart already due with nothing announced.
    pub fn last_call(&mut self) -> u64 {
        self.sent = self.marks.len();
        self.marks.last().copied().unwrap_or(LAST_CALL_SECONDS)
    }

    /// One countdown tick, `remaining` before the restart.
    ///
    /// A tick can come late (a busy machine, a slow server). Marks it passed
    /// without a word are not said late; the nearest one is, and it is kept
    /// **true**: if less time is left than that line says, the restart moves
    /// back to match it. A restart never comes sooner than players were told,
    /// and it never happens with nothing said (a last call at the shortest mark).
    pub fn step(&mut self, remaining: Duration) -> CountdownStep {
        let mut announce = self.due(remaining);
        if announce.is_none() && remaining.is_zero() && !self.announced() {
            announce = Some(self.last_call());
        }
        let promised = announce.map(Duration::from_secs);
        // Sub-second drift is normal between ticks; only a real shortfall moves it.
        let extend = promised.filter(|&promised| {
            remaining.is_zero() || remaining + Duration::from_secs(1) < promised
        });
        let left = extend.unwrap_or(remaining);
        CountdownStep {
            announce,
            remaining: extend,
            restart: left.is_zero(),
        }
    }

    /// The mark to announce now, if `remaining` crossed a new one.
    pub fn due(&mut self, remaining: Duration) -> Option<u64> {
        let remaining = remaining.as_secs();
        let mut due = None;
        while self.sent < self.marks.len() && remaining <= self.marks[self.sent] {
            due = Some(self.marks[self.sent]);
            self.sent += 1;
        }
        due
    }
}

pub fn describe(seconds: u64) -> String {
    let plural = |n: u64, unit: &str| format!("{n} {unit}{}", if n == 1 { "" } else { "s" });
    if seconds >= 60 && seconds.is_multiple_of(60) {
        plural(seconds / 60, "minute")
    } else {
        plural(seconds, "second")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_sun_world_is_a_plain_id() {
        assert_eq!(check_sun_world("0123abcdEF_-x").unwrap(), "0123abcdEF_-x");
        let long = "x".repeat(65);
        for bad in ["", "has space", "slash/", "\u{e9}", long.as_str()] {
            assert!(check_sun_world(bad).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn a_late_tick_still_gets_a_last_call() {
        let mut countdown = Countdown::new(vec![60, 30, 10]);
        assert!(!countdown.announced());
        // The first tick after arming lands past the restart time.
        assert_eq!(countdown.last_call(), 10);
        assert!(countdown.announced());
        assert_eq!(
            countdown.due(Duration::from_secs(5)),
            None,
            "nothing said twice"
        );
        assert_eq!(Countdown::new(Vec::new()).last_call(), LAST_CALL_SECONDS);
        let mut normal = Countdown::new(vec![10, 5]);
        assert_eq!(normal.due(Duration::from_secs(9)), Some(10));
        assert!(normal.announced());
    }

    #[test]
    fn a_late_countdown_never_restarts_sooner_than_it_said() {
        let secs = Duration::from_secs;
        // On time: each line is said once and the restart time stands.
        let mut on_time = Countdown::new(vec![30, 10]);
        let line = |announce, restart| CountdownStep {
            announce,
            remaining: None,
            restart,
        };
        assert_eq!(on_time.step(secs(40)), line(None, false));
        assert_eq!(
            on_time.step(Duration::from_millis(29_600)),
            line(Some(30), false)
        );
        assert_eq!(on_time.step(secs(10)), line(Some(10), false));
        assert_eq!(on_time.step(Duration::ZERO), line(None, true));
        // A stall past the 10 s mark: "10 seconds" with 3 left moves the
        // restart back to 10 s; 30 s, already passed, is not said late.
        let mut late = Countdown::new(vec![30, 10]);
        assert_eq!(late.step(secs(31)), line(None, false));
        assert_eq!(
            late.step(secs(3)),
            CountdownStep {
                announce: Some(10),
                remaining: Some(secs(10)),
                restart: false
            }
        );
        // The bug the coordinator saw: past every mark with one already said.
        let mut stalled = Countdown::new(vec![10, 5]);
        assert_eq!(stalled.step(secs(9)), line(Some(10), false));
        assert_eq!(
            stalled.step(Duration::ZERO),
            CountdownStep {
                announce: Some(5),
                remaining: Some(secs(5)),
                restart: false
            }
        );
        assert_eq!(stalled.step(Duration::ZERO), line(None, true));
        // Past everything with nothing said: a last call, never a silent restart.
        let mut silent = Countdown::new(vec![1]);
        assert_eq!(
            silent.step(Duration::ZERO),
            CountdownStep {
                announce: Some(1),
                remaining: Some(secs(1)),
                restart: false
            }
        );
    }

    #[test]
    fn player_transfer_is_off_by_default_and_needs_the_client_mod() {
        let folder = std::env::temp_dir().join(format!(
            "heimdall-policy-player-transfer-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir_all(&folder).unwrap();
        let path = folder.join("supervisor.toml");
        let load = |top: &str| {
            fs::write(
                &path,
                format!(
                    "schema = 1\nstate_dir = \"state\"\ncontrol_port = 27199\n{top}\n[[instance]]\nspec = \"alpha.toml\"\n"
                ),
            )
            .unwrap();
            SupervisorConfig::load(&path)
        };
        let off = load("").unwrap();
        assert_eq!(off.instances[0].plugins.player_transfer, None);
        assert_eq!(off.instances[0].plugins.client_mod(), None);
        // L4-23: client_mod on its own serves the mod to every player, with
        // player transfer still off.
        let off = load("player_transfer = false\nclient_mod = 3456789012").unwrap();
        assert_eq!(off.instances[0].plugins.player_transfer, None);
        assert_eq!(off.instances[0].plugins.client_mod(), Some(3_456_789_012));
        let alone = load("client_mod = 3456789012").unwrap();
        assert_eq!(alone.instances[0].plugins.player_transfer, None);
        assert_eq!(alone.instances[0].plugins.client_mod(), Some(3_456_789_012));
        let error = load("client_mod = 0").err().unwrap();
        assert!(
            error.starts_with("client_mod = 0 is not a Workshop ID"),
            "{error}"
        );
        let on = load("player_transfer = true\nclient_mod = 3456789012").unwrap();
        assert_eq!(
            on.instances[0].plugins.player_transfer,
            Some(crate::plugins::PlayerTransfer {
                client_mod: 3_456_789_012
            })
        );
        assert_eq!(on.instances[0].plugins.max_arrivals, None);
        for top in [
            "player_transfer = true",
            "player_transfer = true\nclient_mod = 0",
        ] {
            let error = load(top).err().unwrap();
            assert!(error.contains("needs client_mod"), "{error}");
        }
        // A server with Heimdall plugins must list "commands" under the
        // switch (presence); without the switch, or with no plugins, it needn't.
        let with_plugins = |top: &str, plugins: &str| {
            fs::write(
                &path,
                format!(
                    "schema = 1\nstate_dir = \"state\"\ncontrol_port = 27199\nplugin_dir = \"plugins\"\n{top}\n[[instance]]\nspec = \"alpha.toml\"\nplugins = {plugins}\n"
                ),
            )
            .unwrap();
            SupervisorConfig::load(&path)
        };
        let on = "player_transfer = true\nclient_mod = 3456789012";
        let error = with_plugins(on, "[\"fence\", \"destination\"]")
            .err()
            .unwrap();
        assert!(
            error.contains("needs \"commands\"") && error.contains("alpha.toml"),
            "{error}"
        );
        assert!(with_plugins(on, "[\"commands\", \"fence\", \"destination\"]").is_ok());
        assert!(with_plugins(on, "[]").is_ok());
        assert!(with_plugins("", "[\"fence\", \"destination\"]").is_ok());
        fs::remove_dir_all(folder).unwrap();
    }

    /// L1-17: `public_host` is the host part of every server's join address;
    /// unset, the LAN address is used and marked as a guess.
    #[test]
    fn public_host_names_every_join_address_or_the_lan_guess_is_marked() {
        let folder = std::env::temp_dir().join(format!(
            "heimdall-policy-public-host-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir_all(&folder).unwrap();
        let path = folder.join("supervisor.toml");
        let load = |top: &str| {
            fs::write(
                &path,
                format!(
                    "schema = 1\nstate_dir = \"state\"\ncontrol_port = 27199\n{top}\n[bridge]\ncontroller = \"127.0.0.1:27110\"\noperator_token_file = \"operator.token\"\n\n[[instance]]\nspec = \"alpha.toml\"\n"
                ),
            )
            .unwrap();
            SupervisorConfig::load(&path)
        };
        let named = load("public_host = \"play.example.com\"").unwrap();
        let bridge = named.bridge.unwrap();
        assert_eq!(
            (bridge.public_host.as_str(), bridge.public_host_guessed),
            ("play.example.com", false)
        );
        assert_eq!(bridge.join_address(27016), "play.example.com:27016");
        let v6 = load("public_host = \"2001:db8::7\"")
            .unwrap()
            .bridge
            .unwrap();
        assert_eq!(v6.join_address(27016), "[2001:db8::7]:27016");
        let guessed = load("").unwrap().bridge.unwrap();
        assert!(guessed.public_host_guessed);
        assert!(
            guessed.public_host.parse::<std::net::Ipv4Addr>().is_ok(),
            "{}",
            guessed.public_host
        );
        for bad in ["play.example.com:27016", "-x", "a b", "x/y", ""] {
            let error = load(&format!("public_host = \"{bad}\"")).err().unwrap();
            assert!(error.contains("public_host"), "{bad}: {error}");
        }
        fs::remove_dir_all(folder).unwrap();
    }

    #[test]
    fn an_extra_plugin_can_be_pinned_by_sha256() {
        let folder = std::env::temp_dir().join(format!(
            "heimdall-policy-extra-pin-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir_all(&folder).unwrap();
        fs::write(folder.join("Acme.Plugin.dll"), b"acme").unwrap();
        fs::write(folder.join("Acme.Helpers.dll"), b"helpers").unwrap();
        let path = folder.join("supervisor.toml");
        let load = |extras: &str| {
            fs::write(
                &path,
                format!(
                    "schema = 1\nstate_dir = \"state\"\ncontrol_port = 27199\n[[instance]]\nspec = \"alpha.toml\"\n{extras}\n"
                ),
            )
            .unwrap();
            SupervisorConfig::load(&path)
        };
        let pin = "AB".repeat(32);
        let config = load(&format!(
            "extra_plugins = [{{ path = 'Acme.Plugin.dll', sha256 = '{pin}' }}]\nextra_plugin_files = ['Acme.Helpers.dll']"
        ))
        .unwrap();
        let plugins = &config.instances[0].plugins;
        let names = |paths: &[PathBuf]| {
            paths
                .iter()
                .map(|path| path.file_name().unwrap().to_string_lossy().to_string())
                .collect::<Vec<_>>()
        };
        assert_eq!(names(&plugins.extra), ["Acme.Plugin.dll"]);
        assert_eq!(names(&plugins.extra_files), ["Acme.Helpers.dll"]);
        assert_eq!(plugins.extra_pins.len(), 1);
        assert_eq!(
            plugins.extra_pins["acme.plugin.dll"],
            pin.to_ascii_lowercase()
        );
        let error = load("extra_plugins = [{ path = 'Acme.Plugin.dll', sha256 = 'abc' }]")
            .err()
            .unwrap();
        assert!(error.contains("64 hexadecimal digits"), "{error}");
        assert!(load("extra_plugins = [{ path = 'Acme.Plugin.dll', sha = 'x' }]").is_err());
        fs::remove_dir_all(folder).unwrap();
    }

    fn policy(limit: usize) -> RestartPolicy {
        RestartPolicy {
            on_crash: true,
            backoff_initial_seconds: 5,
            backoff_max_seconds: 30,
            crash_window_seconds: 100,
            crash_limit: limit,
            ..RestartPolicy::default()
        }
    }

    #[test]
    fn backs_off_exponentially_and_faults_a_crash_loop() {
        let start = Instant::now();
        let mut tracker = CrashTracker::new(policy(5));
        let at = |s| start + Duration::from_secs(s);
        assert_eq!(
            tracker.record(at(0)),
            CrashDecision::RetryAfter(Duration::from_secs(5))
        );
        assert_eq!(
            tracker.record(at(1)),
            CrashDecision::RetryAfter(Duration::from_secs(10))
        );
        assert_eq!(
            tracker.record(at(2)),
            CrashDecision::RetryAfter(Duration::from_secs(20))
        );
        assert_eq!(
            tracker.record(at(3)),
            CrashDecision::RetryAfter(Duration::from_secs(30))
        );
        assert_eq!(tracker.record(at(4)), CrashDecision::Fault { crashes: 5 });
    }

    #[test]
    fn forgets_crashes_outside_the_window() {
        let start = Instant::now();
        let mut tracker = CrashTracker::new(policy(2));
        assert!(matches!(
            tracker.record(start),
            CrashDecision::RetryAfter(_)
        ));
        let later = start + Duration::from_secs(101);
        assert_eq!(
            tracker.record(later),
            CrashDecision::RetryAfter(Duration::from_secs(5))
        );
        assert_eq!(tracker.recent(), 1);
        assert!(matches!(
            tracker.record(later + Duration::from_secs(1)),
            CrashDecision::Fault { crashes: 2 }
        ));
    }

    #[test]
    fn detects_a_stalled_clock_and_a_silent_api() {
        let start = Instant::now();
        let at = |s| start + Duration::from_secs(s);
        let mut monitor = TickMonitor::new(Duration::from_secs(10), start);
        assert_eq!(monitor.observe(at(1), Some(Some(100.0))), Liveness::Healthy);
        assert_eq!(monitor.observe(at(2), Some(Some(101.0))), Liveness::Healthy);
        assert_eq!(
            monitor.observe(at(6), Some(Some(101.0))),
            Liveness::Lagging { for_seconds: 4 }
        );
        assert!(
            matches!(monitor.observe(at(12), Some(Some(101.0))), Liveness::Hung { reason } if reason.contains("clock"))
        );

        let mut monitor = TickMonitor::new(Duration::from_secs(10), start);
        assert_eq!(monitor.observe(at(1), Some(Some(5.0))), Liveness::Healthy);
        assert!(
            matches!(monitor.observe(at(11), None), Liveness::Hung { reason } if reason.contains("Remote API"))
        );
    }

    #[test]
    fn falls_back_to_responsiveness_without_a_clock() {
        let start = Instant::now();
        let at = |s| start + Duration::from_secs(s);
        let mut monitor = TickMonitor::new(Duration::from_secs(10), start);
        assert_eq!(monitor.observe(at(20), Some(None)), Liveness::Healthy);
        assert_eq!(monitor.observe(at(40), Some(None)), Liveness::Healthy);
    }

    #[test]
    fn schedules_interval_and_daily_restarts() {
        let schedule = Schedule {
            every_seconds: Some(3600),
            daily_utc: vec!["04:00".into()],
            ..Default::default()
        };
        let day = 20_000 * 86_400;
        let ready = UNIX_EPOCH + Duration::from_secs(day + 3 * 3600 + 30 * 60);
        // 03:30 ready: 04:00 daily beats the 04:30 interval.
        assert_eq!(
            schedule.next_after(ready, ready),
            Some(UNIX_EPOCH + Duration::from_secs(day + 4 * 3600))
        );
        let late = UNIX_EPOCH + Duration::from_secs(day + 5 * 3600);
        let only_daily = Schedule {
            daily_utc: vec!["04:00".into()],
            ..Default::default()
        };
        assert_eq!(
            only_daily.next_after(late, late),
            Some(UNIX_EPOCH + Duration::from_secs(day + 86_400 + 4 * 3600))
        );
        assert!(parse_hhmm("24:00").is_err());
    }

    #[test]
    fn announces_each_mark_once_and_skips_passed_marks() {
        let mut countdown = Countdown::new(vec![10, 60, 30]);
        assert_eq!(countdown.due(Duration::from_secs(45)), Some(60));
        assert_eq!(countdown.due(Duration::from_secs(40)), None);
        assert_eq!(countdown.due(Duration::from_secs(5)), Some(10));
        assert_eq!(countdown.due(Duration::from_secs(1)), None);
        assert_eq!(describe(300), "5 minutes");
        assert_eq!(describe(1), "1 second");
        assert_eq!(describe(90), "90 seconds");
    }
}
