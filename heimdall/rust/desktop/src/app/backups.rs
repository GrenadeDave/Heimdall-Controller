//! Settings → Backups (L3-14): toolkit-free model for the tab.
//!
//! Contract: `heimdall/docs/BACKUP-SCHEDULES.md` (0.2.0, owner-approved
//! 30 November 2026). The routes are L1's (operator token):
//!
//! | What | Route |
//! |---|---|
//! | Settings | `GET`/`PUT /v1/backup/settings[?node=]` (`{revision, settings}`; `settings: null` clears a server's own row) |
//! | Back up now | `POST /v1/backup/capture-all[?node=]` (`Idempotency-Key`) |
//! | Run status | `GET /v1/backup/capture-all?node=` (`running`, `last`, `next`) |
//!
//! Forms hold the owner's text as typed; `check_backup` turns one into the
//! PUT body, or into problems in plain words, so nothing out of range is sent.

use crate::app::settings::{ALL_SERVERS, group};
use serde_json::{Value, json};

pub const MODES: [&str; 3] = ["Off", "Every N hours", "Daily"];

pub const MAX_EVERY_HOURS: u64 = 168;
pub const MAX_DAILY_TIMES: usize = 8;
pub const MAX_KEEP_COUNT: u64 = 100;
pub const MAX_KEEP_DAYS: u64 = 365;
pub const MAX_CAP_GIB: u64 = 10_000;

/// Shown when the Controller has the settings routes but answers 404 for the
/// run status (`capture-all` isn't built yet, L1-18 before L2's job kind).
pub const CAPTURE_ABSENT: &str = "This Controller can't start a backup or report runs yet; that comes with a later update. The settings below are saved now, and the schedule starts once it can.";

/// A 404 means the route itself is missing only when the body carries no
/// error code (a refusal such as an unknown node always names one).
pub fn route_absent(status: u16, body: Option<&Value>) -> bool {
    status == 404 && body.and_then(|b| b["error"].as_str()).is_none()
}

/// Whether Back up now can't run for `node`: that server's capture-all read
/// answered a bare 404. For All servers, only when every known server's did.
pub fn capture_absent_for(
    node: &str,
    nodes: &[String],
    absent: &std::collections::BTreeSet<String>,
) -> bool {
    if node == ALL_SERVERS {
        !nodes.is_empty() && nodes.iter().all(|n| absent.contains(n))
    } else {
        absent.contains(node)
    }
}

/// Whether Back up now can't run on `node` for want of the backup plugin
/// (L1-21 `backupPlugin: false` in its last status). For All servers: only
/// when every known server said so. Unknown (`None`) never blocks.
pub fn no_plugin_for(
    node: &str,
    nodes: &[String],
    statuses: &std::collections::BTreeMap<String, Status>,
) -> bool {
    let without = |n: &str| statuses.get(n).is_some_and(|s| s.plugin == Some(false));
    if node == ALL_SERVERS {
        !nodes.is_empty() && nodes.iter().all(|n| without(n))
    } else {
        without(node)
    }
}

/// The settings as loaded: the revision to send back, where they came from,
/// and the stored object (so `withCleanup` and `scope` go back as they were).
#[derive(Clone, Debug, PartialEq)]
pub struct Backup {
    pub revision: u64,
    /// `node`, `cluster` or `default`.
    pub source: String,
    pub settings: Value,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct BackupForm {
    /// One of `MODES`.
    pub mode: String,
    pub every_hours: String,
    /// `HH:MM` times, separated by commas or spaces.
    pub daily: String,
    pub before_restart: bool,
    pub with_cleanup: bool,
    pub keep_count: String,
    pub keep_days: String,
    pub cap_gib: String,
}

pub fn settings_path(node: &str) -> Option<String> {
    node_query("/v1/backup/settings", node)
}

/// `POST` queues a run (one per server, or one on every server for All
/// servers); `GET` with a node answers that server's status.
pub fn capture_path(node: &str) -> Option<String> {
    node_query("/v1/backup/capture-all", node)
}

fn node_query(route: &str, node: &str) -> Option<String> {
    if node == ALL_SERVERS {
        Some(route.into())
    } else {
        valid_node(node).then(|| format!("{route}?node={node}"))
    }
}

fn valid_node(node: &str) -> bool {
    !node.is_empty()
        && node.len() <= 64
        && node
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_' || c == '.')
}

pub fn parse_backup(value: &Value) -> Option<Backup> {
    let settings = value.get("settings").filter(|s| s.is_object())?;
    Some(Backup {
        revision: value["revision"].as_u64().unwrap_or(0),
        source: value["source"].as_str().unwrap_or("default").into(),
        settings: settings.clone(),
    })
}

/// "Using: …" under the form.
pub fn source_text(source: &str, node: &str) -> String {
    match (source, node == ALL_SERVERS) {
        ("node", _) => "This server's own settings".into(),
        ("cluster", true) => "Saved for all servers".into(),
        ("cluster", false) => "The All servers settings (this server has none of its own)".into(),
        (_, true) => "The defaults (nothing saved yet)".into(),
        (_, false) => "The defaults (nothing saved for this server or for all servers)".into(),
    }
}

fn whole(value: &Value, default: u64) -> u64 {
    value.as_u64().unwrap_or(default)
}

pub fn backup_form(backup: &Backup) -> BackupForm {
    let s = &backup.settings;
    let schedule = &s["schedule"];
    let daily: Vec<&str> = schedule["dailyUtc"]
        .as_array()
        .map(|a| a.iter().filter_map(Value::as_str).collect())
        .unwrap_or_else(|| vec!["04:00"]);
    BackupForm {
        mode: match schedule["mode"].as_str() {
            Some("every") => MODES[1],
            Some("daily") => MODES[2],
            _ => MODES[0],
        }
        .into(),
        every_hours: whole(&schedule["everyHours"], 6).to_string(),
        daily: daily.join(", "),
        before_restart: s["beforeRestart"].as_bool().unwrap_or(false),
        with_cleanup: s["withCleanup"].as_bool().unwrap_or(true),
        keep_count: whole(&s["keepCount"], 5).to_string(),
        keep_days: whole(&s["keepDays"], 14).to_string(),
        cap_gib: whole(&s["vaultCapGiB"], 0).to_string(),
    }
}

/// `H:MM` or `HH:MM`, 24-hour, as `HH:MM`.
pub fn utc_time(text: &str) -> Option<String> {
    let (h, m) = text.trim().split_once(':')?;
    if h.is_empty() || h.len() > 2 || m.len() != 2 {
        return None;
    }
    if !h.chars().chain(m.chars()).all(|c| c.is_ascii_digit()) {
        return None;
    }
    let (h, m) = (h.parse::<u32>().ok()?, m.parse::<u32>().ok()?);
    (h < 24 && m < 60).then(|| format!("{h:02}:{m:02}"))
}

/// The daily times as typed: each normalised, or problems.
pub fn parse_daily(text: &str) -> Result<Vec<String>, Vec<String>> {
    let parts: Vec<&str> = text
        .split(|c: char| c == ',' || c == ';' || c.is_whitespace())
        .filter(|p| !p.is_empty())
        .collect();
    let mut times: Vec<String> = Vec::new();
    let mut problems = Vec::new();
    for part in &parts {
        match utc_time(part) {
            Some(t) if times.contains(&t) => problems.push(format!("{t} is listed twice.")),
            Some(t) => times.push(t),
            None => problems.push(format!(
                "\"{part}\" isn't a time. Use HH:MM, 24-hour, in UTC (for example 04:00 or 16:30)."
            )),
        }
    }
    if parts.is_empty() {
        problems.push("Daily backups need at least one time (HH:MM, UTC).".into());
    } else if parts.len() > MAX_DAILY_TIMES {
        problems.push(format!(
            "At most {MAX_DAILY_TIMES} daily times ({} given).",
            parts.len()
        ));
    }
    if problems.is_empty() {
        Ok(times)
    } else {
        Err(problems)
    }
}

fn whole_in(text: &str, min: u64, max: u64) -> Option<u64> {
    text.trim()
        .parse::<u64>()
        .ok()
        .filter(|n| (min..=max).contains(n))
}

/// The `PUT` body: `{revision, settings}`. Only the visible schedule field is
/// checked; the hidden one goes back as it was stored (or its default).
pub fn check_backup(form: &BackupForm, loaded: &Backup) -> Result<Value, Vec<String>> {
    let stored = &loaded.settings;
    let mut problems = Vec::new();
    let mode = match form.mode.as_str() {
        m if m == MODES[1] => "every",
        m if m == MODES[2] => "daily",
        _ => "off",
    };
    let stored_every = whole(&stored["schedule"]["everyHours"], 6).clamp(1, MAX_EVERY_HOURS);
    let every = if mode == "every" {
        whole_in(&form.every_hours, 1, MAX_EVERY_HOURS).unwrap_or_else(|| {
            problems.push(format!(
                "Hours between backups must be a whole number from 1 to {MAX_EVERY_HOURS} (one week)."
            ));
            stored_every
        })
    } else {
        stored_every
    };
    let daily = if mode == "daily" {
        parse_daily(&form.daily).unwrap_or_else(|p| {
            problems.extend(p);
            Vec::new()
        })
    } else {
        match stored["schedule"]["dailyUtc"].as_array() {
            Some(a) if !a.is_empty() => a
                .iter()
                .filter_map(|t| t.as_str().map(String::from))
                .collect(),
            _ => vec!["04:00".to_string()],
        }
    };
    let keep_count = whole_in(&form.keep_count, 1, MAX_KEEP_COUNT);
    if keep_count.is_none() {
        problems.push(format!(
            "Backups kept per ship must be a whole number from 1 to {MAX_KEEP_COUNT}."
        ));
    }
    let keep_days = whole_in(&form.keep_days, 0, MAX_KEEP_DAYS);
    if keep_days.is_none() {
        problems.push(format!(
            "Days to keep must be a whole number from 0 to {MAX_KEEP_DAYS} (0 keeps them with no age limit)."
        ));
    }
    let cap = whole_in(&form.cap_gib, 0, MAX_CAP_GIB);
    if cap.is_none() {
        problems.push(format!(
            "The vault cap must be a whole number of GiB from 0 to {} (0 is no cap).",
            group(MAX_CAP_GIB)
        ));
    }
    if !problems.is_empty() {
        return Err(problems);
    }
    Ok(json!({
        "revision": loaded.revision,
        "settings": {
            "schedule": {"mode": mode, "everyHours": every, "dailyUtc": daily},
            "beforeRestart": form.before_restart,
            // Shown locked on; sent back as stored (the tab never changes it).
            "withCleanup": stored["withCleanup"].as_bool().unwrap_or(true),
            // L2-24: `players` is the only scope; send back what GET said.
            "scope": stored["scope"].as_str().unwrap_or("players"),
            "keepCount": keep_count,
            "keepDays": keep_days,
            "vaultCapGiB": cap,
        }
    }))
}

/// Clears a server's own settings, so it follows All servers again.
pub fn clear_body(loaded: &Backup) -> Value {
    json!({"revision": loaded.revision, "settings": null})
}

/// A note under the locked "With cleanup" switch when the stored value is
/// off (set outside the app): cleanup that removes grids still archives.
pub fn cleanup_note(form: &BackupForm) -> &'static str {
    if form.with_cleanup {
        "Cleanup always backs up what it removes before removing it. This stays on."
    } else {
        "Stored as off (set outside the app), but cleanup that removes grids still backs them up first: archive-first can't be turned off."
    }
}

// ---------------------------------------------------------------------------
// Run status
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Run {
    pub job_id: String,
    pub trigger: String,
    pub state: String,
    /// When it was queued (L1-21 `createdUnixMs`); a queued run has no
    /// start yet.
    pub created_ms: i64,
    pub started_ms: i64,
    pub finished_ms: i64,
    pub groups: u64,
    pub captured: u64,
    pub occupied: u64,
    pub unchanged: u64,
    pub hologram: u64,
    /// NPC, economy trade station and unowned grids (L2-24: only player
    /// grids are backed up).
    pub not_player: u64,
    pub failed: u64,
    pub pruned: u64,
    pub vault_bytes: Option<u64>,
    /// The daily keep-rules pass (`scope: "retention-only"`): no captures,
    /// `pruned` counts what it removed.
    pub retention_only: bool,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Status {
    pub node: String,
    pub running: Option<Run>,
    pub last: Option<Run>,
    /// `(trigger, at ms)`.
    pub next: Option<(String, i64)>,
    /// Retention couldn't meet the vault cap without deleting protected
    /// archives (§5).
    pub cap_blocked: bool,
    /// L1-21 `backupPlugin`: `Some(false)` for a server without the backup
    /// plugin (Back up now can't run there). `None` from an older Controller.
    pub plugin: Option<bool>,
}

fn run(value: &Value) -> Option<Run> {
    if !value.is_object() {
        return None;
    }
    let n = |v: &Value| v.as_u64().unwrap_or(0);
    let skipped = &value["skipped"];
    Some(Run {
        job_id: value["jobId"].as_str().unwrap_or_default().into(),
        trigger: value["trigger"].as_str().unwrap_or("manual").into(),
        state: value["state"]
            .as_str()
            .unwrap_or(if value["finishedUnixMs"].is_null() {
                "running"
            } else {
                "succeeded"
            })
            .into(),
        created_ms: value["createdUnixMs"].as_i64().unwrap_or(0),
        started_ms: value["startedUnixMs"].as_i64().unwrap_or(0),
        finished_ms: value["finishedUnixMs"].as_i64().unwrap_or(0),
        groups: n(&value["groups"]),
        captured: n(&value["captured"]),
        occupied: n(&skipped["occupied"]),
        unchanged: n(&skipped["unchanged"]),
        hologram: n(&skipped["hologram"]),
        not_player: n(&skipped["notPlayer"]),
        failed: n(&value["failed"]),
        pruned: n(&value["pruned"]),
        vault_bytes: value["vaultBytes"].as_u64(),
        // The status may not name the scope: a finished run that looked at
        // no grids at all is the keep-rules pass.
        retention_only: value["scope"].as_str() == Some("retention-only")
            || (value["scope"].is_null()
                && value["state"].as_str() == Some("succeeded")
                && n(&value["groups"]) == 0
                && n(&value["captured"]) == 0
                && n(&skipped["notPlayer"]) == 0),
    })
}

pub fn parse_status(value: &Value) -> Status {
    let next = &value["next"];
    Status {
        node: value["node"].as_str().unwrap_or_default().into(),
        running: run(&value["running"]),
        last: run(&value["last"]),
        next: next["atUnixMs"].as_i64().map(|at| {
            (
                next["trigger"].as_str().unwrap_or("schedule").to_string(),
                at,
            )
        }),
        // The contract names `capBlocked` on the status; accept it on the
        // last run too.
        cap_blocked: value["capBlocked"].as_bool() == Some(true)
            || value["last"]["capBlocked"].as_bool() == Some(true),
        plugin: value["backupPlugin"].as_bool(),
    }
}

/// The words for a server without the backup plugin (L1-21 `backupPlugin:
/// false`, or `409 backup-plugin-absent`).
pub const NO_PLUGIN: &str = "This server doesn't load the backup plugin, so Heimdall can't back it up. The settings below are still saved and apply once it does.";

/// A run the Controller queued but no server has picked up yet (state
/// `queued`, no start time).
pub fn queued(run: &Run) -> bool {
    run.state == "queued" || (run.started_ms == 0 && run.finished_ms == 0)
}

pub fn trigger_text(trigger: &str) -> &'static str {
    match trigger {
        "schedule" => "on schedule",
        "before-restart" => "before a scheduled restart",
        _ => "Back up now",
    }
}

pub fn bytes_text(bytes: u64) -> String {
    const KIB: f64 = 1024.0;
    let b = bytes as f64;
    if b >= KIB * KIB * KIB {
        format!("{:.1} GiB", b / (KIB * KIB * KIB))
    } else if b >= KIB * KIB {
        format!("{:.1} MiB", b / (KIB * KIB))
    } else if b >= KIB {
        format!("{:.0} KiB", b / KIB)
    } else {
        format!("{bytes} bytes")
    }
}

fn plural(n: u64, one: &str, many: &str) -> String {
    if n == 1 {
        format!("1 {one}")
    } else {
        format!("{} {many}", group(n))
    }
}

/// "11 of 12 ships backed up; 1 skipped (a pilot was aboard); 3 old backups
/// removed".
pub fn counts_text(run: &Run) -> String {
    if run.retention_only {
        return if run.pruned > 0 {
            format!(
                "keep rules checked, {} removed",
                plural(run.pruned, "old backup", "old backups")
            )
        } else {
            "keep rules checked, nothing to remove".into()
        };
    }
    let mut parts = vec![format!(
        "{} of {} backed up",
        group(run.captured),
        plural(run.groups, "ship", "ships")
    )];
    let mut skipped = Vec::new();
    if run.occupied > 0 {
        skipped.push(format!("{} with a pilot aboard", group(run.occupied)));
    }
    if run.unchanged > 0 {
        skipped.push(format!(
            "{} unchanged since the last backup",
            group(run.unchanged)
        ));
    }
    if run.hologram > 0 {
        skipped.push(format!("{} projections", group(run.hologram)));
    }
    if run.not_player > 0 {
        skipped.push(format!(
            "{} not owned by a player (NPC, trade station or unowned)",
            group(run.not_player)
        ));
    }
    if !skipped.is_empty() {
        parts.push(format!("skipped {}", skipped.join(", ")));
    }
    if run.failed > 0 {
        parts.push(format!("{} failed", plural(run.failed, "ship", "ships")));
    }
    if run.pruned > 0 {
        parts.push(format!(
            "{} removed by the keep rules",
            plural(run.pruned, "old backup", "old backups")
        ));
    }
    parts.join("; ")
}

/// The status chip: label and tone (1 good, 2 busy, 3 bad, 0 neutral).
pub fn chip(status: &Status) -> (&'static str, i32) {
    if let Some(run) = &status.running {
        return if queued(run) {
            ("Waiting for the server", 2)
        } else {
            ("Backing up", 2)
        };
    }
    if status.plugin == Some(false) && status.last.is_none() {
        return ("No backup plugin", 0);
    }
    match status.last.as_ref().map(|r| r.state.as_str()) {
        None => ("No backup yet", 0),
        Some("cancelled") => ("Last backup cancelled", 0),
        Some("succeeded") if status.cap_blocked => ("Over the vault cap", 3),
        Some("succeeded") if status.last.as_ref().is_some_and(|r| r.failed > 0) => {
            ("Done, some failed", 2)
        }
        Some("succeeded") => ("Last backup OK", 1),
        Some("failed") => ("Last backup failed", 3),
        Some(_) => ("Backing up", 2),
    }
}

/// `(label, value)` lines for one server's status. `when` formats a Unix-ms
/// moment for the owner (their own time zone).
pub fn status_lines(
    status: &Status,
    mode_off: bool,
    when: &dyn Fn(i64) -> String,
) -> Vec<(String, String)> {
    let mut lines = Vec::new();
    if let Some(run) = status.running.as_ref().filter(|r| queued(r)) {
        lines.push((
            "Running".to_string(),
            format!(
                "Queued {} ({}), waiting for the server to start it",
                when(run.created_ms),
                trigger_text(&run.trigger)
            ),
        ));
    } else if let Some(run) = &status.running {
        lines.push((
            "Running".to_string(),
            format!(
                "Started {} ({}){}",
                when(run.started_ms),
                trigger_text(&run.trigger),
                if run.groups > 0 {
                    format!(": {}", counts_text(run))
                } else {
                    String::new()
                }
            ),
        ));
    }
    match &status.last {
        Some(run) => {
            let at = if run.finished_ms > 0 {
                run.finished_ms
            } else {
                run.started_ms
            };
            let at = if at > 0 { at } else { run.created_ms };
            let head = match run.state.as_str() {
                "failed" => format!("Failed {} ({})", when(at), trigger_text(&run.trigger)),
                "cancelled" => format!("Cancelled {} ({})", when(at), trigger_text(&run.trigger)),
                _ => format!("{} ({})", when(at), trigger_text(&run.trigger)),
            };
            let body = if run.state == "cancelled" && run.groups == 0 {
                "nothing was backed up".to_string()
            } else if run.state == "failed" && run.groups == 0 {
                "nothing could be backed up".to_string()
            } else {
                counts_text(run)
            };
            lines.push(("Last backup".to_string(), format!("{head}: {body}")));
            if let Some(bytes) = run.vault_bytes {
                lines.push(("Vault size".to_string(), bytes_text(bytes)));
            }
        }
        None => lines.push(("Last backup".to_string(), "None yet".to_string())),
    }
    lines.push((
        "Next backup".to_string(),
        match &status.next {
            Some((trigger, at)) if trigger == "before-restart" => {
                format!("Before the scheduled restart at {}", when(*at))
            }
            Some((_, at)) => when(*at),
            None if mode_off => "Not scheduled (schedule is off)".to_string(),
            None => "Not known yet".to_string(),
        },
    ));
    lines
}

pub fn cap_blocked_text(cap_gib: &str) -> String {
    format!(
        "The vault is still over its {} GiB cap. What is left is protected (each ship's newest backup, backups being restored, and backups not yet verified), so nothing more was removed. Raise the cap, or keep fewer backups per ship.",
        cap_gib.trim()
    )
}

/// The toast after Back up now. `node` is the picker's choice.
pub fn now_text(node: &str, status: u16, body: Option<&Value>) -> Result<String, String> {
    let code = body.and_then(|b| b["error"].as_str()).unwrap_or_default();
    match (status, code) {
        (200..=299, _) => {
            let jobs = body.and_then(|b| b["jobs"].as_array()).map_or(0, Vec::len);
            Ok(if node == ALL_SERVERS {
                format!(
                    "Backing up {}. Each runs on its own; the status shows when it is done.",
                    plural(jobs as u64, "server", "servers")
                )
            } else {
                format!("Backing up {node}. The status below shows when it is done.")
            })
        }
        (409, "capture-all-running") => Err(
            "A backup of this server is already running. Wait for it to finish (the status shows it)."
                .into(),
        ),
        (409, "backup-plugin-absent") => Err(
            "This server doesn't load the backup plugin, so it can't be backed up. Add backup to its plugins."
                .into(),
        ),
        _ => Err(sentence(status, body)),
    }
}

/// A refusal of a backup route in a sentence an owner can act on; anything
/// else goes to the Settings page's general wording.
pub fn sentence(status: u16, body: Option<&Value>) -> String {
    let code = body.and_then(|b| b["error"].as_str()).unwrap_or_default();
    let field = body.and_then(|b| b["field"].as_str()).unwrap_or_default();
    match code {
        "revision-conflict" => {
            "Someone saved the backup settings since you loaded them. Reload, then save again."
                .into()
        }
        "backup-settings-invalid" => {
            format!("The Controller refused the {} setting.", field_name(field))
        }
        "capture-all-running" => "A backup of this server is already running.".into(),
        "backup-plugin-absent" => "This server doesn't load the backup plugin.".into(),
        _ => crate::app::settings::sentence(status, body),
    }
}

fn field_name(field: &str) -> &str {
    match field {
        "schedule" | "schedule.mode" => "schedule",
        "schedule.everyHours" | "everyHours" => "hours between backups",
        "schedule.dailyUtc" | "dailyUtc" => "daily times",
        "beforeRestart" => "before-restart",
        "withCleanup" => "with-cleanup",
        "keepCount" => "backups-per-ship",
        "keepDays" => "days-to-keep",
        "vaultCapGiB" => "vault cap",
        "" => "a",
        other => other,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn loaded(settings: Value) -> Backup {
        parse_backup(&json!({
            "schema": "heimdall.backup-settings.v1",
            "revision": 3,
            "source": "cluster",
            "settings": settings
        }))
        .unwrap()
    }

    fn defaults() -> Backup {
        loaded(json!({
            "schedule": {"mode": "off", "everyHours": 6, "dailyUtc": ["04:00"]},
            "beforeRestart": false, "withCleanup": true, "scope": "players",
            "keepCount": 5, "keepDays": 14, "vaultCapGiB": 0
        }))
    }

    #[test]
    fn paths_follow_the_picker() {
        assert_eq!(settings_path(ALL_SERVERS).unwrap(), "/v1/backup/settings");
        assert_eq!(
            capture_path("alpha").unwrap(),
            "/v1/backup/capture-all?node=alpha"
        );
        assert!(settings_path("a b").is_none());
    }

    #[test]
    fn the_defaults_round_trip_unchanged() {
        let b = defaults();
        let form = backup_form(&b);
        assert_eq!(form.mode, "Off");
        assert_eq!(form.daily, "04:00");
        let body = check_backup(&form, &b).unwrap();
        assert_eq!(body["revision"], 3);
        assert_eq!(body["settings"], b.settings);
    }

    #[test]
    fn daily_times_are_normalised_and_checked() {
        assert_eq!(
            parse_daily("4:00, 16:30 23:59").unwrap(),
            vec!["04:00", "16:30", "23:59"]
        );
        let p = parse_daily("04:00, 4:00, 24:00").unwrap_err();
        assert!(p.iter().any(|l| l.contains("twice")), "{p:?}");
        assert!(p.iter().any(|l| l.contains("\"24:00\"")), "{p:?}");
        assert!(parse_daily("  ").is_err());
        let nine = (0..9)
            .map(|h| format!("{h:02}:00"))
            .collect::<Vec<_>>()
            .join(",");
        assert!(parse_daily(&nine).unwrap_err()[0].contains("At most 8"));
    }

    #[test]
    fn only_the_visible_schedule_field_is_checked() {
        let b = defaults();
        let mut form = backup_form(&b);
        form.mode = "Every N hours".into();
        form.every_hours = "12".into();
        form.daily = "nonsense".into();
        let body = check_backup(&form, &b).unwrap();
        assert_eq!(body["settings"]["schedule"]["mode"], "every");
        assert_eq!(body["settings"]["schedule"]["everyHours"], 12);
        assert_eq!(body["settings"]["schedule"]["dailyUtc"], json!(["04:00"]));
        form.every_hours = "169".into();
        assert!(check_backup(&form, &b).unwrap_err()[0].contains("1 to 168"));
    }

    #[test]
    fn out_of_range_retention_is_refused_in_words() {
        let b = defaults();
        let mut form = backup_form(&b);
        form.keep_count = "0".into();
        form.keep_days = "400".into();
        form.cap_gib = "-1".into();
        let p = check_backup(&form, &b).unwrap_err();
        assert_eq!(p.len(), 3, "{p:?}");
        assert!(p[2].contains("10,000"));
        form.keep_count = "100".into();
        form.keep_days = "0".into();
        form.cap_gib = "50".into();
        let body = check_backup(&form, &b).unwrap();
        assert_eq!(body["settings"]["vaultCapGiB"], 50);
        assert_eq!(body["settings"]["keepDays"], 0);
    }

    #[test]
    fn with_cleanup_goes_back_as_stored() {
        let mut b = defaults();
        b.settings["withCleanup"] = json!(false);
        let mut form = backup_form(&b);
        assert!(!form.with_cleanup);
        assert!(cleanup_note(&form).contains("archive-first"));
        form.with_cleanup = true; // the switch is locked; the form can't change it
        let body = check_backup(&form, &b).unwrap();
        assert_eq!(body["settings"]["withCleanup"], false);
        assert_eq!(clear_body(&b), json!({"revision": 3, "settings": null}));
    }

    #[test]
    fn the_contract_status_reads_as_lines() {
        let s = parse_status(&json!({
            "node": "alpha", "running": null,
            "last": {"jobId": "job-1", "trigger": "manual", "state": "succeeded",
                     "startedUnixMs": 1000, "finishedUnixMs": 2000, "groups": 12, "captured": 11,
                     "skipped": {"occupied": 1, "unchanged": 0, "hologram": 0}, "failed": 0,
                     "pruned": 3, "vaultBytes": 123456789},
            "next": {"trigger": "schedule", "atUnixMs": 9000}
        }));
        assert_eq!(chip(&s), ("Last backup OK", 1));
        let lines = status_lines(&s, false, &|ms| format!("t{ms}"));
        assert_eq!(
            lines[0].1,
            "t2000 (Back up now): 11 of 12 ships backed up; skipped 1 with a pilot aboard; 3 old backups removed by the keep rules"
        );
        assert_eq!(lines[1], ("Vault size".into(), "117.7 MiB".into()));
        assert_eq!(lines[2], ("Next backup".into(), "t9000".into()));
    }

    #[test]
    fn running_failed_and_cap_blocked_states() {
        let running = parse_status(&json!({
            "node": "alpha",
            "running": {"jobId": "job-2", "trigger": "schedule", "state": "running", "startedUnixMs": 5},
            "last": null, "next": null
        }));
        assert_eq!(chip(&running), ("Backing up", 2));
        let lines = status_lines(&running, true, &|ms| format!("t{ms}"));
        assert_eq!(lines[0].1, "Started t5 (on schedule)");
        assert_eq!(lines[1].1, "None yet");
        assert_eq!(lines[2].1, "Not scheduled (schedule is off)");

        let failed = parse_status(&json!({
            "last": {"trigger": "before-restart", "state": "failed", "startedUnixMs": 7,
                     "finishedUnixMs": 8, "groups": 0},
            "next": {"trigger": "before-restart", "atUnixMs": 50}
        }));
        assert_eq!(chip(&failed), ("Last backup failed", 3));
        let lines = status_lines(&failed, false, &|ms| format!("t{ms}"));
        assert_eq!(
            lines[0].1,
            "Failed t8 (before a scheduled restart): nothing could be backed up"
        );
        assert_eq!(lines[1].1, "Before the scheduled restart at t50");

        let blocked = parse_status(&json!({
            "last": {"state": "succeeded", "finishedUnixMs": 9, "groups": 2, "captured": 2},
            "capBlocked": true
        }));
        assert_eq!(chip(&blocked), ("Over the vault cap", 3));
        assert!(cap_blocked_text("50").contains("over its 50 GiB cap"));
    }

    #[test]
    fn player_scope_and_the_keep_rules_pass() {
        let mut b = defaults();
        b.settings.as_object_mut().unwrap().remove("scope");
        let body = check_backup(&backup_form(&b), &b).unwrap();
        assert_eq!(body["settings"]["scope"], "players");
        let s = parse_status(
            &json!({"last": {"state": "succeeded", "finishedUnixMs": 1, "groups": 16,
            "captured": 11, "skipped": {"occupied": 1, "notPlayer": 4}}}),
        );
        assert_eq!(
            counts_text(s.last.as_ref().unwrap()),
            "11 of 16 ships backed up; skipped 1 with a pilot aboard, 4 not owned by a player (NPC, trade station or unowned)"
        );
        let keep = parse_status(
            &json!({"last": {"trigger": "schedule", "state": "succeeded",
            "finishedUnixMs": 1, "groups": 0, "captured": 0, "pruned": 3}}),
        );
        assert_eq!(
            counts_text(keep.last.as_ref().unwrap()),
            "keep rules checked, 3 old backups removed"
        );
        let tagged =
            parse_status(&json!({"last": {"scope": "retention-only", "state": "succeeded"}}));
        assert_eq!(
            counts_text(tagged.last.as_ref().unwrap()),
            "keep rules checked, nothing to remove"
        );
    }

    #[test]
    fn back_up_now_answers_in_words() {
        assert_eq!(
            now_text("alpha", 201, Some(&json!({"job": {"jobId": "j"}}))).unwrap(),
            "Backing up alpha. The status below shows when it is done."
        );
        assert!(
            now_text(ALL_SERVERS, 201, Some(&json!({"jobs": [{}, {}]})))
                .unwrap()
                .starts_with("Backing up 2 servers.")
        );
        assert!(
            now_text(
                "alpha",
                409,
                Some(&json!({"error": "capture-all-running", "jobId": "j"}))
            )
            .unwrap_err()
            .contains("already running")
        );
        assert!(
            sentence(
                400,
                Some(&json!({"error": "backup-settings-invalid", "field": "keepDays"}))
            )
            .contains("days-to-keep")
        );
        assert!(sentence(409, Some(&json!({"error": "revision-conflict"}))).contains("Reload"));
    }

    #[test]
    fn sources_are_named_for_the_picker() {
        assert_eq!(source_text("node", "alpha"), "This server's own settings");
        assert!(source_text("cluster", "alpha").contains("All servers"));
        assert!(source_text("default", ALL_SERVERS).contains("nothing saved"));
    }

    #[test]
    fn capture_absent_is_per_server_and_only_for_a_bare_404() {
        // L9-12 #8: a refusal that names an error is not a missing route.
        assert!(route_absent(404, None));
        assert!(route_absent(404, Some(&json!({}))));
        assert!(!route_absent(404, Some(&json!({"error": "unknown-node"}))));
        assert!(!route_absent(200, None));
        let nodes = vec!["alpha".to_string(), "beta".to_string()];
        let mut absent = std::collections::BTreeSet::new();
        assert!(!capture_absent_for("alpha", &nodes, &absent));
        assert!(!capture_absent_for(ALL_SERVERS, &nodes, &absent));
        absent.insert("alpha".to_string());
        assert!(capture_absent_for("alpha", &nodes, &absent));
        assert!(!capture_absent_for("beta", &nodes, &absent));
        assert!(!capture_absent_for(ALL_SERVERS, &nodes, &absent));
        absent.insert("beta".to_string());
        assert!(capture_absent_for(ALL_SERVERS, &nodes, &absent));
        assert!(!capture_absent_for(ALL_SERVERS, &[], &absent));
    }

    #[test]
    fn l1_21_queued_cancelled_and_no_plugin() {
        let when = |ms: i64| format!("t{ms}");
        // Queued: no start yet, so no "Started" at time zero.
        let s = parse_status(&json!({"node": "alpha", "backupPlugin": true,
            "running": {"jobId": "j", "trigger": "manual", "scope": "players", "state": "queued",
                "createdUnixMs": 40, "startedUnixMs": null, "finishedUnixMs": null},
            "last": null, "next": null, "capBlocked": false}));
        assert_eq!(s.plugin, Some(true));
        assert_eq!(chip(&s), ("Waiting for the server", 2));
        assert_eq!(
            status_lines(&s, false, &when)[0].1,
            "Queued t40 (Back up now), waiting for the server to start it"
        );
        // Claimed: started.
        let s = parse_status(&json!({"running": {"trigger": "manual", "state": "claimed",
            "createdUnixMs": 40, "startedUnixMs": 50}}));
        assert_eq!(chip(&s), ("Backing up", 2));
        assert!(
            status_lines(&s, false, &when)[0]
                .1
                .starts_with("Started t50")
        );
        // Cancelled before it started.
        let s = parse_status(&json!({"last": {"trigger": "manual", "state": "cancelled",
            "createdUnixMs": 40, "startedUnixMs": null, "finishedUnixMs": 70}}));
        assert_eq!(chip(&s), ("Last backup cancelled", 0));
        assert_eq!(
            status_lines(&s, false, &when)[0].1,
            "Cancelled t70 (Back up now): nothing was backed up"
        );
        // No backup plugin on a server; older Controllers don't say.
        let gamma = parse_status(&json!({"node": "gamma", "backupPlugin": false, "last": null}));
        assert_eq!(chip(&gamma), ("No backup plugin", 0));
        let nodes = vec!["alpha".to_string(), "gamma".to_string()];
        let mut statuses = std::collections::BTreeMap::new();
        statuses.insert("gamma".to_string(), gamma);
        statuses.insert("alpha".to_string(), parse_status(&json!({"node": "alpha"})));
        assert!(no_plugin_for("gamma", &nodes, &statuses));
        assert!(!no_plugin_for("alpha", &nodes, &statuses));
        assert!(!no_plugin_for(ALL_SERVERS, &nodes, &statuses));
    }
}
