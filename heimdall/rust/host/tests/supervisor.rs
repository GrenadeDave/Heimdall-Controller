//! Offline supervisor tests. Each test builds a private lab with a fake
//! dedicated server (`heimdall-fake-dedicated`, copied to
//! `install/DedicatedServer64/heimdall-fake-dedicated.exe`) and drives
//! `heimdall-host supervise` through `heimdall-host ctl`.
#![cfg(windows)]

use serde_json::Value;
use std::fs::{self, File, OpenOptions};
use std::io::Write;
use std::net::{Ipv4Addr, TcpListener};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

const HOST: &str = env!("CARGO_BIN_EXE_heimdall-host");
const FAKE: &str = env!("CARGO_BIN_EXE_heimdall-fake-dedicated");
// Base64 of 20 bytes 0x01..0x14.
const KEY: &str = "AQIDBAUGBwgJCgsMDQ4PEBESExQ=";
/// The stub runs under its own name, never Keen's `SpaceEngineersDedicated.exe`.
const STUB: &str = "DedicatedServer64/heimdall-fake-dedicated.exe";

/// At most this many labs run at once: each runs a supervisor and two
/// stubs; fewer labs at once keeps a saturated machine from starving them.
const CONCURRENT_LABS: usize = 2;
static LABS: std::sync::Mutex<usize> = std::sync::Mutex::new(0);
static LAB_FREED: std::sync::Condvar = std::sync::Condvar::new();

/// Every wait in these tests is an upper bound on something the fake does
/// in about a second. Under a saturated machine (another lane's gate, a
/// Keen build) a stub can take tens of seconds to be scheduled, so no
/// success wait is shorter than this. Passing runs are no slower: each wait
/// returns the moment its condition holds.
const PATIENCE_SECONDS: u64 = 300;

fn patient(seconds: u64) -> Duration {
    Duration::from_secs(seconds.max(PATIENCE_SECONDS))
}

struct Permit;

impl Permit {
    fn acquire() -> Self {
        let mut running = LABS.lock().unwrap_or_else(|poison| poison.into_inner());
        while *running >= CONCURRENT_LABS {
            running = LAB_FREED
                .wait(running)
                .unwrap_or_else(|poison| poison.into_inner());
        }
        *running += 1;
        Self
    }
}

impl Drop for Permit {
    fn drop(&mut self) {
        let mut running = LABS.lock().unwrap_or_else(|poison| poison.into_inner());
        *running -= 1;
        LAB_FREED.notify_one();
    }
}

struct Lab {
    root: PathBuf,
    config: PathBuf,
    supervisor: Option<Child>,
    base: u16,
    _permit: Permit,
}

#[derive(Clone, Copy)]
struct NodePorts {
    steam: u16,
    game: u16,
    api: u16,
}

impl Lab {
    fn new(name: &str, slot: u16, supervisor_toml: &str, nodes: &[&str]) -> Self {
        let stamp = SystemTime::now().duration_since(UNIX_EPOCH).unwrap();
        let root = std::env::temp_dir().join(format!(
            "heimdall-sup-{name}-{}-{}",
            std::process::id(),
            stamp.as_nanos()
        ));
        let bin = root.join("install/DedicatedServer64");
        fs::create_dir_all(&bin).unwrap();
        fs::copy(FAKE, bin.join("heimdall-fake-dedicated.exe")).unwrap();
        // Distinct per test and per test process; below the Windows
        // ephemeral range (49152+) and away from the lab ranges (27100–27399).
        let base = 30_000 + (std::process::id() as u16 % 60) * 160 + slot * 20;
        let lab = Self {
            config: root.join("supervisor.toml"),
            root,
            supervisor: None,
            base,
            _permit: Permit::acquire(),
        };
        for (index, node) in nodes.iter().enumerate() {
            lab.stage(node, lab.ports(index));
        }
        let text = supervisor_toml.replace("{control}", &(base + 19).to_string());
        fs::write(&lab.config, text).unwrap();
        lab
    }

    fn ports(&self, index: usize) -> NodePorts {
        let first = self.base + index as u16 * 3;
        NodePorts {
            steam: first,
            game: first + 1,
            api: first + 2,
        }
    }

    fn stage(&self, node: &str, ports: NodePorts) {
        let instance = self.root.join(node);
        let world = instance.join("Saves/World");
        fs::create_dir_all(&world).unwrap();
        fs::write(world.join("Sandbox.sbc"), "<MyObjectBuilder_Checkpoint/>\n").unwrap();
        let world = world.canonicalize().unwrap();
        let world = world.to_str().unwrap().trim_start_matches(r"\\?\");
        fs::write(
            instance.join("SpaceEngineers-Dedicated.cfg"),
            format!(
                "<?xml version=\"1.0\"?>\n<MyConfigDedicated>\n\
                 <SessionSettings><OnlineMode>PRIVATE</OnlineMode></SessionSettings>\n\
                 <LoadWorld>{world}</LoadWorld>\n\
                 <WorldName>World {node}</WorldName>\n<IP>127.0.0.1</IP>\n\
                 <SteamPort>{}</SteamPort>\n<ServerPort>{}</ServerPort>\n\
                 <IgnoreLastSession>true</IgnoreLastSession>\n\
                 <AutoRestartEnabled>false</AutoRestartEnabled>\n\
                 <RemoteApiEnabled>true</RemoteApiEnabled>\n<RemoteApiIP>127.0.0.1</RemoteApiIP>\n\
                 <RemoteApiPort>{}</RemoteApiPort>\n<RemoteSecurityKey>{KEY}</RemoteSecurityKey>\n\
                 </MyConfigDedicated>\n",
                ports.steam, ports.game, ports.api
            ),
        )
        .unwrap();
        fs::write(
            self.root.join(format!("{node}.toml")),
            format!(
                "schema = 1\nnode_id = \"{node}\"\ninstall = \"install\"\ninstance = \"{node}\"\n\
                 world = \"Saves/World\"\nexecutable = \"{STUB}\"\n"
            ),
        )
        .unwrap();
    }

    fn mode(&self, node: &str, mode: &str) {
        fs::write(self.root.join(node).join("fake-mode.txt"), mode).unwrap();
    }

    fn start(&mut self) {
        let log = File::create(self.root.join(format!(
            "supervisor-{}.txt",
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        )))
        .unwrap();
        // A previous supervisor's last publish must never pass for this one's.
        let _ = fs::remove_file(self.root.join("state/status.json"));
        let child = Command::new(HOST)
            .arg("supervise")
            .arg(&self.config)
            .stdin(Stdio::null())
            .stdout(log.try_clone().unwrap())
            .stderr(log)
            .spawn()
            .unwrap();
        self.supervisor = Some(child);
        wait("control endpoint", 15, || {
            self.root.join("state/control.json").is_file()
        });
    }

    fn ctl(&self, args: &[&str]) -> Value {
        let output = Command::new(HOST)
            .arg("ctl")
            .arg(&self.config)
            .args(args)
            .output()
            .unwrap();
        serde_json::from_slice(&output.stdout).unwrap_or(Value::Null)
    }

    /// The node's entry in the supervisor's published `status.json` (replaced
    /// atomically on every transition). Reading the file costs no process
    /// spawn per poll, which matters on a loaded machine; `ctl` is the
    /// fallback before the first publish.
    fn status(&self, node: &str) -> Value {
        let published = fs::read(self.root.join("state/status.json"))
            .ok()
            .and_then(|bytes| serde_json::from_slice::<Value>(&bytes).ok())
            .and_then(|value| {
                value
                    .as_array()?
                    .iter()
                    .find(|entry| entry["node"] == node)
                    .cloned()
            });
        published.unwrap_or_else(|| self.ctl(&["status", node])["instances"][0].clone())
    }

    fn wait_state(&self, node: &str, state: &str, seconds: u64) -> Value {
        let deadline = Instant::now() + patient(seconds);
        loop {
            let status = self.status(node);
            if status["state"] == state {
                return status;
            }
            if Instant::now() > deadline {
                panic!("{node} did not reach {state}: {status}\n{}", self.trace());
            }
            thread::sleep(Duration::from_millis(200));
        }
    }

    fn trace(&self) -> String {
        let mut text = String::new();
        if let Ok(entries) = fs::read_dir(&self.root) {
            for entry in entries.flatten() {
                let name = entry.file_name().to_string_lossy().into_owned();
                if name.starts_with("supervisor-") {
                    text += &fs::read_to_string(entry.path()).unwrap_or_default();
                }
            }
        }
        text
    }

    fn shutdown(&mut self) -> std::process::ExitStatus {
        self.ctl(&["shutdown"]);
        let mut child = self.supervisor.take().unwrap();
        let deadline = Instant::now() + patient(40);
        loop {
            if let Some(status) = child.try_wait().unwrap() {
                if !status.success() {
                    eprintln!(
                        "supervisor failed:
{}",
                        self.trace()
                    );
                }
                return status;
            }
            if Instant::now() > deadline {
                let _ = child.kill();
                panic!("supervisor did not exit\n{}", self.trace());
            }
            thread::sleep(Duration::from_millis(100));
        }
    }

    fn marker(&self, node: &str) -> bool {
        self.root
            .join(node)
            .join("heimdall-supervisor.active")
            .exists()
    }

    fn launches(&self, node: &str) -> Vec<u32> {
        fs::read_to_string(self.root.join(node).join("fake-launches.txt"))
            .unwrap_or_default()
            .lines()
            .filter_map(|line| line.trim().parse().ok())
            .collect()
    }
}

impl Drop for Lab {
    fn drop(&mut self) {
        if let Some(mut child) = self.supervisor.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
        // Stop every stub (and any other process) whose image lives inside
        // this lab's private directory: identity by path, so a reused PID of
        // an unrelated process is never touched. Then confirm none survived.
        let survivors = sweep(&self.root);
        if survivors > 0 {
            eprintln!("warning: {survivors} lab process(es) survived cleanup");
        }
        thread::sleep(Duration::from_millis(300));
        let _ = fs::remove_dir_all(&self.root);
    }
}

/// Every process whose image (read from the kernel, so it works for a
/// suspended process too) lies under `root`: `(pid, image path)`.
fn processes_under(root: &Path) -> Vec<(u32, String)> {
    use windows_sys::Win32::Foundation::{CloseHandle, INVALID_HANDLE_VALUE};
    use windows_sys::Win32::System::Diagnostics::ToolHelp::{
        CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW,
        TH32CS_SNAPPROCESS,
    };
    use windows_sys::Win32::System::Threading::{
        OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION, QueryFullProcessImageNameW,
    };
    let prefix = root
        .display()
        .to_string()
        .trim_start_matches(r"\\?\")
        .to_ascii_lowercase()
        + "\\";
    let mut found = Vec::new();
    // SAFETY: a process snapshot; closed below.
    let snapshot = unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) };
    if snapshot == INVALID_HANDLE_VALUE {
        return found;
    }
    let mut entry = PROCESSENTRY32W {
        dwSize: size_of::<PROCESSENTRY32W>() as u32,
        ..Default::default()
    };
    // SAFETY: entry is a properly sized PROCESSENTRY32W.
    let mut more = unsafe { Process32FirstW(snapshot, &mut entry) } != 0;
    while more {
        let pid = entry.th32ProcessID;
        // SAFETY: OpenProcess takes a numeric PID; the handle is closed below.
        let handle = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) };
        if !handle.is_null() {
            let mut buffer = vec![0u16; 32_768];
            let mut length = buffer.len() as u32;
            // SAFETY: the buffer holds `length` UTF-16 units.
            if unsafe { QueryFullProcessImageNameW(handle, 0, buffer.as_mut_ptr(), &mut length) }
                != 0
            {
                let image = String::from_utf16_lossy(&buffer[..length as usize]);
                let plain = image.trim_start_matches(r"\\?\").to_ascii_lowercase();
                if plain.starts_with(&prefix) {
                    found.push((pid, image));
                }
            }
            // SAFETY: handle came from OpenProcess.
            unsafe { CloseHandle(handle) };
        }
        // SAFETY: as above.
        more = unsafe { Process32NextW(snapshot, &mut entry) } != 0;
    }
    // SAFETY: snapshot came from CreateToolhelp32Snapshot.
    unsafe { CloseHandle(snapshot) };
    found
}

/// Stop every process whose image lies under `root` (identity by path, so a
/// reused PID of an unrelated process is never touched); returns survivors.
fn sweep(root: &Path) -> usize {
    use windows_sys::Win32::Foundation::CloseHandle;
    use windows_sys::Win32::System::Threading::{
        OpenProcess, PROCESS_SYNCHRONIZE, PROCESS_TERMINATE, TerminateProcess, WaitForSingleObject,
    };
    for (pid, _) in processes_under(root) {
        // SAFETY: the PID was just matched by image path; handle closed below.
        let handle = unsafe { OpenProcess(PROCESS_TERMINATE | PROCESS_SYNCHRONIZE, 0, pid) };
        if !handle.is_null() {
            // SAFETY: a live process handle with terminate and synchronize.
            unsafe {
                TerminateProcess(handle, 1);
                WaitForSingleObject(handle, 5_000);
                CloseHandle(handle);
            }
        }
    }
    processes_under(root).len()
}

/// How many processes run from under `root` (query only).
fn alive_under(root: &Path) -> usize {
    processes_under(root).len()
}

#[test]
fn stubs_never_use_keens_process_name_and_none_survive_a_lab() {
    let mut lab = Lab::new("stubs", 11, &two_nodes("", ""), &["alpha", "beta"]);
    lab.start();
    lab.wait_state("alpha", "ready", 45);
    lab.wait_state("beta", "ready", 45);
    assert_eq!(alive_under(&lab.root), 2, "two stubs expected");
    assert_eq!(
        keen_named_under(&lab.root),
        0,
        "a stub ran as SpaceEngineersDedicated"
    );
    let root = lab.root.clone();
    // Dropping the lab kills the supervisor (its children outlive it by
    // design) and then must stop every stub.
    drop(lab);
    assert_eq!(alive_under(&root), 0, "a stub outlived its lab");
}

/// How many processes named like Keen run from under `root` (must be 0).
fn keen_named_under(root: &Path) -> usize {
    processes_under(root)
        .iter()
        .filter(|(_, image)| {
            image
                .to_ascii_lowercase()
                .ends_with(r"\spaceengineersdedicated.exe")
        })
        .count()
}

fn kill_pid(pid: &str) {
    let _ = Command::new("taskkill")
        .args(["/F", "/PID", pid])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();
}

fn wait(what: &str, seconds: u64, mut condition: impl FnMut() -> bool) {
    let deadline = Instant::now() + patient(seconds);
    while !condition() {
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        thread::sleep(Duration::from_millis(100));
    }
}

fn pid(status: &Value) -> u64 {
    status["pid"].as_u64().unwrap_or(0)
}

const BASE: &str = r#"
schema = 1
state_dir = "state"
control_port = {control}
run_retention = 3

[timeouts]
ready_seconds = 180
save_seconds = 60
stop_seconds = 60

[restart]
on_crash = true
backoff_initial_seconds = 1
backoff_max_seconds = 2
crash_window_seconds = 60
crash_limit = 3
announce_seconds = [1]

[watchdog]
mode = "restart"
tick_timeout_seconds = 30
interval_seconds = 1
"#;

fn two_nodes(extra_alpha: &str, extra_beta: &str) -> String {
    format!(
        "{BASE}\n[[instance]]\nspec = \"alpha.toml\"\n{extra_alpha}\n\n[[instance]]\nspec = \"beta.toml\"\n{extra_beta}\n"
    )
}

#[test]
fn restarts_a_killed_instance_while_the_other_stays_ready() {
    let mut lab = Lab::new(
        "crash",
        0,
        &two_nodes("atlas_host = \"atlas-host-1\"", ""),
        &["alpha", "beta"],
    );
    let launched_after = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs();
    lab.start();
    let alpha = lab.wait_state("alpha", "ready", 45);
    let beta = lab.wait_state("beta", "ready", 45);
    assert_eq!(alpha["in_job"], true);
    assert_eq!(alpha["reservation_held"], true);
    assert_ne!(pid(&alpha), pid(&beta));
    // Uptime source and Atlas mapping for the operator app (L3).
    assert_eq!(alpha["atlas_host"], "atlas-host-1");
    assert_eq!(beta["atlas_host"], Value::Null);
    let started = alpha["started_unix"].as_u64().unwrap();
    assert!(
        started + 2 >= launched_after && started <= launched_after + 60,
        "{alpha}"
    );

    kill_pid(&pid(&alpha).to_string());
    let deadline = Instant::now() + patient(45);
    let restarted = loop {
        let status = lab.status("alpha");
        if status["state"] == "ready" && pid(&status) != pid(&alpha) {
            break status;
        }
        assert!(
            Instant::now() < deadline,
            "alpha was not restarted: {status}"
        );
        let other = lab.status("beta");
        assert_eq!(other["state"], "ready", "beta left ready: {other}");
        assert_eq!(pid(&other), pid(&beta), "beta was restarted");
        thread::sleep(Duration::from_millis(150));
    };
    assert_eq!(
        restarted["crashes_total"],
        1,
        "{restarted}
{}",
        lab.trace()
    );
    assert_eq!(restarted["launches"], 2);
    let beta_now = lab.status("beta");
    assert_eq!(pid(&beta_now), pid(&beta));
    assert_eq!(beta_now["crashes_total"], 0);

    // Operator restart of beta: saved first, not a crash.
    let checkpoint = lab.root.join("beta/Saves/World/Sandbox.sbc");
    let before = fs::read_to_string(&checkpoint).unwrap();
    assert_eq!(lab.ctl(&["restart", "beta"])["ok"], true);
    wait("beta restart", 45, || {
        let status = lab.status("beta");
        status["state"] == "ready" && pid(&status) != pid(&beta)
    });
    let after = fs::read_to_string(&checkpoint).unwrap();
    assert!(after.len() > before.len() && after.contains("fake save"));
    assert_eq!(lab.status("beta")["crashes_total"], 0);
    assert_eq!(lab.status("alpha")["state"], "ready");

    // Operator stop releases the reservation; the other instance continues.
    assert_eq!(lab.ctl(&["stop", "alpha"])["ok"], true);
    let stopped = lab.wait_state("alpha", "exited", 45);
    assert_eq!(stopped["last_exit"], "clean");
    assert!(!lab.marker("alpha"));
    assert_eq!(lab.status("beta")["state"], "ready");

    assert!(lab.shutdown().success());
    assert!(!lab.marker("beta"));
    for node in ["alpha", "beta"] {
        let runs = fs::read_dir(lab.root.join(node))
            .unwrap()
            .flatten()
            .filter(|entry| {
                entry
                    .file_name()
                    .to_string_lossy()
                    .starts_with("heimdall-run-")
            })
            .count();
        assert!(runs <= 3, "{node} kept {runs} runs");
    }
}

#[test]
fn faults_a_crash_loop_and_restarts_on_operator_start() {
    // The production 15-minute window: on a loaded machine each launch can
    // take 20 s or more, and a 60 s window would let early crashes age out.
    let config =
        two_nodes("", "").replace("crash_window_seconds = 60", "crash_window_seconds = 900");
    assert!(config.contains("crash_window_seconds = 900"));
    let mut lab = Lab::new("loop", 1, &config, &["alpha", "beta"]);
    lab.mode("alpha", "crash-after=0.3");
    lab.start();
    lab.wait_state("beta", "ready", 45);
    let faulted = lab.wait_state("alpha", "faulted", 30);
    assert!(
        faulted["last_error"]
            .as_str()
            .unwrap()
            .contains("crash loop")
    );
    assert_eq!(faulted["crashes_total"], 3);
    assert_eq!(faulted["reservation_held"], true);
    // A plain-language incident report for the owner, linked from status.
    let incident = faulted["incident"]
        .as_str()
        .expect("an incident report")
        .to_string();
    assert!(incident.contains("incidents"), "{incident}");
    let report = fs::read_to_string(&incident).unwrap();
    assert!(
        report.starts_with("# Server `alpha` stopped and needs you"),
        "{report}"
    );
    assert!(report.contains("kept crashing"), "{report}");
    assert!(report.contains("start alpha"), "{report}");
    assert_eq!(lab.launches("alpha").len(), 3);
    thread::sleep(Duration::from_secs(3));
    assert_eq!(lab.launches("alpha").len(), 3, "retried after faulting");
    assert_eq!(lab.status("beta")["state"], "ready");

    fs::remove_file(lab.root.join("alpha/fake-mode.txt")).unwrap();
    assert_eq!(lab.ctl(&["start", "alpha"])["ok"], true);
    let started = lab.wait_state("alpha", "ready", 45);
    assert!(
        started["incident"].is_null(),
        "start acknowledges the incident"
    );
    assert!(lab.shutdown().success());
    assert!(!lab.marker("alpha") && !lab.marker("beta"));
}

#[test]
fn watchdog_restarts_or_warns_on_a_stalled_simulation_clock() {
    let mut lab = Lab::new(
        "hang",
        2,
        // Only this test wants a quick watchdog; elsewhere a 30 s timeout
        // keeps a starved stub from being restarted as hung.
        &two_nodes("", "watchdog_mode = \"warn\"")
            .replace("tick_timeout_seconds = 30", "tick_timeout_seconds = 4"),
        &["alpha", "beta"],
    );
    lab.start();
    let alpha = lab.wait_state("alpha", "ready", 45);
    let beta = lab.wait_state("beta", "ready", 45);
    lab.mode("alpha", "hang");
    lab.mode("beta", "hang");
    wait("alpha watchdog restart", 45, || {
        lab.status("alpha")["crashes_total"] == 1
    });
    fs::remove_file(lab.root.join("alpha/fake-mode.txt")).unwrap();
    let restarted = lab.wait_state("alpha", "ready", 45);
    assert_ne!(pid(&restarted), pid(&alpha));
    assert!(
        restarted["last_exit"]
            .as_str()
            .unwrap()
            .contains("simulation clock")
    );
    wait("beta hang warning", 15, || {
        lab.status("beta")["watchdog"]
            .as_str()
            .unwrap_or_default()
            .starts_with("hung")
    });
    let warned = lab.status("beta");
    assert_eq!(warned["state"], "ready");
    assert_eq!(pid(&warned), pid(&beta));
    assert_eq!(warned["crashes_total"], 0);
    lab.mode("beta", "");
    wait("beta recovered", 15, || {
        lab.status("beta")["watchdog"] == "healthy"
    });
    assert!(lab.shutdown().success());
}

#[test]
fn scheduled_restart_announces_a_countdown_and_saves_first() {
    let schedule = "[instance.schedule]\nevery_seconds = 40\ncountdown_seconds = [20, 10]\n\
                    message = \"Restart in {time}\"";
    let mut lab = Lab::new("schedule", 3, &two_nodes(schedule, ""), &["alpha", "beta"]);
    lab.start();
    let first = lab.wait_state("alpha", "ready", 45);
    let beta = lab.wait_state("beta", "ready", 45);
    assert!(first["next_scheduled_restart_unix"].as_u64().is_some());
    // Marks 20 s after ready and 10 s apart: a worker stalled for a few
    // seconds on a loaded machine still announces both.
    let deadline = Instant::now() + patient(80);
    let second = loop {
        let status = lab.status("alpha");
        if status["state"] == "ready" && pid(&status) != pid(&first) {
            break status;
        }
        assert!(Instant::now() < deadline, "no scheduled restart: {status}");
        thread::sleep(Duration::from_millis(200));
    };
    assert_eq!(second["crashes_total"], 0);
    let chat = fs::read_to_string(lab.root.join("alpha/fake-chat.log")).unwrap();
    // Normally both lines. A worker stalled past the 20 s mark skips it
    // (never said late), but the 10 s line is always said, and kept true.
    let expected = ["Restart in 20 seconds", "Restart in 10 seconds"];
    let lines: Vec<_> = chat.lines().take(2).collect();
    assert!(
        !lines.is_empty() && expected.ends_with(&lines),
        "{lines:?}\n{}",
        lab.trace()
    );
    let checkpoint = fs::read_to_string(lab.root.join("alpha/Saves/World/Sandbox.sbc")).unwrap();
    assert!(checkpoint.contains(&format!("pid {}", pid(&first))));
    assert_eq!(pid(&lab.status("beta")), pid(&beta));
    assert!(lab.shutdown().success());
}

#[test]
fn a_restarted_supervisor_adopts_the_live_child() {
    let mut lab = Lab::new("adopt", 4, &two_nodes("", ""), &["alpha", "beta"]);
    lab.start();
    let alpha = lab.wait_state("alpha", "ready", 45);
    lab.wait_state("beta", "ready", 45);
    // Kill only the supervisor: without KILL_ON_JOB_CLOSE the worlds live on.
    let mut supervisor = lab.supervisor.take().unwrap();
    supervisor.kill().unwrap();
    supervisor.wait().unwrap();
    thread::sleep(Duration::from_secs(1));
    assert!(lab.marker("alpha"));
    let _ = fs::remove_file(lab.root.join("state/control.json"));
    lab.start();
    let adopted = lab.wait_state("alpha", "ready", 45);
    assert_eq!(adopted["adopted"], true);
    // The named job keeps Job Object control across the supervisor restart.
    assert_eq!(adopted["in_job"], true);
    assert_eq!(pid(&adopted), pid(&alpha));
    assert_eq!(lab.launches("alpha").len(), 1);
    assert!(lab.shutdown().success());
    assert!(!lab.marker("alpha") && !lab.marker("beta"));
}

#[test]
fn an_occupied_port_blocks_launch_and_faults_without_touching_the_other() {
    let mut lab = Lab::new("ports", 5, &two_nodes("", ""), &["alpha", "beta"]);
    let held = TcpListener::bind((Ipv4Addr::LOCALHOST, lab.ports(0).api)).unwrap();
    lab.start();
    lab.wait_state("beta", "ready", 45);
    let faulted = lab.wait_state("alpha", "faulted", 30);
    assert!(
        faulted["last_exit"]
            .as_str()
            .unwrap()
            .contains("native API port")
    );
    assert!(lab.launches("alpha").is_empty());
    drop(held);
    assert_eq!(lab.ctl(&["start", "alpha"])["ok"], true);
    lab.wait_state("alpha", "ready", 45);
    assert!(lab.shutdown().success());
}

#[test]
fn single_run_command_saves_stops_and_releases() {
    let lab = Lab::new("single", 6, &two_nodes("", ""), &["alpha", "beta"]);
    let output = Command::new(HOST)
        .args(["run"])
        .arg(lab.root.join("alpha.toml"))
        .arg("--stop-after-ready")
        .output()
        .unwrap();
    let text = String::from_utf8_lossy(&output.stdout);
    assert!(
        output.status.success(),
        "{text}{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(text.contains("stage=saved") && text.contains("stage=exited"));
    assert!(!lab.marker("alpha"));

    let held = TcpListener::bind((Ipv4Addr::LOCALHOST, lab.ports(0).api)).unwrap();
    let output = Command::new(HOST)
        .args(["run"])
        .arg(lab.root.join("alpha.toml"))
        .arg("--stop-after-ready")
        .output()
        .unwrap();
    let error = String::from_utf8_lossy(&output.stderr);
    assert!(!output.status.success() && error.contains("native API port"));
    assert!(!lab.marker("alpha"));
    drop(held);
    let _ = Path::new(&lab.root);
}

#[test]
fn shutdown_leaves_an_unresponsive_world_running_and_kill_stops_it() {
    let mut lab = Lab::new(
        "frozen",
        7,
        &two_nodes("watchdog_mode = \"off\"", ""),
        &["alpha", "beta"],
    );
    lab.start();
    let alpha = lab.wait_state("alpha", "ready", 45);
    lab.wait_state("beta", "ready", 45);

    // Operator kill: unsaved, not a crash, no restart, reservation kept.
    assert_eq!(lab.ctl(&["kill", "beta"])["ok"], true);
    let killed = lab.wait_state("beta", "exited", 45);
    assert_eq!(killed["last_exit"], "killed by operator");
    assert_eq!(killed["crashes_total"], 0);
    assert_eq!(killed["unclean"], true);
    thread::sleep(Duration::from_secs(3));
    assert_eq!(
        lab.launches("beta").len(),
        1,
        "a killed instance was restarted"
    );
    assert!(lab.marker("beta"));

    // An unresponsive world cannot be saved, so shutdown leaves it running.
    lab.mode("alpha", "freeze-api");
    let status = lab.shutdown();
    assert!(!status.success(), "retained reservations must be reported");
    let trace = lab.trace();
    assert!(trace.contains("stop-held"), "{trace}");
    assert_eq!(trace.matches("stop-held").count(), 1, "{trace}");
    assert!(lab.marker("alpha"));
    let still = Command::new("tasklist")
        .args(["/FI", &format!("PID eq {}", pid(&alpha))])
        .output()
        .unwrap();
    assert!(String::from_utf8_lossy(&still.stdout).contains(&pid(&alpha).to_string()));
}

// ---- Bridge enrollment against a real Controller (L1's routes) ----

const OPERATOR: &str = "l4-operator-token-0123456789abcdef0123456789";
const CLUSTER: &str = "00000000000000000000000000000004";

/// The current workspace Controller, built once per test process into its
/// own target directory (no lock contention with the running `cargo test`).
fn controller_binary() -> PathBuf {
    static BUILT: std::sync::OnceLock<PathBuf> = std::sync::OnceLock::new();
    BUILT
        .get_or_init(|| {
            let target = Path::new(HOST)
                .parent()
                .and_then(Path::parent)
                .unwrap()
                .join("l4-controller");
            let manifest = Path::new(env!("CARGO_MANIFEST_DIR")).join("../Cargo.toml");
            let output = Command::new(std::env::var("CARGO").unwrap_or_else(|_| "cargo".into()))
                .args([
                    "build",
                    "--offline",
                    "--locked",
                    "-p",
                    "heimdall-controller",
                ])
                .arg("--manifest-path")
                .arg(&manifest)
                .env("CARGO_TARGET_DIR", &target)
                .output()
                .unwrap();
            assert!(
                output.status.success(),
                "cannot build heimdall-controller: {}",
                String::from_utf8_lossy(&output.stderr)
            );
            target.join("debug").join("heimdall-controller.exe")
        })
        .clone()
}

struct Controller {
    child: Child,
    address: String,
}

impl Controller {
    fn start(root: &Path) -> Self {
        use std::io::{BufRead, BufReader};
        fs::write(root.join("operator.token"), OPERATOR).unwrap();
        let mut child = Command::new(controller_binary())
            .args(["serve", "127.0.0.1:0"])
            .arg(root.join("authority.db"))
            .arg(CLUSTER)
            .arg("--operator-token-file")
            .arg(root.join("operator.token"))
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let mut line = String::new();
        BufReader::new(child.stdout.take().unwrap())
            .read_line(&mut line)
            .unwrap();
        let address = line.trim().strip_prefix("listening=").unwrap().to_string();
        Self { child, address }
    }
}

impl Drop for Controller {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// Register grid `grid` owned by `node` (an operator command) and return
/// its sensitive read path, `/v1/authority/<grid>`.
fn register_grid(address: &str, grid: u128, node: &str) -> String {
    let body = serde_json::json!({
        "schema": "heimdall.transfer-command.v1",
        "requestId": format!("{:032x}", grid),
        "expectedRevision": 0,
        "command": {"register": {"owner": {"node": node, "epoch": "1"}}},
    })
    .to_string();
    let path = format!("/v1/authority/{grid:032x}");
    let status = request(
        address,
        "POST",
        &format!("{path}/commands"),
        Some(OPERATOR),
        &body,
    );
    assert_eq!(status, 200, "grid registration failed");
    path
}

/// One HTTP/1.1 GET; returns the status code.
fn http(address: &str, path: &str, token: Option<&str>) -> u16 {
    request(address, "GET", path, token, "")
}

fn request(address: &str, method: &str, path: &str, token: Option<&str>, body: &str) -> u16 {
    use std::io::{Read, Write};
    let mut socket = std::net::TcpStream::connect(address).unwrap();
    socket
        .set_read_timeout(Some(Duration::from_secs(10)))
        .unwrap();
    let auth = token.map_or(String::new(), |token| {
        format!("Authorization: Bearer {token}\r\n")
    });
    write!(
        socket,
        "{method} {path} HTTP/1.1\r\nHost: {address}\r\n{auth}Content-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    )
    .unwrap();
    let mut response = String::new();
    let _ = socket.read_to_string(&mut response);
    response
        .split_ascii_whitespace()
        .nth(1)
        .and_then(|code| code.parse().ok())
        .unwrap_or(0)
}

fn bridge_config(extra_alpha: &str, controller: &str) -> String {
    let bridge = format!(
        "\n[bridge]\ncontroller = \"{controller}\"\noperator_token_file = \"operator.token\"\n"
    );
    two_nodes(extra_alpha, "").replacen("\n[[instance]]", &format!("{bridge}\n[[instance]]"), 1)
}

/// `<instance root>\heimdall\bridge-credential.json` (BRIDGE-CHANNEL.md).
fn bridge_of(lab: &Lab, node: &str, _status: &Value) -> (PathBuf, Value) {
    let path = lab
        .root
        .join(node)
        .join("heimdall")
        .join("bridge-credential.json");
    let file: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    assert_eq!(file["schema"], "heimdall.bridge-credential.v1", "{file}");
    assert!(
        file["sequence"].as_str().is_some_and(|s| !s.is_empty()),
        "{file}"
    );
    (path, file)
}

fn session_of(status: &Value) -> String {
    status["bridge"]
        .as_str()
        .unwrap()
        .strip_prefix("enrolled session=")
        .unwrap_or_else(|| panic!("not enrolled: {status}"))
        .to_string()
}

/// A lab whose supervisor config points at a freshly started Controller.
fn bridge_lab(name: &str, slot: u16, extra_alpha: &str) -> (Lab, Controller) {
    let lab = Lab::new(name, slot, "", &["alpha", "beta"]);
    let controller = Controller::start(&lab.root);
    let text = bridge_config(extra_alpha, &controller.address)
        .replace("{control}", &(lab.base + 19).to_string());
    fs::write(&lab.config, text).unwrap();
    (lab, controller)
}

#[test]
fn enrolls_each_boot_hands_the_file_to_the_child_and_fails_closed() {
    let world = "world_id = \"000000000000000000000000000000a1\"";
    let (mut lab, controller) = bridge_lab("bridge", 8, world);
    lab.start();
    let alpha = lab.wait_state("alpha", "ready", 45);
    let beta = lab.wait_state("beta", "ready", 45);
    let first = session_of(&alpha);
    assert_eq!(session_of(&beta).len(), 32);

    // The child got the path, the file names this boot, and it authenticates.
    let (path, file) = bridge_of(&lab, "alpha", &alpha);
    let seen = fs::read_to_string(lab.root.join("alpha/fake-env.txt")).unwrap();
    assert_eq!(Path::new(&seen), path);
    assert_eq!(file["node"], "alpha");
    assert_eq!(file["session"], first.as_str());
    assert_eq!(file["world"], "000000000000000000000000000000a1");
    assert_eq!(file["cluster"], CLUSTER);
    let credential = file["credential"].as_str().unwrap().to_string();
    let read = register_grid(&controller.address, 0x51, "alpha");
    let (_, beta_file) = bridge_of(&lab, "beta", &beta);
    let beta_credential = beta_file["credential"].as_str().unwrap();
    assert_eq!(http(&controller.address, &read, Some(&credential)), 200);
    assert_eq!(http(&controller.address, &read, None), 401);
    assert_eq!(http(&controller.address, &read, Some(beta_credential)), 403);

    // A crash relaunch enrolls a new session; the old credential stops
    // working and the old boot's file is gone.
    kill_pid(&pid(&alpha).to_string());
    let deadline = Instant::now() + patient(45);
    let second = loop {
        let status = lab.status("alpha");
        if status["state"] == "ready" && pid(&status) != pid(&alpha) {
            break status;
        }
        assert!(Instant::now() < deadline, "alpha not relaunched: {status}");
        thread::sleep(Duration::from_millis(150));
    };
    assert_ne!(session_of(&second), first);
    let (new_path, new_file) = bridge_of(&lab, "alpha", &second);
    assert_eq!(new_path, path);
    assert_ne!(
        new_file["session"], file["session"],
        "the crashed boot's file survived"
    );
    let new_credential = new_file["credential"].as_str().unwrap();
    assert_eq!(http(&controller.address, &read, Some(&credential)), 401);
    assert_eq!(http(&controller.address, &read, Some(new_credential)), 200);

    // A stop revokes the boot's credential (401 at once) and deletes the file.
    let new_credential = new_credential.to_string();
    assert_eq!(lab.ctl(&["stop", "alpha"])["ok"], true);
    let stopped = lab.wait_state("alpha", "exited", 120);
    assert_eq!(stopped["bridge"], "revoked; removed", "{stopped}");
    assert!(!new_path.exists());
    assert_eq!(http(&controller.address, &read, Some(&new_credential)), 401);

    // Fail closed: with the Controller gone, beta still restarts, without a
    // bridge file, and the status says why.
    drop(controller);
    assert_eq!(lab.ctl(&["restart", "beta"])["ok"], true);
    let deadline = Instant::now() + patient(45);
    let degraded = loop {
        let status = lab.status("beta");
        if status["state"] == "ready" && pid(&status) != pid(&beta) {
            break status;
        }
        assert!(Instant::now() < deadline, "beta not restarted: {status}");
        thread::sleep(Duration::from_millis(150));
    };
    let reason = degraded["bridge"].as_str().unwrap();
    assert!(reason.starts_with("unavailable: "), "{degraded}");
    assert!(
        !lab.root
            .join("beta/heimdall/bridge-credential.json")
            .exists()
    );
    assert_eq!(
        fs::read_to_string(lab.root.join("beta/fake-env.txt")).unwrap(),
        ""
    );
    assert!(lab.shutdown().success());
}

#[test]
fn an_adopted_boot_keeps_its_enrollment() {
    let (mut lab, controller) = bridge_lab("bridge-adopt", 9, "");
    lab.start();
    let alpha = lab.wait_state("alpha", "ready", 45);
    lab.wait_state("beta", "ready", 45);
    let (path, before) = bridge_of(&lab, "alpha", &alpha);
    let mut supervisor = lab.supervisor.take().unwrap();
    supervisor.kill().unwrap();
    supervisor.wait().unwrap();
    let _ = fs::remove_file(lab.root.join("state/control.json"));
    lab.start();
    let adopted = lab.wait_state("alpha", "ready", 45);
    assert_eq!(adopted["adopted"], true);
    assert_eq!(adopted["in_job"], true);
    assert_eq!(adopted["bridge"], "adopted: existing enrollment kept");
    let (_, after) = bridge_of(&lab, "alpha", &adopted);
    assert_eq!(before, after, "an adopted boot was re-enrolled");
    let credential = after["credential"].as_str().unwrap().to_string();
    let read = register_grid(&controller.address, 0x52, "alpha");
    assert_eq!(http(&controller.address, &read, Some(&credential)), 200);
    assert!(lab.shutdown().success());
    assert!(!path.exists(), "shutdown left the bridge file");
    // The adopted boot's credential is revoked at its end too.
    assert_eq!(http(&controller.address, &read, Some(&credential)), 401);
}

// ---- SteamCMD update with canary and rollback (fake SteamCMD) ----

fn host_update(lab: &Lab, args: &[&str]) -> (bool, String) {
    let output = Command::new(HOST)
        .arg("update")
        .arg(args[0])
        .arg(lab.root.join("update.toml"))
        .args(&args[1..])
        .output()
        .unwrap();
    let text = format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    (output.status.success(), text)
}

fn staged_install(text: &str) -> String {
    text.lines()
        .find_map(|line| line.strip_prefix("stage=staged install="))
        .and_then(|rest| rest.split(" build=").next())
        .unwrap_or_else(|| panic!("no staged install in: {text}"))
        .to_string()
}

#[test]
fn stages_a_new_install_proves_it_on_a_canary_promotes_and_rolls_back() {
    let mut lab = Lab::new("update", 10, "", &["alpha", "canary"]);
    let root = lab.root.clone();
    // Baseline install: the lab's fake server plus a build 26815074 manifest.
    fs::create_dir_all(root.join("install/steamapps")).unwrap();
    fs::write(
        root.join("install/steamapps/appmanifest_298740.acf"),
        "\"AppState\"\n{\n\t\"buildid\"\t\t\"26815074\"\n}\n",
    )
    .unwrap();
    fs::create_dir_all(root.join("steamcmd")).unwrap();
    fs::copy(FAKE, root.join("steamcmd/steamcmd.exe")).unwrap();
    fs::write(root.join("steamcmd/fake-steam-build.txt"), "26900001").unwrap();
    fs::write(
        root.join("update.toml"),
        "schema = 1\nsteamcmd = \"steamcmd/steamcmd.exe\"\ninstalls = \"installs\"\n\
         channel = \"installs/channel.toml\"\nbaseline = \"install\"\nmin_free_gb = 0\n\
         steamcmd_timeout_minutes = 1\nverify_signature = false\n\
         executable = \"DedicatedServer64/heimdall-fake-dedicated.exe\"\n",
    )
    .unwrap();
    let (ok, text) = host_update(&lab, &["init"]);
    assert!(ok && text.contains("build=26815074"), "{text}");
    // Alpha follows the channel; the canary has its own copied world.
    fs::write(
        root.join("alpha.toml"),
        "schema = 1\nnode_id = \"alpha\"\ninstall_channel = \"installs/channel.toml\"\n\
         runtime_root = \"alpha-runtimes\"\ninstance = \"alpha\"\nworld = \"Saves/World\"\n\
         executable = \"DedicatedServer64/heimdall-fake-dedicated.exe\"\n",
    )
    .unwrap();
    let (ok, text) = host_update(&lab, &["check"]);
    assert!(
        ok && text.contains("current_build=26815074 available_build=26900001"),
        "{text}"
    );
    let args = fs::read_to_string(root.join("steamcmd/fake-steam-args.txt")).unwrap();
    assert!(
        args.contains("+login anonymous") && args.ends_with("+quit"),
        "{args}"
    );

    // A failed install leaves nothing staged and the channel untouched.
    fs::write(root.join("steamcmd/fake-steam-fail.txt"), "").unwrap();
    let (ok, text) = host_update(&lab, &["stage"]);
    assert!(
        !ok && text.contains("half-staged install was removed"),
        "{text}"
    );
    fs::remove_file(root.join("steamcmd/fake-steam-fail.txt")).unwrap();
    let leftovers = fs::read_dir(root.join("installs"))
        .unwrap()
        .flatten()
        .filter(|entry| entry.file_name().to_string_lossy().starts_with("298740-"))
        .count();
    assert_eq!(leftovers, 0);

    let (ok, text) = host_update(&lab, &["stage"]);
    assert!(ok, "{text}");
    let staged = staged_install(&text);
    assert!(staged.contains("298740-26900001-"), "{staged}");
    assert!(host_update(&lab, &["verify", &staged]).0);
    // No promotion without a passed canary.
    let (ok, text) = host_update(&lab, &["promote", &staged]);
    assert!(!ok && text.contains("no canary record"), "{text}");

    // Without a runtime root the canary refuses to run inside the install.
    let canary = root.join("canary.toml").display().to_string();
    let (ok, text) = host_update(&lab, &["canary", &staged, &canary, "4"]);
    assert!(!ok && text.contains("runtime_root"), "{text}");
    let spec = fs::read_to_string(&canary).unwrap();
    fs::write(
        &canary,
        spec.replace(
            "instance = ",
            "runtime_root = \"canary-runtimes\"\ninstance = ",
        ),
    )
    .unwrap();
    // A 12 s soak: on a loaded machine the fake server's clock can sit still
    // for a few seconds, which a 4 s soak reads as a frozen server.
    let (ok, text) = host_update(&lab, &["canary", &staged, &canary, "12"]);
    assert!(ok && text.contains("canary=passed"), "{text}");
    // L9-01 #12: the canary record is bound to the seal; one without the
    // seal's digest (or for another seal) does not promote.
    let record_path = fs::read_dir(root.join("installs/canary"))
        .unwrap()
        .flatten()
        .map(|entry| entry.path())
        .find(|path| path.to_string_lossy().contains("298740-26900001-"))
        .unwrap();
    let record = fs::read_to_string(&record_path).unwrap();
    let mut unbound: serde_json::Value = serde_json::from_str(&record).unwrap();
    assert_eq!(
        unbound["seal_sha256"].as_str().map(str::len),
        Some(64),
        "{record}"
    );
    unbound["seal_sha256"] = "0".repeat(64).into();
    fs::write(&record_path, unbound.to_string()).unwrap();
    let (ok, text) = host_update(&lab, &["promote", &staged]);
    assert!(!ok && text.contains("run the canary again"), "{text}");
    fs::write(&record_path, record).unwrap();
    let (ok, text) = host_update(&lab, &["promote", &staged]);
    assert!(ok && text.contains("previous_build=26815074"), "{text}");

    // Alpha boots on the promoted build.
    let supervisor = format!("{BASE}\n[[instance]]\nspec = \"alpha.toml\"\n")
        .replace("{control}", &(lab.base + 19).to_string());
    fs::write(&lab.config, supervisor).unwrap();
    lab.start();
    let first = lab.wait_state("alpha", "ready", 45);
    assert_eq!(first["build"], "26900001", "{first}");
    assert!(
        first["runtime"]
            .as_str()
            .unwrap()
            .contains("alpha-runtimes"),
        "{first}"
    );
    // Running from the runtime left the sealed install untouched.
    assert!(host_update(&lab, &["verify", &staged]).0);

    // Rollback switches the channel back; the next restart uses the old build.
    let (ok, text) = host_update(&lab, &["rollback"]);
    assert!(ok && text.contains("build=26815074"), "{text}");
    assert_eq!(lab.ctl(&["restart", "alpha"])["ok"], true);
    let deadline = Instant::now() + patient(40);
    let second = loop {
        let status = lab.status("alpha");
        if status["state"] == "ready" && pid(&status) != pid(&first) {
            break status;
        }
        assert!(Instant::now() < deadline, "no restart: {status}");
        thread::sleep(Duration::from_millis(150));
    };
    assert_eq!(second["build"], "26815074", "{second}");
    assert_eq!(second["crashes_total"], 0);
    // The rejected install cannot be promoted again, and tampering is caught.
    let (ok, text) = host_update(&lab, &["promote", &staged]);
    assert!(!ok && text.contains("rejected"), "{text}");
    fs::write(Path::new(&staged).join("steamapps/extra.txt"), "x").unwrap();
    let (ok, text) = host_update(&lab, &["verify", &staged]);
    assert!(!ok && text.contains("no longer matches its seal"), "{text}");
    assert!(lab.shutdown().success());
}

#[test]
fn a_save_counts_only_once_the_world_files_are_on_disk() {
    let mut lab = Lab::new("save", 12, &two_nodes("", ""), &["alpha", "beta"]);
    lab.start();
    let first = lab.wait_state("alpha", "ready", 45);
    lab.wait_state("beta", "ready", 45);
    // L9-05: these specs have no runtime_root, so nothing seals their code.
    let trace = lab.trace();
    assert!(
        trace.contains("warning=no-runtime-seal node=alpha")
            && trace.contains("warning=no-runtime-seal node=beta"),
        "{trace}"
    );

    // Keen-like fault: END is logged before the sector file reaches disk.
    // The restart must wait for the file (about 2 s) before stopping.
    lab.mode("alpha", "late-sector");
    assert_eq!(lab.ctl(&["restart", "alpha"])["ok"], true);
    wait("alpha restarted", 45, || {
        let status = lab.status("alpha");
        status["state"] == "ready" && pid(&status) != pid(&first)
    });
    let trace = lab.trace();
    let waited: u64 = trace
        .lines()
        .find(|line| line.contains("event=saved") && line.contains("node=alpha"))
        .and_then(|line| line.split("waited_ms=").nth(1))
        .and_then(|rest| rest.split_whitespace().next())
        .and_then(|value| value.parse().ok())
        .unwrap_or_else(|| panic!("no save evidence: {trace}"));
    assert!(
        waited >= 2000,
        "stopped before the sector was on disk: {waited} ms"
    );
    let sector = fs::read_to_string(lab.root.join("alpha/Saves/World/SANDBOX_0_0_0_.sbs")).unwrap();
    assert!(sector.contains(&format!("pid {}", pid(&first))));

    // A sector file that never completes is not a save: the stop is held
    // and the world keeps running.
    let second = lab.status("alpha");
    lab.mode("alpha", "partial-sector");
    assert_eq!(lab.ctl(&["stop", "alpha"])["ok"], true);
    wait("stop held", 45, || {
        lab.status("alpha")["last_error"]
            .as_str()
            .is_some_and(|error| error.contains("not proven on disk"))
    });
    let held = lab.status("alpha");
    assert_eq!(held["state"], "ready", "{held}");
    assert_eq!(pid(&held), pid(&second));
    assert!(
        held["last_error"]
            .as_str()
            .unwrap()
            .contains("sector-incomplete"),
        "{held}"
    );

    lab.mode("alpha", "");
    assert_eq!(lab.ctl(&["stop", "alpha"])["ok"], true);
    let stopped = lab.wait_state("alpha", "exited", 45);
    assert_eq!(stopped["last_exit"], "clean");
    assert!(lab.shutdown().success());
}

// ---- Slice D: plugin deployment, operator API, rolling update ----

const API_TOKEN: &str = "l4-api-operator-token-0123456789abcdef0123456789";
const PLUGIN_FILES: [&str; 6] = [
    "Heimdall.Native.Commands.dll",
    "Heimdall.Native.Backup.dll",
    "Heimdall.Native.Fence.dll",
    "Heimdall.Native.Destination.dll",
    "Heimdall.Native.Shared.dll",
    "0Harmony.dll",
];

/// One HTTP/1.1 request to the operator API; `Host` defaults to the API.
fn api(
    port: u16,
    method: &str,
    path: &str,
    token: Option<&str>,
    extra: &[(&str, &str)],
    body: &str,
) -> (u16, Value) {
    use std::io::{Read, Write};
    let mut socket = std::net::TcpStream::connect((Ipv4Addr::LOCALHOST, port)).unwrap();
    socket
        .set_read_timeout(Some(Duration::from_secs(10)))
        .unwrap();
    let mut head = format!("{method} {path} HTTP/1.1\r\n");
    if !extra
        .iter()
        .any(|(name, _)| name.eq_ignore_ascii_case("host"))
    {
        head += &format!("Host: 127.0.0.1:{port}\r\n");
    }
    for (name, value) in extra {
        head += &format!("{name}: {value}\r\n");
    }
    if let Some(token) = token {
        head += &format!("Authorization: Bearer {token}\r\n");
    }
    head += &format!(
        "Content-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        body.len()
    );
    socket.write_all(head.as_bytes()).unwrap();
    socket.write_all(body.as_bytes()).unwrap();
    let mut response = String::new();
    let _ = socket.read_to_string(&mut response);
    let (header, body) = response.split_once("\r\n\r\n").unwrap_or((&response, ""));
    let status = header
        .split_ascii_whitespace()
        .nth(1)
        .and_then(|code| code.parse().ok())
        .unwrap_or(0);
    (status, serde_json::from_str(body).unwrap_or(Value::Null))
}

/// A lab whose alpha and beta follow an install channel, with a fake
/// SteamCMD, a plugin folder, the operator API and an update config.
fn channel_lab(name: &str, slot: u16, alpha_plugins: &str) -> (Lab, u16) {
    let lab = Lab::new(name, slot, "", &["alpha", "beta", "canary"]);
    let root = lab.root.clone();
    fs::create_dir_all(root.join("install/steamapps")).unwrap();
    fs::write(
        root.join("install/steamapps/appmanifest_298740.acf"),
        "\"AppState\"\n{\n\t\"buildid\"\t\t\"26815074\"\n}\n",
    )
    .unwrap();
    fs::write(
        root.join("install/DedicatedServer64/Sandbox.Game.dll"),
        "fake engine base",
    )
    .unwrap();
    fs::create_dir_all(root.join("steamcmd")).unwrap();
    fs::copy(FAKE, root.join("steamcmd/steamcmd.exe")).unwrap();
    fs::write(root.join("steamcmd/fake-steam-build.txt"), "26900001").unwrap();
    fs::write(
        root.join("update.toml"),
        format!(
            "schema = 1\nsteamcmd = \"steamcmd/steamcmd.exe\"\ninstalls = \"installs\"\n\
             channel = \"installs/channel.toml\"\nbaseline = \"install\"\nmin_free_gb = 0\n\
             steamcmd_timeout_minutes = 1\nverify_signature = false\nexecutable = \"{STUB}\"\n"
        ),
    )
    .unwrap();
    assert!(host_update(&lab, &["init"]).0);
    for node in ["alpha", "beta"] {
        fs::write(
            root.join(format!("{node}.toml")),
            format!(
                "schema = 1\nnode_id = \"{node}\"\ninstall_channel = \"installs/channel.toml\"\n\
                 runtime_root = \"{node}-runtimes\"\ninstance = \"{node}\"\nworld = \"Saves/World\"\n\
                 executable = \"{STUB}\"\n"
            ),
        )
        .unwrap();
    }
    let canary = fs::read_to_string(root.join("canary.toml")).unwrap();
    fs::write(
        root.join("canary.toml"),
        canary.replace(
            "instance = ",
            "runtime_root = \"canary-runtimes\"\ninstance = ",
        ),
    )
    .unwrap();
    fs::create_dir_all(root.join("plugins")).unwrap();
    for file in PLUGIN_FILES {
        fs::write(root.join("plugins").join(file), format!("fake {file}")).unwrap();
    }
    fs::write(root.join("operator.token"), API_TOKEN).unwrap();
    let api_port = lab.base + 18;
    let config = format!(
        "{BASE}\nplugin_dir = \"plugins\"\nupdate_config = \"update.toml\"\n\n\
         [api]\nlisten = \"127.0.0.1:{api_port}\"\noperator_token_file = \"operator.token\"\n\n\
         [[instance]]\nspec = \"alpha.toml\"\nplugins = [{alpha_plugins}]\n\n\
         [[instance]]\nspec = \"beta.toml\"\n"
    )
    .replace("{control}", &(lab.base + 19).to_string());
    // Top-level keys must precede the tables: move them above [timeouts].
    let config = config
        .replacen(
            "\nplugin_dir = \"plugins\"\nupdate_config = \"update.toml\"\n",
            "\n",
            1,
        )
        .replacen(
            "run_retention = 3\n",
            "run_retention = 3\nplugin_dir = \"plugins\"\nupdate_config = \"update.toml\"\n",
            1,
        );
    fs::write(&lab.config, config).unwrap();
    (lab, api_port)
}

fn launch_of(lab: &Lab, node: &str) -> Value {
    serde_json::from_slice(&fs::read(lab.root.join(node).join("fake-launch.json")).unwrap())
        .unwrap()
}

#[test]
fn deploys_plugins_into_the_launch_and_serves_the_operator_api() {
    let plugins = "\"commands\", \"backup\", \"fence\", \"destination\"";
    let (mut lab, port) = channel_lab("api", 13, plugins);
    lab.start();
    let alpha = lab.wait_state("alpha", "ready", 45);
    let beta = lab.wait_state("beta", "ready", 45);
    // control.json tells a local console where the HTTP API listens.
    let control: Value =
        serde_json::from_slice(&fs::read(lab.root.join("state/control.json")).unwrap()).unwrap();
    assert_eq!(control["api"], format!("127.0.0.1:{port}"), "{control}");
    assert_eq!(
        alpha["plugins"],
        serde_json::json!(["commands", "backup", "fence", "destination"])
    );

    // Alpha's launch carries one -plugin per plugin, all from one folder,
    // and each plugin's production environment.
    let launch = launch_of(&lab, "alpha");
    let args: Vec<String> = launch["args"]
        .as_array()
        .unwrap()
        .iter()
        .map(|arg| arg.as_str().unwrap().to_string())
        .collect();
    // One `-plugin` switch followed by every plugin path (Keen reads only
    // the first switch).
    assert_eq!(
        args.iter().filter(|arg| *arg == "-plugin").count(),
        1,
        "{args:?}"
    );
    let start = args.iter().position(|arg| arg == "-plugin").unwrap() + 1;
    let plugin_args: Vec<&String> = args[start..]
        .iter()
        .take_while(|arg| !arg.starts_with('-'))
        .collect();
    assert_eq!(plugin_args.len(), 4, "{args:?}");
    assert!(
        plugin_args
            .iter()
            .all(|path| path.contains(r"alpha\heimdall\plugins\"))
    );
    let env = &launch["env"];
    let runtime_engine = lab
        .root
        .join("alpha-runtimes/install/DedicatedServer64/Sandbox.Game.dll");
    let engine = sha256_hex(&fs::read(runtime_engine).unwrap());
    assert_eq!(env["HEIMDALL_COMMANDS_ENGINE"], engine.as_str());
    assert_eq!(env["HEIMDALL_FENCE_ENGINE"], engine.as_str());
    assert_eq!(env["HEIMDALL_FENCE_MODE"], "channel");
    assert_eq!(env["HEIMDALL_DEST_NODE"], "alpha");
    assert!(
        env["HEIMDALL_BACKUP_DIR"]
            .as_str()
            .unwrap()
            .ends_with(r"heimdall\backups")
    );
    for file in PLUGIN_FILES {
        assert!(
            lab.root.join("alpha/heimdall/plugins").join(file).is_file(),
            "{file}"
        );
    }
    // Beta enables none: no -plugin and no plugin variables.
    let beta_launch = launch_of(&lab, "beta");
    assert!(!beta_launch["args"].to_string().contains("-plugin"));
    assert!(beta_launch["env"].get("HEIMDALL_COMMANDS_ENGINE").is_none());

    // The API: authentication, Host and Origin checks, then real routes.
    assert_eq!(api(port, "GET", "/v1/status", None, &[], "").0, 401);
    assert_eq!(
        api(
            port,
            "GET",
            "/v1/status",
            Some("wrong-token-0123456789abcdef0123456789"),
            &[],
            ""
        )
        .0,
        401
    );
    assert_eq!(
        api(
            port,
            "GET",
            "/v1/status",
            Some(API_TOKEN),
            &[("Host", "evil.example:80")],
            ""
        )
        .0,
        421
    );
    assert_eq!(
        api(
            port,
            "GET",
            "/v1/status",
            Some(API_TOKEN),
            &[("Origin", "http://evil.example")],
            ""
        )
        .0,
        403
    );
    let (status, body) = api(port, "GET", "/v1/status", Some(API_TOKEN), &[], "");
    assert_eq!(status, 200);
    assert_eq!(body["schema"], "heimdall.supervisor-status.v1");
    assert_eq!(body["instances"].as_array().unwrap().len(), 2);
    assert_eq!(body["roll"]["state"], "idle");
    assert_eq!(
        api(
            port,
            "POST",
            "/v1/nodes/nobody/stop",
            Some(API_TOKEN),
            &[],
            ""
        )
        .0,
        404
    );
    let (status, _) = api(
        port,
        "POST",
        "/v1/nodes/beta/restart",
        Some(API_TOKEN),
        &[],
        "",
    );
    assert_eq!(status, 202);
    wait("beta restarted through the API", 40, || {
        let now = lab.status("beta");
        now["state"] == "ready" && pid(&now) != pid(&beta)
    });
    let (status, updates) = api(port, "GET", "/v1/updates", Some(API_TOKEN), &[], "");
    assert_eq!(status, 200, "{updates}");
    assert_eq!(updates["channel"]["currentBuild"], "26815074");
    assert_eq!(updates["installs"][0]["role"], "current");
    assert!(lab.shutdown().success());
}

fn sha256_hex(bytes: &[u8]) -> String {
    use sha2::{Digest, Sha256};
    Sha256::digest(bytes)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

fn stage_and_canary(lab: &Lab) -> String {
    let (ok, text) = host_update(lab, &["stage", "--allow-same-build"]);
    assert!(ok, "{text}");
    let staged = staged_install(&text);
    let canary = lab.root.join("canary.toml").display().to_string();
    let (ok, text) = host_update(lab, &["canary", &staged, &canary, "3"]);
    assert!(ok, "{text}");
    staged
}

fn wait_roll(port: u16, state: &str, seconds: u64) -> Value {
    let deadline = Instant::now() + patient(seconds);
    loop {
        let (_, roll) = api(port, "GET", "/v1/updates/roll", Some(API_TOKEN), &[], "");
        if roll["state"] == state {
            return roll;
        }
        assert!(
            roll["state"] == "running" && Instant::now() < deadline,
            "roll did not reach {state}: {roll}"
        );
        thread::sleep(Duration::from_millis(500));
    }
}

#[test]
fn rolls_an_update_node_by_node_and_stops_at_a_node_that_fails() {
    let (mut lab, port) = channel_lab("roll", 14, "");
    lab.start();
    lab.wait_state("alpha", "ready", 45);
    lab.wait_state("beta", "ready", 45);
    let staged = stage_and_canary(&lab);

    // A dry run checks and plans the roll but changes nothing.
    let channel_before = fs::read_to_string(lab.root.join("installs/channel.toml")).unwrap();
    let launches_before = (lab.launches("alpha").len(), lab.launches("beta").len());
    let dry = serde_json::json!({ "install": staged, "dryRun": true }).to_string();
    let (status, plan) = api(port, "POST", "/v1/updates/roll", Some(API_TOKEN), &[], &dry);
    assert_eq!(status, 200, "{plan}");
    assert_eq!(plan["dryRun"], true, "{plan}");
    assert_eq!(plan["wouldRoll"], true, "{plan}");
    assert_eq!(plan["build"], "26900001", "{plan}");
    assert_eq!(plan["nodes"][0]["node"], "alpha", "{plan}");
    assert_eq!(plan["nodes"][0]["action"], "restart", "{plan}");
    assert_eq!(plan["nodes"][1]["action"], "restart", "{plan}");
    let ctl = lab.ctl(&["roll", &staged, "--dry-run"]);
    assert_eq!(ctl["ok"], true, "{ctl}");
    assert_eq!(ctl["dryRun"], true, "{ctl}");
    let refused =
        serde_json::json!({ "install": lab.root.join("install"), "dryRun": true }).to_string();
    let (status, reply) = api(
        port,
        "POST",
        "/v1/updates/roll",
        Some(API_TOKEN),
        &[],
        &refused,
    );
    assert_eq!(status, 200, "{reply}");
    assert_eq!(
        reply["wouldRoll"], false,
        "the current install cannot be rolled to: {reply}"
    );
    assert!(
        reply["refusal"]
            .as_str()
            .unwrap_or_default()
            .contains("already current"),
        "{reply}"
    );
    assert_eq!(reply["nodes"][1]["action"], "restart", "{reply}");
    thread::sleep(Duration::from_secs(2));
    assert_eq!(
        fs::read_to_string(lab.root.join("installs/channel.toml")).unwrap(),
        channel_before,
        "a dry run promoted"
    );
    assert_eq!(
        (lab.launches("alpha").len(), lab.launches("beta").len()),
        launches_before,
        "a dry run restarted a node"
    );
    let (_, idle) = api(port, "GET", "/v1/updates/roll", Some(API_TOKEN), &[], "");
    assert_ne!(idle["state"], "running", "{idle}");

    let body = serde_json::json!({ "install": staged, "countdownSeconds": [3, 1] }).to_string();
    let (status, reply) = api(
        port,
        "POST",
        "/v1/updates/roll",
        Some(API_TOKEN),
        &[],
        &body,
    );
    assert_eq!(status, 202, "{reply}");
    let roll = wait_roll(port, "passed", 120);
    assert_eq!(roll["build"], "26900001");
    assert_eq!(roll["nodes"][0]["result"], "restarted", "{roll}");
    assert_eq!(roll["nodes"][1]["result"], "restarted", "{roll}");
    for node in ["alpha", "beta"] {
        let status = lab.status(node);
        assert!(
            status["install"]
                .as_str()
                .unwrap()
                .eq_ignore_ascii_case(staged.trim_start_matches(r"\\?\")),
            "{status}"
        );
        assert_eq!(status["crashes_total"], 0);
        // The countdown announces the latest mark reached; on a loaded machine
        // a late tick legitimately skips the 3 s mark and says "1 second".
        // Announcing is best effort: on a saturated machine the fake's chat
        // endpoint can time out (`announce-failed`), or the first tick after
        // the roll request can land past this 3 s countdown, and the roll goes
        // on. So the chat may be missing; what was said must be the update text.
        // (Countdown delivery is covered by the scheduled-restart test.)
        if let Some(text) = status["last_announcement"].as_str() {
            assert!(text.starts_with("Server update: restart in "), "{status}");
        }
        if let Ok(chat) = fs::read_to_string(lab.root.join(node).join("fake-chat.log")) {
            assert!(chat.contains("Server update: restart in "), "{chat}");
        }
    }

    // A second roll whose first node never becomes ready stops there and
    // leaves the next node untouched.
    let second = stage_and_canary(&lab);
    let beta_before = lab.status("beta");
    lab.mode("alpha", "never-ready");
    let body = serde_json::json!({ "install": second, "countdownSeconds": [1] }).to_string();
    let (status, reply) = api(
        port,
        "POST",
        "/v1/updates/roll",
        Some(API_TOKEN),
        &[],
        &body,
    );
    assert_eq!(status, 202, "{reply}");
    // Alpha fails only when its ready wait runs out: the roll's node limit
    // is save + stop + ready + 60 s (360 s with BASE), so wait past that.
    let roll = wait_roll(port, "failed", 480);
    assert_eq!(roll["nodes"][0]["result"], "failed", "{roll}");
    assert_eq!(roll["nodes"][1]["result"], "pending", "{roll}");
    let beta_after = lab.status("beta");
    assert_eq!(pid(&beta_after), pid(&beta_before), "beta was touched");
    assert_eq!(beta_after["launches"], beta_before["launches"]);
    // Runtime pruning keeps at most two runtimes per instance.
    let runtimes = fs::read_dir(lab.root.join("alpha-runtimes"))
        .unwrap()
        .flatten()
        .filter(|entry| entry.path().join(".heimdall-runtime").is_file())
        .count();
    assert!(runtimes <= 2, "alpha kept {runtimes} runtimes");
    lab.mode("alpha", "");
    let _ = lab.shutdown();
}

#[test]
fn rotates_logs_and_prunes_runs_and_runtimes_over_five_restarts() {
    let (mut lab, _port) = channel_lab("logs", 15, "");
    let config = fs::read_to_string(&lab.config).unwrap();
    assert!(config.contains("[api]\n"));
    fs::write(
        &lab.config,
        config.replacen(
            "[api]\n",
            "[logs]\ndir = \"logs\"\nmax_kb = 4\nkeep = 2\n\n[api]\n",
            1,
        ),
    )
    .unwrap();
    fs::create_dir_all(lab.root.join("logs")).unwrap();
    // A Heimdall log held open in append mode, as `heimdall-host launch` leaves it.
    let live = lab.root.join("logs/controller-test.log");
    let mut writer = OpenOptions::new()
        .create(true)
        .append(true)
        .open(&live)
        .unwrap();
    writer.write_all(&[b'x'; 6000]).unwrap();
    writer.flush().unwrap();
    lab.mode("alpha", "chatty=3000");
    lab.start();
    let first = lab.wait_state("alpha", "ready", 45);
    lab.wait_state("beta", "ready", 45);
    // Sealed runtimes (runtime_root): no warning.
    assert!(!lab.trace().contains("no-runtime-seal"));

    wait("the controller log rotated", 60, || {
        lab.root.join("logs/controller-test.1.log").is_file()
    });
    assert_eq!(
        fs::metadata(lab.root.join("logs/controller-test.1.log"))
            .unwrap()
            .len(),
        6000
    );
    // The open writer carries on at the start of the emptied file.
    writer.write_all(b"after rotation\n").unwrap();
    writer.flush().unwrap();
    assert_eq!(fs::read_to_string(&live).unwrap(), "after rotation\n");

    // Keen's stdout is capped in place too, keeping two old copies.
    let run = lab.root.join("alpha").join(first["run"].as_str().unwrap());
    wait("alpha's stdout rotated twice", 120, || {
        run.join("stdout.2.txt").is_file()
    });
    assert!(!run.join("stdout.3.txt").exists());
    lab.mode("alpha", "");

    let mut previous = pid(&first);
    for round in 1..=5 {
        assert_eq!(lab.ctl(&["restart", "alpha"])["ok"], true, "round {round}");
        wait(&format!("restart {round} of alpha"), 90, || {
            let now = lab.status("alpha");
            now["state"] == "ready" && pid(&now) != previous
        });
        previous = pid(&lab.status("alpha"));
    }
    let status = lab.status("alpha");
    assert_eq!(status["crashes_total"], 0, "{status}");
    let runs = fs::read_dir(lab.root.join("alpha"))
        .unwrap()
        .flatten()
        .filter(|entry| {
            entry
                .file_name()
                .to_string_lossy()
                .starts_with("heimdall-run-")
        })
        .count();
    assert!(
        runs <= 3,
        "alpha kept {runs} run folders (run_retention = 3)"
    );
    let runtimes = fs::read_dir(lab.root.join("alpha-runtimes"))
        .unwrap()
        .flatten()
        .filter(|entry| entry.path().join(".heimdall-runtime").is_file())
        .count();
    assert!(
        (1..=2).contains(&runtimes),
        "alpha kept {runtimes} runtimes"
    );
    assert!(lab.shutdown().success());
}

/// `heimdall-host launch` must not hand its own stdout to the child: a caller
/// that captures `pid=` (Start-Heimdall does) would otherwise wait for the
/// long-lived child to exit. Regression for the L4 bundle04 hang.
#[test]
fn launch_returns_while_the_child_keeps_running() {
    let dir = std::env::temp_dir().join(format!("heimdall-launch-{}", std::process::id()));
    fs::create_dir_all(&dir).unwrap();
    let log = dir.join("child.log");
    let ping = Path::new(&std::env::var("SystemRoot").unwrap_or_else(|_| r"C:\Windows".into()))
        .join(r"System32\PING.EXE");
    let started = Instant::now();
    // Piped stdout, as PowerShell's `$reply = & heimdall-host launch …` is.
    let output = Command::new(HOST)
        .args(["launch"])
        .arg(&log)
        .arg(&ping)
        .args(["-n", "60", "127.0.0.1"])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .output()
        .unwrap();
    let elapsed = started.elapsed();
    let reply = String::from_utf8_lossy(&output.stdout).to_string();
    let pid: u32 = reply
        .trim()
        .strip_prefix("pid=")
        .and_then(|pid| pid.parse().ok())
        .unwrap_or_else(|| panic!("no pid in {reply:?}"));
    let _ = Command::new("taskkill")
        .args(["/PID", &pid.to_string(), "/F"])
        .output();
    assert!(output.status.success(), "{output:?}");
    // The child runs for 60 s, so a launch that held the pipe returns only
    // then; a slow spawn on a loaded machine stays well under 45 s.
    assert!(
        elapsed < Duration::from_secs(45),
        "launch held the caller's pipe for {elapsed:?}"
    );
    thread::sleep(Duration::from_millis(300));
    let _ = fs::remove_dir_all(&dir);
}

/// A passed `!vote restart` (recorded by the real Controller) gets alpha an
/// announced, save-first restart and the request is cleared; an operator
/// restart of beta is announced too. Beta is untouched by the vote.
#[test]
fn acts_on_a_vote_restart_and_announces_operator_restarts() {
    let (lab, controller) = bridge_lab("vote", 16, "");
    let text = fs::read_to_string(&lab.config).unwrap().replace(
        "announce_seconds = [1]",
        "announce_seconds = [4, 2]\nannounce_message = \"Heads up: restart in {time}\"",
    );
    fs::write(&lab.config, text).unwrap();
    let mut lab = lab;
    lab.start();
    let alpha = lab.wait_state("alpha", "ready", 45);
    let beta = lab.wait_state("beta", "ready", 45);
    let port: u16 = controller
        .address
        .rsplit(':')
        .next()
        .unwrap()
        .parse()
        .unwrap();
    let (_, file) = bridge_of(&lab, "alpha", &alpha);
    let credential = file["credential"].as_str().unwrap().to_string();

    // The vote passes in alpha's game and its save is confirmed.
    let authorize = serde_json::json!({
        "schema": "heimdall.command-authorize.v1",
        "requestId": format!("{:032x}", 0x77),
        "actor": "vote",
        "command": "vote.restart",
        "target": null,
        "targetSubject": null,
        "arguments": ["yes=2", "online=2"],
    });
    let (status, reply) = api(
        port,
        "POST",
        "/v1/commands/authorize",
        Some(&credential),
        &[],
        &authorize.to_string(),
    );
    assert_eq!(
        (status, reply["reason"].as_str()),
        (200, Some("vote-passed")),
        "{reply}"
    );
    let outcome = serde_json::json!({
        "schema": "heimdall.command-outcome-report.v1",
        "requestId": format!("{:032x}", 0x77),
        "outcome": "succeeded",
        "detail": "saved",
    });
    let (status, _) = api(
        port,
        "POST",
        "/v1/commands/outcome",
        Some(&credential),
        &[],
        &outcome.to_string(),
    );
    assert_eq!(status, 200);
    let (_, pending) = api(
        port,
        "GET",
        "/v1/commands/restart-request",
        Some(OPERATOR),
        &[],
        "",
    );
    assert_eq!(pending["request"]["node"], "alpha", "{pending}");

    // The supervisor restarts alpha after the countdown and clears the request.
    let deadline = Instant::now() + patient(60);
    let second = loop {
        let status = lab.status("alpha");
        if status["state"] == "ready" && pid(&status) != pid(&alpha) {
            break status;
        }
        assert!(
            Instant::now() < deadline,
            "no vote restart: {status}\n{}",
            lab.trace()
        );
        thread::sleep(Duration::from_millis(200));
    };
    assert_eq!(second["crashes_total"], 0);
    // Chat delivery is best effort under load (`announce-failed`); what was
    // said is always recorded.
    let chat = fs::read_to_string(lab.root.join("alpha/fake-chat.log")).unwrap_or_default();
    assert!(
        chat.contains("Heads up: restart in ")
            || second["last_announcement"]
                .as_str()
                .is_some_and(|text| text.starts_with("Heads up: restart in ")),
        "vote restart was not announced: {chat} {second}"
    );
    let checkpoint = fs::read_to_string(lab.root.join("alpha/Saves/World/Sandbox.sbc")).unwrap();
    assert!(
        checkpoint.contains(&format!("pid {}", pid(&alpha))),
        "not saved first"
    );
    wait("the restart request cleared", 30, || {
        api(
            port,
            "GET",
            "/v1/commands/restart-request",
            Some(OPERATOR),
            &[],
            "",
        )
        .1["request"]
            .is_null()
    });
    let trace = lab.trace();
    assert!(
        trace.contains("event=vote-restart-accepted node=alpha"),
        "{trace}"
    );
    assert!(trace.contains("restart reason=vote"), "{trace}");
    assert_eq!(
        pid(&lab.status("beta")),
        pid(&beta),
        "the vote touched beta"
    );

    // An operator restart of a ready server is announced first.
    assert_eq!(lab.ctl(&["restart", "beta"])["ok"], true);
    let deadline = Instant::now() + patient(60);
    loop {
        let status = lab.status("beta");
        if status["state"] == "ready" && pid(&status) != pid(&beta) {
            break;
        }
        assert!(Instant::now() < deadline, "no operator restart: {status}");
        thread::sleep(Duration::from_millis(200));
    }
    let chat = fs::read_to_string(lab.root.join("beta/fake-chat.log")).unwrap_or_default();
    let status = lab.status("beta");
    assert!(
        chat.contains("Heads up: restart in ")
            || status["last_announcement"]
                .as_str()
                .is_some_and(|text| text.starts_with("Heads up: restart in ")),
        "operator restart was not announced: {chat} {status}"
    );
    assert!(lab.trace().contains("restart reason=operator"));
    assert!(lab.shutdown().success());
    drop(controller);
}

/// The CPU planner (`[cpu] planner = "cpu-sets"`): the placement is applied
/// at launch, shown on the status, applied again after a restart (same
/// cores, new process), and an overcommit is placed as far as it fits and
/// warned about. `reserve_cores = 64` leaves exactly one free core on any PC,
/// so alpha gets it and beta is shared.
#[test]
fn the_cpu_planner_applies_at_launch_and_again_after_a_restart() {
    let config = two_nodes("role = \"home\"", "role = \"lobby\"")
        + "\n[cpu]\nplanner = \"cpu-sets\"\nreserve_cores = 64\n";
    let mut lab = Lab::new("cpu", 17, &config, &["alpha", "beta"]);
    lab.start();
    let alpha = lab.wait_state("alpha", "ready", 45);
    let beta = lab.wait_state("beta", "ready", 45);
    let trace = lab.trace();
    assert!(trace.contains("event=cpu-plan mode=CpuSets"), "{trace}");
    assert!(trace.contains("event=cpu-plan-warning"), "{trace}");
    assert_eq!(alpha["cpu"]["applied"], true, "{alpha}");
    assert_eq!(alpha["cpu"]["shared"], false);
    assert_eq!(alpha["cpu"]["priority"], "above-normal");
    assert_eq!(alpha["cpu"]["cores"].as_array().unwrap().len(), 1);
    assert_eq!(beta["cpu"]["shared"], true);
    assert_eq!(beta["cpu"]["priority"], "normal");
    // The plan-wide banner for the desktop.
    let plan = lab.ctl(&["status"])["cpu_plan"].clone();
    assert_eq!(plan["mode"], "cpu-sets", "{plan}");
    assert_eq!(plan["overcommitted"], true);
    let physical = plan["physical_cores"].as_u64().unwrap();
    assert!(plan["logical_processors"].as_u64().unwrap() >= physical);
    assert_eq!(
        plan["reserved_cores"].as_array().unwrap().len() as u64,
        physical - 1
    );
    // The over-reserve warning first, then the overcommit one.
    let warnings = plan["warnings"].as_array().unwrap();
    assert!(
        warnings
            .iter()
            .any(|warning| warning.as_str().unwrap().contains("share the free cores")),
        "{plan}"
    );
    let check = |pid: u64| {
        let output = Command::new(HOST)
            .args(["cpu-check", &pid.to_string()])
            .output()
            .unwrap();
        String::from_utf8_lossy(&output.stdout).trim().to_string()
    };
    let threads = |status: &Value| {
        status["cpu"]["threads"]
            .as_array()
            .unwrap()
            .iter()
            .map(|thread| thread.to_string())
            .collect::<Vec<_>>()
            .join(",")
    };
    let seen = check(pid(&alpha));
    assert!(
        seen.ends_with(&format!(
            "threads={} priority=above-normal",
            threads(&alpha)
        )),
        "{seen} vs {alpha}"
    );
    // Restart alpha: a new process gets the same placement.
    assert_eq!(lab.ctl(&["restart", "alpha"])["ok"], true);
    let deadline = Instant::now() + patient(60);
    let again = loop {
        let status = lab.status("alpha");
        if status["state"] == "ready" && pid(&status) != pid(&alpha) {
            break status;
        }
        assert!(Instant::now() < deadline, "alpha did not restart: {status}");
        thread::sleep(Duration::from_millis(200));
    };
    assert_eq!(again["cpu"]["summary"], alpha["cpu"]["summary"]);
    let seen = check(pid(&again));
    assert!(
        seen.contains(&format!("threads={} ", threads(&again))),
        "{seen}"
    );
    assert!(lab.shutdown().success());
}

/// A stand-in for L1's restart lobby (L1-11): records every lifecycle call
/// and asks a draining node to wait up to 5 s, finishing after two polls.
/// Everything else (enroll, vote requests) gets 404, so boots run without a
/// bridge file, which is fine here.
struct FakeLobby {
    address: String,
    calls: std::sync::Arc<std::sync::Mutex<Vec<(String, Value, Instant)>>>,
}

impl FakeLobby {
    fn start() -> Self {
        use std::io::{BufRead, BufReader, Read};
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let address = listener.local_addr().unwrap().to_string();
        let calls = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let record = calls.clone();
        thread::spawn(move || {
            let mut polls = 0;
            for stream in listener.incoming().flatten() {
                let mut reader = BufReader::new(stream.try_clone().unwrap());
                let mut line = String::new();
                if reader.read_line(&mut line).is_err() {
                    continue;
                }
                let mut length = 0usize;
                let mut authorized = false;
                loop {
                    let mut header = String::new();
                    if reader.read_line(&mut header).unwrap_or(0) == 0 || header.trim().is_empty() {
                        break;
                    }
                    let lower = header.to_ascii_lowercase();
                    if let Some(value) = lower.strip_prefix("content-length:") {
                        length = value.trim().parse().unwrap_or(0);
                    }
                    if header.trim() == format!("authorization: Bearer {OPERATOR}")
                        || header.trim() == format!("Authorization: Bearer {OPERATOR}")
                    {
                        authorized = true;
                    }
                }
                let mut body = vec![0; length];
                let _ = reader.read_exact(&mut body);
                let path = line.split_whitespace().nth(1).unwrap_or("").to_string();
                let reply = if !authorized {
                    (401, "{}".to_string())
                } else if line.starts_with("POST") && path.ends_with("/lifecycle") {
                    let value: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);
                    let draining = value["event"] == "draining";
                    record
                        .lock()
                        .unwrap()
                        .push((path.clone(), value, Instant::now()));
                    if draining {
                        polls = 0;
                        (200, r#"{"players":2,"waitSeconds":5}"#.to_string())
                    } else {
                        (200, r#"{"players":0,"waitSeconds":0}"#.to_string())
                    }
                } else if line.starts_with("GET") && path.ends_with("/drain") {
                    polls += 1;
                    (
                        200,
                        format!(
                            "{{\"done\":{},\"total\":2,\"sent\":2,\"failed\":0,\"unconfirmed\":0}}",
                            polls >= 2
                        ),
                    )
                } else {
                    (404, r#"{"error":"not-found"}"#.to_string())
                };
                let mut stream = stream;
                let _ = write!(
                    stream,
                    "HTTP/1.1 {} X\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    reply.0,
                    reply.1.len(),
                    reply.1
                );
            }
        });
        Self { address, calls }
    }

    fn events(&self, node: &str) -> Vec<(String, String)> {
        self.calls
            .lock()
            .unwrap()
            .iter()
            .filter(|(path, _, _)| path == &format!("/v1/lobby/nodes/{node}/lifecycle"))
            .map(|(_, body, _)| {
                (
                    body["event"].as_str().unwrap_or("").to_string(),
                    body["boot"].as_str().unwrap_or("").to_string(),
                )
            })
            .collect()
    }

    fn wait_for(&self, node: &str, count: usize, lab: &Lab) -> Vec<(String, String)> {
        let deadline = Instant::now() + patient(60);
        loop {
            let events = self.events(node);
            if events.len() >= count {
                return events;
            }
            assert!(
                Instant::now() < deadline,
                "lobby saw {events:?}\n{}",
                lab.trace()
            );
            thread::sleep(Duration::from_millis(200));
        }
    }
}

/// L1-11's restart-lobby hooks: `ready` at readiness, `draining` before an
/// announced restart's save (the supervisor waits until the lobby says done),
/// `crashed` on an unexpected exit, `down` on a planned stop. Each names the boot.
#[test]
fn tells_the_restart_lobby_about_each_boot_and_waits_for_the_drain() {
    let lobby = FakeLobby::start();
    let mut lab = Lab::new("lobby", 18, "", &["alpha", "beta"]);
    fs::write(lab.root.join("operator.token"), OPERATOR).unwrap();
    let text = bridge_config("", &lobby.address).replace("{control}", &(lab.base + 19).to_string());
    fs::write(&lab.config, text).unwrap();
    lab.start();
    let first = lab.wait_state("alpha", "ready", 45);
    let events = lobby.wait_for("alpha", 1, &lab);
    assert_eq!(events[0].0, "ready");
    let first_boot = events[0].1.clone();
    assert_eq!(
        Some(first_boot.as_str()),
        first["run"].as_str(),
        "the boot is the run folder"
    );

    // An operator restart: countdown, then draining (2 polls, about 2 s), then save.
    assert_eq!(lab.ctl(&["restart", "alpha"])["ok"], true);
    let events = lobby.wait_for("alpha", 3, &lab);
    assert_eq!(
        events[1],
        ("draining".to_string(), first_boot.clone()),
        "{events:?}"
    );
    assert_eq!(events[2].0, "ready");
    assert_ne!(events[2].1, first_boot, "a new boot");
    let trace = lab.trace();
    assert!(
        trace.contains("event=lobby-draining players=2 wait_seconds=5 done=true"),
        "{trace}"
    );
    let second = lab.wait_state("alpha", "ready", 45);
    assert_ne!(pid(&second), pid(&first));

    // A crash, then the crash restart.
    kill_pid(&pid(&second).to_string());
    let events = lobby.wait_for("alpha", 5, &lab);
    assert_eq!(
        events[3],
        ("crashed".to_string(), events[2].1.clone()),
        "{events:?}"
    );
    assert_eq!(events[4].0, "ready");

    // A planned stop with no restart.
    lab.wait_state("alpha", "ready", 45);
    assert_eq!(lab.ctl(&["stop", "alpha"])["ok"], true);
    let events = lobby.wait_for("alpha", 6, &lab);
    assert_eq!(
        events[5],
        ("down".to_string(), events[4].1.clone()),
        "{events:?}"
    );
    assert!(lab.shutdown().success());
}

// ---- L4-21: the backup before a scheduled restart (BACKUP-SCHEDULES.md §4) ----

/// How the backup proxy answers `POST /v1/backup/capture-all` for one node.
#[derive(Clone, Copy, PartialEq, Debug)]
enum CaptureReply {
    /// 200, the job succeeded within the wait.
    Succeed,
    /// Holds the reply far past `wait + 10` s: the supervisor times out.
    Slow,
    /// Closes the connection without a reply: the Controller is "down".
    Drop,
    /// 409 `backup-plugin-absent`.
    Absent,
}

type Captures = std::sync::Arc<std::sync::Mutex<Vec<(String, Instant)>>>;

/// A proxy in front of the real Controller: enrollment and everything else
/// pass through; `GET /v1/backup/settings` says `beforeRestart: true`, and
/// `POST /v1/backup/capture-all` is answered per node from `script`. Every
/// capture request line is recorded with when it arrived.
struct BackupProxy {
    address: String,
    captures: Captures,
}

fn proxy_connection(
    mut client: std::net::TcpStream,
    controller: &str,
    script: fn(&str) -> CaptureReply,
    seen: &Captures,
) {
    use std::io::Read;
    // The request head, then its body by Content-Length.
    let mut bytes = Vec::new();
    let mut buffer = [0u8; 4096];
    let head_end = loop {
        let Ok(read) = client.read(&mut buffer) else {
            return;
        };
        if read == 0 {
            return;
        }
        bytes.extend_from_slice(&buffer[..read]);
        if let Some(at) = bytes.windows(4).position(|w| w == b"\r\n\r\n") {
            break at + 4;
        }
    };
    let head = String::from_utf8_lossy(&bytes[..head_end]).to_string();
    let length = head
        .lines()
        .find_map(|line| {
            let (name, value) = line.split_once(':')?;
            if name.trim().eq_ignore_ascii_case("content-length") {
                value.trim().parse::<usize>().ok()
            } else {
                None
            }
        })
        .unwrap_or(0);
    while bytes.len() < head_end + length {
        let Ok(read) = client.read(&mut buffer) else {
            return;
        };
        if read == 0 {
            break;
        }
        bytes.extend_from_slice(&buffer[..read]);
    }
    let line = head.lines().next().unwrap_or("").to_string();
    let path = line.split_whitespace().nth(1).unwrap_or("").to_string();
    let reply = |client: &mut std::net::TcpStream, status: &str, body: &str| {
        let _ = write!(
            client,
            "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        );
    };
    if path.starts_with("/v1/backup/settings") {
        reply(
            &mut client,
            "200 OK",
            r#"{"schema":"heimdall.backup-settings.v1","revision":1,"source":"cluster","settings":{"beforeRestart":true}}"#,
        );
        return;
    }
    if path.starts_with("/v1/backup/capture-all") {
        seen.lock().unwrap().push((line.clone(), Instant::now()));
        let node = path
            .split(['?', '&'])
            .find_map(|part| part.strip_prefix("node="))
            .unwrap_or("")
            .to_string();
        match script(&node) {
            CaptureReply::Succeed => reply(
                &mut client,
                "200 OK",
                &format!(r#"{{"job":{{"jobId":"job-{node}"}},"state":"succeeded"}}"#),
            ),
            CaptureReply::Slow => thread::sleep(Duration::from_secs(120)),
            CaptureReply::Drop => {}
            CaptureReply::Absent => reply(
                &mut client,
                "409 Conflict",
                r#"{"error":"backup-plugin-absent"}"#,
            ),
        }
        return;
    }
    // Everything else goes to the real Controller, one request per connection.
    let Ok(mut upstream) = std::net::TcpStream::connect(controller) else {
        return;
    };
    let head = head
        .lines()
        .filter(|line| !line.to_ascii_lowercase().starts_with("connection:") && !line.is_empty())
        .collect::<Vec<_>>()
        .join("\r\n");
    let _ = write!(upstream, "{head}\r\nConnection: close\r\n\r\n");
    let _ = upstream.write_all(&bytes[head_end..]);
    let _ = std::io::copy(&mut upstream, &mut client);
}

fn backup_proxy(controller: String, script: fn(&str) -> CaptureReply) -> BackupProxy {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    let address = listener.local_addr().unwrap().to_string();
    let captures: Captures = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let seen = captures.clone();
    thread::spawn(move || {
        for client in listener.incoming() {
            let Ok(client) = client else { break };
            let controller = controller.clone();
            let seen = seen.clone();
            thread::spawn(move || proxy_connection(client, &controller, script, &seen));
        }
    });
    BackupProxy { address, captures }
}

/// A two-node lab with a scheduled restart on both, whose bridge points at a
/// backup proxy in front of a real Controller.
fn restart_backup_lab(
    name: &str,
    slot: u16,
    script: fn(&str) -> CaptureReply,
) -> (Lab, Controller, BackupProxy) {
    let lab = Lab::new(name, slot, "", &["alpha", "beta"]);
    let controller = Controller::start(&lab.root);
    let proxy = backup_proxy(controller.address.clone(), script);
    let schedule = "[instance.schedule]\nevery_seconds = 40\ncountdown_seconds = [20, 10]\n\
                    message = \"Restart in {time}\"";
    let bridge = format!(
        "\n[bridge]\ncontroller = \"{}\"\noperator_token_file = \"operator.token\"\n",
        proxy.address
    );
    let text = two_nodes(schedule, schedule)
        .replacen("\n[[instance]]", &format!("{bridge}\n[[instance]]"), 1)
        .replace("{control}", &(lab.base + 19).to_string());
    fs::write(&lab.config, text).unwrap();
    (lab, controller, proxy)
}

/// Waits until every node restarted on its schedule, logged its backup
/// outcome and shows it in its status (status.json is written on its own
/// beat, so the log line alone does not mean the status has it yet); returns
/// the trace.
fn after_scheduled_restarts(lab: &Lab, nodes: &[&str]) -> String {
    let first: Vec<Value> = nodes
        .iter()
        .map(|node| lab.wait_state(node, "ready", 45))
        .collect();
    // Restart 40 s after ready; a slow backup's outcome comes 10 s after it.
    let deadline = Instant::now() + patient(120);
    loop {
        let trace = lab.trace();
        let done = nodes.iter().zip(&first).all(|(node, before)| {
            let status = lab.status(node);
            status["state"] == "ready"
                && pid(&status) != pid(before)
                && status["last_restart_backup"]["outcome"].is_string()
                && trace.lines().any(|line| {
                    line.starts_with("event=restart-backup outcome=")
                        && line.ends_with(&format!(" node={node}"))
                })
        });
        if done {
            return trace;
        }
        assert!(
            Instant::now() < deadline,
            "no restart and backup outcome on {nodes:?}\n{trace}"
        );
        thread::sleep(Duration::from_millis(250));
    }
}

fn line_index(trace: &str, prefix: &str, node: &str) -> usize {
    trace
        .lines()
        .position(|line| line.starts_with(prefix) && line.ends_with(&format!(" node={node}")))
        .unwrap_or_else(|| panic!("no {prefix:?} for {node}\n{trace}"))
}

#[test]
fn a_slow_or_absent_controller_never_holds_a_scheduled_restart() {
    // Alpha's backup outlives the countdown; beta's Controller drops the call.
    let (mut lab, _controller, proxy) = restart_backup_lab("restart-backup-slow", 19, |node| {
        if node == "alpha" {
            CaptureReply::Slow
        } else {
            CaptureReply::Drop
        }
    });
    lab.start();
    let trace = after_scheduled_restarts(&lab, &["alpha", "beta"]);
    // Both asked once, before the restart, waiting at most the countdown.
    let captures = proxy.captures.lock().unwrap().clone();
    for node in ["alpha", "beta"] {
        let asked: Vec<_> = captures
            .iter()
            .filter(|(line, _)| line.contains(&format!("node={node}&")))
            .collect();
        assert_eq!(asked.len(), 1, "{captures:?}");
        let wait: u64 = asked[0]
            .0
            .split("&wait=")
            .nth(1)
            .and_then(|rest| rest.split_whitespace().next())
            .and_then(|value| value.parse().ok())
            .unwrap();
        assert!(
            asked[0].0.contains("trigger=before-restart") && wait <= 20,
            "{asked:?}"
        );
        let started = line_index(&trace, "event=restart-backup-started wait=", node);
        assert!(
            started < line_index(&trace, "event=restart reason=schedule", node),
            "{trace}"
        );
    }
    // The restart ran on schedule, before the slow backup's timeout (wait +
    // 10 s) came back: the backup never held it.
    assert!(
        line_index(&trace, "event=restart reason=schedule", "alpha")
            < line_index(&trace, "event=restart-backup outcome=timeout", "alpha"),
        "{trace}"
    );
    assert!(
        trace.lines().any(
            |line| line.starts_with("event=restart-backup outcome=error")
                && line.contains("controller-down")
                && line.ends_with(" node=beta")
        ),
        "{trace}"
    );
    for (node, outcome) in [("alpha", "timeout"), ("beta", "error")] {
        let status = lab.status(node);
        assert_eq!(status["crashes_total"], 0, "{status}");
        assert_eq!(
            status["last_restart_backup"]["outcome"], outcome,
            "{status}"
        );
    }
    let chat = fs::read_to_string(lab.root.join("alpha/fake-chat.log")).unwrap();
    assert!(chat.contains("Restart in 10 seconds"), "{chat}");
    assert!(lab.shutdown().success());
}

#[test]
fn a_scheduled_restart_backs_up_first_or_goes_on_without_the_plugin() {
    let (mut lab, _controller, _proxy) = restart_backup_lab("restart-backup-ok", 20, |node| {
        if node == "alpha" {
            CaptureReply::Succeed
        } else {
            CaptureReply::Absent
        }
    });
    lab.start();
    let trace = after_scheduled_restarts(&lab, &["alpha", "beta"]);
    assert!(
        trace.lines().any(|line| line
            .starts_with("event=restart-backup outcome=succeeded job=job-alpha")
            && line.ends_with(" node=alpha")),
        "{trace}"
    );
    assert!(
        trace.lines().any(
            |line| line.starts_with("event=restart-backup outcome=skipped")
                && line.contains("backup-plugin-absent")
                && line.ends_with(" node=beta")
        ),
        "{trace}"
    );
    for (node, outcome) in [("alpha", "succeeded"), ("beta", "skipped")] {
        let status = lab.status(node);
        assert_eq!(status["crashes_total"], 0, "{status}");
        assert_eq!(
            status["last_restart_backup"]["outcome"], outcome,
            "{status}"
        );
    }
    // The restart's own verified save still ran, as before.
    let checkpoint = fs::read_to_string(lab.root.join("alpha/Saves/World/Sandbox.sbc")).unwrap();
    assert!(checkpoint.contains("pid "), "{checkpoint}");
    assert!(lab.shutdown().success());
}

/// One HTTP/1.1 request; returns the status code and the JSON body.
fn request_json(address: &str, method: &str, path: &str, body: &str) -> (u16, Value) {
    use std::io::{Read, Write};
    let mut socket = std::net::TcpStream::connect(address).unwrap();
    socket
        .set_read_timeout(Some(Duration::from_secs(10)))
        .unwrap();
    write!(
        socket,
        "{method} {path} HTTP/1.1\r\nHost: {address}\r\nAuthorization: Bearer {OPERATOR}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    )
    .unwrap();
    let mut response = String::new();
    let _ = socket.read_to_string(&mut response);
    let status = response
        .split_ascii_whitespace()
        .nth(1)
        .and_then(|code| code.parse().ok())
        .unwrap_or(0);
    let json = response
        .split_once("\r\n\r\n")
        .and_then(|(_, body)| serde_json::from_str(body).ok())
        .unwrap_or(Value::Null);
    (status, json)
}

#[test]
fn the_owners_distances_reach_the_cfg_and_the_world_before_each_start() {
    // L4-27: the cluster value at both servers' first start, then beta's own
    // value at its next start.
    let (mut lab, controller) = bridge_lab("distance", 7, "");
    let (status, body) = request_json(
        &controller.address,
        "PUT",
        "/v1/world/distance",
        r#"{"revision":0,"settings":{"viewDistance":20000,"syncDistance":5000}}"#,
    );
    assert_eq!(status, 200, "{body}");
    // A server the Controller has never seen has no row of its own yet.
    let (status, body) = request_json(
        &controller.address,
        "PUT",
        "/v1/world/distance?node=beta",
        r#"{"revision":0,"settings":{"viewDistance":12000,"syncDistance":15000}}"#,
    );
    assert_eq!(
        (status, &body["error"]),
        (404, &serde_json::json!("unknown-node")),
        "{body}"
    );
    // Alpha's world keeps its settings in both world files, CRLF and a BOM.
    let world = lab.root.join("alpha/Saves/World");
    fs::write(
        world.join("Sandbox_config.sbc"),
        "\u{feff}<?xml version=\"1.0\"?>\r\n<MyObjectBuilder_WorldConfiguration>\r\n  <Settings>\r\n    <GameMode>Survival</GameMode>\r\n    <ViewDistance>15000</ViewDistance>\r\n    <SyncDistance>3000</SyncDistance>\r\n  </Settings>\r\n</MyObjectBuilder_WorldConfiguration>\r\n",
    )
    .unwrap();
    fs::write(
        world.join("Sandbox.sbc"),
        "<MyObjectBuilder_Checkpoint>\n  <Settings>\n    <SyncDistance>3000</SyncDistance>\n    <ViewDistance>15000</ViewDistance>\n  </Settings>\n</MyObjectBuilder_Checkpoint>\n",
    )
    .unwrap();
    lab.start();
    let alpha = lab.wait_state("alpha", "ready", 45);
    let beta = lab.wait_state("beta", "ready", 45);

    let cfg = fs::read_to_string(lab.root.join("alpha/SpaceEngineers-Dedicated.cfg")).unwrap();
    assert!(
        cfg.contains("<SessionSettings><OnlineMode>PRIVATE</OnlineMode><ViewDistance>20000</ViewDistance><SyncDistance>5000</SyncDistance></SessionSettings>"),
        "{cfg}"
    );
    let config = fs::read(world.join("Sandbox_config.sbc")).unwrap();
    assert!(config.starts_with("\u{feff}".as_bytes()));
    let config = String::from_utf8(config).unwrap();
    assert!(
        config.contains(
            "    <ViewDistance>20000</ViewDistance>\r\n    <SyncDistance>5000</SyncDistance>\r\n"
        ),
        "{config}"
    );
    assert!(config.contains("<GameMode>Survival</GameMode>"));
    let distance = &alpha["distance"];
    assert_eq!(distance["outcome"], "applied", "{alpha}");
    assert_eq!(distance["source"], "cluster", "{alpha}");
    assert_eq!(
        (
            distance["view_distance"].as_u64(),
            distance["sync_distance"].as_u64()
        ),
        (Some(20000), Some(5000))
    );
    assert_eq!(distance["files"].as_array().unwrap().len(), 3, "{alpha}");

    // Beta's checkpoint has no <Settings>: that file is named and left alone,
    // the cfg still takes the value, and the start goes ahead. Beta enrolled
    // before its value was read, so its first start was a known node.
    let cfg = fs::read_to_string(lab.root.join("beta/SpaceEngineers-Dedicated.cfg")).unwrap();
    assert!(cfg.contains("<SyncDistance>5000</SyncDistance>"), "{cfg}");
    let distance = &beta["distance"];
    assert_eq!(distance["outcome"], "failed", "{beta}");
    assert_eq!(distance["source"], "cluster", "{beta}");
    assert!(
        distance["detail"]
            .as_str()
            .unwrap()
            .starts_with("Sandbox.sbc: no <Settings> section"),
        "{beta}"
    );

    // The Controller shows what each start wrote.
    let (status, body) = request_json(
        &controller.address,
        "GET",
        "/v1/world/distance?node=alpha",
        "",
    );
    assert_eq!(status, 200, "{body}");
    assert_eq!(body["applied"]["outcome"], "applied", "{body}");
    assert_eq!(body["applied"]["syncDistance"], 5000, "{body}");
    let (_, body) = request_json(
        &controller.address,
        "GET",
        "/v1/world/distance?node=beta",
        "",
    );
    assert_eq!(body["applied"]["outcome"], "failed", "{body}");
    let trace = lab.trace();
    assert!(
        trace.lines().any(|line| line
            .starts_with("event=distance-applied view=20000 sync=5000 source=cluster")
            && line.ends_with(" node=alpha")),
        "{trace}"
    );

    // A restart rewrites only what changed. The fake save before it wrote a
    // checkpoint without <Settings> (Keen writes its running values there),
    // so that file is named; the cfg and Sandbox_config.sbc stay untouched.
    let stamp = fs::metadata(world.join("Sandbox_config.sbc"))
        .unwrap()
        .modified()
        .unwrap();
    lab.ctl(&["restart", "alpha"]);
    let deadline = Instant::now() + patient(60);
    loop {
        let status = lab.status("alpha");
        if status["state"] == "ready" && pid(&status) != pid(&alpha) {
            assert_eq!(
                status["distance"]["files"],
                serde_json::json!([]),
                "{status}"
            );
            assert!(
                status["distance"]["detail"] == "Sandbox.sbc: no <Settings> section",
                "{status}"
            );
            break;
        }
        assert!(
            Instant::now() < deadline,
            "alpha did not restart\n{}",
            lab.trace()
        );
        thread::sleep(Duration::from_millis(250));
    }
    assert_eq!(
        fs::metadata(world.join("Sandbox_config.sbc"))
            .unwrap()
            .modified()
            .unwrap(),
        stamp
    );

    // Now beta is known: its own value, with warnings as objects, wins at its
    // next start.
    let (status, body) = request_json(
        &controller.address,
        "PUT",
        "/v1/world/distance?node=beta",
        r#"{"revision":0,"settings":{"viewDistance":12000,"syncDistance":15000}}"#,
    );
    assert_eq!(status, 200, "{body}");
    let codes: Vec<&str> = body["warnings"]
        .as_array()
        .unwrap()
        .iter()
        .map(|warning| warning["code"].as_str().unwrap())
        .collect();
    assert_eq!(codes, ["above-warn", "sync-above-view"], "{body}");
    assert!(body["bounds"]["syncDistance"]["max"] == 20000, "{body}");
    lab.ctl(&["restart", "beta"]);
    let deadline = Instant::now() + patient(60);
    loop {
        let status = lab.status("beta");
        if status["state"] == "ready" && pid(&status) != pid(&beta) {
            assert_eq!(status["distance"]["source"], "node", "{status}");
            assert_eq!(status["distance"]["sync_distance"], 15000, "{status}");
            break;
        }
        assert!(
            Instant::now() < deadline,
            "beta did not restart\n{}",
            lab.trace()
        );
        thread::sleep(Duration::from_millis(250));
    }
    let cfg = fs::read_to_string(lab.root.join("beta/SpaceEngineers-Dedicated.cfg")).unwrap();
    assert!(
        cfg.contains("<ViewDistance>12000</ViewDistance><SyncDistance>15000</SyncDistance>"),
        "{cfg}"
    );
}
