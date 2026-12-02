//! `cleanup_preview <observation.json> <policy.json> [--now <unix-ms>]`
//!
//! Evaluates one cleanup policy against one native observation and prints the
//! preview JSON. The same calls as the Controller's `/v1/cleanup/preview` route
//! (`validate`, `preview`), without a server, so a lab harness can drive the
//! archive-first cleanup loop. Read-only: it never writes a file.

use heimdall_controller::cleanup::CleanupPolicy;
use heimdall_controller::cleanup_observation::CleanupObservation;
use std::collections::BTreeMap;
use std::process::ExitCode;
use std::time::{SystemTime, UNIX_EPOCH};

const LIMIT: u64 = 16 * 1024 * 1024;

fn read(path: &str) -> Result<String, String> {
    let metadata = std::fs::metadata(path).map_err(|error| format!("{path}: {error}"))?;
    if metadata.len() > LIMIT {
        return Err(format!("{path}: larger than {LIMIT} bytes"));
    }
    let text = std::fs::read_to_string(path).map_err(|error| format!("{path}: {error}"))?;
    Ok(text.trim_start_matches('\u{feff}').to_owned())
}

fn run() -> Result<String, String> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let (observation_path, policy_path, rest) = match args.as_slice() {
        [observation, policy, rest @ ..] => (observation, policy, rest),
        _ => {
            return Err(
                "usage: cleanup_preview <observation.json> <policy.json> [--now <unix-ms>]".into(),
            );
        }
    };
    let now = match rest {
        [] => SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|duration| duration.as_millis() as u64)
            .unwrap_or(0),
        [flag, value] if flag == "--now" => value
            .parse()
            .map_err(|_| "--now must be unix milliseconds".to_string())?,
        _ => return Err("unexpected arguments".into()),
    };
    let observation: CleanupObservation = serde_json::from_str(&read(observation_path)?)
        .map_err(|error| format!("cleanup-observation-invalid: {error}"))?;
    observation
        .validate()
        .map_err(|detail| format!("cleanup-observation-invalid: {detail}"))?;
    let policy: CleanupPolicy = serde_json::from_str(&read(policy_path)?)
        .map_err(|error| format!("cleanup-policy-invalid: {error}"))?;
    let preview = observation.preview(&policy, now, &BTreeMap::new());
    serde_json::to_string_pretty(&preview).map_err(|error| error.to_string())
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
