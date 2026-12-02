//! Offline stand-in for `SpaceEngineersDedicated.exe`, used by the host
//! tests. It reads the copied instance config, writes an engine log with the
//! same readiness, save and shutdown lines the supervisor looks for, binds
//! the Steam and game UDP ports, and serves the HMAC-authenticated Remote API
//! routes Heimdall uses: `GET /v1/server`, `PATCH /v1/session`,
//! `DELETE /v1/server` and `POST /v1/session/chat`.
//!
//! `<instance>/fake-mode.txt` (re-read once a second) selects faults:
//! `hang` freezes the simulation clock, `freeze-api` stops answering,
//! `crash-after=<s>` exits with code 3 that long after readiness,
//! `never-ready` never logs readiness, `chatty=<bytes>` writes that much
//! to stdout every second. Each launch appends its PID to
//! `<instance>/fake-launches.txt`; chat goes to `<instance>/fake-chat.log`.

use base64::{Engine, engine::general_purpose::STANDARD};
use hmac::{Hmac, Mac};
use sha1::Sha1;
use std::fs::{self, OpenOptions};
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{Ipv4Addr, TcpListener, TcpStream, UdpSocket};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

struct Config {
    world: String,
    world_name: String,
    api_port: u16,
    steam_port: u16,
    game_port: u16,
    key: Vec<u8>,
}

fn element(xml: &str, name: &str) -> String {
    let open = format!("<{name}>");
    let close = format!("</{name}>");
    xml.split_once(&open)
        .and_then(|(_, rest)| rest.split_once(&close))
        .map(|(value, _)| value.trim().to_string())
        .unwrap_or_default()
}

struct Shared {
    instance: PathBuf,
    config: Config,
    log: Mutex<PathBuf>,
    clock: AtomicU64,
    ready: AtomicBool,
    saves: AtomicU64,
}

impl Shared {
    fn mode(&self) -> String {
        fs::read_to_string(self.instance.join("fake-mode.txt")).unwrap_or_default()
    }

    fn log_line(&self, line: &str) {
        let path = self.log.lock().unwrap().clone();
        if let Ok(mut file) = OpenOptions::new().append(true).create(true).open(path) {
            let _ = writeln!(file, "{line}");
            let _ = file.sync_all();
        }
    }
}

/// Offline stand-in for SteamCMD (selected by a `+login` argument). It reads
/// `fake-steam-build.txt` next to itself for the public build, answers
/// `+app_info_print`, and for `+app_update` installs a copy of this binary as
/// the dedicated server plus an app manifest into `+force_install_dir`.
/// `fake-steam-fail.txt` next to it makes an install fail. It also records
/// its arguments, so tests can check the login was anonymous.
fn fake_steamcmd(args: &[String]) -> ! {
    let me = std::env::current_exe().unwrap();
    let home = me.parent().unwrap().to_path_buf();
    let _ = fs::write(home.join("fake-steam-args.txt"), args[1..].join(" "));
    let build = fs::read_to_string(home.join("fake-steam-build.txt"))
        .unwrap_or_else(|_| "26900001".into())
        .trim()
        .to_string();
    let after = |flag: &str| {
        args.windows(2)
            .find(|pair| pair[0] == flag)
            .map(|pair| pair[1].clone())
    };
    println!("Steam Console Client (c) Valve Corporation - fake");
    println!("Connecting anonymously to Steam Public...OK");
    if after("+app_info_print").is_some() {
        println!(
            "\"298740\"\n{{\n\t\"depots\"\n\t{{\n\t\t\"branches\"\n\t\t{{\n\t\t\t\"public\"\n\t\t\t{{\n\t\t\t\t\"buildid\"\t\t\"{build}\"\n\t\t\t}}\n\t\t}}\n\t}}\n}}"
        );
    }
    if after("+app_update").is_some() {
        let target = PathBuf::from(after("+force_install_dir").expect("+force_install_dir"));
        if home.join("fake-steam-fail.txt").exists() {
            fs::write(target.join("partial.bin"), b"half").unwrap();
            println!("Error! App '298740' state is 0x202 after update job.");
            std::process::exit(8);
        }
        fs::create_dir_all(target.join("DedicatedServer64")).unwrap();
        fs::create_dir_all(target.join("steamapps")).unwrap();
        fs::copy(
            &me,
            target.join("DedicatedServer64/heimdall-fake-dedicated.exe"),
        )
        .unwrap();
        // Stand-in engine assembly for the plugin engine pin.
        fs::write(
            target.join("DedicatedServer64/Sandbox.Game.dll"),
            format!("fake engine {build}"),
        )
        .unwrap();
        fs::write(
            target.join("steamapps/appmanifest_298740.acf"),
            format!(
                "\"AppState\"\n{{\n\t\"appid\"\t\t\"298740\"\n\t\"buildid\"\t\t\"{build}\"\n}}\n"
            ),
        )
        .unwrap();
        println!("Success! App '298740' fully installed.");
    }
    std::process::exit(0);
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    if args.iter().any(|argument| argument == "+login") {
        fake_steamcmd(&args);
    }
    let instance = args
        .windows(2)
        .find(|pair| pair[0] == "-path")
        .map(|pair| PathBuf::from(&pair[1]))
        .expect("-path <instance> is required");
    let xml = fs::read_to_string(instance.join("SpaceEngineers-Dedicated.cfg"))
        .expect("instance config")
        .trim_start_matches('\u{feff}')
        .to_string();
    let config = Config {
        world: element(&xml, "LoadWorld"),
        world_name: element(&xml, "WorldName"),
        api_port: element(&xml, "RemoteApiPort")
            .parse()
            .expect("RemoteApiPort"),
        steam_port: element(&xml, "SteamPort").parse().expect("SteamPort"),
        game_port: element(&xml, "ServerPort").parse().expect("ServerPort"),
        key: STANDARD
            .decode(element(&xml, "RemoteSecurityKey"))
            .expect("RemoteSecurityKey"),
    };
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let log = instance.join(format!("SpaceEngineersDedicated_{stamp}.log"));
    let _ = OpenOptions::new()
        .append(true)
        .create(true)
        .open(instance.join("fake-launches.txt"))
        .and_then(|mut file| writeln!(file, "{}", std::process::id()));
    // Record what the plugin would see: the bridge file path, if any.
    let _ = fs::write(
        instance.join("fake-env.txt"),
        std::env::var("HEIMDALL_BRIDGE_FILE").unwrap_or_default(),
    );
    // And the whole launch: arguments (e.g. -plugin) and HEIMDALL_* variables.
    let heimdall: std::collections::BTreeMap<String, String> = std::env::vars()
        .filter(|(key, _)| key.starts_with("HEIMDALL_"))
        .collect();
    let _ = fs::write(
        instance.join("fake-launch.json"),
        serde_json::json!({ "args": args, "env": heimdall }).to_string(),
    );
    let shared = Arc::new(Shared {
        instance,
        config,
        log: Mutex::new(log),
        clock: AtomicU64::new(0),
        ready: AtomicBool::new(false),
        saves: AtomicU64::new(0),
    });
    let _steam = UdpSocket::bind((Ipv4Addr::LOCALHOST, shared.config.steam_port)).expect("steam");
    let _game = UdpSocket::bind((Ipv4Addr::LOCALHOST, shared.config.game_port)).expect("game");
    let listener =
        TcpListener::bind((Ipv4Addr::LOCALHOST, shared.config.api_port)).expect("api port");
    shared.log_line(&format!("Loading session: {}", shared.config.world));
    let server = shared.clone();
    thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            let server = server.clone();
            thread::spawn(move || serve(&server, stream));
        }
    });
    thread::sleep(Duration::from_millis(600));
    let mut ready_at = None;
    loop {
        let mode = shared.mode();
        if ready_at.is_none() && !mode.contains("never-ready") {
            shared.log_line("Game ready");
            shared.ready.store(true, Ordering::SeqCst);
            ready_at = Some(Instant::now());
        }
        if let Some(after) = mode
            .lines()
            .find_map(|line| line.trim().strip_prefix("crash-after="))
            .and_then(|seconds| seconds.trim().parse::<f64>().ok())
            && ready_at.is_some_and(|at| at.elapsed().as_secs_f64() >= after)
        {
            std::process::exit(3);
        }
        if !mode.contains("hang") && shared.ready.load(Ordering::SeqCst) {
            shared.clock.fetch_add(1, Ordering::SeqCst);
        }
        if let Some(bytes) = mode
            .lines()
            .find_map(|line| line.trim().strip_prefix("chatty="))
            .and_then(|bytes| bytes.trim().parse::<usize>().ok())
        {
            let mut out = std::io::stdout().lock();
            let _ = out.write_all(&b"chatter ".repeat(bytes / 8 + 1));
            let _ = out.write_all(b"\n");
            let _ = out.flush();
        }
        thread::sleep(Duration::from_millis(1000));
    }
}

fn authorized(shared: &Shared, path: &str, headers: &[(String, String)]) -> bool {
    let header = |name: &str| {
        headers
            .iter()
            .find(|(key, _)| key.eq_ignore_ascii_case(name))
            .map(|(_, value)| value.as_str())
    };
    let (Some(date), Some(auth)) = (header("Date"), header("Authorization")) else {
        return false;
    };
    let Some((nonce, signature)) = auth.split_once(':') else {
        return false;
    };
    let mut hmac = Hmac::<Sha1>::new_from_slice(&shared.config.key).unwrap();
    hmac.update(format!("{path}\r\n{nonce}\r\n{date}\r\n").as_bytes());
    STANDARD.encode(hmac.finalize().into_bytes()) == signature
}

fn serve(shared: &Shared, stream: TcpStream) {
    let mut reader = BufReader::new(stream.try_clone().unwrap());
    let mut request = String::new();
    if reader.read_line(&mut request).is_err() {
        return;
    }
    let mut headers = Vec::new();
    loop {
        let mut line = String::new();
        if reader.read_line(&mut line).unwrap_or(0) == 0 || line.trim().is_empty() {
            break;
        }
        if let Some((key, value)) = line.split_once(':') {
            headers.push((key.trim().to_string(), value.trim().to_string()));
        }
    }
    let length: usize = headers
        .iter()
        .find(|(key, _)| key.eq_ignore_ascii_case("Content-Length"))
        .and_then(|(_, value)| value.parse().ok())
        .unwrap_or(0);
    let mut body = vec![0u8; length.min(65_536)];
    let _ = reader.read_exact(&mut body);
    let mut parts = request.split_whitespace();
    let method = parts.next().unwrap_or_default().to_string();
    let path = parts
        .next()
        .unwrap_or_default()
        .split('?')
        .next()
        .unwrap_or_default()
        .to_string();
    if shared.mode().contains("freeze-api") {
        thread::sleep(Duration::from_secs(30));
        return;
    }
    let (status, payload) = if !authorized(shared, &path, &headers) {
        (403, String::new())
    } else {
        route(shared, &method, &path, &body)
    };
    let mut stream = stream;
    let _ = write!(
        stream,
        "HTTP/1.1 {status} X\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{payload}",
        payload.len()
    );
    let _ = stream.flush();
    if method == "DELETE" && path == "/vrageremote/v1/server" && status == 200 {
        thread::sleep(Duration::from_millis(300));
        std::process::exit(0);
    }
}

fn route(shared: &Shared, method: &str, path: &str, body: &[u8]) -> (u16, String) {
    let ready = shared.ready.load(Ordering::SeqCst);
    match (method, path) {
        ("GET", "/vrageremote/v1/server") => (
            200,
            serde_json::json!({ "data": {
                "WorldName": shared.config.world_name,
                "IsReady": ready,
                "TotalTime": shared.clock.load(Ordering::SeqCst),
                "SimSpeed": 1.0,
            }})
            .to_string(),
        ),
        ("PATCH", "/vrageremote/v1/session") if ready => {
            // Like Keen: answer at once and write the snapshot afterwards.
            // `late-sector` logs END before the sector file reaches disk;
            // `partial-sector` never completes the sector file.
            let count = shared.saves.fetch_add(1, Ordering::SeqCst) + 1;
            let world = PathBuf::from(&shared.config.world);
            let log = shared.log.lock().unwrap().clone();
            let mode = shared.mode();
            thread::spawn(move || fake_save(&world, &log, count, &mode));
            (200, String::new())
        }
        ("POST", "/vrageremote/v1/session/chat") if ready => {
            let message: String = serde_json::from_slice(body).unwrap_or_default();
            if let Ok(mut file) = OpenOptions::new()
                .append(true)
                .create(true)
                .open(shared.instance.join("fake-chat.log"))
            {
                let _ = writeln!(file, "{message}");
            }
            (200, String::new())
        }
        ("PATCH" | "POST", _) => (204, String::new()),
        ("DELETE", "/vrageremote/v1/server") if ready => {
            shared.log_line("MySession::Unload END");
            shared.log_line("Log Closed");
            (200, String::new())
        }
        _ => (404, String::new()),
    }
}

fn append_line(path: &Path, line: &str) {
    if let Ok(mut file) = OpenOptions::new().append(true).create(true).open(path) {
        let _ = writeln!(file, "{line}");
        let _ = file.sync_all();
    }
}

fn fake_save(world: &Path, log: &Path, count: u64, mode: &str) {
    let pid = std::process::id();
    append_line(log, "Session snapshot save - START");
    let _ = fs::write(
        world.join("Sandbox.sbc"),
        format!(
            "<MyObjectBuilder_Checkpoint>\n<!-- fake save {count} pid {pid} -->\n</MyObjectBuilder_Checkpoint>\n"
        ),
    );
    let sector = world.join("SANDBOX_0_0_0_.sbs");
    let complete = format!(
        "<MyObjectBuilder_Sector>\n<!-- fake sector {count} pid {pid} -->\n</MyObjectBuilder_Sector>\n"
    );
    if mode.contains("late-sector") {
        append_line(log, "Session snapshot save - END");
        thread::sleep(Duration::from_secs(2));
        let _ = fs::write(&sector, complete);
    } else if mode.contains("partial-sector") {
        let _ = fs::write(
            &sector,
            format!("<MyObjectBuilder_Sector>\n<!-- {count} -->\n"),
        );
        append_line(log, "Session snapshot save - END");
    } else {
        let _ = fs::write(&sector, complete);
        append_line(log, "Session snapshot save - END");
    }
}
