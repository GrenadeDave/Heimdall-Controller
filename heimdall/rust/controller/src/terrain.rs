//! Terrain (voxel) reset, slice J (L2-11): operator settings, the per-node
//! sector filter, and the routes that turn them into Backup plugin jobs.
//!
//! The Backup plugin (`TerrainPlanner.cs`, `TerrainOps.cs`) finds modified voxel
//! cells and decides each against the rules (age, beacon and station zones, grid
//! and player distance). The Controller adds what only it knows: the settings the
//! owner chose, and which sector each cell lies in. A node may reset only cells
//! that lie wholly inside a sector it owns.
//!
//! The flow is preview first, then an explicit apply:
//!
//! 1. `POST /v1/terrain/jobs {node, mode: "preview"}` queues a preview job. It
//!    changes nothing in the world, so it is allowed while the reset is disabled.
//! 2. `GET /v1/terrain/jobs/{id}` shows its cells with their sector and a
//!    per-sector summary once the node reported.
//! 3. `POST /v1/terrain/jobs {node, mode: "apply", previewJobId[, cells]}` queues
//!    an apply of that preview's resettable, in-sector cells (or the given subset
//!    of them). Refused while disabled, after the settings changed, once the
//!    preview is older than two hours, or while another apply for the node waits.
//!
//! A schedule, when set, only queues previews. Nothing applies unattended.

use crate::backup::BackupConfig;
use crate::backup_jobs::{BackupJobStore, JobError, JobRequest, JobView};
use crate::bridge::{Gate, Principal, Refusal};
use axum::body::Bytes;
use axum::extract::{Path as UrlPath, Query, State};
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use heimdall_authority::NodeId;
use heimdall_sector::CompiledMap;
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

pub const SETTINGS_SCHEMA: &str = "heimdall.terrain.settings/1";
pub const VIEW_SCHEMA: &str = "heimdall.terrain.job/1";
/// Cells one apply job may carry (the plugin refuses more).
pub const MAX_CELLS: usize = 2000;
/// An apply must come from a preview at most this old.
pub const PREVIEW_MAX_AGE_MS: u64 = 2 * 60 * 60 * 1000;
pub const MIN_GRID_DISTANCE_M: f64 = 10.0;
pub const MIN_PLAYER_DISTANCE_M: f64 = 50.0;
const MAX_NODE_OVERRIDES: usize = 64;

pub const SETTINGS_MIGRATION: &str = "
CREATE TABLE IF NOT EXISTS terrain_settings (
    singleton INTEGER PRIMARY KEY CHECK (singleton = 1),
    revision INTEGER NOT NULL CHECK (revision >= 1),
    settings TEXT NOT NULL,
    updated_unix_ms INTEGER NOT NULL CHECK (updated_unix_ms >= 0)
) STRICT;";

/// How big a beacon's protection sphere is.
#[derive(Clone, Copy, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "kebab-case")]
pub enum RadiusMode {
    /// The beacon's own broadcast radius (never below `minBeaconRadiusM`).
    #[default]
    Broadcast,
    /// `fixedRadiusM` for every beacon.
    Fixed,
}

/// The rules a node applies to each cell. The plugin reads exactly these names.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
#[serde(rename_all = "camelCase", deny_unknown_fields, default)]
pub struct TerrainRules {
    pub protect_beacons: bool,
    pub radius_mode: RadiusMode,
    pub fixed_radius_m: f64,
    pub min_beacon_radius_m: f64,
    pub protect_stations: bool,
    pub station_radius_m: f64,
    pub min_station_blocks: u32,
    pub grid_distance_m: f64,
    pub player_distance_m: f64,
    pub age_minutes: f64,
    pub cell_size_m: u32,
    pub max_cells: u32,
}

impl Default for TerrainRules {
    fn default() -> Self {
        Self {
            protect_beacons: true,
            radius_mode: RadiusMode::Broadcast,
            fixed_radius_m: 500.0,
            min_beacon_radius_m: 50.0,
            protect_stations: true,
            station_radius_m: 300.0,
            min_station_blocks: 50,
            grid_distance_m: 50.0,
            player_distance_m: 500.0,
            age_minutes: 1440.0,
            cell_size_m: 64,
            max_cells: 500,
        }
    }
}

fn within(value: f64, min: f64, max: f64) -> bool {
    value.is_finite() && value >= min && value <= max
}

impl TerrainRules {
    /// Out-of-range values are refused, never clamped: the owner sees what they set.
    pub fn validate(&self) -> Result<(), &'static str> {
        if !within(self.fixed_radius_m, 0.0, 100_000.0) {
            return Err("fixedRadiusM");
        }
        if !within(self.min_beacon_radius_m, 0.0, 100_000.0) {
            return Err("minBeaconRadiusM");
        }
        if !within(self.station_radius_m, 0.0, 100_000.0) {
            return Err("stationRadiusM");
        }
        if !(1..=1_000_000).contains(&self.min_station_blocks) {
            return Err("minStationBlocks");
        }
        if !within(self.grid_distance_m, MIN_GRID_DISTANCE_M, 100_000.0) {
            return Err("gridDistanceM");
        }
        if !within(self.player_distance_m, MIN_PLAYER_DISTANCE_M, 100_000.0) {
            return Err("playerDistanceM");
        }
        if !within(self.age_minutes, 0.0, 525_600.0) {
            return Err("ageMinutes");
        }
        if ![16, 32, 64, 128, 256].contains(&self.cell_size_m) {
            return Err("cellSizeM");
        }
        if !(1..=MAX_CELLS as u32).contains(&self.max_cells) {
            return Err("maxCells");
        }
        Ok(())
    }
}

/// Per-node changes on top of the cluster-wide settings. Absent fields inherit.
#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct NodeOverride {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub enabled: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub protect_beacons: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub radius_mode: Option<RadiusMode>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fixed_radius_m: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub protect_stations: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub station_radius_m: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub min_station_blocks: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub grid_distance_m: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub player_distance_m: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub age_minutes: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_cells: Option<u32>,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct TerrainSchedule {
    /// Queue a preview per enabled node this often. Applies stay manual.
    pub preview_every_minutes: u32,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct TerrainSettings {
    #[serde(default = "schema")]
    pub schema: String,
    /// Off by default. Preview works either way; apply and the schedule need it on.
    #[serde(default)]
    pub enabled: bool,
    #[serde(default)]
    pub rules: TerrainRules,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub schedule: Option<TerrainSchedule>,
    #[serde(default)]
    pub nodes: BTreeMap<String, NodeOverride>,
}

fn schema() -> String {
    SETTINGS_SCHEMA.into()
}

impl Default for TerrainSettings {
    fn default() -> Self {
        Self {
            schema: schema(),
            enabled: false,
            rules: TerrainRules::default(),
            schedule: None,
            nodes: BTreeMap::new(),
        }
    }
}

impl TerrainSettings {
    pub fn validate(&self) -> Result<(), &'static str> {
        if self.schema != SETTINGS_SCHEMA {
            return Err("schema");
        }
        self.rules.validate()?;
        if let Some(schedule) = &self.schedule
            && !(15..=10_080).contains(&schedule.preview_every_minutes)
        {
            return Err("schedule.previewEveryMinutes");
        }
        if self.nodes.len() > MAX_NODE_OVERRIDES {
            return Err("nodes");
        }
        for node in self.nodes.keys() {
            if NodeId::new(node.as_str()).is_none_or(|id| id.as_str() != node) {
                return Err("nodes.key");
            }
            self.effective(node).1.validate()?;
        }
        Ok(())
    }

    /// Whether the reset is on for `node`, and the rules it uses there.
    pub fn effective(&self, node: &str) -> (bool, TerrainRules) {
        let mut rules = self.rules.clone();
        let mut enabled = self.enabled;
        if let Some(o) = self.nodes.get(node) {
            enabled = o.enabled.unwrap_or(enabled);
            if let Some(v) = o.protect_beacons {
                rules.protect_beacons = v;
            }
            if let Some(v) = o.radius_mode {
                rules.radius_mode = v;
            }
            if let Some(v) = o.fixed_radius_m {
                rules.fixed_radius_m = v;
            }
            if let Some(v) = o.protect_stations {
                rules.protect_stations = v;
            }
            if let Some(v) = o.station_radius_m {
                rules.station_radius_m = v;
            }
            if let Some(v) = o.min_station_blocks {
                rules.min_station_blocks = v;
            }
            if let Some(v) = o.grid_distance_m {
                rules.grid_distance_m = v;
            }
            if let Some(v) = o.player_distance_m {
                rules.player_distance_m = v;
            }
            if let Some(v) = o.age_minutes {
                rules.age_minutes = v;
            }
            if let Some(v) = o.max_cells {
                rules.max_cells = v;
            }
        }
        (enabled, rules)
    }
}

/// One cell an apply job carries: `v<voxel>-<x>-<y>-<z>-s<size>`.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct TerrainCellRef {
    pub id: String,
}

/// The plugin's cell id shape (TerrainPlanner.CellId).
pub fn is_cell_id(id: &str) -> bool {
    let Some(rest) = id.strip_prefix('v') else {
        return false;
    };
    if id.len() > 96 {
        return false;
    }
    let parts: Vec<&str> = rest.split('-').collect();
    let digits = |s: &str| !s.is_empty() && s.len() <= 20 && s.bytes().all(|b| b.is_ascii_digit());
    if parts.len() != 5 || !parts[..4].iter().all(|p| digits(p)) {
        return false;
    }
    let Some(size) = parts[4].strip_prefix('s').filter(|s| digits(s)) else {
        return false;
    };
    size.parse::<u32>()
        .is_ok_and(|s| s.is_power_of_two() && s <= 1024)
        && parts[0].parse::<u64>().is_ok_and(|v| v > 0)
}

// ----------------------------------------------------------------------------
// Settings store (the authority database, beside the job table)
// ----------------------------------------------------------------------------

#[derive(Debug)]
pub enum TerrainError {
    Jobs(JobError),
    Sqlite(rusqlite::Error),
    SettingsInvalid(&'static str),
    RevisionConflict { current: u64 },
    Disabled,
    PreviewNotFound,
    PreviewUnusable(&'static str),
    PreviewStale,
    SettingsChanged,
    NothingToReset,
    CellNotInPreview(String),
    ApplyActive(String),
    Invalid(&'static str),
}

impl From<rusqlite::Error> for TerrainError {
    fn from(error: rusqlite::Error) -> Self {
        Self::Sqlite(error)
    }
}

impl From<JobError> for TerrainError {
    fn from(error: JobError) -> Self {
        Self::Jobs(error)
    }
}

impl TerrainError {
    pub fn status_code(&self) -> (u16, &'static str) {
        match self {
            Self::Jobs(error) => error.status_code(),
            Self::Sqlite(_) => (500, "terrain-store"),
            Self::SettingsInvalid(_) => (400, "terrain-settings-invalid"),
            Self::RevisionConflict { .. } => (409, "terrain-settings-revision"),
            Self::Disabled => (409, "terrain-reset-disabled"),
            Self::PreviewNotFound => (404, "terrain-preview-not-found"),
            Self::PreviewUnusable(_) => (409, "terrain-preview-unusable"),
            Self::PreviewStale => (409, "terrain-preview-stale"),
            Self::SettingsChanged => (409, "terrain-settings-changed"),
            Self::NothingToReset => (409, "terrain-nothing-to-reset"),
            Self::CellNotInPreview(_) => (400, "terrain-cell-not-in-preview"),
            Self::ApplyActive(_) => (409, "terrain-apply-active"),
            Self::Invalid(_) => (400, "terrain-request-invalid"),
        }
    }

    fn body(&self) -> Value {
        let (_, code) = self.status_code();
        let mut body = json!({"error": code});
        match self {
            Self::SettingsInvalid(field) | Self::Invalid(field) => body["field"] = json!(field),
            Self::Jobs(JobError::Invalid(field)) => body["field"] = json!(field),
            Self::RevisionConflict { current } => body["revision"] = json!(current),
            Self::PreviewUnusable(why) => body["detail"] = json!(why),
            Self::CellNotInPreview(id) => body["cell"] = json!(id),
            Self::ApplyActive(job) => body["jobId"] = json!(job),
            _ => {}
        }
        body
    }
}

/// The stored settings, their revision (0 = never saved: defaults) and when.
pub fn load_settings(
    connection: &Connection,
) -> Result<(TerrainSettings, u64, Option<u64>), TerrainError> {
    connection.execute_batch(SETTINGS_MIGRATION)?;
    let row: Option<(i64, String, i64)> = connection
        .query_row(
            "SELECT revision, settings, updated_unix_ms FROM terrain_settings WHERE singleton = 1",
            [],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .optional()?;
    match row {
        None => Ok((TerrainSettings::default(), 0, None)),
        Some((revision, text, updated)) => {
            let settings: TerrainSettings =
                serde_json::from_str(&text).map_err(|_| TerrainError::SettingsInvalid("stored"))?;
            Ok((settings, revision as u64, Some(updated as u64)))
        }
    }
}

/// Replace the settings if `expected` is still the current revision.
pub fn save_settings(
    connection: &mut Connection,
    expected: u64,
    settings: &TerrainSettings,
    now: u64,
) -> Result<u64, TerrainError> {
    settings.validate().map_err(TerrainError::SettingsInvalid)?;
    connection.execute_batch(SETTINGS_MIGRATION)?;
    let text =
        serde_json::to_string(settings).map_err(|_| TerrainError::SettingsInvalid("settings"))?;
    let transaction = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let current: u64 = transaction
        .query_row(
            "SELECT revision FROM terrain_settings WHERE singleton = 1",
            [],
            |row| row.get::<_, i64>(0),
        )
        .optional()?
        .unwrap_or(0) as u64;
    if current != expected {
        return Err(TerrainError::RevisionConflict { current });
    }
    let next = current + 1;
    transaction.execute(
        "INSERT INTO terrain_settings (singleton, revision, settings, updated_unix_ms) VALUES (1, ?1, ?2, ?3)
         ON CONFLICT (singleton) DO UPDATE SET revision = excluded.revision, settings = excluded.settings,
             updated_unix_ms = excluded.updated_unix_ms",
        params![next as i64, text, now as i64],
    )?;
    transaction.commit()?;
    Ok(next)
}

// ----------------------------------------------------------------------------
// Sector filter
// ----------------------------------------------------------------------------

fn point(value: &Value) -> Option<[f64; 3]> {
    let list = value.as_array()?;
    if list.len() != 3 {
        return None;
    }
    let mut out = [0.0; 3];
    for (slot, item) in out.iter_mut().zip(list) {
        *slot = item.as_f64().filter(|v| v.is_finite())?;
    }
    Some(out)
}

/// Where a cell lies: the sector of its centre, and whether all eight corners
/// and the centre route, uncontested, to sectors this node owns. Without a sector
/// plan (one server) every cell is the node's own.
pub fn locate(map: Option<&CompiledMap>, node: &str, cell: &Value) -> (String, bool) {
    let (Some(lo), Some(hi)) = (point(&cell["worldMin"]), point(&cell["worldMax"])) else {
        return ("invalid".into(), false);
    };
    let Some(map) = map else {
        return ("unmapped".into(), true);
    };
    let center = [
        (lo[0] + hi[0]) / 2.0,
        (lo[1] + hi[1]) / 2.0,
        (lo[2] + hi[2]) / 2.0,
    ];
    let sector = map
        .route(center)
        .map(|route| route.sector_id)
        .unwrap_or_else(|| "uncovered".into());
    let mut own = true;
    for corner in 0..9u8 {
        let p = if corner == 8 {
            center
        } else {
            [
                if corner & 1 == 0 { lo[0] } else { hi[0] },
                if corner & 2 == 0 { lo[1] } else { hi[1] },
                if corner & 4 == 0 { lo[2] } else { hi[2] },
            ]
        };
        match map.route(p) {
            Some(route) if route.owner == node && !route.contested => {}
            _ => {
                own = false;
                break;
            }
        }
    }
    (sector, own)
}

/// The node's preview report inside a finished job's result, if any.
pub fn preview_report(job: &JobView) -> Option<&Value> {
    job.result.as_ref()?["ops"]
        .as_array()?
        .iter()
        .find(|op| op["op"] == "terrain-preview")
        .map(|op| &op["terrain"])
        .filter(|report| report.is_object())
}

/// A preview's cells annotated with their sector, and a per-sector summary.
pub fn annotate(map: Option<&CompiledMap>, node: &str, report: &Value) -> (Vec<Value>, Vec<Value>) {
    let mut cells = Vec::new();
    let mut sectors: BTreeMap<String, (u64, u64, f64, f64)> = BTreeMap::new();
    for list in ["cells", "protectedSample"] {
        for cell in report[list].as_array().into_iter().flatten() {
            let (sector, own) = locate(map, node, cell);
            let volume = cell["volumeM3"].as_f64().unwrap_or(0.0);
            let entry = sectors.entry(sector.clone()).or_default();
            let resettable = list == "cells" && cell["action"] == "reset" && own;
            if resettable {
                entry.0 += 1;
                entry.2 += volume;
            } else {
                entry.1 += 1;
                entry.3 += volume;
            }
            let mut row = cell.clone();
            row["sector"] = json!(sector);
            row["inOwnSector"] = json!(own);
            if list == "cells" && !own {
                row["action"] = json!("protected");
                row["reasons"] = json!(["outside-sector"]);
            }
            cells.push(row);
        }
    }
    let summary = sectors
        .into_iter()
        .map(|(sector, (reset, kept, reset_volume, kept_volume))| {
            json!({
                "sector": sector, "resetCells": reset, "keptCells": kept,
                "resetVolumeM3": reset_volume, "keptVolumeM3": kept_volume,
            })
        })
        .collect();
    (cells, summary)
}

/// What the operator sees for a terrain job.
pub fn job_view(map: Option<&CompiledMap>, job: &JobView) -> Value {
    let mut view = json!({"schema": VIEW_SCHEMA, "job": job});
    if let Some(report) = preview_report(job) {
        let (cells, sectors) = annotate(map, &job.node, report);
        let resettable = cells
            .iter()
            .filter(|c| c["action"] == "reset" && c["inOwnSector"] == true)
            .count();
        view["preview"] = json!({
            "counts": report["counts"],
            "protectedByReason": report["protectedByReason"],
            "voxelMaps": report["voxelMaps"],
            "voxelMapsSkipped": report["voxelMapsSkipped"],
            "zones": report["zones"],
            "settings": report["settings"],
            "truncated": report["truncated"],
            "mechanism": report["mechanism"],
            "resettableInOwnSector": resettable,
            "sectors": sectors,
            "cells": cells,
        });
    }
    if let Some(apply) = job.result.as_ref().and_then(|result| {
        result["ops"]
            .as_array()?
            .iter()
            .find(|op| op["op"] == "terrain-apply")
            .map(|op| op["terrain"].clone())
    }) {
        view["apply"] = apply;
    }
    view
}

/// The cells an apply may carry: the preview's resettable cells that lie in the
/// node's own sector, or the requested subset of them.
pub fn apply_cells(
    map: Option<&CompiledMap>,
    preview: &JobView,
    subset: Option<&[String]>,
) -> Result<Vec<TerrainCellRef>, TerrainError> {
    let report = preview_report(preview).ok_or(TerrainError::PreviewUnusable("no-report"))?;
    let (cells, _) = annotate(map, &preview.node, report);
    let allowed: BTreeSet<String> = cells
        .iter()
        .filter(|c| c["action"] == "reset" && c["inOwnSector"] == true)
        .filter_map(|c| c["id"].as_str().map(str::to_owned))
        .filter(|id| is_cell_id(id))
        .collect();
    let chosen: Vec<String> = match subset {
        None => allowed.into_iter().collect(),
        Some(ids) => {
            let mut seen = BTreeSet::new();
            for id in ids {
                if !allowed.contains(id) {
                    return Err(TerrainError::CellNotInPreview(id.clone()));
                }
                seen.insert(id.clone());
            }
            seen.into_iter().collect()
        }
    };
    if chosen.is_empty() {
        return Err(TerrainError::NothingToReset);
    }
    if chosen.len() > MAX_CELLS {
        return Err(TerrainError::Invalid("cells"));
    }
    Ok(chosen.into_iter().map(|id| TerrainCellRef { id }).collect())
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct CreateTerrainJob {
    pub node: String,
    pub mode: String,
    #[serde(default)]
    pub preview_job_id: Option<String>,
    #[serde(default)]
    pub cells: Option<Vec<String>>,
}

/// Queue a preview or an apply, checking everything the Controller can check.
pub fn create_job(
    store: &mut BackupJobStore,
    connection: &Connection,
    map: Option<&CompiledMap>,
    request: &CreateTerrainJob,
    requested_by: &str,
    idempotency_key: Option<&str>,
    now: u64,
) -> Result<(JobView, bool), TerrainError> {
    let (settings, revision, _) = load_settings(connection)?;
    let (enabled, rules) = settings.effective(&request.node);
    let job = match request.mode.as_str() {
        "preview" => {
            if request.preview_job_id.is_some() || request.cells.is_some() {
                return Err(TerrainError::Invalid("cells"));
            }
            JobRequest::Terrain {
                node: request.node.clone(),
                mode: "preview".into(),
                settings: rules,
                settings_revision: revision,
                preview_job_id: None,
                cells: Vec::new(),
            }
        }
        "apply" => {
            if !enabled {
                return Err(TerrainError::Disabled);
            }
            let preview_id = request
                .preview_job_id
                .as_deref()
                .ok_or(TerrainError::Invalid("previewJobId"))?;
            let preview = match store.get(preview_id) {
                Ok(view) => view,
                Err(JobError::NotFound) => return Err(TerrainError::PreviewNotFound),
                Err(error) => return Err(error.into()),
            };
            let stored: Option<JobRequest> = serde_json::from_value(preview.request.clone()).ok();
            let Some(JobRequest::Terrain {
                node,
                mode,
                settings_revision,
                ..
            }) = stored
            else {
                return Err(TerrainError::PreviewUnusable("not-a-terrain-job"));
            };
            if mode != "preview" {
                return Err(TerrainError::PreviewUnusable("not-a-preview"));
            }
            if node != request.node {
                return Err(TerrainError::PreviewUnusable("other-node"));
            }
            if preview.state != "succeeded" {
                return Err(TerrainError::PreviewUnusable("not-finished"));
            }
            if preview
                .finished_unix_ms
                .is_none_or(|done| now.saturating_sub(done) > PREVIEW_MAX_AGE_MS)
            {
                return Err(TerrainError::PreviewStale);
            }
            if settings_revision != revision {
                return Err(TerrainError::SettingsChanged);
            }
            for state in ["queued", "claimed"] {
                if let Some(active) = store
                    .list(Some(&request.node), Some(state), 500)?
                    .into_iter()
                    .find(|job| job.kind == "terrain" && job.request["mode"] == "apply")
                {
                    return Err(TerrainError::ApplyActive(active.job_id));
                }
            }
            let cells = apply_cells(map, &preview, request.cells.as_deref())?;
            JobRequest::Terrain {
                node: request.node.clone(),
                mode: "apply".into(),
                settings: rules,
                settings_revision: revision,
                preview_job_id: Some(preview_id.to_owned()),
                cells,
            }
        }
        _ => return Err(TerrainError::Invalid("mode")),
    };
    Ok(store.create(&job, requested_by, idempotency_key, now)?)
}

/// Scheduled previews: one per enabled node and slot (idempotent per slot).
pub fn scheduled_previews(
    store: &mut BackupJobStore,
    connection: &Connection,
    nodes: &[String],
    now: u64,
) -> Result<Vec<JobView>, TerrainError> {
    let (settings, revision, _) = load_settings(connection)?;
    let Some(schedule) = &settings.schedule else {
        return Ok(Vec::new());
    };
    let every = u64::from(schedule.preview_every_minutes.max(15)) * 60_000;
    let slot = now / every;
    let mut jobs = Vec::new();
    for node in nodes {
        let (enabled, rules) = settings.effective(node);
        if !enabled {
            continue;
        }
        let request = JobRequest::Terrain {
            node: node.clone(),
            mode: "preview".into(),
            settings: rules,
            settings_revision: revision,
            preview_job_id: None,
            cells: Vec::new(),
        };
        let key = format!("terrain-preview-{node}-{slot}");
        let (view, replayed) = store.create(&request, "scheduler", Some(&key), now)?;
        if !replayed {
            jobs.push(view);
        }
    }
    Ok(jobs)
}

// ----------------------------------------------------------------------------
// Routes (operator-authenticated)
// ----------------------------------------------------------------------------

#[derive(Clone)]
struct TerrainState {
    jobs: Option<PathBuf>,
    gate: Arc<Gate>,
    sector: Option<Arc<CompiledMap>>,
}

fn no_store(status: StatusCode, body: Value) -> Response {
    (status, [(header::CACHE_CONTROL, "no-store")], Json(body)).into_response()
}

fn operator(state: &TerrainState, headers: &HeaderMap) -> Result<(), Box<Response>> {
    let authorization = headers
        .get(header::AUTHORIZATION)
        .and_then(|value| value.to_str().ok());
    let refusal = match state.gate.authenticate(authorization) {
        Ok(Principal::Operator) => return Ok(()),
        Ok(Principal::Node(_)) => Refusal::OPERATOR_REQUIRED,
        Err(refusal) => refusal,
    };
    let status = StatusCode::from_u16(refusal.status).unwrap_or(StatusCode::UNAUTHORIZED);
    let mut response = no_store(status, json!({"error": refusal.code}));
    if status == StatusCode::UNAUTHORIZED {
        response.headers_mut().insert(
            header::WWW_AUTHENTICATE,
            header::HeaderValue::from_static("Bearer"),
        );
    }
    Err(Box::new(response))
}

fn failure(error: TerrainError) -> Response {
    let (status, _) = error.status_code();
    no_store(
        StatusCode::from_u16(status).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR),
        error.body(),
    )
}

fn open(path: &Path) -> Result<(BackupJobStore, Connection), TerrainError> {
    // Opening the job store first checks the database and migrates the job table.
    let store = BackupJobStore::open(path)?;
    let connection = Connection::open(path)?;
    connection.busy_timeout(Duration::from_secs(2))?;
    connection.pragma_update(None, "trusted_schema", false)?;
    connection.execute_batch(SETTINGS_MIGRATION)?;
    Ok((store, connection))
}

async fn blocking<T: Send + 'static>(
    state: &TerrainState,
    work: impl FnOnce(&mut BackupJobStore, &mut Connection) -> Result<T, TerrainError> + Send + 'static,
) -> Result<T, Box<Response>> {
    let Some(path) = state.jobs.clone() else {
        return Err(Box::new(no_store(
            StatusCode::SERVICE_UNAVAILABLE,
            json!({"error": "backup-jobs-unconfigured"}),
        )));
    };
    match tokio::task::spawn_blocking(move || {
        let (mut store, mut connection) = open(&path)?;
        work(&mut store, &mut connection)
    })
    .await
    {
        Ok(Ok(value)) => Ok(value),
        Ok(Err(error)) => Err(Box::new(failure(error))),
        Err(_) => Err(Box::new(no_store(
            StatusCode::INTERNAL_SERVER_ERROR,
            json!({"error": "terrain-store"}),
        ))),
    }
}

fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

async fn get_settings(State(state): State<TerrainState>, headers: HeaderMap) -> Response {
    if let Err(response) = operator(&state, &headers) {
        return *response;
    }
    match blocking(&state, |_, connection| load_settings(connection)).await {
        Ok((settings, revision, updated)) => no_store(
            StatusCode::OK,
            json!({
                "settings": settings, "revision": revision, "updatedUnixMs": updated,
                "defaults": TerrainSettings::default(),
                "limits": {
                    "minGridDistanceM": MIN_GRID_DISTANCE_M, "minPlayerDistanceM": MIN_PLAYER_DISTANCE_M,
                    "maxCells": MAX_CELLS, "cellSizesM": [16, 32, 64, 128, 256],
                    "previewMaxAgeMinutes": PREVIEW_MAX_AGE_MS / 60_000,
                    "scheduleMinutes": [15, 10_080],
                },
            }),
        ),
        Err(response) => *response,
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct PutSettings {
    revision: u64,
    settings: TerrainSettings,
}

async fn put_settings(
    State(state): State<TerrainState>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    if let Err(response) = operator(&state, &headers) {
        return *response;
    }
    let Ok(put) = serde_json::from_slice::<PutSettings>(&body) else {
        return no_store(
            StatusCode::BAD_REQUEST,
            json!({"error": "terrain-settings-invalid", "field": "body"}),
        );
    };
    match blocking(&state, move |_, connection| {
        save_settings(connection, put.revision, &put.settings, now_ms())
    })
    .await
    {
        Ok(revision) => no_store(StatusCode::OK, json!({"revision": revision})),
        Err(response) => *response,
    }
}

async fn create_route(
    State(state): State<TerrainState>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    if let Err(response) = operator(&state, &headers) {
        return *response;
    }
    let Ok(request) = serde_json::from_slice::<CreateTerrainJob>(&body) else {
        return no_store(
            StatusCode::BAD_REQUEST,
            json!({"error": "terrain-request-invalid", "field": "body"}),
        );
    };
    let key = headers
        .get("idempotency-key")
        .and_then(|value| value.to_str().ok())
        .map(str::to_owned);
    let map = state.sector.clone();
    match blocking(&state, move |store, connection| {
        create_job(
            store,
            connection,
            map.as_deref(),
            &request,
            "operator",
            key.as_deref(),
            now_ms(),
        )
    })
    .await
    {
        Ok((job, replayed)) => no_store(
            if replayed {
                StatusCode::OK
            } else {
                StatusCode::CREATED
            },
            json!({"job": job, "replayed": replayed}),
        ),
        Err(response) => *response,
    }
}

#[derive(Debug, Default, Deserialize)]
struct ListQuery {
    node: Option<String>,
    limit: Option<usize>,
}

async fn list_route(
    State(state): State<TerrainState>,
    headers: HeaderMap,
    Query(query): Query<ListQuery>,
) -> Response {
    if let Err(response) = operator(&state, &headers) {
        return *response;
    }
    if query
        .node
        .as_deref()
        .is_some_and(|node| NodeId::new(node).is_none_or(|id| id.as_str() != node))
    {
        return no_store(
            StatusCode::BAD_REQUEST,
            json!({"error": "terrain-request-invalid", "field": "node"}),
        );
    }
    let limit = query.limit.unwrap_or(50).clamp(1, 200);
    match blocking(&state, move |store, _| {
        Ok(store
            .list(query.node.as_deref(), None, 500)?
            .into_iter()
            .filter(|job| job.kind == "terrain")
            .take(limit)
            .map(|mut job| {
                // The list stays small: counts only, the cells are in the job view.
                let counts = preview_report(&job).map(|report| report["counts"].clone());
                job.result = None;
                json!({"job": job, "counts": counts})
            })
            .collect::<Vec<_>>())
    })
    .await
    {
        Ok(jobs) => no_store(StatusCode::OK, json!({"jobs": jobs})),
        Err(response) => *response,
    }
}

async fn get_route(
    State(state): State<TerrainState>,
    headers: HeaderMap,
    UrlPath(id): UrlPath<String>,
) -> Response {
    if let Err(response) = operator(&state, &headers) {
        return *response;
    }
    let map = state.sector.clone();
    match blocking(&state, move |store, _| {
        let job = store.get(&id)?;
        if job.kind != "terrain" {
            return Err(TerrainError::Jobs(JobError::NotFound));
        }
        Ok(job_view(map.as_deref(), &job))
    })
    .await
    {
        Ok(view) => no_store(StatusCode::OK, view),
        Err(response) => *response,
    }
}

async fn schedule_loop(state: TerrainState, nodes: Vec<String>) {
    loop {
        tokio::time::sleep(Duration::from_secs(60)).await;
        let nodes = nodes.clone();
        let _ = blocking(&state, move |store, connection| {
            scheduled_previews(store, connection, &nodes, now_ms())
        })
        .await;
    }
}

/// The terrain routes. `config` gives the job store and the nodes a schedule
/// previews; `sector` the plan the per-node filter uses (none: one server).
pub fn routes(config: &BackupConfig, gate: Arc<Gate>, sector: Option<Arc<CompiledMap>>) -> Router {
    let state = TerrainState {
        jobs: config.jobs.clone(),
        gate,
        sector,
    };
    let nodes: Vec<String> = config.vaults().into_iter().map(|(node, _)| node).collect();
    if state.jobs.is_some() && !nodes.is_empty() {
        tokio::spawn(schedule_loop(state.clone(), nodes));
    }
    Router::new()
        .route("/v1/terrain/settings", get(get_settings).put(put_settings))
        .route("/v1/terrain/jobs", post(create_route).get(list_route))
        .route("/v1/terrain/jobs/{id}", get(get_route))
        .with_state(state)
}
