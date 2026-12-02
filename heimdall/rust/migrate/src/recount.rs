//! Post-reload recount (a migration verifier). After a node's copy has had
//! the other sectors' grids removed, saved and reloaded, its saved world must
//! hold exactly the grids the split assigned to that node's sectors: nothing
//! missing, nothing extra, the same block counts.

use crate::groups::group_grids;
use crate::ids;
use crate::save::SaveWorld;
use crate::split::{Decisions, split_with};
use heimdall_sector::CompiledMap;
use serde::Serialize;
use std::collections::{BTreeMap, BTreeSet};

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Recount {
    pub node: String,
    pub sectors: Vec<String>,
    pub expected_grids: usize,
    pub present_grids: usize,
    /// Assigned to this node but absent from the copy: data would be lost.
    #[serde(serialize_with = "ids::ser_vec")]
    pub missing: Vec<i64>,
    /// Present in the copy but owned by another node: a duplicate.
    #[serde(serialize_with = "ids::ser_vec")]
    pub unexpected: Vec<i64>,
    /// Present on both sides with a different block count.
    pub block_mismatches: Vec<BlockMismatch>,
    pub expected_blocks: u64,
    pub present_blocks: u64,
    pub ok: bool,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct BlockMismatch {
    #[serde(serialize_with = "ids::ser")]
    pub grid: i64,
    pub expected: u32,
    pub present: u32,
}

/// Compares a node's reloaded copy against the split of the original.
pub fn recount(
    original: &SaveWorld,
    copy: &SaveWorld,
    map: &CompiledMap,
    decisions: &Decisions,
    node: &str,
) -> Recount {
    let report = split_with(original, &group_grids(original), map, decisions);
    let blocks_of: BTreeMap<i64, u32> = original
        .grids
        .iter()
        .map(|grid| (grid.entity_id, grid.blocks))
        .collect();
    let mut sectors = Vec::new();
    let mut expected: BTreeSet<i64> = BTreeSet::new();
    for share in report.sectors.iter().filter(|share| share.owner == node) {
        sectors.push(share.sector_id.clone());
        for group in &share.groups {
            expected.extend(group.grid_ids.iter().copied());
        }
    }
    let present: BTreeMap<i64, u32> = copy
        .grids
        .iter()
        .map(|grid| (grid.entity_id, grid.blocks))
        .collect();
    let missing: Vec<i64> = expected
        .iter()
        .filter(|id| !present.contains_key(id))
        .copied()
        .collect();
    let unexpected: Vec<i64> = present
        .keys()
        .filter(|id| !expected.contains(id))
        .copied()
        .collect();
    let block_mismatches: Vec<BlockMismatch> = expected
        .iter()
        .filter_map(|id| {
            let present = *present.get(id)?;
            let expected = blocks_of.get(id).copied().unwrap_or(0);
            (present != expected).then_some(BlockMismatch {
                grid: *id,
                expected,
                present,
            })
        })
        .collect();
    let expected_blocks = expected
        .iter()
        .map(|id| u64::from(blocks_of.get(id).copied().unwrap_or(0)))
        .sum();
    let present_blocks = present.values().map(|blocks| u64::from(*blocks)).sum();
    let ok = !sectors.is_empty()
        && missing.is_empty()
        && unexpected.is_empty()
        && block_mismatches.is_empty()
        && copy.grids.len() == present.len();
    Recount {
        node: node.into(),
        sectors,
        expected_grids: expected.len(),
        present_grids: present.len(),
        missing,
        unexpected,
        block_mismatches,
        expected_blocks,
        present_blocks,
        ok,
    }
}
