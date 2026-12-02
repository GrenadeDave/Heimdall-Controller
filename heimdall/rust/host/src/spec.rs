use crate::{InstancePaths, resolve};
use serde::Deserialize;
use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};

const MAX_SPEC_BYTES: u64 = 64 * 1024;
const MAX_CONFIG_BYTES: u64 = 1024 * 1024;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct InstanceSpec {
    schema: u32,
    node_id: String,
    /// A fixed install root, or ...
    install: Option<PathBuf>,
    /// ... an install channel file whose `current` names the install.
    install_channel: Option<PathBuf>,
    /// Run from a per-instance copy of the install under this directory
    /// (see `channel::materialize`) instead of the install itself.
    runtime_root: Option<PathBuf>,
    /// The server executable relative to the install. Default
    /// `DedicatedServer64/SpaceEngineersDedicated.exe`; tests point it at
    /// `heimdall-fake-dedicated.exe` so no stand-in uses Keen's process name.
    executable: Option<PathBuf>,
    instance: PathBuf,
    world: PathBuf,
    /// Lab only: run a world whose `OnlineMode` is `OFFLINE`, in which Keen
    /// treats every connection as Owner. Refused without this (L9-01).
    #[serde(default)]
    allow_offline: bool,
}

#[derive(Deserialize, Default)]
#[serde(rename_all = "PascalCase")]
struct SessionSettings {
    online_mode: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct DedicatedConfig {
    #[serde(default)]
    session_settings: SessionSettings,
    load_world: PathBuf,
    world_name: String,
    #[serde(rename = "IP")]
    ip: String,
    steam_port: u16,
    server_port: u16,
    ignore_last_session: bool,
    auto_restart_enabled: bool,
    remote_api_enabled: bool,
    #[serde(rename = "RemoteApiIP")]
    remote_api_ip: String,
    remote_api_port: u16,
    remote_security_key: String,
}

pub struct Instance {
    pub node_id: String,
    /// The canonical spec file, reloaded at each supervised launch.
    pub spec_path: PathBuf,
    /// Steam build ID of the install, when its app manifest records one.
    pub build: Option<String>,
    /// The install the spec selected (fixed or the channel's `current`).
    pub source_install: PathBuf,
    /// Where per-install runtimes are materialized, if the spec asks for it.
    pub runtime_root: Option<PathBuf>,
    /// The executable path relative to the install.
    pub executable: PathBuf,
    /// The install channel file the spec follows, canonical, if any.
    pub install_channel: Option<PathBuf>,
    pub paths: InstancePaths,
    pub world: PathBuf,
    pub world_name: String,
    pub steam_port: u16,
    pub server_port: u16,
    pub remote_port: u16,
    pub remote_key: String,
}

impl Instance {
    pub fn load(spec_path: &Path) -> Result<Self, String> {
        let spec_path = resolve(spec_path, "instance spec", false)?;
        let spec: InstanceSpec = toml::from_str(&read_small(&spec_path, MAX_SPEC_BYTES)?)
            .map_err(|error| format!("invalid instance spec: {}", error.message()))?;
        if spec.schema != 1 {
            return Err(format!("unsupported instance schema {}", spec.schema));
        }
        if spec.node_id.is_empty()
            || spec.node_id.len() > 64
            || !spec
                .node_id
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-' || byte == b'_')
        {
            return Err(
                "node_id must contain 1–64 ASCII letters, digits, hyphens or underscores".into(),
            );
        }

        let directory = spec_path
            .parent()
            .ok_or("the spec has no parent directory")?;
        let mut install_channel = None;
        let install = match (spec.install, spec.install_channel) {
            (Some(install), None) => directory.join(install),
            (None, Some(channel)) => {
                let channel = resolve(&directory.join(channel), "install channel", false)?;
                let current = crate::channel::Channel::load(&channel)?.current;
                install_channel = Some(channel);
                current
            }
            _ => return Err("the spec must name exactly one of install or install_channel".into()),
        };
        let runtime_root = spec.runtime_root.map(|root| directory.join(root));
        let source_install = install.clone();
        let install = match &runtime_root {
            Some(root) => crate::channel::materialize(&install, root)?,
            None => install,
        };
        let executable = spec
            .executable
            .unwrap_or_else(|| PathBuf::from(crate::EXECUTABLE));
        let plain = executable
            .components()
            .all(|part| matches!(part, std::path::Component::Normal(_)));
        if !plain
            || !executable
                .extension()
                .is_some_and(|extension| extension.eq_ignore_ascii_case("exe"))
        {
            return Err("executable must be a plain relative path to an .exe".into());
        }
        let paths =
            InstancePaths::inspect_with(&install, &directory.join(spec.instance), &executable)?;
        let build = crate::channel::build_id(&source_install);
        let saves = resolve(&paths.instance.join("Saves"), "instance saves", true)?;
        if saves == paths.instance || !saves.starts_with(&paths.instance) {
            return Err("the saves directory must stay inside the writable instance".into());
        }
        if !spec.world.is_relative() {
            return Err("world must be a path relative to the instance".into());
        }
        let world = resolve(&paths.instance.join(spec.world), "expected world", true)?;
        if world == saves || !world.starts_with(&saves) {
            return Err("the expected world must stay inside the instance Saves directory".into());
        }
        let checkpoint = resolve(&world.join("Sandbox.sbc"), "world checkpoint", false)?;
        if !checkpoint.starts_with(&world) {
            return Err("the checkpoint resolves outside the expected world".into());
        }

        let config: DedicatedConfig =
            quick_xml::de::from_str(&read_small(&paths.configuration, MAX_CONFIG_BYTES)?)
                .map_err(|_| "invalid native config or missing required supervisor settings")?;
        if !config.load_world.is_absolute()
            || resolve(&config.load_world, "configured world", true)? != world
            || config.world_name.trim().is_empty()
        {
            return Err("the configured world must identify the expected copied world".into());
        }
        // L4-23: the game may listen wherever the owner chooses (0.0.0.0 lets
        // players join from other PCs; 127.0.0.1 keeps it on this PC), but
        // Keen's Remote API runs admin commands, so it stays on this PC only.
        check_binds(&config, &paths.configuration)?;
        // L9-05: an allow-list. A missing <OnlineMode> (or <SessionSettings>)
        // is Keen's default, OFFLINE, where every connection is Owner.
        let online = config
            .session_settings
            .online_mode
            .as_deref()
            .map(str::trim)
            .is_some_and(|mode| matches!(mode, "PUBLIC" | "PRIVATE" | "FRIENDS"));
        if !online && !spec.allow_offline {
            let found = config.session_settings.online_mode.as_deref().map_or(
                "missing (Space Engineers then runs offline)".to_string(),
                |mode| format!("{:?}", mode.trim()),
            );
            return Err(format!(
                "Offline mode gives every player full admin powers. Set OnlineMode to PUBLIC, PRIVATE or FRIENDS in {} (it is {found}).",
                paths.configuration.display()
            ));
        }
        if !config.ignore_last_session || config.auto_restart_enabled {
            return Err(
                "the native config must ignore the last session and leave auto-restart to Heimdall"
                    .into(),
            );
        }
        let ports = [
            config.steam_port,
            config.server_port,
            config.remote_api_port,
        ];
        if ports.contains(&0)
            || ports[0] == ports[1]
            || ports[0] == ports[2]
            || ports[1] == ports[2]
        {
            return Err("steam, game and native API ports must be distinct and nonzero".into());
        }

        Ok(Self {
            node_id: spec.node_id,
            spec_path,
            build,
            source_install,
            runtime_root,
            executable,
            install_channel,
            paths,
            world,
            world_name: config.world_name,
            steam_port: config.steam_port,
            server_port: config.server_port,
            remote_port: config.remote_api_port,
            remote_key: config.remote_security_key,
        })
    }
}

/// The game bind (`IP`): any IPv4 address this PC can listen on, such as
/// 0.0.0.0 (every network card) or 127.0.0.1 (this PC only). The Remote API
/// (`RemoteApiIP`) must be enabled and on 127.0.0.1.
fn check_binds(config: &DedicatedConfig, cfg: &Path) -> Result<(), String> {
    let game = config.ip.trim();
    match game.parse::<std::net::Ipv4Addr>() {
        Ok(address) if !address.is_multicast() && !address.is_broadcast() => {}
        _ => {
            return Err(format!(
                "IP in {} must be an IPv4 address the server can listen on: 0.0.0.0 lets players join from other PCs, 127.0.0.1 keeps the server on this PC (it is {game:?}).",
                cfg.display()
            ));
        }
    }
    if !config.remote_api_enabled {
        return Err(format!(
            "RemoteApiEnabled must be true in {}: Heimdall saves and stops each server through Keen's Remote API.",
            cfg.display()
        ));
    }
    if config.remote_api_ip.trim() != "127.0.0.1" {
        return Err(format!(
            "RemoteApiIP in {} must be 127.0.0.1. Keen's Remote API can run admin commands, so it must only be reachable from this PC (it is {:?}). To let players join, change IP, not RemoteApiIP.",
            cfg.display(),
            config.remote_api_ip.trim()
        ));
    }
    Ok(())
}

pub fn verify_instance_set(instances: &[Instance]) -> Result<(), String> {
    let mut nodes = HashSet::new();
    let mut ports = HashSet::new();
    for (index, instance) in instances.iter().enumerate() {
        if !nodes.insert(instance.node_id.to_ascii_lowercase()) {
            return Err(format!("duplicate node ID {}", instance.node_id));
        }
        for port in [
            instance.steam_port,
            instance.server_port,
            instance.remote_port,
        ] {
            if !ports.insert(port) {
                return Err(format!("duplicate port {port}"));
            }
        }
        for previous in &instances[..index] {
            if overlaps(&instance.paths.instance, &previous.paths.instance)
                || overlaps(&instance.paths.instance, &previous.paths.install)
                || overlaps(&instance.paths.install, &previous.paths.instance)
            {
                return Err(format!(
                    "overlapping writable roots for {} and {}",
                    previous.node_id, instance.node_id
                ));
            }
        }
    }
    Ok(())
}

fn overlaps(left: &Path, right: &Path) -> bool {
    left.starts_with(right) || right.starts_with(left)
}

fn read_small(path: &Path, limit: u64) -> Result<String, String> {
    use std::io::Read;

    let file = fs::File::open(path).map_err(|error| format!("open {}: {error}", path.display()))?;
    let mut contents = String::new();
    file.take(limit + 1)
        .read_to_string(&mut contents)
        .map_err(|error| format!("read {}: {error}", path.display()))?;
    if contents.len() as u64 > limit {
        return Err(format!("{} exceeds the size limit", path.display()));
    }
    Ok(contents.trim_start_matches('\u{feff}').to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_offline_world_is_refused_unless_a_lab_spec_allows_it() {
        let root = std::env::temp_dir().join(format!(
            "heimdall-spec-offline-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir_all(root.join("install/DedicatedServer64")).unwrap();
        fs::write(root.join("install/DedicatedServer64/fake.exe"), b"x").unwrap();
        let world = root.join("alpha/Saves/World");
        fs::create_dir_all(&world).unwrap();
        fs::write(world.join("Sandbox.sbc"), "<MyObjectBuilder_Checkpoint/>").unwrap();
        let world = world.canonicalize().unwrap();
        let world = world
            .to_str()
            .unwrap()
            .trim_start_matches(r"\\?\")
            .to_string();
        let config = |mode: &str| {
            // "" = no SessionSettings; "<none>" = SessionSettings without OnlineMode.
            let session = if mode.is_empty() {
                String::new()
            } else if mode == "<none>" {
                "<SessionSettings><GameMode>Survival</GameMode></SessionSettings>".to_string()
            } else {
                format!("<SessionSettings><OnlineMode>{mode}</OnlineMode></SessionSettings>")
            };
            fs::write(
                root.join("alpha/SpaceEngineers-Dedicated.cfg"),
                format!(
                    "<?xml version=\"1.0\"?><MyConfigDedicated>{session}<LoadWorld>{world}</LoadWorld>\
                     <WorldName>W</WorldName><IP>127.0.0.1</IP><SteamPort>27300</SteamPort>\
                     <ServerPort>27301</ServerPort><IgnoreLastSession>true</IgnoreLastSession>\
                     <AutoRestartEnabled>false</AutoRestartEnabled><RemoteApiEnabled>true</RemoteApiEnabled>\
                     <RemoteApiIP>127.0.0.1</RemoteApiIP><RemoteApiPort>27302</RemoteApiPort>\
                     <RemoteSecurityKey>a2V5</RemoteSecurityKey></MyConfigDedicated>"
                ),
            )
            .unwrap();
        };
        let spec = root.join("alpha.toml");
        let write_spec = |extra: &str| {
            fs::write(
                &spec,
                format!(
                    "schema = 1\nnode_id = \"alpha\"\ninstall = \"install\"\ninstance = \"alpha\"\n\
                     world = \"Saves/World\"\nexecutable = \"DedicatedServer64/fake.exe\"\n{extra}"
                ),
            )
            .unwrap();
        };
        write_spec("");
        for mode in ["PUBLIC", "PRIVATE", "FRIENDS", " PRIVATE "] {
            config(mode);
            assert!(Instance::load(&spec).is_ok(), "{mode}");
        }
        // L9-05: an allow-list. A missing OnlineMode or SessionSettings is
        // Keen's default, OFFLINE, so it is refused too.
        for mode in ["OFFLINE", "offline", "private", "SOMETHING", "<none>", ""] {
            config(mode);
            let error = Instance::load(&spec).err().unwrap();
            assert!(
                error.starts_with("Offline mode gives every player full admin powers. Set OnlineMode to PUBLIC, PRIVATE or FRIENDS"),
                "{mode}: {error}"
            );
            if mode.is_empty() || mode == "<none>" {
                assert!(error.contains("missing"), "{error}");
            }
        }
        write_spec("allow_offline = true\n");
        for mode in ["OFFLINE", ""] {
            config(mode);
            assert!(Instance::load(&spec).is_ok(), "allowed {mode:?}");
        }
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn the_game_may_listen_anywhere_but_the_remote_api_stays_on_this_pc() {
        let root = std::env::temp_dir().join(format!(
            "heimdall-spec-binds-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir_all(root.join("install/DedicatedServer64")).unwrap();
        fs::write(root.join("install/DedicatedServer64/fake.exe"), b"x").unwrap();
        let world = root.join("alpha/Saves/World");
        fs::create_dir_all(&world).unwrap();
        fs::write(world.join("Sandbox.sbc"), "<MyObjectBuilder_Checkpoint/>").unwrap();
        let world = world.canonicalize().unwrap();
        let world = world
            .to_str()
            .unwrap()
            .trim_start_matches(r"\\?\")
            .to_string();
        let config = |ip: &str, api_enabled: &str, api_ip: &str| {
            fs::write(
                root.join("alpha/SpaceEngineers-Dedicated.cfg"),
                format!(
                    "<?xml version=\"1.0\"?><MyConfigDedicated><SessionSettings><OnlineMode>PUBLIC</OnlineMode></SessionSettings>\
                     <LoadWorld>{world}</LoadWorld><WorldName>W</WorldName><IP>{ip}</IP><SteamPort>27300</SteamPort>\
                     <ServerPort>27301</ServerPort><IgnoreLastSession>true</IgnoreLastSession>\
                     <AutoRestartEnabled>false</AutoRestartEnabled><RemoteApiEnabled>{api_enabled}</RemoteApiEnabled>\
                     <RemoteApiIP>{api_ip}</RemoteApiIP><RemoteApiPort>27302</RemoteApiPort>\
                     <RemoteSecurityKey>a2V5</RemoteSecurityKey></MyConfigDedicated>"
                ),
            )
            .unwrap();
        };
        let spec = root.join("alpha.toml");
        fs::write(
            &spec,
            "schema = 1\nnode_id = \"alpha\"\ninstall = \"install\"\ninstance = \"alpha\"\n\
             world = \"Saves/World\"\nexecutable = \"DedicatedServer64/fake.exe\"\n",
        )
        .unwrap();
        // The game bind: every network card, this PC only, or one address.
        for ip in ["0.0.0.0", "127.0.0.1", "192.168.1.20", " 0.0.0.0 "] {
            config(ip, "true", "127.0.0.1");
            assert!(Instance::load(&spec).is_ok(), "game bind {ip:?}");
        }
        for ip in [
            "",
            "localhost",
            "::",
            "0.0.0.0:27301",
            "255.255.255.255",
            "239.1.2.3",
            "1.2.3",
        ] {
            config(ip, "true", "127.0.0.1");
            let error = Instance::load(&spec).err().unwrap();
            assert!(error.starts_with("IP in "), "{ip:?}: {error}");
            assert!(error.contains("0.0.0.0 lets players join"), "{error}");
        }
        // The Remote API runs admin commands: on this PC only, never off.
        for api_ip in ["0.0.0.0", "192.168.1.20", "localhost", ""] {
            config("0.0.0.0", "true", api_ip);
            let error = Instance::load(&spec).err().unwrap();
            assert!(error.starts_with("RemoteApiIP in "), "{api_ip:?}: {error}");
            assert!(error.contains("must be 127.0.0.1"), "{error}");
            assert!(error.contains("change IP, not RemoteApiIP"), "{error}");
        }
        config("0.0.0.0", "false", "127.0.0.1");
        let error = Instance::load(&spec).err().unwrap();
        assert!(
            error.starts_with("RemoteApiEnabled must be true"),
            "{error}"
        );
        fs::remove_dir_all(root).unwrap();
    }

    fn node(id: &str, root: &str, port: u16) -> Instance {
        let instance = PathBuf::from(root);
        Instance {
            node_id: id.into(),
            spec_path: PathBuf::from(format!("{root}.toml")),
            build: None,
            source_install: PathBuf::from("lab/engine"),
            runtime_root: None,
            executable: PathBuf::from(crate::EXECUTABLE),
            install_channel: None,
            paths: InstancePaths {
                install: PathBuf::from("lab/engine"),
                executable: PathBuf::from(
                    "lab/engine/DedicatedServer64/SpaceEngineersDedicated.exe",
                ),
                configuration: instance.join("SpaceEngineers-Dedicated.cfg"),
                instance: instance.clone(),
            },
            world: instance.join("Saves/Green Station"),
            world_name: "Green Station".into(),
            steam_port: port,
            server_port: port + 1,
            remote_port: port + 2,
            remote_key: String::new(),
        }
    }

    #[test]
    fn rejects_conflicting_node_ids_ports_and_writable_roots() {
        let first = || node("A", "lab/alpha", 30000);
        assert!(verify_instance_set(&[first(), node("B", "lab/beta", 30010)]).is_ok());
        for (second, expected) in [
            (node("a", "lab/beta", 30010), "duplicate node ID"),
            (node("B", "lab/beta", 30002), "duplicate port"),
            (
                node("B", "lab/alpha/nested", 30010),
                "overlapping writable roots",
            ),
        ] {
            assert!(
                verify_instance_set(&[first(), second])
                    .unwrap_err()
                    .contains(expected)
            );
        }
        let mut second = node("B", "lab/beta", 30010);
        second.paths.install = PathBuf::from("lab/alpha/runtime");
        assert!(verify_instance_set(&[first(), second]).is_err());
    }
}
