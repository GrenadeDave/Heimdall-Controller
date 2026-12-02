//! `backup_index <database> <cluster-hex> <vault> [--node <id>] [--schedules <file>] [--now <unix-ms>]`
//!
//! Opens (and, if needed, migrates to v6) the authority store, then rebuilds the
//! backup index from the native vault and prints the sync report. The vault is
//! only read.

use heimdall_authority::ClusterId;
use heimdall_controller::AuthorityStore;
use heimdall_controller::backup_index::{BackupIndex, ScheduleFile};
use serde_json::json;
use std::num::NonZeroU128;
use std::path::PathBuf;
use std::process::ExitCode;
use std::time::{SystemTime, UNIX_EPOCH};

fn run() -> Result<String, String> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let [database, cluster, vault, rest @ ..] = args.as_slice() else {
        return Err("usage: backup_index <database> <cluster-hex> <vault> [--node <id>] [--schedules <file>] [--now <unix-ms>]".into());
    };
    let cluster = u128::from_str_radix(cluster, 16)
        .ok()
        .and_then(NonZeroU128::new)
        .filter(|_| cluster.len() == 32)
        .ok_or("cluster must be 32 hexadecimal digits and nonzero")?;
    let mut node = "node-1".to_string();
    let mut schedules = None;
    let mut now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_millis() as u64)
        .unwrap_or(0);
    let mut options = rest.iter();
    while let Some(flag) = options.next() {
        let value = options.next().ok_or(format!("{flag} needs a value"))?;
        match flag.as_str() {
            "--node" => node = value.clone(),
            "--schedules" => schedules = Some(PathBuf::from(value)),
            "--now" => {
                now = value
                    .parse()
                    .map_err(|_| "--now must be unix milliseconds")?
            }
            _ => return Err(format!("unknown option {flag}")),
        }
    }
    let database = PathBuf::from(database);
    drop(
        AuthorityStore::open(&database, ClusterId(cluster))
            .map_err(|error| format!("store: {error:?}"))?,
    );
    let mut index = BackupIndex::open(&database).map_err(|error| format!("index: {error:?}"))?;
    let imported = match schedules {
        Some(path) => {
            let text = std::fs::read_to_string(&path)
                .map_err(|error| format!("{}: {error}", path.display()))?;
            let file: ScheduleFile = serde_json::from_str(text.trim_start_matches('\u{feff}'))
                .map_err(|error| format!("schedules: {error}"))?;
            index
                .import_schedules(&file, now)
                .map_err(|error| format!("schedules: {error:?}"))?
        }
        None => 0,
    };
    let report = index
        .sync_from_vault(&PathBuf::from(vault), &node, now)
        .map_err(|error| format!("sync: {error:?}"))?;
    let counts = |table| index.count(table).unwrap_or(-1);
    serde_json::to_string_pretty(&json!({
        "schedulesImported": imported,
        "sync": report,
        "rows": {
            "backup_archives": counts("backup_archives"),
            "backup_restores": counts("backup_restores"),
            "backup_schedules": counts("backup_schedules"),
            "cleanup_actions": counts("cleanup_actions"),
        }
    }))
    .map_err(|error| error.to_string())
}

fn main() -> ExitCode {
    match run() {
        Ok(text) => {
            println!("{text}");
            ExitCode::SUCCESS
        }
        Err(error) => {
            eprintln!("{error}");
            ExitCode::FAILURE
        }
    }
}
