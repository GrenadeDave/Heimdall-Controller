//! Heimdall world migration (lane L6): turn one Space Engineers world into a
//! Heimdall cluster plan, offline.
//!
//! * [`save::read_save`] reads a **copied** save folder (`Sandbox.sbc` and the
//!   XML sector `SANDBOX_0_0_0_.sbs`): planets, asteroid voxel maps, grids,
//!   characters, identities, players and factions.
//! * [`groups::group_grids`] joins grids by mechanical parts, locked
//!   connectors and landing gear (the engine's Physical grouping).
//! * [`propose::propose`] proposes a schema-2 universe plan: one sphere sector
//!   per planet, a root space sector and a General Sector.
//! * [`split::split`] is the dry run: every group, character and loose entity
//!   to exactly one sector, boundary straddlers flagged, totals reconciled.
//! * [`recount::recount`] is the post-reload verifier: a node's copy holds
//!   exactly its share of the split.
//!
//! Slice B adds split execution on **copies**: [`lab`] writes the Backup
//! command list for each boot and checks each receipt, [`characters`] moves
//! free characters off non-owning copies (archived first), [`registry`] seeds
//! the cluster registry, and [`manifest`] proves the original is unchanged.
//! The lab driver is `verification/Test-MigrateLive.ps1`. Nothing here ever
//! writes to the original world.
//!
//! Slice C ([`cluster`]) runs the whole migration for the desktop app's
//! "Create cluster from this world": into the servers Heimdall manages, with
//! a journal and a one-step undo.

pub mod characters;
pub mod cluster;
pub mod departed;
pub mod groups;
mod ids;
pub mod lab;
pub mod manifest;
pub mod plan;
mod ports;
pub mod propose;
pub mod recount;
pub mod registry;
pub mod save;
pub mod split;
mod xml;

pub use groups::{GridGroup, Grouping, group_grids};
pub use plan::{LoadedPlan, load_plan, load_plan_text};
pub use propose::{Proposal, ProposeOptions, propose};
pub use recount::{Recount, recount};
pub use save::{ReadError, SaveWorld, read_save, read_save_text};
pub use split::{
    Decision, Decisions, SplitReport, decisions_from_plan, render_table, set_decision, split,
    split_with,
};

use std::path::Path;

/// Reads a save and proposes a plan in one step, as the editor's
/// "Import existing world…" action does. Returns the plan as pretty JSON, the
/// owner notes and a one-line summary.
pub fn import_for_editor(folder: &Path) -> Result<EditorImport, ReadError> {
    import_for_editor_with(folder, &[])
}

/// As [`import_for_editor`], knowing the owner's servers (first one hosts). A
/// world with no planets is then split between them (L6-07), with sectors
/// already owned by those servers.
pub fn import_for_editor_with(
    folder: &Path,
    servers: &[String],
) -> Result<EditorImport, ReadError> {
    let world = read_save(folder)?;
    let grouping = group_grids(&world);
    let options = ProposeOptions {
        servers: servers.to_vec(),
        ..ProposeOptions::default()
    };
    let proposal = propose(&world, &grouping, &options);
    let plan_json = serde_json::to_string_pretty(&proposal.plan).map_err(|error| ReadError {
        message: format!("Could not write the proposed plan: {error}"),
    })?;
    let summary = format!(
        "Imported \"{}\": {} planets/moons, {} asteroids, {} grids in {} groups ({} blocks), {} characters, {} identities, {} factions. Review the proposed sectors and owners, then save.",
        world.session_name,
        world.planets.len(),
        world.voxel_maps.len(),
        world.grids.len(),
        grouping.groups.len(),
        world.total_blocks(),
        world.characters.len(),
        world.identities.len(),
        world.factions.len()
    );
    Ok(EditorImport {
        plan_json,
        notes: proposal.notes,
        summary,
    })
}

#[derive(Clone, Debug)]
pub struct EditorImport {
    pub plan_json: String,
    pub notes: Vec<String>,
    pub summary: String,
}
