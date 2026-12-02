//! F19 world-census preflight.
//!
//! The observation is built from the saved world XML, not from the engine. It
//! exists to fix the expected population and decisions before the live probe
//! runs. Occupancy is an empty-server assumption; the live observation must
//! confirm it.

use heimdall_controller::cleanup::{CleanupAction, CleanupPolicy, CleanupPreview};
use heimdall_controller::cleanup_observation::CleanupObservation;
use std::collections::BTreeMap;

const OBSERVATION: &str =
    include_str!("../../../../verification/fixtures/cleanup-observation.f19-world.v1.json");
const WORLD: &str = include_str!("../../../../verification/fixtures/cleanup-world.f19.v1.json");
const ALL: &str =
    include_str!("../../../../verification/fixtures/cleanup-policy.f19-live-all.v1.json");
const SMALL: &str =
    include_str!("../../../../verification/fixtures/cleanup-policy.f19-live-small.v1.json");
const DISTANCE: &str =
    include_str!("../../../../verification/fixtures/cleanup-policy.f19-live-distance.v1.json");
const ITEMS: &str =
    include_str!("../../../../verification/fixtures/cleanup-policy.f19-live-items.v1.json");
const SUBTYPES: &str =
    include_str!("../../../../verification/fixtures/cleanup-policy.f19-live-subtypes.v1.json");
const BEACON: &str =
    include_str!("../../../../verification/fixtures/cleanup-policy.f19-require-beacon.v1.json");
const CAPTURED: u64 = 1_760_200_000_000;

fn no_claims() -> BTreeMap<String, String> {
    BTreeMap::new()
}

fn preview(policy_text: &str) -> CleanupPreview {
    let observation: CleanupObservation = serde_json::from_str(OBSERVATION).unwrap();
    let policy: CleanupPolicy = serde_json::from_str(policy_text).unwrap();
    observation.preview(&policy, CAPTURED, &no_claims()).preview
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

#[test]
fn f19_world_fixture_has_the_expected_population_and_group_ids() {
    let observation: CleanupObservation = serde_json::from_str(OBSERVATION).unwrap();
    observation.validate().expect("world fixture is valid");
    let world: serde_json::Value = serde_json::from_str(WORLD).unwrap();

    assert_eq!(world["schema"], "heimdall.cleanup.world-fixture.v1");
    assert_eq!(world["grids"], 10_u64);
    assert_eq!(world["blocks"], 5978_u64);
    assert_eq!(world["floatingItems"], 20_u64);
    assert_eq!(world["playersInSave"], 0_u64);
    assert_eq!(
        world["sourceSaveSha256"],
        "c277652fa1fe92f01521c430cd1060fddebf7bb8206fba5ea788a391ee100213"
    );
    assert_eq!(observation.snapshot.grid_groups.len(), 6);
    assert_eq!(
        observation
            .snapshot
            .grid_groups
            .iter()
            .map(|group| group.members.len())
            .sum::<usize>(),
        10
    );
    assert_eq!(observation.snapshot.floating_items.len(), 20);
    assert!(observation.snapshot.players.is_empty());
    assert_eq!(observation.cost.blocks_read, 5978);
    assert_eq!(
        observation.source.world_id.as_deref(),
        Some("7203028f-5a77-4e40-b7d3-d1ad10442e18")
    );

    let expected_blocks = [
        ("group-1626483152cff248", 2286_u64),
        ("group-42134a604ee373bb", 347),
        ("group-7f51aa32b69708d9", 612),
        ("group-a331d706606585c4", 163),
        ("group-ba1f4b7e58094642", 1442),
        ("group-f1399b0e738a7a79", 1128),
    ];
    for (id, blocks) in expected_blocks {
        let group = observation
            .snapshot
            .grid_groups
            .iter()
            .find(|group| group.id == id)
            .unwrap_or_else(|| panic!("missing group {id}"));
        assert_eq!(
            group
                .members
                .iter()
                .map(|member| member.blocks.unwrap())
                .sum::<u64>(),
            blocks,
            "block total for {id}"
        );
    }
}

#[test]
fn f19_world_census_and_size_policies_match_the_predeclared_decisions() {
    let all = preview(ALL);
    assert_eq!(all.policy_id, "policy-f19-live-all");
    assert_eq!(all.counts.evaluated, 6);
    assert_eq!(all.counts.matched, 6);
    assert_eq!(all.counts.excluded, 0);
    assert_eq!(all.counts.held, 0);
    assert!(all.candidates.iter().all(|candidate| {
        candidate.action == CleanupAction::Remove && candidate.reasons[0].code == "matched-policy"
    }));

    let small = preview(SMALL);
    assert_eq!(small.policy_id, "policy-f19-live-small");
    assert_eq!(small.counts.evaluated, 6);
    assert_eq!(small.counts.matched, 3);
    assert_eq!(small.counts.excluded, 3);
    for id in [
        "group-1626483152cff248",
        "group-ba1f4b7e58094642",
        "group-f1399b0e738a7a79",
    ] {
        assert_eq!(
            candidate(&small, id).action,
            CleanupAction::Remove,
            "large group {id}"
        );
    }
    for id in [
        "group-42134a604ee373bb",
        "group-7f51aa32b69708d9",
        "group-a331d706606585c4",
    ] {
        let group = candidate(&small, id);
        assert_eq!(group.action, CleanupAction::Excluded, "small group {id}");
        assert_eq!(group.reasons[0].code, "size-below-minimum");
    }
}

#[test]
fn f19_world_distance_items_and_missing_provider_hold_the_expected_populations() {
    let distance = preview(DISTANCE);
    assert_eq!(distance.counts.evaluated, 6);
    assert_eq!(distance.counts.held, 6);
    assert_eq!(distance.counts.matched, 0);
    assert!(distance.candidates.iter().all(|candidate| {
        candidate.action == CleanupAction::Held
            && candidate.reasons[0].code == "presence-unavailable"
            && candidate.nearest_player_m.is_none()
    }));

    let items = preview(ITEMS);
    assert_eq!(items.counts.evaluated, 20);
    assert_eq!(items.counts.matched, 20);
    assert_eq!(items.counts.excluded, 0);
    assert_eq!(items.counts.held, 0);

    let subtypes = preview(SUBTYPES);
    assert_eq!(subtypes.counts.evaluated, 20);
    assert_eq!(subtypes.counts.matched, 9);
    assert_eq!(subtypes.counts.excluded, 11);
    assert!(subtypes.candidates.iter().all(|candidate| {
        candidate.action == CleanupAction::Excluded || candidate.action == CleanupAction::Remove
    }));

    let beacon = preview(BEACON);
    assert_eq!(beacon.counts.evaluated, 6);
    assert_eq!(beacon.counts.held, 6);
    assert_eq!(beacon.counts.matched, 0);
    assert!(beacon.candidates.iter().all(|candidate| {
        candidate.action == CleanupAction::Held
            && candidate
                .reasons
                .iter()
                .any(|reason| reason.code == "protection-signal-missing")
    }));
}
