//! Slice F3: the auto-grant policy for boundary and gate transfers.
//!
//! An operator move is still granted by the operator. A transfer that a
//! node's boundary watcher or a Heimdall gate started may be granted by
//! policy instead, when the destination itself asks for it at
//! DestinationStaged and every term below holds:
//!
//! 1. `--player-transfer` is on (all of F3 is behind it).
//! 2. The source node recorded a trigger intent for exactly this attempt,
//!    from the proposal's source session. No intent means an operator move.
//! 3. The caller is the proposal's destination session, and that session is
//!    the destination node's current binding (unrevoked, newest).
//! 4. The trigger agrees with the sector plan:
//!    - boundary: the point routes to the destination node, uncontested;
//!    - gate: the gate is operator-configured, its source sector routes to
//!      the source node and its destination sector to the destination node,
//!      and the point is inside the source sector.
//! 5. The destination is healthy: not marked draining by the operator, and
//!    below its capacity of in-flight auto arrivals.
//! 6. The arrival reservation is valid: a bounded bubble that does not
//!    overlap another active arrival on that node (a gate reserves through
//!    its own `ReservationBook`, which applies the gate's yaw transform).
//!
//! Policy state is memory only. After a Controller restart an attempt has
//! no intent and falls back to the operator: it fails closed.

use heimdall_authority::{NodeId, Proposal};
use heimdall_sector::{
    ArrivalReservation, CompiledMap, Gate, GateRefusal, GateRequest, ReservationBook,
};
use std::collections::{BTreeMap, BTreeSet, HashMap};

/// How long a reservation stays active, in milliseconds.
pub const RESERVATION_TTL_MS: u64 = 10 * 60 * 1000;
/// Default in-flight auto arrivals per destination node.
pub const DEFAULT_CAPACITY: u32 = 16;
/// Upper bound on recorded intents (memory).
pub const MAX_INTENTS: usize = 4096;
/// The largest bubble a boundary trigger may reserve, in metres.
pub const MAX_BOUNDARY_RADIUS_M: f64 = 500.0;

#[derive(Clone, Debug, PartialEq)]
pub enum Trigger {
    Boundary {
        point: [f64; 3],
        radius: f64,
    },
    Gate {
        gate: String,
        point: [f64; 3],
        radius: f64,
    },
}

impl Trigger {
    pub fn kind(&self) -> &'static str {
        match self {
            Trigger::Boundary { .. } => "boundary",
            Trigger::Gate { .. } => "gate",
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Intent {
    pub source_node: String,
    pub source_session: u128,
    pub trigger: Trigger,
    pub recorded_unix_ms: u64,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Refusal {
    Disabled,
    OperatorMove,
    NotDestination,
    StaleDestination,
    SourceMismatch,
    NoSectorPlan,
    RouteMismatch,
    Contested,
    UnknownGate,
    GateSourceMismatch,
    GateDestinationMismatch,
    Draining,
    Full,
    Reservation(GateRefusal),
    InvalidIntent,
    TooManyIntents,
}

impl Refusal {
    pub fn code(self) -> &'static str {
        match self {
            Refusal::Disabled => "player-transfer-disabled",
            Refusal::OperatorMove => "operator-move",
            Refusal::NotDestination => "not-destination",
            Refusal::StaleDestination => "destination-not-current",
            Refusal::SourceMismatch => "intent-source-mismatch",
            Refusal::NoSectorPlan => "sector-plan-unavailable",
            Refusal::RouteMismatch => "route-mismatch",
            Refusal::Contested => "route-contested",
            Refusal::UnknownGate => "unknown-gate",
            Refusal::GateSourceMismatch => "gate-source-mismatch",
            Refusal::GateDestinationMismatch => "gate-destination-mismatch",
            Refusal::Draining => "destination-draining",
            Refusal::Full => "destination-full",
            Refusal::Reservation(GateRefusal::ArrivalOccupied) => "arrival-occupied",
            Refusal::Reservation(GateRefusal::Capacity) => "reservation-capacity",
            Refusal::Reservation(GateRefusal::WrongSourceSector) => "gate-wrong-source-sector",
            Refusal::Reservation(GateRefusal::PermissionDenied) => "gate-permission-denied",
            Refusal::Reservation(GateRefusal::ArrivalTooLarge) => "arrival-too-large",
            Refusal::Reservation(_) => "reservation-refused",
            Refusal::InvalidIntent => "invalid-intent",
            Refusal::TooManyIntents => "too-many-intents",
        }
    }

    pub fn status(self) -> u16 {
        match self {
            Refusal::InvalidIntent => 400,
            Refusal::NoSectorPlan => 503,
            Refusal::TooManyIntents => 429,
            Refusal::Reservation(GateRefusal::ArrivalOccupied)
            | Refusal::Reservation(GateRefusal::Capacity)
            | Refusal::Full
            | Refusal::Draining => 409,
            _ => 403,
        }
    }
}

/// What the policy decided; the caller applies the grant and keeps this.
#[derive(Clone, Debug, PartialEq)]
pub struct Decision {
    pub trigger: &'static str,
    pub destination: String,
    pub arrival: [f64; 3],
    pub radius: f64,
    pub gate: Option<String>,
    pub reservation_id: u64,
}

#[derive(Clone, Debug)]
struct Arrival {
    node: String,
    attempt: String,
    point: [f64; 3],
    radius: f64,
    expires_unix_ms: u64,
}

pub struct Policy {
    pub enabled: bool,
    gates: Vec<Gate>,
    books: BTreeMap<String, ReservationBook>,
    capacity: u32,
    draining: BTreeSet<String>,
    intents: HashMap<(u128, String), Intent>,
    arrivals: Vec<Arrival>,
    next_reservation: u64,
}

/// The canonical attempt key, as the plugins write it.
pub fn attempt_text(proposal: &Proposal) -> String {
    format!(
        "heimdall-attempt.v1:{:032x}:{}:{}:{:032x}",
        proposal.key.transfer.cluster.0,
        proposal.key.transfer.origin.as_str(),
        proposal.key.transfer.sequence,
        proposal.key.attempt.0
    )
}

fn distance(left: [f64; 3], right: [f64; 3]) -> f64 {
    ((0..3).map(|i| (left[i] - right[i]).powi(2)).sum::<f64>()).sqrt()
}

impl Policy {
    pub fn new(enabled: bool, gates: Vec<Gate>, capacity: u32) -> Self {
        Self {
            enabled,
            gates,
            books: BTreeMap::new(),
            capacity: capacity.max(1),
            draining: BTreeSet::new(),
            intents: HashMap::new(),
            arrivals: Vec::new(),
            next_reservation: 1,
        }
    }

    pub fn gates(&self) -> &[Gate] {
        &self.gates
    }

    pub fn set_draining(&mut self, node: &str, draining: bool) -> bool {
        if draining {
            self.draining.insert(node.to_string())
        } else {
            self.draining.remove(node)
        }
    }

    pub fn draining(&self) -> Vec<String> {
        self.draining.iter().cloned().collect()
    }

    /// Record a trigger intent from the source node, before its propose.
    /// Re-recording the same attempt from the same session replaces it (a
    /// restarted watcher re-sends); another session may not overwrite it.
    pub fn record(&mut self, logical: u128, attempt: &str, intent: Intent) -> Result<(), Refusal> {
        if !self.enabled {
            return Err(Refusal::Disabled);
        }
        let (point, radius) = match &intent.trigger {
            Trigger::Boundary { point, radius } => (*point, *radius),
            Trigger::Gate {
                gate,
                point,
                radius,
            } => {
                if !self.gates.iter().any(|known| &known.id == gate) {
                    return Err(Refusal::UnknownGate);
                }
                (*point, *radius)
            }
        };
        if attempt.is_empty()
            || attempt.len() > 256
            || !point.iter().all(|value| value.is_finite())
            || !radius.is_finite()
            || radius <= 0.0
            || radius > MAX_BOUNDARY_RADIUS_M
        {
            return Err(Refusal::InvalidIntent);
        }
        let key = (logical, attempt.to_string());
        if let Some(existing) = self.intents.get(&key) {
            if existing.source_session != intent.source_session {
                return Err(Refusal::SourceMismatch);
            }
        } else if self.intents.len() >= MAX_INTENTS {
            return Err(Refusal::TooManyIntents);
        }
        self.intents.insert(key, intent);
        Ok(())
    }

    pub fn intent(&self, logical: u128, attempt: &str) -> Option<&Intent> {
        self.intents.get(&(logical, attempt.to_string()))
    }

    /// Active arrivals on a node. Gate reservations are mirrored here, so
    /// boundary and gate arrivals share one capacity.
    fn in_flight(&self, node: &str, now: u64) -> u32 {
        self.arrivals
            .iter()
            .filter(|a| a.node == node && a.expires_unix_ms > now)
            .count() as u32
    }

    /// Decide an auto-grant for the destination's request. On success the
    /// arrival is reserved (idempotently for a repeated request of the same
    /// attempt) and the caller applies the grant.
    #[allow(clippy::too_many_arguments)]
    pub fn decide(
        &mut self,
        map: Option<&CompiledMap>,
        logical: u128,
        proposal: &Proposal,
        caller_node: &NodeId,
        caller_session: u128,
        destination_current: Option<u128>,
        now: u64,
    ) -> Result<Decision, Refusal> {
        if !self.enabled {
            return Err(Refusal::Disabled);
        }
        let attempt = attempt_text(proposal);
        let intent = self
            .intents
            .get(&(logical, attempt.clone()))
            .cloned()
            .ok_or(Refusal::OperatorMove)?;
        if proposal.destination.node != *caller_node
            || proposal.destination.id.0.get() != caller_session
        {
            return Err(Refusal::NotDestination);
        }
        if destination_current != Some(caller_session) {
            return Err(Refusal::StaleDestination);
        }
        if intent.source_node != proposal.source.node.as_str()
            || intent.source_session != proposal.source.id.0.get()
        {
            return Err(Refusal::SourceMismatch);
        }
        let destination = proposal.destination.node.as_str().to_string();
        let source = proposal.source.node.as_str().to_string();
        let map = map.ok_or(Refusal::NoSectorPlan)?;
        if self.draining.contains(&destination) {
            return Err(Refusal::Draining);
        }

        // A repeated request for an attempt already reserved answers the
        // same decision (the grant itself replays by request ID).
        if let Some(existing) = self
            .arrivals
            .iter()
            .find(|a| a.attempt == attempt && a.expires_unix_ms > now)
        {
            return Ok(Decision {
                trigger: intent.trigger.kind(),
                destination,
                arrival: existing.point,
                radius: existing.radius,
                gate: match &intent.trigger {
                    Trigger::Gate { gate, .. } => Some(gate.clone()),
                    _ => None,
                },
                reservation_id: 0,
            });
        }

        match intent.trigger.clone() {
            Trigger::Boundary { point, radius } => {
                let route = map.route(point).ok_or(Refusal::RouteMismatch)?;
                if route.owner != destination || route.owner == source {
                    return Err(Refusal::RouteMismatch);
                }
                if route.contested {
                    return Err(Refusal::Contested);
                }
                self.arrivals.retain(|a| a.expires_unix_ms > now);
                if self.in_flight(&destination, now) >= self.capacity {
                    return Err(Refusal::Full);
                }
                if self
                    .arrivals
                    .iter()
                    .any(|a| a.node == destination && distance(a.point, point) < a.radius + radius)
                {
                    return Err(Refusal::Reservation(GateRefusal::ArrivalOccupied));
                }
                let id = self.next_reservation;
                self.next_reservation += 1;
                self.arrivals.push(Arrival {
                    node: destination.clone(),
                    attempt,
                    point,
                    radius,
                    expires_unix_ms: now.saturating_add(RESERVATION_TTL_MS),
                });
                Ok(Decision {
                    trigger: "boundary",
                    destination,
                    arrival: point,
                    radius,
                    gate: None,
                    reservation_id: id,
                })
            }
            Trigger::Gate {
                gate,
                point,
                radius,
            } => {
                let known = self
                    .gates
                    .iter()
                    .find(|known| known.id == gate)
                    .cloned()
                    .ok_or(Refusal::UnknownGate)?;
                let from = map.sector(&known.from_sector).ok_or(Refusal::UnknownGate)?;
                let to = map.sector(&known.to_sector).ok_or(Refusal::UnknownGate)?;
                if from.owner != source {
                    return Err(Refusal::GateSourceMismatch);
                }
                if to.owner != destination {
                    return Err(Refusal::GateDestinationMismatch);
                }
                self.arrivals.retain(|a| a.expires_unix_ms > now);
                if self.in_flight(&destination, now) >= self.capacity {
                    return Err(Refusal::Full);
                }
                let id = self.next_reservation;
                let book = self
                    .books
                    .entry(known.id.clone())
                    .or_insert_with(|| ReservationBook::new(self.capacity as usize));
                let reservation: ArrivalReservation = book
                    .reserve(
                        map,
                        &known,
                        GateRequest {
                            request_id: id,
                            principal: source.clone(),
                            point,
                            radius,
                            ttl: RESERVATION_TTL_MS,
                        },
                        now,
                    )
                    .map_err(Refusal::Reservation)?;
                self.next_reservation += 1;
                // Mirror it as a node arrival so boundary and gate arrivals
                // on one node never overlap and share the capacity.
                self.arrivals.push(Arrival {
                    node: destination.clone(),
                    attempt,
                    point: reservation.arrival,
                    radius,
                    expires_unix_ms: reservation.expires_at,
                });
                Ok(Decision {
                    trigger: "gate",
                    destination,
                    arrival: reservation.arrival,
                    radius,
                    gate: Some(known.id),
                    reservation_id: id,
                })
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use heimdall_authority::{
        AttemptId, AttemptKey, ClusterId, GridKey, LogicalGridId, OwnerEpoch, Session, SessionId,
        TransferId, WorldId,
    };
    use heimdall_sector::compile_json;
    use std::num::{NonZeroU64, NonZeroU128};

    fn map() -> CompiledMap {
        // alpha owns x in [-1000, 1000] m, beta owns x in [1000, 3000] m,
        // a contested strip [900, 1100] is owned by both at one depth.
        compile_json(
            &serde_json::json!({
                "schemaVersion": 1,
                "units": "km",
                "host": { "nodeId": "alpha" },
                "universe": {
                    "bodies": [{"id": "far", "kind": "planet", "name": "far", "position": [0.0, 50.0, 0.0], "radius": 1.0}],
                    "sectors": [
                        {"id": "a", "kind": "box", "name": "a", "owner": "alpha", "position": [0.0, 0.0, 0.0], "size": [2.0, 2.0, 2.0]},
                        {"id": "b", "kind": "box", "name": "b", "owner": "beta", "position": [2.0, 0.0, 0.0], "size": [2.0, 2.0, 2.0]},
                        {"id": "g", "kind": "box", "name": "g", "owner": "gamma", "position": [0.0, 5.0, 0.0], "size": [1.0, 1.0, 1.0]}
                    ]
                }
            })
            .to_string(),
            1,
        )
        .expect("plan compiles")
        .map
    }

    fn gate() -> Gate {
        Gate {
            id: "ring".into(),
            from_sector: "a".into(),
            to_sector: "b".into(),
            source_anchor: [0.0, 0.0, 0.0],
            destination_anchor: [2000.0, 0.0, 0.0],
            yaw_degrees: 0.0,
            arrival_radius: 300.0,
            allowed_principals: ["alpha".to_string()].into_iter().collect(),
        }
    }

    fn session(node: &str, id: u128) -> Session {
        Session {
            cluster: ClusterId(NonZeroU128::new(7).unwrap()),
            node: NodeId::new(node).unwrap(),
            world: WorldId(NonZeroU128::new(id + 100).unwrap()),
            id: SessionId(NonZeroU128::new(id).unwrap()),
        }
    }

    fn proposal(attempt: u128) -> Proposal {
        Proposal {
            key: AttemptKey {
                transfer: TransferId {
                    cluster: ClusterId(NonZeroU128::new(7).unwrap()),
                    origin: NodeId::new("alpha").unwrap(),
                    sequence: NonZeroU64::new(1).unwrap(),
                },
                attempt: AttemptId(NonZeroU128::new(attempt).unwrap()),
            },
            grid: GridKey {
                cluster: ClusterId(NonZeroU128::new(7).unwrap()),
                logical_id: LogicalGridId(NonZeroU128::new(42).unwrap()),
            },
            source: session("alpha", 11),
            source_local_entity: 5,
            destination: session("beta", 22),
            expected_epoch: OwnerEpoch(1),
        }
    }

    fn intent(trigger: Trigger) -> Intent {
        Intent {
            source_node: "alpha".into(),
            source_session: 11,
            trigger,
            recorded_unix_ms: 0,
        }
    }

    fn boundary(x: f64) -> Trigger {
        Trigger::Boundary {
            point: [x, 0.0, 0.0],
            radius: 20.0,
        }
    }

    fn decide(policy: &mut Policy, proposal: &Proposal) -> Result<Decision, Refusal> {
        policy.decide(
            Some(&map()),
            42,
            proposal,
            &NodeId::new("beta").unwrap(),
            22,
            Some(22),
            1_000,
        )
    }

    #[test]
    fn boundary_is_granted_when_every_term_holds() {
        let mut policy = Policy::new(true, vec![gate()], 4);
        let p = proposal(1);
        policy
            .record(42, &attempt_text(&p), intent(boundary(1500.0)))
            .unwrap();
        let decision = decide(&mut policy, &p).unwrap();
        assert_eq!(
            (decision.trigger, decision.destination.as_str()),
            ("boundary", "beta")
        );
        // A repeat of the same attempt answers the same arrival, reserving nothing new.
        let again = decide(&mut policy, &p).unwrap();
        assert_eq!((again.arrival, again.reservation_id), (decision.arrival, 0));
    }

    #[test]
    fn refusals_name_the_term_that_failed() {
        let p = proposal(1);
        let key = attempt_text(&p);

        let mut off = Policy::new(false, vec![], 4);
        assert_eq!(
            off.record(42, &key, intent(boundary(1500.0))),
            Err(Refusal::Disabled)
        );
        assert_eq!(decide(&mut off, &p), Err(Refusal::Disabled));

        // No intent: an operator move, never auto-granted.
        let mut policy = Policy::new(true, vec![gate()], 4);
        assert_eq!(decide(&mut policy, &p), Err(Refusal::OperatorMove));

        policy.record(42, &key, intent(boundary(1500.0))).unwrap();
        // The caller must be the proposal's destination session, and current.
        assert_eq!(
            policy.decide(
                Some(&map()),
                42,
                &p,
                &NodeId::new("gamma").unwrap(),
                22,
                Some(22),
                1_000
            ),
            Err(Refusal::NotDestination)
        );
        assert_eq!(
            policy.decide(
                Some(&map()),
                42,
                &p,
                &NodeId::new("beta").unwrap(),
                23,
                Some(23),
                1_000
            ),
            Err(Refusal::NotDestination)
        );
        assert_eq!(
            policy.decide(
                Some(&map()),
                42,
                &p,
                &NodeId::new("beta").unwrap(),
                22,
                Some(99),
                1_000
            ),
            Err(Refusal::StaleDestination)
        );
        assert_eq!(
            policy.decide(
                None,
                42,
                &p,
                &NodeId::new("beta").unwrap(),
                22,
                Some(22),
                1_000
            ),
            Err(Refusal::NoSectorPlan)
        );
        // Another source session may not overwrite the intent.
        let mut other = intent(boundary(1500.0));
        other.source_session = 12;
        assert_eq!(policy.record(42, &key, other), Err(Refusal::SourceMismatch));

        // The point must route to the destination.
        let mut wrong = Policy::new(true, vec![], 4);
        wrong.record(42, &key, intent(boundary(0.0))).unwrap();
        assert_eq!(decide(&mut wrong, &p), Err(Refusal::RouteMismatch));

        // Draining and full destinations.
        let mut draining = Policy::new(true, vec![], 4);
        draining.record(42, &key, intent(boundary(1500.0))).unwrap();
        assert!(draining.set_draining("beta", true));
        assert_eq!(decide(&mut draining, &p), Err(Refusal::Draining));
        assert!(draining.set_draining("beta", false));
        assert!(decide(&mut draining, &p).is_ok());

        let mut full = Policy::new(true, vec![], 1);
        let first = proposal(1);
        let second = proposal(2);
        full.record(42, &attempt_text(&first), intent(boundary(1500.0)))
            .unwrap();
        full.record(42, &attempt_text(&second), intent(boundary(2500.0)))
            .unwrap();
        assert!(decide(&mut full, &first).is_ok());
        assert_eq!(decide(&mut full, &second), Err(Refusal::Full));

        // Two arrivals may not overlap.
        let mut busy = Policy::new(true, vec![], 4);
        busy.record(42, &attempt_text(&first), intent(boundary(1500.0)))
            .unwrap();
        busy.record(42, &attempt_text(&second), intent(boundary(1510.0)))
            .unwrap();
        assert!(decide(&mut busy, &first).is_ok());
        assert_eq!(
            decide(&mut busy, &second),
            Err(Refusal::Reservation(GateRefusal::ArrivalOccupied))
        );

        // Invalid intents.
        let mut bad = Policy::new(true, vec![gate()], 4);
        assert_eq!(
            bad.record(
                42,
                &key,
                intent(Trigger::Boundary {
                    point: [f64::NAN, 0.0, 0.0],
                    radius: 1.0
                })
            ),
            Err(Refusal::InvalidIntent)
        );
        assert_eq!(
            bad.record(
                42,
                &key,
                intent(Trigger::Boundary {
                    point: [0.0; 3],
                    radius: 1_000.0
                })
            ),
            Err(Refusal::InvalidIntent)
        );
        assert_eq!(
            bad.record(
                42,
                &key,
                intent(Trigger::Gate {
                    gate: "nope".into(),
                    point: [0.0; 3],
                    radius: 1.0
                })
            ),
            Err(Refusal::UnknownGate)
        );
    }

    #[test]
    fn gates_reserve_through_their_book_and_check_both_ends() {
        let p = proposal(1);
        let key = attempt_text(&p);
        let mut policy = Policy::new(true, vec![gate()], 4);
        policy
            .record(
                42,
                &key,
                intent(Trigger::Gate {
                    gate: "ring".into(),
                    point: [10.0, 0.0, 0.0],
                    radius: 20.0,
                }),
            )
            .unwrap();
        let decision = decide(&mut policy, &p).unwrap();
        assert_eq!(decision.gate.as_deref(), Some("ring"));
        assert_eq!(decision.arrival, [2010.0, 0.0, 0.0]);

        // A second attempt into the same bubble is refused by the book.
        let q = proposal(2);
        policy
            .record(
                42,
                &attempt_text(&q),
                intent(Trigger::Gate {
                    gate: "ring".into(),
                    point: [12.0, 0.0, 0.0],
                    radius: 20.0,
                }),
            )
            .unwrap();
        assert_eq!(
            decide(&mut policy, &q),
            Err(Refusal::Reservation(GateRefusal::ArrivalOccupied))
        );

        // The point must be inside the gate's source sector.
        let r = proposal(3);
        policy
            .record(
                42,
                &attempt_text(&r),
                intent(Trigger::Gate {
                    gate: "ring".into(),
                    point: [0.0, 5000.0, 0.0],
                    radius: 20.0,
                }),
            )
            .unwrap();
        assert_eq!(
            decide(&mut policy, &r),
            Err(Refusal::Reservation(GateRefusal::WrongSourceSector))
        );

        // A gate whose destination sector is another node's is refused.
        let mut elsewhere = gate();
        elsewhere.id = "elsewhere".into();
        elsewhere.to_sector = "g".into();
        elsewhere.destination_anchor = [0.0, 5000.0, 0.0];
        let mut other = Policy::new(true, vec![elsewhere], 4);
        other
            .record(
                42,
                &key,
                intent(Trigger::Gate {
                    gate: "elsewhere".into(),
                    point: [10.0, 0.0, 0.0],
                    radius: 20.0,
                }),
            )
            .unwrap();
        assert_eq!(
            decide(&mut other, &p),
            Err(Refusal::GateDestinationMismatch)
        );
    }
}
