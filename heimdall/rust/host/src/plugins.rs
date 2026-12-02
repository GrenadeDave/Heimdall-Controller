//! Heimdall plugin deployment into a Keen launch.
//!
//! A per-instance `plugins = [...]` list in `supervisor.toml` names the
//! plugins to load. Before each launch the supervisor copies the needed DLLs
//! from the configured plugin directory into `<instance>\heimdall\plugins\`
//! (one folder, so every plugin resolves the same `Heimdall.Native.Shared.dll`
//! and `0Harmony.dll`), verifies each copy by SHA-256, passes one
//! `-plugin <dll>` per enabled plugin and sets each plugin's production
//! environment. The contracts come from the plugin sources:
//!
//! | Plugin | DLLs | Environment |
//! |---|---|---|
//! | `commands` | Commands, 0Harmony | `HEIMDALL_COMMANDS_ENGINE` = sha256(Sandbox.Game.dll), `HEIMDALL_COMMANDS_REPORT` |
//! | `backup` | Backup, Shared | `HEIMDALL_BACKUP_DIR`, `HEIMDALL_BACKUP_OBSERVATION` (the cleanup preview's input, `<instance>\heimdall\cleanup-observation.json`), optional `HEIMDALL_BACKUP_SCHEDULES` |
//! | `fence` | Fence, Shared, 0Harmony | `HEIMDALL_FENCE_MODE=channel`, `HEIMDALL_FENCE_ENGINE`, `HEIMDALL_FENCE_CHANNEL`, `HEIMDALL_FENCE_REPORT` |
//! | `destination` | Destination, Shared | `HEIMDALL_DEST_CHANNEL`, `HEIMDALL_DEST_NODE`, `HEIMDALL_DEST_REPORT` |
//! | `spawn` | Spawn, 0Harmony | `HEIMDALL_SPAWN_REPORT` (lab plugin; not for production) |
//! | `registry` | Registry | `HEIMDALL_REGISTRY_REPORT` (needs an enrolled boot: faction and identity sync) |
//! | `panel` | Panel, Heimdall.Sdk | `HEIMDALL_PANEL_REPORT` (the in-game player panel; needs `commands`; its owner switches come from the Controller, L7-07a) |
//! | `arcade` | Arcade, Heimdall.Sdk | `HEIMDALL_ARCADE_LOG` (arcade tokens; off unless listed; needs `commands`; switched on at the Controller, L8) |
//!
//! `HEIMDALL_BRIDGE_FILE` is set separately when the boot is enrolled.
//!
//! The client mod (L4-23): `client_mod = <Workshop ID>` at the top of
//! `supervisor.toml`, on its own, gives every player the Heimdall client mod.
//! Every instance that loads any Heimdall plugin then also gets:
//!
//! | Plugin | DLLs | Environment |
//! |---|---|---|
//! | `redirect` (added by `client_mod`) | Redirect, 0Harmony | `HEIMDALL_REDIRECT_MODE=inject`, `HEIMDALL_REDIRECT_FORMAT=heimdall`, `HEIMDALL_REDIRECT_MOD`, `HEIMDALL_REDIRECT_REPORT`: adds the client mod to the copy of the world a joining client downloads (never the server's session or saves) and sends nothing itself |
//!
//! Player transfer (L1-15) is one cluster switch, `player_transfer = true`,
//! off by default, which needs `client_mod`. It is never listed in `plugins`.
//! When it is on, every instance that loads any Heimdall plugin also gets:
//!
//! | Plugin | DLLs | Environment |
//! |---|---|---|
//! | `fence` | | `HEIMDALL_FENCE_WATCH=1`: boundary and gate crossings (F3) |
//! | `destination` | | `HEIMDALL_DEST_AUTO_GRANT=1`: policy grants for crossings (F3) |
//!
//! The Controller must run with `--player-transfer` too (Start-Heimdall
//! passes it when the switch is on). With the switch off nothing above is
//! staged or set.
//!
//! Third-party (SDK) plugins: `extra_plugins` names DLLs loaded with
//! `-plugin`, `extra_plugin_files` names DLLs they need beside them. Both are
//! staged into the same folder and verified by SHA-256 like Heimdall's own.

use serde::Serialize;
use sha2::{Digest, Sha256};
use std::fs;
use std::io::{self, Read};
use std::path::{Path, PathBuf};

const SHARED: &str = "Heimdall.Native.Shared.dll";
/// The Backup plugin's cleanup observation, under `<instance>\heimdall`.
pub const CLEANUP_OBSERVATION: &str = "cleanup-observation.json";
/// The Backup plugin's sun direction, under `<instance>\heimdall`.
pub const SUN_FILE: &str = "sun.json";
/// The Backup plugin's frame-time report, in each boot's run folder.
pub const FRAMES: &str = "frames.ndjson";
const HARMONY_LIB: &str = "0Harmony.dll";
/// The SDK the Panel and Arcade plugins are built on. Not reserved: a third-party SDK plugin may stage its own copy (the same v1 SDK).
const SDK: &str = "Heimdall.Sdk.dll";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Plugin {
    Commands,
    Backup,
    Fence,
    Destination,
    Spawn,
    Registry,
    Panel,
    /// Arcade tokens (L8): off unless a server's list names it.
    Arcade,
    /// Added by `client_mod` only (inject mode); never listed by name.
    Redirect,
}

impl Plugin {
    pub fn parse(name: &str) -> Result<Self, String> {
        Ok(match name {
            "commands" => Self::Commands,
            "backup" => Self::Backup,
            "fence" => Self::Fence,
            "destination" => Self::Destination,
            "spawn" => Self::Spawn,
            "registry" => Self::Registry,
            "panel" => Self::Panel,
            "arcade" => Self::Arcade,
            "redirect" => {
                return Err(
                    "redirect is not listed in plugins: set client_mod = <your published Heimdall client mod's Workshop ID> at the top of supervisor.toml"
                        .into(),
                );
            }
            _ => {
                return Err(format!(
                    "unknown plugin {name:?}; use commands, backup, fence, destination, spawn, registry, panel or arcade (a third-party plugin goes in extra_plugins)"
                ));
            }
        })
    }

    pub fn name(self) -> &'static str {
        match self {
            Self::Commands => "commands",
            Self::Backup => "backup",
            Self::Fence => "fence",
            Self::Destination => "destination",
            Self::Spawn => "spawn",
            Self::Registry => "registry",
            Self::Panel => "panel",
            Self::Arcade => "arcade",
            Self::Redirect => "redirect",
        }
    }

    fn assembly(self) -> &'static str {
        match self {
            Self::Commands => "Heimdall.Native.Commands.dll",
            Self::Backup => "Heimdall.Native.Backup.dll",
            Self::Fence => "Heimdall.Native.Fence.dll",
            Self::Destination => "Heimdall.Native.Destination.dll",
            Self::Spawn => "Heimdall.Native.Spawn.dll",
            Self::Registry => "Heimdall.Native.Registry.dll",
            Self::Panel => "Heimdall.Native.Panel.dll",
            Self::Arcade => "Heimdall.Native.Arcade.dll",
            Self::Redirect => "Heimdall.Native.Redirect.dll",
        }
    }

    fn dependencies(self) -> &'static [&'static str] {
        match self {
            Self::Commands | Self::Spawn => &[HARMONY_LIB],
            Self::Backup | Self::Destination => &[SHARED],
            Self::Fence => &[SHARED, HARMONY_LIB],
            Self::Registry => &[],
            Self::Panel | Self::Arcade => &[SDK],
            Self::Redirect => &[HARMONY_LIB],
        }
    }
}

/// The cluster's player-transfer switch (`player_transfer = true` with
/// `client_mod` in `supervisor.toml`), copied into each instance.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PlayerTransfer {
    /// The owner's published Heimdall client mod (Steam Workshop ID).
    pub client_mod: u64,
}

impl PluginSettings {
    /// The client mod every player downloads: `client_mod`, or the one the
    /// player-transfer switch carries (it always needs one).
    pub fn client_mod(&self) -> Option<u64> {
        self.client_mod
            .or(self.player_transfer.map(|switch| switch.client_mod))
            .filter(|id| *id != 0)
    }
}

/// Per-instance plugin settings from `supervisor.toml`.
#[derive(Debug, Clone, Default)]
pub struct PluginSettings {
    pub enabled: Vec<Plugin>,
    /// A release `manifest.json` (`heimdall.release.v1`): every Heimdall DLL
    /// staged must have the SHA-256 it lists under `plugins\<name>`.
    pub manifest: Option<PathBuf>,
    /// Third-party plugin DLLs (absolute), each loaded with `-plugin`.
    pub extra: Vec<PathBuf>,
    /// DLLs the third-party plugins need beside them (absolute).
    pub extra_files: Vec<PathBuf>,
    /// Optional SHA-256 pins for extra DLLs, by lower-case file name
    /// (`{ path, sha256 }` entries in `supervisor.toml`).
    pub extra_pins: std::collections::BTreeMap<String, String>,
    /// Backup archive directory; default `<instance>\heimdall\backups`.
    pub backup_dir: Option<PathBuf>,
    /// Optional `heimdall.backup.schedules/1` file for unattended backups.
    pub backup_schedules: Option<PathBuf>,
    /// Player transfer (L1-15): `None` = off, the default.
    pub player_transfer: Option<PlayerTransfer>,
    /// The owner's published Heimdall client mod (`client_mod`, L4-23). When
    /// set, Redirect is staged in inject mode on every instance that loads
    /// Heimdall plugins, so every joining player downloads the mod with the
    /// world, whether or not player transfer is on. Inject mode sends nothing.
    pub client_mod: Option<u64>,
    /// Transfers the Destination plugin runs at once (1-16); `None` = its
    /// default, 2.
    pub max_arrivals: Option<u32>,
    /// The world ID the Controller's Atlas expects (`sun_world`): when set, the
    /// Backup plugin keeps `<instance>\heimdall\sun.json` current.
    pub sun_world: Option<String>,
}

/// What a launch needs: `-plugin` paths and environment.
#[derive(Debug, Default)]
pub struct Staged {
    pub plugin_args: Vec<PathBuf>,
    pub environment: Vec<(String, String)>,
    pub files: Vec<StagedFile>,
}

#[derive(Debug, Clone, Serialize)]
pub struct StagedFile {
    pub name: String,
    pub sha256: String,
}

pub fn sha256_file(path: &Path) -> io::Result<String> {
    let mut file = fs::File::open(path)?;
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

fn plain(path: &Path) -> String {
    let text = path.display().to_string();
    text.strip_prefix(r"\\?\")
        .map(str::to_string)
        .unwrap_or(text)
}

/// Every DLL name Heimdall's own plugins stage.
fn heimdall_names() -> Vec<&'static str> {
    let all = [
        Plugin::Commands,
        Plugin::Backup,
        Plugin::Fence,
        Plugin::Destination,
        Plugin::Spawn,
        Plugin::Registry,
        Plugin::Panel,
        Plugin::Arcade,
        Plugin::Redirect,
    ];
    let mut names = vec![SHARED, HARMONY_LIB];
    names.extend(all.iter().map(|plugin| plugin.assembly()));
    names
}

/// Checks `extra_plugins` / `extra_plugin_files` when the config loads:
/// existing `.dll` files, unique file names, none named like a Heimdall DLL
/// (they share one folder).
pub fn check_extra(extra: &[PathBuf], files: &[PathBuf]) -> Result<(), String> {
    let reserved = heimdall_names();
    let mut seen: Vec<String> = Vec::new();
    for path in extra.iter().chain(files) {
        let name = path
            .file_name()
            .and_then(|name| name.to_str())
            .ok_or_else(|| format!("extra plugin path {} has no file name", path.display()))?;
        if !name.to_ascii_lowercase().ends_with(".dll") {
            return Err(format!("extra plugin {name} is not a .dll"));
        }
        if reserved.iter().any(|own| own.eq_ignore_ascii_case(name)) {
            return Err(format!(
                "extra plugin {name} has the name of a Heimdall DLL; use the plugins list for Heimdall's own"
            ));
        }
        if seen.iter().any(|other| other.eq_ignore_ascii_case(name)) {
            return Err(format!("extra plugin file name {name} is listed twice"));
        }
        if !path.is_file() {
            return Err(format!("extra plugin {} does not exist", path.display()));
        }
        seen.push(name.to_string());
    }
    Ok(())
}

/// `plugins\<name>` → SHA-256 from a release manifest.
fn release_hashes(path: &Path) -> Result<std::collections::HashMap<String, String>, String> {
    let bytes = fs::read(path).map_err(|error| {
        format!(
            "cannot read the release manifest {}: {error}",
            path.display()
        )
    })?;
    if bytes.len() > 4 << 20 {
        return Err("the release manifest is too large".into());
    }
    let text = String::from_utf8_lossy(&bytes);
    let value: serde_json::Value = serde_json::from_str(text.trim_start_matches('\u{feff}'))
        .map_err(|_| "the release manifest is not JSON".to_string())?;
    if value["schema"] != "heimdall.release.v1" {
        return Err("the release manifest has an unknown schema".into());
    }
    let mut hashes = std::collections::HashMap::new();
    for file in value["files"].as_array().into_iter().flatten() {
        if let (Some(path), Some(sha)) = (file["path"].as_str(), file["sha256"].as_str()) {
            hashes.insert(
                path.replace('/', "\\").to_ascii_lowercase(),
                sha.to_ascii_lowercase(),
            );
        }
    }
    Ok(hashes)
}

/// Copy `from` to `to` unless it already matches; verify by SHA-256. When
/// `pinned` is given (`(hash, where the pin comes from)`: the release
/// manifest, or a `sha256` in `supervisor.toml`) the staged copy itself must
/// have it. L9-01: checking only the source left a window between that check
/// and the copy in which a swapped DLL was staged and loaded; a mismatching
/// staged copy is removed.
fn stage_file_pinned(
    from: &Path,
    to: &Path,
    name: &str,
    folder: &str,
    pinned: Option<(&str, &str)>,
) -> Result<String, String> {
    let expected = sha256_file(from)
        .map_err(|error| format!("plugin file {name} is missing from {folder}: {error}"))?;
    if sha256_file(to).ok().as_deref() != Some(expected.as_str()) {
        let temp = to.with_file_name(format!(".{name}.tmp"));
        fs::copy(from, &temp)
            .and_then(|_| fs::rename(&temp, to))
            .map_err(|error| format!("cannot stage {name}: {error}"))?;
    }
    let actual = sha256_file(to).map_err(|error| format!("cannot verify {name}: {error}"))?;
    if actual != expected {
        return Err(format!("staged {name} does not match its source"));
    }
    if let Some((pinned, what)) = pinned
        && pinned != actual
    {
        let _ = fs::remove_file(to);
        return Err(format!(
            "staged {name} does not match {what}: it was changed after it was pinned"
        ));
    }
    Ok(actual)
}

/// Copy the enabled plugins' DLLs from `source` into
/// `<instance>\heimdall\plugins\`, verify them, and build the launch
/// arguments and environment. `install` is the runtime Keen runs from; its
/// `DedicatedServer64\Sandbox.Game.dll` pins the engine for Commands/Fence.
pub fn stage(
    settings: &PluginSettings,
    source: &Path,
    instance: &Path,
    install: &Path,
    run: &Path,
    node: &str,
) -> Result<Staged, String> {
    let mut staged = Staged::default();
    if settings.enabled.is_empty() && settings.extra.is_empty() {
        return Ok(staged);
    }
    let target = instance.join("heimdall").join("plugins");
    fs::create_dir_all(&target)
        .map_err(|error| format!("cannot create the plugin folder: {error}"))?;
    // client_mod (with or without player transfer) adds Redirect, in inject
    // mode, to every instance that loads Heimdall plugins.
    let mut enabled = settings.enabled.clone();
    if settings.client_mod().is_some()
        && !enabled.is_empty()
        && !enabled.contains(&Plugin::Redirect)
    {
        enabled.push(Plugin::Redirect);
    }
    let mut names: Vec<&str> = Vec::new();
    for plugin in &enabled {
        for name in std::iter::once(plugin.assembly()).chain(plugin.dependencies().iter().copied())
        {
            if !names.contains(&name) {
                names.push(name);
            }
        }
    }
    let source_name = source.display().to_string();
    let release = settings
        .manifest
        .as_deref()
        .map(release_hashes)
        .transpose()?;
    for name in names {
        let mut pinned = None;
        if let Some(release) = &release {
            let listed = release
                .get(&format!("plugins\\{}", name.to_ascii_lowercase()))
                .ok_or_else(|| format!("{name} is not in the release manifest"))?;
            let actual = sha256_file(&source.join(name)).map_err(|error| {
                format!("plugin file {name} is missing from {source_name}: {error}")
            })?;
            if &actual != listed {
                return Err(format!(
                    "{name} in {source_name} does not match the release manifest: it was changed after the release was built"
                ));
            }
            pinned = Some((listed.as_str(), "the release manifest"));
        }
        let actual = stage_file_pinned(
            &source.join(name),
            &target.join(name),
            name,
            &source_name,
            pinned,
        )?;
        staged.files.push(StagedFile {
            name: name.to_string(),
            sha256: actual,
        });
    }
    let mut extra_args = Vec::new();
    for (path, load) in settings
        .extra
        .iter()
        .map(|path| (path, true))
        .chain(settings.extra_files.iter().map(|path| (path, false)))
    {
        let name = path
            .file_name()
            .and_then(|name| name.to_str())
            .ok_or("an extra plugin path has no file name")?;
        let folder = path
            .parent()
            .map(|parent| parent.display().to_string())
            .unwrap_or_default();
        let pinned = settings.extra_pins.get(&name.to_ascii_lowercase());
        if let Some(pinned) = pinned {
            let actual = sha256_file(path)
                .map_err(|error| format!("plugin file {name} is missing from {folder}: {error}"))?;
            if &actual != pinned {
                return Err(format!(
                    "{name} in {folder} does not match its sha256 in supervisor.toml"
                ));
            }
        }
        let actual = stage_file_pinned(
            path,
            &target.join(name),
            name,
            &folder,
            pinned.map(|pinned| (pinned.as_str(), "its sha256 in supervisor.toml")),
        )?;
        staged.files.push(StagedFile {
            name: name.to_string(),
            sha256: actual,
        });
        if load {
            extra_args.push(target.join(name));
        }
    }
    // L9-01 #14: a DLL staged for an earlier boot (a plugin since turned
    // off, an extra since removed) is deleted, so the folder holds only what
    // this boot verified. Temp files from an interrupted copy go too.
    let mut pruned = Vec::new();
    for entry in fs::read_dir(&target).into_iter().flatten().flatten() {
        let name = entry.file_name().to_string_lossy().to_string();
        let lower = name.to_ascii_lowercase();
        let stale_dll = lower.ends_with(".dll")
            && !staged
                .files
                .iter()
                .any(|file| file.name.eq_ignore_ascii_case(&name));
        let stale_temp = name.starts_with('.') && lower.ends_with(".tmp");
        if (stale_dll || stale_temp)
            && entry.file_type().is_ok_and(|kind| kind.is_file())
            && fs::remove_file(entry.path()).is_ok()
        {
            pruned.push(name);
        }
    }
    let needs_engine = settings
        .enabled
        .iter()
        .any(|plugin| matches!(plugin, Plugin::Commands | Plugin::Fence));
    let engine = if needs_engine {
        let dll = install.join("DedicatedServer64").join("Sandbox.Game.dll");
        Some(sha256_file(&dll).map_err(|error| {
            format!("cannot hash {} for the engine pin: {error}", dll.display())
        })?)
    } else {
        None
    };
    let heimdall = instance.join("heimdall");
    let channel = heimdall.join("channel");
    let mut env = |key: &str, value: String| staged.environment.push((key.to_string(), value));
    for plugin in &enabled {
        match plugin {
            Plugin::Commands => {
                env(
                    "HEIMDALL_COMMANDS_ENGINE",
                    engine.clone().unwrap_or_default(),
                );
                env(
                    "HEIMDALL_COMMANDS_REPORT",
                    plain(&run.join("commands.ndjson")),
                );
            }
            Plugin::Backup => {
                let directory = settings
                    .backup_dir
                    .clone()
                    .unwrap_or_else(|| heimdall.join("backups"));
                fs::create_dir_all(&directory)
                    .map_err(|error| format!("cannot create the backup folder: {error}"))?;
                env("HEIMDALL_BACKUP_DIR", plain(&directory));
                // Read-only, every 5 minutes: what the Controller's cleanup
                // preview shows for this server.
                env(
                    "HEIMDALL_BACKUP_OBSERVATION",
                    plain(&heimdall.join(CLEANUP_OBSERVATION)),
                );
                // Frame times every 10 s (p50/p95/p99/max), for the status
                // page and the CPU planner's benchmarks.
                env("HEIMDALL_BACKUP_FRAMES", plain(&run.join(FRAMES)));
                // The sun direction for the Controller's Atlas view
                // (`--atlas-sun` / `--lobby-sun` read this file).
                if let Some(world) = &settings.sun_world {
                    env("HEIMDALL_BACKUP_SUN", plain(&heimdall.join(SUN_FILE)));
                    env("HEIMDALL_BACKUP_SUN_WORLD", world.clone());
                }
                if let Some(schedules) = &settings.backup_schedules {
                    env("HEIMDALL_BACKUP_SCHEDULES", plain(schedules));
                }
            }
            Plugin::Fence => {
                fs::create_dir_all(&channel)
                    .map_err(|error| format!("cannot create the transfer channel: {error}"))?;
                env("HEIMDALL_FENCE_MODE", "channel".into());
                env("HEIMDALL_FENCE_ENGINE", engine.clone().unwrap_or_default());
                env("HEIMDALL_FENCE_CHANNEL", plain(&channel));
                env("HEIMDALL_FENCE_REPORT", plain(&run.join("fence.ndjson")));
                if settings.player_transfer.is_some() {
                    env("HEIMDALL_FENCE_WATCH", "1".into());
                }
            }
            Plugin::Destination => {
                fs::create_dir_all(&channel)
                    .map_err(|error| format!("cannot create the transfer channel: {error}"))?;
                env("HEIMDALL_DEST_CHANNEL", plain(&channel));
                env("HEIMDALL_DEST_NODE", node.to_string());
                env(
                    "HEIMDALL_DEST_REPORT",
                    plain(&run.join("destination.ndjson")),
                );
                if settings.player_transfer.is_some() {
                    env("HEIMDALL_DEST_AUTO_GRANT", "1".into());
                }
                if let Some(cap) = settings.max_arrivals {
                    env("HEIMDALL_DEST_MAX_ARRIVALS", cap.to_string());
                }
            }
            Plugin::Spawn => {
                env("HEIMDALL_SPAWN_REPORT", plain(&run.join("spawn.ndjson")));
            }
            Plugin::Registry => {
                env(
                    "HEIMDALL_REGISTRY_REPORT",
                    plain(&run.join("registry.ndjson")),
                );
            }
            Plugin::Panel => {
                env("HEIMDALL_PANEL_REPORT", plain(&run.join("panel.ndjson")));
            }
            Plugin::Arcade => {
                env("HEIMDALL_ARCADE_LOG", plain(&run.join("arcade.ndjson")));
            }
            Plugin::Redirect => {
                // Inject only: the mod is added to the world joining clients
                // download, and nothing is ever sent. Moves (player transfer)
                // come from the Controller through Destination, not Redirect.
                let client_mod = settings.client_mod().unwrap_or_default();
                env("HEIMDALL_REDIRECT_MODE", "inject".into());
                env("HEIMDALL_REDIRECT_FORMAT", "heimdall".into());
                env("HEIMDALL_REDIRECT_MOD", client_mod.to_string());
                env(
                    "HEIMDALL_REDIRECT_REPORT",
                    plain(&run.join("redirect.ndjson")),
                );
            }
        }
        staged.plugin_args.push(target.join(plugin.assembly()));
    }
    staged.plugin_args.extend(extra_args);
    let manifest = serde_json::json!({
        "schema": "heimdall.plugin-stage.v1",
        "plugins": enabled.iter().map(|plugin| plugin.name()).collect::<Vec<_>>(),
        "playerTransfer": settings.player_transfer.is_some(),
        "clientMod": settings.client_mod().map(|id| id.to_string()),
        "extraPlugins": settings.extra.iter().map(|path| plain(path)).collect::<Vec<_>>(),
        "files": staged.files,
        "pruned": pruned,
        "engineSha256": engine,
    });
    let _ = fs::write(
        run.join("plugins.json"),
        serde_json::to_vec_pretty(&manifest).unwrap_or_default(),
    );
    Ok(staged)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scratch(label: &str) -> PathBuf {
        let path = std::env::temp_dir().join(format!(
            "heimdall-plugins-{label}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir_all(&path).unwrap();
        path
    }

    #[test]
    fn stages_one_shared_copy_and_sets_each_plugins_environment() {
        let root = scratch("stage");
        let source = root.join("dist");
        fs::create_dir_all(&source).unwrap();
        for name in [
            "Heimdall.Native.Commands.dll",
            "Heimdall.Native.Backup.dll",
            "Heimdall.Native.Fence.dll",
            "Heimdall.Native.Destination.dll",
            SHARED,
            HARMONY_LIB,
        ] {
            fs::write(source.join(name), name.as_bytes()).unwrap();
        }
        let install = root.join("runtime");
        fs::create_dir_all(install.join("DedicatedServer64")).unwrap();
        fs::write(
            install.join("DedicatedServer64/Sandbox.Game.dll"),
            b"engine",
        )
        .unwrap();
        let instance = root.join("instance");
        let run = instance.join("heimdall-run-1");
        fs::create_dir_all(&run).unwrap();
        let settings = PluginSettings {
            enabled: vec![
                Plugin::Commands,
                Plugin::Backup,
                Plugin::Fence,
                Plugin::Destination,
            ],
            ..Default::default()
        };
        let staged = stage(&settings, &source, &instance, &install, &run, "alpha").unwrap();
        assert_eq!(staged.plugin_args.len(), 4);
        assert_eq!(
            staged.files.len(),
            6,
            "Shared and 0Harmony staged once each"
        );
        let env: std::collections::HashMap<_, _> = staged.environment.iter().cloned().collect();
        let engine = sha256_file(&install.join("DedicatedServer64/Sandbox.Game.dll")).unwrap();
        assert_eq!(env["HEIMDALL_COMMANDS_ENGINE"], engine);
        assert_eq!(env["HEIMDALL_FENCE_ENGINE"], engine);
        assert_eq!(env["HEIMDALL_FENCE_MODE"], "channel");
        assert_eq!(env["HEIMDALL_DEST_NODE"], "alpha");
        assert!(env["HEIMDALL_BACKUP_DIR"].ends_with(r"heimdall\backups"));
        assert!(env["HEIMDALL_BACKUP_OBSERVATION"].ends_with(r"heimdall\cleanup-observation.json"));
        assert!(env["HEIMDALL_BACKUP_FRAMES"].ends_with("frames.ndjson"));
        assert!(
            !env.contains_key("HEIMDALL_BACKUP_SUN"),
            "no sun without sun_world"
        );
        let sunny = PluginSettings {
            sun_world: Some("0123abcd".into()),
            ..settings.clone()
        };
        let staged = stage(&sunny, &source, &instance, &install, &run, "alpha").unwrap();
        let env: std::collections::HashMap<_, _> = staged.environment.iter().cloned().collect();
        assert!(env["HEIMDALL_BACKUP_SUN"].ends_with(r"heimdall\sun.json"));
        assert_eq!(env["HEIMDALL_BACKUP_SUN_WORLD"], "0123abcd");
        assert!(
            instance
                .join("heimdall/plugins/Heimdall.Native.Shared.dll")
                .is_file()
        );
        assert!(run.join("plugins.json").is_file());
        // A changed source is re-staged; a missing one refuses the launch.
        fs::write(source.join("Heimdall.Native.Commands.dll"), b"v2").unwrap();
        stage(&settings, &source, &instance, &install, &run, "alpha").unwrap();
        assert_eq!(
            fs::read(instance.join("heimdall/plugins/Heimdall.Native.Commands.dll")).unwrap(),
            b"v2"
        );
        fs::remove_file(source.join(SHARED)).unwrap();
        assert!(
            stage(&settings, &source, &instance, &install, &run, "alpha")
                .unwrap_err()
                .contains("missing")
        );
        assert!(Plugin::parse("probe").is_err());
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn pinned_extras_only_instances_and_stale_dlls() {
        let root = scratch("pinned");
        let sdk = root.join("sdk");
        fs::create_dir_all(&sdk).unwrap();
        fs::write(sdk.join("Acme.Plugin.dll"), b"acme").unwrap();
        let instance = root.join("instance");
        let run = instance.join("run");
        fs::create_dir_all(&run).unwrap();
        let target = instance.join("heimdall/plugins");
        // Left from an earlier boot: a plugin since turned off and a temp.
        fs::create_dir_all(&target).unwrap();
        fs::write(target.join("Heimdall.Native.Spawn.dll"), b"old").unwrap();
        fs::write(target.join(".Gone.Plugin.dll.tmp"), b"half").unwrap();
        let good = sha256_file(&sdk.join("Acme.Plugin.dll")).unwrap();
        // L9-01 #12: only extras, no Heimdall plugins and no plugin_dir.
        let mut settings = PluginSettings {
            extra: vec![sdk.join("Acme.Plugin.dll")],
            ..Default::default()
        };
        settings
            .extra_pins
            .insert("acme.plugin.dll".into(), good.clone());
        let staged = stage(&settings, Path::new(""), &instance, &root, &run, "alpha").unwrap();
        assert_eq!(staged.plugin_args, [target.join("Acme.Plugin.dll")]);
        assert!(
            !target.join("Heimdall.Native.Spawn.dll").exists(),
            "stale DLL pruned"
        );
        assert!(
            !target.join(".Gone.Plugin.dll.tmp").exists(),
            "stale temp pruned"
        );
        let report: serde_json::Value =
            serde_json::from_slice(&fs::read(run.join("plugins.json")).unwrap()).unwrap();
        assert_eq!(report["pruned"].as_array().unwrap().len(), 2, "{report}");

        // A changed DLL no longer matches its pin and is not staged.
        fs::write(sdk.join("Acme.Plugin.dll"), b"evil").unwrap();
        let error = stage(&settings, Path::new(""), &instance, &root, &run, "alpha").unwrap_err();
        assert!(error.contains("sha256 in supervisor.toml"), "{error}");
        // Unpinned, the same DLL is staged as before.
        settings.extra_pins.clear();
        assert!(stage(&settings, Path::new(""), &instance, &root, &run, "alpha").is_ok());
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn stages_registry_and_third_party_plugins_after_heimdalls_own() {
        let root = scratch("extra");
        let source = root.join("dist");
        let sdk = root.join("sdk");
        fs::create_dir_all(&source).unwrap();
        fs::create_dir_all(&sdk).unwrap();
        fs::write(source.join("Heimdall.Native.Registry.dll"), b"registry").unwrap();
        fs::write(sdk.join("Acme.Plugin.dll"), b"acme").unwrap();
        fs::write(sdk.join("Acme.Helpers.dll"), b"helpers").unwrap();
        let instance = root.join("instance");
        let run = instance.join("run");
        fs::create_dir_all(&run).unwrap();
        let settings = PluginSettings {
            enabled: vec![Plugin::Registry],
            extra: vec![sdk.join("Acme.Plugin.dll")],
            extra_files: vec![sdk.join("Acme.Helpers.dll")],
            ..Default::default()
        };
        check_extra(&settings.extra, &settings.extra_files).unwrap();
        let staged = stage(&settings, &source, &instance, &root, &run, "alpha").unwrap();
        let target = instance.join("heimdall/plugins");
        // Heimdall's own first, then the SDK plugin; helpers are not loaded.
        assert_eq!(
            staged.plugin_args,
            [
                target.join("Heimdall.Native.Registry.dll"),
                target.join("Acme.Plugin.dll")
            ]
        );
        assert_eq!(
            fs::read(target.join("Acme.Helpers.dll")).unwrap(),
            b"helpers"
        );
        let env: std::collections::HashMap<_, _> = staged.environment.iter().cloned().collect();
        assert!(env["HEIMDALL_REGISTRY_REPORT"].ends_with("registry.ndjson"));
        assert_eq!(Plugin::parse("registry").unwrap(), Plugin::Registry);

        // Refused: not a DLL, a Heimdall name, a duplicate name, a missing file.
        fs::write(sdk.join("notes.txt"), b"x").unwrap();
        assert!(
            check_extra(&[sdk.join("notes.txt")], &[])
                .unwrap_err()
                .contains("not a .dll")
        );
        fs::write(sdk.join("0Harmony.dll"), b"x").unwrap();
        assert!(
            check_extra(&[sdk.join("0Harmony.dll")], &[])
                .unwrap_err()
                .contains("Heimdall DLL")
        );
        assert!(
            check_extra(
                &[sdk.join("Acme.Plugin.dll")],
                &[sdk.join("ACME.PLUGIN.DLL")]
            )
            .unwrap_err()
            .contains("twice")
        );
        assert!(
            check_extra(&[sdk.join("Gone.dll")], &[])
                .unwrap_err()
                .contains("does not exist")
        );
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn stages_arcade_only_when_listed_with_its_sdk_and_log() {
        let root = scratch("arcade");
        let source = root.join("plugins");
        fs::create_dir_all(&source).unwrap();
        for (name, bytes) in [
            ("Heimdall.Native.Commands.dll", &b"commands"[..]),
            (HARMONY_LIB, &b"heimdall"[..]),
            ("Heimdall.Native.Arcade.dll", &b"arcade"[..]),
            (SDK, &b"sdk"[..]),
        ] {
            fs::write(source.join(name), bytes).unwrap();
        }
        let manifest = root.join("manifest.json");
        let list: Vec<_> = [
            "Heimdall.Native.Commands.dll",
            HARMONY_LIB,
            "Heimdall.Native.Arcade.dll",
            SDK,
        ]
        .iter()
        .map(|name| {
            serde_json::json!({"path": format!("plugins\\{name}"),
                "sha256": sha256_file(&source.join(name)).unwrap()})
        })
        .collect();
        fs::write(
            &manifest,
            serde_json::json!({"schema": "heimdall.release.v1", "files": list}).to_string(),
        )
        .unwrap();
        // Commands pins the engine it runs on.
        fs::create_dir_all(root.join("DedicatedServer64")).unwrap();
        fs::write(root.join("DedicatedServer64/Sandbox.Game.dll"), b"engine").unwrap();
        let instance = root.join("instance");
        let run = instance.join("run");
        fs::create_dir_all(&run).unwrap();
        let target = instance.join("heimdall/plugins");

        // Not listed: nothing of Arcade's is staged or set.
        let off = PluginSettings {
            enabled: vec![Plugin::Commands],
            manifest: Some(manifest.clone()),
            ..Default::default()
        };
        let staged = stage(&off, &source, &instance, &root, &run, "alpha").unwrap();
        assert_eq!(
            staged.plugin_args,
            [target.join("Heimdall.Native.Commands.dll")]
        );
        assert!(!target.join("Heimdall.Native.Arcade.dll").exists());
        assert!(
            !staged
                .environment
                .iter()
                .any(|(key, _)| key.starts_with("HEIMDALL_ARCADE"))
        );

        // Listed after commands: both load in one list, the SDK beside them.
        let on = PluginSettings {
            enabled: vec![Plugin::Commands, Plugin::Arcade],
            manifest: Some(manifest),
            ..Default::default()
        };
        let staged = stage(&on, &source, &instance, &root, &run, "alpha").unwrap();
        assert_eq!(
            staged.plugin_args,
            [
                target.join("Heimdall.Native.Commands.dll"),
                target.join("Heimdall.Native.Arcade.dll")
            ]
        );
        assert_eq!(fs::read(target.join(SDK)).unwrap(), b"sdk");
        let env: std::collections::HashMap<_, _> = staged.environment.iter().cloned().collect();
        assert!(env["HEIMDALL_ARCADE_LOG"].ends_with("arcade.ndjson"));
        assert_eq!(Plugin::parse("arcade").unwrap(), Plugin::Arcade);
        assert_eq!(Plugin::Arcade.name(), "arcade");
        // Its DLL name is reserved for Heimdall's own copy.
        assert!(heimdall_names().contains(&"Heimdall.Native.Arcade.dll"));
    }

    #[test]
    fn stages_panel_with_its_sdk_beside_it() {
        let root = scratch("panel");
        let source = root.join("plugins");
        let acme = root.join("acme");
        fs::create_dir_all(&source).unwrap();
        fs::create_dir_all(&acme).unwrap();
        fs::write(source.join("Heimdall.Native.Panel.dll"), b"panel").unwrap();
        fs::write(source.join(SDK), b"sdk").unwrap();
        let instance = root.join("instance");
        let run = instance.join("run");
        fs::create_dir_all(&run).unwrap();
        let manifest = root.join("manifest.json");
        let files = |sdk: &str| {
            let mut list = vec![
                serde_json::json!({"path": "plugins\\Heimdall.Native.Panel.dll", "bytes": 5,
                "sha256": sha256_file(&source.join("Heimdall.Native.Panel.dll")).unwrap()}),
            ];
            if !sdk.is_empty() {
                list.push(serde_json::json!({"path": "plugins\\Heimdall.Sdk.dll", "bytes": 3, "sha256": sdk}));
            }
            fs::write(
                &manifest,
                serde_json::json!({"schema": "heimdall.release.v1", "files": list}).to_string(),
            )
            .unwrap();
        };
        let settings = PluginSettings {
            enabled: vec![Plugin::Panel],
            manifest: Some(manifest.clone()),
            ..Default::default()
        };
        files(&sha256_file(&source.join(SDK)).unwrap());
        let staged = stage(&settings, &source, &instance, &root, &run, "alpha").unwrap();
        let target = instance.join("heimdall/plugins");
        // The SDK is staged beside Panel but not loaded as a plugin.
        assert_eq!(
            staged.plugin_args,
            [target.join("Heimdall.Native.Panel.dll")]
        );
        assert_eq!(fs::read(target.join(SDK)).unwrap(), b"sdk");
        let env: std::collections::HashMap<_, _> = staged.environment.iter().cloned().collect();
        assert!(env["HEIMDALL_PANEL_REPORT"].ends_with("panel.ndjson"));
        assert_eq!(Plugin::parse("panel").unwrap(), Plugin::Panel);
        assert_eq!(Plugin::Panel.name(), "panel");
        // The release manifest must list the SDK too.
        files("");
        assert!(
            stage(&settings, &source, &instance, &root, &run, "alpha")
                .unwrap_err()
                .contains("Heimdall.Sdk.dll is not in the release manifest")
        );
        // A third-party SDK plugin may still bring its own copy of the SDK.
        fs::write(acme.join("Acme.Plugin.dll"), b"acme").unwrap();
        fs::write(acme.join(SDK), b"sdk").unwrap();
        check_extra(&[acme.join("Acme.Plugin.dll")], &[acme.join(SDK)]).unwrap();
        // Panel's own DLL name is reserved.
        fs::write(acme.join("Heimdall.Native.Panel.dll"), b"x").unwrap();
        assert!(
            check_extra(&[acme.join("Heimdall.Native.Panel.dll")], &[])
                .unwrap_err()
                .contains("Heimdall DLL")
        );
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn a_dll_swapped_between_the_manifest_check_and_the_copy_is_not_staged() {
        // L9-01: the source passed the manifest check, then was replaced
        // before the copy. The staged copy is checked against the manifest
        // itself, refused, and removed.
        let root = scratch("manifest-swap");
        let source = root.join("Heimdall.Native.Registry.dll");
        let target = root.join("staged.dll");
        fs::write(&source, b"registry").unwrap();
        let listed = sha256_file(&source).unwrap();
        fs::write(&source, b"planted").unwrap();
        let error = stage_file_pinned(
            &source,
            &target,
            "Heimdall.Native.Registry.dll",
            "plugins",
            Some((&listed, "the release manifest")),
        )
        .unwrap_err();
        assert!(
            error.contains("does not match the release manifest"),
            "{error}"
        );
        assert!(!target.exists(), "the planted copy must not stay staged");
        // The genuine bytes stage.
        fs::write(&source, b"registry").unwrap();
        let staged = stage_file_pinned(
            &source,
            &target,
            "Heimdall.Native.Registry.dll",
            "plugins",
            Some((&listed, "the release manifest")),
        )
        .unwrap();
        assert_eq!(staged, listed);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn refuses_a_heimdall_dll_that_differs_from_the_release_manifest() {
        let root = scratch("manifest");
        let source = root.join("plugins");
        fs::create_dir_all(&source).unwrap();
        fs::write(source.join("Heimdall.Native.Registry.dll"), b"registry").unwrap();
        let good = sha256_file(&source.join("Heimdall.Native.Registry.dll")).unwrap();
        let manifest = root.join("manifest.json");
        let write_manifest = |sha: &str| {
            let body = serde_json::json!({
                "schema": "heimdall.release.v1",
                "files": [{"path": "plugins\\Heimdall.Native.Registry.dll", "bytes": 8, "sha256": sha}],
            });
            fs::write(&manifest, body.to_string()).unwrap();
        };
        let instance = root.join("instance");
        let run = instance.join("run");
        fs::create_dir_all(&run).unwrap();
        let settings = PluginSettings {
            enabled: vec![Plugin::Registry],
            manifest: Some(manifest.clone()),
            ..Default::default()
        };
        write_manifest(&good);
        stage(&settings, &source, &instance, &root, &run, "alpha").unwrap();
        // A DLL swapped after the release was built is refused.
        fs::write(source.join("Heimdall.Native.Registry.dll"), b"planted").unwrap();
        let error = stage(&settings, &source, &instance, &root, &run, "alpha").unwrap_err();
        assert!(
            error.contains("does not match the release manifest"),
            "{error}"
        );
        // A DLL the manifest does not list is refused too.
        write_manifest(&good);
        let mut other = settings.clone();
        other.enabled = vec![Plugin::Commands];
        fs::write(source.join("Heimdall.Native.Commands.dll"), b"c").unwrap();
        fs::write(source.join(HARMONY_LIB), b"h").unwrap();
        let error = stage(&other, &source, &instance, &root, &run, "alpha").unwrap_err();
        assert!(error.contains("not in the release manifest"), "{error}");
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn client_mod_alone_serves_the_mod_and_turns_nothing_else_on() {
        // L4-23: every player gets the Heimdall client mod, with player
        // transfer off. Redirect is staged in inject mode only: no target,
        // no send delay, and none of player transfer's crossing settings.
        let root = scratch("client-mod");
        let source = root.join("plugins");
        fs::create_dir_all(&source).unwrap();
        for name in [
            "Heimdall.Native.Commands.dll",
            "Heimdall.Native.Fence.dll",
            "Heimdall.Native.Destination.dll",
            "Heimdall.Native.Redirect.dll",
            SHARED,
            HARMONY_LIB,
        ] {
            fs::write(source.join(name), name.as_bytes()).unwrap();
        }
        fs::create_dir_all(root.join("DedicatedServer64")).unwrap();
        fs::write(root.join("DedicatedServer64/Sandbox.Game.dll"), b"engine").unwrap();
        let instance = root.join("instance");
        let run = instance.join("run");
        fs::create_dir_all(&run).unwrap();
        let target = instance.join("heimdall/plugins");
        let settings = PluginSettings {
            enabled: vec![Plugin::Commands, Plugin::Fence, Plugin::Destination],
            client_mod: Some(3_456_789_012),
            ..Default::default()
        };
        assert_eq!(settings.player_transfer, None);
        let staged = stage(&settings, &source, &instance, &root, &run, "alpha").unwrap();
        assert_eq!(
            staged.plugin_args,
            [
                target.join("Heimdall.Native.Commands.dll"),
                target.join("Heimdall.Native.Fence.dll"),
                target.join("Heimdall.Native.Destination.dll"),
                target.join("Heimdall.Native.Redirect.dll")
            ]
        );
        let env: std::collections::HashMap<_, _> = staged.environment.iter().cloned().collect();
        assert_eq!(env["HEIMDALL_REDIRECT_MODE"], "inject");
        assert_eq!(env["HEIMDALL_REDIRECT_FORMAT"], "heimdall");
        assert_eq!(env["HEIMDALL_REDIRECT_MOD"], "3456789012");
        assert!(env["HEIMDALL_REDIRECT_REPORT"].ends_with("redirect.ndjson"));
        // Nothing that moves or sends a player: no Redirect target or delay
        // (send mode's settings), no crossing watch, no automatic grants.
        for key in [
            "HEIMDALL_REDIRECT_TO",
            "HEIMDALL_REDIRECT_AFTER",
            "HEIMDALL_FENCE_WATCH",
            "HEIMDALL_DEST_AUTO_GRANT",
        ] {
            assert!(!env.contains_key(key), "{key} is set with only client_mod");
        }
        let record: serde_json::Value =
            serde_json::from_slice(&fs::read(run.join("plugins.json")).unwrap()).unwrap();
        assert_eq!(record["playerTransfer"], false);
        assert_eq!(record["clientMod"], "3456789012");
        assert_eq!(
            record["plugins"],
            serde_json::json!(["commands", "fence", "destination", "redirect"])
        );

        // An instance with no Heimdall plugins gets no Redirect either.
        let bare = PluginSettings {
            client_mod: Some(3_456_789_012),
            ..Default::default()
        };
        let staged = stage(&bare, &source, &root.join("other"), &root, &run, "beta").unwrap();
        assert!(staged.plugin_args.is_empty());
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn the_player_transfer_switch_adds_redirect_and_the_crossing_settings() {
        let root = scratch("player-transfer");
        let source = root.join("plugins");
        fs::create_dir_all(&source).unwrap();
        for name in [
            "Heimdall.Native.Fence.dll",
            "Heimdall.Native.Destination.dll",
            "Heimdall.Native.Redirect.dll",
            SHARED,
            HARMONY_LIB,
        ] {
            fs::write(source.join(name), name.as_bytes()).unwrap();
        }
        fs::create_dir_all(root.join("DedicatedServer64")).unwrap();
        fs::write(root.join("DedicatedServer64/Sandbox.Game.dll"), b"engine").unwrap();
        let instance = root.join("instance");
        let run = instance.join("run");
        fs::create_dir_all(&run).unwrap();
        let target = instance.join("heimdall/plugins");
        let base = PluginSettings {
            enabled: vec![Plugin::Fence, Plugin::Destination],
            ..Default::default()
        };

        // Off (the default): no Redirect, none of the crossing settings.
        let off = stage(&base, &source, &instance, &root, &run, "alpha").unwrap();
        let env: std::collections::HashMap<_, _> = off.environment.iter().cloned().collect();
        assert_eq!(
            off.plugin_args,
            [
                target.join("Heimdall.Native.Fence.dll"),
                target.join("Heimdall.Native.Destination.dll")
            ]
        );
        for key in [
            "HEIMDALL_FENCE_WATCH",
            "HEIMDALL_DEST_AUTO_GRANT",
            "HEIMDALL_REDIRECT_MODE",
            "HEIMDALL_REDIRECT_MOD",
        ] {
            assert!(!env.contains_key(key), "{key} is set with the switch off");
        }
        assert!(off.files.iter().all(|file| !file.name.contains("Redirect")));
        let record: serde_json::Value =
            serde_json::from_slice(&fs::read(run.join("plugins.json")).unwrap()).unwrap();
        assert_eq!(record["playerTransfer"], false);

        // On: Redirect after the listed plugins, in inject mode with the mod.
        let on = PluginSettings {
            player_transfer: Some(PlayerTransfer {
                client_mod: 3_456_789_012,
            }),
            ..base.clone()
        };
        let staged = stage(&on, &source, &instance, &root, &run, "alpha").unwrap();
        assert_eq!(
            staged.plugin_args,
            [
                target.join("Heimdall.Native.Fence.dll"),
                target.join("Heimdall.Native.Destination.dll"),
                target.join("Heimdall.Native.Redirect.dll")
            ]
        );
        assert_eq!(
            fs::read(target.join("Heimdall.Native.Redirect.dll")).unwrap(),
            b"Heimdall.Native.Redirect.dll"
        );
        let env: std::collections::HashMap<_, _> = staged.environment.iter().cloned().collect();
        assert_eq!(env["HEIMDALL_FENCE_WATCH"], "1");
        assert_eq!(env["HEIMDALL_DEST_AUTO_GRANT"], "1");
        assert!(!env.contains_key("HEIMDALL_DEST_MAX_ARRIVALS"));
        assert_eq!(env["HEIMDALL_REDIRECT_MODE"], "inject");
        assert_eq!(env["HEIMDALL_REDIRECT_FORMAT"], "heimdall");
        assert_eq!(env["HEIMDALL_REDIRECT_MOD"], "3456789012");
        assert!(env["HEIMDALL_REDIRECT_REPORT"].ends_with("redirect.ndjson"));
        // The lab attempt switch is never set: arrivals carry their attempt.
        assert!(!env.contains_key("HEIMDALL_DEST_ATTEMPT"));
        let record: serde_json::Value =
            serde_json::from_slice(&fs::read(run.join("plugins.json")).unwrap()).unwrap();
        assert_eq!(record["playerTransfer"], true);
        assert_eq!(
            record["plugins"],
            serde_json::json!(["fence", "destination", "redirect"])
        );

        // The arrivals cap, when the instance sets one.
        let capped = PluginSettings {
            max_arrivals: Some(4),
            ..base.clone()
        };
        let staged = stage(&capped, &source, &instance, &root, &run, "alpha").unwrap();
        let env: std::collections::HashMap<_, _> = staged.environment.iter().cloned().collect();
        assert_eq!(env["HEIMDALL_DEST_MAX_ARRIVALS"], "4");

        // An instance with no Heimdall plugins gets nothing from the switch.
        let bare = PluginSettings {
            player_transfer: on.player_transfer,
            ..Default::default()
        };
        let nothing = stage(&bare, &source, &instance, &root, &run, "alpha").unwrap();
        assert!(nothing.plugin_args.is_empty() && nothing.environment.is_empty());

        // A release manifest must list Redirect when the switch is on.
        let manifest = root.join("manifest.json");
        let listed = |names: &[&str]| {
            let files = names
                .iter()
                .map(|name| {
                    serde_json::json!({"path": format!("plugins\\{name}"),
                    "sha256": sha256_file(&source.join(name)).unwrap()})
                })
                .collect::<Vec<_>>();
            fs::write(
                &manifest,
                serde_json::json!({"schema": "heimdall.release.v1", "files": files}).to_string(),
            )
            .unwrap();
        };
        listed(&[
            "Heimdall.Native.Fence.dll",
            "Heimdall.Native.Destination.dll",
            SHARED,
            HARMONY_LIB,
        ]);
        let released = PluginSettings {
            manifest: Some(manifest.clone()),
            ..on.clone()
        };
        let error = stage(&released, &source, &instance, &root, &run, "alpha").unwrap_err();
        assert!(
            error.contains("Heimdall.Native.Redirect.dll is not in the release manifest"),
            "{error}"
        );

        // Redirect is never listed by name, and its DLL name is reserved.
        let refused = Plugin::parse("redirect").unwrap_err();
        assert!(refused.contains("set client_mod"), "{refused}");
        let acme = root.join("acme");
        fs::create_dir_all(&acme).unwrap();
        fs::write(acme.join("Heimdall.Native.Redirect.dll"), b"x").unwrap();
        assert!(check_extra(&[acme.join("Heimdall.Native.Redirect.dll")], &[]).is_err());
        fs::remove_dir_all(root).unwrap();
    }
}
