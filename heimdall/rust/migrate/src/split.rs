//! Split plan (dry run): assigns every grid group, character and loose entity
//! of an imported save to exactly one sector of a compiled plan, flags groups
//! whose extent crosses a sector boundary, and reconciles the totals against
//! the source. Nothing here writes a world.

use crate::groups::{GridGroup, Grouping};
use crate::ids;
use crate::save::SaveWorld;
use heimdall_sector::CompiledMap;
use serde::Serialize;
use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;

pub const SPLIT_REPORT_SCHEMA: u32 = 1;

/// Sector ID used for things no sector (and no General Sector) covers.
pub const UNASSIGNED: &str = "(unassigned)";

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SplitReport {
    pub schema: u32,
    pub source: String,
    pub session_name: String,
    pub plan_world: Option<String>,
    pub plan_revision: u64,
    pub sectors: Vec<SectorShare>,
    /// Groups whose extent crosses a sector boundary. Each is still
    /// tentatively assigned by its anchor; the owner confirms or moves it.
    pub straddlers: Vec<Straddler>,
    /// Straddlers with no valid owner decision. `execute` refuses while this
    /// is not empty.
    #[serde(serialize_with = "ids::ser_vec")]
    pub undecided_straddlers: Vec<i64>,
    /// Decisions in the plan that could not be applied (unknown sector, no
    /// General Sector, a group that does not exist).
    pub invalid_decisions: Vec<String>,
    /// Balanced, every straddler decided and every decision valid.
    pub ready_to_execute: bool,
    /// Groups no bounded sector holds: kept by the General Sector, or listed
    /// under `(unassigned)` when the plan has no General Sector.
    #[serde(serialize_with = "ids::ser_vec")]
    pub outside_bounded_sectors: Vec<i64>,
    /// Players whose identity has no character body in the world. They spawn
    /// wherever they first join after the split.
    pub players_without_body: Vec<PlayerRow>,
    pub registry_seed: RegistrySeed,
    pub reconciliation: Reconciliation,
    pub warnings: Vec<String>,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SectorShare {
    pub sector_id: String,
    pub name: String,
    pub owner: String,
    pub general: bool,
    pub groups: Vec<GroupRow>,
    pub grid_count: u32,
    pub blocks: u64,
    pub owners: Vec<OwnerRow>,
    pub characters: Vec<CharacterRow>,
    pub other_entities: BTreeMap<String, u32>,
    /// Asteroid voxel maps whose saved corner lies in this sector. Every copy
    /// keeps every voxel file; this is for information only.
    pub voxel_maps: u32,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct GroupRow {
    #[serde(serialize_with = "ids::ser")]
    pub key: i64,
    pub names: Vec<String>,
    #[serde(serialize_with = "ids::ser_vec")]
    pub grid_ids: Vec<i64>,
    pub blocks: u64,
    pub is_static: bool,
    pub anchor: [f64; 3],
    pub straddler: bool,
    pub main_owner: Option<String>,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct OwnerRow {
    #[serde(serialize_with = "ids::ser")]
    pub identity_id: i64,
    pub name: String,
    pub blocks: u64,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CharacterRow {
    #[serde(serialize_with = "ids::ser")]
    pub entity_id: i64,
    pub name: String,
    #[serde(serialize_with = "ids::ser_opt")]
    pub identity_id: Option<i64>,
    #[serde(serialize_with = "ids::ser_opt")]
    pub seated_on_grid: Option<i64>,
    pub is_player: bool,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PlayerRow {
    pub client_id: String,
    #[serde(serialize_with = "ids::ser")]
    pub identity_id: i64,
    pub name: String,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Straddler {
    #[serde(serialize_with = "ids::ser")]
    pub key: i64,
    pub names: Vec<String>,
    pub blocks: u64,
    pub assigned_sector: String,
    /// Sectors whose boundary passes through the group's extent.
    pub crosses: Vec<String>,
    pub anchor: [f64; 3],
    pub extent_radius: f64,
    /// The owner's decision as applied: `assign <sector>` or `general`.
    pub decision: Option<String>,
}

/// The owner's decision for one group, stored in the plan under
/// `migration.straddlers["<group key>"]`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Decision {
    /// `{"decision": "assign", "sector": "<sector id>"}`
    Assign(String),
    /// `{"decision": "general"}`: keep in the General Sector.
    General,
}

impl Decision {
    pub fn label(&self) -> String {
        match self {
            Self::Assign(sector) => format!("assign {sector}"),
            Self::General => "general".into(),
        }
    }

    fn to_json(&self) -> serde_json::Value {
        match self {
            Self::Assign(sector) => serde_json::json!({ "decision": "assign", "sector": sector }),
            Self::General => serde_json::json!({ "decision": "general" }),
        }
    }
}

pub type Decisions = BTreeMap<i64, Decision>;

/// Reads `migration.straddlers` from a plan. A missing block is no decisions.
pub fn decisions_from_plan(plan: &serde_json::Value) -> Result<Decisions, String> {
    let mut decisions = Decisions::new();
    let Some(entries) = plan.pointer("/migration/straddlers") else {
        return Ok(decisions);
    };
    let entries = entries
        .as_object()
        .ok_or("migration.straddlers must be an object keyed by group key.")?;
    for (key, entry) in entries {
        let group: i64 = key
            .parse()
            .map_err(|_| format!("migration.straddlers: \"{key}\" is not a group key."))?;
        let decision = match entry.get("decision").and_then(|v| v.as_str()) {
            Some("general") => Decision::General,
            Some("assign") => Decision::Assign(
                entry
                    .get("sector")
                    .and_then(|v| v.as_str())
                    .filter(|v| !v.trim().is_empty())
                    .ok_or(format!(
                        "migration.straddlers.{key}: assign needs a sector."
                    ))?
                    .to_string(),
            ),
            _ => {
                return Err(format!(
                    "migration.straddlers.{key}: decision must be \"assign\" or \"general\"."
                ));
            }
        };
        decisions.insert(group, decision);
    }
    Ok(decisions)
}

/// Writes (or replaces) one decision into the plan.
pub fn set_decision(plan: &mut serde_json::Value, group: i64, decision: &Decision) {
    if !plan.get("migration").is_some_and(|v| v.is_object()) {
        plan["migration"] = serde_json::json!({});
    }
    if !plan["migration"]
        .get("straddlers")
        .is_some_and(|v| v.is_object())
    {
        plan["migration"]["straddlers"] = serde_json::json!({});
    }
    plan["migration"]["straddlers"][group.to_string()] = decision.to_json();
}

#[derive(Clone, Debug, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RegistrySeed {
    pub identities: usize,
    pub players: usize,
    pub npc_identities: usize,
    pub factions: usize,
    pub faction_members: usize,
}

#[derive(Clone, Debug, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Reconciliation {
    pub source_grids: usize,
    pub assigned_grids: usize,
    pub source_groups: usize,
    pub assigned_groups: usize,
    pub source_blocks: u64,
    pub assigned_blocks: u64,
    pub source_characters: usize,
    pub placed_characters: usize,
    pub source_other_entities: usize,
    pub placed_other_entities: usize,
    /// Grid entity IDs that appear more than once in the source save.
    #[serde(serialize_with = "ids::ser_vec")]
    pub duplicate_source_ids: Vec<i64>,
    /// Grid IDs assigned to more than one sector (must be empty).
    #[serde(serialize_with = "ids::ser_vec")]
    pub assigned_more_than_once: Vec<i64>,
    /// Grid IDs assigned to no sector (must be empty).
    #[serde(serialize_with = "ids::ser_vec")]
    pub never_assigned: Vec<i64>,
    /// Grids in `(unassigned)` because the plan has no General Sector.
    pub unassigned_grids: usize,
    /// True when every grid is assigned exactly once to a real sector (none
    /// left `(unassigned)`) and all totals match.
    pub balanced: bool,
}

struct Placement {
    sector: String,
    general: bool,
}

fn place(map: &CompiledMap, point: [f64; 3]) -> (Placement, bool) {
    match map.route(point) {
        Some(route) => (
            Placement {
                sector: route.sector_id,
                general: route.general,
            },
            route.contested,
        ),
        None => (
            Placement {
                sector: UNASSIGNED.into(),
                general: false,
            },
            false,
        ),
    }
}

/// Sectors whose boundary passes within `radius` of `point`.
fn crossings(map: &CompiledMap, point: [f64; 3], radius: f64) -> Vec<String> {
    map.sectors
        .iter()
        .filter(|sector| sector.inside_margin(point).abs() < radius)
        .map(|sector| sector.id.clone())
        .collect()
}

/// The dry run with no owner decisions.
pub fn split(world: &SaveWorld, grouping: &Grouping, map: &CompiledMap) -> SplitReport {
    split_with(world, grouping, map, &Decisions::new())
}

/// Applies one decision: the placement, or why it cannot be applied.
fn decided(map: &CompiledMap, decision: &Decision) -> Result<Placement, String> {
    match decision {
        Decision::Assign(sector) => {
            if map.sector(sector).is_some() {
                Ok(Placement {
                    sector: sector.clone(),
                    general: false,
                })
            } else if map.general_sector.as_ref().is_some_and(|g| &g.id == sector) {
                Ok(Placement {
                    sector: sector.clone(),
                    general: true,
                })
            } else {
                Err(format!("sector {sector} is not in the plan"))
            }
        }
        Decision::General => map
            .general_sector
            .as_ref()
            .map(|general| Placement {
                sector: general.id.clone(),
                general: true,
            })
            .ok_or_else(|| "the plan has no General Sector".to_string()),
    }
}

/// The dry run with the owner's decisions applied. A decision overrides the
/// anchor's sector for that group (straddler or not).
pub fn split_with(
    world: &SaveWorld,
    grouping: &Grouping,
    map: &CompiledMap,
    decisions: &Decisions,
) -> SplitReport {
    let mut shares: BTreeMap<String, SectorShare> = BTreeMap::new();
    for sector in &map.sectors {
        shares.insert(
            sector.id.clone(),
            empty_share(&sector.id, &sector.name, &sector.owner, false),
        );
    }
    if let Some(general) = &map.general_sector {
        shares.insert(
            general.id.clone(),
            empty_share(&general.id, &general.name, &general.owner, true),
        );
    }
    let mut owner_blocks: BTreeMap<String, BTreeMap<i64, u64>> = BTreeMap::new();
    let mut straddlers = Vec::new();
    let mut outside = Vec::new();
    let mut group_sector: BTreeMap<i64, String> = BTreeMap::new();
    let mut undecided = Vec::new();
    let mut invalid = Vec::new();
    let keys: BTreeSet<i64> = grouping.groups.iter().map(|g| g.key).collect();
    for key in decisions.keys().filter(|key| !keys.contains(key)) {
        invalid.push(format!("group {key}: no such group in this world"));
    }

    for group in &grouping.groups {
        let (anchored, contested) = place(map, group.anchor);
        let mut placement = anchored;
        let mut applied = None;
        if let Some(decision) = decisions.get(&group.key) {
            match decided(map, decision) {
                Ok(chosen) => {
                    placement = chosen;
                    applied = Some(decision.label());
                }
                Err(reason) => invalid.push(format!("group {}: {reason}", group.key)),
            }
        }
        let mut crosses = crossings(map, group.anchor, group.extent_radius);
        if contested {
            crosses.push(placement.sector.clone());
        }
        crosses.sort();
        crosses.dedup();
        let straddler = !crosses.is_empty();
        if straddler {
            if applied.is_none() {
                undecided.push(group.key);
            }
            straddlers.push(Straddler {
                key: group.key,
                names: group.names.clone(),
                blocks: group.blocks,
                assigned_sector: placement.sector.clone(),
                crosses,
                anchor: group.anchor,
                extent_radius: group.extent_radius,
                decision: applied.clone(),
            });
        }
        if placement.general || placement.sector == UNASSIGNED {
            outside.push(group.key);
        }
        for grid_index in &group.members {
            group_sector.insert(world.grids[*grid_index].entity_id, placement.sector.clone());
        }
        let share = share_for(&mut shares, &placement);
        share.grid_count += group.members.len() as u32;
        share.blocks += group.blocks;
        share.groups.push(group_row(world, group, straddler));
        let owners = owner_blocks.entry(placement.sector.clone()).or_default();
        for (id, blocks) in &group.owners {
            *owners.entry(*id).or_default() += u64::from(*blocks);
        }
    }

    let player_identities: BTreeSet<i64> = world.players.iter().map(|p| p.identity_id).collect();
    let mut placed_characters = 0;
    for character in &world.characters {
        let placement = match character
            .seated_on_grid
            .and_then(|grid| group_sector.get(&grid))
        {
            Some(sector) => Placement {
                general: map
                    .general_sector
                    .as_ref()
                    .is_some_and(|general| &general.id == sector),
                sector: sector.clone(),
            },
            None => place(map, character.position).0,
        };
        placed_characters += 1;
        share_for(&mut shares, &placement)
            .characters
            .push(CharacterRow {
                entity_id: character.entity_id,
                name: character.name.clone(),
                identity_id: character.identity_id,
                seated_on_grid: character.seated_on_grid,
                is_player: character
                    .identity_id
                    .is_some_and(|id| player_identities.contains(&id)),
            });
    }

    let mut placed_other = 0;
    for other in &world.other_entities {
        let placement = place(map, other.position).0;
        placed_other += 1;
        *share_for(&mut shares, &placement)
            .other_entities
            .entry(other.kind.clone())
            .or_default() += 1;
    }
    for voxel in &world.voxel_maps {
        let placement = place(map, voxel.position).0;
        share_for(&mut shares, &placement).voxel_maps += 1;
    }

    for (sector, owners) in owner_blocks {
        if let Some(share) = shares.get_mut(&sector) {
            let mut rows: Vec<OwnerRow> = owners
                .into_iter()
                .map(|(identity_id, blocks)| OwnerRow {
                    identity_id,
                    name: world.identity_name(identity_id).unwrap_or("").to_string(),
                    blocks,
                })
                .collect();
            rows.sort_by(|a, b| {
                b.blocks
                    .cmp(&a.blocks)
                    .then(a.identity_id.cmp(&b.identity_id))
            });
            share.owners = rows;
        }
    }

    let bodied: BTreeSet<i64> = world
        .characters
        .iter()
        .filter_map(|character| character.identity_id)
        .collect();
    let players_without_body = world
        .players
        .iter()
        .filter(|player| !bodied.contains(&player.identity_id))
        .map(|player| PlayerRow {
            client_id: player.client_id.clone(),
            identity_id: player.identity_id,
            name: player.name.clone(),
        })
        .collect();

    let sectors: Vec<SectorShare> = shares.into_values().collect();
    let reconciliation = reconcile(world, grouping, &sectors, placed_characters, placed_other);
    let mut warnings = world.warnings.clone();
    if grouping.external_links > 0 {
        warnings.push(format!(
            "{} link reference(s) point outside the grid list (for example landing gear locked to an asteroid or planet); they do not join groups.",
            grouping.external_links
        ));
    }
    let ready_to_execute = reconciliation.balanced && undecided.is_empty() && invalid.is_empty();
    SplitReport {
        schema: SPLIT_REPORT_SCHEMA,
        source: world.source.clone(),
        session_name: world.session_name.clone(),
        plan_world: map.world.as_ref().map(|world| world.id.clone()),
        plan_revision: map.revision,
        sectors,
        straddlers,
        undecided_straddlers: undecided,
        invalid_decisions: invalid,
        ready_to_execute,
        outside_bounded_sectors: outside,
        players_without_body,
        registry_seed: RegistrySeed {
            identities: world.identities.len(),
            players: world.players.len(),
            npc_identities: world.npc_identities.len(),
            factions: world.factions.len(),
            faction_members: world.factions.iter().map(|f| f.members.len()).sum(),
        },
        reconciliation,
        warnings,
    }
}

fn empty_share(id: &str, name: &str, owner: &str, general: bool) -> SectorShare {
    SectorShare {
        sector_id: id.into(),
        name: name.into(),
        owner: owner.into(),
        general,
        groups: Vec::new(),
        grid_count: 0,
        blocks: 0,
        owners: Vec::new(),
        characters: Vec::new(),
        other_entities: BTreeMap::new(),
        voxel_maps: 0,
    }
}

fn share_for<'a>(
    shares: &'a mut BTreeMap<String, SectorShare>,
    placement: &Placement,
) -> &'a mut SectorShare {
    shares
        .entry(placement.sector.clone())
        .or_insert_with(|| empty_share(&placement.sector, "Not covered by the plan", "", false))
}

fn group_row(world: &SaveWorld, group: &GridGroup, straddler: bool) -> GroupRow {
    let main_owner = group
        .owners
        .iter()
        .max_by(|a, b| a.1.cmp(b.1).then(b.0.cmp(a.0)))
        .map(|(id, _)| {
            world
                .identity_name(*id)
                .map(str::to_string)
                .unwrap_or_else(|| id.to_string())
        });
    GroupRow {
        key: group.key,
        names: group.names.clone(),
        grid_ids: group.grid_ids.clone(),
        blocks: group.blocks,
        is_static: group.is_static,
        anchor: group.anchor,
        straddler,
        main_owner,
    }
}

fn reconcile(
    world: &SaveWorld,
    grouping: &Grouping,
    sectors: &[SectorShare],
    placed_characters: usize,
    placed_other: usize,
) -> Reconciliation {
    let mut source_seen = BTreeSet::new();
    let mut duplicate_source_ids = Vec::new();
    for grid in &world.grids {
        if !source_seen.insert(grid.entity_id) {
            duplicate_source_ids.push(grid.entity_id);
        }
    }
    let mut counts: BTreeMap<i64, u32> = BTreeMap::new();
    let mut assigned_grids = 0;
    let mut assigned_groups = 0;
    let mut assigned_blocks = 0;
    let mut unassigned_grids = 0;
    for share in sectors {
        assigned_groups += share.groups.len();
        assigned_blocks += share.blocks;
        for group in &share.groups {
            for id in &group.grid_ids {
                *counts.entry(*id).or_default() += 1;
                assigned_grids += 1;
                if share.sector_id == UNASSIGNED {
                    unassigned_grids += 1;
                }
            }
        }
    }
    // A grid ID duplicated in the source is legitimately counted twice.
    let mut source_counts: BTreeMap<i64, u32> = BTreeMap::new();
    for grid in &world.grids {
        *source_counts.entry(grid.entity_id).or_default() += 1;
    }
    let assigned_more_than_once: Vec<i64> = counts
        .iter()
        .filter(|(id, count)| **count > source_counts.get(id).copied().unwrap_or(0))
        .map(|(id, _)| *id)
        .collect();
    let never_assigned: Vec<i64> = source_counts
        .keys()
        .filter(|id| !counts.contains_key(id))
        .copied()
        .collect();
    let source_blocks = world.total_blocks();
    let balanced = assigned_grids == world.grids.len()
        && assigned_groups == grouping.groups.len()
        && assigned_blocks == source_blocks
        && placed_characters == world.characters.len()
        && placed_other == world.other_entities.len()
        && duplicate_source_ids.is_empty()
        && assigned_more_than_once.is_empty()
        && never_assigned.is_empty()
        && unassigned_grids == 0;
    Reconciliation {
        source_grids: world.grids.len(),
        assigned_grids,
        source_groups: grouping.groups.len(),
        assigned_groups,
        source_blocks,
        assigned_blocks,
        source_characters: world.characters.len(),
        placed_characters,
        source_other_entities: world.other_entities.len(),
        placed_other_entities: placed_other,
        duplicate_source_ids,
        assigned_more_than_once,
        never_assigned,
        unassigned_grids,
        balanced,
    }
}

/// A plain-text table of the report for the terminal and the report file.
pub fn render_table(report: &SplitReport) -> String {
    let mut out = String::new();
    let _ = writeln!(
        out,
        "Split plan (dry run) for \"{}\" — plan world {}, revision {}",
        report.session_name,
        report.plan_world.as_deref().unwrap_or("-"),
        report.plan_revision
    );
    let _ = writeln!(out);
    let _ = writeln!(
        out,
        "{:<24} {:<20} {:>7} {:>6} {:>8} {:>6} {:>6}  top owners",
        "sector", "owner node", "groups", "grids", "blocks", "chars", "other"
    );
    for share in &report.sectors {
        let others: u32 = share.other_entities.values().sum();
        let owners: Vec<String> = share
            .owners
            .iter()
            .take(3)
            .map(|row| {
                let name = if row.name.is_empty() {
                    row.identity_id.to_string()
                } else {
                    row.name.clone()
                };
                format!("{name} ({})", row.blocks)
            })
            .collect();
        let label = if share.general {
            format!("{} (general)", share.sector_id)
        } else {
            share.sector_id.clone()
        };
        let _ = writeln!(
            out,
            "{:<24} {:<20} {:>7} {:>6} {:>8} {:>6} {:>6}  {}",
            label,
            share.owner,
            share.groups.len(),
            share.grid_count,
            share.blocks,
            share.characters.len(),
            others,
            owners.join(", ")
        );
    }
    let _ = writeln!(out);
    if report.straddlers.is_empty() {
        let _ = writeln!(out, "Boundary straddlers: none.");
    } else {
        let _ = writeln!(out, "Boundary straddlers (owner decides):");
        for s in &report.straddlers {
            let _ = writeln!(
                out,
                "  group {} [{}] {} blocks, extent {:.0} m: assigned {}, crosses {} - {}",
                s.key,
                s.names.join(", "),
                s.blocks,
                s.extent_radius,
                s.assigned_sector,
                s.crosses.join(", "),
                match &s.decision {
                    Some(decision) => format!("decided: {decision}"),
                    None => "UNDECIDED".into(),
                }
            );
        }
    }
    let _ = writeln!(
        out,
        "Groups outside every bounded sector: {}",
        report.outside_bounded_sectors.len()
    );
    let _ = writeln!(
        out,
        "Players with no character body (spawn where they first join): {}",
        report.players_without_body.len()
    );
    let seed = &report.registry_seed;
    let _ = writeln!(
        out,
        "Registry seed: {} identities ({} players, {} NPC), {} factions, {} faction members",
        seed.identities, seed.players, seed.npc_identities, seed.factions, seed.faction_members
    );
    let r = &report.reconciliation;
    let _ = writeln!(out);
    let _ = writeln!(
        out,
        "Reconciliation: grids {}/{}, groups {}/{}, blocks {}/{}, characters {}/{}, other entities {}/{}",
        r.assigned_grids,
        r.source_grids,
        r.assigned_groups,
        r.source_groups,
        r.assigned_blocks,
        r.source_blocks,
        r.placed_characters,
        r.source_characters,
        r.placed_other_entities,
        r.source_other_entities
    );
    let _ = writeln!(
        out,
        "  duplicates in source: {}, assigned more than once: {}, never assigned: {}, unassigned (no General Sector): {}",
        r.duplicate_source_ids.len(),
        r.assigned_more_than_once.len(),
        r.never_assigned.len(),
        r.unassigned_grids
    );
    let _ = writeln!(
        out,
        "  {}",
        if r.balanced {
            "BALANCED: every grid is assigned exactly once and totals match the source."
        } else {
            "NOT BALANCED: resolve the lists above before any split."
        }
    );
    for invalid in &report.invalid_decisions {
        let _ = writeln!(out, "invalid decision: {invalid}");
    }
    let _ = writeln!(
        out,
        "  {}",
        if report.ready_to_execute {
            "READY TO EXECUTE: balanced, every straddler decided."
        } else {
            "NOT READY TO EXECUTE: balance it and decide every straddler first."
        }
    );
    for warning in &report.warnings {
        let _ = writeln!(out, "warning: {warning}");
    }
    out
}
