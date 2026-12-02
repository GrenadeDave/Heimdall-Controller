use std::env;
use std::io;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

#[cfg(windows)]
mod bridge;
mod channel;
#[cfg(windows)]
mod conn;
mod cpu;
mod distance;
mod fsutil;
mod incident;
#[cfg(windows)]
mod job;
mod logs;
#[cfg(windows)]
mod multi;
mod native_api;
#[cfg(windows)]
mod operator;
mod plugins;
mod policy;
#[cfg(windows)]
mod ports;
#[cfg(windows)]
mod process_identity;
mod spec;
#[cfg(windows)]
mod supervisor;
#[cfg(windows)]
mod update;

const EXECUTABLE: &str = "DedicatedServer64/SpaceEngineersDedicated.exe";
const CONFIGURATION: &str = "SpaceEngineers-Dedicated.cfg";

#[derive(Debug, PartialEq, Eq)]
struct InstancePaths {
    install: PathBuf,
    executable: PathBuf,
    instance: PathBuf,
    configuration: PathBuf,
}

impl InstancePaths {
    fn inspect(install: &Path, instance: &Path) -> Result<Self, String> {
        Self::inspect_with(install, instance, Path::new(EXECUTABLE))
    }

    /// As `inspect`, with the executable at `executable` (relative to the
    /// install). Specs override it only for test stand-ins, so that a fake
    /// never runs under Keen's process name.
    fn inspect_with(install: &Path, instance: &Path, executable: &Path) -> Result<Self, String> {
        let install = resolve(install, "dedicated-server install", true)?;
        let instance = resolve(instance, "instance", true)?;
        if install.starts_with(&instance) || instance.starts_with(&install) {
            return Err("the install and writable instance must use separate directories".into());
        }

        let executable = resolve(&install.join(executable), "dedicated executable", false)?;
        let configuration = resolve(&instance.join(CONFIGURATION), "instance config", false)?;
        if !executable.starts_with(&install) || !configuration.starts_with(&instance) {
            return Err(
                "a dedicated executable or config resolves outside its declared root".into(),
            );
        }
        Ok(Self {
            install,
            executable,
            instance,
            configuration,
        })
    }
}

fn resolve(path: &Path, label: &str, directory: bool) -> Result<PathBuf, String> {
    let inspect_error = |error: io::Error| format!("{label} at {}: {error}", path.display());
    let path = path.canonicalize().map_err(inspect_error)?;
    let metadata = path.metadata().map_err(inspect_error)?;
    if (directory && !metadata.is_dir()) || (!directory && !metadata.is_file()) {
        return Err(format!("{label} at {} has the wrong type", path.display()));
    }
    Ok(path)
}

fn main() -> ExitCode {
    let args: Vec<_> = env::args_os().skip(1).collect();
    let result = match args.as_slice() {
        [command, install, instance] if command == "inspect" => {
            InstancePaths::inspect(Path::new(install), Path::new(instance)).map(|paths| {
                println!("dedicated_executable={}", paths.executable.display());
                println!("instance_root={}", paths.instance.display());
                println!("instance_config={}", paths.configuration.display());
            })
        }
        [command, path] if command == "check" => {
            spec::Instance::load(Path::new(path)).and_then(|instance| {
                native_api::NativeApi::new(instance.remote_port, &instance.remote_key)?;
                println!(
                    "node={} world={} native_port={}",
                    instance.node_id,
                    instance.world.display(),
                    instance.remote_port
                );
                Ok(())
            })
        }
        [command, paths @ ..] if command == "check-set" && !paths.is_empty() => {
            let instances = paths
                .iter()
                .map(|path| spec::Instance::load(Path::new(path)))
                .collect::<Result<Vec<_>, _>>();
            instances.and_then(|instances| {
                spec::verify_instance_set(&instances)?;
                for instance in &instances {
                    native_api::NativeApi::new(instance.remote_port, &instance.remote_key)?;
                }
                println!("instances_checked={}", instances.len());
                Ok(())
            })
        }
        #[cfg(windows)]
        [command, path] if command == "run" => spec::Instance::load(Path::new(path))
            .and_then(|instance| supervisor::run(&instance, false)),
        #[cfg(windows)]
        [command, path, option] if command == "run" && option == "--stop-after-ready" => {
            spec::Instance::load(Path::new(path))
                .and_then(|instance| supervisor::run(&instance, true))
        }
        [command, path] if command == "check-supervisor" => {
            policy::SupervisorConfig::load(Path::new(path)).and_then(|config| {
                let instances = config
                    .instances
                    .iter()
                    .map(|entry| spec::Instance::load(&entry.spec))
                    .collect::<Result<Vec<_>, _>>()?;
                spec::verify_instance_set(&instances)?;
                println!(
                    "supervisor_ok instances={} control_port={}",
                    instances.len(),
                    config.control_port
                );
                Ok(())
            })
        }
        #[cfg(windows)]
        [command, path] if command == "supervise" => multi::supervise(Path::new(path)),
        [command, log, exe, rest @ ..] if command == "launch" => logs::launch(
            Path::new(log),
            Path::new(exe),
            &rest
                .iter()
                .map(|argument| argument.to_string_lossy().into_owned())
                .collect::<Vec<_>>(),
        )
        .map(|pid| println!("pid={pid}")),
        #[cfg(windows)]
        [command, rest @ ..] if command == "update" => update::command(
            &rest
                .iter()
                .map(|argument| argument.to_string_lossy().into_owned())
                .collect::<Vec<_>>(),
        ),
        #[cfg(windows)]
        [command, path, op] if command == "ctl" => {
            multi::control(Path::new(path), &op.to_string_lossy(), None, false)
        }
        #[cfg(windows)]
        [command, path, op, node] if command == "ctl" => multi::control(
            Path::new(path),
            &op.to_string_lossy(),
            Some(&node.to_string_lossy()),
            false,
        ),
        #[cfg(windows)]
        [command, path, op, install, flag]
            if command == "ctl" && op == "roll" && flag == "--dry-run" =>
        {
            multi::control(
                Path::new(path),
                "roll",
                Some(&install.to_string_lossy()),
                true,
            )
        }
        #[cfg(windows)]
        [command, path] if command == "stop" => {
            spec::Instance::load(Path::new(path)).and_then(|instance| {
                supervisor::request_stop(&instance)?;
                println!("stage=stop-requested node={}", instance.node_id);
                Ok(())
            })
        }
        #[cfg(windows)]
        [command, path] if command == "status" => {
            spec::Instance::load(Path::new(path)).and_then(|instance| supervisor::status(&instance))
        }
        #[cfg(windows)]
        [command, path] if command == "cpu" => {
            // The plan the supervisor would make for this config, on this PC.
            policy::SupervisorConfig::load(Path::new(path)).and_then(|config| {
                let nodes = config
                    .instances
                    .iter()
                    .map(|entry| spec::Instance::load(&entry.spec).map(|instance| instance.node_id))
                    .collect::<Result<Vec<_>, _>>()?;
                for (node, slot) in nodes.iter().zip(multi::cpu_plan(&config, &nodes)) {
                    match slot {
                        Some((placement, _)) => {
                            println!("node={node} plan={:?}", cpu::describe(&placement))
                        }
                        None => println!("node={node} plan=\"windows schedules it\""),
                    }
                }
                Ok(())
            })
        }
        #[cfg(windows)]
        [command, pid] if command == "cpu-check" => pid
            .to_string_lossy()
            .parse::<u32>()
            .map_err(|_| "cpu-check needs a pid".to_string())
            .and_then(cpu::windows::check)
            .map(|line| println!("{line}")),
        #[cfg(windows)]
        [command, path] if command == "health" => {
            spec::Instance::load(Path::new(path)).and_then(|instance| supervisor::health(&instance))
        }
        _ => {
            eprintln!("usage:");
            eprintln!("  heimdall-host inspect <dedicated-install> <instance-root>");
            eprintln!("  heimdall-host check <instance-spec>");
            eprintln!("  heimdall-host check-set <instance-spec> ...");
            eprintln!("  heimdall-host check-supervisor <supervisor.toml>");
            eprintln!("  heimdall-host launch <log file> <program> [args...]");
            #[cfg(windows)]
            {
                eprintln!("  heimdall-host run <instance-spec> [--stop-after-ready]");
                eprintln!("  heimdall-host stop <instance-spec>");
                eprintln!("  heimdall-host supervise <supervisor.toml>");
                eprintln!(
                    "  heimdall-host update init|status|check|stage|verify|canary|promote|rollback <update.toml> ..."
                );
                eprintln!(
                    "  heimdall-host ctl <supervisor.toml> status|start|stop|restart|kill|shutdown [node] | roll <install> [--dry-run]"
                );
            }
            #[cfg(windows)]
            eprintln!("  heimdall-host status <instance-spec>");
            #[cfg(windows)]
            eprintln!("  heimdall-host health <instance-spec>");
            #[cfg(windows)]
            eprintln!("  heimdall-host cpu <supervisor.toml> | cpu-check <pid>");
            return ExitCode::from(2);
        }
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("{error}");
            ExitCode::FAILURE
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::time::{SystemTime, UNIX_EPOCH};

    struct TestDirectory(PathBuf);

    impl TestDirectory {
        fn new() -> Self {
            let stamp = SystemTime::now().duration_since(UNIX_EPOCH).unwrap();
            let path = env::temp_dir().join(format!(
                "heimdall-host-{}-{}",
                std::process::id(),
                stamp.as_nanos()
            ));
            fs::create_dir(&path).unwrap();
            Self(path)
        }
    }

    impl Drop for TestDirectory {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn inspects_separate_native_install_and_instance() {
        let root = TestDirectory::new();
        let install = root.0.join("install");
        let instance = root.0.join("instance");
        fs::create_dir_all(install.join("DedicatedServer64")).unwrap();
        fs::create_dir(&instance).unwrap();
        fs::write(install.join(EXECUTABLE), []).unwrap();
        fs::write(instance.join(CONFIGURATION), []).unwrap();
        let paths = InstancePaths::inspect(&install, &instance).unwrap();
        assert_eq!(
            paths.executable,
            install.join(EXECUTABLE).canonicalize().unwrap()
        );
        assert_eq!(
            paths.configuration,
            instance.join(CONFIGURATION).canonicalize().unwrap()
        );
    }

    #[test]
    fn rejects_nested_writable_instance() {
        let root = TestDirectory::new();
        let nested = root.0.join("instance");
        fs::create_dir(&nested).unwrap();
        assert!(
            InstancePaths::inspect(&root.0, &nested)
                .unwrap_err()
                .contains("separate")
        );
    }

    #[test]
    fn rejects_a_missing_dedicated_executable() {
        let root = TestDirectory::new();
        let install = root.0.join("install");
        let instance = root.0.join("instance");
        fs::create_dir(&install).unwrap();
        fs::create_dir(&instance).unwrap();
        assert!(
            InstancePaths::inspect(&install, &instance)
                .unwrap_err()
                .contains("dedicated executable")
        );
    }
}
