//! Dry-run assignment of a copied universe's entities to sectors.
//!
//! This is the inspectable half of R06.14: every source entity is either
//! assigned, reported as an orphan, or rejected as a duplicate ID. A point on
//! a touching boundary is assigned deterministically but also reported as a
//! collision for operator review. Nothing here writes a world, changes an
//! entity, or claims rollback; those remain host operations.

use crate::CompiledMap;
use std::collections::BTreeSet;

#[derive(Clone, Debug, PartialEq)]
pub struct ImportedEntity {
    pub id: u64,
    pub position: [f64; 3],
}

#[derive(Clone, Debug, PartialEq)]
pub struct AssignedEntity {
    pub id: u64,
    pub sector_id: String,
    pub owner: String,
    pub node_index: u8,
    pub contested: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub struct ImportReport {
    pub source_count: usize,
    pub assigned: Vec<AssignedEntity>,
    pub orphans: Vec<u64>,
    pub duplicates: Vec<u64>,
    pub boundary_collisions: Vec<u64>,
}

impl ImportReport {
    /// Every source row is accounted for exactly once. Boundary collisions are
    /// also assigned, so they are a warning set, not a fourth count.
    pub fn reconciles(&self) -> bool {
        self.source_count == self.assigned.len() + self.orphans.len() + self.duplicates.len()
    }

    pub fn is_clean(&self) -> bool {
        self.reconciles()
            && self.orphans.is_empty()
            && self.duplicates.is_empty()
            && self.boundary_collisions.is_empty()
    }
}

pub fn import_report(map: &CompiledMap, entities: &[ImportedEntity]) -> ImportReport {
    let mut seen = BTreeSet::new();
    let mut assigned = Vec::new();
    let mut orphans = Vec::new();
    let mut duplicates = Vec::new();
    let mut boundary_collisions = Vec::new();

    for entity in entities {
        if !seen.insert(entity.id) {
            duplicates.push(entity.id);
            continue;
        }
        if !entity.position.iter().all(|value| value.is_finite()) {
            orphans.push(entity.id);
            continue;
        }
        match map.route(entity.position) {
            Some(route) => {
                if route.contested {
                    boundary_collisions.push(entity.id);
                }
                assigned.push(AssignedEntity {
                    id: entity.id,
                    sector_id: route.sector_id,
                    owner: route.owner,
                    node_index: route.node_index,
                    contested: route.contested,
                });
            }
            None => orphans.push(entity.id),
        }
    }

    assigned.sort_by_key(|entity| entity.id);
    orphans.sort_unstable();
    duplicates.sort_unstable();
    boundary_collisions.sort_unstable();

    ImportReport {
        source_count: entities.len(),
        assigned,
        orphans,
        duplicates,
        boundary_collisions,
    }
}
