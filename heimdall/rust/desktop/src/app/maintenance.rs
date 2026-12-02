//! Maintenance (L3-06): toolkit-free parsing and rules for the Backups,
//! Cleanup, Transfers & holds, Admin and Server updates sections.
//!
//! Routes:
//! - Controller, operator token: `/v1/backup/*` (heimdall/BACKUP-JOBS.md),
//!   `/v1/holds*` (heimdall/BRIDGE-CHANNEL.md §Operator hold review),
//!   `/v1/commands/*` (heimdall/COMMANDS.md §7), `/v1/cleanup/preview`.
//! - Supervisor operator API: `/v1/updates*` (heimdall/rust/README.md §Operator API).

use crate::app::atlas::age;
use serde_json::{Value, json};

pub fn text(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        Value::Number(n) => n.to_string(),
        Value::Bool(b) => b.to_string(),
        _ => String::new(),
    }
}

/// A number, or a decimal string (the Controller sends 64-bit values as strings).
pub fn num(v: &Value) -> Option<u64> {
    v.as_u64()
        .or_else(|| v.as_str().and_then(|s| s.parse().ok()))
}

pub fn opt(v: &Value) -> Option<String> {
    let t = text(v);
    (!t.is_empty()).then_some(t)
}

/// "3 min ago" from a UNIX-ms timestamp; "—" when absent.
pub fn ago_ms(at_ms: Option<u64>, now_ms: u64) -> String {
    match at_ms {
        Some(at) if now_ms >= at => format!("{} ago", age(now_ms - at)),
        Some(_) => "just now".into(),
        None => "—".into(),
    }
}

pub fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

/// Percent-encodes one query value or path segment.
pub fn encode(value: &str) -> String {
    value
        .bytes()
        .map(|b| {
            if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~' | b':') {
                (b as char).to_string()
            } else {
                format!("%{b:02X}")
            }
        })
        .collect()
}

// ---------------------------------------------------------------- Backups

#[derive(Clone, Debug, PartialEq)]
pub struct Archive {
    pub id: String,
    pub created_ms: Option<u64>,
    pub owner: Option<String>,
    pub subject: Option<String>,
    pub reason: String,
    pub schedule: Option<String>,
    pub cleanup_run: Option<String>,
    pub names: Vec<String>,
    pub grids: Option<u64>,
    pub blocks: Option<u64>,
    pub verified: bool,
    pub removed: bool,
    pub retired: bool,
    pub restores: Option<u64>,
}

fn archive(a: &Value) -> Option<Archive> {
    Some(Archive {
        id: opt(&a["archiveId"])?,
        created_ms: num(&a["createdUnixMs"]),
        owner: opt(&a["ownerKey"]).or_else(|| opt(&a["owner"])),
        subject: opt(&a["subjectId"]),
        reason: text(&a["reason"]),
        schedule: opt(&a["scheduleId"]),
        cleanup_run: opt(&a["cleanupRunId"]),
        names: a["names"]
            .as_array()
            .map(|n| n.iter().map(text).filter(|t| !t.is_empty()).collect())
            .unwrap_or_default(),
        grids: num(&a["gridCount"]),
        blocks: num(&a["blockCount"]),
        verified: a["verified"].as_bool().unwrap_or(false),
        removed: a["removed"].as_bool().unwrap_or(false),
        retired: a["retired"].as_bool().unwrap_or(false),
        restores: num(&a["restores"]),
    })
}

/// `GET /v1/backup/archives` or `GET /v1/backup/index?…` → archives.
pub fn parse_archives(value: &Value) -> Option<(Vec<Archive>, bool)> {
    let list = value["archives"].as_array()?;
    Some((
        list.iter().filter_map(archive).collect(),
        value["truncated"].as_bool().unwrap_or(false),
    ))
}

impl Archive {
    pub fn title(&self) -> String {
        if self.names.is_empty() {
            self.id.clone()
        } else {
            self.names.join(", ")
        }
    }

    pub fn status(&self) -> (String, i32) {
        if self.retired {
            ("Retired".into(), 0)
        } else if !self.verified {
            ("Not verified".into(), 3)
        } else if self.removed {
            ("Verified · grid removed".into(), 2)
        } else {
            ("Verified".into(), 1)
        }
    }

    pub fn summary(&self, now: u64) -> String {
        let mut parts = vec![ago_ms(self.created_ms, now)];
        if let Some(owner) = &self.owner {
            parts.push(format!("owner {owner}"));
        }
        if let (Some(g), Some(b)) = (self.grids, self.blocks) {
            parts.push(format!(
                "{g} grid{} · {b} blocks",
                if g == 1 { "" } else { "s" }
            ));
        }
        if !self.reason.is_empty() {
            parts.push(self.reason.clone());
        }
        parts.join(" · ")
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FindBy {
    All,
    Owner,
    Subject,
    Schedule,
    CleanupRun,
}

impl FindBy {
    /// The route for this search. `All` ignores the key.
    pub fn path(self, key: &str) -> Result<String, String> {
        let key = key.trim();
        let name = match self {
            FindBy::All => return Ok("/v1/backup/archives".into()),
            FindBy::Owner => "owner",
            FindBy::Subject => "subject",
            FindBy::Schedule => "schedule",
            FindBy::CleanupRun => "cleanupRun",
        };
        if key.is_empty() {
            return Err("Type what to search for first.".into());
        }
        Ok(format!("/v1/backup/index?{name}={}&limit=200", encode(key)))
    }
}

// ---------------------------------------------------------------- Jobs

#[derive(Clone, Debug, PartialEq)]
pub struct Job {
    pub id: String,
    pub node: String,
    pub kind: String,
    pub state: String,
    pub requested_by: String,
    pub created_ms: Option<u64>,
    pub finished_ms: Option<u64>,
    pub outcome: Option<String>,
    pub attempts: u64,
    pub mode: Option<String>,
    pub removed: Vec<(String, String)>,
    pub archives: Vec<String>,
    pub plan: Vec<String>,
}

fn job(j: &Value) -> Option<Job> {
    let result = &j["result"];
    Some(Job {
        id: opt(&j["jobId"])?,
        node: text(&j["node"]),
        kind: text(&j["kind"]),
        state: text(&j["state"]),
        requested_by: text(&j["requestedBy"]),
        created_ms: num(&j["createdUnixMs"]),
        finished_ms: num(&j["finishedUnixMs"]),
        outcome: opt(&j["outcome"]),
        attempts: num(&j["attempts"]).unwrap_or(0),
        mode: opt(&j["request"]["mode"]),
        removed: result["removed"]
            .as_array()
            .map(|r| {
                r.iter()
                    .map(|x| (text(&x["subjectId"]), text(&x["archiveId"])))
                    .collect()
            })
            .unwrap_or_default(),
        archives: result["archives"]
            .as_array()
            .map(|a| a.iter().map(text).collect())
            .unwrap_or_default(),
        plan: j["planSubjects"]
            .as_array()
            .map(|a| a.iter().map(text).collect())
            .unwrap_or_default(),
    })
}

pub fn parse_jobs(value: &Value) -> Option<Vec<Job>> {
    Some(value["jobs"].as_array()?.iter().filter_map(job).collect())
}

pub fn job_tone(state: &str) -> i32 {
    match state {
        "succeeded" => 1,
        "queued" | "claimed" => 2,
        "failed" => 3,
        _ => 0,
    }
}

impl Job {
    pub fn title(&self) -> String {
        let kind = match (self.kind.as_str(), self.mode.as_deref()) {
            ("cleanup", Some("dry-run")) => "Cleanup dry run".to_string(),
            ("cleanup", Some("apply")) => "Cleanup apply".to_string(),
            ("capture", _) => "Backup".to_string(),
            ("restore", _) => "Restore".to_string(),
            ("schedules", _) => "Schedules".to_string(),
            (k, _) => crate::app::atlas::title_case(k),
        };
        format!("{kind} on {}", self.node)
    }

    pub fn detail(&self, now: u64) -> String {
        let mut parts = vec![format!("requested {}", ago_ms(self.created_ms, now))];
        if !self.requested_by.is_empty() {
            parts.push(format!("by {}", self.requested_by));
        }
        if let Some(outcome) = &self.outcome {
            parts.push(outcome.clone());
        }
        if self.kind == "cleanup" {
            if self.mode.as_deref() == Some("apply") || !self.removed.is_empty() {
                parts.push(format!("{} removed", self.removed.len()));
            }
            if !self.plan.is_empty() {
                parts.push(format!("{} planned", self.plan.len()));
            }
        }
        if self.attempts > 1 {
            parts.push(format!("attempt {}", self.attempts));
        }
        parts.join(" · ")
    }

    pub fn cancellable(&self) -> bool {
        self.state == "queued"
    }
}

/// Body for a restore job.
pub fn restore_request(node: &str, archive_id: &str, placement: &str) -> Value {
    json!({ "kind": "restore", "node": node, "archiveId": archive_id, "placement": placement })
}

/// Body for a cleanup job. Apply needs an archive-first policy; refused here
/// before the Controller would refuse it (`400 archive-first-required`).
pub fn cleanup_request(
    node: &str,
    policy: &Value,
    apply: bool,
    max_removals: &str,
) -> Result<Value, String> {
    if node.trim().is_empty() {
        return Err("Choose the server to clean up first.".into());
    }
    if !policy.is_object() {
        return Err("Choose a cleanup policy file first.".into());
    }
    let max: u64 = max_removals
        .trim()
        .parse()
        .ok()
        .filter(|m| (1..=50).contains(m))
        .ok_or("Most removals must be a whole number from 1 to 50.")?;
    if apply && policy["archiveBeforeRemoval"] != true {
        return Err("This policy does not archive before removal, so it can only be dry run. Set \"archiveBeforeRemoval\": true to apply it.".into());
    }
    Ok(json!({
        "kind": "cleanup",
        "node": node.trim(),
        "policy": policy,
        "mode": if apply { "apply" } else { "dry-run" },
        "maxRemovals": max,
    }))
}

/// The policy object from a policy file: the file itself, or its `policy` field.
pub fn policy_from_file(text: &str) -> Result<Value, String> {
    let value: Value = serde_json::from_str(text.trim_start_matches('\u{feff}'))
        .map_err(|e| format!("The policy file is not JSON ({e})."))?;
    let policy = if value["policy"].is_object() {
        value["policy"].clone()
    } else {
        value
    };
    if !policy.is_object() {
        return Err("The policy file has no policy object.".into());
    }
    Ok(policy)
}

#[derive(Clone, Debug, PartialEq)]
pub struct Preview {
    pub policy: String,
    pub age: String,
    pub stale: bool,
    pub counts: Vec<(String, u64)>,
    pub candidates: Vec<(String, String)>,
}

/// `GET /v1/cleanup/preview` (`heimdall.cleanup.preview`): a read-only summary.
pub fn parse_preview(value: &Value) -> Option<Preview> {
    let preview = &value["preview"];
    preview.as_object()?;
    let counts = preview["counts"]
        .as_object()
        .map(|c| {
            c.iter()
                .filter_map(|(k, v)| num(v).map(|n| (k.clone(), n)))
                .collect()
        })
        .unwrap_or_default();
    let candidates = preview["candidates"]
        .as_array()
        .map(|list| {
            list.iter()
                .map(|c| {
                    let reasons = c["reasons"]
                        .as_array()
                        .map(|r| {
                            let mut codes: Vec<String> = Vec::new();
                            for x in r {
                                // L3-17: an exemption reason in words, with the
                                // grid and the tag or pattern that kept it.
                                let exempt = crate::app::exemptions::reason_words(
                                    x["code"].as_str().unwrap_or_default(),
                                    x["member"].as_str(),
                                    x["detail"].as_str(),
                                );
                                // Codes in plain words, each once ("protection signal stale").
                                let code = exempt.unwrap_or_else(|| {
                                    opt(&x["code"]).unwrap_or_else(|| text(x)).replace('-', " ")
                                });
                                if !code.is_empty() && !codes.contains(&code) {
                                    codes.push(code);
                                }
                            }
                            codes.join(", ")
                        })
                        .unwrap_or_default();
                    let mut what = vec![text(&c["action"])];
                    if let Some(owner) = opt(&c["owner"]) {
                        what.push(format!("owner {owner}"));
                    }
                    if let Some(blocks) = num(&c["blocks"]) {
                        what.push(format!("{blocks} blocks"));
                    }
                    if !reasons.is_empty() {
                        what.push(reasons);
                    }
                    (text(&c["subjectId"]), what.join(" · "))
                })
                .collect()
        })
        .unwrap_or_default();
    let name = opt(&preview["policyName"]).or_else(|| opt(&preview["policyId"]));
    Some(Preview {
        policy: [
            name,
            num(&preview["policyRevision"]).map(|r| format!("revision {r}")),
        ]
        .into_iter()
        .flatten()
        .collect::<Vec<_>>()
        .join(" · "),
        age: num(&value["snapshotAgeMs"])
            .map(|ms| format!("snapshot {} old", age(ms)))
            .unwrap_or_default(),
        stale: value["snapshotStale"].as_bool().unwrap_or(false),
        counts,
        candidates,
    })
}

// ---------------------------------------------------------------- Holds

#[derive(Clone, Debug, PartialEq)]
pub struct Hold {
    pub id: String,
    pub grid: String,
    pub attempt: String,
    pub side: String,
    pub reason: String,
    pub detail: String,
    pub node: String,
    pub reported_ms: Option<u64>,
    pub open: bool,
    pub action: Option<String>,
    pub note: Option<String>,
    pub resolved_ms: Option<u64>,
    pub phase: String,
    pub revision: String,
    pub owner_node: String,
}

fn hold(h: &Value) -> Option<Hold> {
    Some(Hold {
        id: opt(&h["id"])?,
        grid: text(&h["logicalGrid"]),
        attempt: text(&h["attemptKey"]),
        side: text(&h["side"]),
        reason: text(&h["reason"]),
        detail: text(&h["detail"]),
        node: text(&h["reportedNode"]),
        reported_ms: num(&h["reportedAtUnixMs"]),
        open: h["status"] == "open",
        action: opt(&h["action"]),
        note: opt(&h["note"]),
        resolved_ms: num(&h["resolvedAtUnixMs"]),
        phase: text(&h["phase"]),
        revision: text(&h["revision"]),
        owner_node: text(&h["ownerNode"]),
    })
}

pub fn parse_holds(value: &Value) -> Option<Vec<Hold>> {
    Some(value["holds"].as_array()?.iter().filter_map(hold).collect())
}

/// Plain words for a hold reason.
pub fn hold_reason(reason: &str) -> &'static str {
    match reason {
        "dest-save-contradicted" => "The destination's save contradicts the transfer",
        "dest-save-uncertain" => "The destination could not prove its save",
        "source-save-contradicted" => "The source's save contradicts the transfer",
        "source-save-uncertain" => "The source could not prove its save",
        "structure-hash" | "builder-structure" => "The grid's structure did not match",
        "deserialize-blueprint" => "The grid could not be read back",
        "block-count" => "The block count did not match",
        "spawn-timeout" => "The grid did not appear in time",
        "member-missing" => "A connected grid was missing",
        "stage-refused" => "The destination refused to stage the grid",
        "activate-refused" => "The destination refused to activate the grid",
        "group-changed" => "The connected group changed during the transfer",
        "export-failed" => "The source could not export the grid",
        "offer-refused" => "The transfer offer was refused",
        _ => "Held for review",
    }
}

/// Abandon is only allowed before the grant.
pub fn abandon_allowed(phase: &str) -> bool {
    matches!(
        phase,
        "IntentRecorded" | "SourceFenced" | "DestinationStaged"
    )
}

pub fn resolve_request(action: &str, revision: &str, note: &str) -> Value {
    let mut body = json!({ "action": action, "expectedRevision": revision });
    let note = note.trim();
    if !note.is_empty() {
        body["note"] = json!(note.chars().take(512).collect::<String>());
    }
    body
}

impl Hold {
    pub fn title(&self) -> String {
        format!("{} · {} side", self.grid, self.side)
    }

    pub fn summary(&self, now: u64) -> String {
        let mut parts = vec![
            hold_reason(&self.reason).to_string(),
            format!(
                "reported by {} {}",
                self.node,
                ago_ms(self.reported_ms, now)
            ),
        ];
        if !self.phase.is_empty() {
            parts.push(format!("phase {}", self.phase));
        }
        if let Some(action) = &self.action {
            parts.push(format!(
                "resolved: {action} {}",
                ago_ms(self.resolved_ms, now)
            ));
        }
        parts.join(" · ")
    }
}

// ---------------------------------------------------------------- Admin

#[derive(Clone, Debug, PartialEq)]
pub struct Rank {
    pub name: String,
    pub base: String,
    pub builtin: bool,
    pub grants: Vec<String>,
    pub denies: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Default)]
pub struct Ranks {
    pub ranks: Vec<Rank>,
    pub assignments: Vec<(String, String)>,
}

fn strings(v: &Value) -> Vec<String> {
    v.as_array()
        .map(|a| a.iter().map(text).filter(|t| !t.is_empty()).collect())
        .unwrap_or_default()
}

/// `GET /v1/commands/ranks`. Accepts ranks as a list or a name-keyed map, and
/// assignments as a list of `{subject, rank}` or a subject-keyed map.
pub fn parse_ranks(value: &Value) -> Option<Ranks> {
    if !value.is_object() {
        return None;
    }
    let mut ranks = Vec::new();
    for (key, builtin) in [("builtin", true), ("custom", false), ("ranks", false)] {
        match &value[key] {
            Value::Array(list) => {
                for r in list {
                    let (name, r) = match r {
                        Value::String(name) => (name.clone(), &Value::Null),
                        _ => (text(&r["name"]), r),
                    };
                    if name.is_empty() || ranks.iter().any(|x: &Rank| x.name == name) {
                        continue;
                    }
                    let is_builtin = builtin
                        || r["builtin"].as_bool().unwrap_or(false)
                        || matches!(name.as_str(), "player" | "moderator" | "admin" | "owner");
                    ranks.push(Rank {
                        base: opt(&r["base"]).unwrap_or_else(|| name.clone()),
                        name,
                        builtin: is_builtin,
                        grants: strings(&r["grants"]),
                        denies: strings(&r["denies"]),
                    });
                }
            }
            Value::Object(map) => {
                for (name, r) in map {
                    if ranks.iter().any(|x: &Rank| &x.name == name) {
                        continue;
                    }
                    ranks.push(Rank {
                        name: name.clone(),
                        base: opt(&r["base"]).unwrap_or_else(|| name.clone()),
                        builtin: builtin || r["builtin"].as_bool().unwrap_or(false),
                        grants: strings(&r["grants"]),
                        denies: strings(&r["denies"]),
                    });
                }
            }
            _ => {}
        }
    }
    let assignments = match &value["assignments"] {
        Value::Array(list) => list
            .iter()
            .map(|a| (text(&a["subject"]), text(&a["rank"])))
            .filter(|(s, _)| !s.is_empty())
            .collect(),
        Value::Object(map) => map.iter().map(|(s, r)| (s.clone(), text(r))).collect(),
        _ => Vec::new(),
    };
    Some(Ranks { ranks, assignments })
}

#[derive(Clone, Debug, PartialEq)]
pub struct Ban {
    pub subject: String,
    pub reason: String,
    pub by: String,
    pub created_ms: Option<u64>,
    pub expires_ms: Option<u64>,
}

pub fn parse_bans(value: &Value) -> Option<Vec<Ban>> {
    let list = value["bans"].as_array().or_else(|| value.as_array())?;
    Some(
        list.iter()
            .filter_map(|b| {
                Some(Ban {
                    subject: opt(&b["subject"])?,
                    reason: text(&b["reason"]),
                    by: text(&b["bannedBy"]),
                    created_ms: num(&b["createdUnixMs"]),
                    expires_ms: num(&b["expiresUnixMs"]),
                })
            })
            .collect(),
    )
}

#[derive(Clone, Debug, PartialEq)]
pub struct AuditEntry {
    pub seq: u64,
    pub at_ms: Option<u64>,
    pub node: String,
    pub actor: String,
    pub command: String,
    pub target: String,
    pub decision: String,
    pub reason: String,
    pub outcome: String,
}

pub fn parse_audit(value: &Value) -> Option<(Vec<AuditEntry>, Option<u64>)> {
    let list = value["entries"].as_array()?;
    let entries = list
        .iter()
        .map(|e| AuditEntry {
            seq: num(&e["seq"]).unwrap_or(0),
            at_ms: num(&e["atUnixMs"]).or_else(|| num(&e["at_unix_ms"])),
            node: text(&e["node"]),
            actor: text(&e["actor"]),
            command: text(&e["command"]),
            target: opt(&e["target"]).unwrap_or_default(),
            decision: text(&e["decision"]),
            reason: text(&e["reason"]),
            outcome: text(&e["outcome"]),
        })
        .collect();
    Some((entries, num(&value["next"])))
}

/// A Steam ID: nonzero decimal u64 without leading zeros.
pub fn valid_steam_id(subject: &str) -> bool {
    !subject.is_empty()
        && !subject.starts_with('0')
        && subject.bytes().all(|b| b.is_ascii_digit())
        && subject.parse::<u64>().is_ok()
}

/// A subject that can hold a rank: a Steam ID or `console`.
pub fn valid_rank_subject(subject: &str) -> bool {
    subject == "console" || valid_steam_id(subject)
}

// ---------------------------------------------------------------- Updates

#[derive(Clone, Debug, PartialEq)]
pub struct Install {
    pub name: String,
    pub path: String,
    pub build: Option<String>,
    pub role: String,
    pub sealed: bool,
    pub canary: Option<(bool, String)>,
}

#[derive(Clone, Debug, PartialEq, Default)]
pub struct Updates {
    pub current: String,
    pub current_build: Option<String>,
    pub previous: Option<String>,
    pub previous_build: Option<String>,
    pub installs: Vec<Install>,
    pub roll_state: String,
    pub roll_detail: String,
    pub roll_nodes: Vec<(String, String, String)>,
}

pub fn parse_updates(value: &Value) -> Option<Updates> {
    let channel = &value["channel"];
    channel.as_object()?;
    let roll = &value["roll"];
    Some(Updates {
        current: text(&channel["current"]),
        current_build: opt(&channel["currentBuild"]),
        previous: opt(&channel["previous"]),
        previous_build: opt(&channel["previousBuild"]),
        installs: value["installs"]
            .as_array()
            .map(|list| {
                list.iter()
                    .map(|i| Install {
                        name: text(&i["name"]),
                        path: text(&i["path"]),
                        build: opt(&i["build"]),
                        role: text(&i["role"]),
                        sealed: i["sealed"].as_bool().unwrap_or(false),
                        canary: i["canary"].as_object().map(|c| {
                            (
                                c.get("result").and_then(Value::as_str) == Some("passed")
                                    && c.get("seal_unchanged").and_then(Value::as_bool)
                                        != Some(false),
                                c.get("detail").map(text).unwrap_or_default(),
                            )
                        }),
                    })
                    .collect()
            })
            .unwrap_or_default(),
        roll_state: opt(&roll["state"]).unwrap_or_else(|| "idle".into()),
        roll_detail: text(&roll["detail"]),
        roll_nodes: roll["nodes"]
            .as_array()
            .map(|n| {
                n.iter()
                    .map(|x| (text(&x["node"]), text(&x["result"]), text(&x["detail"])))
                    .collect()
            })
            .unwrap_or_default(),
    })
}

impl Install {
    /// Why Promote is not offered, or `None` when it is.
    pub fn promote_blocker(&self) -> Option<&'static str> {
        if self.role == "current" {
            Some("Already the current build.")
        } else if !self.sealed {
            Some("Not sealed. Seal it with heimdall-host update seal first.")
        } else {
            match &self.canary {
                None => Some("No canary run yet. Run heimdall-host update canary first."),
                Some((false, _)) => Some("Its canary did not pass."),
                Some((true, _)) => None,
            }
        }
    }

    pub fn canary_text(&self) -> String {
        match &self.canary {
            None => "No canary yet".into(),
            Some((true, _)) => "Canary passed".into(),
            Some((false, detail)) if detail.is_empty() => "Canary failed".into(),
            Some((false, detail)) => format!("Canary failed: {detail}"),
        }
    }

    pub fn role_tone(&self) -> i32 {
        match self.role.as_str() {
            "current" => 1,
            "rejected" => 3,
            "staged" => 2,
            _ => 0,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn backups_index_and_search_paths() {
        let v = json!({"by": "owner", "key": "steam:7656", "total": 2, "truncated": false, "archives": [
            {"archiveId": "j-1", "ownerKey": "steam:7656", "reason": "operator", "createdUnixMs": 1000,
             "verified": true, "removed": false, "retired": false, "names": ["Rover"]},
            {"archiveId": "cl-2", "subjectId": "group-9", "reason": "cleanup", "cleanupRunId": "job-x",
             "createdUnixMs": 2000, "verified": true, "removed": true, "names": []}]});
        let (list, truncated) = parse_archives(&v).unwrap();
        assert!(!truncated);
        assert_eq!(list[0].title(), "Rover");
        assert_eq!(list[1].title(), "cl-2");
        assert_eq!(list[1].status().0, "Verified · grid removed");
        assert!(
            list[0]
                .summary(61_000)
                .starts_with("1 min ago · owner steam:7656")
        );
        assert_eq!(
            FindBy::Owner.path("steam:7656 ").unwrap(),
            "/v1/backup/index?owner=steam:7656&limit=200"
        );
        assert_eq!(FindBy::All.path("").unwrap(), "/v1/backup/archives");
        assert!(FindBy::Subject.path(" ").is_err());
        assert_eq!(encode("a b&c"), "a%20b%26c");
        // The vault listing shape (L2-02) parses too.
        let vault = json!({"archives": [{"archiveId": "j-3", "owner": "id:1", "gridCount": 2,
            "blockCount": 40, "verified": false, "restores": 1}], "invalid": [], "truncated": true});
        let (list, truncated) = parse_archives(&vault).unwrap();
        assert!(truncated);
        assert_eq!(list[0].status(), ("Not verified".into(), 3));
        assert!(list[0].summary(0).contains("2 grids · 40 blocks"));
    }

    #[test]
    fn cleanup_requests_refuse_apply_without_archive_first() {
        let lax = json!({"id": "p", "kind": "grid-groups"});
        let strict = json!({"id": "p", "kind": "grid-groups", "archiveBeforeRemoval": true});
        let dry = cleanup_request("alpha", &lax, false, "10").unwrap();
        assert_eq!(dry["mode"], "dry-run");
        assert_eq!(dry["maxRemovals"], 10);
        assert!(
            cleanup_request("alpha", &lax, true, "10")
                .unwrap_err()
                .contains("only be dry run")
        );
        assert_eq!(
            cleanup_request("alpha", &strict, true, "5").unwrap()["mode"],
            "apply"
        );
        assert!(cleanup_request("alpha", &strict, true, "51").is_err());
        assert!(cleanup_request("", &strict, true, "5").is_err());
        assert!(cleanup_request("alpha", &Value::Null, false, "5").is_err());
        assert_eq!(
            policy_from_file(r#"{"policy": {"id": "x"}}"#).unwrap()["id"],
            "x"
        );
        assert_eq!(
            policy_from_file("\u{feff}{\"id\": \"y\"}").unwrap()["id"],
            "y"
        );
        assert!(policy_from_file("[1]").is_err());
    }

    #[test]
    fn cleanup_preview_summary() {
        let v = json!({"contract": "heimdall.cleanup.preview", "snapshotAgeMs": 4000, "snapshotStale": false,
            "preview": {"policyId": "p1", "policyRevision": 3, "policyName": "Abandoned grids",
                "counts": {"evaluated": 2, "matched": 1, "excluded": 0, "held": 1, "deferred": 0},
                "candidates": [{"subjectId": "group-1", "action": "archive-before-removal", "owner": "steam:1",
                    "blocks": 12, "reasons": [{"code": "idle-too-long"}, {"code": "idle-too-long"}]},
                    {"subjectId": "group-2", "action": "held", "reasons": [{"code": "signal-stale"}]}]}});
        let p = parse_preview(&v).unwrap();
        assert_eq!(p.policy, "Abandoned grids · revision 3");
        assert_eq!(p.age, "snapshot 4 s old");
        assert!(p.counts.contains(&("held".into(), 1)));
        assert_eq!(
            p.candidates[0],
            (
                "group-1".into(),
                "archive-before-removal · owner steam:1 · 12 blocks · idle too long".into()
            )
        );
        assert!(parse_preview(&json!({})).is_none());
        // L3-17: exemption reasons in words, with the grid and the pattern.
        let v = json!({"preview": {"candidates": [{"subjectId": "group-l", "action": "held",
            "reasons": [{"code": "exempt-grid-name", "member": "grid-l1",
                "detail": "name \"Trade Hub 2\" matches \"Trade Hub*\""}]}]}});
        assert_eq!(
            parse_preview(&v).unwrap().candidates[0].1,
            "held · kept by the name list: name \"Trade Hub 2\" matches \"Trade Hub*\" on grid-l1"
        );
    }

    #[test]
    fn jobs_parse_with_removals_linked_to_archives() {
        let v = json!({"jobs": [{"jobId": "job-1", "node": "alpha", "kind": "cleanup",
            "request": {"mode": "apply"}, "requestedBy": "operator", "state": "succeeded", "attempts": 1,
            "createdUnixMs": 0, "planSubjects": ["group-1", "group-2"], "outcome": "cleaned",
            "result": {"archives": ["cl-1"], "removed": [{"subjectId": "group-1", "archiveId": "cl-1"}]}},
            {"jobId": "job-2", "node": "beta", "kind": "capture", "state": "queued", "attempts": 0}]});
        let jobs = parse_jobs(&v).unwrap();
        assert_eq!(jobs[0].title(), "Cleanup apply on alpha");
        assert_eq!(
            jobs[0].removed,
            [("group-1".to_string(), "cl-1".to_string())]
        );
        assert!(jobs[0].detail(0).contains("1 removed · 2 planned"));
        assert!(!jobs[0].cancellable() && jobs[1].cancellable());
        assert_eq!(jobs[1].title(), "Backup on beta");
        assert_eq!(job_tone("failed"), 3);
        assert_eq!(
            restore_request("a", "j-1", "original")["placement"],
            "original"
        );
    }

    #[test]
    fn holds_parse_and_abandon_only_before_the_grant() {
        let v = json!({"schema": "heimdall.transfer-holds.v1", "holds": [{"id": "h1", "logicalGrid": "g-1",
            "attemptKey": "k", "side": "destination", "reason": "dest-save-uncertain", "detail": "no END line",
            "reportedNode": "beta", "reportedAtUnixMs": 0, "status": "open", "phase": "DestinationStaged",
            "revision": "42", "ownerNode": "alpha"}]});
        let holds = parse_holds(&v).unwrap();
        assert!(holds[0].open);
        assert_eq!(holds[0].revision, "42");
        assert!(
            holds[0]
                .summary(0)
                .starts_with("The destination could not prove its save")
        );
        assert!(abandon_allowed("SourceFenced") && !abandon_allowed("Granted"));
        let body = resolve_request("retry", "42", "  checked the log ");
        assert_eq!(
            body,
            json!({"action": "retry", "expectedRevision": "42", "note": "checked the log"})
        );
        assert!(resolve_request("release", "1", "").get("note").is_none());
    }

    #[test]
    fn admin_ranks_bans_audit_and_subjects() {
        let v = json!({"builtin": ["player", "moderator", "admin", "owner"],
            "custom": [{"name": "vip", "base": "player", "grants": ["tp"], "denies": []}],
            "assignments": [{"subject": "console", "rank": "lab-console"}], "default": "player"});
        let r = parse_ranks(&v).unwrap();
        assert_eq!(r.ranks.len(), 5);
        assert!(r.ranks[0].builtin && !r.ranks[4].builtin);
        assert_eq!(r.ranks[4].grants, ["tp"]);
        assert_eq!(r.assignments, [("console".into(), "lab-console".into())]);
        let mapped = json!({"ranks": {"vip": {"base": "player"}}, "assignments": {"76561": "vip"}});
        let r = parse_ranks(&mapped).unwrap();
        assert_eq!(r.ranks[0].name, "vip");
        assert_eq!(r.assignments, [("76561".into(), "vip".into())]);
        let bans = parse_bans(
            &json!({"bans": [{"subject": "76561", "reason": "grief", "bannedBy": "operator"}]}),
        )
        .unwrap();
        assert_eq!(bans[0].reason, "grief");
        let (audit, next) = parse_audit(
            &json!({"entries": [{"seq": 7, "actor": "console", "command": "save",
            "decision": "allowed", "reason": "granted", "outcome": "succeeded"}], "next": 8}),
        )
        .unwrap();
        assert_eq!((audit[0].seq, next), (7, Some(8)));
        assert!(
            valid_steam_id("76561198000000000") && !valid_steam_id("0123") && !valid_steam_id("x")
        );
        assert!(valid_rank_subject("console") && !valid_rank_subject("scheduler"));
    }

    #[test]
    fn updates_channel_and_promote_rules() {
        let v = json!({"schema": "heimdall.update-channel.v1",
            "channel": {"current": "C:\\i\\a", "currentBuild": "100", "previous": null, "previousBuild": null, "rejected": []},
            "installs": [
                {"name": "a", "path": "C:\\i\\a", "build": "100", "role": "current", "sealed": true, "canary": null},
                {"name": "b", "path": "C:\\i\\b", "build": "101", "role": "staged", "sealed": true,
                 "canary": {"result": "passed", "detail": "ok", "seal_unchanged": true}},
                {"name": "c", "path": "C:\\i\\c", "build": "102", "role": "staged", "sealed": false, "canary": null},
                {"name": "d", "path": "C:\\i\\d", "build": "103", "role": "staged", "sealed": true,
                 "canary": {"result": "failed", "detail": "sim clock did not advance"}}],
            "roll": {"state": "idle", "nodes": []}});
        let u = parse_updates(&v).unwrap();
        assert_eq!(u.current_build.as_deref(), Some("100"));
        assert!(u.previous.is_none());
        assert_eq!(
            u.installs[0].promote_blocker(),
            Some("Already the current build.")
        );
        assert_eq!(u.installs[1].promote_blocker(), None);
        assert!(
            u.installs[2]
                .promote_blocker()
                .unwrap()
                .starts_with("Not sealed")
        );
        assert_eq!(
            u.installs[3].canary_text(),
            "Canary failed: sim clock did not advance"
        );
        assert_eq!(u.roll_state, "idle");
        assert!(parse_updates(&json!({"error": "x"})).is_none());
    }
}
