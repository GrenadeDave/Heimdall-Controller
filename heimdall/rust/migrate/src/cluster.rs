//! "Create cluster from this world" (L6-03): the whole migration, end to end,
//! for an owner who never opens a terminal.
//!
//! The desktop app (Universe editor) and `heimdall-migrate create-cluster`
//! call the same functions. Every call here blocks, so the app runs them on a
//! worker thread and shows the [`Progress`] it receives.
//!
//! 1. [`Target::discover`] reads Heimdall's data folder (`heimdall.json`,
//!    `supervisor.toml`, each server's spec and config, the supervisor's
//!    `status.json`). A plan's sector owners must be these server names.
//! 2. [`preview`] is the split dry run, per server, with every reason the
//!    split cannot run yet ([`Preview::blockers`]).
//! 3. [`decide`] and [`map_owner`] edit the plan (straddler decisions, plan
//!    node → server).
//! 4. [`create`] runs the archive-first split. Each server's current world
//!    is moved aside, not deleted. The original world is only read, and its
//!    SHA-256 manifest is checked at the end. Keen boots with Heimdall Backup's
//!    command file, as in `verification/Test-MigrateLive.ps1`; the supervisor
//!    can't do this, since it strips `HEIMDALL_*` from its servers. The
//!    servers must be stopped. Every step is written to a journal first.
//! 5. [`undo`] puts every server's previous world and the previous sector
//!    plan back, and removes the factions the migration created.

use crate::characters::strip_characters;
use crate::departed::{self, DepartedEdit};
use crate::lab::{self, CensusGroup, Check, NodeShare, Stage};
use crate::manifest::{Manifest, manifest, verify_manifest};
use crate::plan::load_plan_text;
use crate::recount::recount;
use crate::registry::{http, run_seed, seed_plan};
use crate::split::{Decision, SplitReport, set_decision, split_with};
use crate::{Grouping, SaveWorld, group_grids, read_save};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

pub const JOURNAL_SCHEMA: &str = "heimdall.migration.v1";
const CFG: &str = "SpaceEngineers-Dedicated.cfg";
const BACKUP_DLL: &str = "Heimdall.Native.Backup.dll";
const SHARED_DLL: &str = "Heimdall.Native.Shared.dll";
/// A cold boot of a many-planet world can take several minutes.
/// A boot may take this long, plus [`BOOT_PER_STEP`] for each backup step
/// (a large world has thousands of grids to archive).
const BOOT_TIMEOUT: Duration = Duration::from_secs(900);
const BOOT_PER_STEP: Duration = Duration::from_secs(2);

/// "45 s", "4 min 05 s", "1 h 02 min".
pub fn duration_text(d: Duration) -> String {
    let s = d.as_secs();
    if s < 60 {
        format!("{s} s")
    } else if s < 3600 {
        format!("{} min {:02} s", s / 60, s % 60)
    } else {
        format!("{} h {:02} min", s / 3600, (s % 3600) / 60)
    }
}
const RUNNING: [&str; 5] = ["started", "loading", "ready", "saving", "stopping"];

// ------------------------------------------------------------------ target

/// One server the supervisor manages.
#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Server {
    pub node: String,
    pub instance_dir: PathBuf,
    /// `<instance>\Saves\<world>`: the folder Start loads.
    pub world_dir: PathBuf,
    /// Its Backup vault and receipts (`<instance>\heimdall\backups` unless
    /// `backup_dir` is set in `supervisor.toml`).
    pub backup_dir: PathBuf,
    pub steam_port: u16,
    /// The supervisor's last known state (`status.json`), if any.
    pub state: Option<String>,
}

impl Server {
    pub fn running(&self) -> bool {
        self.state
            .as_deref()
            .is_some_and(|state| RUNNING.contains(&state))
            || crate::ports::udp_port_in_use(self.steam_port)
    }
}

/// Heimdall's data folder, as `Start-Heimdall.ps1` lays it out.
#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Target {
    pub data_root: PathBuf,
    pub dedicated_server: PathBuf,
    /// The Controller, `127.0.0.1:<port>`.
    pub controller: String,
    pub token_file: PathBuf,
    pub plugin_dir: PathBuf,
    /// `data\sector-plan.json`: the map the Controller loads when Heimdall starts.
    pub sector_plan: PathBuf,
    pub servers: Vec<Server>,
}

fn resolve(base: &Path, text: &str) -> PathBuf {
    let path = PathBuf::from(text);
    if path.is_absolute() {
        path
    } else {
        base.join(path)
    }
}

fn read_text(path: &Path) -> Result<String, String> {
    let bytes = fs::read(path).map_err(|e| format!("Could not read {}: {e}", path.display()))?;
    let text = String::from_utf8_lossy(&bytes);
    Ok(text.trim_start_matches('\u{feff}').to_string())
}

fn xml_value(text: &str, tag: &str) -> Option<String> {
    let start = text.find(&format!("<{tag}>"))? + tag.len() + 2;
    let end = text[start..].find(&format!("</{tag}>"))? + start;
    Some(text[start..end].trim().to_string())
}

impl Target {
    /// Reads Heimdall's data folder (the one holding `heimdall.json`).
    pub fn discover(data_root: &Path) -> Result<Self, String> {
        let settings: Value = serde_json::from_str(&read_text(&data_root.join("heimdall.json"))?)
            .map_err(|e| format!("heimdall.json is not valid JSON: {e}"))?;
        let dedicated_server = settings
            .get("dedicatedServer")
            .and_then(Value::as_str)
            .map(PathBuf::from)
            .ok_or("heimdall.json has no dedicatedServer")?;
        let controller_port = settings
            .get("controllerPort")
            .and_then(Value::as_u64)
            .ok_or("heimdall.json has no controllerPort")?;
        let supervisor: toml::Value =
            toml::from_str(&read_text(&data_root.join("supervisor.toml"))?)
                .map_err(|e| format!("supervisor.toml: {e}"))?;
        let plugin_dir = supervisor
            .get("plugin_dir")
            .and_then(toml::Value::as_str)
            .map(|p| resolve(data_root, p))
            .ok_or("supervisor.toml has no plugin_dir")?;
        let state_dir = resolve(
            data_root,
            supervisor
                .get("state_dir")
                .and_then(toml::Value::as_str)
                .unwrap_or("state/supervisor"),
        );
        let states: BTreeMap<String, String> = read_text(&state_dir.join("status.json"))
            .ok()
            .and_then(|text| serde_json::from_str::<Value>(&text).ok())
            .and_then(|value| value.as_array().cloned())
            .unwrap_or_default()
            .iter()
            .filter_map(|row| {
                Some((
                    row.get("node")?.as_str()?.to_string(),
                    row.get("state")?.as_str()?.to_string(),
                ))
            })
            .collect();
        let mut servers = Vec::new();
        for instance in supervisor
            .get("instance")
            .and_then(toml::Value::as_array)
            .into_iter()
            .flatten()
        {
            let spec_path = resolve(
                data_root,
                instance
                    .get("spec")
                    .and_then(toml::Value::as_str)
                    .ok_or("an [[instance]] in supervisor.toml has no spec")?,
            );
            let spec: toml::Value = toml::from_str(&read_text(&spec_path)?)
                .map_err(|e| format!("{}: {e}", spec_path.display()))?;
            let spec_dir = spec_path.parent().unwrap_or(data_root);
            let field = |name: &str| {
                spec.get(name)
                    .and_then(toml::Value::as_str)
                    .map(str::to_string)
                    .ok_or(format!("{} has no {name}", spec_path.display()))
            };
            let node = field("node_id")?;
            let instance_dir = resolve(spec_dir, &field("instance")?);
            let world_dir = instance_dir.join(field("world")?);
            let cfg = read_text(&instance_dir.join(CFG))?;
            let backup_dir = instance
                .get("backup_dir")
                .and_then(toml::Value::as_str)
                .map(|p| resolve(data_root, p))
                .unwrap_or_else(|| instance_dir.join("heimdall").join("backups"));
            servers.push(Server {
                state: states.get(&node).cloned(),
                node,
                instance_dir,
                world_dir,
                backup_dir,
                steam_port: xml_value(&cfg, "SteamPort")
                    .and_then(|p| p.parse().ok())
                    .unwrap_or(0),
            });
        }
        if servers.is_empty() {
            return Err("supervisor.toml lists no servers.".into());
        }
        Ok(Self {
            data_root: data_root.to_path_buf(),
            dedicated_server,
            controller: format!("127.0.0.1:{controller_port}"),
            token_file: data_root.join("operator.token"),
            plugin_dir,
            sector_plan: data_root.join("sector-plan.json"),
            servers,
        })
    }

    pub fn server(&self, node: &str) -> Option<&Server> {
        self.servers.iter().find(|s| s.node == node)
    }

    fn token(&self) -> Result<String, String> {
        Ok(read_text(&self.token_file)?.trim().to_string())
    }

    fn controller_up(&self) -> bool {
        self.token()
            .ok()
            .and_then(|token| http(&self.controller, &token, "GET", "/health", None).ok())
            .is_some_and(|reply| reply.status == 200)
    }

    fn migrations(&self) -> PathBuf {
        self.data_root.join("migrations")
    }
}

// ------------------------------------------------------------------ source

/// The imported world, read once (a large save takes seconds to read).
pub struct Source {
    pub path: PathBuf,
    pub world: SaveWorld,
    pub grouping: Grouping,
}

impl Source {
    pub fn read(path: &Path) -> Result<Self, String> {
        let world = read_save(path).map_err(|e| e.message)?;
        let grouping = group_grids(&world);
        Ok(Self {
            path: path.to_path_buf(),
            world,
            grouping,
        })
    }
}

// ----------------------------------------------------------------- preview

#[derive(Clone, Debug, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PlanNode {
    /// The owner name in the plan; to run, it must be a server's name.
    pub node: String,
    pub is_server: bool,
    pub sectors: Vec<String>,
    pub groups: usize,
    pub grids: usize,
    pub blocks: u64,
    pub characters: usize,
}

#[derive(Clone, Debug, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct StraddlerRow {
    pub key: String,
    pub name: String,
    pub blocks: u64,
    /// The sector its anchor falls in (the default if you assign it there).
    pub assigned_sector: String,
    pub crosses: Vec<String>,
    /// "assign <sector>" or "general"; `None` while undecided.
    pub decision: Option<String>,
}

#[derive(Clone, Debug, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ServerRow {
    pub node: String,
    pub state: String,
    pub running: bool,
}

#[derive(Clone, Debug, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Preview {
    pub plan_nodes: Vec<PlanNode>,
    pub servers: Vec<ServerRow>,
    pub straddlers: Vec<StraddlerRow>,
    /// Sector IDs a straddler can be assigned to.
    pub sectors: Vec<String>,
    pub balanced: bool,
    /// One line: "BALANCED: 7 grids in 7 groups, 6322 blocks" or why not.
    pub summary: String,
    /// Every reason Create can't run yet, in plain words. Empty = ready.
    pub blockers: Vec<String>,
    pub ready: bool,
}

/// The split preview of `plan` for this world and these servers. `target`
/// is `None` when the app isn't connected to a Heimdall data folder.
pub fn preview(target: Option<&Target>, source: &Source, plan: &Value) -> Preview {
    let mut out = Preview::default();
    let loaded = match load_plan_text(&plan.to_string()) {
        Ok(loaded) => loaded,
        Err(errors) => {
            out.blockers
                .push(format!("The plan has errors: {}", errors.join("; ")));
            out.summary = "The plan does not compile.".into();
            return out;
        }
    };
    let report = split_with(
        &source.world,
        &source.grouping,
        &loaded.map,
        &loaded.decisions,
    );
    fill_preview(&mut out, target, source, &report);
    out
}

fn fill_preview(out: &mut Preview, target: Option<&Target>, source: &Source, report: &SplitReport) {
    let servers: BTreeSet<&str> = target
        .map(|t| t.servers.iter().map(|s| s.node.as_str()).collect())
        .unwrap_or_default();
    let mut nodes: BTreeMap<String, PlanNode> = BTreeMap::new();
    for share in &report.sectors {
        let row = nodes
            .entry(share.owner.clone())
            .or_insert_with(|| PlanNode {
                node: share.owner.clone(),
                is_server: servers.contains(share.owner.as_str()),
                ..PlanNode::default()
            });
        row.sectors.push(share.sector_id.clone());
        row.groups += share.groups.len();
        row.grids += share.grid_count as usize;
        row.blocks += share.blocks;
        row.characters += share.characters.len();
        if !out.sectors.contains(&share.sector_id) && !share.general {
            out.sectors.push(share.sector_id.clone());
        }
    }
    out.plan_nodes = nodes.into_values().collect();
    out.straddlers = report
        .straddlers
        .iter()
        .map(|s| StraddlerRow {
            key: s.key.to_string(),
            name: s
                .names
                .first()
                .cloned()
                .unwrap_or_else(|| s.key.to_string()),
            blocks: s.blocks,
            assigned_sector: s.assigned_sector.clone(),
            crosses: s.crosses.clone(),
            decision: s.decision.clone(),
        })
        .collect();
    let r = &report.reconciliation;
    out.balanced = r.balanced;
    out.summary = if r.balanced {
        format!(
            "BALANCED: every grid goes to exactly one server ({} grids in {} groups, {} blocks).",
            r.source_grids, r.source_groups, r.source_blocks
        )
    } else {
        format!(
            "NOT BALANCED: {} of {} grids assigned, {} assigned twice, {} never assigned.",
            r.assigned_grids,
            r.source_grids,
            r.assigned_more_than_once.len(),
            r.never_assigned.len()
        )
    };
    if !r.balanced {
        out.blockers.push(
            "The split does not balance: some grids would be lost or duplicated. Check the sectors, or add a General Sector.".into(),
        );
    }
    if !report.undecided_straddlers.is_empty() {
        out.blockers.push(format!(
            "{} grid(s) on a sector boundary not decided yet: for each, choose a sector or Keep in General.",
            report.undecided_straddlers.len()
        ));
    }
    out.blockers
        .extend(report.invalid_decisions.iter().cloned());
    match target {
        None => out.blockers.push(
            "The app isn't connected to Heimdall's data folder. Start the app with Start-Heimdall.ps1.".into(),
        ),
        Some(target) => {
            out.servers = target
                .servers
                .iter()
                .map(|s| ServerRow {
                    node: s.node.clone(),
                    state: s.state.clone().unwrap_or_else(|| "unknown".into()),
                    running: s.running(),
                })
                .collect();
            let names: Vec<&str> = servers.iter().copied().collect();
            for node in out.plan_nodes.iter().filter(|n| !n.is_server) {
                out.blockers.push(format!(
                    "\"{}\" is not one of your servers ({}). Choose which server runs its sectors.",
                    node.node,
                    names.join(", ")
                ));
            }
            for node in out.plan_nodes.iter().filter(|n| n.is_server) {
                if target.server(&node.node).is_some_and(Server::running) {
                    out.blockers.push(format!(
                        "Server {} is running. Stop it on the Servers page first.",
                        node.node
                    ));
                }
            }
            let source = fs::canonicalize(&source.path).unwrap_or_else(|_| source.path.clone());
            for server in &target.servers {
                let world = fs::canonicalize(&server.world_dir)
                    .unwrap_or_else(|_| server.world_dir.clone());
                if source.starts_with(&world) || world.starts_with(&source) {
                    out.blockers.push(format!(
                        "The imported world is server {}'s own world. Import a copy kept outside Heimdall's data folder.",
                        server.node
                    ));
                }
            }
            if !target.controller_up() {
                out.blockers.push(
                    "Heimdall's Controller isn't answering. Start Heimdall (Start-Heimdall.ps1), then stop the servers.".into(),
                );
            }
            if let Some(active) = active_lock(target) {
                out.blockers.push(format!(
                    "Another migration ({active}) is running or was interrupted. Undo it first."
                ));
            } else if let Some(last) = last_migration(target) {
                // A second run would set the split worlds aside as "previous".
                out.blockers.push(format!(
                    "Your servers already hold migration {} ({}). Undo it first to run a new one.",
                    last.id, last.state
                ));
            }
        }
    }
    out.ready = out.blockers.is_empty();
}

/// Records a straddler decision in the plan (`migration.straddlers`).
pub fn decide(plan: &mut Value, key: &str, decision: &Decision) -> Result<(), String> {
    let key: i64 = key
        .parse()
        .map_err(|_| format!("{key} is not a group key"))?;
    if let Decision::Assign(sector) = decision {
        let loaded = load_plan_text(&plan.to_string()).map_err(|e| e.join("; "))?;
        if loaded.map.sector(sector).is_none() {
            return Err(format!("{sector} is not a sector of this plan"));
        }
    }
    set_decision(plan, key, decision);
    Ok(())
}

/// Renames a plan node (sector owner, General Sector owner, host node) to a
/// server's name.
pub fn map_owner(plan: &mut Value, from: &str, to: &str) -> usize {
    let mut changed = 0;
    let mut swap = |slot: Option<&mut Value>| {
        if let Some(value) = slot
            && value.as_str() == Some(from)
        {
            *value = Value::String(to.to_string());
            changed += 1;
        }
    };
    if let Some(sectors) = plan
        .pointer_mut("/universe/sectors")
        .and_then(Value::as_array_mut)
    {
        for sector in sectors {
            swap(sector.get_mut("owner"));
        }
    }
    swap(plan.pointer_mut("/universe/generalSector/owner"));
    swap(plan.pointer_mut("/host/nodeId"));
    changed
}

// ----------------------------------------------------------------- journal

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NodeJournal {
    pub node: String,
    pub world_dir: PathBuf,
    /// Where the server's previous world was moved (undo moves it back).
    pub previous: Option<PathBuf>,
    pub kept_groups: usize,
    pub removed_groups: usize,
    pub recount_ok: Option<bool>,
    /// What this migration wrote to the server's `departed.json` (Undo
    /// takes it out again).
    #[serde(default)]
    pub departed: Option<DepartedEdit>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StepRecord {
    pub at_unix: u64,
    pub step: String,
    pub ok: bool,
    pub detail: String,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Journal {
    pub schema: String,
    pub id: String,
    pub created_unix: u64,
    pub original: PathBuf,
    /// running → ready | failed → undone
    pub state: String,
    pub nodes: Vec<NodeJournal>,
    /// The previous `data\sector-plan.json`, kept here for undo.
    pub sector_plan_before: Option<PathBuf>,
    pub sector_plan_written: bool,
    /// Registry faction IDs this migration created (not replayed).
    pub created_factions: Vec<String>,
    pub identities_seeded: usize,
    pub steps: Vec<StepRecord>,
    pub error: Option<String>,
}

fn now_unix() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// "30 Nov 2026, 08:41 UTC", for the owner.
pub fn when_text(unix: u64) -> String {
    let t = stamp(unix);
    const MONTHS: [&str; 12] = [
        "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
    ];
    let month: usize = t[4..6].parse().unwrap_or(1);
    let day: u32 = t[6..8].parse().unwrap_or(1);
    format!(
        "{day} {} {}, {}:{} UTC",
        MONTHS[month.clamp(1, 12) - 1],
        &t[0..4],
        &t[9..11],
        &t[11..13]
    )
}

/// `YYYYMMDD-HHMMSS` (UTC).
fn stamp(unix: u64) -> String {
    let days = (unix / 86_400) as i64;
    let secs = unix % 86_400;
    // Civil date from days since 1970-01-01 (Howard Hinnant's algorithm).
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    format!(
        "{year:04}{month:02}{day:02}-{:02}{:02}{:02}",
        secs / 3600,
        secs % 3600 / 60,
        secs % 60
    )
}

fn write_atomic(path: &Path, text: &str) -> Result<(), String> {
    let tmp = path.with_extension("tmp");
    fs::write(&tmp, text).map_err(|e| format!("Could not write {}: {e}", tmp.display()))?;
    fs::rename(&tmp, path).map_err(|e| format!("Could not replace {}: {e}", path.display()))
}

impl Journal {
    fn save(&self, dir: &Path) -> Result<(), String> {
        let text = serde_json::to_string_pretty(self).map_err(|e| e.to_string())?;
        write_atomic(&dir.join("journal.json"), &text)
    }

    fn record(&mut self, dir: &Path, step: &str, ok: bool, detail: impl Into<String>) {
        self.steps.push(StepRecord {
            at_unix: now_unix(),
            step: step.into(),
            ok,
            detail: detail.into(),
        });
        let _ = self.save(dir);
    }
}

fn lock_path(target: &Target) -> PathBuf {
    target.migrations().join("active.lock")
}

/// The ID in the active lock, if a migration holds it.
fn active_lock(target: &Target) -> Option<String> {
    read_text(&lock_path(target))
        .ok()
        .map(|text| text.trim().to_string())
        .filter(|id| !id.is_empty())
}

struct Lock(PathBuf);

impl Lock {
    fn take(target: &Target, id: &str) -> Result<Self, String> {
        fs::create_dir_all(target.migrations()).map_err(|e| e.to_string())?;
        let path = lock_path(target);
        let mut file = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&path)
            .map_err(|_| {
                format!(
                    "Another migration ({}) is running or was interrupted.",
                    active_lock(target).unwrap_or_default()
                )
            })?;
        std::io::Write::write_all(&mut file, id.as_bytes()).map_err(|e| e.to_string())?;
        Ok(Self(path))
    }
}

impl Drop for Lock {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}

/// A migration that can still be undone, newest first.
#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Summary {
    pub id: String,
    pub state: String,
    pub created_unix: u64,
    pub nodes: Vec<String>,
    pub error: Option<String>,
}

pub fn last_migration(target: &Target) -> Option<Summary> {
    let mut journals: Vec<Journal> = fs::read_dir(target.migrations())
        .ok()?
        .flatten()
        .filter_map(|entry| read_text(&entry.path().join("journal.json")).ok())
        .filter_map(|text| serde_json::from_str::<Journal>(&text).ok())
        .filter(|j| j.state != "undone")
        .collect();
    journals.sort_by_key(|j| j.created_unix);
    let last = journals.pop()?;
    Some(Summary {
        id: last.id,
        state: last.state,
        created_unix: last.created_unix,
        nodes: last.nodes.iter().map(|n| n.node.clone()).collect(),
        error: last.error,
    })
}

// ---------------------------------------------------------------- progress

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Progress {
    pub step: u32,
    pub of: u32,
    pub node: Option<String>,
    pub text: String,
}

impl Progress {
    /// "Step 4 of 11 · alpha · removing 5 groups (archive first)"
    pub fn line(&self) -> String {
        match &self.node {
            Some(node) => format!("Step {} of {} · {node} · {}", self.step, self.of, self.text),
            None => format!("Step {} of {} · {}", self.step, self.of, self.text),
        }
    }
}

struct Reporter<'a> {
    step: u32,
    of: u32,
    sink: &'a mut dyn FnMut(Progress),
}

impl Reporter<'_> {
    fn next(&mut self, node: Option<&str>, text: impl Into<String>) {
        self.step = (self.step + 1).min(self.of);
        self.same(node, text);
    }

    fn same(&mut self, node: Option<&str>, text: impl Into<String>) {
        (self.sink)(Progress {
            step: self.step,
            of: self.of,
            node: node.map(str::to_string),
            text: text.into(),
        });
    }
}

// ------------------------------------------------------------------ create

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Outcome {
    pub id: String,
    pub folder: PathBuf,
    pub nodes: Vec<NodeJournal>,
    pub identities_seeded: usize,
    pub factions_created: usize,
    /// What to do next, in plain words.
    pub next: String,
}

/// A failed migration: what went wrong, and where its journal is. Nothing
/// is lost: [`undo`] puts every server back.
#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Failure {
    pub id: Option<String>,
    pub message: String,
}

impl std::fmt::Display for Failure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

struct Run<'a> {
    target: &'a Target,
    source: &'a Source,
    dir: PathBuf,
    tag: String,
    journal: Journal,
    exe: PathBuf,
    plugin_dll: PathBuf,
    profile: PathBuf,
}

/// Runs the whole migration. Blocks for minutes: call it from a worker
/// thread. `plan` must be ready ([`preview`] with no blockers).
pub fn create(
    target: &Target,
    source: &Source,
    plan: &Value,
    progress: &mut dyn FnMut(Progress),
) -> Result<Outcome, Failure> {
    let fail = |message: String| Failure { id: None, message };
    let check = preview(Some(target), source, plan);
    if !check.ready {
        return Err(fail(format!(
            "Not ready to create the cluster: {}",
            check.blockers.join(" ")
        )));
    }
    let loaded = load_plan_text(&plan.to_string()).map_err(|e| fail(e.join("; ")))?;
    let report = lab::ready_split(&source.world, &loaded.map, &loaded.decisions).map_err(fail)?;
    let nodes = lab::nodes(&report);
    let created = now_unix();
    let id = stamp(created);
    let lock = Lock::take(target, &id).map_err(fail)?;
    let dir = target.migrations().join(&id);
    fs::create_dir_all(dir.join("boots")).map_err(|e| fail(e.to_string()))?;
    let n = nodes.len() as u32;
    let mut reporter = Reporter {
        step: 0,
        // freeze, runtime, copy×n, boot1×n, check, boot2×n, boot3×n, departed,
        // registry, map, finish
        of: 6 + 4 * n + 1,
        sink: progress,
    };
    let mut run = Run {
        target,
        source,
        tag: id.replace('-', "")[2..].chars().take(12).collect(),
        journal: Journal {
            schema: JOURNAL_SCHEMA.into(),
            id: id.clone(),
            created_unix: created,
            original: source.path.clone(),
            state: "running".into(),
            ..Journal::default()
        },
        exe: dir
            .join("runtime")
            .join("DedicatedServer64")
            .join("SpaceEngineersDedicated.exe"),
        plugin_dll: dir
            .join("runtime")
            .join("DedicatedServer64")
            .join("Plugins")
            .join("HeimdallMigrate")
            .join(BACKUP_DLL),
        profile: dir.join("profile"),
        dir,
    };
    let _ = fs::write(
        run.dir.join("plan.json"),
        serde_json::to_string_pretty(plan).unwrap_or_default(),
    );
    let result = run.execute(&report, &loaded, &nodes, &mut reporter);
    run.cleanup_runtime();
    let outcome = match result {
        Ok(()) => {
            run.journal.state = "ready".into();
            let _ = run.journal.save(&run.dir);
            reporter.next(None, "Done. Restart Heimdall, then start your servers.");
            Ok(Outcome {
                id: id.clone(),
                folder: run.dir.clone(),
                nodes: run.journal.nodes.clone(),
                identities_seeded: run.journal.identities_seeded,
                factions_created: run.journal.created_factions.len(),
                next: "Your servers hold the split world. Restart Heimdall (Stop-Heimdall.ps1, then Start-Heimdall.ps1) so the Controller loads the new sector map, then press Start on each server. Undo puts everything back.".into(),
            })
        }
        Err(message) => {
            run.journal.state = "failed".into();
            run.journal.error = Some(message.clone());
            let _ = run.journal.save(&run.dir);
            Err(Failure {
                id: Some(id.clone()),
                message: format!(
                    "{message} Nothing is lost: your original world is untouched, and Undo puts every server back as it was."
                ),
            })
        }
    };
    drop(lock);
    outcome
}

/// One check boot of a stopped server's current world with Backup's
/// command-file ops (`commands`), in a private runtime under
/// `data\migrations\probes\<stamp>`; returns the receipt. For live checks
/// such as "a player restore of a departed grid is refused". Nothing is
/// saved unless `commands` says so. Blocks for minutes.
pub fn probe(
    target: &Target,
    node: &str,
    commands: Vec<Value>,
    progress: &mut dyn FnMut(Progress),
) -> Result<Value, String> {
    let server = target
        .server(node)
        .ok_or(format!("{node} is not one of your servers"))?
        .clone();
    if server.running() {
        return Err(format!("Server {node} is running; stop it first."));
    }
    let source = Source {
        path: server.world_dir.clone(),
        world: SaveWorld::default(),
        grouping: Grouping::default(),
    };
    let created = now_unix();
    let id = format!("probe-{}", stamp(created));
    let lock = Lock::take(target, &id)?;
    let dir = target.migrations().join("probes").join(&id);
    fs::create_dir_all(dir.join("boots")).map_err(|e| e.to_string())?;
    let mut reporter = Reporter {
        step: 0,
        of: 2,
        sink: progress,
    };
    let mut run = Run {
        target,
        source: &source,
        tag: String::new(),
        journal: Journal {
            schema: JOURNAL_SCHEMA.into(),
            id: id.clone(),
            created_unix: created,
            original: server.world_dir.clone(),
            state: "probe".into(),
            ..Journal::default()
        },
        exe: dir
            .join("runtime")
            .join("DedicatedServer64")
            .join("SpaceEngineersDedicated.exe"),
        plugin_dll: dir
            .join("runtime")
            .join("DedicatedServer64")
            .join("Plugins")
            .join("HeimdallMigrate")
            .join(BACKUP_DLL),
        profile: dir.join("profile"),
        dir,
    };
    reporter.next(None, "Preparing a private copy of the dedicated server");
    let result = run.stage_runtime().and_then(|()| {
        reporter.next(Some(node), "Loading the world");
        run.boot_with(node, commands, "probe", &mut reporter)
    });
    run.cleanup_runtime();
    drop(lock);
    result
}

fn copy_dir(from: &Path, to: &Path) -> Result<u64, String> {
    fs::create_dir_all(to).map_err(|e| format!("{}: {e}", to.display()))?;
    let mut bytes = 0;
    for entry in fs::read_dir(from).map_err(|e| format!("{}: {e}", from.display()))? {
        let entry = entry.map_err(|e| e.to_string())?;
        let kind = entry.file_type().map_err(|e| e.to_string())?;
        let dest = to.join(entry.file_name());
        if kind.is_symlink() {
            continue;
        } else if kind.is_dir() {
            bytes += copy_dir(&entry.path(), &dest)?;
        } else {
            bytes += fs::copy(entry.path(), &dest)
                .map_err(|e| format!("copy {}: {e}", entry.path().display()))?;
        }
    }
    Ok(bytes)
}

fn find_file(dir: &Path, name: &str, depth: u32) -> Option<PathBuf> {
    let direct = dir.join(name);
    if direct.is_file() {
        return Some(direct);
    }
    if depth == 0 {
        return None;
    }
    fs::read_dir(dir)
        .ok()?
        .flatten()
        .filter(|e| e.file_type().is_ok_and(|t| t.is_dir()))
        .find_map(|e| find_file(&e.path(), name, depth - 1))
}

fn junction(link: &Path, target: &Path) -> Result<(), String> {
    let status = Command::new("cmd")
        .arg("/c")
        .arg("mklink")
        .arg("/J")
        .arg(link)
        .arg(target)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .map_err(|e| e.to_string())?;
    if status.success() {
        Ok(())
    } else {
        Err(format!(
            "Could not link {} to {}",
            link.display(),
            target.display()
        ))
    }
}

impl Run<'_> {
    fn server(&self, node: &str) -> Result<&Server, String> {
        self.target
            .server(node)
            .ok_or(format!("{node} is not one of your servers"))
    }

    fn execute(
        &mut self,
        report: &SplitReport,
        loaded: &crate::LoadedPlan,
        nodes: &[String],
        rep: &mut Reporter,
    ) -> Result<(), String> {
        // Freeze: the original's manifest, checked again at the end.
        rep.next(
            None,
            "Recording the original world's fingerprint (it is never changed)",
        );
        let before: Manifest = manifest(&self.source.path)?;
        let _ = fs::write(
            self.dir.join("original.manifest.json"),
            serde_json::to_string_pretty(&before).unwrap_or_default(),
        );
        self.journal.record(
            &self.dir,
            "freeze",
            true,
            format!("{} files", before.files.len()),
        );

        rep.next(None, "Preparing a private copy of the dedicated server");
        self.stage_runtime()?;
        self.journal.record(&self.dir, "runtime", true, "");

        // Each server's current world moves aside; the original is copied in.
        let shares: BTreeMap<String, NodeShare> = nodes
            .iter()
            .map(|n| (n.clone(), lab::node_share(report, n)))
            .collect();
        for node in nodes {
            rep.next(
                Some(node),
                "Copying the world (the server's current world is kept for Undo)",
            );
            self.copy_in(node, report, &shares[node])?;
        }

        // Boot 1: census, then capture + verify every foreign group.
        let mut census: BTreeMap<String, Value> = BTreeMap::new();
        for node in nodes {
            rep.next(
                Some(node),
                "Counting grids and archiving the ones other servers own",
            );
            let receipt = self.boot(
                node,
                &shares[node],
                &[Stage::Census, Stage::Capture],
                "census",
                rep,
            )?;
            self.gate(&lab::check_census(&self.source.world, node, &receipt))?;
            census.insert(node.clone(), receipt);
        }
        rep.next(
            None,
            "Checking every archive against the server that keeps its grids",
        );
        let groups: BTreeMap<String, BTreeMap<i64, CensusGroup>> = census
            .iter()
            .map(|(n, r)| Ok((n.clone(), lab::census_groups(r)?)))
            .collect::<Result<_, String>>()?;
        self.gate(&lab::check_censuses_agree(&groups))?;
        for node in nodes {
            self.gate(&lab::check_capture(&shares[node], &census[node], &groups))?;
        }

        // Boot 2: archive-first removal, durable save; offline recount.
        for node in nodes {
            rep.next(
                Some(node),
                format!(
                    "Removing {} groups other servers own (archive first), then saving",
                    shares[node].foreign.len()
                ),
            );
            let receipt = self.boot(node, &shares[node], &[Stage::Remove], "remove", rep)?;
            self.gate(&lab::check_remove(&shares[node], &receipt, &groups[node]))?;
            let copy = read_save(&self.server(node)?.world_dir).map_err(|e| e.message)?;
            let count = recount(
                &self.source.world,
                &copy,
                &loaded.map,
                &loaded.decisions,
                node,
            );
            let ok = count.missing.is_empty()
                && count.unexpected.is_empty()
                && count.block_mismatches.is_empty();
            if let Some(entry) = self.journal.nodes.iter_mut().find(|j| &j.node == node) {
                entry.recount_ok = Some(ok);
            }
            let detail = format!(
                "{} of {} grids, {} missing, {} unexpected, {} block mismatches",
                count.present_grids,
                count.expected_grids,
                count.missing.len(),
                count.unexpected.len(),
                count.block_mismatches.len()
            );
            self.journal
                .record(&self.dir, &format!("{node}-recount"), ok, detail.clone());
            if !ok {
                return Err(format!(
                    "Server {node}'s saved world does not match its share: {detail}."
                ));
            }
        }

        // Boot 3: a fresh load holds this server's share and no foreign grid.
        for node in nodes {
            rep.next(Some(node), "Loading the split world once more to check it");
            let receipt = self.boot(node, &shares[node], &[Stage::Reload], "reload", rep)?;
            self.gate(&lab::check_reload(&shares[node], &receipt))?;
        }

        rep.next(
            None,
            "Telling each server's backups which grids now live on another server",
        );
        for node in nodes {
            self.mark_departed(node, &shares[node])?;
        }

        rep.next(None, "Adding players and factions to the cluster registry");
        self.seed()?;

        rep.next(None, "Writing the new sector map");
        self.write_map(loaded)?;

        let after = verify_manifest(&self.source.path, &before)?;
        self.journal.record(
            &self.dir,
            "original-unchanged",
            after.ok,
            format!("{} files", after.files),
        );
        if !after.ok {
            return Err("The original world changed during the migration (it must not be open in another server).".into());
        }
        Ok(())
    }

    fn gate(&mut self, check: &Check) -> Result<(), String> {
        let name = format!("{}-{}", check.node, check.stage);
        let detail = if check.ok {
            check.notes.join("; ")
        } else {
            check.problems.join("; ")
        };
        let _ = fs::write(
            self.dir.join("boots").join(format!("check-{name}.json")),
            serde_json::to_string_pretty(check).unwrap_or_default(),
        );
        self.journal
            .record(&self.dir, &name, check.ok, detail.clone());
        if check.ok {
            Ok(())
        } else {
            Err(format!("Check {name} failed: {detail}."))
        }
    }

    fn stage_runtime(&mut self) -> Result<(), String> {
        let ds = &self.target.dedicated_server;
        let bin = ds.join("DedicatedServer64");
        if !bin.join("SpaceEngineersDedicated.exe").is_file() || !ds.join("Content").is_dir() {
            return Err(format!(
                "The dedicated server at {} has no DedicatedServer64\\SpaceEngineersDedicated.exe or Content.",
                ds.display()
            ));
        }
        let backup = find_file(&self.target.plugin_dir, BACKUP_DLL, 2).ok_or(format!(
            "No {BACKUP_DLL} in {}",
            self.target.plugin_dir.display()
        ))?;
        let shared = find_file(&self.target.plugin_dir, SHARED_DLL, 2).ok_or(format!(
            "No {SHARED_DLL} in {}",
            self.target.plugin_dir.display()
        ))?;
        let runtime = self.dir.join("runtime");
        copy_dir(&bin, &runtime.join("DedicatedServer64"))?;
        for entry in fs::read_dir(ds).map_err(|e| e.to_string())?.flatten() {
            let path = entry.path();
            if path
                .extension()
                .is_some_and(|x| x.eq_ignore_ascii_case("dll"))
                && path.is_file()
            {
                fs::copy(&path, runtime.join(entry.file_name())).map_err(|e| e.to_string())?;
            }
        }
        junction(&runtime.join("Content"), &ds.join("Content"))?;
        let plugins = self.plugin_dll.parent().unwrap_or(&runtime).to_path_buf();
        fs::create_dir_all(&plugins).map_err(|e| e.to_string())?;
        fs::copy(&backup, plugins.join(BACKUP_DLL)).map_err(|e| e.to_string())?;
        fs::copy(&shared, plugins.join(SHARED_DLL)).map_err(|e| e.to_string())?;
        for sub in ["Roaming", "Local"] {
            fs::create_dir_all(self.profile.join(sub)).map_err(|e| e.to_string())?;
        }
        Ok(())
    }

    /// Removes the private runtime: the Content junction first (never its
    /// target), then the copy.
    fn cleanup_runtime(&self) {
        let runtime = self.dir.join("runtime");
        let link = runtime.join("Content");
        if fs::symlink_metadata(&link).is_ok() {
            let _ = Command::new("cmd")
                .arg("/c")
                .arg("rmdir")
                .arg(&link)
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status();
        }
        if fs::symlink_metadata(&link).is_err() {
            let _ = fs::remove_dir_all(&runtime);
        }
    }

    fn copy_in(
        &mut self,
        node: &str,
        report: &SplitReport,
        _share: &NodeShare,
    ) -> Result<(), String> {
        let server = self.server(node)?.clone();
        let name = server
            .world_dir
            .file_name()
            .ok_or("a server world folder has no name")?
            .to_owned();
        let previous = self.dir.join("previous").join(node).join(&name);
        let mut entry = NodeJournal {
            node: node.into(),
            world_dir: server.world_dir.clone(),
            ..NodeJournal::default()
        };
        let share = lab::node_share(report, node);
        entry.kept_groups = share.keep.len();
        entry.removed_groups = share.foreign.len();
        if server.world_dir.exists() {
            fs::create_dir_all(previous.parent().unwrap_or(&self.dir))
                .map_err(|e| e.to_string())?;
            fs::rename(&server.world_dir, &previous).map_err(|e| {
                format!(
                    "Could not set aside server {node}'s world {}: {e}. Is it open somewhere?",
                    server.world_dir.display()
                )
            })?;
            entry.previous = Some(previous);
        }
        self.journal.nodes.push(entry);
        self.journal.save(&self.dir)?;
        let bytes = copy_dir(&self.source.path, &server.world_dir)?;
        for file in fs::read_dir(&server.world_dir)
            .map_err(|e| e.to_string())?
            .flatten()
        {
            if file.path().extension().is_some_and(|x| x == "sbsB5") {
                fs::remove_file(file.path()).map_err(|e| e.to_string())?;
            }
        }
        // Free characters on other servers' sectors: archived, then cut.
        let ids: Vec<i64> = report
            .sectors
            .iter()
            .filter(|s| s.owner != node)
            .flat_map(|s| s.characters.iter())
            .filter(|c| c.seated_on_grid.is_none())
            .map(|c| c.entity_id)
            .collect();
        let edit = strip_characters(
            &server.world_dir,
            &self.source.path,
            &self.dir.join("characters").join(node),
            &ids,
        )?;
        self.journal.record(
            &self.dir,
            &format!("{node}-copy"),
            true,
            format!("{bytes} bytes; {} characters moved off", edit.removed.len()),
        );
        Ok(())
    }

    /// One Keen boot running Backup's command list for `stages`, waiting for
    /// its receipt. The process is ours: started here, killed here.
    fn boot(
        &mut self,
        node: &str,
        share: &NodeShare,
        stages: &[Stage],
        name: &str,
        rep: &mut Reporter,
    ) -> Result<Value, String> {
        let mut list = Vec::new();
        for stage in stages {
            if let Some(commands) =
                lab::commands_tagged(share, *stage, &self.tag)["commands"].as_array()
            {
                list.extend(commands.iter().cloned());
            }
        }
        self.boot_with(node, list, name, rep)
    }

    /// One Keen boot running `list` (Backup's command-file ops).
    fn boot_with(
        &mut self,
        node: &str,
        list: Vec<Value>,
        name: &str,
        rep: &mut Reporter,
    ) -> Result<Value, String> {
        let server = self.server(node)?.clone();
        let label = format!("{}-{node}-{name}", self.journal.id);
        let steps = list.len();
        let allowed = BOOT_TIMEOUT + BOOT_PER_STEP * steps as u32;
        let commands = self
            .dir
            .join("boots")
            .join(format!("{label}.commands.json"));
        fs::write(&commands, json!({ "commands": list }).to_string()).map_err(|e| e.to_string())?;
        let receipt = server
            .backup_dir
            .join("receipts")
            .join(format!("{label}.json"));
        let _ = fs::remove_file(&receipt);
        fs::create_dir_all(&server.backup_dir).map_err(|e| e.to_string())?;
        if server.running() {
            return Err(format!(
                "Server {node} is running; stop it before migrating."
            ));
        }
        let mut command = Command::new(&self.exe);
        command
            .arg("-console")
            .arg("-path")
            .arg(&server.instance_dir)
            .arg("-ignorelastsession")
            .arg("-plugin")
            .arg(&self.plugin_dll)
            .current_dir(self.exe.parent().unwrap_or(&self.dir))
            .stdin(Stdio::null())
            .stdout(file_or_null(
                &self.dir.join("boots").join(format!("{label}.stdout.txt")),
            ))
            .stderr(file_or_null(
                &self.dir.join("boots").join(format!("{label}.stderr.txt")),
            ));
        for (key, _) in std::env::vars_os() {
            if key
                .to_string_lossy()
                .to_ascii_uppercase()
                .starts_with("HEIMDALL_")
            {
                command.env_remove(&key);
            }
        }
        command
            .env("HEIMDALL_BACKUP_DIR", &server.backup_dir)
            .env("HEIMDALL_BACKUP_COMMANDS", &commands)
            .env("HEIMDALL_BACKUP_LABEL", &label)
            .env("HEIMDALL_BACKUP_DELAY", "600")
            .env("APPDATA", self.profile.join("Roaming"))
            .env("LOCALAPPDATA", self.profile.join("Local"));
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            command.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
        }
        let started = Instant::now();
        let mut child = command
            .spawn()
            .map_err(|e| format!("Could not start the dedicated server for {node}: {e}"))?;
        let mut last_note = Instant::now();
        let outcome = loop {
            if receipt.is_file() {
                std::thread::sleep(Duration::from_millis(1500));
                break Ok(());
            }
            if let Ok(Some(status)) = child.try_wait() {
                break Err(format!(
                    "The dedicated server for {node} exited ({status}) before finishing; see {}",
                    self.dir.join("boots").display()
                ));
            }
            if started.elapsed() > allowed {
                break Err(format!(
                    "The dedicated server for {node} did not finish within {}.",
                    duration_text(allowed)
                ));
            }
            if last_note.elapsed() > Duration::from_secs(15) {
                last_note = Instant::now();
                rep.same(
                    Some(node),
                    format!(
                        "the server is loading the world, then running {steps} backup step{} ({} so far)",
                        if steps == 1 { "" } else { "s" },
                        duration_text(started.elapsed())
                    ),
                );
            }
            std::thread::sleep(Duration::from_millis(500));
        };
        let _ = child.kill();
        let _ = child.wait();
        if let Some(log) = newest_log(&server.instance_dir) {
            let _ = fs::copy(
                &log,
                self.dir.join("boots").join(format!("{label}.engine.log")),
            );
        }
        outcome?;
        let text = read_text(&receipt)?;
        let _ = fs::write(
            self.dir.join("boots").join(format!("{label}.receipt.json")),
            &text,
        );
        let value: Value =
            serde_json::from_str(&text).map_err(|e| format!("receipt {label}: {e}"))?;
        self.journal.record(
            &self.dir,
            &format!("{node}-boot-{name}"),
            true,
            format!("{} s", started.elapsed().as_secs()),
        );
        Ok(value)
    }

    fn seed(&mut self) -> Result<(), String> {
        let token = self.target.token()?;
        let plan = seed_plan(&self.source.world);
        let outcome = run_seed(&plan, &self.target.controller, &token);
        self.journal.identities_seeded = outcome.identities_ok;
        self.journal.created_factions = outcome
            .factions
            .iter()
            .filter(|f| !f.replayed)
            .filter_map(|f| f.registry_id.clone())
            .collect();
        let detail = format!(
            "{} identities, {} factions ({} new); {}",
            outcome.identities_ok,
            outcome.factions.len(),
            self.journal.created_factions.len(),
            outcome.errors.join("; ")
        );
        self.journal
            .record(&self.dir, "registry", outcome.ok, detail.clone());
        if outcome.ok {
            Ok(())
        } else {
            Err(format!("Seeding the registry failed: {detail}"))
        }
    }

    /// Offline, server stopped: every grid this server's world no longer
    /// keeps goes into its backup root's `departed.json`, so a player restore
    /// of an old archive of it is refused (`original-departed`). The edit is
    /// in the journal before the file is written.
    fn mark_departed(&mut self, node: &str, share: &NodeShare) -> Result<(), String> {
        let server = self.server(node)?.clone();
        if server.running() {
            return Err(format!(
                "Server {node} is running; stop it before migrating."
            ));
        }
        let grids = departures(share);
        let (edit, text) = departed::prepare(
            &server.backup_dir,
            &grids,
            &self.journal.id,
            now_unix() * 1000,
        );
        let detail = format!(
            "{} grids ({}) in {}",
            grids.len(),
            edit.to
                .iter()
                .map(|(to, n)| format!("{n} to {to}"))
                .collect::<Vec<_>>()
                .join(", "),
            edit.path.display()
        );
        let entry = self
            .journal
            .nodes
            .iter_mut()
            .find(|j| j.node == node)
            .ok_or(format!("{node} is not in the journal"))?;
        entry.departed = Some(edit.clone());
        self.journal.save(&self.dir)?;
        departed::commit(&edit, &text)?;
        self.journal
            .record(&self.dir, &format!("{node}-departed"), true, detail);
        Ok(())
    }

    fn write_map(&mut self, loaded: &crate::LoadedPlan) -> Result<(), String> {
        let path = &self.target.sector_plan;
        if path.is_file() {
            let keep = self.dir.join("sector-plan.before.json");
            fs::copy(path, &keep).map_err(|e| e.to_string())?;
            self.journal.sector_plan_before = Some(keep);
        }
        let text = serde_json::to_string_pretty(&loaded.value).map_err(|e| e.to_string())?;
        write_atomic(path, &format!("{text}\n"))?;
        self.journal.sector_plan_written = true;
        self.journal
            .record(&self.dir, "sector-plan", true, path.display().to_string());
        Ok(())
    }
}

/// The grids a server's world no longer keeps after the split, each with
/// the server that keeps it (what goes into its `departed.json`).
pub fn departures(share: &NodeShare) -> Vec<(i64, String)> {
    share
        .foreign
        .values()
        .flat_map(|(owner, ids)| ids.iter().map(move |id| (*id, owner.clone())))
        .collect()
}

fn file_or_null(path: &Path) -> Stdio {
    fs::File::create(path)
        .map(Stdio::from)
        .unwrap_or_else(|_| Stdio::null())
}

fn newest_log(instance: &Path) -> Option<PathBuf> {
    fs::read_dir(instance)
        .ok()?
        .flatten()
        .filter(|e| {
            let name = e.file_name().to_string_lossy().to_string();
            name.starts_with("SpaceEngineersDedicated_") && name.ends_with(".log")
        })
        .max_by_key(|e| e.metadata().and_then(|m| m.modified()).ok())
        .map(|e| e.path())
}

// -------------------------------------------------------------------- undo

#[derive(Clone, Debug, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct UndoOutcome {
    pub id: String,
    pub servers_restored: Vec<String>,
    pub sector_plan_restored: bool,
    pub factions_removed: usize,
    /// Entries taken out of (or put back in) the servers' `departed.json`.
    pub departed_reverted: usize,
    pub warnings: Vec<String>,
}

/// Puts every server's previous world back, restores the previous sector
/// map and removes the factions the migration created. The split worlds are
/// kept in the migration folder (`undone\<server>`), never deleted.
pub fn undo(
    target: &Target,
    id: &str,
    progress: &mut dyn FnMut(Progress),
) -> Result<UndoOutcome, String> {
    let dir = target.migrations().join(id);
    let mut journal: Journal = serde_json::from_str(&read_text(&dir.join("journal.json"))?)
        .map_err(|e| format!("journal {id}: {e}"))?;
    if journal.state == "undone" {
        return Err(format!("Migration {id} is already undone."));
    }
    if journal.state == "running" {
        // Interrupted (the app or PC stopped mid-way): the lock is stale.
        if active_lock(target).as_deref() == Some(id) {
            let _ = fs::remove_file(lock_path(target));
        }
    }
    for node in &journal.nodes {
        if target.server(&node.node).is_some_and(Server::running) {
            return Err(format!(
                "Server {} is running. Stop it on the Servers page, then Undo.",
                node.node
            ));
        }
    }
    let _lock = Lock::take(target, id)?;
    let mut rep = Reporter {
        step: 0,
        of: journal.nodes.len() as u32 + 2,
        sink: progress,
    };
    let mut outcome = UndoOutcome {
        id: id.into(),
        ..UndoOutcome::default()
    };
    for node in journal.nodes.clone() {
        rep.next(Some(&node.node), "Putting the previous world back");
        if let Some(edit) = &node.departed {
            match departed::revert(edit, id) {
                Ok(back) => {
                    outcome.departed_reverted += back.removed + back.restored;
                    if back.kept > 0 {
                        outcome.warnings.push(format!(
                            "{}: {} departure(s) changed since the migration were kept",
                            node.node, back.kept
                        ));
                    }
                    journal.record(
                        &dir,
                        &format!("undo-{}-departed", node.node),
                        true,
                        format!("{back:?}"),
                    );
                }
                Err(error) => outcome.warnings.push(format!(
                    "{}: departed.json not reverted: {error}",
                    node.node
                )),
            }
        }
        let Some(previous) = &node.previous else {
            continue;
        };
        if !previous.exists() {
            outcome.warnings.push(format!(
                "{}: the kept world {} is gone",
                node.node,
                previous.display()
            ));
            continue;
        }
        if node.world_dir.exists() {
            let aside = dir.join("undone").join(&node.node);
            fs::create_dir_all(&aside).map_err(|e| e.to_string())?;
            let name = node.world_dir.file_name().unwrap_or_default();
            fs::rename(&node.world_dir, aside.join(name))
                .map_err(|e| format!("Could not move {}'s split world aside: {e}", node.node))?;
        }
        fs::rename(previous, &node.world_dir)
            .map_err(|e| format!("Could not put {}'s world back: {e}", node.node))?;
        outcome.servers_restored.push(node.node.clone());
        journal.record(&dir, &format!("undo-{}", node.node), true, "");
    }
    rep.next(None, "Restoring the previous sector map");
    if journal.sector_plan_written {
        match &journal.sector_plan_before {
            Some(before) => {
                fs::copy(before, &target.sector_plan).map_err(|e| e.to_string())?;
                outcome.sector_plan_restored = true;
            }
            None => outcome
                .warnings
                .push("There was no sector map before the migration; the new one stays.".into()),
        }
    }
    rep.next(None, "Removing the factions the migration created");
    if !journal.created_factions.is_empty() {
        match remove_factions(target, &journal.created_factions) {
            Ok(removed) => outcome.factions_removed = removed,
            Err(error) => outcome.warnings.push(error),
        }
    }
    journal.state = "undone".into();
    journal.record(&dir, "undo", true, format!("{outcome:?}"));
    Ok(outcome)
}

fn remove_factions(target: &Target, ids: &[String]) -> Result<usize, String> {
    let token = target.token()?;
    let list = http(&target.controller, &token, "GET", "/v1/factions", None)
        .map_err(|e| format!("Factions not removed (Controller not answering): {e}"))?;
    let mut removed = 0;
    for id in ids {
        let revision = list
            .body
            .get("factions")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .find(|f| f.get("id").map(Value::to_string).as_deref() == Some(id.as_str()))
            .and_then(|f| f.get("revision"))
            .and_then(|r| {
                r.as_str()
                    .map(str::to_string)
                    .or_else(|| Some(r.to_string()))
            });
        let Some(revision) = revision else {
            continue; // already gone
        };
        let reply = http(
            &target.controller,
            &token,
            "DELETE",
            &format!("/v1/factions/{id}?expectedRevision={revision}"),
            None,
        )?;
        if reply.status == 200 {
            removed += 1;
        }
    }
    Ok(removed)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stamps_are_utc_dates() {
        assert_eq!(stamp(0), "19700101-000000");
        assert_eq!(stamp(1_795_986_000), "20261129-210000");
        assert_eq!(stamp(951_782_400), "20000229-000000");
    }

    #[test]
    fn when_reads_as_a_date() {
        assert_eq!(when_text(1_795_986_000), "29 Nov 2026, 21:00 UTC");
        assert_eq!(when_text(951_782_400), "29 Feb 2000, 00:00 UTC");
    }

    #[test]
    fn progress_line_uses_a_plain_middle_dot() {
        let p = Progress {
            step: 5,
            of: 15,
            node: Some("alpha".into()),
            text: "Counting".into(),
        };
        assert_eq!(p.line(), "Step 5 of 15 \u{b7} alpha \u{b7} Counting");
        let p = Progress { node: None, ..p };
        assert_eq!(p.line(), "Step 5 of 15 \u{b7} Counting");
    }

    #[test]
    fn durations_read_plainly() {
        assert_eq!(duration_text(Duration::from_secs(45)), "45 s");
        assert_eq!(duration_text(Duration::from_secs(245)), "4 min 05 s");
        assert_eq!(duration_text(Duration::from_secs(3720)), "1 h 02 min");
    }

    #[test]
    fn owners_map_to_servers() {
        let mut plan = json!({"host": {"nodeId": "node-space"}, "universe": {"sectors": [{"owner": "node-space"}, {"owner": "node-earthlike"}], "generalSector": {"owner": "node-space"}}});
        assert_eq!(map_owner(&mut plan, "node-space", "beta"), 3);
        assert_eq!(plan["universe"]["sectors"][1]["owner"], "node-earthlike");
        assert_eq!(plan["host"]["nodeId"], "beta");
    }
}
