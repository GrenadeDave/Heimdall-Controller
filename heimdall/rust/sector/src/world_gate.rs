//! Policy-level cross-world gates for standalone, live-synced worlds.
//!
//! A `WorldGate` is separate from the existing single-map `Gate`: it has an
//! endpoint in each world, an explicit direction, a sync group, and an explicit
//! arrival point in the destination world's own coordinate frame. It never
//! moves a player or grid, starts a server, or grants write authority.

use crate::{Admission, AdmissionRefusal, CompiledMap, NodeState, Route};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

pub const WORLD_RESERVATION_SCHEMA_VERSION: u32 = 1;

#[derive(Clone, Debug, Deserialize, Eq, Hash, Ord, PartialEq, PartialOrd, Serialize)]
#[serde(transparent)]
pub struct WorldId(String);

impl WorldId {
    pub fn new(value: impl Into<String>) -> Option<Self> {
        let value = value.into();
        valid_text(&value, 64).then_some(Self(value))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

#[derive(Clone, Debug, Deserialize, Eq, Hash, Ord, PartialEq, PartialOrd, Serialize)]
#[serde(transparent)]
pub struct SyncGroupId(String);

impl SyncGroupId {
    pub fn new(value: impl Into<String>) -> Option<Self> {
        let value = value.into();
        valid_text(&value, 64).then_some(Self(value))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SyncMode {
    /// The world is continuously synchronized with the other members.
    LiveSync,
    /// The world was seeded from a snapshot and is not continuously synchronized.
    StartupSnapshot,
    /// The world has no sync group.
    Isolated,
}

#[derive(Clone, Debug, PartialEq)]
pub struct WorldDefinition {
    pub id: WorldId,
    pub name: String,
    pub sync_group: Option<SyncGroupId>,
    pub sync_mode: SyncMode,
}

#[derive(Clone, Debug, PartialEq)]
pub struct SyncGroup {
    pub id: SyncGroupId,
    pub members: BTreeSet<WorldId>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct WorldRegistry {
    worlds: BTreeMap<WorldId, WorldDefinition>,
    groups: BTreeMap<SyncGroupId, SyncGroup>,
}

impl WorldRegistry {
    pub fn new(
        worlds: impl IntoIterator<Item = WorldDefinition>,
        groups: impl IntoIterator<Item = SyncGroup>,
    ) -> Result<Self, WorldGateRefusal> {
        let mut world_map = BTreeMap::new();
        for world in worlds {
            if !valid_text(&world.name, 4096) || world_map.insert(world.id.clone(), world).is_some()
            {
                return Err(WorldGateRefusal::InvalidWorld);
            }
        }
        let mut group_map = BTreeMap::new();
        for group in groups {
            if group.members.is_empty() || group_map.insert(group.id.clone(), group).is_some() {
                return Err(WorldGateRefusal::InvalidWorld);
            }
        }
        let registry = Self {
            worlds: world_map,
            groups: group_map,
        };
        registry.validate()?;
        Ok(registry)
    }

    pub fn world(&self, id: &WorldId) -> Option<&WorldDefinition> {
        self.worlds.get(id)
    }

    pub fn group(&self, id: &SyncGroupId) -> Option<&SyncGroup> {
        self.groups.get(id)
    }

    fn validate(&self) -> Result<(), WorldGateRefusal> {
        for group in self.groups.values() {
            for member in &group.members {
                let world = self
                    .worlds
                    .get(member)
                    .ok_or(WorldGateRefusal::InvalidWorld)?;
                if world.sync_group.as_ref() != Some(&group.id) {
                    return Err(WorldGateRefusal::InvalidWorld);
                }
            }
        }
        for world in self.worlds.values() {
            match (world.sync_mode, &world.sync_group) {
                (SyncMode::Isolated, Some(_)) => return Err(WorldGateRefusal::InvalidWorld),
                (SyncMode::LiveSync, None) => return Err(WorldGateRefusal::InvalidWorld),
                (_, Some(group_id)) => {
                    let group = self
                        .groups
                        .get(group_id)
                        .ok_or(WorldGateRefusal::InvalidWorld)?;
                    if !group.members.contains(&world.id) {
                        return Err(WorldGateRefusal::InvalidWorld);
                    }
                }
                (SyncMode::StartupSnapshot | SyncMode::Isolated, None) => {}
            }
        }
        Ok(())
    }
}

#[derive(Clone, Copy, Debug)]
pub struct WorldFrames<'a> {
    pub registry: &'a WorldRegistry,
    /// Two compiled frames. Their names are deliberately not tied to a travel
    /// direction; a two-way gate looks them up by world ID.
    pub source: &'a CompiledMap,
    pub destination: &'a CompiledMap,
}

impl<'a> WorldFrames<'a> {
    pub fn map(&self, world: &WorldId) -> Option<&'a CompiledMap> {
        [self.source, self.destination].into_iter().find(|map| {
            map.world
                .as_ref()
                .is_some_and(|map_world| map_world.id == world.as_str())
        })
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct WorldRevisions {
    pub source: u64,
    pub destination: u64,
}

#[derive(Clone, Debug, PartialEq)]
pub struct GateEndpoint {
    pub world: WorldId,
    pub sector: String,
    /// Anchor in this world's own metres.
    pub anchor: [f64; 3],
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum GateDirection {
    OneWay,
    TwoWay,
}

#[derive(Clone, Debug, PartialEq)]
pub struct WorldGate {
    pub id: String,
    pub source: GateEndpoint,
    pub destination: GateEndpoint,
    pub direction: GateDirection,
    pub sync_group: SyncGroupId,
    pub arrival_radius: f64,
    /// Empty means nobody may use the gate. There is no implicit public access.
    pub allowed_principals: BTreeSet<String>,
}

impl WorldGate {
    pub fn validate(&self, frames: WorldFrames<'_>) -> Result<(), WorldGateRefusal> {
        if !valid_text(&self.id, 64)
            || !valid_text(&self.source.sector, 64)
            || !valid_text(&self.destination.sector, 64)
            || self.source.world == self.destination.world
            || !finite(self.source.anchor)
            || !finite(self.destination.anchor)
            || !self.arrival_radius.is_finite()
            || self.arrival_radius <= 0.0
            || self
                .allowed_principals
                .iter()
                .any(|principal| !valid_text(principal, 128))
        {
            return Err(WorldGateRefusal::InvalidGate);
        }

        let source_world = frames
            .registry
            .world(&self.source.world)
            .ok_or(WorldGateRefusal::InvalidWorld)?;
        let destination_world = frames
            .registry
            .world(&self.destination.world)
            .ok_or(WorldGateRefusal::InvalidWorld)?;
        let group = frames
            .registry
            .group(&self.sync_group)
            .ok_or(WorldGateRefusal::SyncGroupIneligible)?;
        if !group.members.contains(&self.source.world)
            || !group.members.contains(&self.destination.world)
            || source_world.sync_group.as_ref() != Some(&self.sync_group)
            || destination_world.sync_group.as_ref() != Some(&self.sync_group)
        {
            return Err(WorldGateRefusal::SyncGroupIneligible);
        }
        if source_world.sync_mode != SyncMode::LiveSync
            || destination_world.sync_mode != SyncMode::LiveSync
        {
            return Err(WorldGateRefusal::WorldNotLiveSynced);
        }

        let source_map = frames
            .map(&self.source.world)
            .ok_or(WorldGateRefusal::WorldMismatch)?;
        let destination_map = frames
            .map(&self.destination.world)
            .ok_or(WorldGateRefusal::WorldMismatch)?;

        let source_sector = source_map
            .sector(&self.source.sector)
            .ok_or(WorldGateRefusal::InvalidGate)?;
        let destination_sector = destination_map
            .sector(&self.destination.sector)
            .ok_or(WorldGateRefusal::InvalidGate)?;
        if !source_sector.contains_point(self.source.anchor)
            || !destination_sector.contains_point(self.destination.anchor)
            || source_map
                .route(self.source.anchor)
                .is_none_or(|route| route.general || route.sector_id != self.source.sector)
            || destination_map
                .route(self.destination.anchor)
                .is_none_or(|route| route.general || route.sector_id != self.destination.sector)
        {
            return Err(WorldGateRefusal::InvalidGate);
        }
        Ok(())
    }

    fn endpoints_for(
        &self,
        source_world: &WorldId,
        destination_world: &WorldId,
    ) -> Result<(&GateEndpoint, &GateEndpoint), WorldGateRefusal> {
        if source_world == &self.source.world && destination_world == &self.destination.world {
            return Ok((&self.source, &self.destination));
        }
        if self.direction == GateDirection::TwoWay
            && source_world == &self.destination.world
            && destination_world == &self.source.world
        {
            return Ok((&self.destination, &self.source));
        }
        Err(WorldGateRefusal::WrongDirection)
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum HandoffKind {
    Player,
    Grid,
}

#[derive(Clone, Debug, PartialEq)]
pub struct WorldGateRequest {
    /// Caller-generated idempotency key. Zero is invalid.
    pub request_id: u64,
    pub gate_id: String,
    pub principal: String,
    pub source_world: WorldId,
    /// Source point in the source world's metres.
    pub source_point: [f64; 3],
    pub destination_world: WorldId,
    /// Explicit arrival in the destination world's metres. It is not derived
    /// from the source coordinate system.
    pub arrival: [f64; 3],
    /// Grid/player bounding radius in metres.
    pub radius: f64,
    /// Reservation lifetime in caller-defined ticks.
    pub ttl: u64,
    pub handoff: HandoffKind,
}

#[derive(Clone, Copy, Debug)]
pub struct WorldGateContext<'a> {
    pub source_revision: u64,
    pub destination_revision: u64,
    pub source_nodes: &'a [NodeState],
    pub destination_nodes: &'a [NodeState],
    pub required_build: &'a str,
    pub required_content: [u8; 32],
}

#[derive(Clone, Debug, PartialEq)]
pub struct WorldGateAdmission {
    pub reservation: WorldReservation,
    pub source_route: Route,
    pub destination_admission: Admission,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum WorldGateRefusal {
    InvalidGate,
    InvalidWorld,
    WorldMismatch,
    SyncGroupIneligible,
    WorldNotLiveSynced,
    WrongDirection,
    InvalidRequest,
    InvalidTtl,
    PermissionDenied,
    WrongSourceSector,
    SourceUnknownNode,
    SourceOffline,
    SourceDraining,
    SourceTopologyChanged,
    DestinationTopologyChanged,
    ArrivalOutsideDestination,
    ArrivalRoutedElsewhere,
    ArrivalTooLarge,
    UnsupportedHandoff,
    DestinationAdmission(AdmissionRefusal),
    DuplicateRequest,
    Capacity,
    ArrivalOccupied,
    InvalidSnapshot,
}

impl From<AdmissionRefusal> for WorldGateRefusal {
    fn from(refusal: AdmissionRefusal) -> Self {
        Self::DestinationAdmission(refusal)
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WorldReservation {
    pub request_id: u64,
    pub gate_id: String,
    pub principal: String,
    pub source_world: WorldId,
    pub source_sector: String,
    pub source_point: [f64; 3],
    pub source_revision: u64,
    pub destination_world: WorldId,
    pub destination_sector: String,
    pub destination_revision: u64,
    pub arrival: [f64; 3],
    pub radius: f64,
    pub expires_at: u64,
    pub handoff: HandoffKind,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WorldReservationSnapshot {
    pub schema_version: u32,
    pub max_reservations: usize,
    pub reservations: Vec<WorldReservation>,
}

struct PreparedWorldArrival {
    now: u64,
    arrival: [f64; 3],
    expires_at: u64,
    source_route: Route,
    source_endpoint: GateEndpoint,
    destination_endpoint: GateEndpoint,
    source_revision: u64,
    destination_revision: u64,
}

#[derive(Clone, Debug, PartialEq)]
pub struct WorldReservationBook {
    max_reservations: usize,
    reservations: Vec<WorldReservation>,
}

impl WorldReservationBook {
    pub fn new(max_reservations: usize) -> Self {
        Self {
            max_reservations: max_reservations.max(1),
            reservations: Vec::new(),
        }
    }

    pub fn reservations(&self) -> &[WorldReservation] {
        &self.reservations
    }

    pub fn active(&self, now: u64) -> Vec<&WorldReservation> {
        self.reservations
            .iter()
            .filter(|reservation| reservation.expires_at > now)
            .collect()
    }

    pub fn snapshot(&self) -> WorldReservationSnapshot {
        WorldReservationSnapshot {
            schema_version: WORLD_RESERVATION_SCHEMA_VERSION,
            max_reservations: self.max_reservations,
            reservations: self.reservations.clone(),
        }
    }

    pub fn purge_expired(&mut self, now: u64) {
        self.reservations
            .retain(|reservation| reservation.expires_at > now);
    }

    /// Admit a mod-trigger-shaped request and reserve a destination bubble.
    /// The destination admission is evaluated before the book is changed.
    pub fn admit(
        &mut self,
        frames: WorldFrames<'_>,
        gate: &WorldGate,
        request: WorldGateRequest,
        now: u64,
        context: WorldGateContext<'_>,
    ) -> Result<WorldGateAdmission, WorldGateRefusal> {
        let prepared = Self::prepare(frames, gate, &request, now, context)?;
        let destination_map = frames
            .map(&request.destination_world)
            .ok_or(WorldGateRefusal::WorldMismatch)?;
        let source_route = prepared.source_route.clone();
        let destination_admission = destination_map.admit(
            prepared.arrival,
            context.destination_revision,
            context.required_build,
            context.required_content,
            context.destination_nodes,
        )?;
        let reservation = self.commit(gate, request, prepared)?;
        Ok(WorldGateAdmission {
            reservation,
            source_route,
            destination_admission,
        })
    }

    /// Rebuild reservations after a process reopen. Expired records are
    /// reclaimed. Any active record that no longer matches the world, gate,
    /// topology revision, principal, route or arrival bubble invalidates the
    /// whole snapshot.
    pub fn restore(
        frames: WorldFrames<'_>,
        gates: &[WorldGate],
        snapshot: WorldReservationSnapshot,
        now: u64,
        revisions: WorldRevisions,
    ) -> Result<Self, WorldGateRefusal> {
        if snapshot.schema_version != WORLD_RESERVATION_SCHEMA_VERSION
            || snapshot.max_reservations == 0
        {
            return Err(WorldGateRefusal::InvalidSnapshot);
        }

        let active: Vec<_> = snapshot
            .reservations
            .into_iter()
            .filter(|reservation| reservation.expires_at > now)
            .collect();
        if active.len() > snapshot.max_reservations {
            return Err(WorldGateRefusal::InvalidSnapshot);
        }

        let mut book = Self::new(snapshot.max_reservations);
        for reservation in active {
            let gate = gates
                .iter()
                .find(|gate| gate.id == reservation.gate_id)
                .ok_or(WorldGateRefusal::InvalidSnapshot)?;
            gate.validate(frames)
                .map_err(|_| WorldGateRefusal::InvalidSnapshot)?;
            let (source_endpoint, destination_endpoint) = gate
                .endpoints_for(&reservation.source_world, &reservation.destination_world)
                .map_err(|_| WorldGateRefusal::InvalidSnapshot)?;
            let source_map = frames
                .map(&reservation.source_world)
                .ok_or(WorldGateRefusal::InvalidSnapshot)?;
            let destination_map = frames
                .map(&reservation.destination_world)
                .ok_or(WorldGateRefusal::InvalidSnapshot)?;
            let source = source_map
                .route(reservation.source_point)
                .ok_or(WorldGateRefusal::InvalidSnapshot)?;
            let destination = destination_map
                .route(reservation.arrival)
                .ok_or(WorldGateRefusal::InvalidSnapshot)?;
            let valid = reservation.request_id != 0
                && valid_text(&reservation.principal, 128)
                && reservation.handoff == HandoffKind::Player
                && reservation.source_revision == revisions.source
                && reservation.destination_revision == revisions.destination
                && source_map.revision == revisions.source
                && destination_map.revision == revisions.destination
                && reservation.source_sector == source_endpoint.sector
                && reservation.destination_sector == destination_endpoint.sector
                && reservation.source_world == source_endpoint.world
                && reservation.destination_world == destination_endpoint.world
                && reservation.radius.is_finite()
                && reservation.radius > 0.0
                && reservation.radius <= gate.arrival_radius
                && gate.allowed_principals.contains(&reservation.principal)
                && finite(reservation.source_point)
                && finite(reservation.arrival)
                && !source.general
                && source.sector_id == source_endpoint.sector
                && !destination.general
                && destination.sector_id == destination_endpoint.sector
                && distance(reservation.arrival, destination_endpoint.anchor) + reservation.radius
                    <= gate.arrival_radius;
            if !valid {
                return Err(WorldGateRefusal::InvalidSnapshot);
            }
            if book
                .reservations
                .iter()
                .any(|existing| existing.request_id == reservation.request_id)
            {
                return Err(WorldGateRefusal::InvalidSnapshot);
            }
            if book.reservations.len() >= book.max_reservations {
                return Err(WorldGateRefusal::InvalidSnapshot);
            }
            if book.reservations.iter().any(|existing| {
                existing.destination_world == reservation.destination_world
                    && distance(existing.arrival, reservation.arrival)
                        < existing.radius + reservation.radius
            }) {
                return Err(WorldGateRefusal::InvalidSnapshot);
            }
            book.reservations.push(reservation);
        }
        Ok(book)
    }

    fn prepare(
        frames: WorldFrames<'_>,
        gate: &WorldGate,
        request: &WorldGateRequest,
        now: u64,
        context: WorldGateContext<'_>,
    ) -> Result<PreparedWorldArrival, WorldGateRefusal> {
        gate.validate(frames)?;
        if request.gate_id != gate.id
            || request.request_id == 0
            || !valid_text(&request.principal, 128)
            || !finite(request.source_point)
            || !finite(request.arrival)
            || !request.radius.is_finite()
            || request.radius <= 0.0
            || request.radius > gate.arrival_radius
            || request.ttl == 0
        {
            return Err(WorldGateRefusal::InvalidRequest);
        }
        if request.handoff != HandoffKind::Player {
            return Err(WorldGateRefusal::UnsupportedHandoff);
        }
        if !gate.allowed_principals.contains(&request.principal) {
            return Err(WorldGateRefusal::PermissionDenied);
        }
        let (source_endpoint, destination_endpoint) =
            gate.endpoints_for(&request.source_world, &request.destination_world)?;
        let source_map = frames
            .map(&request.source_world)
            .ok_or(WorldGateRefusal::WorldMismatch)?;
        let destination_map = frames
            .map(&request.destination_world)
            .ok_or(WorldGateRefusal::WorldMismatch)?;
        if context.source_revision != source_map.revision {
            return Err(WorldGateRefusal::SourceTopologyChanged);
        }
        if context.destination_revision != destination_map.revision {
            return Err(WorldGateRefusal::DestinationTopologyChanged);
        }
        let source_route = source_map
            .route(request.source_point)
            .ok_or(WorldGateRefusal::WrongSourceSector)?;
        if source_route.general || source_route.sector_id != source_endpoint.sector {
            return Err(WorldGateRefusal::WrongSourceSector);
        }
        let source_node = context
            .source_nodes
            .iter()
            .find(|node| node.id == source_route.owner)
            .ok_or(WorldGateRefusal::SourceUnknownNode)?;
        if !source_node.online {
            return Err(WorldGateRefusal::SourceOffline);
        }
        if source_node.draining {
            return Err(WorldGateRefusal::SourceDraining);
        }

        let destination_route = destination_map
            .route(request.arrival)
            .ok_or(WorldGateRefusal::ArrivalOutsideDestination)?;
        if destination_route.general || destination_route.sector_id != destination_endpoint.sector {
            return Err(WorldGateRefusal::ArrivalRoutedElsewhere);
        }
        if distance(request.arrival, destination_endpoint.anchor) + request.radius
            > gate.arrival_radius
        {
            return Err(WorldGateRefusal::ArrivalTooLarge);
        }
        let expires_at = now
            .checked_add(request.ttl)
            .ok_or(WorldGateRefusal::InvalidTtl)?;
        Ok(PreparedWorldArrival {
            now,
            arrival: request.arrival,
            expires_at,
            source_route,
            source_endpoint: source_endpoint.clone(),
            destination_endpoint: destination_endpoint.clone(),
            source_revision: context.source_revision,
            destination_revision: context.destination_revision,
        })
    }

    fn commit(
        &mut self,
        gate: &WorldGate,
        request: WorldGateRequest,
        prepared: PreparedWorldArrival,
    ) -> Result<WorldReservation, WorldGateRefusal> {
        self.purge_expired(prepared.now);
        if self
            .reservations
            .iter()
            .any(|reservation| reservation.request_id == request.request_id)
        {
            return Err(WorldGateRefusal::DuplicateRequest);
        }
        if self.reservations.len() >= self.max_reservations {
            return Err(WorldGateRefusal::Capacity);
        }
        if self.reservations.iter().any(|reservation| {
            reservation.destination_world == prepared.destination_endpoint.world
                && distance(reservation.arrival, prepared.arrival)
                    < reservation.radius + request.radius
        }) {
            return Err(WorldGateRefusal::ArrivalOccupied);
        }

        let reservation = WorldReservation {
            request_id: request.request_id,
            gate_id: gate.id.clone(),
            principal: request.principal,
            source_world: prepared.source_endpoint.world,
            source_sector: prepared.source_endpoint.sector,
            source_point: request.source_point,
            source_revision: prepared.source_revision,
            destination_world: prepared.destination_endpoint.world,
            destination_sector: prepared.destination_endpoint.sector,
            destination_revision: prepared.destination_revision,
            arrival: prepared.arrival,
            radius: request.radius,
            expires_at: prepared.expires_at,
            handoff: request.handoff,
        };
        self.reservations.push(reservation.clone());
        Ok(reservation)
    }
}

fn distance(left: [f64; 3], right: [f64; 3]) -> f64 {
    ((0..3)
        .map(|axis| (left[axis] - right[axis]).powi(2))
        .sum::<f64>())
    .sqrt()
}

fn finite(point: [f64; 3]) -> bool {
    point.iter().all(|value| value.is_finite())
}

fn valid_text(value: &str, max: usize) -> bool {
    !value.trim().is_empty() && value.len() <= max
}
