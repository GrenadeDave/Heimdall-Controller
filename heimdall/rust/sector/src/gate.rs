//! Explicit directed gates and bounded arrival reservations.
//!
//! A gate is a policy object, not a game object. It validates a source point,
//! applies a documented yaw transform, and reserves a bounded destination
//! bubble. The caller still has to persist the reservation and have the game
//! bridge act on it; no function here moves a grid or grants write authority.

use crate::{Admission, AdmissionRefusal, CompiledMap, NodeState};
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;

pub const RESERVATION_SCHEMA_VERSION: u32 = 1;

#[derive(Clone, Debug, PartialEq)]
pub struct Gate {
    pub id: String,
    pub from_sector: String,
    pub to_sector: String,
    /// Source anchor in metres.
    pub source_anchor: [f64; 3],
    /// Destination anchor in metres.
    pub destination_anchor: [f64; 3],
    /// Rotation around the Y axis, in degrees, applied to the source offset.
    pub yaw_degrees: f64,
    /// Maximum arrival radius; a request cannot reserve a larger bubble.
    pub arrival_radius: f64,
    /// Empty means nobody may use the gate. There is no implicit public access.
    pub allowed_principals: BTreeSet<String>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct GateRequest {
    /// Caller-generated idempotency key. Zero is invalid.
    pub request_id: u64,
    pub principal: String,
    /// Source point in metres.
    pub point: [f64; 3],
    /// Grid bounding radius in metres.
    pub radius: f64,
    /// Reservation lifetime in caller-defined ticks.
    pub ttl: u64,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ArrivalReservation {
    pub request_id: u64,
    pub gate_id: String,
    pub principal: String,
    pub arrival: [f64; 3],
    pub radius: f64,
    pub expires_at: u64,
}

/// A host-persistable snapshot. Restoring it validates the reservations against
/// the current map and gates before they become local policy state again.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ReservationSnapshot {
    pub schema_version: u32,
    pub max_reservations: usize,
    pub reservations: Vec<ArrivalReservation>,
}

/// Destination state required before a gate may reserve an arrival.
#[derive(Clone, Copy, Debug)]
pub struct AdmissionContext<'a> {
    pub topology_revision: u64,
    pub required_build: &'a str,
    pub required_content: [u8; 32],
    pub nodes: &'a [NodeState],
}

#[derive(Clone, Debug, PartialEq)]
pub struct AdmittedReservation {
    pub reservation: ArrivalReservation,
    pub admission: Admission,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum GateAdmissionRefusal {
    Admission(AdmissionRefusal),
    Gate(GateRefusal),
}

impl From<AdmissionRefusal> for GateAdmissionRefusal {
    fn from(refusal: AdmissionRefusal) -> Self {
        Self::Admission(refusal)
    }
}

impl From<GateRefusal> for GateAdmissionRefusal {
    fn from(refusal: GateRefusal) -> Self {
        Self::Gate(refusal)
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum GateRefusal {
    InvalidGate,
    InvalidRequest,
    InvalidTtl,
    PermissionDenied,
    WrongSourceSector,
    ArrivalOutsideDestination,
    ArrivalRoutedElsewhere,
    ArrivalTooLarge,
    DuplicateRequest,
    Capacity,
    ArrivalOccupied,
    InvalidSnapshot,
}

impl Gate {
    /// Check the gate against the compiled topology. A gate whose anchors are
    /// outside its declared sectors could otherwise reserve an unreachable
    /// arrival that no host can honor.
    pub fn validate(&self, map: &CompiledMap) -> Result<(), GateRefusal> {
        if !valid_text(&self.id, 64)
            || !valid_text(&self.from_sector, 64)
            || !valid_text(&self.to_sector, 64)
            || self.from_sector == self.to_sector
            || !finite(self.source_anchor)
            || !finite(self.destination_anchor)
            || !self.yaw_degrees.is_finite()
            || !self.arrival_radius.is_finite()
            || self.arrival_radius <= 0.0
        {
            return Err(GateRefusal::InvalidGate);
        }
        let source = map
            .sector(&self.from_sector)
            .ok_or(GateRefusal::InvalidGate)?;
        let destination = map
            .sector(&self.to_sector)
            .ok_or(GateRefusal::InvalidGate)?;
        if !source.contains_point(self.source_anchor)
            || !destination.contains_point(self.destination_anchor)
        {
            return Err(GateRefusal::InvalidGate);
        }
        Ok(())
    }

    fn transform(&self, point: [f64; 3]) -> [f64; 3] {
        let offset = [
            point[0] - self.source_anchor[0],
            point[1] - self.source_anchor[1],
            point[2] - self.source_anchor[2],
        ];
        let (sin, cos) = self.yaw_degrees.to_radians().sin_cos();
        [
            self.destination_anchor[0] + offset[0] * cos - offset[2] * sin,
            self.destination_anchor[1] + offset[1],
            self.destination_anchor[2] + offset[0] * sin + offset[2] * cos,
        ]
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct ReservationBook {
    max_reservations: usize,
    reservations: Vec<ArrivalReservation>,
}

struct PreparedArrival {
    now: u64,
    arrival: [f64; 3],
    expires_at: u64,
}

impl ReservationBook {
    pub fn new(max_reservations: usize) -> Self {
        Self {
            max_reservations: max_reservations.max(1),
            reservations: Vec::new(),
        }
    }

    pub fn reservations(&self) -> &[ArrivalReservation] {
        &self.reservations
    }

    pub fn active(&self, now: u64) -> Vec<&ArrivalReservation> {
        self.reservations
            .iter()
            .filter(|reservation| reservation.expires_at > now)
            .collect()
    }

    pub fn snapshot(&self) -> ReservationSnapshot {
        ReservationSnapshot {
            schema_version: RESERVATION_SCHEMA_VERSION,
            max_reservations: self.max_reservations,
            reservations: self.reservations.clone(),
        }
    }

    /// Rebuild local reservation state from a host snapshot. Expired records
    /// are reclaimed. Duplicate, overlapping, missing-gate or no-longer-
    /// permitted active records are refused as a whole; this never partially
    /// restores a book.
    pub fn restore(
        map: &CompiledMap,
        gates: &[Gate],
        snapshot: ReservationSnapshot,
        now: u64,
    ) -> Result<Self, GateRefusal> {
        if snapshot.schema_version != RESERVATION_SCHEMA_VERSION || snapshot.max_reservations == 0 {
            return Err(GateRefusal::InvalidSnapshot);
        }

        let reservations: Vec<_> = snapshot
            .reservations
            .into_iter()
            .filter(|reservation| reservation.expires_at > now)
            .collect();
        if reservations.len() > snapshot.max_reservations {
            return Err(GateRefusal::InvalidSnapshot);
        }

        let mut book = Self::new(snapshot.max_reservations);
        for reservation in reservations {
            let gate = gates
                .iter()
                .find(|gate| gate.id == reservation.gate_id)
                .ok_or(GateRefusal::InvalidSnapshot)?;
            gate.validate(map)
                .map_err(|_| GateRefusal::InvalidSnapshot)?;
            let destination = map
                .sector(&gate.to_sector)
                .ok_or(GateRefusal::InvalidSnapshot)?;
            if reservation.request_id == 0
                || !valid_text(&reservation.principal, 128)
                || !finite(reservation.arrival)
                || !reservation.radius.is_finite()
                || reservation.radius <= 0.0
                || reservation.radius > gate.arrival_radius
                || !gate.allowed_principals.contains(&reservation.principal)
                || !destination.contains_point(reservation.arrival)
                || map
                    .route(reservation.arrival)
                    .is_none_or(|route| route.sector_id != gate.to_sector)
                || distance(reservation.arrival, gate.destination_anchor) + reservation.radius
                    > gate.arrival_radius
            {
                return Err(GateRefusal::InvalidSnapshot);
            }
            if book
                .reservations
                .iter()
                .any(|existing| existing.request_id == reservation.request_id)
            {
                return Err(GateRefusal::InvalidSnapshot);
            }
            if book.reservations.len() >= book.max_reservations {
                return Err(GateRefusal::InvalidSnapshot);
            }
            if book.reservations.iter().any(|existing| {
                distance(existing.arrival, reservation.arrival)
                    < existing.radius + reservation.radius
            }) {
                return Err(GateRefusal::InvalidSnapshot);
            }
            book.reservations.push(reservation);
        }
        Ok(book)
    }

    pub fn purge_expired(&mut self, now: u64) {
        self.reservations
            .retain(|reservation| reservation.expires_at > now);
    }

    /// Validate, transform and reserve one bounded arrival. The reservation is
    /// only local policy state; the caller must persist it before a host acts.
    pub fn reserve(
        &mut self,
        map: &CompiledMap,
        gate: &Gate,
        request: GateRequest,
        now: u64,
    ) -> Result<ArrivalReservation, GateRefusal> {
        let prepared = Self::prepare(map, gate, &request, now)?;
        self.commit(gate, request, prepared)
    }

    /// Admission and reservation in the required order. The destination is
    /// checked against current topology and node state before the book is
    /// touched; the returned reservation still requires host persistence.
    pub fn reserve_admitted(
        &mut self,
        map: &CompiledMap,
        gate: &Gate,
        request: GateRequest,
        now: u64,
        context: AdmissionContext<'_>,
    ) -> Result<AdmittedReservation, GateAdmissionRefusal> {
        let prepared = Self::prepare(map, gate, &request, now)?;
        let admission = map.admit(
            prepared.arrival,
            context.topology_revision,
            context.required_build,
            context.required_content,
            context.nodes,
        )?;
        let reservation = self.commit(gate, request, prepared)?;
        Ok(AdmittedReservation {
            reservation,
            admission,
        })
    }

    fn prepare(
        map: &CompiledMap,
        gate: &Gate,
        request: &GateRequest,
        now: u64,
    ) -> Result<PreparedArrival, GateRefusal> {
        gate.validate(map)?;
        if request.request_id == 0
            || !valid_text(&request.principal, 128)
            || !finite(request.point)
            || !request.radius.is_finite()
            || request.radius <= 0.0
            || request.radius > gate.arrival_radius
            || request.ttl == 0
        {
            return Err(GateRefusal::InvalidRequest);
        }
        if !gate.allowed_principals.contains(&request.principal) {
            return Err(GateRefusal::PermissionDenied);
        }
        let source = map
            .sector(&gate.from_sector)
            .ok_or(GateRefusal::InvalidGate)?;
        if !source.contains_point(request.point) {
            return Err(GateRefusal::WrongSourceSector);
        }
        let arrival = gate.transform(request.point);
        let destination = map
            .sector(&gate.to_sector)
            .ok_or(GateRefusal::InvalidGate)?;
        if !destination.contains_point(arrival) {
            return Err(GateRefusal::ArrivalOutsideDestination);
        }
        if map
            .route(arrival)
            .is_none_or(|route| route.sector_id != gate.to_sector)
        {
            return Err(GateRefusal::ArrivalRoutedElsewhere);
        }
        if distance(arrival, gate.destination_anchor) + request.radius > gate.arrival_radius {
            return Err(GateRefusal::ArrivalTooLarge);
        }
        let expires_at = now
            .checked_add(request.ttl)
            .ok_or(GateRefusal::InvalidTtl)?;
        Ok(PreparedArrival {
            now,
            arrival,
            expires_at,
        })
    }

    fn commit(
        &mut self,
        gate: &Gate,
        request: GateRequest,
        prepared: PreparedArrival,
    ) -> Result<ArrivalReservation, GateRefusal> {
        self.purge_expired(prepared.now);
        if self
            .reservations
            .iter()
            .any(|reservation| reservation.request_id == request.request_id)
        {
            return Err(GateRefusal::DuplicateRequest);
        }
        if self.reservations.len() >= self.max_reservations {
            return Err(GateRefusal::Capacity);
        }
        if self.reservations.iter().any(|reservation| {
            distance(reservation.arrival, prepared.arrival) < reservation.radius + request.radius
        }) {
            return Err(GateRefusal::ArrivalOccupied);
        }

        let reservation = ArrivalReservation {
            request_id: request.request_id,
            gate_id: gate.id.clone(),
            principal: request.principal,
            arrival: prepared.arrival,
            radius: request.radius,
            expires_at: prepared.expires_at,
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
