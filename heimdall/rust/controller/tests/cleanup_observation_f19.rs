//! F19 offline preflight for the read-only cleanup observation.
//!
//! The fixtures are disposable and synthetic. Their expected decision table is
//! fixed before the preview runs, so the test is a contract check rather than a
//! snapshot of whatever the evaluator happened to return.

use heimdall_controller::cleanup::{
    CleanupAction, CleanupPolicy, CleanupPreview, SignalUsability, zone_signal_id,
};
use heimdall_controller::cleanup_observation::{CleanupObservation, ProviderState};
use std::collections::BTreeMap;

const OBSERVATION: &str =
    include_str!("../../../../verification/fixtures/cleanup-observation.f19.v1.json");
const TRUNCATED: &str =
    include_str!("../../../../verification/fixtures/cleanup-observation.f19-truncated.v1.json");
const GRID_POLICY: &str =
    include_str!("../../../../verification/fixtures/cleanup-policy.f19-grids.v1.json");
const ITEM_POLICY: &str =
    include_str!("../../../../verification/fixtures/cleanup-policy.f19-items.v1.json");
const BEACON_POLICY: &str =
    include_str!("../../../../verification/fixtures/cleanup-policy.f19-require-beacon.v1.json");
const CAPTURED: u64 = 1_760_100_000_000;

fn observation(text: &str) -> CleanupObservation {
    serde_json::from_str(text).expect("F19 observation parses")
}

fn policy(text: &str) -> CleanupPolicy {
    serde_json::from_str(text).expect("F19 policy parses")
}

fn no_claims() -> BTreeMap<String, String> {
    BTreeMap::new()
}

fn preview(text: &str, policy_text: &str, at: u64) -> CleanupPreview {
    observation(text)
        .preview(&policy(policy_text), at, &no_claims())
        .preview
}

fn candidate<'a>(
    preview: &'a CleanupPreview,
    id: &str,
) -> &'a heimdall_controller::cleanup::CleanupCandidate {
    preview
        .candidates
        .iter()
        .find(|candidate| candidate.subject_id == id)
        .unwrap_or_else(|| panic!("no candidate {id}"))
}

fn codes(candidate: &heimdall_controller::cleanup::CleanupCandidate) -> Vec<&'static str> {
    candidate.reasons.iter().map(|reason| reason.code).collect()
}

#[test]
fn f19_identity_and_grid_decisions_are_exact() {
    let observation = observation(OBSERVATION);
    observation.validate().expect("F19 fixture is valid");
    assert_eq!(observation.contract, "heimdall.cleanup.observation");
    assert_eq!(observation.schema_version, 1);
    assert_eq!(observation.source.node_id, "node-f19");
    assert_eq!(observation.source.session_id, "session-f19-preflight");
    assert_eq!(
        observation.source.world_id.as_deref(),
        Some("00000000-0000-0000-0000-000000000019")
    );
    assert_eq!(observation.source.thread_id, 1);
    assert_eq!(observation.source.thread_name, "Main thread");
    assert_eq!(observation.source.simulation_frame, 300);
    assert_eq!(observation.cluster_id, observation.snapshot.cluster_id);
    assert_eq!(observation.snapshot.captured_at_unix_ms, CAPTURED);
    assert_eq!(observation.providers.len(), 1);
    assert_eq!(observation.providers[0].id, "scrapyard-scrap-beacon");
    assert_eq!(observation.providers[0].state, ProviderState::Unavailable);

    let result = observation.preview(&policy(GRID_POLICY), CAPTURED, &no_claims());
    assert_eq!(result.contract, "heimdall.cleanup.preview");
    assert_eq!(result.schema_version, 1);
    assert_eq!(result.source.node_id, "node-f19");
    assert_eq!(result.source.session_id, "session-f19-preflight");
    assert_eq!(result.snapshot_age_ms, 0);
    assert!(!result.snapshot_stale);
    assert_eq!(result.preview.policy_id, "policy-f19-grids");
    assert_eq!(result.preview.policy_revision, 3);
    assert!(result.preview.dry_run);
    assert_eq!(result.preview.counts.evaluated, 7);
    assert_eq!(result.preview.counts.matched, 1);
    assert_eq!(result.preview.counts.excluded, 5);
    assert_eq!(result.preview.counts.held, 1);
    assert_eq!(result.preview.counts.deferred, 0);
    assert_eq!(result.cost.grids_read, 8);
    assert_eq!(result.cost.blocks_read, 480);
    assert_eq!(result.cost.floating_items_read, 3);
    assert_eq!(result.cost.players_read, 1);
    assert!(!result.cost.truncated);

    let connected = candidate(&result.preview, "group-f19-connected");
    assert_eq!(connected.action, CleanupAction::Excluded);
    assert_eq!(codes(connected), vec!["occupied"]);
    assert_eq!(connected.reasons[0].member.as_deref(), Some("grid-c2"));
    assert_eq!(connected.protected_members, vec!["grid-c2"]);
    assert_eq!(connected.members, vec!["grid-c1", "grid-c2"]);

    let eligible = candidate(&result.preview, "group-f19-eligible");
    assert_eq!(eligible.action, CleanupAction::Remove);
    // L2-24: NPC-owned, so removed per policy without an archive.
    assert_eq!(codes(eligible), vec!["matched-policy", "not-a-player-grid"]);
    assert_eq!(eligible.blocks, Some(80));
    assert_eq!(eligible.nearest_player_m, Some(5000.0));

    let in_range = candidate(&result.preview, "group-f19-in-range");
    assert_eq!(in_range.action, CleanupAction::Excluded);
    assert_eq!(codes(in_range), vec!["player-in-range"]);
    assert_eq!(in_range.nearest_player_m, Some(40.0));

    let powered = candidate(&result.preview, "group-f19-powered");
    assert_eq!(powered.action, CleanupAction::Excluded);
    assert_eq!(codes(powered), vec!["power-not-selected"]);
    assert_eq!(powered.reasons[0].member.as_deref(), Some("grid-p1"));

    let unknown = candidate(&result.preview, "group-f19-unknown-occupancy");
    assert_eq!(unknown.action, CleanupAction::Held);
    assert_eq!(codes(unknown), vec!["occupancy-unknown"]);
    assert_eq!(unknown.reasons[0].member.as_deref(), Some("grid-u1"));

    let too_small = candidate(&result.preview, "group-f19-too-small");
    assert_eq!(too_small.action, CleanupAction::Excluded);
    assert_eq!(codes(too_small), vec!["size-below-minimum"]);

    let too_large = candidate(&result.preview, "group-f19-too-large");
    assert_eq!(too_large.action, CleanupAction::Excluded);
    assert_eq!(codes(too_large), vec!["size-above-maximum"]);
}

#[test]
fn f19_item_policy_decisions_are_exact() {
    let result = preview(OBSERVATION, ITEM_POLICY, CAPTURED);
    assert_eq!(result.policy_id, "policy-f19-items");
    assert_eq!(result.policy_revision, 2);
    assert_eq!(result.counts.evaluated, 3);
    assert_eq!(result.counts.matched, 1);
    assert_eq!(result.counts.excluded, 2);
    assert_eq!(result.counts.held, 0);

    let stone = candidate(&result, "item-f19-stone");
    assert_eq!(stone.action, CleanupAction::Remove);
    assert_eq!(codes(stone), vec!["matched-floating-item"]);
    assert_eq!(stone.nearest_player_m, Some(4800.0));

    let datapad = candidate(&result, "item-f19-datapad");
    assert_eq!(datapad.action, CleanupAction::Excluded);
    assert_eq!(codes(datapad), vec!["subtype-not-selected"]);

    let near = candidate(&result, "item-f19-near");
    assert_eq!(near.action, CleanupAction::Excluded);
    assert_eq!(codes(near), vec!["player-in-range"]);
    assert_eq!(near.nearest_player_m, Some(20.0));
}

#[test]
fn f19_truncated_snapshot_stays_identity_bound_and_holds_unknown_occupancy() {
    let observation = observation(TRUNCATED);
    observation.validate().expect("truncated fixture is valid");
    assert_eq!(observation.source.session_id, "session-f19-truncated");
    assert_eq!(observation.source.simulation_frame, 360);
    assert_eq!(observation.snapshot.captured_at_unix_ms, CAPTURED + 60_000);
    assert!(observation.cost.truncated);
    assert_eq!(
        observation.cost.blocks_read,
        observation.cost.limits.max_blocks
    );
    assert_eq!(observation.cost.limits.max_blocks, 20_000);
    assert_eq!(observation.snapshot.grid_groups.len(), 1);

    let result = observation.preview(&policy(GRID_POLICY), CAPTURED + 60_000, &no_claims());
    assert_eq!(result.source.node_id, "node-f19");
    assert_eq!(result.source.session_id, "session-f19-truncated");
    assert_eq!(result.snapshot_age_ms, 0);
    assert!(result.cost.truncated);
    assert_eq!(result.preview.counts.evaluated, 1);
    assert_eq!(result.preview.counts.matched, 0);
    assert_eq!(result.preview.counts.held, 1);

    let truncated = candidate(&result.preview, "group-f19-truncated");
    assert_eq!(truncated.action, CleanupAction::Held);
    assert_eq!(codes(truncated), vec!["occupancy-unknown"]);
    assert_eq!(truncated.reasons[0].member.as_deref(), Some("grid-t1"));
    assert_eq!(truncated.blocks, Some(300));
    assert_eq!(truncated.nearest_player_m, Some(5000.0));
    assert!(
        result
            .unverified
            .iter()
            .any(|note| note.starts_with("snapshot is truncated"))
    );
}

#[test]
fn f19_missing_scrap_beacon_holds_every_grid_candidate() {
    let result = preview(OBSERVATION, BEACON_POLICY, CAPTURED);
    assert_eq!(result.policy_id, "policy-f19-grids-require-beacon");
    assert_eq!(result.policy_revision, 4);
    assert_eq!(result.counts.evaluated, 7);
    assert_eq!(result.counts.held, 7);
    assert_eq!(result.counts.matched, 0);
    assert_eq!(result.signal_holds.len(), 1);
    assert_eq!(
        result.signal_holds[0].signal,
        zone_signal_id("scrapyard-scrap-beacon")
    );
    assert_eq!(result.signal_holds[0].state, SignalUsability::Missing);
    assert!(result.candidates.iter().all(|candidate| {
        candidate.action == CleanupAction::Held
            && candidate
                .reasons
                .iter()
                .any(|reason| reason.code == "protection-signal-missing")
    }));
}

#[test]
fn f19_snapshot_age_and_signal_staleness_are_reported_separately() {
    let observation = observation(OBSERVATION);
    let policy = policy(GRID_POLICY);

    let signal_stale = observation.preview(&policy, CAPTURED + 60_001, &no_claims());
    assert_eq!(signal_stale.snapshot_age_ms, 60_001);
    assert!(!signal_stale.snapshot_stale);
    assert_eq!(signal_stale.preview.counts.held, 7);
    assert!(
        signal_stale
            .preview
            .signal_holds
            .iter()
            .all(|hold| hold.state == SignalUsability::Stale)
    );

    let snapshot_stale = observation.preview(&policy, CAPTURED + 120_001, &no_claims());
    assert_eq!(snapshot_stale.snapshot_age_ms, 120_001);
    assert!(snapshot_stale.snapshot_stale);
    assert_eq!(snapshot_stale.preview.counts.held, 7);
}
