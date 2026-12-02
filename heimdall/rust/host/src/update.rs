//! SteamCMD game update with a canary and rollback (L4 slice B; design in
//! `heimdall/HOST-UPDATE-DESIGN.md`).
//!
//! - The baseline install (`C:\SE\ds`) and every staged
//!   install are used read-only and never updated in place. A new build is
//!   installed into a fresh `installs\298740-<build>-<stamp>` directory.
//! - SteamCMD runs anonymously only (`+login anonymous`), inside its own Job
//!   Object with a timeout, from its own D: directory. Its Authenticode
//!   signature must be valid and name the configured signer before every run.
//! - A staged install is sealed (SHA-256 of every file). A canary boots a
//!   copied world on it, soaks with the simulation clock advancing, saves,
//!   stops, and re-verifies the seal. Only an install with a passed canary
//!   can be promoted. Promotion and rollback only rewrite the install channel.

use crate::channel::{self, APP_ID, Channel};
use crate::job::OwnedProcess;
use crate::native_api::NativeApi;
use crate::spec::Instance;
use crate::supervisor::{self as lifecycle, LaunchOptions, Readiness, Reservation};
use crate::{InstancePaths, fsutil};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::fs::{self, File};
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct UpdateFile {
    schema: u32,
    steamcmd: PathBuf,
    installs: PathBuf,
    channel: PathBuf,
    baseline: PathBuf,
    #[serde(default = "default_free")]
    min_free_gb: u64,
    #[serde(default = "default_timeout")]
    steamcmd_timeout_minutes: u64,
    /// Required parts of the Authenticode signer subject (`O=Valve Corp.`;
    /// several are separated by commas), each matched as a whole part.
    #[serde(default = "default_signer")]
    signer: String,
    /// Only for offline tests with a fake SteamCMD.
    #[serde(default = "yes")]
    verify_signature: bool,
    /// The executable a staged install must contain (tests: the fake).
    #[serde(default = "default_executable")]
    executable: PathBuf,
    /// Lab rule: every path must be on this drive letter (e.g. "C"). Owners
    /// leave it out: any local drive works.
    require_drive: Option<String>,
}

fn default_executable() -> PathBuf {
    PathBuf::from(crate::EXECUTABLE)
}

fn default_free() -> u64 {
    20
}
fn default_timeout() -> u64 {
    90
}
fn default_signer() -> String {
    "O=Valve Corp.".into()
}
fn yes() -> bool {
    true
}

pub struct UpdateConfig {
    steamcmd: PathBuf,
    installs: PathBuf,
    channel: PathBuf,
    baseline: PathBuf,
    min_free_bytes: u64,
    timeout: Duration,
    signer: String,
    verify_signature: bool,
    executable: PathBuf,
}

/// Installs, SteamCMD and the channel must be on a local drive (`X:\\...`):
/// a staged install is about 9 GB and runtimes junction into it, which a
/// network share does not support. `drive` is the lab's extra rule.
fn check_local(path: &Path, drive: Option<&str>) -> Result<(), String> {
    let text = path.to_string_lossy();
    let text = text.trim_start_matches(r"\\?\").to_ascii_uppercase();
    let bytes = text.as_bytes();
    let local = bytes.len() >= 3
        && bytes[0].is_ascii_alphabetic()
        && bytes[1] == b':'
        && (bytes[2] == b'\\' || bytes[2] == b'/');
    if !local {
        return Err(format!(
            "{} must be on a local drive (like E:\\Games\\...), not a network path",
            path.display()
        ));
    }
    if let Some(drive) = drive
        && !text.starts_with(drive)
    {
        return Err(format!(
            "{} must be on {drive}: (require_drive)",
            path.display()
        ));
    }
    Ok(())
}

impl UpdateConfig {
    pub fn load(path: &Path) -> Result<Self, String> {
        let path = crate::resolve(path, "update config", false)?;
        let text = fs::read_to_string(&path).map_err(|error| error.to_string())?;
        let file: UpdateFile = toml::from_str(text.trim_start_matches('\u{feff}'))
            .map_err(|error| format!("invalid update config: {}", error.message()))?;
        if file.schema != 1 {
            return Err(format!("unsupported update schema {}", file.schema));
        }
        // L9-01 #14: the executable is looked up inside each staged install.
        if !file.executable.is_relative()
            || file
                .executable
                .components()
                .any(|part| !matches!(part, std::path::Component::Normal(_)))
        {
            return Err(format!(
                "executable must be a path inside the install (like DedicatedServer64\\SpaceEngineersDedicated.exe), not {}",
                file.executable.display()
            ));
        }
        let directory = path.parent().ok_or("the config has no parent")?;
        let absolute = |value: PathBuf| {
            if value.is_absolute() {
                value
            } else {
                directory.join(value)
            }
        };
        let config = Self {
            steamcmd: absolute(file.steamcmd),
            installs: absolute(file.installs),
            channel: absolute(file.channel),
            baseline: absolute(file.baseline),
            min_free_bytes: file.min_free_gb.saturating_mul(1 << 30),
            timeout: Duration::from_secs(file.steamcmd_timeout_minutes.max(1) * 60),
            signer: file.signer,
            verify_signature: file.verify_signature,
            executable: file.executable,
        };
        let drive = match file.require_drive.as_deref() {
            None => None,
            Some(letter)
                if letter.len() == 1 && letter.chars().all(|c| c.is_ascii_alphabetic()) =>
            {
                Some(letter.to_ascii_uppercase())
            }
            Some(other) => return Err(format!("require_drive must be one letter, not {other:?}")),
        };
        for path in [
            &config.steamcmd,
            &config.installs,
            &config.channel,
            &config.baseline,
        ] {
            check_local(path, drive.as_deref())?;
        }
        Ok(config)
    }

    pub fn channel_path(&self) -> &Path {
        &self.channel
    }

    fn logs(&self) -> PathBuf {
        self.installs.join("logs")
    }

    fn seals(&self) -> PathBuf {
        self.installs.join("seals")
    }

    fn canaries(&self) -> PathBuf {
        self.installs.join("canary")
    }
}

fn stamp() -> u128 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|elapsed| elapsed.as_nanos())
        .unwrap_or(0)
}

fn name_of(install: &Path) -> Result<String, String> {
    install
        .file_name()
        .and_then(|name| name.to_str())
        .map(str::to_string)
        .ok_or_else(|| "the install has no directory name".into())
}

/// `init`: create the channel with the baseline install as `current`.
pub fn init(config: &UpdateConfig) -> Result<(), String> {
    fs::create_dir_all(&config.installs).map_err(|error| error.to_string())?;
    if config.channel.exists() {
        return status(config);
    }
    let baseline = crate::resolve(&config.baseline, "baseline install", true)?;
    let channel = Channel {
        schema: 1,
        current: strip(&baseline),
        previous: None,
        rejected: Vec::new(),
    };
    channel.store(&config.channel)?;
    println!("channel_created current={}", channel.current.display());
    status(config)
}

fn strip(path: &Path) -> PathBuf {
    let text = path.display().to_string();
    PathBuf::from(text.strip_prefix(r"\\?\").unwrap_or(&text))
}

/// The update channel and every staged install, for the operator API.
pub fn describe(config: &UpdateConfig) -> Result<serde_json::Value, String> {
    let channel = Channel::load(&config.channel)?;
    let build = |path: &Path| channel::build_id(path);
    let same = |left: &Path, right: &Path| {
        strip(left)
            .display()
            .to_string()
            .eq_ignore_ascii_case(&strip(right).display().to_string())
    };
    let mut installs = Vec::new();
    let mut candidates = vec![channel.current.clone()];
    candidates.extend(channel.previous.clone());
    if let Ok(entries) = fs::read_dir(&config.installs) {
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            if name.starts_with(&format!("{APP_ID}-"))
                && !name.contains("-staging-")
                && entry.file_type().is_ok_and(|kind| kind.is_dir())
            {
                candidates.push(entry.path());
            }
        }
    }
    for path in candidates {
        let path = strip(&path);
        if installs.iter().any(|known: &serde_json::Value| {
            known["path"]
                .as_str()
                .is_some_and(|known| same(Path::new(known), &path))
        }) {
            continue;
        }
        let Ok(name) = name_of(&path) else { continue };
        let role = if same(&path, &channel.current) {
            "current"
        } else if channel
            .previous
            .as_deref()
            .is_some_and(|previous| same(&path, previous))
        {
            "previous"
        } else if channel
            .rejected
            .iter()
            .any(|rejected| same(&path, rejected))
        {
            "rejected"
        } else {
            "staged"
        };
        let canary = fs::read(config.canaries().join(format!("{name}.json")))
            .ok()
            .and_then(|bytes| serde_json::from_slice::<serde_json::Value>(&bytes).ok());
        installs.push(serde_json::json!({
            "name": name,
            "path": path.display().to_string(),
            "build": build(&path),
            "role": role,
            "sealed": config.seals().join(format!("{name}.json")).is_file(),
            "canary": canary,
        }));
    }
    Ok(serde_json::json!({
        "schema": "heimdall.update-channel.v1",
        "channel": {
            "current": strip(&channel.current).display().to_string(),
            "currentBuild": build(&channel.current),
            "previous": channel.previous.as_deref().map(|path| strip(path).display().to_string()),
            "previousBuild": channel.previous.as_deref().and_then(build),
            "rejected": channel.rejected.iter().map(|path| strip(path).display().to_string()).collect::<Vec<_>>(),
        },
        "installs": installs,
    }))
}

pub fn status(config: &UpdateConfig) -> Result<(), String> {
    let channel = Channel::load(&config.channel)?;
    let build = |path: &Path| channel::build_id(path).unwrap_or_else(|| "unknown".into());
    println!(
        "current={} build={}",
        channel.current.display(),
        build(&channel.current)
    );
    if let Some(previous) = &channel.previous {
        println!("previous={} build={}", previous.display(), build(previous));
    }
    for rejected in &channel.rejected {
        println!("rejected={}", rejected.display());
    }
    Ok(())
}

/// The parts of a distinguished name (`CN=x, O="a, b", C=US`), split at
/// commas outside quotes and trimmed.
fn dn_parts(subject: &str) -> Vec<String> {
    let mut parts = Vec::new();
    let mut current = String::new();
    let mut quoted = false;
    for character in subject.chars() {
        match character {
            '"' => {
                quoted = !quoted;
                current.push(character);
            }
            ',' if !quoted => parts.push(std::mem::take(&mut current).trim().to_string()),
            _ => current.push(character),
        }
    }
    parts.push(current.trim().to_string());
    parts.retain(|part| !part.is_empty());
    parts
}

/// Every part of `signer` is a whole part of `subject` (L9-01 #14: a
/// substring match let `CN="x O=Valve Corp."` pass).
fn signer_matches(subject: &str, signer: &str) -> bool {
    let have = dn_parts(subject);
    let want = dn_parts(signer);
    !want.is_empty() && want.iter().all(|part| have.contains(part))
}

/// Valid Authenticode signature whose signer subject has every part of
/// `signer`.
fn verify_signature(config: &UpdateConfig) -> Result<String, String> {
    let digest =
        file_sha256(&config.steamcmd).map_err(|error| format!("cannot hash SteamCMD: {error}"))?;
    if !config.verify_signature {
        return Ok(digest);
    }
    let literal = config.steamcmd.display().to_string().replace('\'', "''");
    let script = format!(
        "$s = Get-AuthenticodeSignature -LiteralPath '{literal}'; \"$($s.Status)|$($s.SignerCertificate.Subject)\""
    );
    // The full System32 path: a bare name would search the program's own
    // folder first (bin\), where a planted powershell.exe could answer.
    let system_root = std::env::var_os("SystemRoot").unwrap_or_else(|| r"C:\Windows".into());
    let powershell = Path::new(&system_root)
        .join("System32")
        .join("WindowsPowerShell")
        .join("v1.0")
        .join("powershell.exe");
    let output = Command::new(powershell)
        .args(["-NoProfile", "-NonInteractive", "-Command", &script])
        .stdin(Stdio::null())
        .output()
        .map_err(|error| format!("cannot check the SteamCMD signature: {error}"))?;
    let text = String::from_utf8_lossy(&output.stdout).trim().to_string();
    let (state, subject) = text.split_once('|').unwrap_or((&text, ""));
    if state != "Valid" || !signer_matches(subject, &config.signer) {
        return Err(format!(
            "SteamCMD signature refused: status={state} subject={subject:?}"
        ));
    }
    Ok(digest)
}

/// Run `steamcmd <before> +login anonymous <after> +quit` in a job, with a
/// timeout. Anonymous login is the only login this code can produce.
fn steamcmd(
    config: &UpdateConfig,
    label: &str,
    before_login: &[String],
    after_login: &[String],
) -> Result<String, String> {
    let hash_before = verify_signature(config)?;
    fs::create_dir_all(config.logs()).map_err(|error| error.to_string())?;
    let log = config
        .logs()
        .join(format!("steamcmd-{label}-{}.txt", stamp()));
    let output = File::create(&log).map_err(|error| error.to_string())?;
    let temp = config.installs.join("tmp");
    fs::create_dir_all(&temp).map_err(|error| error.to_string())?;
    let mut command = Command::new(&config.steamcmd);
    command
        .current_dir(
            config
                .steamcmd
                .parent()
                .ok_or("SteamCMD has no directory")?,
        )
        .args([
            "+@ShutdownOnFailedCommand",
            "1",
            "+@NoPromptForPassword",
            "1",
        ])
        .args(before_login)
        .args(["+login", "anonymous"])
        .args(after_login)
        .arg("+quit")
        .env("TEMP", &temp)
        .env("TMP", &temp)
        .stdin(Stdio::null())
        .stdout(output.try_clone().map_err(|error| error.to_string())?)
        .stderr(output);
    let process = OwnedProcess::spawn(&mut command, None)
        .map_err(|error| format!("cannot start SteamCMD: {error}"))?;
    let code = match process
        .wait_for(config.timeout)
        .map_err(|error| error.to_string())?
    {
        Some(code) => code,
        None => {
            let _ = process.kill();
            return Err(format!(
                "SteamCMD timed out after {} min; see {}",
                config.timeout.as_secs() / 60,
                log.display()
            ));
        }
    };
    let text = fs::read_to_string(&log).unwrap_or_default();
    let after = file_sha256(&config.steamcmd).unwrap_or_default();
    println!(
        "steamcmd label={label} exit={code:#x} sha256_before={hash_before} sha256_after={after} log={}",
        log.display()
    );
    if after != hash_before {
        // SteamCMD updated itself; the new binary must pass the same check.
        verify_signature(config)?;
    }
    if code != 0 && code != 7 {
        // 7 is SteamCMD's normal exit after +quit on some builds.
        return Err(format!("SteamCMD exited {code:#x}; see {}", log.display()));
    }
    Ok(text)
}

/// The public branch build ID from `app_info_print` output.
pub fn public_build(output: &str) -> Option<String> {
    let branches = output.find("\"branches\"")?;
    let public = branches + output[branches..].find("\"public\"")?;
    channel::vdf_value(&output[public..], "buildid")
}

/// `check`: the current and the available build.
pub fn check(config: &UpdateConfig) -> Result<(String, String), String> {
    let channel = Channel::load(&config.channel)?;
    let current =
        channel::build_id(&channel.current).ok_or("the current install has no build ID")?;
    let output = steamcmd(
        config,
        "info",
        &[],
        &[
            "+app_info_update".into(),
            "1".into(),
            "+app_info_print".into(),
            APP_ID.to_string(),
        ],
    )?;
    let available = public_build(&output).ok_or("SteamCMD printed no public build ID")?;
    println!("current_build={current} available_build={available}");
    Ok((current, available))
}

fn free_bytes(path: &Path) -> Result<u64, String> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Storage::FileSystem::GetDiskFreeSpaceExW;
    let wide: Vec<u16> = path.as_os_str().encode_wide().chain([0]).collect();
    let mut free = 0u64;
    // SAFETY: wide is NUL-terminated; the outputs point to valid u64s or null.
    if unsafe {
        GetDiskFreeSpaceExW(
            wide.as_ptr(),
            &mut free,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
        )
    } == 0
    {
        return Err(io::Error::last_os_error().to_string());
    }
    Ok(free)
}

/// `stage`: install the available build into a new versioned directory and
/// seal it. With `allow_same`, a build equal to the current one is staged
/// too (a fresh, independent install of it).
pub fn stage(config: &UpdateConfig, allow_same: bool) -> Result<PathBuf, String> {
    let (current, available) = check(config)?;
    if available == current && !allow_same {
        println!("stage=up-to-date build={current}");
        return Err("already on the available build".into());
    }
    let channel = Channel::load(&config.channel)?;
    if channel.rejected.iter().any(|rejected| {
        name_of(rejected).is_ok_and(|name| name.starts_with(&format!("{APP_ID}-{available}-")))
    }) {
        return Err(format!("build {available} was rejected earlier"));
    }
    let free = free_bytes(&config.installs)?;
    if free < config.min_free_bytes {
        return Err(format!(
            "only {} GiB free on the installs volume; {} GiB required",
            free >> 30,
            config.min_free_bytes >> 30
        ));
    }
    let staging = config
        .installs
        .join(format!("{APP_ID}-staging-{}", stamp()));
    fs::create_dir(&staging).map_err(|error| error.to_string())?;
    let result = steamcmd(
        config,
        "install",
        &[
            "+force_install_dir".into(),
            strip(&staging).display().to_string(),
        ],
        &["+app_update".into(), APP_ID.to_string(), "validate".into()],
    )
    .and_then(|output| {
        if !output.contains(&format!("Success! App '{APP_ID}' fully installed")) {
            return Err("SteamCMD did not report a complete install".to_string());
        }
        let build = channel::build_id(&staging).ok_or("the staged install has no app manifest")?;
        if build != available {
            return Err(format!(
                "staged build {build} differs from the available {available}"
            ));
        }
        crate::resolve(
            &staging.join(&config.executable),
            "staged dedicated executable",
            false,
        )?;
        Ok(build)
    });
    let build = match result {
        Ok(build) => build,
        Err(error) => {
            let _ = fs::remove_dir_all(&staging);
            return Err(format!("{error}; the half-staged install was removed"));
        }
    };
    let install = config
        .installs
        .join(format!("{APP_ID}-{build}-{}", stamp()));
    fs::rename(&staging, &install).map_err(|error| error.to_string())?;
    let _ = fsutil::sync_dir(&config.installs);
    let seal = seal(config, &install)?;
    println!(
        "stage=staged install={} build={build} files={} bytes={}",
        install.display(),
        seal.files.len(),
        seal.total_bytes
    );
    Ok(install)
}

#[derive(Serialize, Deserialize, PartialEq, Debug)]
struct Seal {
    schema: u32,
    install: String,
    build: Option<String>,
    total_bytes: u64,
    files: Vec<(String, u64, String)>,
}

fn file_sha256(path: &Path) -> io::Result<String> {
    let mut file = File::open(path)?;
    let mut digest = Sha256::new();
    let mut buffer = vec![0u8; 1 << 20];
    loop {
        let read = file.read(&mut buffer)?;
        if read == 0 {
            break;
        }
        digest.update(&buffer[..read]);
    }
    Ok(digest
        .finalize()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect())
}

fn hash_tree(root: &Path) -> Result<Seal, String> {
    let mut files = Vec::new();
    let mut total = 0u64;
    let mut pending = vec![root.to_path_buf()];
    while let Some(directory) = pending.pop() {
        for entry in fs::read_dir(&directory).map_err(|error| error.to_string())? {
            let entry = entry.map_err(|error| error.to_string())?;
            let kind = entry.file_type().map_err(|error| error.to_string())?;
            let path = entry.path();
            if kind.is_symlink() {
                return Err(format!(
                    "{} is a link; sealed installs hold none",
                    path.display()
                ));
            }
            if kind.is_dir() {
                pending.push(path);
                continue;
            }
            let relative = path
                .strip_prefix(root)
                .map_err(|error| error.to_string())?
                .to_string_lossy()
                .replace('\\', "/");
            let size = entry.metadata().map_err(|error| error.to_string())?.len();
            let digest = file_sha256(&path).map_err(|error| format!("{relative}: {error}"))?;
            total += size;
            files.push((relative, size, digest));
        }
    }
    files.sort();
    Ok(Seal {
        schema: 1,
        install: name_of(root)?,
        build: channel::build_id(root),
        total_bytes: total,
        files,
    })
}

fn seal(config: &UpdateConfig, install: &Path) -> Result<Seal, String> {
    let seal = hash_tree(install)?;
    fs::create_dir_all(config.seals()).map_err(|error| error.to_string())?;
    let path = config.seals().join(format!("{}.json", seal.install));
    let bytes = serde_json::to_vec(&seal).map_err(|error| error.to_string())?;
    fsutil::replace_durable(&path, &bytes).map_err(|error| error.to_string())?;
    Ok(seal)
}

/// The install's file list and sizes still match its seal. This is the
/// metadata half of `verify` (seconds instead of minutes on a slow disk);
/// the canary always ends with the full content hash.
fn quick_check(config: &UpdateConfig, install: &Path) -> Result<(), String> {
    let name = name_of(install)?;
    let recorded: Seal = serde_json::from_slice(
        &fs::read(config.seals().join(format!("{name}.json")))
            .map_err(|error| format!("{name} has no seal: {error}"))?,
    )
    .map_err(|_| "the seal is unreadable")?;
    let mut actual = Vec::new();
    let mut pending = vec![install.to_path_buf()];
    while let Some(directory) = pending.pop() {
        for entry in fs::read_dir(&directory).map_err(|error| error.to_string())? {
            let entry = entry.map_err(|error| error.to_string())?;
            let kind = entry.file_type().map_err(|error| error.to_string())?;
            if kind.is_symlink() {
                return Err(format!("{} is a link", entry.path().display()));
            }
            if kind.is_dir() {
                pending.push(entry.path());
                continue;
            }
            let relative = entry
                .path()
                .strip_prefix(install)
                .map_err(|error| error.to_string())?
                .to_string_lossy()
                .replace('\\', "/");
            actual.push((
                relative,
                entry.metadata().map_err(|error| error.to_string())?.len(),
            ));
        }
    }
    actual.sort();
    let expected: Vec<_> = recorded
        .files
        .iter()
        .map(|(path, size, _)| (path.clone(), *size))
        .collect();
    if actual != expected {
        return Err(format!("{name}'s file list or sizes differ from its seal"));
    }
    println!("quick_check=ok install={name} files={}", actual.len());
    Ok(())
}

/// SHA-256 of a seal record: what a canary record binds to (L9-01 #12).
fn seal_digest(seal: &Seal) -> Result<String, String> {
    let bytes = serde_json::to_vec(seal).map_err(|error| error.to_string())?;
    Ok(Sha256::digest(&bytes)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect())
}

/// `verify`: the install still matches its seal exactly.
pub fn verify(config: &UpdateConfig, install: &Path) -> Result<(), String> {
    verify_sealed(config, install).map(drop)
}

fn read_seal(config: &UpdateConfig, install: &Path) -> Result<Seal, String> {
    let name = name_of(install)?;
    serde_json::from_slice(
        &fs::read(config.seals().join(format!("{name}.json")))
            .map_err(|error| format!("{name} has no seal: {error}"))?,
    )
    .map_err(|_| "the seal is unreadable".to_string())
}

/// [`verify`], returning the digest of the seal it matched.
fn verify_sealed(config: &UpdateConfig, install: &Path) -> Result<String, String> {
    let name = name_of(install)?;
    let recorded = read_seal(config, install)?;
    let actual = hash_tree(install)?;
    if actual != recorded {
        let changed = actual
            .files
            .iter()
            .filter(|file| !recorded.files.contains(file))
            .map(|file| file.0.clone())
            .chain(
                recorded
                    .files
                    .iter()
                    .filter(|file| !actual.files.contains(file))
                    .map(|file| format!("missing:{}", file.0)),
            )
            .take(5)
            .collect::<Vec<_>>();
        return Err(format!("{name} no longer matches its seal: {changed:?}"));
    }
    println!(
        "verify=ok install={name} files={} bytes={}",
        actual.files.len(),
        actual.total_bytes
    );
    seal_digest(&recorded)
}

#[derive(Serialize, Deserialize)]
struct CanaryRecord {
    schema: u32,
    install: String,
    build: Option<String>,
    node: String,
    result: String,
    detail: String,
    seconds_to_ready: Option<u64>,
    soak_seconds: u64,
    clock_start: Option<f64>,
    clock_end: Option<f64>,
    saved: bool,
    clean_exit: bool,
    seal_unchanged: bool,
    /// SHA-256 of the seal the install matched after the run; `promote`
    /// requires the seal to be the same one. Records from before L4-15 have
    /// none, so their install needs a new canary.
    #[serde(default)]
    seal_sha256: Option<String>,
    finished_unix: u64,
}

/// `canary`: boot `spec`'s copied world on `install`, soak, save, stop,
/// re-verify the seal, and record the verdict.
pub fn canary(
    config: &UpdateConfig,
    install: &Path,
    spec: &Path,
    soak: Duration,
) -> Result<(), String> {
    let install = crate::resolve(install, "candidate install", true)?;
    quick_check(config, &install)?;
    let mut instance = Instance::load(spec)?;
    // The canary must not run inside the sealed install (Keen writes logs
    // next to its executable); it runs from a materialized runtime.
    let root = instance
        .runtime_root
        .clone()
        .ok_or("the canary spec must set runtime_root")?;
    let runtime = channel::materialize(&install, &root)?;
    instance.paths =
        InstancePaths::inspect_with(&runtime, &instance.paths.instance, &instance.executable)?;
    instance.source_install = install.clone();
    instance.build = channel::build_id(&install);
    let mut record = CanaryRecord {
        schema: 1,
        install: name_of(&install)?,
        build: instance.build.clone(),
        node: instance.node_id.clone(),
        result: "failed".into(),
        detail: String::new(),
        seconds_to_ready: None,
        soak_seconds: soak.as_secs(),
        clock_start: None,
        clock_end: None,
        saved: false,
        clean_exit: false,
        seal_unchanged: false,
        seal_sha256: None,
        finished_unix: 0,
    };
    let outcome = run_canary(&instance, soak, &mut record);
    record.seal_sha256 = verify_sealed(config, &install).ok();
    record.seal_unchanged = record.seal_sha256.is_some();
    if outcome.is_ok() && !record.seal_unchanged {
        record.detail = "the install changed during the canary run".into();
    } else if let Err(error) = &outcome {
        record.detail = error.clone();
    }
    if outcome.is_ok() && record.seal_unchanged {
        record.result = "passed".into();
    }
    record.finished_unix = (stamp() / 1_000_000_000) as u64;
    fs::create_dir_all(config.canaries()).map_err(|error| error.to_string())?;
    let bytes = serde_json::to_vec_pretty(&record).map_err(|error| error.to_string())?;
    fsutil::replace_durable(
        &config.canaries().join(format!("{}.json", record.install)),
        &bytes,
    )
    .map_err(|error| error.to_string())?;
    println!(
        "canary={} install={} build={} detail={:?}",
        record.result,
        record.install,
        record.build.as_deref().unwrap_or("unknown"),
        record.detail
    );
    if record.result == "passed" {
        Ok(())
    } else {
        Err(format!("canary failed: {}", record.detail))
    }
}

fn run_canary(
    instance: &Instance,
    soak: Duration,
    record: &mut CanaryRecord,
) -> Result<(), String> {
    let _lock = lifecycle::OwnerLock::acquire(&instance.paths.instance)?;
    let run_name = lifecycle::new_run_name()?;
    let run = instance.paths.instance.join(&run_name);
    let reservation = Reservation::create(&instance.paths.instance, &run_name)?;
    fs::create_dir(&run).map_err(|error| error.to_string())?;
    let mut api = NativeApi::new(instance.remote_port, &instance.remote_key)?;
    let launched = match lifecycle::launch(instance, &run, &LaunchOptions::default()) {
        Ok(launched) => launched,
        Err(lifecycle::LaunchError::Refused(error) | lifecycle::LaunchError::Stopped(error)) => {
            let _ = reservation.release();
            return Err(error);
        }
        Err(lifecycle::LaunchError::Uncertain(error)) => return Err(error),
    };
    let child = &launched.process;
    let started = Instant::now();
    let fail = |error: String| {
        let _ = child.kill();
        error
    };
    let engine_log = loop {
        if started.elapsed() > Duration::from_secs(300) {
            return Err(fail(
                "the canary world did not become ready within 300 s".into(),
            ));
        }
        match lifecycle::poll_ready(instance, child, &mut api, &launched.prior_logs) {
            Ok(Readiness::Ready(log)) => break log,
            Ok(Readiness::Pending) => thread::sleep(lifecycle::POLL),
            Err(error) => return Err(fail(error)),
        }
    };
    record.seconds_to_ready = Some(started.elapsed().as_secs());
    lifecycle::verify_ports(instance, child).map_err(fail)?;
    // Soak: the simulation clock must keep advancing.
    let soak_start = Instant::now();
    let mut last_advance = Instant::now();
    let mut last_clock = None;
    while soak_start.elapsed() < soak {
        lifecycle::check_running(child).map_err(fail)?;
        if let Some(clock) = api.server().ok().and_then(|server| server.total_time) {
            record.clock_start.get_or_insert(clock);
            record.clock_end = Some(clock);
            if last_clock.is_none_or(|last| clock > last) {
                last_advance = Instant::now();
            }
            last_clock = Some(clock);
        }
        if last_advance.elapsed() > Duration::from_secs(30) {
            return Err(fail("the simulation clock stalled during the soak".into()));
        }
        thread::sleep(Duration::from_secs(2));
    }
    if record.clock_end <= record.clock_start {
        return Err(fail(
            "the simulation clock did not advance during the soak".into(),
        ));
    }
    lifecycle::save(
        &instance.world.join("Sandbox.sbc"),
        &engine_log,
        &mut api,
        child,
        Duration::from_secs(90),
    )
    .map_err(fail)?;
    record.saved = true;
    lifecycle::shutdown(&mut api, child, &engine_log, &run, Duration::from_secs(90))?;
    record.clean_exit = true;
    reservation.release()
}

/// `promote`: make `install` current. It needs an intact seal and a passed
/// canary; the old current becomes `previous` (the rollback target).
/// Every check `promote` makes, changing nothing: the install is intact,
/// its canary passed with the seal unchanged, it was never rejected and it
/// is not already current.
/// With `full`, the install's whole content is hashed against its seal
/// (`promote`); without it, its file names and sizes (a roll's dry run,
/// which a real roll follows with the full check).
fn promotable(
    config: &UpdateConfig,
    install: &Path,
    full: bool,
) -> Result<(PathBuf, CanaryRecord, Channel), String> {
    let install = strip(&crate::resolve(install, "install", true)?);
    let name = name_of(&install)?;
    // Cheap channel checks first: they explain a refusal best.
    let channel = Channel::load(&config.channel)?;
    if channel.rejected.contains(&install) {
        return Err(format!("{name} was rejected"));
    }
    if channel.current == install {
        return Err(format!("{name} is already current"));
    }
    // The full content hash, not only names and sizes (L9-01 #12): promote
    // is what every server launches next.
    let digest = if full {
        verify_sealed(config, &install)?
    } else {
        quick_check(config, &install)?;
        seal_digest(&read_seal(config, &install)?)?
    };
    let record: CanaryRecord = serde_json::from_slice(
        &fs::read(config.canaries().join(format!("{name}.json")))
            .map_err(|_| format!("{name} has no canary record"))?,
    )
    .map_err(|_| "the canary record is unreadable")?;
    if record.result != "passed" || !record.seal_unchanged {
        return Err(format!("{name}'s canary did not pass: {}", record.detail));
    }
    if record.seal_sha256.as_deref() != Some(digest.as_str()) {
        return Err(format!(
            "{name}'s canary record is not for its current seal; run the canary again"
        ));
    }
    Ok((install, record, channel))
}

/// A roll's dry run: could `install` be promoted now? `(current, build)`.
pub fn check_promotable(
    config: &UpdateConfig,
    install: &Path,
) -> Result<(PathBuf, Option<String>), String> {
    let (_, record, channel) = promotable(config, install, false)?;
    Ok((channel.current, record.build))
}

pub fn promote(config: &UpdateConfig, install: &Path) -> Result<(), String> {
    let (install, record, mut channel) = promotable(config, install, true)?;
    let before = channel::build_id(&channel.current);
    channel.previous = Some(std::mem::replace(&mut channel.current, install));
    channel.store(&config.channel)?;
    println!(
        "promoted current={} build={} previous_build={}",
        channel.current.display(),
        record.build.as_deref().unwrap_or("unknown"),
        before.as_deref().unwrap_or("unknown")
    );
    Ok(())
}

/// `rollback`: switch back to `previous`; the abandoned install is rejected.
pub fn rollback(config: &UpdateConfig) -> Result<(), String> {
    let mut channel = Channel::load(&config.channel)?;
    let previous = channel
        .previous
        .take()
        .ok_or("there is no previous install to roll back to")?;
    crate::resolve(&previous, "previous install", true)?;
    let abandoned = std::mem::replace(&mut channel.current, previous);
    if !channel.rejected.contains(&abandoned) {
        channel.rejected.push(abandoned.clone());
    }
    channel.store(&config.channel)?;
    println!(
        "rolled_back current={} build={} rejected={}",
        channel.current.display(),
        channel::build_id(&channel.current)
            .as_deref()
            .unwrap_or("unknown"),
        abandoned.display()
    );
    Ok(())
}

pub fn command(arguments: &[String]) -> Result<(), String> {
    let usage = "usage: heimdall-host update init|status|check|stage [--allow-same-build]|verify <install>|seal <install>|canary <install> <canary-spec> [soak-seconds]|promote <install>|rollback <update.toml>";
    let (Some(verb), Some(path)) = (arguments.first(), arguments.get(1)) else {
        return Err(usage.into());
    };
    let config = UpdateConfig::load(Path::new(path))?;
    let rest = &arguments[2..];
    match (verb.as_str(), rest) {
        ("init", []) => init(&config),
        ("status", []) => status(&config),
        ("check", []) => check(&config).map(drop),
        ("stage", []) => stage(&config, false).map(drop),
        ("stage", [flag]) if flag == "--allow-same-build" => stage(&config, true).map(drop),
        ("verify", [install]) => verify(&config, Path::new(install)),
        ("seal", [install]) => {
            // Record an existing install (e.g. the baseline) so later runs
            // can prove it was never modified. Refuses to overwrite a seal.
            let install = crate::resolve(Path::new(install), "install", true)?;
            let name = name_of(&install)?;
            if config.seals().join(format!("{name}.json")).exists() {
                return Err(format!("{name} is already sealed; use verify"));
            }
            let seal = seal(&config, &install)?;
            println!(
                "sealed install={name} build={} files={} bytes={}",
                seal.build.as_deref().unwrap_or("unknown"),
                seal.files.len(),
                seal.total_bytes
            );
            Ok(())
        }
        ("canary", [install, spec]) => canary(
            &config,
            Path::new(install),
            Path::new(spec),
            Duration::from_secs(60),
        ),
        ("canary", [install, spec, soak]) => canary(
            &config,
            Path::new(install),
            Path::new(spec),
            Duration::from_secs(soak.parse().map_err(|_| "soak-seconds must be a number")?),
        ),
        ("promote", [install]) => promote(&config, Path::new(install)),
        ("rollback", []) => rollback(&config),
        _ => Err(usage.into()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn any_local_drive_works_and_the_lab_can_require_one() {
        assert!(check_local(Path::new(r"E:\Games\SE\installs"), None).is_ok());
        assert!(check_local(Path::new(r"\\?\F:\SteamCMD\steamcmd.exe"), None).is_ok());
        assert!(check_local(Path::new(r"C:\lab"), Some("C")).is_ok());
        assert!(
            check_local(Path::new(r"E:\Games"), Some("C"))
                .unwrap_err()
                .contains("require_drive")
        );
        for network in [r"\\nas\games\installs", r"\\?\UNC\nas\games"] {
            assert!(
                check_local(Path::new(network), None)
                    .unwrap_err()
                    .contains("local drive"),
                "{network}"
            );
        }
    }

    #[test]
    fn the_signer_must_be_whole_parts_of_the_subject() {
        let valve = "CN=Valve, O=Valve Corp., L=Bellevue, S=Washington, C=US";
        assert!(signer_matches(valve, "O=Valve Corp."));
        assert!(signer_matches(valve, "O=Valve Corp., C=US"));
        // L9-01 #14: the old substring match accepted these.
        assert!(!signer_matches(
            r#"CN="Evil O=Valve Corp.", O=Evil"#,
            "O=Valve Corp."
        ));
        assert!(!signer_matches(
            "CN=x, O=Valve Corp. Imitations",
            "O=Valve Corp."
        ));
        assert!(!signer_matches(valve, ""));
        assert_eq!(
            dn_parts(r#"CN="a, b", O=c"#),
            [r#"CN="a, b""#.to_string(), "O=c".to_string()]
        );
    }

    #[test]
    fn the_update_executable_must_be_inside_the_install() {
        let directory = std::env::temp_dir().join(format!(
            "heimdall-update-exe-{}-{}",
            std::process::id(),
            stamp()
        ));
        fs::create_dir_all(&directory).unwrap();
        let config = directory.join("update.toml");
        let write = |executable: &str| {
            fs::write(
                &config,
                format!(
                    "schema = 1\nsteamcmd = 'C:\\s\\steamcmd.exe'\ninstalls = 'C:\\i'\nchannel = 'C:\\i\\c.toml'\nbaseline = 'C:\\b'\nexecutable = '{executable}'\n"
                ),
            )
            .unwrap();
        };
        write(r"DedicatedServer64\SpaceEngineersDedicated.exe");
        assert!(UpdateConfig::load(&config).is_ok());
        for bad in [r"C:\Windows\System32\cmd.exe", r"..\other\x.exe", r"\x.exe"] {
            write(bad);
            let error = UpdateConfig::load(&config).err().unwrap_or_default();
            assert!(error.contains("inside the install"), "{bad}: {error}");
        }
        fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn finds_the_public_branch_build() {
        let output = r#"
"298740"
{
    "depots"
    {
        "branches"
        {
            "beta"
            {
                "buildid"		"111"
            }
            "public"
            {
                "buildid"		"26900000"
                "timeupdated"		"1795000000"
            }
        }
    }
}"#;
        assert_eq!(public_build(output).as_deref(), Some("26900000"));
        assert_eq!(public_build("no branches here"), None);
    }

    #[test]
    fn the_installed_steamcmd_is_signed_by_valve() {
        let path = Path::new(r"C:\SE\steamcmd\steamcmd.exe");
        if !path.is_file() {
            return;
        }
        let config = UpdateConfig {
            steamcmd: path.to_path_buf(),
            installs: PathBuf::from(r"C:\unused"),
            channel: PathBuf::from(r"C:\unused\channel.toml"),
            baseline: PathBuf::from(r"C:\unused"),
            min_free_bytes: 0,
            timeout: Duration::from_secs(60),
            signer: default_signer(),
            verify_signature: true,
            executable: default_executable(),
        };
        let digest = verify_signature(&config).unwrap();
        assert_eq!(digest.len(), 64);
        let wrong = UpdateConfig {
            signer: "O=Not Valve".into(),
            ..config
        };
        assert!(verify_signature(&wrong).unwrap_err().contains("refused"));
    }
}
