use heimdall_wire::handshake::*;
use std::num::NonZeroU128;
use std::time::{Duration, Instant};

fn id(value: u128) -> NonZeroU128 {
    NonZeroU128::new(value).unwrap()
}

fn profile() -> Offer<'static> {
    Offer {
        scope: Scope {
            cluster: id(1),
            node: "alpha",
            instance: id(2),
            world: id(3),
            generation: id(4),
        },
        oldest_version: 1,
        newest_version: 3,
        engine_fingerprint: [5; 32],
        offered_reads: READ_HEALTH | READ_TELEMETRY | READ_GRID_STRUCTURE,
    }
}

#[test]
fn negotiates_current_scope_and_bounds_capabilities_by_fingerprint() {
    let expected = profile();
    let mut peer = profile();
    peer.newest_version = 2;
    peer.offered_reads = READ_HEALTH | READ_GRID_STRUCTURE;
    let session = negotiate(&expected, &peer, id(20)).unwrap();
    assert_eq!(session.version(), 2);
    assert_eq!(session.permitted_reads(), READ_HEALTH | READ_GRID_STRUCTURE);
    assert!(session.approved_engine());
    peer.engine_fingerprint[0] ^= 1;
    let degraded = negotiate(&expected, &peer, id(21)).unwrap();
    assert!(!degraded.approved_engine());
    assert_eq!(degraded.permitted_reads(), READ_HEALTH);
    peer.offered_reads = READ_GRID_STRUCTURE;
    assert_eq!(
        negotiate(&expected, &peer, id(21)),
        Err(Refusal::NoCommonCapabilities)
    );
}

#[test]
fn refuses_wrong_world_old_generation_unknown_capability_and_version() {
    let expected = profile();
    let mut peer = profile();
    peer.scope.world = id(9);
    assert_eq!(
        negotiate(&expected, &peer, id(20)),
        Err(Refusal::ScopeMismatch)
    );
    peer.scope.world = id(3);
    peer.scope.generation = id(9);
    assert_eq!(
        negotiate(&expected, &peer, id(20)),
        Err(Refusal::StaleGeneration)
    );
    peer.scope.generation = id(4);
    peer.offered_reads |= 0x8000;
    assert_eq!(
        negotiate(&expected, &peer, id(20)),
        Err(Refusal::InvalidOffer)
    );
    peer.offered_reads = READ_HEALTH;
    peer.oldest_version = 4;
    peer.newest_version = 5;
    assert_eq!(
        negotiate(&expected, &peer, id(20)),
        Err(Refusal::IncompatibleVersion)
    );
}

#[test]
fn late_duplicate_and_old_connection_replies_cannot_consume_a_request() {
    let expected = profile();
    let now = Instant::now();
    let age = Duration::from_secs(1);
    let mut original = Correlator::new(negotiate(&expected, &expected, id(20)).unwrap());
    let before = original.send(now, age).unwrap();
    let mut reopened = Correlator::new(negotiate(&expected, &expected, id(21)).unwrap());
    let after = reopened.send(now, age).unwrap();
    assert_eq!(before.sequence, after.sequence);
    assert_eq!(
        reopened.receive(before, now),
        Err(CorrelationError::StaleSession)
    );
    assert_eq!(reopened.receive(after, now), Ok(()));
    assert_eq!(
        reopened.receive(after, now),
        Err(CorrelationError::UnknownRequest)
    );
    assert_eq!(
        original.receive(before, now + age),
        Err(CorrelationError::Expired)
    );
    for _ in 0..32 {
        original.send(now, age).unwrap();
    }
    assert_eq!(original.send(now, age), Err(CorrelationError::Backpressure));
    let next = original.send(now + age, age).unwrap();
    assert!(next.sequence > 32);
}

#[test]
fn same_world_restart_rejects_old_generation_reply_without_consuming_current_request() {
    let expected = profile();
    let mut restarted = profile();
    restarted.scope.generation = id(5);
    assert_eq!(restarted.scope.cluster, expected.scope.cluster);
    assert_eq!(restarted.scope.node, expected.scope.node);
    assert_eq!(restarted.scope.instance, expected.scope.instance);
    assert_eq!(restarted.scope.world, expected.scope.world);
    assert_ne!(restarted.scope.generation, expected.scope.generation);

    let now = Instant::now();
    let age = Duration::from_secs(1);
    let mut old = Correlator::new(negotiate(&expected, &expected, id(20)).unwrap());
    let old_reply = old.send(now, age).unwrap();
    drop(old);

    let mut current = Correlator::new(negotiate(&restarted, &restarted, id(21)).unwrap());
    let current_request = current.send(now, age).unwrap();
    assert_eq!(old_reply.sequence, current_request.sequence);

    assert_eq!(
        current.receive(old_reply, now),
        Err(CorrelationError::StaleSession)
    );
    assert_eq!(current.receive(current_request, now), Ok(()));
    assert_eq!(
        current.receive(old_reply, now + Duration::from_millis(1)),
        Err(CorrelationError::StaleSession)
    );
}
