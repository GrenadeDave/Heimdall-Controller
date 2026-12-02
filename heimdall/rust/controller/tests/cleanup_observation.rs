use heimdall_controller::cleanup::{
    CleanupAction, CleanupPolicy, PowerFilter, ProtectionSignal, ProtectionZone, SignalUsability,
    zone_signal_id,
};
use heimdall_controller::cleanup_observation::{
    CLEANUP_OBSERVATION_CONTRACT, CLEANUP_PREVIEW_CONTRACT, CleanupObservation,
    ProtectionProviderStatus, ProviderState,
};
use std::collections::BTreeMap;

const OBSERVATION: &str =
    include_str!("../../../../verification/fixtures/cleanup-observation.v1.json");
const POLICY: &str = include_str!("../../../../verification/fixtures/cleanup-policy.v1.json");
const CAPTURED: u64 = 1_760_000_000_000;

fn observation() -> CleanupObservation {
    serde_json::from_str(OBSERVATION).expect("observation fixture parses")
}

fn policy() -> CleanupPolicy {
    serde_json::from_str(POLICY).expect("policy fixture parses")
}

fn no_claims() -> BTreeMap<String, String> {
    BTreeMap::new()
}

fn candidate<'a>(
    preview: &'a heimdall_controller::cleanup::CleanupPreview,
    id: &str,
) -> &'a heimdall_controller::cleanup::CleanupCandidate {
    preview
        .candidates
        .iter()
        .find(|candidate| candidate.subject_id == id)
        .unwrap_or_else(|| panic!("no candidate {id}"))
}

#[test]
fn shared_fixture_validates_and_matches_the_read_only_preview() {
    let observation = observation();
    observation.validate().expect("fixture is valid");
    assert_eq!(observation.source.node_id, "node-a");
    assert_eq!(observation.source.session_id, "session-17");
    assert_eq!(observation.source.thread_id, 1);
    assert_eq!(observation.snapshot.captured_at_unix_ms, CAPTURED);
    assert_eq!(observation.providers.len(), 1);
    assert_eq!(observation.providers[0].id, "scrapyard-scrap-beacon");
    assert_eq!(observation.providers[0].state, ProviderState::Unavailable);

    let result = observation.preview(&policy(), CAPTURED, &no_claims());
    assert_eq!(result.contract, CLEANUP_PREVIEW_CONTRACT);
    assert_eq!(result.snapshot_age_ms, 0);
    assert!(!result.snapshot_stale);
    assert_eq!(result.preview.policy_id, "policy-fixture-grids");
    assert_eq!(result.preview.policy_revision, 7);
    assert_eq!(result.preview.counts.evaluated, 3);
    assert_eq!(result.preview.counts.matched, 1);
    assert_eq!(result.preview.counts.excluded, 2);
    assert_eq!(result.preview.counts.held, 0);
    assert!(result.preview.dry_run);

    let scrap = candidate(&result.preview, "group-scrap");
    assert_eq!(scrap.action, CleanupAction::Remove);
    assert_eq!(
        scrap
            .reasons
            .iter()
            .map(|reason| reason.code)
            .collect::<Vec<_>>(),
        // L2-24: the fixture's scrap group is NPC-owned, so it is removed without an archive.
        vec!["matched-policy", "not-a-player-grid"]
    );
    assert_eq!(
        candidate(&result.preview, "group-connected").action,
        CleanupAction::Excluded
    );
    assert_eq!(
        candidate(&result.preview, "group-connected").reasons[0].code,
        "occupied"
    );
    assert_eq!(
        candidate(&result.preview, "group-powered").reasons[0].code,
        "power-not-selected"
    );
    assert_eq!(result.cost.grids_read, 4);
    assert_eq!(result.cost.blocks_read, 120);
}

#[test]
fn empty_observation_is_a_valid_empty_preview() {
    let mut observation = observation();
    observation.snapshot.grid_groups.clear();
    observation.snapshot.floating_items.clear();
    observation.snapshot.players.clear();
    observation.cost.grids_read = 0;
    observation.cost.blocks_read = 0;
    observation.cost.floating_items_read = 0;
    observation.cost.players_read = 0;
    observation.validate().expect("empty observation is valid");

    let result = observation.preview(&policy(), CAPTURED, &no_claims());
    assert_eq!(result.preview.counts.evaluated, 0);
    assert_eq!(result.preview.counts.matched, 0);
    assert!(result.preview.candidates.is_empty());
    assert!(result.preview.signal_holds.is_empty());
    assert_eq!(result.snapshot_age_ms, 0);
}

#[test]
fn stale_observation_holds_every_candidate() {
    let mut observation = observation();
    for signal in &mut observation.snapshot.signals {
        signal.observed_at_unix_ms = Some(CAPTURED - 180_000);
    }
    let result = observation.preview(&policy(), CAPTURED + 180_000, &no_claims());
    assert_eq!(result.snapshot_age_ms, 180_000);
    assert!(result.snapshot_stale);
    assert_eq!(result.preview.counts.held, 3);
    assert_eq!(result.preview.counts.matched, 0);
    assert!(!result.preview.signal_holds.is_empty());
    assert!(
        result
            .preview
            .signal_holds
            .iter()
            .all(|hold| hold.state == SignalUsability::Stale)
    );
    assert!(result.preview.candidates.iter().all(|candidate| {
        candidate.action == CleanupAction::Held
            && candidate
                .reasons
                .iter()
                .all(|reason| reason.code == "protection-signal-stale")
    }));
}

#[test]
fn a_protected_member_excludes_the_connected_group() {
    let mut observation = observation();
    let mut policy = policy();
    policy.required_zone_providers = vec!["fixture-provider".into()];
    observation.snapshot.zones.push(ProtectionZone {
        id: "zone-fixture".into(),
        provider: "fixture-provider".into(),
        kind: "beacon-workspace".into(),
        center: [-2000.0, 0.0, 0.0],
        radius_m: 25.0,
        owner: None,
        active: Some(true),
    });
    observation.snapshot.signals.push(ProtectionSignal {
        id: zone_signal_id("fixture-provider"),
        source: "fixture".into(),
        observed_at_unix_ms: Some(CAPTURED),
        stale_after_ms: Some(60_000),
    });
    observation.providers.push(ProtectionProviderStatus {
        id: "fixture-provider".into(),
        state: ProviderState::Available,
        observed_at_unix_ms: Some(CAPTURED),
        detail: Some("test-only protection provider".into()),
    });
    // Release occupancy so the zone gate is the protection under test.
    for member in &mut observation.snapshot.grid_groups[0].members {
        member.occupied = Some(false);
    }
    observation.validate().expect("protected fixture is valid");

    let result = observation.preview(&policy, CAPTURED, &no_claims());
    let group = candidate(&result.preview, "group-connected");
    assert_eq!(group.action, CleanupAction::Excluded);
    assert_eq!(group.reasons[0].code, "protected-zone");
    assert_eq!(group.reasons[0].member.as_deref(), Some("grid-1"));
    assert_eq!(group.protected_members, vec!["grid-1"]);
    assert_eq!(group.zones, vec!["zone-fixture"]);
    // The other member is outside the 25 m radius, but the whole group is out.
    assert_eq!(group.members, vec!["grid-1", "grid-2"]);
}

#[test]
fn player_movement_between_previews_changes_the_match() {
    let observation = observation();
    let policy = policy();
    let first = observation.preview(&policy, CAPTURED, &no_claims());
    assert_eq!(
        candidate(&first.preview, "group-scrap").action,
        CleanupAction::Remove
    );

    let mut moved = observation.clone();
    moved.snapshot.players[0].position = [1050.0, 0.0, 0.0];
    let second = moved.preview(&policy, CAPTURED, &no_claims());
    let scrap = candidate(&second.preview, "group-scrap");
    assert_eq!(scrap.action, CleanupAction::Excluded);
    assert_eq!(scrap.reasons[0].code, "player-in-range");

    let revalidation = policy.revalidate(&first.preview, &moved.snapshot, CAPTURED, &no_claims());
    let change = revalidation
        .changes
        .iter()
        .find(|change| change.subject_id == "group-scrap")
        .expect("the approved group is rechecked");
    assert!(!change.still_eligible);
    assert!(
        change
            .reasons
            .iter()
            .any(|reason| reason.code == "player-entered-range")
    );
}

#[test]
fn a_policy_requiring_the_unavailable_scrap_beacon_provider_holds_every_candidate() {
    let observation = observation();
    let mut policy = policy();
    policy.required_zone_providers = vec!["scrapyard-scrap-beacon".into()];
    let result = observation.preview(&policy, CAPTURED, &no_claims());

    assert_eq!(result.preview.counts.held, 3);
    assert_eq!(result.preview.counts.matched, 0);
    assert_eq!(result.preview.signal_holds.len(), 1);
    let hold = &result.preview.signal_holds[0];
    assert_eq!(hold.signal, zone_signal_id("scrapyard-scrap-beacon"));
    assert_eq!(hold.state, SignalUsability::Missing);
    assert!(result.preview.candidates.iter().all(|candidate| {
        candidate.action == CleanupAction::Held
            && candidate
                .reasons
                .iter()
                .any(|reason| reason.code == "protection-signal-missing")
    }));
}

#[test]
fn invalid_contract_and_oversized_cost_are_rejected() {
    let mut wrong_contract = observation();
    wrong_contract.contract = "some.other.contract".into();
    assert!(wrong_contract.validate().is_err());

    let mut oversized = observation();
    oversized.cost.grids_read = oversized.cost.limits.max_grids + 1;
    assert!(oversized.validate().is_err());
}

#[test]
fn policy_json_round_trips_with_the_fixture() {
    let policy = policy();
    assert_eq!(policy.filters.power, PowerFilter::Unpowered);
    assert_eq!(
        policy.job,
        heimdall_controller::cleanup::CleanupJobKind::GridGroups
    );
    let encoded = serde_json::to_value(&policy).expect("policy serializes");
    let decoded: CleanupPolicy =
        serde_json::from_value(encoded).expect("serialized policy parses again");
    assert_eq!(decoded.id, policy.id);
    assert_eq!(decoded.filters.max_blocks, Some(200));
    assert!(!CLEANUP_OBSERVATION_CONTRACT.is_empty());
}
