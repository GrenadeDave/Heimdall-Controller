//! Versioned sector topology for the routing layer.
//!
//! The browser universe editor authors a plan in kilometres. This crate
//! validates that plan, converts it to metres exactly once, assigns each owner
//! a stable node index, and resolves a world point to one sector. It does not
//! touch a game process and it does not grant write authority.

pub mod gate;
pub mod import;
pub mod travel;
pub mod world_gate;

use serde::Deserialize;
use std::collections::{BTreeMap, BTreeSet};

pub use gate::{
    AdmissionContext, AdmittedReservation, ArrivalReservation, Gate, GateAdmissionRefusal,
    GateRefusal, GateRequest, RESERVATION_SCHEMA_VERSION, ReservationBook, ReservationSnapshot,
};
pub use import::{AssignedEntity, ImportReport, ImportedEntity, import_report};
pub use travel::{BoundaryTracker, Crossing, EntryTracker};
pub use world_gate::{
    GateDirection, GateEndpoint, HandoffKind, SyncGroup, SyncGroupId, SyncMode,
    WORLD_RESERVATION_SCHEMA_VERSION, WorldDefinition, WorldFrames, WorldGate, WorldGateAdmission,
    WorldGateContext, WorldGateRefusal, WorldGateRequest, WorldId, WorldRegistry, WorldReservation,
    WorldReservationBook, WorldReservationSnapshot, WorldRevisions,
};

/// The compiled map format. A change to the meaning of a field requires a new
/// version; callers must not guess at an unknown map.
/// Highest compiled-map schema understood by this crate. A flat schema-v1
/// plan keeps compiled schema 1; an explicit topology plan compiles as 2.
pub const MAP_SCHEMA_VERSION: u32 = 2;
pub const MAX_ITEMS: usize = 250;
pub const MAX_NODES: usize = 255;
const MAX_COORD_KM: f64 = 10_000_000.0;

/// The authored plan accepted by the existing setup wizard and universe editor.
#[derive(Debug, Deserialize)]
pub struct ServerPlan {
    #[serde(rename = "schemaVersion")]
    pub schema_version: u32,
    pub units: String,
    /// Required by schema 2; absent in legacy flat plans.
    #[serde(default)]
    pub world: Option<World>,
    pub host: Host,
    pub universe: Universe,
}

#[derive(Clone, Debug, Deserialize, PartialEq)]
pub struct World {
    pub id: String,
    pub name: String,
}

#[derive(Debug, Deserialize)]
pub struct Host {
    #[serde(rename = "nodeId")]
    pub node_id: String,
}

#[derive(Debug, Deserialize)]
pub struct Universe {
    pub bodies: Vec<Body>,
    pub sectors: Vec<Sector>,
    /// The catch-all is deliberately separate from the bounded sector list.
    /// It has no geometry and is never a parent.
    #[serde(default, rename = "generalSector", alias = "general_sector")]
    pub general_sector: Option<GeneralSector>,
}

#[derive(Debug, Deserialize)]
pub struct Body {
    pub id: String,
    pub kind: String,
    pub name: String,
    pub position: [f64; 3],
    pub radius: f64,
    #[serde(default)]
    pub definition: Option<String>,
    #[serde(default)]
    pub seed: Option<i64>,
}

#[derive(Debug, Deserialize)]
pub struct Sector {
    pub id: String,
    /// Geometry kind. Schema 2 still supports only `sphere` and `box`.
    pub kind: String,
    pub name: String,
    pub owner: String,
    pub position: [f64; 3],
    #[serde(default)]
    pub radius: f64,
    #[serde(default)]
    pub size: Option<[f64; 3]>,
    /// Optional in schema 1. Schema 2 requires an explicit role.
    #[serde(default)]
    pub role: Option<String>,
    /// Optional in schema 1. Schema 2 uses this explicit parent reference.
    #[serde(default)]
    pub parent: Option<String>,
    /// Optional world assertion. If present in schema 2 it must match the plan
    /// world; parent and child membership are therefore in the same world.
    #[serde(default)]
    pub world: Option<String>,
}

#[derive(Clone, Debug, Deserialize, PartialEq)]
pub struct GeneralSector {
    pub id: String,
    pub name: String,
    pub owner: String,
    /// Required by schema 2 when a General Sector is configured.
    #[serde(default)]
    pub world: Option<String>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Diagnostic {
    pub code: &'static str,
    pub path: String,
    pub message: String,
}

impl Diagnostic {
    fn error(code: &'static str, path: &str, message: String) -> Self {
        Self {
            code,
            path: path.into(),
            message,
        }
    }

    fn warning(code: &'static str, path: &str, message: String) -> Self {
        Self {
            code,
            path: path.into(),
            message,
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct NodeMapping {
    /// Stable cluster node identity from the authored plan.
    pub id: String,
    /// Wire-compatible ordinal, 1–255, assigned by sorted node ID.
    pub index: u8,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Shape {
    Sphere { radius: f64 },
    Box { half_extents: [f64; 3] },
}

impl Shape {
    /// Axis-aligned bounds in metres. Candidate selection checks these before
    /// the exact shape predicate.
    pub fn bounds(&self, center: [f64; 3]) -> Bounds {
        match self {
            Self::Sphere { radius } => Bounds {
                min: center.map(|value| value - radius),
                max: center.map(|value| value + radius),
            },
            Self::Box { half_extents } => Bounds {
                min: [
                    center[0] - half_extents[0],
                    center[1] - half_extents[1],
                    center[2] - half_extents[2],
                ],
                max: [
                    center[0] + half_extents[0],
                    center[1] + half_extents[1],
                    center[2] + half_extents[2],
                ],
            },
        }
    }

    /// True when every point of `child` is strictly inside this shape. Strict
    /// means a child may not touch its parent's boundary; sibling boundaries
    /// are validated separately and may touch.
    fn strictly_contains(&self, center: [f64; 3], child: &Shape, child_center: [f64; 3]) -> bool {
        match (self, child) {
            (
                Self::Sphere { radius },
                Self::Sphere {
                    radius: child_radius,
                },
            ) => distance(center, child_center) + child_radius < *radius,
            (
                Self::Box { half_extents },
                Self::Box {
                    half_extents: child_extents,
                },
            ) => (0..3).all(|axis| {
                (child_center[axis] - center[axis]).abs() + child_extents[axis] < half_extents[axis]
            }),
            (
                Self::Box { half_extents },
                Self::Sphere {
                    radius: child_radius,
                },
            ) => (0..3).all(|axis| {
                (child_center[axis] - center[axis]).abs() + child_radius < half_extents[axis]
            }),
            (
                Self::Sphere { radius },
                Self::Box {
                    half_extents: child_extents,
                },
            ) => {
                (0..3)
                    .map(|axis| {
                        let reach = (child_center[axis] - center[axis]).abs() + child_extents[axis];
                        reach * reach
                    })
                    .sum::<f64>()
                    < radius * radius
            }
        }
    }

    fn contains(&self, point: [f64; 3], center: [f64; 3]) -> bool {
        match self {
            Self::Sphere { radius } => distance_squared(center, point) <= square(*radius),
            Self::Box { half_extents } => {
                (0..3).all(|axis| (point[axis] - center[axis]).abs() <= half_extents[axis])
            }
        }
    }

    fn contains_body(&self, body_center: [f64; 3], body_radius: f64, center: [f64; 3]) -> bool {
        match self {
            Self::Sphere { radius } => {
                *radius >= body_radius
                    && distance_squared(center, body_center) <= square(radius - body_radius)
            }
            Self::Box { half_extents } => (0..3).all(|axis| {
                (body_center[axis] - center[axis]).abs() + body_radius <= half_extents[axis]
            }),
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SectorRole {
    Space,
    Planet,
    Moon,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Bounds {
    pub min: [f64; 3],
    pub max: [f64; 3],
}

impl Bounds {
    pub fn contains(&self, point: [f64; 3]) -> bool {
        (0..3).all(|axis| point[axis] >= self.min[axis] && point[axis] <= self.max[axis])
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct CompiledSector {
    pub id: String,
    /// Authored display name, retained for read models such as Atlas. The ID
    /// remains the stable identity and the routing tie-break.
    pub name: String,
    pub shape: Shape,
    /// Centre in metres, converted once at the plan boundary.
    pub center: [f64; 3],
    pub owner: String,
    pub node_index: u8,
    pub role: SectorRole,
    pub parent: Option<String>,
    /// Depth from a root sector. Flat schema-1 sectors are depth 0.
    pub depth: u32,
    /// Precomputed axis-aligned bounds for candidate selection.
    pub bounds: Bounds,
}

impl CompiledSector {
    pub fn contains_point(&self, point: [f64; 3]) -> bool {
        self.bounds.contains(point) && self.shape.contains(point, self.center)
    }

    /// Signed distance from the point to this sector's boundary in metres.
    /// Negative means outside. A point exactly on the boundary is zero.
    pub fn inside_margin(&self, point: [f64; 3]) -> f64 {
        match &self.shape {
            Shape::Sphere { radius } => {
                radius
                    - ((0..3)
                        .map(|axis| (point[axis] - self.center[axis]).powi(2))
                        .sum::<f64>())
                    .sqrt()
            }
            Shape::Box { half_extents } => (0..3)
                .map(|axis| half_extents[axis] - (point[axis] - self.center[axis]).abs())
                .fold(f64::INFINITY, f64::min),
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct CompiledWorld {
    pub id: String,
    pub name: String,
}

#[derive(Clone, Debug, PartialEq)]
pub struct CompiledGeneralSector {
    pub id: String,
    pub name: String,
    pub owner: String,
    pub node_index: u8,
    pub world: String,
}

#[derive(Clone, Debug, PartialEq)]
pub struct CompiledMap {
    pub schema_version: u32,
    /// Monotonic topology revision. Admission must compare this value before
    /// fencing a source; a map with an unknown revision cannot authorize work.
    pub revision: u64,
    pub units: String,
    pub root_node: String,
    pub root_sector: String,
    pub world: Option<CompiledWorld>,
    /// A catch-all never competes with a bounded sector. It is returned only
    /// when no bounded sector owns the point.
    pub general_sector: Option<CompiledGeneralSector>,
    pub nodes: Vec<NodeMapping>,
    /// Sorted by sector ID so identical input yields identical output and the
    /// boundary tie-break does not depend on JSON array order.
    pub sectors: Vec<CompiledSector>,
    pub bodies: Vec<CompiledBody>,
}

impl CompiledMap {
    /// Resolve a point and apply the pre-fence destination policy. Completion
    /// order is deliberate: stale topology and uncovered points are decided
    /// before node availability, and availability is decided before build or
    /// content compatibility. No source state is touched here.
    pub fn admit(
        &self,
        point: [f64; 3],
        topology_revision: u64,
        required_build: &str,
        required_content: [u8; 32],
        nodes: &[NodeState],
    ) -> Result<Admission, AdmissionRefusal> {
        if topology_revision != self.revision {
            return Err(AdmissionRefusal::TopologyChanged);
        }
        let route = self.route(point).ok_or(AdmissionRefusal::Uncovered)?;
        let node = nodes
            .iter()
            .find(|node| node.id == route.owner)
            .ok_or(AdmissionRefusal::UnknownNode)?;
        if !node.online {
            return Err(AdmissionRefusal::Offline);
        }
        if node.draining {
            return Err(AdmissionRefusal::Draining);
        }
        if node.active >= node.capacity {
            return Err(AdmissionRefusal::Full);
        }
        if node.build != required_build {
            return Err(AdmissionRefusal::BuildMismatch);
        }
        if node.content != required_content {
            return Err(AdmissionRefusal::ContentMismatch);
        }
        Ok(Admission {
            node: route.owner.clone(),
            route,
            active: node.active,
            capacity: node.capacity,
        })
    }

    pub fn node(&self, id: &str) -> Option<&NodeMapping> {
        self.nodes.iter().find(|node| node.id == id)
    }

    pub fn sector(&self, id: &str) -> Option<&CompiledSector> {
        self.sectors.iter().find(|sector| sector.id == id)
    }

    /// Resolve a point to the deepest containing sector, then the lowest ID
    /// at that depth. Touching sibling boundaries are legal and are marked
    /// contested; a parent/child overlap is not contested because the child is
    /// deeper. The General Sector is returned only when no bounded sector
    /// contains the point.
    pub fn route(&self, point: [f64; 3]) -> Option<Route> {
        if !point.iter().all(|value| value.is_finite()) {
            return None;
        }
        let mut candidates: Vec<&CompiledSector> = self
            .sectors
            .iter()
            .filter(|sector| sector.contains_point(point))
            .collect();
        if candidates.is_empty() {
            let general = self.general_sector.as_ref()?;
            return Some(Route {
                sector_id: general.id.clone(),
                owner: general.owner.clone(),
                node_index: general.node_index,
                contested: false,
                general: true,
            });
        }
        let deepest = candidates
            .iter()
            .map(|sector| sector.depth)
            .max()
            .expect("candidates are non-empty");
        candidates.retain(|sector| sector.depth == deepest);
        candidates.sort_by(|left, right| left.id.cmp(&right.id));
        let sector = candidates.first()?;
        Some(Route {
            sector_id: sector.id.clone(),
            owner: sector.owner.clone(),
            node_index: sector.node_index,
            contested: candidates.len() > 1,
            general: false,
        })
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Route {
    pub sector_id: String,
    pub owner: String,
    pub node_index: u8,
    pub contested: bool,
    /// True only for the separately configured catch-all.
    pub general: bool,
}

/// Caller-supplied destination state. `active` is the number of reservations
/// already admitted; this policy never mutates it. A successful admission is
/// not a reservation until the caller persists it.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct NodeState {
    pub id: String,
    pub online: bool,
    pub draining: bool,
    pub capacity: u32,
    pub active: u32,
    pub build: String,
    pub content: [u8; 32],
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum AdmissionRefusal {
    TopologyChanged,
    Uncovered,
    UnknownNode,
    Offline,
    Draining,
    Full,
    BuildMismatch,
    ContentMismatch,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Admission {
    pub route: Route,
    pub node: String,
    pub active: u32,
    pub capacity: u32,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Compiled {
    pub map: CompiledMap,
    pub warnings: Vec<Diagnostic>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct CompiledBody {
    pub id: String,
    pub name: String,
    pub kind: String,
    pub center: [f64; 3],
    pub radius: f64,
    pub definition: Option<String>,
    pub seed: Option<i64>,
}

pub fn compile_json(input: &str, revision: u64) -> Result<Compiled, Vec<Diagnostic>> {
    let plan: ServerPlan = serde_json::from_str(input).map_err(|error| {
        vec![Diagnostic::error(
            "invalid-json",
            &format!("line {}, column {}", error.line(), error.column()),
            "The plan has invalid JSON or a missing or wrongly typed field.".into(),
        )]
    })?;
    compile(&plan, revision)
}

pub fn compile(plan: &ServerPlan, revision: u64) -> Result<Compiled, Vec<Diagnostic>> {
    let mut errors = Vec::new();
    let mut warnings = Vec::new();

    if revision == 0 {
        errors.push(Diagnostic::error(
            "revision",
            "$.revision",
            "A compiled map needs a positive topology revision.".into(),
        ));
    }
    if !matches!(plan.schema_version, 1 | 2) || plan.units != "km" {
        errors.push(Diagnostic::error(
            "schema",
            "$",
            "Expected a server plan with schemaVersion 1 or 2 and units km.".into(),
        ));
        return Err(errors);
    }
    let uses_nested = plan.world.is_some()
        || plan.universe.general_sector.is_some()
        || plan.universe.sectors.iter().any(|sector| {
            sector.parent.is_some() || sector.role.is_some() || sector.world.is_some()
        });
    if plan.schema_version == 1 && uses_nested {
        errors.push(Diagnostic::error(
            "schema",
            "$",
            "Nested sectors, roles and a General Sector require schemaVersion 2.".into(),
        ));
        return Err(errors);
    }
    let world_id = plan
        .world
        .as_ref()
        .map(|world| world.id.as_str())
        .unwrap_or("");
    if plan.schema_version == 2 {
        let valid_world = plan
            .world
            .as_ref()
            .is_some_and(|world| valid_text(&world.id, 64) && valid_text(&world.name, 4096));
        if !valid_world {
            errors.push(Diagnostic::error(
                "world",
                "$.world",
                "Schema 2 requires a non-empty world ID and name.".into(),
            ));
        }
    }
    if !valid_node(&plan.host.node_id) {
        errors.push(Diagnostic::error(
            "host",
            "$.host.nodeId",
            "A host requires a valid node ID.".into(),
        ));
    }
    if plan.universe.bodies.is_empty() || plan.universe.bodies.len() > MAX_ITEMS {
        errors.push(Diagnostic::error(
            "bodies",
            "$.universe.bodies",
            "Expected 1–250 bodies.".into(),
        ));
    }
    if plan.universe.sectors.is_empty() || plan.universe.sectors.len() > MAX_ITEMS {
        errors.push(Diagnostic::error(
            "sectors",
            "$.universe.sectors",
            "Expected 1–250 sectors.".into(),
        ));
        return Err(errors);
    }

    let mut ids = BTreeSet::new();
    for (index, body) in plan.universe.bodies.iter().enumerate() {
        let path = format!("$.universe.bodies[{index}]");
        if !valid_text(&body.id, 64) || !valid_text(&body.name, 4096) {
            errors.push(Diagnostic::error(
                "body",
                &path,
                "A body requires an ID and a name.".into(),
            ));
        } else if !ids.insert(body.id.clone()) {
            errors.push(Diagnostic::error(
                "duplicate-id",
                &path,
                format!("Body ID {} is already used.", body.id),
            ));
        }
        if !matches!(body.kind.as_str(), "planet" | "moon")
            || !valid_position(body.position)
            || !valid_radius(body.radius)
        {
            errors.push(Diagnostic::error(
                "body",
                &path,
                "A body requires kind planet or moon, finite coordinates and a positive radius."
                    .into(),
            ));
        }
    }

    for (index, sector) in plan.universe.sectors.iter().enumerate() {
        let path = format!("$.universe.sectors[{index}]");
        if !valid_text(&sector.id, 64) || !valid_text(&sector.name, 4096) {
            errors.push(Diagnostic::error(
                "sector",
                &path,
                "A sector requires an ID and a name.".into(),
            ));
        } else if !ids.insert(sector.id.clone()) {
            errors.push(Diagnostic::error(
                "duplicate-id",
                &path,
                format!("Sector ID {} is already used.", sector.id),
            ));
        }
        if !valid_node(&sector.owner) {
            errors.push(Diagnostic::error(
                "owner",
                &path,
                "A sector requires a valid owner node ID.".into(),
            ));
        }
        if !valid_position(sector.position) {
            errors.push(Diagnostic::error(
                "sector",
                &path,
                "Sector coordinates must be finite and within the plan bounds.".into(),
            ));
        }
        match sector.kind.as_str() {
            "sphere" if !valid_radius(sector.radius) => errors.push(Diagnostic::error(
                "sector",
                &path,
                "A spherical sector requires a positive radius.".into(),
            )),
            "box" if !sector.size.is_some_and(valid_size) => errors.push(Diagnostic::error(
                "sector",
                &path,
                "A box sector requires three positive dimensions.".into(),
            )),
            "sphere" | "box" => {}
            _ => errors.push(Diagnostic::error(
                "sector",
                &path,
                "A sector kind must be sphere or box.".into(),
            )),
        }
        if plan.schema_version == 2 {
            if !matches!(
                sector.role.as_deref(),
                Some("space") | Some("planet") | Some("moon")
            ) {
                errors.push(Diagnostic::error(
                    "sector-role",
                    &path,
                    "A schema-2 sector role must be space, planet or moon.".into(),
                ));
            }
            if sector
                .parent
                .as_deref()
                .is_some_and(|parent| !valid_text(parent, 64))
            {
                errors.push(Diagnostic::error(
                    "parent",
                    &path,
                    "A sector parent reference must be a non-empty ID.".into(),
                ));
            }
            if sector
                .world
                .as_deref()
                .is_some_and(|world| world != world_id)
            {
                errors.push(Diagnostic::error(
                    "world-mismatch",
                    &path,
                    "A sector world must match the plan world.".into(),
                ));
            }
        }
    }

    if plan.schema_version == 2
        && let Some(general) = &plan.universe.general_sector
    {
        let path = "$.universe.generalSector";
        if !valid_text(&general.id, 64) || !valid_text(&general.name, 4096) {
            errors.push(Diagnostic::error(
                "general",
                path,
                "A General Sector requires an ID and a name.".into(),
            ));
        } else if !ids.insert(general.id.clone()) {
            errors.push(Diagnostic::error(
                "duplicate-id",
                path,
                format!("General Sector ID {} is already used.", general.id),
            ));
        }
        if !valid_node(&general.owner) {
            errors.push(Diagnostic::error(
                "owner",
                path,
                "A General Sector requires a valid owner node ID.".into(),
            ));
        }
        if general.world.as_deref() != Some(world_id) {
            errors.push(Diagnostic::error(
                "world-mismatch",
                path,
                "A General Sector must name the plan world.".into(),
            ));
        }
    }

    if !errors.is_empty() {
        return Err(errors);
    }

    let bodies: Vec<CompiledBody> = plan
        .universe
        .bodies
        .iter()
        .map(|body| CompiledBody {
            id: body.id.clone(),
            name: body.name.clone(),
            kind: body.kind.clone(),
            center: to_meters(body.position),
            radius: body.radius * 1000.0,
            definition: body.definition.clone(),
            seed: body.seed,
        })
        .collect();

    let mut sectors: Vec<CompiledSector> = plan
        .universe
        .sectors
        .iter()
        .map(|sector| {
            let center = to_meters(sector.position);
            let shape = match sector.kind.as_str() {
                "sphere" => Shape::Sphere {
                    radius: sector.radius * 1000.0,
                },
                "box" => Shape::Box {
                    half_extents: sector
                        .size
                        .expect("validated box size")
                        .map(|value| value * 1000.0 / 2.0),
                },
                _ => unreachable!("validated sector kind"),
            };
            let role = match sector.role.as_deref() {
                Some("planet") => SectorRole::Planet,
                Some("moon") => SectorRole::Moon,
                _ => SectorRole::Space,
            };
            CompiledSector {
                id: sector.id.clone(),
                name: sector.name.clone(),
                bounds: shape.bounds(center),
                shape,
                center,
                owner: sector.owner.clone(),
                node_index: 0,
                role,
                parent: sector.parent.clone(),
                depth: 0,
            }
        })
        .collect();

    let index_by_id: BTreeMap<String, usize> = sectors
        .iter()
        .enumerate()
        .map(|(index, sector)| (sector.id.clone(), index))
        .collect();
    let mut parents = Vec::with_capacity(sectors.len());
    for (index, sector) in sectors.iter().enumerate() {
        let parent = match sector.parent.as_deref() {
            Some(parent) => match index_by_id.get(parent) {
                Some(parent_index) => Some(*parent_index),
                None => {
                    errors.push(Diagnostic::error(
                        "missing-parent",
                        &format!("$.universe.sectors[{index}].parent"),
                        format!("{} names a parent that is not a bounded sector.", sector.id),
                    ));
                    None
                }
            },
            None => None,
        };
        parents.push(parent);
    }
    if !errors.is_empty() {
        return Err(errors);
    }
    check_parent_cycles(&parents, &sectors, &mut errors);
    if !errors.is_empty() {
        return Err(errors);
    }
    let mut depths = vec![u32::MAX; sectors.len()];
    for (index, sector) in sectors.iter_mut().enumerate() {
        sector.depth = depth_of(index, &parents, &mut depths);
    }

    for (index, sector) in sectors.iter().enumerate() {
        if parents[index].is_none() && sector.role != SectorRole::Space {
            errors.push(Diagnostic::error(
                "sector-role",
                &format!("$.universe.sectors[{index}].role"),
                format!(
                    "{} is a root sector and must be an explicit space parent.",
                    sector.id
                ),
            ));
        }
        if let Some(parent_index) = parents[index] {
            let parent = &sectors[parent_index];
            if !parent
                .shape
                .strictly_contains(parent.center, &sector.shape, sector.center)
            {
                errors.push(Diagnostic::error(
                    "invalid-containment",
                    &format!("$.universe.sectors[{index}].parent"),
                    format!(
                        "{} must be strictly contained in parent {}.",
                        sector.id, parent.id
                    ),
                ));
            }
        }
    }

    check_body_overlaps(&bodies, &mut errors);
    if plan.schema_version == 2 {
        check_nested_sector_overlaps(&sectors, &parents, &mut errors);
    } else {
        check_sector_overlaps(&sectors, &mut errors);
    }
    if !errors.is_empty() {
        return Err(errors);
    }

    let general_sector =
        plan.universe
            .general_sector
            .as_ref()
            .map(|general| CompiledGeneralSector {
                id: general.id.clone(),
                name: general.name.clone(),
                owner: general.owner.clone(),
                node_index: 0,
                world: general.world.clone().unwrap_or_default(),
            });

    let mut owners: BTreeSet<String> = sectors.iter().map(|sector| sector.owner.clone()).collect();
    if let Some(general) = &general_sector {
        owners.insert(general.owner.clone());
    }
    if owners.len() > MAX_NODES {
        errors.push(Diagnostic::error(
            "nodes",
            "$.universe.sectors",
            format!("At most {MAX_NODES} distinct owner nodes are supported."),
        ));
        return Err(errors);
    }
    if !sectors
        .iter()
        .any(|sector| sector.owner == plan.host.node_id)
    {
        errors.push(Diagnostic::error(
            "root-node",
            "$.host.nodeId",
            "The host node must own at least one bounded sector.".into(),
        ));
        return Err(errors);
    }
    let mut node_indexes = BTreeMap::new();
    let nodes: Vec<NodeMapping> = owners
        .into_iter()
        .enumerate()
        .map(|(index, id)| {
            let index = (index + 1) as u8;
            node_indexes.insert(id.clone(), index);
            NodeMapping { id, index }
        })
        .collect();

    for sector in &mut sectors {
        sector.node_index = *node_indexes
            .get(&sector.owner)
            .expect("every owner has a node mapping");
    }
    let mut general_sector = general_sector;
    if let Some(general) = &mut general_sector {
        general.node_index = *node_indexes
            .get(&general.owner)
            .expect("the General Sector owner has a node mapping");
    }
    sectors.sort_by(|left, right| left.id.cmp(&right.id));

    // Root is the host node, not a point in space. A host can own several
    // sectors; the shallowest host-owned sector, then lowest ID, is the stable
    // entry sector for diagnostics and the browser read model. Origin coverage
    // is deliberately not assumed: the editor's starter universe does not
    // place a sector at [0, 0, 0].
    let root_sector = sectors
        .iter()
        .filter(|sector| sector.owner == plan.host.node_id)
        .min_by(|left, right| left.depth.cmp(&right.depth).then(left.id.cmp(&right.id)))
        .expect("the host owns at least one validated sector");

    for body in &bodies {
        if !sectors.iter().any(|sector| {
            sector
                .shape
                .contains_body(body.center, body.radius, sector.center)
        }) {
            warnings.push(Diagnostic::warning(
                "body-coverage",
                "$.universe.bodies",
                format!("{} is not fully inside one sector.", body.id),
            ));
        }
    }

    Ok(Compiled {
        map: CompiledMap {
            schema_version: plan.schema_version,
            revision,
            units: "m".into(),
            root_node: plan.host.node_id.clone(),
            root_sector: root_sector.id.clone(),
            world: plan.world.as_ref().map(|world| CompiledWorld {
                id: world.id.clone(),
                name: world.name.clone(),
            }),
            general_sector,
            nodes,
            sectors,
            bodies,
        },
        warnings,
    })
}

fn check_body_overlaps(bodies: &[CompiledBody], errors: &mut Vec<Diagnostic>) {
    let mut reported = 0;
    for (index, left) in bodies.iter().enumerate() {
        for right in &bodies[index + 1..] {
            if distance_squared(left.center, right.center) < square(left.radius + right.radius) {
                if reported == 20 {
                    errors.push(Diagnostic::error(
                        "body-overlap",
                        "$.universe.bodies",
                        "More body overlaps found; resolve the listed pairs and validate again."
                            .into(),
                    ));
                    return;
                }
                reported += 1;
                errors.push(Diagnostic::error(
                    "body-overlap",
                    "$.universe.bodies",
                    format!("{} and {} overlap.", left.id, right.id),
                ));
            }
        }
    }
}

fn check_sector_overlaps(sectors: &[CompiledSector], errors: &mut Vec<Diagnostic>) {
    let mut reported = 0;
    for (index, left) in sectors.iter().enumerate() {
        for right in &sectors[index + 1..] {
            if shapes_overlap(left, right) {
                if reported == 20 {
                    errors.push(Diagnostic::error(
                        "sector-overlap",
                        "$.universe.sectors",
                        "More sector overlaps found; resolve the listed pairs and validate again."
                            .into(),
                    ));
                    return;
                }
                reported += 1;
                errors.push(Diagnostic::error(
                    "sector-overlap",
                    "$.universe.sectors",
                    format!("{} and {} overlap.", left.id, right.id),
                ));
            }
        }
    }
}

fn check_parent_cycles(
    parents: &[Option<usize>],
    sectors: &[CompiledSector],
    errors: &mut Vec<Diagnostic>,
) {
    let mut state = vec![0u8; parents.len()];
    let mut reported = false;
    for index in 0..parents.len() {
        visit_parent(index, parents, sectors, &mut state, errors, &mut reported);
    }
}

fn visit_parent(
    index: usize,
    parents: &[Option<usize>],
    sectors: &[CompiledSector],
    state: &mut [u8],
    errors: &mut Vec<Diagnostic>,
    reported: &mut bool,
) {
    if state[index] == 1 {
        if !*reported {
            errors.push(Diagnostic::error(
                "cyclic-parent",
                &format!("$.universe.sectors[{index}].parent"),
                format!(
                    "{} is part of a parent cycle; the hierarchy must be acyclic.",
                    sectors[index].id
                ),
            ));
            *reported = true;
        }
        return;
    }
    if state[index] == 2 {
        return;
    }
    state[index] = 1;
    if let Some(parent) = parents[index] {
        visit_parent(parent, parents, sectors, state, errors, reported);
    }
    state[index] = 2;
}

fn depth_of(index: usize, parents: &[Option<usize>], depths: &mut [u32]) -> u32 {
    if depths[index] != u32::MAX {
        return depths[index];
    }
    let depth = match parents[index] {
        Some(parent) => depth_of(parent, parents, depths).saturating_add(1),
        None => 0,
    };
    depths[index] = depth;
    depth
}

fn check_nested_sector_overlaps(
    sectors: &[CompiledSector],
    parents: &[Option<usize>],
    errors: &mut Vec<Diagnostic>,
) {
    let mut reported = 0;
    for (index, left) in sectors.iter().enumerate() {
        for (right_index, right) in sectors.iter().enumerate().skip(index + 1) {
            if is_ancestor(index, right_index, parents) || is_ancestor(right_index, index, parents)
            {
                continue;
            }
            if !shapes_overlap(left, right) {
                continue;
            }
            if reported == 20 {
                errors.push(Diagnostic::error(
                    "partial-overlap",
                    "$.universe.sectors",
                    "More sector overlaps found; resolve the listed pairs and validate again."
                        .into(),
                ));
                return;
            }
            reported += 1;
            let implicit_nesting =
                left.shape
                    .strictly_contains(left.center, &right.shape, right.center)
                    || right
                        .shape
                        .strictly_contains(right.center, &left.shape, left.center);
            let (code, message) = if implicit_nesting {
                (
                    "ambiguous-siblings",
                    format!(
                        "{} contains {} without an explicit parent relationship.",
                        left.id, right.id
                    ),
                )
            } else {
                (
                    "partial-overlap",
                    format!("{} and {} partially overlap.", left.id, right.id),
                )
            };
            errors.push(Diagnostic::error(code, "$.universe.sectors", message));
        }
    }
}

fn is_ancestor(ancestor: usize, node: usize, parents: &[Option<usize>]) -> bool {
    let mut current = parents[node];
    while let Some(parent) = current {
        if parent == ancestor {
            return true;
        }
        current = parents[parent];
    }
    false
}

fn shapes_overlap(left: &CompiledSector, right: &CompiledSector) -> bool {
    match (&left.shape, &right.shape) {
        (
            Shape::Sphere {
                radius: left_radius,
            },
            Shape::Sphere {
                radius: right_radius,
            },
        ) => distance_squared(left.center, right.center) < square(left_radius + right_radius),
        (
            Shape::Box {
                half_extents: left_extents,
            },
            Shape::Box {
                half_extents: right_extents,
            },
        ) => (0..3).all(|axis| {
            (left.center[axis] - right.center[axis]).abs()
                < left_extents[axis] + right_extents[axis]
        }),
        (Shape::Sphere { radius }, Shape::Box { half_extents }) => {
            sphere_box_overlap(left.center, *radius, right.center, *half_extents)
        }
        (Shape::Box { half_extents }, Shape::Sphere { radius }) => {
            sphere_box_overlap(right.center, *radius, left.center, *half_extents)
        }
    }
}

fn sphere_box_overlap(
    sphere_center: [f64; 3],
    sphere_radius: f64,
    box_center: [f64; 3],
    half_extents: [f64; 3],
) -> bool {
    let distance = (0..3)
        .map(|axis| {
            let outside = (sphere_center[axis] - box_center[axis]).abs() - half_extents[axis];
            square(outside.max(0.0))
        })
        .sum::<f64>();
    distance < square(sphere_radius)
}

fn to_meters(position: [f64; 3]) -> [f64; 3] {
    position.map(|value| value * 1000.0)
}

fn valid_position(position: [f64; 3]) -> bool {
    position
        .iter()
        .all(|value| value.is_finite() && value.abs() <= MAX_COORD_KM)
}

fn valid_radius(radius: f64) -> bool {
    radius.is_finite() && radius > 0.0 && radius <= MAX_COORD_KM
}

fn valid_size(size: [f64; 3]) -> bool {
    size.iter()
        .all(|value| value.is_finite() && *value > 0.0 && *value <= MAX_COORD_KM * 2.0)
}

fn valid_text(value: &str, max: usize) -> bool {
    !value.trim().is_empty() && value.len() <= max
}

fn valid_node(value: &str) -> bool {
    valid_text(value, 64)
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-' || byte == b'_')
}

fn distance(left: [f64; 3], right: [f64; 3]) -> f64 {
    distance_squared(left, right).sqrt()
}

fn distance_squared(left: [f64; 3], right: [f64; 3]) -> f64 {
    (0..3).map(|axis| square(left[axis] - right[axis])).sum()
}

fn square(value: f64) -> f64 {
    value * value
}
