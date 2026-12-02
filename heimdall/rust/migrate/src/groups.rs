//! Grid groups: grids joined by mechanical parts (rotors, pistons, hinges) or
//! by locked connectors and landing gear. This matches the engine's
//! `GridLinkTypeEnum.Physical` grouping that L2's Backup uses by default, so a
//! ship docked to a station moves (and is archived) with that station.

use crate::ids;
use crate::save::{LinkKind, SaveWorld};
use serde::Serialize;
use std::collections::{BTreeMap, BTreeSet};

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct GridGroup {
    /// Lowest grid entity ID in the group: a stable group key.
    #[serde(serialize_with = "ids::ser")]
    pub key: i64,
    /// Indexes into `SaveWorld::grids`, sorted by grid entity ID.
    #[serde(skip)]
    pub members: Vec<usize>,
    #[serde(serialize_with = "ids::ser_vec")]
    pub grid_ids: Vec<i64>,
    pub names: Vec<String>,
    pub blocks: u64,
    pub is_static: bool,
    /// Block-weighted centre of the group, metres.
    pub center: [f64; 3],
    /// The point used for assignment: the largest static grid's block centre
    /// for an anchored group, else `center`.
    pub anchor: [f64; 3],
    /// World-space bounds of all member blocks.
    pub bounds_min: [f64; 3],
    pub bounds_max: [f64; 3],
    /// Radius around `anchor` that contains the bounds.
    pub extent_radius: f64,
    /// Owner identity → owned blocks (falls back to builders when nothing is owned).
    #[serde(serialize_with = "ids::ser_map")]
    pub owners: BTreeMap<i64, u32>,
    pub mechanical_links: u32,
    pub physical_links: u32,
}

#[derive(Clone, Debug, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Grouping {
    pub groups: Vec<GridGroup>,
    /// Link targets that are not a block or grid in this save (for example a
    /// landing gear locked to an asteroid, which is not a grid link).
    pub external_links: u32,
}

struct UnionFind {
    parent: Vec<usize>,
}

impl UnionFind {
    fn new(n: usize) -> Self {
        Self {
            parent: (0..n).collect(),
        }
    }

    fn find(&mut self, mut x: usize) -> usize {
        while self.parent[x] != x {
            self.parent[x] = self.parent[self.parent[x]];
            x = self.parent[x];
        }
        x
    }

    fn union(&mut self, a: usize, b: usize) {
        let (a, b) = (self.find(a), self.find(b));
        if a != b {
            self.parent[a.max(b)] = a.min(b);
        }
    }
}

pub fn group_grids(world: &SaveWorld) -> Grouping {
    let grids = &world.grids;
    let mut by_block: BTreeMap<i64, usize> = BTreeMap::new();
    let mut by_grid: BTreeMap<i64, usize> = BTreeMap::new();
    for (index, grid) in grids.iter().enumerate() {
        by_grid.insert(grid.entity_id, index);
        for block in &grid.block_ids {
            by_block.insert(*block, index);
        }
    }
    let mut sets = UnionFind::new(grids.len());
    let mut external = 0;
    let mut link_counts = vec![(0u32, 0u32); grids.len()];
    for (index, grid) in grids.iter().enumerate() {
        for link in &grid.links {
            let target = by_block.get(&link.target).copied().or_else(|| {
                (link.kind == LinkKind::LandingGear)
                    .then(|| by_grid.get(&link.target).copied())
                    .flatten()
            });
            match target {
                Some(other) if other != index => {
                    sets.union(index, other);
                    if link.kind.is_mechanical() {
                        link_counts[index].0 += 1;
                    } else {
                        link_counts[index].1 += 1;
                    }
                }
                Some(_) => {}
                None => external += 1,
            }
        }
    }

    let mut members: BTreeMap<usize, Vec<usize>> = BTreeMap::new();
    for index in 0..grids.len() {
        members.entry(sets.find(index)).or_default().push(index);
    }

    let mut groups: Vec<GridGroup> = members
        .into_values()
        .map(|mut list| {
            list.sort_by_key(|index| grids[*index].entity_id);
            build_group(world, list, &link_counts)
        })
        .collect();
    groups.sort_by_key(|group| group.key);
    Grouping {
        groups,
        external_links: external,
    }
}

fn build_group(world: &SaveWorld, members: Vec<usize>, link_counts: &[(u32, u32)]) -> GridGroup {
    let grids = &world.grids;
    let mut blocks = 0u64;
    let mut weighted = [0.0f64; 3];
    let mut min = [f64::INFINITY; 3];
    let mut max = [f64::NEG_INFINITY; 3];
    let mut owners: BTreeMap<i64, u32> = BTreeMap::new();
    let mut builders: BTreeMap<i64, u32> = BTreeMap::new();
    let mut anchor_grid: Option<usize> = None;
    let mut mechanical = 0;
    let mut physical = 0;
    for &index in &members {
        let grid = &grids[index];
        let weight = f64::from(grid.blocks.max(1));
        let centroid = grid.block_centroid();
        for axis in 0..3 {
            weighted[axis] += centroid[axis] * weight;
        }
        blocks += u64::from(grid.blocks);
        let (lo, hi) = grid.world_bounds();
        for axis in 0..3 {
            min[axis] = min[axis].min(lo[axis]);
            max[axis] = max[axis].max(hi[axis]);
        }
        for (id, count) in &grid.owners {
            *owners.entry(*id).or_default() += count;
        }
        for (id, count) in &grid.built_by {
            *builders.entry(*id).or_default() += count;
        }
        if grid.is_static && anchor_grid.is_none_or(|current| grids[current].blocks < grid.blocks) {
            anchor_grid = Some(index);
        }
        mechanical += link_counts[index].0;
        physical += link_counts[index].1;
    }
    let total_weight: f64 = members
        .iter()
        .map(|index| f64::from(grids[*index].blocks.max(1)))
        .sum();
    let center = weighted.map(|value| value / total_weight);
    let anchor = anchor_grid
        .map(|index| grids[index].block_centroid())
        .unwrap_or(center);
    let extent_radius = (0..8)
        .map(|corner| {
            let point = [
                if corner & 1 == 0 { min[0] } else { max[0] },
                if corner & 2 == 0 { min[1] } else { max[1] },
                if corner & 4 == 0 { min[2] } else { max[2] },
            ];
            distance(anchor, point)
        })
        .fold(0.0, f64::max);
    if owners.is_empty() {
        owners = builders;
    }
    let names: BTreeSet<String> = members
        .iter()
        .map(|index| grids[*index].name.clone())
        .collect();
    GridGroup {
        key: grids[members[0]].entity_id,
        grid_ids: members
            .iter()
            .map(|index| grids[*index].entity_id)
            .collect(),
        names: names.into_iter().collect(),
        blocks,
        is_static: anchor_grid.is_some(),
        center,
        anchor,
        bounds_min: min,
        bounds_max: max,
        extent_radius,
        owners,
        mechanical_links: mechanical,
        physical_links: physical,
        members,
    }
}

pub fn distance(a: [f64; 3], b: [f64; 3]) -> f64 {
    ((a[0] - b[0]).powi(2) + (a[1] - b[1]).powi(2) + (a[2] - b[2]).powi(2)).sqrt()
}
