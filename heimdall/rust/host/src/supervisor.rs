//! Per-instance lifecycle primitives and the single-run `run` command.
//!
//! The reservation marker `heimdall-supervisor.active` names the current run
//! directory. It is held while a world may be live or unsaved and is cleared
//! only after a verified save and clean exit. A crash or ambiguous stop leaves
//! it held. The owner lock `heimdall-supervisor.lock` is a file opened with no
//! sharing for as long as a supervisor owns the instance; Windows releases it
//! when that process dies, which is how a successor knows it may adopt.

use crate::fsutil::{self, RUN_PREFIX};
use crate::job::OwnedProcess;
use crate::native_api::NativeApi;
use crate::ports::{PortOwnership, Ports};
use crate::spec::Instance;
use sha1::{Digest, Sha1};
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::thread;
use std::time::{Duration, Instant, SystemTime};

pub const ACTIVE: &str = "heimdall-supervisor.active";
pub const OWNER_LOCK: &str = "heimdall-supervisor.lock";
pub const STOP: &str = "stop.request";
pub const CHILD_RECORD: &str = "child-identity.json";
/// The named job of a run, for adoption (see `job.rs`).
pub const JOB_RECORD: &str = "job-name.txt";
pub const POLL: Duration = Duration::from_millis(250);
const READY_LIMIT: Duration = Duration::from_secs(75);
const STOP_LIMIT: Duration = Duration::from_secs(35);
const LOG_WINDOW: u64 = 256 * 1024;
const SINGLE_RUN_RETENTION: usize = 10;

/// Exclusive ownership of an instance for the life of this process.
pub struct OwnerLock {
    _file: File,
}

impl OwnerLock {
    pub fn acquire(instance: &Path) -> Result<Self, String> {
        use std::os::windows::fs::OpenOptionsExt;
        const ERROR_SHARING_VIOLATION: i32 = 32;
        OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(false)
            .share_mode(0)
            .open(instance.join(OWNER_LOCK))
            .map(|file| Self { _file: file })
            .map_err(|error| {
                if error.raw_os_error() == Some(ERROR_SHARING_VIOLATION) {
                    "another live supervisor owns this instance".into()
                } else {
                    format!("cannot lock the instance: {error}")
                }
            })
    }
}

/// The reservation marker, held by this supervisor.
pub struct Reservation {
    marker: PathBuf,
}

impl Reservation {
    /// Create the marker exclusively, naming `run_name`.
    pub fn create(instance: &Path, run_name: &str) -> Result<Self, String> {
        let marker = instance.join(ACTIVE);
        fsutil::create_new_durable(&marker, run_name.as_bytes()).map_err(|error| {
            if error.kind() == io::ErrorKind::AlreadyExists {
                "an active or interrupted supervisor run already owns this instance".into()
            } else {
                format!("cannot reserve the instance: {error}")
            }
        })?;
        Ok(Self { marker })
    }

    /// Take over an existing marker (adoption or acknowledged interruption).
    pub fn existing(instance: &Path) -> Self {
        Self {
            marker: instance.join(ACTIVE),
        }
    }

    /// Point the held marker at a new run directory, atomically.
    pub fn repoint(&self, run_name: &str) -> Result<(), String> {
        fsutil::replace_durable(&self.marker, run_name.as_bytes())
            .map_err(|error| format!("cannot update the run reservation: {error}"))
    }

    /// Clear after a verified clean stop.
    pub fn release(self) -> Result<(), String> {
        match fsutil::remove_durable(&self.marker) {
            Ok(()) => Ok(()),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
            Err(error) => Err(format!("cannot clear the completed run: {error}")),
        }
    }
}

pub fn new_run_name() -> Result<String, String> {
    let stamp = SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .map_err(|_| "system clock precedes the UNIX epoch")?
        .as_nanos();
    Ok(format!("{RUN_PREFIX}{}-{stamp}", std::process::id()))
}

pub fn reserved_run(instance: &Path) -> Result<Option<PathBuf>, String> {
    let marker = instance.join(ACTIVE);
    let file = match File::open(marker) {
        Ok(file) => file,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(format!("cannot read the instance reservation: {error}")),
    };
    let mut run_name = String::new();
    file.take(129)
        .read_to_string(&mut run_name)
        .map_err(|_| "the instance reservation is unreadable")?;
    if !run_name.starts_with(RUN_PREFIX)
        || run_name.len() > 128
        || !run_name
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || c == b'-')
    {
        return Err("the instance reservation is invalid".into());
    }
    let run = instance.join(run_name);
    if run.canonicalize().ok().as_ref() != Some(&run) {
        return Err("the reserved run directory is absent or redirected".into());
    }
    Ok(Some(run))
}

pub fn request_stop(instance: &Instance) -> Result<(), String> {
    let run = reserved_run(&instance.paths.instance)?.ok_or("no active instance reservation")?;
    let request = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(run.join(STOP));
    match request {
        Ok(file) => file
            .sync_all()
            .map_err(|error| format!("cannot persist stop request: {error}")),
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => Ok(()),
        Err(error) => Err(format!("cannot request a stop: {error}")),
    }
}

fn record_child(instance: &Instance, run: &Path, child: &OwnedProcess) -> Result<(), String> {
    let identity = crate::process_identity::of_owned(child)
        .map_err(|error| format!("cannot inspect the owned child: {error}"))?
        .ok_or("the owned child exited before its identity was recorded")?;
    if identity.executable != instance.paths.executable {
        return Err("the owned child executable does not match the approved path".into());
    }
    let bytes = serde_json::to_vec(&identity)
        .map_err(|error| format!("cannot encode the process identity record: {error}"))?;
    fsutil::create_new_durable(&run.join(CHILD_RECORD), &bytes)
        .map_err(|error| format!("cannot persist the process identity record: {error}"))
}

pub enum ChildState {
    Unreserved,
    Live(crate::process_identity::Identity),
    Reused(u32),
    Absent(u32),
}

pub fn child_state(instance: &Instance) -> Result<ChildState, String> {
    let Some(run) = reserved_run(&instance.paths.instance)? else {
        return Ok(ChildState::Unreserved);
    };
    let file = File::open(run.join(CHILD_RECORD))
        .map_err(|error| format!("reservation held without a readable child identity: {error}"))?;
    let recorded: crate::process_identity::Identity =
        serde_json::from_reader(file.take(131_073))
            .map_err(|_| "reservation held with an invalid or incomplete child identity")?;
    if recorded.executable != instance.paths.executable || recorded.creation_time == 0 {
        return Err("reservation held with a child identity that disagrees with the spec".into());
    }
    let actual = crate::process_identity::inspect(recorded.pid)
        .map_err(|error| format!("reservation held because child identity is unknown: {error}"))?;
    Ok(match actual {
        Some(actual) if actual == recorded => ChildState::Live(actual),
        Some(_) => ChildState::Reused(recorded.pid),
        None => ChildState::Absent(recorded.pid),
    })
}

pub fn status(instance: &Instance) -> Result<(), String> {
    let (stage, pid) = match child_state(instance)? {
        ChildState::Unreserved => {
            println!("stage=unreserved node={}", instance.node_id);
            return Ok(());
        }
        ChildState::Live(child) => ("held-child-live", child.pid),
        ChildState::Reused(pid) => ("held-pid-reused", pid),
        ChildState::Absent(pid) => ("held-child-absent", pid),
    };
    println!("stage={stage} node={} pid={pid}", instance.node_id);
    Ok(())
}

pub fn health(instance: &Instance) -> Result<(), String> {
    let ChildState::Live(before) = child_state(instance)? else {
        return Err("no verified live child for this instance".into());
    };
    let mut api = NativeApi::new(instance.remote_port, &instance.remote_key)?;
    let native = api.server()?;
    if !native.is_ready || native.world_name != instance.world_name {
        return Err("the expected native world is not ready".into());
    }
    if !matches!(child_state(instance)?, ChildState::Live(after) if after == before) {
        return Err("child identity changed during the health check".into());
    }
    println!(
        "stage=native-ready node={} pid={}",
        instance.node_id, before.pid
    );
    Ok(())
}

pub fn ports_of(instance: &Instance) -> Ports {
    Ports {
        remote: instance.remote_port,
        steam: instance.steam_port,
        game: instance.server_port,
    }
}

/// One launched child and the evidence needed to supervise it.
pub struct Launched {
    pub process: OwnedProcess,
    pub run: PathBuf,
    pub prior_logs: Vec<PathBuf>,
}

/// Why a launch failed, and whether a child may still be alive.
pub enum LaunchError {
    /// Refused before any child existed (ports, profile, spawn).
    Refused(String),
    /// A child started but was terminated and confirmed gone.
    Stopped(String),
    /// A child started and could not be confirmed stopped.
    Uncertain(String),
}

/// Per-launch extras.
#[derive(Default)]
pub struct LaunchOptions<'a> {
    /// Bridge file handed to the plugin through `bridge::ENV_VAR`.
    pub bridge_file: Option<&'a Path>,
    /// Name the job (and record it) so a successor can reopen it.
    pub named_job: bool,
    /// `-plugin` DLLs and the environment the staged plugins need.
    pub plugins: Option<&'a crate::plugins::Staged>,
}

/// The job name for `run`: `Local\Heimdall-<node>-<run name>`.
pub fn job_name(instance: &Instance, run: &Path) -> Option<String> {
    let run = run.file_name()?.to_str()?;
    Some(format!("Local\\Heimdall-{}-{run}", instance.node_id))
}

/// The recorded job name of a run, if it is well formed.
pub fn recorded_job_name(instance: &Instance, run: &Path) -> Option<String> {
    let text = fs::read_to_string(run.join(JOB_RECORD)).ok()?;
    let expected = job_name(instance, run)?;
    (text.trim() == expected).then_some(expected)
}

/// Check ports, start the child in a job inside `run` and record its
/// identity. If recording fails the child is terminated before returning.
pub fn launch(
    instance: &Instance,
    run: &Path,
    options: &LaunchOptions,
) -> Result<Launched, LaunchError> {
    ports_of(instance)
        .preflight()
        .map_err(LaunchError::Refused)?;
    let prior_logs = log_paths(&instance.paths.instance).map_err(LaunchError::Refused)?;
    let name = options.named_job.then(|| job_name(instance, run)).flatten();
    if let Some(name) = &name {
        fsutil::create_new_durable(&run.join(JOB_RECORD), name.as_bytes()).map_err(|error| {
            LaunchError::Refused(format!("cannot record the job name: {error}"))
        })?;
    }
    let process = start(instance, run, options, name.as_deref()).map_err(LaunchError::Refused)?;
    let problem = match record_child(instance, run, &process) {
        Err(error) => Some(error),
        Ok(()) => match process.in_job() {
            Ok(true) => None,
            Ok(false) => Some("the child is not contained in its job".into()),
            Err(error) => Some(format!("cannot confirm job containment: {error}")),
        },
    };
    if let Some(error) = problem {
        return Err(match process.kill() {
            Ok(code) => LaunchError::Stopped(format!(
                "{error}; child {} stopped (exit {code:#x})",
                process.pid()
            )),
            Err(kill) => LaunchError::Uncertain(format!(
                "{error}; child {} could not be stopped: {kill}",
                process.pid()
            )),
        });
    }
    Ok(Launched {
        process,
        run: run.to_path_buf(),
        prior_logs,
    })
}

fn start(
    instance: &Instance,
    run: &Path,
    options: &LaunchOptions,
    job_name: Option<&str>,
) -> Result<OwnedProcess, String> {
    let parent = instance
        .paths
        .executable
        .parent()
        .and_then(Path::parent)
        .ok_or("the dedicated executable has no install root")?;
    let profile = run.join("profile");
    let roaming = profile.join("Roaming");
    let local = profile.join("Local");
    for directory in [&roaming, &local] {
        fs::create_dir_all(directory)
            .map_err(|error| format!("cannot create the run profile: {error}"))?;
    }
    // Append-only handles, so the supervisor can rotate them in place.
    let stdout = crate::logs::open_append(&run.join("stdout.txt"))
        .map_err(|error| format!("cannot open stdout: {error}"))?;
    let stderr = crate::logs::open_append(&run.join("stderr.txt"))
        .map_err(|error| format!("cannot open stderr: {error}"))?;
    let instance_arg = instance
        .paths
        .instance
        .to_str()
        .ok_or("the native instance path is not Unicode")?;
    let instance_arg = instance_arg.strip_prefix(r"\\?\").unwrap_or(instance_arg);
    let mut command = Command::new(&instance.paths.executable);
    command
        .current_dir(parent)
        .args(["-noconsole", "-path", instance_arg, "-ignorelastsession"])
        .env("APPDATA", roaming)
        .env("LOCALAPPDATA", local)
        .stdin(Stdio::null())
        .stdout(stdout)
        .stderr(stderr);
    // Never let the supervisor's own environment leak Heimdall settings
    // (a stale bridge path, a lab fault switch) into a server.
    for (key, _) in std::env::vars_os() {
        if key
            .to_str()
            .is_some_and(|key| key.to_ascii_uppercase().starts_with("HEIMDALL_"))
        {
            command.env_remove(key);
        }
    }
    if let Some(staged) = options.plugins {
        // Keen's MyPlugins.RegisterFromArgs (VRage.dll) takes the first
        // `-plugin` and every following argument that does not start with
        // `-`: all plugin paths go after one switch. A second `-plugin` is
        // never read.
        if !staged.plugin_args.is_empty() {
            command.arg("-plugin");
        }
        for plugin in &staged.plugin_args {
            let path = plugin.to_str().ok_or("a plugin path is not Unicode")?;
            let path = path.strip_prefix(r"\\?\").unwrap_or(path);
            if path.starts_with('-') {
                return Err("a plugin path cannot start with '-'".into());
            }
            command.arg(path);
        }
        for (key, value) in &staged.environment {
            command.env(key, value);
        }
    }
    if let Some(file) = options.bridge_file {
        // A plain drive path: net48 file APIs may refuse the \\?\ form.
        let file = file.to_str().ok_or("the bridge file path is not Unicode")?;
        command.env(
            crate::bridge::ENV_VAR,
            file.strip_prefix(r"\\?\").unwrap_or(file),
        );
    }
    OwnedProcess::spawn(&mut command, job_name)
        .map_err(|error| format!("cannot launch the native dedicated server: {error}"))
}

pub fn check_running(child: &OwnedProcess) -> Result<(), String> {
    match child.try_wait() {
        Ok(None) => Ok(()),
        Ok(Some(code)) => Err(format!(
            "the owned process exited unexpectedly (exit {code:#x}); reservation retained"
        )),
        Err(error) => Err(format!("cannot confirm the owned process state: {error}")),
    }
}

pub enum Readiness {
    Pending,
    Ready(PathBuf),
}

/// One readiness probe: the new engine log names the expected world and says
/// "Game ready", and authenticated status reports that world ready.
pub fn poll_ready(
    instance: &Instance,
    child: &OwnedProcess,
    api: &mut NativeApi,
    prior_logs: &[PathBuf],
) -> Result<Readiness, String> {
    check_running(child)?;
    for log in log_paths(&instance.paths.instance)?
        .into_iter()
        .filter(|log| !prior_logs.contains(log))
    {
        let tail = log_tail(&log)?;
        if let Some(path) = tail.lines().find_map(|line| {
            line.split_once("Loading session: ")
                .map(|(_, path)| path.trim())
        }) {
            if Path::new(path).canonicalize().ok().as_ref() != Some(&instance.world) {
                return Err(
                    "the native process selected an unexpected world; write operations held".into(),
                );
            }
            if tail.contains("Game ready")
                && api
                    .server()
                    .is_ok_and(|status| status.is_ready && status.world_name == instance.world_name)
            {
                check_running(child)?;
                return Ok(Readiness::Ready(log));
            }
        }
    }
    Ok(Readiness::Pending)
}

/// After readiness: the child must hold its ports (collision detection).
pub fn verify_ports(instance: &Instance, child: &OwnedProcess) -> Result<PortOwnership, String> {
    ports_of(instance).verify_owner(child.pid())
}

/// The newest engine log, used after adoption.
pub fn newest_log(instance: &Path) -> Result<Option<PathBuf>, String> {
    let mut logs = log_paths(instance)?;
    logs.sort_by_key(|log| fs::metadata(log).and_then(|m| m.modified()).ok());
    Ok(logs.pop())
}

/// Disk evidence that a save is durable.
#[derive(Debug, Clone)]
pub struct SaveEvidence {
    pub waited_ms: u128,
    pub sector_bytes: u64,
    pub checkpoint_bytes: u64,
}

pub const SECTOR_FILE: &str = "SANDBOX_0_0_0_.sbs";
const MAX_SECTOR_BYTES: u64 = 512 * 1024 * 1024;
const SAVE_START: &str = "Session snapshot save - START";
const SAVE_END: &str = "Session snapshot save - END";

/// Request a save and wait until it is **on disk**, mirroring L1's
/// `SaveEvidence` contract (`Heimdall.Native.Destination/SaveEvidence.cs`):
/// Keen reports a save before the snapshot reaches disk, so a reply or an
/// in-memory "saved" never counts. The host has no engine fields, so:
///
/// 1. **No save in progress:** after the request, the engine log shows a
///    `Session snapshot save - END` with no later `- START`.
/// 2. **The world files show it:** `Sandbox.sbc` differs from before the
///    request and is complete (`</MyObjectBuilder_Checkpoint>`), and
///    `SANDBOX_0_0_0_.sbs` was rewritten after the save began (one second of
///    file-time allowance), is at most 512 MiB and is complete
///    (`</MyObjectBuilder_Sector>` at its end).
/// 3. **Stable:** a second sample half a second later still shows no save
///    in progress and the same sector file.
///
/// Anything short of that within `limit` is an error and the caller must not
/// treat the world as saved.
pub fn save(
    checkpoint: &Path,
    engine_log: &Path,
    api: &mut NativeApi,
    child: &OwnedProcess,
    limit: Duration,
) -> Result<SaveEvidence, String> {
    let world = checkpoint
        .parent()
        .ok_or("the checkpoint has no world directory")?;
    let before = checkpoint_digest(checkpoint)
        .map_err(|error| format!("cannot read the pre-save checkpoint: {error}"))?;
    let log_offset = fs::metadata(engine_log)
        .map_err(|error| format!("cannot locate the pre-save log position: {error}"))?
        .len();
    let began = SystemTime::now();
    let started = Instant::now();
    api.save()?;
    let deadline = started + limit;
    let mut last = String::from("no evidence yet");
    while Instant::now() < deadline {
        check_running(child)?;
        match durable(world, checkpoint, &before, engine_log, log_offset, began)? {
            Ok(first) => {
                thread::sleep(Duration::from_millis(500));
                check_running(child)?;
                match durable(world, checkpoint, &before, engine_log, log_offset, began)? {
                    Ok(second) if second.sector_bytes == first.sector_bytes => {
                        return Ok(SaveEvidence {
                            waited_ms: started.elapsed().as_millis(),
                            ..second
                        });
                    }
                    Ok(_) => last = "the sector file changed between samples".into(),
                    Err(reason) => last = reason,
                }
            }
            Err(reason) => last = reason,
        }
        thread::sleep(POLL);
    }
    Err(format!(
        "native save accepted but not proven on disk within {} s ({last}); reservation retained",
        limit.as_secs()
    ))
}

/// One evidence sample: `Ok(Ok(evidence))` durable, `Ok(Err(reason))` not yet.
fn durable(
    world: &Path,
    checkpoint: &Path,
    before: &[u8; 20],
    engine_log: &Path,
    log_offset: u64,
    began: SystemTime,
) -> Result<Result<SaveEvidence, String>, String> {
    let log = log_suffix(engine_log, log_offset)?;
    let last_end = log.rfind(SAVE_END);
    let last_start = log.rfind(SAVE_START);
    match (last_end, last_start) {
        (None, _) => return Ok(Err("engine-saving: no snapshot save END yet".into())),
        (Some(end), Some(start)) if start > end => {
            return Ok(Err("engine-saving: a later snapshot save START".into()));
        }
        _ => {}
    }
    match checkpoint_digest(checkpoint) {
        Ok(after) if after != *before => {}
        Ok(_) => return Ok(Err("checkpoint-unchanged".into())),
        Err(error) => return Ok(Err(format!("checkpoint-busy: {error}"))),
    }
    let Ok(checkpoint_bytes) = fs::metadata(checkpoint).map(|meta| meta.len()) else {
        return Ok(Err("checkpoint-busy".into()));
    };
    if !tail_contains(checkpoint, "</MyObjectBuilder_Checkpoint>") {
        return Ok(Err("checkpoint-incomplete".into()));
    }
    let sector = world.join(SECTOR_FILE);
    let Ok(meta) = fs::metadata(&sector) else {
        return Ok(Err("sector-missing".into()));
    };
    let written = meta.modified().unwrap_or(SystemTime::UNIX_EPOCH);
    if written + Duration::from_secs(1) < began {
        return Ok(Err("sector-predates-save".into()));
    }
    if meta.len() > MAX_SECTOR_BYTES {
        return Ok(Err("sector-too-large".into()));
    }
    if !tail_contains(&sector, "</MyObjectBuilder_Sector>") {
        return Ok(Err("sector-incomplete".into()));
    }
    Ok(Ok(SaveEvidence {
        waited_ms: 0,
        sector_bytes: meta.len(),
        checkpoint_bytes,
    }))
}

/// Whether the last 64 KiB of `path` contain `marker` (a complete XML file
/// ends with its root element). Busy files count as not complete.
fn tail_contains(path: &Path, marker: &str) -> bool {
    let Ok(mut file) = File::open(path) else {
        return false;
    };
    let Ok(length) = file.metadata().map(|meta| meta.len()) else {
        return false;
    };
    if file
        .seek(SeekFrom::Start(length.saturating_sub(64 * 1024)))
        .is_err()
    {
        return false;
    }
    let mut tail = Vec::new();
    if file.read_to_end(&mut tail).is_err() {
        return false;
    }
    String::from_utf8_lossy(&tail).contains(marker)
}

/// Request shutdown and wait for a verified clean exit.
pub fn shutdown(
    api: &mut NativeApi,
    child: &OwnedProcess,
    engine_log: &Path,
    run: &Path,
    limit: Duration,
) -> Result<(), String> {
    check_running(child)?;
    // A lost response is ambiguous. Only actual shutdown evidence settles it.
    let stop_error = api.stop().err();
    let deadline = Instant::now() + limit;
    while Instant::now() < deadline {
        if let Some(code) = child
            .try_wait()
            .map_err(|error| format!("cannot read exit status: {error}"))?
        {
            if code != 0 || !has_shutdown_evidence(engine_log, run)? {
                return Err(format!("native shutdown is unverified (exit {code:#x})"));
            }
            return Ok(());
        }
        thread::sleep(POLL);
    }
    Err(match stop_error {
        Some(error) => format!("native shutdown is uncertain: {error}; reservation retained"),
        None => {
            "native process did not exit after the shutdown request; reservation retained".into()
        }
    })
}

/// The single-instance `run` command: start, wait for readiness, wait for a
/// stop request, save, stop. No restart policy; see `supervise` for that.
pub fn run(instance: &Instance, stop_after_ready: bool) -> Result<(), String> {
    let _lock = OwnerLock::acquire(&instance.paths.instance)?;
    let run_name = new_run_name()?;
    let run = instance.paths.instance.join(&run_name);
    let reservation = Reservation::create(&instance.paths.instance, &run_name)?;
    let released_on_error = |error: String, reservation: Reservation| {
        let _ = fs::remove_dir_all(&run);
        let _ = reservation.release();
        Err(error)
    };
    if let Err(error) = fs::create_dir(&run) {
        return released_on_error(
            format!("cannot create the run directory: {error}"),
            reservation,
        );
    }
    let _ = fsutil::sync_dir(&instance.paths.instance);
    if let Err(error) = fsutil::prune_runs(&instance.paths.instance, SINGLE_RUN_RETENTION, &[&run])
    {
        eprintln!("warning: run retention skipped: {error}");
    }
    let mut api = match NativeApi::new(instance.remote_port, &instance.remote_key) {
        Ok(api) => api,
        Err(error) => return released_on_error(error, reservation),
    };
    // Up to here no child exists, so a refusal releases the reservation.
    let launched = match launch(instance, &run, &LaunchOptions::default()) {
        Ok(launched) => launched,
        // No child is alive, and none reached the world: nothing to protect.
        Err(LaunchError::Refused(error) | LaunchError::Stopped(error)) => {
            return released_on_error(error, reservation);
        }
        Err(LaunchError::Uncertain(error)) => {
            return Err(format!("{error}; reservation retained"));
        }
    };
    let child = &launched.process;
    println!(
        "stage=started node={} pid={} run={}",
        instance.node_id,
        child.pid(),
        run.display()
    );
    let deadline = Instant::now() + READY_LIMIT;
    let engine_log = loop {
        if Instant::now() >= deadline {
            return Err(
                "the owned process did not prove world readiness; reservation retained".into(),
            );
        }
        if let Readiness::Ready(log) = poll_ready(instance, child, &mut api, &launched.prior_logs)?
        {
            break log;
        }
        thread::sleep(POLL);
    };
    let ports = verify_ports(instance, child)?;
    println!(
        "stage=ready node={} world={} api_owner={}",
        instance.node_id,
        instance.world_name,
        if ports.remote_via_http_sys {
            "http.sys"
        } else {
            "child"
        }
    );

    while !stop_after_ready && !run.join(STOP).is_file() {
        check_running(child)?;
        thread::sleep(POLL);
    }
    check_running(child)?;
    let status = api.server()?;
    if !status.is_ready || status.world_name != instance.world_name {
        return Err("the native server is no longer ready on the verified world; stop held".into());
    }
    println!("stage=saving");
    let evidence = save(
        &instance.world.join("Sandbox.sbc"),
        &engine_log,
        &mut api,
        child,
        STOP_LIMIT,
    )?;
    println!(
        "stage=saved waited_ms={} sector_bytes={}",
        evidence.waited_ms, evidence.sector_bytes
    );
    println!("stage=stopping");
    shutdown(&mut api, child, &engine_log, &run, STOP_LIMIT)?;
    println!("stage=exited node={} exit_code=0", instance.node_id);
    reservation.release()
}

fn checkpoint_digest(path: &Path) -> io::Result<[u8; 20]> {
    let mut file = File::open(path)?;
    let mut digest = Sha1::new();
    io::copy(&mut file, &mut digest)?;
    Ok(digest.finalize().into())
}

fn log_paths(instance: &Path) -> Result<Vec<PathBuf>, String> {
    let entries = fs::read_dir(instance)
        .map_err(|error| format!("cannot enumerate instance logs: {error}"))?;
    let mut logs = Vec::new();
    for entry in entries {
        let entry = entry.map_err(|error| format!("cannot read instance entry: {error}"))?;
        if entry.file_name().to_str().is_some_and(|name| {
            name.starts_with("SpaceEngineersDedicated_") && name.ends_with(".log")
        }) && entry.file_type().is_ok_and(|kind| kind.is_file())
        {
            logs.push(entry.path());
        }
    }
    Ok(logs)
}

fn log_tail(path: &Path) -> Result<String, String> {
    log_suffix(path, 0)
}

fn log_suffix(path: &Path, minimum_offset: u64) -> Result<String, String> {
    let mut file = File::open(path).map_err(|error| format!("cannot open native log: {error}"))?;
    let read_error = |error| format!("cannot read native log: {error}");
    let length = file.metadata().map_err(read_error)?.len();
    if length < minimum_offset {
        return Err("the native log was truncated during an owned operation".into());
    }
    file.seek(SeekFrom::Start(
        minimum_offset.max(length.saturating_sub(LOG_WINDOW)),
    ))
    .map_err(read_error)?;
    let mut data = Vec::new();
    file.take(LOG_WINDOW)
        .read_to_end(&mut data)
        .map_err(read_error)?;
    Ok(String::from_utf8_lossy(&data).into_owned())
}

fn has_shutdown_evidence(engine_log: &Path, run: &Path) -> Result<bool, String> {
    let tail = log_tail(engine_log)?;
    if tail.contains("MySession::Unload END") && tail.contains("Log Closed") {
        return Ok(true);
    }
    let stdout = log_tail(&run.join("stdout.txt"))?;
    Ok(stdout
        .split_once("Shutting down server")
        .is_some_and(|(_, ending)| {
            ending
                .lines()
                .any(|line| line.trim_end().ends_with(": Done"))
        }))
}
