//! `supervise`: one supervisor process for N instance specs.
//!
//! Each instance has its own worker thread, which alone owns that instance's
//! child, reservation and lifecycle, so operations on one instance are
//! serialized and can never block another. Control requests are queued to
//! the worker; `status` reads a snapshot the worker publishes.
//!
//! The control surface is a loopback TCP port. Each request is one JSON line
//! carrying a random 256-bit token that the supervisor writes to
//! `<state_dir>/control.json`, so only a local account that can read the
//! state directory can operate the supervisor.

use crate::fsutil;
use crate::job::OwnedProcess;
use crate::native_api::NativeApi;
use crate::policy::{
    self, Countdown, CrashDecision, CrashTracker, InstanceConfig, Liveness, LogPolicy,
    RestartPolicy, Schedule, SupervisorConfig, TickMonitor, Timeouts, WatchdogMode, WatchdogPolicy,
};
use crate::spec::{self, Instance};
use crate::supervisor::{
    self as lifecycle, ChildState, LaunchError, OwnerLock, POLL, Readiness, Reservation, STOP,
};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fs::{self, File, OpenOptions};
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{Ipv4Addr, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

const CONTROL_FILE: &str = "control.json";
/// How often logs are checked against their size cap.
const HOUSEKEEPING: Duration = Duration::from_secs(5);
const STATUS_FILE: &str = "status.json";
const LOCK_FILE: &str = "supervisor.lock";
const MAX_REQUEST: u64 = 4096;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum State {
    /// Not running and not asked to run.
    Idle,
    /// The process exists; no engine evidence yet.
    Started,
    /// The engine is loading the expected world.
    Loading,
    Ready,
    Saving,
    Stopping,
    /// The child is gone. `restart_in_seconds` says whether one is pending.
    Exited,
    /// Retrying stopped; operator action (`start`) is required.
    Faulted,
}

#[derive(Debug, Clone, Serialize)]
pub struct InstanceStatus {
    pub node: String,
    pub state: State,
    pub since_unix: u64,
    pub pid: Option<u32>,
    pub run: Option<String>,
    pub adopted: bool,
    pub in_job: bool,
    pub reservation_held: bool,
    pub unclean: bool,
    pub launches: u64,
    pub crashes_total: u64,
    pub crashes_in_window: usize,
    pub restart_in_seconds: Option<u64>,
    pub last_exit: Option<String>,
    pub last_error: Option<String>,
    pub watchdog_mode: WatchdogMode,
    pub watchdog: String,
    pub sim_clock: Option<f64>,
    pub sim_speed: Option<f64>,
    pub api_owner: Option<String>,
    /// Bridge enrollment of the current boot: "disabled", "enrolled …",
    /// "unavailable: <reason>" (fail closed), "adopted …" or "removed".
    pub bridge: String,
    /// L1-17: where players join this server (`public_host:game port`), as
    /// sent to the Controller at enrollment.
    pub join_address: Option<String>,
    /// L1-17: set when `join_address` is only this PC's LAN address
    /// (`public_host` unset): remote players can't be sent home.
    pub join_warning: Option<String>,
    /// Install root and Steam build ID of the current or last launch.
    /// Heimdall plugins loaded into the current boot.
    pub plugins: Vec<String>,
    /// When the current Keen process started (UNIX seconds), for uptime.
    pub started_unix: Option<u64>,
    /// The Atlas host ID this instance corresponds to (`atlas_host`).
    pub atlas_host: Option<String>,
    pub install: String,
    /// The materialized runtime Keen runs from, when the spec uses one.
    pub runtime: Option<String>,
    pub build: Option<String>,
    pub next_scheduled_restart_unix: Option<u64>,
    pub last_announcement: Option<String>,
    /// The backup taken before the last scheduled restart
    /// (BACKUP-SCHEDULES.md §4), once its outcome is known.
    pub last_restart_backup: Option<RestartBackupStatus>,
    /// L4-27: what the last start did with the owner's view and sync
    /// distance (`None` before the first start, or without a Controller).
    pub distance: Option<DistanceStatus>,
    /// Plain-language report of the last fault (`<logs>/incidents/*.md`),
    /// until an operator `start` acknowledges it.
    pub incident: Option<String>,
    /// The CPU planner's placement for this server (`None`: planner off,
    /// Windows schedules it).
    pub cpu: Option<CpuStatus>,
    /// Measured CPU use of the Keen process, percent of the whole PC (as Task
    /// Manager shows it), over the last watchdog interval.
    pub cpu_percent: Option<f64>,
    /// Frame times of the last 10 s window, from the Backup plugin
    /// (`<run>\frames.ndjson`); `None` without the plugin or before the first.
    pub frames: Option<FrameStats>,
}

/// L4-27: the view and sync distance a start wrote, or why it wrote none.
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct DistanceStatus {
    /// `applied`, `unchanged`, `kept` (nothing saved: the server's own
    /// values), `failed` (a file could not be edited) or `skipped` (no
    /// answer from the Controller: the files were left as they were).
    pub outcome: String,
    pub view_distance: Option<u32>,
    pub sync_distance: Option<u32>,
    /// `node`, `cluster` or `server-cfg`.
    pub source: String,
    pub files: Vec<String>,
    pub detail: String,
    pub at_unix: u64,
}

/// What became of the backup before a scheduled restart (§4).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct RestartBackupStatus {
    /// `succeeded`, `failed`, `timeout`, `skipped` or `error`.
    pub outcome: String,
    pub job: Option<String>,
    pub detail: String,
    pub at_unix: u64,
}

/// One 10 s window of game-update times (ms), as the Backup plugin wrote it
/// (camelCase in the file; snake_case in the status, like every other field).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all(deserialize = "camelCase"))]
pub struct FrameStats {
    pub unix_ms: u64,
    pub frames: u64,
    pub p50_ms: f64,
    pub p95_ms: f64,
    pub p99_ms: f64,
    pub max_ms: f64,
    pub over50: u64,
}

/// The last complete line of a frames file (reads at most the last 4 KiB).
fn last_frames(path: &Path) -> Option<FrameStats> {
    use std::io::{Seek, SeekFrom};
    let mut file = File::open(path).ok()?;
    let length = file.metadata().ok()?.len();
    file.seek(SeekFrom::Start(length.saturating_sub(4096)))
        .ok()?;
    let mut tail = String::new();
    file.take(4096).read_to_string(&mut tail).ok()?;
    tail.lines()
        .rev()
        .filter(|line| !line.trim().is_empty())
        .find_map(|line| serde_json::from_str(line).ok())
}

/// One server's CPU placement, as applied (`heimdall.cpu.placement/1`).
#[derive(Debug, Clone, Serialize)]
pub struct CpuStatus {
    /// "cpu-sets" or "affinity".
    pub mode: crate::cpu::Mode,
    pub role: crate::cpu::Role,
    pub priority: crate::cpu::Priority,
    /// Physical core numbers; empty when shared.
    pub cores: Vec<usize>,
    /// Logical processor numbers (group * 64 + index).
    pub threads: Vec<usize>,
    /// Overcommitted: shares the free cores with other servers.
    pub shared: bool,
    /// e.g. "cores 1-4 (threads 2-9), above-normal".
    pub summary: String,
    /// Whether the current process has it; `error` says why not.
    pub applied: bool,
    pub error: Option<String>,
}

fn unix_now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|elapsed| elapsed.as_secs())
        .unwrap_or(0)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Op {
    Status,
    Start,
    Stop,
    Restart,
    /// Terminate the job without saving; the reservation stays held and
    /// no automatic restart follows.
    Kill,
    Shutdown,
    /// Rolling update to `install` (see `operator::start_roll`).
    Roll,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Request {
    token: String,
    op: Op,
    node: Option<String>,
    install: Option<String>,
    #[serde(default)]
    dry_run: bool,
}

#[derive(Serialize, Deserialize)]
struct ControlFile {
    port: u16,
    pid: u32,
    token: String,
    /// The HTTP operator API (`[api] listen`), when it is on, so a local
    /// console can find it from the state directory alone.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    api: Option<String>,
}

#[derive(Debug)]
pub(crate) enum Command {
    Start,
    Stop,
    Restart,
    Kill,
    /// Restart after a chat countdown (rolling update, passed vote).
    AnnouncedRestart {
        marks: Vec<u64>,
        message: String,
        reason: &'static str,
    },
    Shutdown,
}

type Shared = Arc<Mutex<InstanceStatus>>;

pub(crate) struct Board {
    path: PathBuf,
    entries: Vec<Shared>,
    write: Mutex<()>,
}

impl Board {
    pub(crate) fn snapshot(&self) -> Vec<InstanceStatus> {
        self.entries
            .iter()
            .map(|entry| entry.lock().unwrap().clone())
            .collect()
    }

    fn publish(&self) {
        let _guard = self.write.lock().unwrap();
        if let Ok(bytes) = serde_json::to_vec_pretty(&self.snapshot()) {
            // A reader (the desktop, a script) holding status.json open makes
            // the replace fail for a moment; a stale last status (for example
            // "exited" at shutdown) would then stay, so try again briefly.
            for attempt in 0..10 {
                if fsutil::replace_durable(&self.path, &bytes).is_ok() {
                    break;
                }
                if attempt < 9 {
                    thread::sleep(Duration::from_millis(50));
                }
            }
        }
    }
}

pub fn supervise(path: &Path) -> Result<(), String> {
    let config = SupervisorConfig::load(path)?;
    let instances = config
        .instances
        .iter()
        .map(|entry| Instance::load(&entry.spec))
        .collect::<Result<Vec<_>, _>>()?;
    spec::verify_instance_set(&instances)?;
    for instance in &instances {
        // L9-05 LOW: without runtime_root Keen runs from the install itself,
        // whose code files are not sealed or checked before each launch.
        if instance.runtime_root.is_none() {
            println!(
                "warning=no-runtime-seal node={} install={:?} detail=\"this server runs straight from its install, so its game files are not sealed or checked before each start; set runtime_root in its spec (Start-Heimdall's servers have it)\"",
                instance.node_id,
                instance.source_install.display().to_string()
            );
        }
        NativeApi::new(instance.remote_port, &instance.remote_key)?;
        if [
            instance.steam_port,
            instance.server_port,
            instance.remote_port,
        ]
        .contains(&config.control_port)
        {
            return Err("control_port collides with an instance port".into());
        }
    }
    fs::create_dir_all(&config.state_dir)
        .map_err(|error| format!("cannot create the state directory: {error}"))?;
    let _lock = lock_state_dir(&config.state_dir)?;
    let listener =
        TcpListener::bind((Ipv4Addr::LOCALHOST, config.control_port)).map_err(|error| {
            format!(
                "control port {} is unavailable: {error}",
                config.control_port
            )
        })?;
    listener
        .set_nonblocking(true)
        .map_err(|error| format!("cannot configure the control port: {error}"))?;
    let token = random_token()?;
    let control = ControlFile {
        port: config.control_port,
        pid: std::process::id(),
        token: token.clone(),
        api: config.api.as_ref().map(|api| api.listen.to_string()),
    };
    // The control token can stop, kill and roll servers: only this account
    // (and SYSTEM) may read it.
    crate::bridge::write_private_file(
        &config.state_dir.join(CONTROL_FILE),
        &serde_json::to_vec(&control).map_err(|error| error.to_string())?,
    )
    .map_err(|error| format!("cannot publish the control endpoint: {error}"))?;

    let channels: Vec<(String, Option<PathBuf>)> = instances
        .iter()
        .map(|instance| (instance.node_id.clone(), instance.install_channel.clone()))
        .collect();
    let mut senders = BTreeMap::new();
    let mut entries = Vec::new();
    let mut workers = Vec::new();
    let mut pending = Vec::new();
    let node_ids: Vec<String> = instances
        .iter()
        .map(|instance| instance.node_id.clone())
        .collect();
    let (slots, cpu_summary) = cpu_plan_with_summary(&config, &node_ids);
    let mut placements = slots.into_iter();
    for (entry, instance) in config.instances.iter().zip(instances) {
        let shared: Shared = Arc::new(Mutex::new(InstanceStatus {
            node: instance.node_id.clone(),
            state: State::Idle,
            since_unix: unix_now(),
            pid: None,
            run: None,
            adopted: false,
            in_job: false,
            reservation_held: false,
            unclean: false,
            launches: 0,
            crashes_total: 0,
            crashes_in_window: 0,
            restart_in_seconds: None,
            last_exit: None,
            last_error: None,
            watchdog_mode: entry.watchdog.mode,
            watchdog: "idle".into(),
            sim_clock: None,
            sim_speed: None,
            api_owner: None,
            bridge: if config.bridge.is_some() {
                "idle".into()
            } else {
                "disabled".into()
            },
            join_address: None,
            join_warning: None,
            started_unix: None,
            plugins: Vec::new(),
            atlas_host: entry.atlas_host.clone(),
            install: display(&instance.source_install),
            runtime: instance
                .runtime_root
                .as_ref()
                .map(|_| display(&instance.paths.install)),
            build: instance.build.clone(),
            next_scheduled_restart_unix: None,
            last_announcement: None,
            last_restart_backup: None,
            distance: None,
            incident: None,
            cpu: None,
            cpu_percent: None,
            frames: None,
        }));
        let (sender, receiver) = mpsc::channel();
        senders.insert(instance.node_id.to_ascii_lowercase(), sender);
        entries.push(shared.clone());
        let mut settings = entry_settings(entry, &config);
        settings.cpu = placements.next().flatten();
        pending.push((settings, instance, shared, receiver));
    }
    let board = Arc::new(Board {
        path: config.state_dir.join(STATUS_FILE),
        entries,
        write: Mutex::new(()),
    });
    board.publish();
    let hub = Arc::new(crate::operator::Hub {
        senders,
        board: board.clone(),
        roll: Mutex::new(crate::operator::RollStatus::default()),
        update_config: config.update_config.clone(),
        channels,
        cpu_plan: cpu_summary,
        node_timeout: Duration::from_secs(
            config.timeouts.save_seconds
                + config.timeouts.stop_seconds
                + config.timeouts.ready_seconds
                + 60,
        ),
    });
    if let Some(api) = config.api.clone() {
        crate::operator::serve_api(hub.clone(), api)?;
    }
    if let Some(bridge) = &config.bridge {
        crate::bridge::warn_if_readable(&bridge.operator_token_file, "operator-token");
    }
    println!(
        "stage=supervising instances={} control=127.0.0.1:{}",
        pending.len(),
        config.control_port
    );
    for (settings, instance, shared, receiver) in pending {
        let board = board.clone();
        let name = format!("heimdall-{}", instance.node_id);
        workers.push(
            thread::Builder::new()
                .name(name)
                .spawn(move || Worker::new(settings, instance, shared, board, receiver).run())
                .map_err(|error| format!("cannot start an instance worker: {error}"))?,
        );
    }

    let stop_votes = Arc::new(std::sync::atomic::AtomicBool::new(false));
    if let Some(bridge) = config.bridge.clone()
        && config.restart.act_on_votes
    {
        let (hub, restart, stop) = (hub.clone(), config.restart.clone(), stop_votes.clone());
        thread::Builder::new()
            .name("heimdall-votes".into())
            .spawn(move || watch_votes(bridge, hub, restart, stop))
            .map_err(|error| format!("cannot start the vote watcher: {error}"))?;
    }

    let slots = Arc::new(crate::conn::Slots::default());
    let shutdown = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let token: Arc<str> = token.into();
    let mut next_sweep = Instant::now();
    loop {
        if shutdown.load(std::sync::atomic::Ordering::SeqCst) {
            break;
        }
        if let Some(dir) = &config.logs.dir
            && Instant::now() >= next_sweep
        {
            next_sweep = Instant::now() + HOUSEKEEPING;
            for path in crate::logs::sweep(dir, config.logs.max_bytes, config.logs.keep) {
                println!("event=log-rotated file={:?}", path.display().to_string());
            }
        }
        match listener.accept() {
            Ok((stream, _)) => {
                let (token, hub, shutdown) = (token.clone(), hub.clone(), shutdown.clone());
                slots.spawn("heimdall-ctl", stream, move |stream| {
                    if serve(stream, &token, &hub) == Some(Op::Shutdown) {
                        shutdown.store(true, std::sync::atomic::Ordering::SeqCst);
                    }
                });
            }
            Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                if workers.iter().all(|worker| worker.is_finished()) {
                    break;
                }
                thread::sleep(Duration::from_millis(50));
            }
            Err(error) => eprintln!("warning: control accept failed: {error}"),
        }
    }
    stop_votes.store(true, std::sync::atomic::Ordering::SeqCst);
    for sender in hub.senders.values() {
        let _ = sender.send(Command::Shutdown);
    }
    let mut failed = false;
    for worker in workers {
        failed |= worker.join().is_err();
    }
    board.publish();
    let _ = fs::remove_file(config.state_dir.join(CONTROL_FILE));
    println!("stage=supervisor-exited");
    let held: Vec<_> = board
        .snapshot()
        .into_iter()
        .filter(|status| status.reservation_held)
        .map(|status| status.node)
        .collect();
    if failed {
        return Err("an instance worker panicked".into());
    }
    if !held.is_empty() {
        return Err(format!(
            "supervisor stopped with reservations retained for: {}",
            held.join(", ")
        ));
    }
    Ok(())
}

/// How often the supervisor asks the Controller for a vote restart.
const VOTE_POLL: Duration = Duration::from_secs(5);

/// Acts on L5's restart request (`GET /v1/commands/restart-request`, set when
/// a `!vote restart` passed and its save was confirmed): the named server
/// gets an announced, save-first restart, then the request is cleared. A
/// request older than the server's current boot is already satisfied (the
/// plugin's `restartMode: "exit"` restarted it) and is only cleared.
fn watch_votes(
    bridge: crate::policy::BridgeSettings,
    hub: Arc<crate::operator::Hub>,
    restart: RestartPolicy,
    stop: Arc<std::sync::atomic::AtomicBool>,
) {
    use std::sync::atomic::Ordering;
    let mut armed: Option<String> = None;
    let mut last_problem = String::new();
    let mut problem = |text: String| {
        if text != last_problem {
            println!("event=vote-restart-check-failed error={text:?}");
            last_problem = text;
        }
    };
    loop {
        let wake = Instant::now() + VOTE_POLL;
        while Instant::now() < wake {
            if stop.load(Ordering::SeqCst) {
                return;
            }
            thread::sleep(Duration::from_millis(200));
        }
        let config = match crate::bridge::BridgeConfig::load(
            &bridge.controller,
            &bridge.operator_token_file,
        ) {
            Ok(config) => config,
            Err(error) => {
                problem(error);
                continue;
            }
        };
        let request = match crate::bridge::restart_request(&config) {
            Ok(Some(request)) => request,
            Ok(None) => {
                armed = None;
                continue;
            }
            Err(error) => {
                problem(error);
                continue;
            }
        };
        let key = format!("{}@{}", request.request_id, request.at_unix_ms);
        let node = request.node.to_ascii_lowercase();
        let status = hub
            .board
            .snapshot()
            .into_iter()
            .find(|status| status.node.eq_ignore_ascii_case(&node));
        let clear = if armed.as_deref() == Some(key.as_str()) {
            true // armed earlier; the clear did not go through yet
        } else {
            match status {
                None => {
                    println!("event=vote-restart-ignored node={node} reason=unknown-node");
                    true
                }
                Some(status)
                    if status.started_unix.is_some_and(|started| {
                        started.saturating_mul(1000) > request.at_unix_ms
                    }) =>
                {
                    println!("event=vote-restart-done-already node={node}");
                    true
                }
                Some(status) if status.state == State::Ready => {
                    match hub.send(
                        &node,
                        Command::AnnouncedRestart {
                            marks: restart.announce_seconds.clone(),
                            message: restart.announce_message.clone(),
                            reason: "vote",
                        },
                    ) {
                        Ok(()) => {
                            println!(
                                "event=vote-restart-accepted node={node} request={}",
                                request.request_id
                            );
                            armed = Some(key.clone());
                            true
                        }
                        Err(error) => {
                            problem(error);
                            false
                        }
                    }
                }
                // Booting, or a crash restart is pending: wait for ready.
                Some(status)
                    if matches!(status.state, State::Started | State::Loading)
                        || status.restart_in_seconds.is_some() =>
                {
                    false
                }
                Some(status) => {
                    println!(
                        "event=vote-restart-ignored node={node} reason=not-running state={}",
                        state_name(status.state)
                    );
                    true
                }
            }
        };
        if clear {
            match crate::bridge::clear_restart_request(&config) {
                Ok(()) => println!("event=vote-restart-cleared node={node}"),
                Err(error) => problem(error),
            }
        }
    }
}

fn lock_state_dir(state: &Path) -> Result<File, String> {
    use std::os::windows::fs::OpenOptionsExt;
    OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(false)
        .share_mode(0)
        .open(state.join(LOCK_FILE))
        .map_err(|_| "another supervisor is already using this state directory".into())
}

fn random_token() -> Result<String, String> {
    let bytes = random_bytes::<32>()?;
    Ok(bytes.iter().map(|byte| format!("{byte:02x}")).collect())
}

/// `N` bytes from the system-preferred RNG.
pub fn random_bytes<const N: usize>() -> Result<[u8; N], String> {
    use windows_sys::Win32::Security::Cryptography::{
        BCRYPT_USE_SYSTEM_PREFERRED_RNG, BCryptGenRandom,
    };
    let mut bytes = [0u8; N];
    // SAFETY: the buffer is N writable bytes; a null algorithm with the
    // system-preferred flag selects the default RNG.
    let status = unsafe {
        BCryptGenRandom(
            std::ptr::null_mut(),
            bytes.as_mut_ptr(),
            bytes.len() as u32,
            BCRYPT_USE_SYSTEM_PREFERRED_RNG,
        )
    };
    if status != 0 {
        return Err(format!("cannot generate random bytes ({status:#x})"));
    }
    Ok(bytes)
}

fn constant_time_eq(left: &[u8], right: &[u8]) -> bool {
    left.len() == right.len()
        && left
            .iter()
            .zip(right)
            .fold(0u8, |acc, (a, b)| acc | (a ^ b))
            == 0
}

fn serve(stream: TcpStream, token: &str, hub: &Arc<crate::operator::Hub>) -> Option<Op> {
    let _ = stream.set_nonblocking(false);
    let _ = stream.set_write_timeout(Some(Duration::from_secs(5)));
    let mut writer = &stream;
    let mut line = String::new();
    // The whole request line within 2 s, however slowly it arrives.
    let read = BufReader::new(
        crate::conn::Deadline::new(&stream, Duration::from_secs(2)).take(MAX_REQUEST),
    )
    .read_line(&mut line);
    let (response, op) = match read {
        Ok(_) => handle(&line, token, hub),
        Err(error) => (failure(&format!("unreadable request: {error}")), None),
    };
    let _ = writer.write_all(response.as_bytes());
    let _ = writer.write_all(b"\n");
    op
}

fn failure(message: &str) -> String {
    serde_json::json!({ "ok": false, "error": message }).to_string()
}

fn handle(line: &str, token: &str, hub: &Arc<crate::operator::Hub>) -> (String, Option<Op>) {
    let Ok(request) = serde_json::from_str::<Request>(line.trim()) else {
        return (failure("malformed request"), None);
    };
    if !constant_time_eq(request.token.as_bytes(), token.as_bytes()) {
        return (failure("unauthorized"), None);
    }
    let node = request.node.as_deref().map(str::to_ascii_lowercase);
    let command = match request.op {
        Op::Status => {
            let all = hub.board.snapshot();
            let selected: Vec<_> = all
                .into_iter()
                .filter(|status| {
                    node.as_ref()
                        .is_none_or(|node| status.node.to_ascii_lowercase() == *node)
                })
                .collect();
            if selected.is_empty() {
                return (failure("unknown node"), None);
            }
            let body = serde_json::json!({ "ok": true, "instances": selected, "roll": hub.roll_status(), "cpu_plan": hub.cpu_plan });
            return (body.to_string(), Some(Op::Status));
        }
        Op::Shutdown => {
            return (
                serde_json::json!({ "ok": true, "accepted": "shutdown" }).to_string(),
                Some(Op::Shutdown),
            );
        }
        Op::Roll => {
            let Some(install) = request.install.as_deref() else {
                return (failure("roll needs an install"), None);
            };
            if request.dry_run {
                return match crate::operator::plan_roll(hub, install) {
                    Ok(mut plan) => {
                        plan["ok"] = true.into();
                        (plan.to_string(), None)
                    }
                    Err(error) => (failure(&error), None),
                };
            }
            return match crate::operator::start_roll(hub, install, None, None) {
                Ok(()) => (
                    serde_json::json!({ "ok": true, "accepted": "roll", "install": install })
                        .to_string(),
                    Some(Op::Roll),
                ),
                Err(error) => (failure(&error), None),
            };
        }
        Op::Start => Command::Start,
        Op::Stop => Command::Stop,
        Op::Restart => Command::Restart,
        Op::Kill => Command::Kill,
    };
    let Some(node) = node else {
        return (failure("this operation needs a node"), None);
    };
    if let Err(error) = hub.send(&node, command) {
        return (failure(&error), None);
    }
    (
        serde_json::json!({ "ok": true, "accepted": request.op, "node": node }).to_string(),
        Some(request.op),
    )
}

/// `heimdall-host ctl <supervisor.toml> <op> [node]`; `roll <install>
/// --dry-run` checks and plans a roll without acting.
pub fn control(path: &Path, op: &str, node: Option<&str>, dry_run: bool) -> Result<(), String> {
    let config = SupervisorConfig::load(path)?;
    let text = fs::read_to_string(config.state_dir.join(CONTROL_FILE))
        .map_err(|error| format!("no running supervisor for this config: {error}"))?;
    let control: ControlFile =
        serde_json::from_str(&text).map_err(|_| "the control endpoint record is invalid")?;
    let op: Op = serde_json::from_value(serde_json::Value::String(op.into()))
        .map_err(|_| "op must be status, start, stop, restart, kill, shutdown or roll")?;
    // `ctl <cfg> roll <install>`: the third argument names the install.
    let (node, install) = if op == Op::Roll {
        (None, node)
    } else {
        (node, None)
    };
    let request = serde_json::json!({ "token": control.token, "op": op, "node": node, "install": install, "dry_run": dry_run });
    let mut stream = TcpStream::connect((Ipv4Addr::LOCALHOST, control.port))
        .map_err(|error| format!("cannot reach the supervisor: {error}"))?;
    stream
        .set_read_timeout(Some(Duration::from_secs(10)))
        .map_err(|error| error.to_string())?;
    writeln!(stream, "{request}").map_err(|error| error.to_string())?;
    let mut response = String::new();
    BufReader::new(stream.take(1 << 20))
        .read_line(&mut response)
        .map_err(|error| format!("no response from the supervisor: {error}"))?;
    let value: serde_json::Value =
        serde_json::from_str(response.trim()).map_err(|_| "invalid supervisor response")?;
    println!(
        "{}",
        serde_json::to_string_pretty(&value).unwrap_or_default()
    );
    if value.get("ok") == Some(&serde_json::Value::Bool(true)) {
        Ok(())
    } else {
        Err("the supervisor refused the request".into())
    }
}

struct Settings {
    plugins: crate::plugins::PluginSettings,
    plugin_dir: Option<PathBuf>,
    bridge: Option<crate::policy::BridgeSettings>,
    world_id: Option<String>,
    autostart: bool,
    watchdog: WatchdogPolicy,
    schedule: Option<Schedule>,
    restart: RestartPolicy,
    timeouts: Timeouts,
    retention: usize,
    logs: LogPolicy,
    /// The planner's placement and this PC's CPU Set IDs, when it is on.
    cpu: crate::cpu::Slot,
    logical_count: usize,
}

fn entry_settings(entry: &InstanceConfig, config: &SupervisorConfig) -> Settings {
    Settings {
        plugins: entry.plugins.clone(),
        plugin_dir: config.plugin_dir.clone(),
        bridge: config.bridge.clone(),
        world_id: entry.world_id.clone(),
        autostart: entry.autostart,
        watchdog: entry.watchdog.clone(),
        schedule: entry.schedule.clone(),
        restart: config.restart.clone(),
        timeouts: config.timeouts.clone(),
        retention: config.run_retention,
        logs: config.logs.clone(),
        cpu: None,
        logical_count: std::thread::available_parallelism().map_or(1, usize::from),
    }
}

/// The CPU plan for every instance, in config order (`None`s when off).
pub(crate) fn cpu_plan(config: &SupervisorConfig, nodes: &[String]) -> Vec<crate::cpu::Slot> {
    cpu_plan_with_summary(config, nodes).0
}

/// The plan, plus the top-level `cpu_plan` the status shows (a banner for
/// L3: overcommit, reserved cores, physical vs logical counts). The PC is
/// described even with the planner off, so an owner can see what it would use.
pub(crate) fn cpu_plan_with_summary(
    config: &SupervisorConfig,
    nodes: &[String],
) -> (Vec<crate::cpu::Slot>, serde_json::Value) {
    use crate::cpu::{Mode, Request};
    let off = || vec![None; nodes.len()];
    let (topology, sets) = match crate::cpu::windows::detect() {
        Ok(found) => found,
        Err(error) => {
            println!("event=cpu-plan-unavailable error={error:?}");
            let summary = serde_json::json!({
                "mode": config.cpu.planner,
                "available": false,
                "error": error,
            });
            return (off(), summary);
        }
    };
    let mut summary = serde_json::json!({
        "mode": config.cpu.planner,
        "available": true,
        "topology": topology.describe(),
        "physical_cores": topology.cores.len(),
        "logical_processors": topology.logical_count(),
        "l3_groups": topology.l3_groups,
        "numa_nodes": topology.numa_nodes,
        "reserved_cores": [],
        "overcommitted": false,
        "warnings": [],
    });
    if config.cpu.planner == Mode::Off {
        println!("event=cpu-plan mode=off topology={:?}", topology.describe());
        return (off(), summary);
    }
    let requested: Vec<_> = config
        .instances
        .iter()
        .zip(nodes)
        .map(|(entry, node)| (node.clone(), entry.role, entry.priority))
        .collect();
    let plan = crate::cpu::plan(
        &topology,
        &Request {
            mode: config.cpu.planner,
            reserve_cores: config.cpu.reserve_cores,
            nodes: &requested,
        },
    );
    println!(
        "event=cpu-plan mode={:?} topology={:?} reserved_cores={:?}",
        config.cpu.planner, plan.topology, plan.reserved_cores
    );
    for warning in &plan.warnings {
        println!("event=cpu-plan-warning text={warning:?}");
    }
    summary["reserved_cores"] = serde_json::json!(plan.reserved_cores);
    summary["overcommitted"] = plan
        .placements
        .iter()
        .any(|placement| placement.shared)
        .into();
    summary["warnings"] = serde_json::json!(plan.warnings);
    let sets = Arc::new(sets);
    let slots = plan
        .placements
        .into_iter()
        .map(|placement| Some((placement, sets.clone())))
        .collect();
    (slots, summary)
}

/// A pending restart with a chat countdown (a schedule or a rolling update).
struct Scheduled {
    at: SystemTime,
    countdown: Countdown,
    message: String,
    reason: &'static str,
    /// The pre-restart backup (BACKUP-SCHEDULES.md §4) was started for this
    /// restart; only `schedule` restarts get one.
    backup_started: bool,
}

enum Phase {
    Loading {
        deadline: Instant,
    },
    Ready {
        engine_log: PathBuf,
        monitor: TickMonitor,
        next_sample: Instant,
        hung_reported: bool,
        scheduled: Option<Scheduled>,
    },
}

struct Child {
    process: OwnedProcess,
    run: PathBuf,
    prior_logs: Vec<PathBuf>,
    phase: Phase,
}

enum Exit {
    /// Expected exit after a verified save and shutdown.
    Clean,
    /// Unexpected exit, kill or failed start: counts toward the crash loop.
    Crash(String),
    /// Configuration or identity problem: retrying cannot help.
    Fatal(String),
    /// Operator kill: unsaved, not a crash, no restart.
    Killed,
}

struct Worker {
    settings: Settings,
    instance: Instance,
    shared: Shared,
    board: Arc<Board>,
    commands: Receiver<Command>,
    lock: Option<OwnerLock>,
    reservation: Option<Reservation>,
    api: NativeApi,
    child: Option<Child>,
    want_running: bool,
    restart_requested: bool,
    shutdown: bool,
    restart_at: Option<Instant>,
    crashes: CrashTracker,
    ready_since: Option<SystemTime>,
    /// Shutdown left this live child running unsupervised.
    abandoned: bool,
    /// Run directory of the current or last boot, for bridge cleanup.
    last_run: Option<PathBuf>,
    next_housekeeping: Instant,
    /// The last CPU-time sample of the Keen process: (100 ns ticks, when).
    cpu_sample: Option<(u64, Instant)>,
    /// L1's restart lobby: `ready`, `crashed` and `down` go out in order on
    /// one thread per server, so a slow Controller never holds the worker.
    lobby: Option<mpsc::Sender<(&'static str, String)>>,
    /// A pre-restart backup in flight on its own thread (§4): its outcome is
    /// logged when it arrives. The restart never waits for it.
    restart_backup: Option<mpsc::Receiver<crate::bridge::RestartBackup>>,
}

impl Worker {
    fn new(
        settings: Settings,
        instance: Instance,
        shared: Shared,
        board: Arc<Board>,
        commands: Receiver<Command>,
    ) -> Self {
        let api = NativeApi::new(instance.remote_port, &instance.remote_key)
            .expect("the API key was validated at startup");
        let crashes = CrashTracker::new(settings.restart.clone());
        Self {
            want_running: settings.autostart,
            settings,
            instance,
            shared,
            board,
            commands,
            lock: None,
            reservation: None,
            api,
            child: None,
            restart_requested: false,
            shutdown: false,
            restart_at: None,
            crashes,
            ready_since: None,
            abandoned: false,
            last_run: None,
            next_housekeeping: Instant::now(),
            cpu_sample: None,
            lobby: None,
            restart_backup: None,
        }
    }

    /// The boot ID L1's lobby keys on: the run folder name, else the start time.
    fn boot_id(&self) -> String {
        self.child
            .as_ref()
            .map(|child| child.run.clone())
            .or_else(|| self.last_run.clone())
            .and_then(|run| {
                run.file_name()
                    .map(|name| name.to_string_lossy().into_owned())
            })
            .or_else(|| {
                self.shared
                    .lock()
                    .unwrap()
                    .started_unix
                    .map(|unix| unix.to_string())
            })
            .unwrap_or_default()
    }

    /// Tell L1's lobby about this server (best effort, never blocks).
    fn lobby_event(&mut self, event: &'static str) {
        let Some(settings) = self.settings.bridge.clone() else {
            return;
        };
        let boot = self.boot_id();
        if self.lobby.is_none() {
            let (sender, receiver) = mpsc::channel::<(&'static str, String)>();
            let node = self.node().to_string();
            let spawned = thread::Builder::new()
                .name(format!("heimdall-lobby-{node}"))
                .spawn(move || {
                    for (event, boot) in receiver {
                        let result = crate::bridge::BridgeConfig::load(
                            &settings.controller,
                            &settings.operator_token_file,
                        )
                        .and_then(|config| crate::bridge::lifecycle(&config, &node, event, &boot));
                        match result {
                            Ok(_) => println!("event=lobby-{event} boot={boot:?} node={node}"),
                            Err(error) => println!(
                                "event=lobby-{event}-failed boot={boot:?} error={error:?} node={node}"
                            ),
                        }
                    }
                });
            match spawned {
                Ok(_) => self.lobby = Some(sender),
                Err(error) => {
                    self.event(&format!("lobby-unavailable error={error:?}"));
                    return;
                }
            }
        }
        if let Some(lobby) = &self.lobby {
            let _ = lobby.send((event, boot));
        }
    }

    /// Before an announced restart's save: let L1's lobby move players off,
    /// for at most 20 s. Any failure means "nothing to wait for".
    fn drain_players(&mut self) {
        let Some(settings) = self.settings.bridge.clone() else {
            return;
        };
        let started = Instant::now();
        let boot = self.boot_id();
        let node = self.node().to_string();
        let config = match crate::bridge::BridgeConfig::load(
            &settings.controller,
            &settings.operator_token_file,
        ) {
            Ok(config) => config,
            Err(error) => {
                self.event(&format!("lobby-draining-failed error={error:?}"));
                return;
            }
        };
        let drain = match crate::bridge::lifecycle(&config, &node, "draining", &boot) {
            Ok(drain) => drain,
            Err(error) => {
                self.event(&format!("lobby-draining-failed error={error:?}"));
                return;
            }
        };
        if drain.wait_seconds == 0 {
            self.event(&format!(
                "lobby-draining players={} wait_seconds=0",
                drain.players
            ));
            return;
        }
        let deadline = started + Duration::from_secs(drain.wait_seconds);
        let mut done = false;
        while Instant::now() < deadline {
            thread::sleep(
                Duration::from_secs(1).min(deadline.saturating_duration_since(Instant::now())),
            );
            if crate::bridge::drain_done(&config, &node).unwrap_or(false) {
                done = true;
                break;
            }
        }
        self.event(&format!(
            "lobby-draining players={} wait_seconds={} done={done} waited_ms={}",
            drain.players,
            drain.wait_seconds,
            started.elapsed().as_millis()
        ));
    }

    /// Apply the planner's placement to the current process, after every
    /// launch and adoption, and show it on the server's card.
    fn apply_cpu(&mut self) {
        self.cpu_sample = None;
        let Some((placement, sets)) = self.settings.cpu.clone() else {
            return;
        };
        let Some(child) = &self.child else {
            return;
        };
        let result = crate::cpu::windows::apply(child.process.raw(), &placement, &sets);
        let summary = crate::cpu::describe(&placement);
        match &result {
            Ok(applied) => self.event(&format!("cpu-applied plan={applied:?}")),
            Err(error) => self.event(&format!(
                "cpu-apply-failed plan={summary:?} error={error:?}"
            )),
        }
        let status = CpuStatus {
            mode: placement.mode,
            role: placement.role,
            priority: placement.priority,
            cores: placement.cores.clone(),
            threads: placement
                .logical
                .iter()
                .map(|logical| usize::from(logical.group) * 64 + usize::from(logical.index))
                .collect(),
            shared: placement.shared,
            summary,
            applied: result.is_ok(),
            error: result.err(),
        };
        self.update(|current| current.cpu = Some(status));
    }

    /// CPU use since the last sample, percent of the whole PC.
    fn sample_cpu(&mut self) -> Option<f64> {
        let child = self.child.as_ref()?;
        let ticks = crate::cpu::windows::cpu_time(child.process.raw())?;
        let now = Instant::now();
        let previous = self.cpu_sample.replace((ticks, now));
        let (before, then) = previous?;
        let wall = now.duration_since(then).as_nanos() as f64 / 100.0;
        if wall <= 0.0 {
            return None;
        }
        let used = ticks.saturating_sub(before) as f64;
        let percent = used / (wall * self.settings.logical_count.max(1) as f64) * 100.0;
        Some((percent * 10.0).round() / 10.0)
    }

    fn node(&self) -> &str {
        &self.instance.node_id
    }

    fn update(&self, change: impl FnOnce(&mut InstanceStatus)) {
        change(&mut self.shared.lock().unwrap());
        self.board.publish();
    }

    fn set_state(&self, state: State) {
        self.transition(state, |_| {});
    }

    /// Apply `change` and the new state in one published update, so a reader
    /// never sees new counters with a stale state.
    fn transition(&self, state: State, change: impl FnOnce(&mut InstanceStatus)) {
        let node = self.node().to_string();
        let pid = self.child.as_ref().map(|child| child.process.pid());
        self.update(|status| {
            change(status);
            if status.state != state {
                status.state = state;
                status.since_unix = unix_now();
            }
            status.pid = pid;
        });
        match pid {
            Some(pid) => println!("stage={} node={node} pid={pid}", state_name(state)),
            None => println!("stage={} node={node}", state_name(state)),
        }
    }

    fn event(&self, text: &str) {
        println!("event={text} node={}", self.node());
    }

    fn fault(&mut self, reason: String) {
        self.event(&format!("faulted reason={reason:?}"));
        self.want_running = false;
        self.restart_at = None;
        let held = self.reservation.is_some();
        let incident = self.write_incident(&reason);
        if let Some(path) = &incident {
            self.event(&format!("incident file={path:?}"));
        }
        self.transition(State::Faulted, |status| {
            status.last_error = Some(reason);
            status.restart_in_seconds = None;
            status.reservation_held = held;
            status.incident = incident;
        });
    }

    /// Writes `<incidents>/<UTC time>-<node>.md` for the owner. Best effort:
    /// a failure to write it never blocks the fault itself.
    fn write_incident(&self, reason: &str) -> Option<String> {
        let dir = &self.settings.logs.incidents;
        fs::create_dir_all(dir).ok()?;
        let now = unix_now();
        let node = self.node().to_string();
        let path = dir.join(format!("{}-{node}.md", crate::incident::file_stamp(now)));
        let engine_log = lifecycle::newest_log(&self.instance.paths.instance)
            .ok()
            .flatten();
        let status = self.shared.lock().unwrap().clone();
        let text = crate::incident::render(&crate::incident::Facts {
            node: &node,
            reason,
            when_unix: now,
            crashes_total: status.crashes_total,
            crash_window_seconds: self.settings.restart.crash_window_seconds,
            unclean: status.unclean,
            world: &self.instance.world_name,
            instance: &self.instance.paths.instance,
            run: self.last_run.as_deref(),
            engine_log: engine_log.as_deref(),
        });
        fs::write(&path, text).ok()?;
        Some(path.display().to_string())
    }

    /// Every few seconds: cap the current boot's stdout and stderr.
    fn housekeep(&mut self) {
        if Instant::now() < self.next_housekeeping {
            return;
        }
        self.next_housekeeping = Instant::now() + HOUSEKEEPING;
        if let Some(child) = &self.child {
            for name in ["stdout.txt", "stderr.txt"] {
                let path = child.run.join(name);
                if crate::logs::rotate_if_large(
                    &path,
                    self.settings.logs.max_bytes,
                    self.settings.logs.keep,
                )
                .unwrap_or(false)
                {
                    self.event(&format!("log-rotated file={name}"));
                }
            }
        }
    }

    fn run(mut self) {
        match OwnerLock::acquire(&self.instance.paths.instance) {
            Ok(lock) => self.lock = Some(lock),
            Err(error) => {
                self.fault(error);
                // Without the lock nothing may touch this instance.
                while !self.shutdown {
                    self.drain_commands();
                    thread::sleep(POLL);
                }
                return;
            }
        }
        self.recover();
        loop {
            self.drain_commands();
            self.step();
            self.housekeep();
            // A faulted child that is still alive is left running with its
            // reservation held, exactly as if the supervisor had died.
            if self.shutdown && (self.child.is_none() || self.is_faulted() || self.abandoned) {
                break;
            }
            thread::sleep(POLL);
        }
        if self.reservation.is_some() && !self.is_unclean() {
            self.release_reservation();
        }
        self.publish_restart_countdown();
        self.event("worker-exited");
    }

    fn is_faulted(&self) -> bool {
        self.shared.lock().unwrap().state == State::Faulted
    }

    fn is_unclean(&self) -> bool {
        self.shared.lock().unwrap().unclean
    }

    /// On supervisor start: adopt a live child the previous owner left, or
    /// fault on an interrupted run so an operator can acknowledge it.
    fn recover(&mut self) {
        match lifecycle::child_state(&self.instance) {
            Ok(ChildState::Unreserved) => {}
            Ok(ChildState::Live(identity)) => match self.adopt(identity) {
                Ok(()) => {}
                Err(error) => {
                    self.reservation = Some(Reservation::existing(&self.instance.paths.instance));
                    self.update(|status| status.unclean = true);
                    self.fault(format!("cannot adopt the recorded live child: {error}"));
                }
            },
            Ok(ChildState::Absent(pid) | ChildState::Reused(pid)) => {
                self.reservation = Some(Reservation::existing(&self.instance.paths.instance));
                self.update(|status| status.unclean = true);
                self.fault(format!(
                    "interrupted run: recorded child {pid} is gone and the world may be unsaved; \
                     `start` acknowledges and relaunches"
                ));
            }
            Err(error) => {
                if self
                    .instance
                    .paths
                    .instance
                    .join(lifecycle::ACTIVE)
                    .exists()
                {
                    self.reservation = Some(Reservation::existing(&self.instance.paths.instance));
                    self.update(|status| status.unclean = true);
                }
                self.fault(format!("reservation held and unverifiable: {error}"));
            }
        }
    }

    fn adopt(&mut self, identity: crate::process_identity::Identity) -> Result<(), String> {
        let run = lifecycle::reserved_run(&self.instance.paths.instance)?
            .ok_or("the reservation vanished during adoption")?;
        let job_name = lifecycle::recorded_job_name(&self.instance, &run);
        let process = OwnedProcess::adopt(identity.pid, job_name.as_deref())
            .map_err(|error| error.to_string())?;
        if crate::process_identity::of_owned(&process)
            .map_err(|error| error.to_string())?
            .as_ref()
            != Some(&identity)
        {
            return Err("the process changed while it was being adopted".into());
        }
        let engine_log = lifecycle::newest_log(&self.instance.paths.instance)?
            .ok_or("no engine log to supervise the adopted child")?;
        let status = self.api.server()?;
        if !status.is_ready || status.world_name != self.instance.world_name {
            return Err("the adopted child is not ready on the expected world".into());
        }
        let ports = lifecycle::verify_ports(&self.instance, &process)?;
        self.reservation = Some(Reservation::existing(&self.instance.paths.instance));
        let run_name = run
            .file_name()
            .map(|name| name.to_string_lossy().into_owned());
        // The adopted boot keeps the enrollment it was launched with; a new
        // enrollment would make its credential stale.
        let bridge_state = match (
            &self.settings.bridge,
            crate::bridge::path_in(&self.instance.paths.instance).is_file(),
        ) {
            (None, _) => "disabled".to_string(),
            (Some(_), true) => "adopted: existing enrollment kept".to_string(),
            (Some(_), false) => "adopted: this boot has no bridge file".to_string(),
        };
        let in_job = process.in_job().unwrap_or(false);
        self.last_run = Some(run.clone());
        self.child = Some(Child {
            process,
            run,
            prior_logs: Vec::new(),
            phase: self.ready_phase(engine_log),
        });
        self.want_running = true;
        self.ready_since = Some(SystemTime::now());
        let started = self
            .child
            .as_ref()
            .and_then(|child| process_start_unix(&child.process));
        self.update(|status| {
            status.adopted = true;
            status.in_job = in_job;
            status.started_unix = started;
            status.bridge = bridge_state;
            status.reservation_held = true;
            status.run = run_name;
            status.api_owner = Some(owner_name(ports.remote_via_http_sys).into());
        });
        self.event(&format!("adopted pid={}", identity.pid));
        self.apply_cpu();
        self.check_remote_api_exposure();
        self.arm_schedule();
        self.set_state(State::Ready);
        self.lobby_event("ready");
        Ok(())
    }

    fn drain_commands(&mut self) {
        loop {
            match self.commands.try_recv() {
                Ok(Command::Start) => {
                    let faulted = self.shared.lock().unwrap().state == State::Faulted;
                    if faulted && self.child.is_none() && self.lock.is_some() {
                        // The operator acknowledges the fault and the
                        // possibly unsaved world; the crash history resets.
                        self.crashes.reset();
                        self.update(|status| {
                            status.last_error = None;
                            status.incident = None;
                        });
                        self.set_state(State::Exited);
                    }
                    if self.lock.is_some() {
                        self.want_running = true;
                        self.restart_at = None;
                    }
                }
                Ok(Command::Stop) => {
                    self.want_running = false;
                    self.restart_at = None;
                }
                Ok(Command::Restart) => {
                    if self.is_ready() {
                        // Players are on: say it first, then save and restart.
                        let marks = self.settings.restart.announce_seconds.clone();
                        let message = self.settings.restart.announce_message.clone();
                        self.announce_restart(marks, message, "operator");
                    } else if self.child.is_some() {
                        self.restart_requested = true;
                    } else if self.lock.is_some() {
                        self.want_running = true;
                        self.restart_at = None;
                    }
                }
                Ok(Command::AnnouncedRestart {
                    marks,
                    message,
                    reason,
                }) => {
                    self.announce_restart(marks, message, reason);
                }
                Ok(Command::Kill) => {
                    self.want_running = false;
                    self.restart_at = None;
                    if self.child.is_some() {
                        self.event("kill reason=operator");
                        self.kill_and_exit(Exit::Killed);
                    }
                }
                Ok(Command::Shutdown) => {
                    self.want_running = false;
                    self.shutdown = true;
                }
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => {
                    self.want_running = false;
                    self.shutdown = true;
                    break;
                }
            }
        }
        // The legacy `stop` command writes stop.request into the run.
        if let Some(child) = &self.child
            && child.run.join(STOP).is_file()
        {
            self.want_running = false;
        }
    }

    fn step(&mut self) {
        self.collect_restart_backup();
        if self.child.is_some() {
            self.step_child();
        } else {
            self.step_idle();
        }
        self.publish_restart_countdown();
    }

    fn publish_restart_countdown(&self) {
        let pending = self
            .restart_at
            .map(|at| at.saturating_duration_since(Instant::now()).as_secs());
        let crashes = self.crashes.recent();
        let held = self.reservation.is_some();
        let mut status = self.shared.lock().unwrap();
        if status.restart_in_seconds != pending
            || status.crashes_in_window != crashes
            || status.reservation_held != held
        {
            status.restart_in_seconds = pending;
            status.crashes_in_window = crashes;
            status.reservation_held = held;
            drop(status);
            self.board.publish();
        }
    }

    fn step_idle(&mut self) {
        let state = self.shared.lock().unwrap().state;
        if state == State::Faulted || self.lock.is_none() {
            return;
        }
        if !self.want_running || self.shutdown {
            self.restart_at = None;
            if self.reservation.is_some() && !self.is_unclean() {
                self.release_reservation();
            }
            if state != State::Idle && state != State::Exited {
                self.set_state(State::Exited);
            }
            return;
        }
        if self.restart_at.is_some_and(|at| Instant::now() < at) {
            return;
        }
        self.restart_at = None;
        if let Err(exit) = self.launch() {
            self.on_exit(exit);
        }
    }

    /// Reload the spec so a promoted or rolled-back install channel, or a
    /// staged config change, applies to this launch. Identity, ports and the
    /// writable root must not change under a running supervisor.
    fn reload_spec(&mut self) -> Result<(), Exit> {
        let fresh = Instance::load(&self.instance.spec_path)
            .map_err(|error| Exit::Fatal(format!("spec reload failed: {error}")))?;
        let same = fresh.node_id == self.instance.node_id
            && fresh.paths.instance == self.instance.paths.instance
            && fresh.steam_port == self.instance.steam_port
            && fresh.server_port == self.instance.server_port
            && fresh.remote_port == self.instance.remote_port;
        if !same {
            return Err(Exit::Fatal(
                "the spec changed node, ports or writable root; restart the supervisor".into(),
            ));
        }
        if fresh.source_install != self.instance.source_install {
            self.event(&format!(
                "install-switched from={:?} to={:?} build={}",
                display(&self.instance.source_install),
                display(&fresh.source_install),
                fresh.build.as_deref().unwrap_or("unknown")
            ));
        }
        self.api = NativeApi::new(fresh.remote_port, &fresh.remote_key).map_err(Exit::Fatal)?;
        let install = display(&fresh.source_install);
        let runtime = fresh
            .runtime_root
            .as_ref()
            .map(|_| display(&fresh.paths.install));
        let build = fresh.build.clone();
        self.instance = fresh;
        if let Some(root) = self.instance.runtime_root.clone() {
            let runtime = self.instance.paths.install.clone();
            crate::channel::touch_runtime(&runtime);
            match crate::channel::prune_runtimes(&root, &runtime, 2) {
                Ok(removed) if !removed.is_empty() => {
                    self.event(&format!("pruned-runtimes count={}", removed.len()));
                }
                Ok(_) => {}
                Err(error) => self.event(&format!("runtime-prune-skipped error={error:?}")),
            }
        }
        self.update(|status| {
            status.install = install;
            status.runtime = runtime;
            status.build = build;
        });
        Ok(())
    }

    fn launch(&mut self) -> Result<(), Exit> {
        self.reload_spec()?;
        let run_name = lifecycle::new_run_name().map_err(Exit::Fatal)?;
        let instance_root = self.instance.paths.instance.clone();
        let run = instance_root.join(&run_name);
        fs::create_dir(&run)
            .map_err(|error| Exit::Crash(format!("cannot create the run directory: {error}")))?;
        let _ = fsutil::sync_dir(&instance_root);
        match &self.reservation {
            Some(reservation) => reservation.repoint(&run_name).map_err(Exit::Fatal)?,
            None => {
                self.reservation =
                    Some(Reservation::create(&instance_root, &run_name).map_err(Exit::Fatal)?);
            }
        }
        match fsutil::prune_runs(&instance_root, self.settings.retention, &[&run]) {
            Ok(removed) if !removed.is_empty() => {
                self.event(&format!("pruned-runs count={}", removed.len()));
            }
            Ok(_) => {}
            Err(error) => self.event(&format!("retention-skipped error={error:?}")),
        }
        self.update(|status| {
            status.run = Some(run_name.clone());
            status.reservation_held = true;
            status.adopted = false;
            status.sim_clock = None;
            status.sim_speed = None;
            status.cpu_percent = None;
            status.frames = None;
            status.api_owner = None;
            status.watchdog = "starting".into();
        });
        let bridge_file = self.enroll();
        // After enrolling (the Controller then knows a new server) and before
        // the child exists: its files can take the owner's distances.
        self.apply_distance();
        // L9-01 #12: an instance with only third-party plugins is staged too
        // (it needs no plugin_dir; only Heimdall's own DLLs come from there).
        let plugins = &self.settings.plugins;
        let staged = match &self.settings.plugin_dir {
            source if !plugins.enabled.is_empty() || !plugins.extra.is_empty() => {
                let source = source.clone().unwrap_or_default();
                match crate::plugins::stage(
                    plugins,
                    &source,
                    &self.instance.paths.instance,
                    &self.instance.paths.install,
                    &run,
                    &self.instance.node_id,
                ) {
                    Ok(staged) => Some(staged),
                    Err(error) => {
                        // Never start a server silently without the plugins
                        // the operator enabled.
                        self.remove_bridge();
                        return Err(Exit::Crash(format!("plugin staging failed: {error}")));
                    }
                }
            }
            _ => None,
        };
        let loaded: Vec<String> = self
            .settings
            .plugins
            .enabled
            .iter()
            .filter(|_| staged.is_some())
            .map(|plugin| plugin.name().to_string())
            .collect();
        self.update(|status| status.plugins = loaded);
        let options = lifecycle::LaunchOptions {
            bridge_file: bridge_file.as_deref(),
            named_job: true,
            plugins: staged.as_ref(),
        };
        let launched = match lifecycle::launch(&self.instance, &run, &options) {
            Ok(launched) => launched,
            Err(error) => {
                self.remove_bridge();
                return Err(match error {
                    LaunchError::Refused(error) => Exit::Crash(error),
                    LaunchError::Stopped(error) => {
                        self.update(|status| status.unclean = true);
                        Exit::Fatal(error)
                    }
                    LaunchError::Uncertain(error) => {
                        self.update(|status| status.unclean = true);
                        Exit::Fatal(format!("{error}; reservation retained"))
                    }
                });
            }
        };
        let in_job = launched.process.in_job().unwrap_or(false);
        self.last_run = Some(launched.run.clone());
        self.child = Some(Child {
            process: launched.process,
            run: launched.run,
            prior_logs: launched.prior_logs,
            phase: Phase::Loading {
                deadline: Instant::now()
                    + Duration::from_secs(self.settings.timeouts.ready_seconds),
            },
        });
        let started = self
            .child
            .as_ref()
            .and_then(|child| process_start_unix(&child.process));
        self.update(|status| {
            status.launches += 1;
            status.in_job = in_job;
            status.started_unix = started;
            // Until a verified save and clean stop, the world may hold
            // unsaved state.
            status.unclean = true;
        });
        self.apply_cpu();
        self.set_state(State::Started);
        Ok(())
    }

    /// L4-27: write the owner's view and sync distance (Controller,
    /// `GET /v1/world/distance?node=`) into this server's cfg and world before
    /// it starts. Never holds a start: without a Controller, an answer or a
    /// saved value, the files stay as they are and the server starts with
    /// its own values.
    fn apply_distance(&mut self) {
        let Some(settings) = self.settings.bridge.clone() else {
            return;
        };
        let node = self.instance.node_id.clone();
        let fetched =
            crate::bridge::BridgeConfig::load(&settings.controller, &settings.operator_token_file)
                .and_then(|config| {
                    let found = crate::bridge::distance_settings(&config, &node)?;
                    Ok((config, found))
                });
        let (config, status) = match fetched {
            Err(error) => (
                None,
                DistanceStatus {
                    outcome: "skipped".into(),
                    view_distance: None,
                    sync_distance: None,
                    source: "unknown".into(),
                    files: Vec::new(),
                    detail: format!(
                        "no answer from the Controller ({error}); the files were left as they were"
                    ),
                    at_unix: unix_now(),
                },
            ),
            Ok((config, None)) => (
                Some(config),
                DistanceStatus {
                    outcome: "kept".into(),
                    view_distance: None,
                    sync_distance: None,
                    source: "server-cfg".into(),
                    files: Vec::new(),
                    detail: "nothing saved in Heimdall: the server keeps its own values".into(),
                    at_unix: unix_now(),
                },
            ),
            Ok((config, Some((value, source)))) => {
                let done = crate::distance::apply(
                    &self.instance.paths.configuration,
                    &self.instance.world,
                    value,
                );
                (
                    Some(config),
                    DistanceStatus {
                        outcome: done.outcome.into(),
                        view_distance: Some(value.view),
                        sync_distance: Some(value.sync),
                        source,
                        files: done.written,
                        detail: done.problems.join("; "),
                        at_unix: unix_now(),
                    },
                )
            }
        };
        self.event(&format!(
            "distance-{} view={} sync={} source={} files={:?} detail={:?}",
            status.outcome,
            status.view_distance.map_or("-".into(), |v| v.to_string()),
            status.sync_distance.map_or("-".into(), |v| v.to_string()),
            status.source,
            status.files.join(","),
            status.detail
        ));
        if let Some(config) = config {
            let report = serde_json::json!({
                "outcome": status.outcome, "viewDistance": status.view_distance,
                "syncDistance": status.sync_distance, "source": status.source,
                "files": status.files, "detail": status.detail.chars().take(500).collect::<String>(),
            });
            if let Err(error) = crate::bridge::report_distance(&config, &node, &report) {
                self.event(&format!("distance-report-failed error={error:?}"));
            }
        }
        self.update(|current| current.distance = Some(status));
    }

    /// Mint a boot session and enroll it. Fails closed: any error leaves the
    /// boot without a bridge file and publishes why.
    fn enroll(&mut self) -> Option<PathBuf> {
        let settings = self.settings.bridge.clone()?;
        let result = (|| {
            let config = crate::bridge::BridgeConfig::load(
                &settings.controller,
                &settings.operator_token_file,
            )?;
            let world = crate::bridge::world_id(
                self.settings.world_id.as_deref(),
                &self.instance.node_id,
                &self.instance.world_name,
            )?;
            // L1-17: the address players type to join this server.
            let join = settings.join_address(self.instance.server_port);
            let source = if settings.public_host_guessed {
                "lan"
            } else {
                "public_host"
            };
            let file = crate::bridge::enroll(
                &config,
                &self.instance.node_id,
                &world,
                Some((&join, source)),
            )?;
            let path = crate::bridge::write(&self.instance.paths.instance, &file)?;
            Ok::<_, String>((path, file.session))
        })();
        match result {
            Ok((path, session)) => {
                self.event(&format!("bridge-enrolled session={session}"));
                // L1-17: the join address, with a warning when it is only
                // the LAN guess (separate fields: `bridge` keeps its format).
                let join = settings.join_address(self.instance.server_port);
                let warning = settings.public_host_guessed.then(|| {
                    format!(
                        "{join} is this PC's LAN address: set public_host in supervisor.toml (or Start-Heimdall.ps1 -PublicHost) so remote players can be sent home"
                    )
                });
                self.update(|status| {
                    status.bridge = format!("enrolled session={session}");
                    status.join_address = Some(join);
                    status.join_warning = warning;
                });
                Some(path)
            }
            Err(reason) => {
                self.event(&format!("bridge-unavailable reason={reason:?}"));
                self.update(|status| status.bridge = format!("unavailable: {reason}"));
                None
            }
        }
    }

    /// Delete a finished boot's bridge file.
    /// The boot has ended: revoke its credential at the Controller (it gets
    /// 401 at once, durably), then delete the file. A failed revocation is
    /// reported but never keeps the file.
    fn remove_bridge(&self) {
        let Some(settings) = &self.settings.bridge else {
            return;
        };
        let revoked = crate::bridge::read(&self.instance.paths.instance).map(|file| {
            crate::bridge::BridgeConfig::load(&settings.controller, &settings.operator_token_file)
                .and_then(|config| crate::bridge::revoke(&config, &file.node, &file.session))
                .map(|already| (file.session, already))
        });
        let revocation = match revoked {
            None => String::new(),
            Some(Ok((session, already))) => {
                self.event(&format!(
                    "bridge-revoked session={session} already={already}"
                ));
                "revoked; ".to_string()
            }
            Some(Err(error)) => {
                self.event(&format!("bridge-revoke-failed error={error:?}"));
                format!("revoke failed ({error}); ")
            }
        };
        match crate::bridge::remove(&self.instance.paths.instance) {
            Ok(true) => {
                self.event("bridge-removed");
                self.update(|status| status.bridge = format!("{revocation}removed"));
            }
            Ok(false) => {}
            Err(error) => {
                self.event(&format!("bridge-remove-failed error={error:?}"));
                self.update(|status| {
                    status.bridge = format!("removal failed: {error}");
                });
            }
        }
    }

    fn ready_phase(&self, engine_log: PathBuf) -> Phase {
        let interval = Duration::from_secs(self.settings.watchdog.interval_seconds);
        let now = Instant::now();
        Phase::Ready {
            engine_log,
            monitor: TickMonitor::new(
                Duration::from_secs(self.settings.watchdog.tick_timeout_seconds),
                now,
            ),
            next_sample: now + interval,
            hung_reported: false,
            scheduled: None,
        }
    }

    fn arm_schedule(&mut self) {
        let Some(schedule) = &self.settings.schedule else {
            return;
        };
        let now = SystemTime::now();
        let next = schedule.next_after(now, self.ready_since.unwrap_or(now));
        let countdown = Countdown::new(schedule.countdown_seconds.clone());
        if let Some(Child {
            phase: Phase::Ready { scheduled, .. },
            ..
        }) = &mut self.child
        {
            *scheduled = next.map(|at| Scheduled {
                at,
                countdown,
                message: schedule.message.clone(),
                reason: "schedule",
                backup_started: false,
            });
        }
        let unix = next.and_then(|at| at.duration_since(UNIX_EPOCH).ok().map(|d| d.as_secs()));
        self.update(|status| status.next_scheduled_restart_unix = unix);
    }

    fn step_child(&mut self) {
        let exited = {
            let child = self.child.as_ref().unwrap();
            child.process.try_wait()
        };
        if self.is_faulted() {
            // Supervision is held: only observe the child until it exits.
            if let Ok(Some(code)) = exited {
                if self.child.take().is_some() {
                    self.remove_bridge();
                }
                self.update(|status| {
                    status.pid = None;
                    status.last_exit = Some(format!("exit {code:#x} while faulted"));
                });
                self.event(&format!("faulted-child-exited exit={code:#x}"));
            }
            return;
        }
        match exited {
            Ok(Some(code)) => {
                self.child = None;
                self.on_exit(Exit::Crash(format!("unexpected exit {code:#x}")));
                return;
            }
            Ok(None) => {}
            Err(error) => {
                self.fault(format!("cannot read the child state: {error}"));
                return;
            }
        }
        let loading = matches!(self.child.as_ref().unwrap().phase, Phase::Loading { .. });
        if loading {
            self.step_loading();
        } else {
            self.step_ready();
        }
    }

    fn step_loading(&mut self) {
        let child = self.child.as_ref().unwrap();
        let Phase::Loading { deadline } = child.phase else {
            unreachable!()
        };
        if Instant::now() >= deadline {
            self.kill_and_exit(Exit::Crash(format!(
                "the world did not become ready within {} s",
                self.settings.timeouts.ready_seconds
            )));
            return;
        }
        let progress = lifecycle::poll_ready(
            &self.instance,
            &child.process,
            &mut self.api,
            &child.prior_logs,
        );
        let engine_log = match progress {
            Ok(Readiness::Pending) => {
                if self.shared.lock().unwrap().state == State::Started
                    && self.has_new_log(&child.prior_logs)
                {
                    self.set_state(State::Loading);
                }
                return;
            }
            Ok(Readiness::Ready(log)) => log,
            Err(error) if error.contains("exited unexpectedly") => return,
            Err(error) => {
                self.kill_and_exit(Exit::Fatal(error));
                return;
            }
        };
        let process = &self.child.as_ref().unwrap().process;
        let ports = match lifecycle::verify_ports(&self.instance, process) {
            Ok(ports) => ports,
            Err(error) => {
                self.kill_and_exit(Exit::Fatal(error));
                return;
            }
        };
        let phase = self.ready_phase(engine_log);
        self.child.as_mut().unwrap().phase = phase;
        self.ready_since = Some(SystemTime::now());
        self.update(|status| {
            status.api_owner = Some(owner_name(ports.remote_via_http_sys).into());
            status.watchdog = "healthy".into();
            status.last_error = None;
        });
        self.check_remote_api_exposure();
        self.arm_schedule();
        self.set_state(State::Ready);
        self.lobby_event("ready");
    }

    /// Keen's Remote API must answer only on this PC. It is HMAC-authenticated,
    /// so an exposed API is not an open door, but it is not what Heimdall
    /// configured (`RemoteApiIP = 127.0.0.1`): say so on the server's card.
    fn check_remote_api_exposure(&mut self) {
        use crate::ports::OffLoopback;
        let address = crate::ports::local_network_address();
        match crate::ports::probe_off_loopback(self.instance.remote_port, address) {
            OffLoopback::NoAddress => self.event("remote-api-probe skipped=no-network-address"),
            OffLoopback::Closed(_) => self.event("remote-api-probe result=loopback-only"),
            OffLoopback::Answered { address, status } => {
                self.event(&format!(
                    "remote-api-exposed address={address} port={} status={status}",
                    self.instance.remote_port
                ));
                let text = format!(
                    "Keen's Remote API answers on {address}:{} (HTTP {status}), not only on this PC. \r
                     Check RemoteApiIP in the server's .cfg is 127.0.0.1, and block that port in Windows Firewall.",
                    self.instance.remote_port
                );
                self.update(|status| status.last_error = Some(text));
            }
        }
    }

    fn has_new_log(&self, prior: &[PathBuf]) -> bool {
        fs::read_dir(&self.instance.paths.instance)
            .map(|entries| {
                entries.flatten().any(|entry| {
                    let name = entry.file_name();
                    let name = name.to_string_lossy();
                    name.starts_with("SpaceEngineersDedicated_")
                        && name.ends_with(".log")
                        && !prior.contains(&entry.path())
                })
            })
            .unwrap_or(false)
    }

    fn step_ready(&mut self) {
        if !self.want_running || self.shutdown {
            match self.save_and_stop() {
                Ok(()) => self.on_exit(Exit::Clean),
                Err(exit) => self.on_exit(exit),
            }
            return;
        }
        if self.restart_requested {
            self.restart_requested = false;
            self.event("restart reason=operator");
            self.clean_restart();
            return;
        }
        if self.step_schedule() {
            return;
        }
        self.step_watchdog();
    }

    /// §4: start the pre-restart backup on its own thread, so neither a slow
    /// Controller nor a long backup can hold this worker or delay the
    /// restart. `left` is the time until the restart.
    fn start_restart_backup(&mut self, left: Duration) {
        let wait = left.as_secs().min(crate::bridge::MAX_RESTART_BACKUP_WAIT);
        let node = self.node().to_string();
        let config = self.settings.bridge.clone().map(|settings| {
            crate::bridge::BridgeConfig::load(&settings.controller, &settings.operator_token_file)
        });
        let (sender, receiver) = mpsc::channel();
        self.restart_backup = Some(receiver);
        self.event(&format!("restart-backup-started wait={wait}"));
        let spawned = thread::Builder::new()
            .name(format!("restart-backup-{node}"))
            .spawn(move || {
                let outcome = match config {
                    None => crate::bridge::restart_backup(None, &node, wait),
                    Some(Ok(config)) => crate::bridge::restart_backup(Some(&config), &node, wait),
                    Some(Err(error)) => crate::bridge::RestartBackup {
                        outcome: "error",
                        job: None,
                        detail: format!("bridge: {error}"),
                    },
                };
                let _ = sender.send(outcome);
            });
        if spawned.is_err() {
            self.restart_backup = None;
            self.record_restart_backup(crate::bridge::RestartBackup {
                outcome: "error",
                job: None,
                detail: "cannot start the backup thread".into(),
            });
        }
    }

    /// Log and show a pre-restart backup's outcome once it has arrived.
    fn collect_restart_backup(&mut self) {
        let Some(receiver) = &self.restart_backup else {
            return;
        };
        match receiver.try_recv() {
            Ok(outcome) => {
                self.restart_backup = None;
                self.record_restart_backup(outcome);
            }
            Err(mpsc::TryRecvError::Empty) => {}
            Err(mpsc::TryRecvError::Disconnected) => {
                self.restart_backup = None;
                self.record_restart_backup(crate::bridge::RestartBackup {
                    outcome: "error",
                    job: None,
                    detail: "the backup thread ended without an answer".into(),
                });
            }
        }
    }

    fn record_restart_backup(&mut self, backup: crate::bridge::RestartBackup) {
        let line = format!(
            "restart-backup outcome={} job={} detail={:?}",
            backup.outcome,
            backup.job.as_deref().unwrap_or("-"),
            backup.detail
        );
        let at_unix = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        self.update(|status| {
            status.last_restart_backup = Some(RestartBackupStatus {
                outcome: backup.outcome.to_string(),
                job: backup.job.clone(),
                detail: backup.detail.clone(),
                at_unix,
            })
        });
        // Status first, then the log line: a reader that sees the line finds
        // the status already set.
        self.event(&line);
    }

    /// Countdown announcements and the scheduled restart itself. Returns true
    /// when the restart ran.
    fn step_schedule(&mut self) -> bool {
        let now = SystemTime::now();
        let (due, mark, message, reason, backup) = {
            let Some(Child {
                phase:
                    Phase::Ready {
                        scheduled: Some(scheduled),
                        ..
                    },
                ..
            }) = &mut self.child
            else {
                return false;
            };
            let remaining = scheduled.at.duration_since(now).unwrap_or(Duration::ZERO);
            let step = scheduled.countdown.step(remaining);
            if let Some(remaining) = step.remaining {
                // A late tick: what players are told stays true.
                scheduled.at = now + remaining;
            }
            // §4: a scheduled restart backs up while its countdown runs. It
            // starts at the countdown's first step (or at the restart, with
            // no countdown) and waits at most the time that is left.
            let backup = (scheduled.reason == "schedule"
                && !scheduled.backup_started
                && (step.announce.is_some() || step.restart))
                .then(|| {
                    scheduled.backup_started = true;
                    scheduled.at.duration_since(now).unwrap_or(Duration::ZERO)
                });
            (
                step.restart,
                step.announce,
                scheduled.message.clone(),
                scheduled.reason,
                backup,
            )
        };
        if let Some(left) = backup {
            self.start_restart_backup(left);
        }
        if let Some(mark) = mark.filter(|_| !due) {
            let text = message.replace("{time}", &policy::describe(mark));
            match self.api.chat(&text) {
                Ok(()) => self.event(&format!("announced remaining={mark}")),
                Err(error) => self.event(&format!("announce-failed error={error:?}")),
            }
            self.update(|status| status.last_announcement = Some(text));
        }
        if due {
            self.event(&format!("restart reason={reason}"));
            self.drain_players();
            self.clean_restart();
            return true;
        }
        false
    }

    fn is_ready(&self) -> bool {
        matches!(
            self.child,
            Some(Child {
                phase: Phase::Ready { .. },
                ..
            })
        )
    }

    /// An announced restart now (operator, vote or rolling update): the
    /// countdown is said in chat, then the world is saved and the server
    /// restarted. A restart already armed sooner is kept.
    fn announce_restart(&mut self, marks: Vec<u64>, message: String, reason: &'static str) {
        let marks = if marks.is_empty() {
            vec![policy::LAST_CALL_SECONDS]
        } else {
            marks
        };
        let longest = marks.iter().copied().max().unwrap_or(0);
        let countdown = Countdown::new(marks);
        let at = SystemTime::now() + Duration::from_secs(longest);
        if let Some(Child {
            phase: Phase::Ready { scheduled, .. },
            ..
        }) = &mut self.child
        {
            if let Some(existing) = scheduled.as_ref()
                && existing.at <= at
            {
                let kept = existing.reason;
                self.event(&format!(
                    "{reason}-restart-merged into={kept} (already armed sooner)"
                ));
                return;
            }
            *scheduled = Some(Scheduled {
                at,
                countdown,
                message,
                reason,
                // Operator, vote and update restarts never back up first (§4).
                backup_started: false,
            });
            let unix = at.duration_since(UNIX_EPOCH).ok().map(|d| d.as_secs());
            self.update(|status| status.next_scheduled_restart_unix = unix);
            self.event(&format!("{reason}-restart-armed in_seconds={longest}"));
        } else {
            self.event(&format!("{reason}-restart-ignored reason=not-ready"));
        }
    }

    fn step_watchdog(&mut self) {
        let mode = self.settings.watchdog.mode;
        if mode == WatchdogMode::Off {
            return;
        }
        let now = Instant::now();
        {
            let Some(Child {
                phase: Phase::Ready { next_sample, .. },
                ..
            }) = &self.child
            else {
                return;
            };
            if now < *next_sample {
                return;
            }
        }
        let sample = self.api.server().ok();
        let interval = Duration::from_secs(self.settings.watchdog.interval_seconds);
        let (verdict, first_hang) = {
            let Some(Child {
                phase:
                    Phase::Ready {
                        monitor,
                        next_sample,
                        hung_reported,
                        ..
                    },
                ..
            }) = &mut self.child
            else {
                return;
            };
            *next_sample = now + interval;
            let verdict = monitor.observe(now, sample.as_ref().map(|server| server.total_time));
            let first = matches!(verdict, Liveness::Hung { .. }) && !*hung_reported;
            match verdict {
                Liveness::Hung { .. } => *hung_reported = true,
                Liveness::Healthy => *hung_reported = false,
                Liveness::Lagging { .. } => {}
            }
            (verdict, first)
        };
        let text = match &verdict {
            Liveness::Healthy => "healthy".to_string(),
            Liveness::Lagging { for_seconds } => format!("lagging {for_seconds} s"),
            Liveness::Hung { reason } => format!("hung: {reason}"),
        };
        let clock = sample.as_ref().and_then(|server| server.total_time);
        let speed = sample.as_ref().and_then(|server| server.sim_speed);
        let cpu_percent = self.sample_cpu();
        let frames = self
            .child
            .as_ref()
            .and_then(|child| last_frames(&child.run.join(crate::plugins::FRAMES)));
        self.update(|status| {
            status.watchdog = text.clone();
            if cpu_percent.is_some() {
                status.cpu_percent = cpu_percent;
            }
            if frames.is_some() {
                status.frames = frames;
            }
            if sample.is_some() {
                status.sim_clock = clock;
                status.sim_speed = speed;
            }
        });
        if let Liveness::Hung { reason } = verdict {
            if first_hang {
                self.event(&format!("watchdog-hang mode={mode:?} reason={reason:?}"));
            }
            if mode == WatchdogMode::Restart {
                // A hung game thread cannot save; terminate the job.
                self.kill_and_exit(Exit::Crash(format!("watchdog: {reason}")));
            }
        }
    }

    /// Operator or scheduled restart: verified save and stop, then relaunch
    /// at once. Not counted as a crash.
    fn clean_restart(&mut self) {
        match self.save_and_stop() {
            Ok(()) => {
                self.on_exit(Exit::Clean);
                self.want_running = true;
                self.restart_at = None;
            }
            Err(exit) => self.on_exit(exit),
        }
    }

    fn save_and_stop(&mut self) -> Result<(), Exit> {
        let timeouts = self.settings.timeouts.clone();
        let checkpoint = self.instance.world.join("Sandbox.sbc");
        let (engine_log, run) = match &self.child.as_ref().unwrap().phase {
            Phase::Ready { engine_log, .. } => {
                (engine_log.clone(), self.child.as_ref().unwrap().run.clone())
            }
            Phase::Loading { .. } => unreachable!("stop is only taken from ready"),
        };
        let ready = self
            .api
            .server()
            .is_ok_and(|status| status.is_ready && status.world_name == self.instance.world_name);
        if !ready {
            return Err(self.hold_running(
                "the native server is not ready on the verified world; stop held".into(),
            ));
        }
        self.set_state(State::Saving);
        let process = &self.child.as_ref().unwrap().process;
        let saved = lifecycle::save(
            &checkpoint,
            &engine_log,
            &mut self.api,
            process,
            Duration::from_secs(timeouts.save_seconds),
        );
        let evidence = match saved {
            Ok(evidence) => evidence,
            Err(error) => {
                if process.try_wait().ok().flatten().is_some() {
                    self.child = None;
                    return Err(Exit::Crash(format!("exited during save: {error}")));
                }
                // Not proven on disk: never stop a world on an unproven save.
                return Err(self.hold_running(error));
            }
        };
        self.event(&format!(
            "saved waited_ms={} sector_bytes={} checkpoint_bytes={}",
            evidence.waited_ms, evidence.sector_bytes, evidence.checkpoint_bytes
        ));
        self.set_state(State::Stopping);
        let process = &self.child.as_ref().unwrap().process;
        let result = lifecycle::shutdown(
            &mut self.api,
            process,
            &engine_log,
            &run,
            Duration::from_secs(timeouts.stop_seconds),
        );
        let gone = process.try_wait().ok().flatten().is_some();
        match result {
            Ok(()) => {
                self.child = None;
                self.update(|status| status.unclean = false);
                Ok(())
            }
            Err(error) if gone => {
                self.child = None;
                // Saved, but the exit was not the verified clean shutdown.
                Err(Exit::Fatal(format!(
                    "{error}; the world was saved before exit"
                )))
            }
            Err(error) => Err(Exit::Fatal(format!(
                "{error}; the saved world is still running and supervision is held"
            ))),
        }
    }

    /// A refused or failed save leaves the world running and ready; the
    /// operation is reported and not retried automatically.
    fn hold_running(&mut self, error: String) -> Exit {
        self.event(&format!("stop-held error={error:?}"));
        if self.shutdown {
            // Supervisor shutdown cannot save this world: leave it running
            // with its reservation held, as if the supervisor had died.
            self.abandoned = true;
            self.update(|status| status.last_error = Some(error.clone()));
            return Exit::Clean;
        }
        self.want_running = true;
        self.restart_requested = false;
        self.arm_schedule();
        // One update, so a reader never sees the error with a stale state.
        self.transition(State::Ready, |status| status.last_error = Some(error));
        Exit::Clean
    }

    fn kill_and_exit(&mut self, exit: Exit) {
        if let Some(child) = self.child.take() {
            match child.process.kill() {
                Ok(code) => self.event(&format!(
                    "terminated pid={} exit={code:#x}",
                    child.process.pid()
                )),
                Err(error) => {
                    self.child = Some(child);
                    self.fault(format!("cannot terminate the child: {error}"));
                    return;
                }
            }
        }
        self.on_exit(exit);
    }

    fn on_exit(&mut self, exit: Exit) {
        if self.child.is_some() {
            // A held stop leaves the child running in Ready.
            if let Exit::Fatal(reason) = exit {
                self.fault(reason);
            }
            return;
        }
        self.ready_since = None;
        // L1's lobby: a crash (unexpected exit, watchdog kill, load timeout)
        // or a planned stop that is not followed by a restart.
        let planned_stop =
            matches!(exit, Exit::Clean | Exit::Killed) && (!self.want_running || self.shutdown);
        if matches!(exit, Exit::Crash(_)) {
            self.lobby_event("crashed");
        } else if planned_stop {
            self.lobby_event("down");
        }
        if self.last_run.take().is_some() {
            self.remove_bridge();
        }
        let gone = |status: &mut InstanceStatus, last_exit: &str| {
            status.started_unix = None;
            status.watchdog = "idle".into();
            status.next_scheduled_restart_unix = None;
            status.last_exit = Some(last_exit.to_string());
        };
        match exit {
            Exit::Clean => {
                // A verified clean stop that is not followed by a restart
                // releases the reservation before `exited` is published.
                if !self.want_running || self.shutdown {
                    self.release_reservation();
                }
                self.transition(State::Exited, |status| gone(status, "clean"));
            }
            Exit::Fatal(reason) => {
                self.update(|status| gone(status, &reason));
                self.fault(reason);
            }
            Exit::Killed => self.transition(State::Exited, |status| {
                gone(status, "killed by operator");
                status.unclean = true;
            }),
            Exit::Crash(reason) => {
                self.event(&format!("crash reason={reason:?}"));
                let retry = self.settings.restart.on_crash && self.want_running;
                let decision = retry.then(|| self.crashes.record(Instant::now()));
                if let Some(CrashDecision::RetryAfter(delay)) = decision {
                    self.restart_at = Some(Instant::now() + delay);
                    self.event(&format!("restart-scheduled in_seconds={}", delay.as_secs()));
                }
                if !retry {
                    self.want_running = false;
                }
                let crashes = self.crashes.recent();
                let pending = self
                    .restart_at
                    .map(|at| at.saturating_duration_since(Instant::now()).as_secs());
                let record = |status: &mut InstanceStatus| {
                    gone(status, &reason);
                    status.crashes_total += 1;
                    status.crashes_in_window = crashes;
                    status.unclean = true;
                    status.restart_in_seconds = pending;
                };
                match decision {
                    Some(CrashDecision::Fault { crashes }) => {
                        self.update(record);
                        self.fault(format!(
                            "crash loop: {crashes} crashes within {} s; last: {reason}",
                            self.settings.restart.crash_window_seconds
                        ));
                    }
                    _ => self.transition(State::Exited, record),
                }
            }
        }
    }

    fn release_reservation(&mut self) {
        if let Some(reservation) = self.reservation.take() {
            match reservation.release() {
                Ok(()) => self.update(|status| status.reservation_held = false),
                Err(error) => {
                    self.reservation = Some(Reservation::existing(&self.instance.paths.instance));
                    self.update(|status| status.last_error = Some(error));
                }
            }
        }
    }
}

/// Process creation time as UNIX seconds (FILETIME is 100 ns since 1601).
fn process_start_unix(process: &OwnedProcess) -> Option<u64> {
    let identity = crate::process_identity::of_owned(process).ok()??;
    (identity.creation_time / 10_000_000).checked_sub(11_644_473_600)
}

fn display(path: &Path) -> String {
    let text = path.display().to_string();
    text.strip_prefix(r"\\?\")
        .map(str::to_string)
        .unwrap_or(text)
}

fn owner_name(http_sys: bool) -> &'static str {
    if http_sys { "http.sys" } else { "child" }
}

fn state_name(state: State) -> &'static str {
    match state {
        State::Idle => "idle",
        State::Started => "started",
        State::Loading => "loading",
        State::Ready => "ready",
        State::Saving => "saving",
        State::Stopping => "stopping",
        State::Exited => "exited",
        State::Faulted => "faulted",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_the_last_complete_frame_window() {
        let path =
            std::env::temp_dir().join(format!("heimdall-frames-{}.ndjson", std::process::id()));
        let line = |p95: f64| {
            format!(
                "{{\"unixMs\":1,\"frames\":600,\"p50Ms\":16.67,\"p95Ms\":{p95},\"p99Ms\":20.5,\"maxMs\":40,\"over50\":0}}\n"
            )
        };
        // A torn last line (the plugin writing as we read) is skipped.
        fs::write(&path, line(17.0) + &line(18.25) + "{\"unixMs\":2,\"fra").unwrap();
        let stats = last_frames(&path).unwrap();
        assert_eq!(stats.p95_ms, 18.25);
        assert_eq!(stats.frames, 600);
        // The status shows it in snake_case, like its other fields.
        assert_eq!(serde_json::to_value(&stats).unwrap()["p95_ms"], 18.25);
        fs::write(&path, "x".repeat(10_000) + "\n" + &line(19.0)).unwrap();
        assert_eq!(
            last_frames(&path).unwrap().p95_ms,
            19.0,
            "only the tail is read"
        );
        let _ = fs::remove_file(&path);
        assert!(last_frames(&path).is_none());
    }

    #[test]
    fn compares_tokens_in_constant_time_shape() {
        assert!(constant_time_eq(b"abc", b"abc"));
        assert!(!constant_time_eq(b"abc", b"abd"));
        assert!(!constant_time_eq(b"abc", b"abcd"));
        assert_eq!(random_token().unwrap().len(), 64);
        assert_ne!(random_token().unwrap(), random_token().unwrap());
    }

    #[test]
    fn rejects_unauthorized_and_malformed_requests() {
        let board = Board {
            path: std::env::temp_dir().join("heimdall-board-unused.json"),
            entries: Vec::new(),
            write: Mutex::new(()),
        };
        let hub = Arc::new(crate::operator::Hub {
            senders: BTreeMap::new(),
            board: Arc::new(board),
            roll: Mutex::new(crate::operator::RollStatus::default()),
            update_config: None,
            channels: Vec::new(),
            cpu_plan: serde_json::Value::Null,
            node_timeout: Duration::from_secs(1),
        });
        let (reply, _) = handle("not json", "t", &hub);
        assert!(reply.contains("malformed"));
        let (reply, _) = handle(r#"{"token":"x","op":"status"}"#, "t", &hub);
        assert!(reply.contains("unauthorized"));
        let (reply, _) = handle(r#"{"token":"t","op":"stop"}"#, "t", &hub);
        assert!(reply.contains("needs a node"));
        let (reply, _) = handle(r#"{"token":"t","op":"roll"}"#, "t", &hub);
        assert!(reply.contains("needs an install"));
        let (reply, op) = handle(r#"{"token":"t","op":"shutdown"}"#, "t", &hub);
        assert!(reply.contains("\"ok\":true") && op == Some(Op::Shutdown));
    }
}
