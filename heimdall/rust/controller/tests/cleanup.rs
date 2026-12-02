use heimdall_controller::cleanup::{
    CLEANUP_SCHEMA_VERSION, CleanupAction, CleanupCandidate, CleanupFilters, CleanupJob,
    CleanupJobKind, CleanupPolicy, CleanupPreview, CleanupReason, CleanupSchedule, CleanupSnapshot,
    DueRun, FloatingItem, GridGroup, GridMember, OwnerKind, OwnerRef, PlayerPosition, PowerFilter,
    ProtectionSignal, ProtectionZone, RunRegistry, RunStart, SIGNAL_ACTIVITY, SIGNAL_AUTHORITY,
    SIGNAL_OWNERSHIP, SIGNAL_POWER, SIGNAL_PRESENCE, SignalUsability, due_jobs, zone_signal_id,
};
use std::collections::{BTreeMap, BTreeSet};
use std::num::NonZeroU64;

const NOW: u64 = 10_000_000;
const BEACON_PROVIDER: &str = "scrapyard-scrap-beacon";
const MANIFEST_A: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const MANIFEST_B: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
const MANIFEST_C: &str = "cccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccc";
const MANIFEST_D: &str = "dddddddddddddddddddddddddddddddddddddddddddddddddddddddddddddddd";

/// L2-24: a player's grid (only player grids are archived), so these fixtures keep
/// exercising the archive gate. The NPC path has its own tests below.
fn player_owner() -> OwnerRef {
    OwnerRef {
        kind: OwnerKind::Player,
        id: Some("player-scrap".into()),
        source: Some("engine.BigOwners".into()),
    }
}

fn member(grid_id: &str, position: [f64; 3], blocks: u64) -> GridMember {
    GridMember {
        grid_id: grid_id.into(),
        position,
        owner: player_owner(),
        powered: Some(false),
        blocks: Some(blocks),
        built_at_unix_ms: Some(NOW - 3_600_000),
        last_activity_unix_ms: Some(NOW - 1_800_000),
        occupied: Some(false),
        in_transfer: Some(false),
        economy_station: None,
        faction_tags: None,
        name: None,
    }
}

fn group(id: &str, manifest: Option<&str>, members: Vec<GridMember>) -> GridGroup {
    GridGroup {
        id: id.into(),
        manifest_sha256: manifest.map(str::to_owned),
        members,
    }
}

fn signal(id: &str, observed_at_unix_ms: u64, stale_after_ms: u64) -> ProtectionSignal {
    ProtectionSignal {
        id: id.into(),
        source: "fixture".into(),
        observed_at_unix_ms: Some(observed_at_unix_ms),
        stale_after_ms: Some(stale_after_ms),
    }
}

fn zone(id: &str, center: [f64; 3], active: Option<bool>) -> ProtectionZone {
    ProtectionZone {
        id: id.into(),
        provider: BEACON_PROVIDER.into(),
        kind: "beacon-workspace".into(),
        center,
        radius_m: 100.0,
        owner: Some("scrap-owner".into()),
        active,
    }
}

fn archive(
    subject_id: &str,
    archive_id: &str,
    manifest: &str,
    verified: bool,
) -> heimdall_controller::cleanup::ArchiveRecord {
    heimdall_controller::cleanup::ArchiveRecord {
        subject_id: subject_id.into(),
        archive_id: archive_id.into(),
        manifest_sha256: manifest.into(),
        verified,
        archived_at_unix_ms: NOW - 10_000,
    }
}

fn base_snapshot() -> CleanupSnapshot {
    CleanupSnapshot {
        schema_version: CLEANUP_SCHEMA_VERSION,
        cluster_id: "cluster-a".into(),
        captured_at_unix_ms: NOW,
        signals: vec![
            signal(SIGNAL_OWNERSHIP, NOW - 1_000, 120_000),
            signal(SIGNAL_POWER, NOW - 1_000, 120_000),
            signal(SIGNAL_ACTIVITY, NOW - 1_000, 120_000),
            signal(SIGNAL_PRESENCE, NOW - 1_000, 120_000),
            signal(SIGNAL_AUTHORITY, NOW - 1_000, 120_000),
            signal(&zone_signal_id(BEACON_PROVIDER), NOW - 1_000, 120_000),
        ],
        zones: vec![
            zone("beacon-workspace-1", [0.0, 0.0, 0.0], Some(true)),
            zone("beacon-disabled", [8000.0, 0.0, 0.0], Some(false)),
        ],
        grid_groups: vec![
            group(
                "group-protected",
                None,
                vec![
                    member("grid-p1", [0.0, 0.0, 0.0], 25),
                    member("grid-p2", [50.0, 0.0, 0.0], 25),
                ],
            ),
            group(
                "group-occupied",
                None,
                vec![{
                    let mut occupied = member("grid-o1", [2000.0, 0.0, 0.0], 30);
                    occupied.occupied = Some(true);
                    occupied
                }],
            ),
            group(
                "group-transfer",
                None,
                vec![{
                    let mut transferring = member("grid-t1", [3000.0, 0.0, 0.0], 30);
                    transferring.in_transfer = Some(true);
                    transferring
                }],
            ),
            group(
                "group-eligible",
                None,
                vec![member("grid-e1", [4000.0, 0.0, 0.0], 30)],
            ),
            group(
                "group-archived",
                Some(MANIFEST_A),
                vec![member("grid-d1", [6000.0, 0.0, 0.0], 30)],
            ),
            group(
                "group-boundary",
                None,
                vec![member("grid-b1", [100.0, 0.0, 0.0], 30)],
            ),
            group(
                "group-disabled-zone",
                Some(MANIFEST_B),
                vec![member("grid-z1", [8000.0, 0.0, 0.0], 30)],
            ),
        ],
        floating_items: vec![
            FloatingItem {
                id: "item-stone".into(),
                subtype: "Stone".into(),
                position: [1000.0, 0.0, 0.0],
                owner: OwnerRef {
                    kind: OwnerKind::Unowned,
                    id: None,
                    source: Some("engine".into()),
                },
                dropped_at_unix_ms: Some(NOW - 600_000),
                last_activity_unix_ms: Some(NOW - 1_800_000),
            },
            FloatingItem {
                id: "item-datapad".into(),
                subtype: "Datapad".into(),
                position: [1100.0, 0.0, 0.0],
                owner: OwnerRef {
                    kind: OwnerKind::Unowned,
                    id: None,
                    source: Some("engine".into()),
                },
                dropped_at_unix_ms: Some(NOW - 600_000),
                last_activity_unix_ms: Some(NOW - 1_800_000),
            },
            FloatingItem {
                id: "item-beacon".into(),
                subtype: "Stone".into(),
                position: [10.0, 0.0, 0.0],
                owner: OwnerRef {
                    kind: OwnerKind::Unowned,
                    id: None,
                    source: Some("engine".into()),
                },
                dropped_at_unix_ms: Some(NOW - 600_000),
                last_activity_unix_ms: Some(NOW - 1_800_000),
            },
            FloatingItem {
                id: "item-second-stone".into(),
                subtype: "Stone".into(),
                position: [1300.0, 0.0, 0.0],
                owner: OwnerRef {
                    kind: OwnerKind::Unowned,
                    id: None,
                    source: Some("engine".into()),
                },
                dropped_at_unix_ms: Some(NOW - 600_000),
                last_activity_unix_ms: Some(NOW - 1_800_000),
            },
        ],
        players: vec![PlayerPosition {
            id: "player-1".into(),
            position: [5000.0, 0.0, 0.0],
        }],
        archives: vec![
            archive("group-archived", "archive-a", MANIFEST_A, true),
            archive("group-disabled-zone", "archive-b", MANIFEST_B, true),
        ],
    }
}

fn grid_policy() -> CleanupPolicy {
    CleanupPolicy {
        id: "policy-scrap-grids".into(),
        revision: 3,
        name: "Scrap grids".into(),
        job: CleanupJobKind::GridGroups,
        enabled: true,
        batch_limit: 50,
        archive_before_removal: true,
        required_signals: vec![
            SIGNAL_OWNERSHIP.into(),
            SIGNAL_POWER.into(),
            SIGNAL_ACTIVITY.into(),
            SIGNAL_PRESENCE.into(),
            SIGNAL_AUTHORITY.into(),
        ],
        required_zone_providers: vec![BEACON_PROVIDER.into()],
        filters: CleanupFilters {
            ownership: heimdall_controller::cleanup::OwnershipFilter::AnyOwned,
            power: PowerFilter::Unpowered,
            min_blocks: Some(20),
            max_blocks: Some(200),
            min_age_ms: Some(600_000),
            max_idle_ms: Some(900_000),
            min_player_distance_m: Some(100.0),
            item_subtypes: None,
            protect_zones: true,
            exempt_factions: Vec::new(),
            exempt_grid_names: Vec::new(),
        },
    }
}

fn item_policy() -> CleanupPolicy {
    CleanupPolicy {
        id: "policy-floating-items".into(),
        revision: 1,
        name: "Loose stone".into(),
        job: CleanupJobKind::FloatingItems,
        enabled: true,
        batch_limit: 50,
        archive_before_removal: false,
        required_signals: vec![
            SIGNAL_OWNERSHIP.into(),
            SIGNAL_PRESENCE.into(),
            SIGNAL_ACTIVITY.into(),
        ],
        required_zone_providers: vec![BEACON_PROVIDER.into()],
        filters: CleanupFilters {
            ownership: heimdall_controller::cleanup::OwnershipFilter::Unowned,
            power: PowerFilter::Any,
            min_blocks: None,
            max_blocks: None,
            min_age_ms: Some(300_000),
            max_idle_ms: Some(900_000),
            min_player_distance_m: Some(100.0),
            item_subtypes: Some(BTreeSet::from(["Stone".to_string()])),
            protect_zones: true,
            exempt_factions: Vec::new(),
            exempt_grid_names: Vec::new(),
        },
    }
}

fn backup_policy() -> CleanupPolicy {
    CleanupPolicy {
        id: "policy-grid-backup".into(),
        revision: 1,
        name: "Nightly grid backup".into(),
        job: CleanupJobKind::GridBackup,
        enabled: true,
        batch_limit: 100,
        archive_before_removal: false,
        required_signals: vec![
            SIGNAL_OWNERSHIP.into(),
            SIGNAL_ACTIVITY.into(),
            SIGNAL_AUTHORITY.into(),
        ],
        required_zone_providers: Vec::new(),
        filters: CleanupFilters {
            ownership: heimdall_controller::cleanup::OwnershipFilter::Any,
            power: PowerFilter::Any,
            min_blocks: Some(1),
            max_blocks: None,
            min_age_ms: Some(600_000),
            max_idle_ms: Some(900_000),
            min_player_distance_m: None,
            item_subtypes: None,
            protect_zones: false,
            exempt_factions: Vec::new(),
            exempt_grid_names: Vec::new(),
        },
    }
}

fn candidate<'a>(preview: &'a CleanupPreview, id: &str) -> &'a CleanupCandidate {
    preview
        .candidates
        .iter()
        .find(|candidate| candidate.subject_id == id)
        .unwrap_or_else(|| panic!("no candidate named {id}"))
}

fn codes(candidate: &CleanupCandidate) -> Vec<&'static str> {
    candidate.reasons.iter().map(|reason| reason.code).collect()
}

fn no_claims() -> BTreeMap<String, String> {
    BTreeMap::new()
}

#[test]
fn independent_schedules_and_duplicate_runs() {
    let schedule = |interval_ms: u64, first_run_at_unix_ms: u64| CleanupSchedule {
        interval: NonZeroU64::new(interval_ms).unwrap(),
        first_run_at_unix_ms,
    };
    let jobs = vec![
        CleanupJob {
            id: "items".into(),
            policy_id: "policy-floating-items".into(),
            kind: CleanupJobKind::FloatingItems,
            schedule: schedule(300_000, 0),
        },
        CleanupJob {
            id: "grids".into(),
            policy_id: "policy-scrap-grids".into(),
            kind: CleanupJobKind::GridGroups,
            schedule: schedule(1_200_000, 0),
        },
        CleanupJob {
            id: "backup".into(),
            policy_id: "policy-grid-backup".into(),
            kind: CleanupJobKind::GridBackup,
            schedule: schedule(7_200_000, 0),
        },
    ];

    // Every job reports its own most recent slot. A scheduler starts each one
    // independently; the registry rejects the same job and slot twice.
    let due = |now| -> Vec<(String, u64)> {
        due_jobs(&jobs, now)
            .into_iter()
            .map(|run: DueRun| (run.job_id, run.scheduled_at_unix_ms))
            .collect()
    };
    assert_eq!(
        due(300_000),
        vec![
            ("items".to_string(), 300_000),
            ("grids".to_string(), 0),
            ("backup".to_string(), 0),
        ]
    );
    assert_eq!(
        due(1_200_000),
        vec![
            ("items".to_string(), 1_200_000),
            ("grids".to_string(), 1_200_000),
            ("backup".to_string(), 0),
        ]
    );
    assert_eq!(
        due(7_200_000),
        vec![
            ("items".to_string(), 7_200_000),
            ("grids".to_string(), 7_200_000),
            ("backup".to_string(), 7_200_000),
        ]
    );
    assert_eq!(jobs[0].schedule.slot_at(299_999), 0);
    assert_eq!(jobs[0].schedule.next_run_at(1_200_000), 1_500_000);
    assert_eq!(jobs[1].schedule.next_run_at(1_200_000), 2_400_000);
    assert_eq!(jobs[2].schedule.next_run_at(1_200_000), 7_200_000);
    let later = CleanupSchedule {
        interval: NonZeroU64::new(300_000).unwrap(),
        first_run_at_unix_ms: 1_000_000,
    };
    assert_eq!(later.due_at(999_999), None);
    assert_eq!(later.slot_at(700_000), 1_000_000);

    let mut registry = RunRegistry::new();
    let first = registry.begin("items", 300_000);
    let run_id = match first {
        RunStart::Started { run_id, .. } => run_id,
        other => panic!("expected a started run, got {other:?}"),
    };
    assert_eq!(
        registry.begin("items", 300_000),
        RunStart::Duplicate {
            job_id: "items".into(),
            scheduled_at_unix_ms: 300_000
        }
    );
    assert_eq!(
        registry.begin("items", 600_000),
        RunStart::InProgress {
            job_id: "items".into(),
            run_id
        }
    );
    assert_eq!(registry.active_run("items"), Some(run_id));
    registry.finish(run_id);
    assert_eq!(registry.active_run("items"), None);
    assert!(matches!(
        registry.begin("items", 600_000),
        RunStart::Started { .. }
    ));
    // A different job at the same slot is independent.
    assert!(matches!(
        registry.begin("grids", 300_000),
        RunStart::Started { .. }
    ));
}

#[test]
fn overlapping_grid_cleanup_and_backup_defer_the_second_run() {
    let snapshot = base_snapshot();
    let backup = backup_policy();
    let backup_preview = backup.evaluate(&snapshot, NOW, &no_claims());
    assert_eq!(backup_preview.counts.matched, 6);
    assert_eq!(
        candidate(&backup_preview, "group-archived").action,
        CleanupAction::Archive
    );
    // A backup may capture an occupied grid; it never removes one.
    assert_eq!(
        candidate(&backup_preview, "group-occupied").action,
        CleanupAction::Archive
    );
    assert_eq!(
        candidate(&backup_preview, "group-transfer").action,
        CleanupAction::Excluded
    );

    let claims = backup_preview.claims();
    assert_eq!(
        claims.get("group-archived"),
        Some(&"policy-grid-backup".to_string())
    );

    let grid = grid_policy();
    let grid_preview = grid.evaluate(&snapshot, NOW, &claims);
    let deferred = candidate(&grid_preview, "group-archived");
    assert_eq!(deferred.action, CleanupAction::Deferred);
    assert_eq!(codes(deferred), vec!["deferred-overlapping-run"]);
    assert!(
        deferred.reasons[0]
            .detail
            .as_deref()
            .unwrap()
            .contains("policy-grid-backup")
    );
    assert_eq!(grid_preview.counts.deferred, 6);
    assert_eq!(grid_preview.counts.matched, 0);

    // The same job re-evaluating its own preview is not a conflict.
    let own_claims = grid_preview.claims();
    let rerun = grid.evaluate(&snapshot, NOW, &own_claims);
    assert_eq!(rerun.counts.deferred, 0);
}

#[test]
fn protected_member_protects_the_connected_group() {
    let snapshot = base_snapshot();
    let preview = grid_policy().evaluate(&snapshot, NOW, &no_claims());

    let protected = candidate(&preview, "group-protected");
    assert_eq!(protected.action, CleanupAction::Excluded);
    assert_eq!(codes(protected), vec!["protected-zone"]);
    assert_eq!(protected.members, vec!["grid-p1", "grid-p2"]);
    // grid-p1 is the first member found inside the beacon; the whole group is
    // protected, including grid-p2 which is also inside the radius.
    assert_eq!(protected.protected_members, vec!["grid-p1"]);
    assert_eq!(protected.zones, vec!["beacon-workspace-1"]);

    let occupied = candidate(&preview, "group-occupied");
    assert_eq!(occupied.action, CleanupAction::Excluded);
    assert_eq!(codes(occupied), vec!["occupied"]);
    assert_eq!(occupied.protected_members, vec!["grid-o1"]);

    let transferring = candidate(&preview, "group-transfer");
    assert_eq!(transferring.action, CleanupAction::Excluded);
    assert_eq!(codes(transferring), vec!["in-transfer"]);
    assert_eq!(transferring.protected_members, vec!["grid-t1"]);
}

#[test]
fn player_moving_into_range_between_preview_and_revalidation() {
    let mut snapshot = base_snapshot();
    let policy = grid_policy();
    let approved = policy.evaluate(&snapshot, NOW, &no_claims());
    let archived = candidate(&approved, "group-archived");
    assert_eq!(archived.action, CleanupAction::ArchiveBeforeRemoval);
    assert_eq!(archived.nearest_player_m, Some(1000.0));

    snapshot.captured_at_unix_ms = NOW + 60_000;
    snapshot.players = vec![PlayerPosition {
        id: "player-2".into(),
        position: [6020.0, 0.0, 0.0],
    }];
    let revalidation = policy.revalidate(&approved, &snapshot, NOW + 60_000, &no_claims());
    let change = revalidation
        .changes
        .iter()
        .find(|change| change.subject_id == "group-archived")
        .unwrap();
    assert!(!change.still_eligible);
    assert_eq!(change.previous_action, CleanupAction::ArchiveBeforeRemoval);
    assert_eq!(change.current_action, CleanupAction::Excluded);
    assert!(
        change
            .reasons
            .iter()
            .any(|reason| reason.code == "player-in-range")
    );
    assert!(
        change
            .reasons
            .iter()
            .any(|reason| reason.code == "player-entered-range")
    );

    let current = candidate(&revalidation.preview, "group-archived");
    assert_eq!(current.action, CleanupAction::Excluded);
    assert_eq!(current.nearest_player_m, Some(20.0));

    // A subject that stayed eligible is reported as such, without a fake change.
    let still = revalidation
        .changes
        .iter()
        .find(|change| change.subject_id == "group-disabled-zone")
        .unwrap();
    assert!(still.still_eligible);
    assert!(still.reasons.is_empty());
}

#[test]
fn missing_and_stale_protection_signals_hold_every_subject() {
    let policy = grid_policy();

    let mut missing = base_snapshot();
    missing
        .signals
        .retain(|signal| signal.id != zone_signal_id(BEACON_PROVIDER));
    let preview = policy.evaluate(&missing, NOW, &no_claims());
    assert_eq!(preview.signal_holds.len(), 1);
    assert_eq!(
        preview.signal_holds[0].signal,
        zone_signal_id(BEACON_PROVIDER)
    );
    assert_eq!(preview.signal_holds[0].state, SignalUsability::Missing);
    for candidate in &preview.candidates {
        assert_eq!(candidate.action, CleanupAction::Held);
        assert_eq!(codes(candidate), vec!["protection-signal-missing"]);
    }
    assert_eq!(preview.counts.held, 7);
    assert_eq!(preview.counts.matched, 0);

    let mut stale = base_snapshot();
    for signal in &mut stale.signals {
        if signal.id == zone_signal_id(BEACON_PROVIDER) {
            signal.observed_at_unix_ms = Some(NOW - 500_000);
            signal.stale_after_ms = Some(60_000);
        }
    }
    let preview = policy.evaluate(&stale, NOW, &no_claims());
    assert_eq!(preview.signal_holds[0].state, SignalUsability::Stale);
    assert_eq!(
        codes(candidate(&preview, "group-archived")),
        vec!["protection-signal-stale"]
    );

    // Every required signal is checked, not just zones.
    let mut no_presence = base_snapshot();
    no_presence
        .signals
        .retain(|signal| signal.id != SIGNAL_PRESENCE);
    let preview = grid_policy().evaluate(&no_presence, NOW, &no_claims());
    assert!(
        preview
            .signal_holds
            .iter()
            .any(|hold| hold.signal == SIGNAL_PRESENCE && hold.state == SignalUsability::Missing)
    );

    // An item policy that does not require authority is not held by its absence.
    let mut items = base_snapshot();
    items.signals.retain(|signal| signal.id != SIGNAL_AUTHORITY);
    let preview = item_policy().evaluate(&items, NOW, &no_claims());
    assert!(preview.signal_holds.is_empty());
    assert_eq!(
        candidate(&preview, "item-stone").action,
        CleanupAction::Remove
    );
}

#[test]
fn scrap_beacon_fixture_uses_a_generic_provider() {
    let snapshot = base_snapshot();
    let preview = grid_policy().evaluate(&snapshot, NOW, &no_claims());

    // Exactly on the 100 m boundary is protected; the rule is inclusive.
    let boundary = candidate(&preview, "group-boundary");
    assert_eq!(boundary.action, CleanupAction::Excluded);
    assert_eq!(codes(boundary), vec!["protected-zone"]);
    assert_eq!(boundary.zones, vec!["beacon-workspace-1"]);

    // A disabled beacon does not protect: the generic provider reports it as
    // inactive and the group is eligible.
    let disabled = candidate(&preview, "group-disabled-zone");
    assert_eq!(disabled.action, CleanupAction::ArchiveBeforeRemoval);
    assert_eq!(
        disabled
            .reasons
            .iter()
            .map(|reason| reason.code)
            .collect::<Vec<_>>(),
        vec!["matched-policy", "archive-verified"]
    );

    // Unknown zone state is a hold, never a silent match.
    let mut unknown = base_snapshot();
    unknown.zones[0].active = None;
    let preview = grid_policy().evaluate(&unknown, NOW, &no_claims());
    let boundary = candidate(&preview, "group-boundary");
    assert_eq!(boundary.action, CleanupAction::Held);
    assert_eq!(codes(boundary), vec!["zone-state-unknown"]);
}

#[test]
fn archive_prerequisite_blocks_grid_removal() {
    let mut snapshot = base_snapshot();
    let policy = grid_policy();
    let preview = policy.evaluate(&snapshot, NOW, &no_claims());
    assert_eq!(
        candidate(&preview, "group-eligible").action,
        CleanupAction::Held
    );
    assert_eq!(
        codes(candidate(&preview, "group-eligible")),
        vec!["archive-required"]
    );

    snapshot
        .archives
        .push(archive("group-eligible", "archive-c", MANIFEST_C, false));
    let preview = policy.evaluate(&snapshot, NOW, &no_claims());
    assert_eq!(
        codes(candidate(&preview, "group-eligible")),
        vec!["archive-unverified"]
    );

    let mut without_manifest = snapshot.clone();
    without_manifest
        .archives
        .iter_mut()
        .find(|archive| archive.subject_id == "group-eligible")
        .unwrap()
        .verified = true;
    let preview = policy.evaluate(&without_manifest, NOW, &no_claims());
    assert_eq!(
        codes(candidate(&preview, "group-eligible")),
        vec!["archive-manifest-unknown"]
    );

    let mut with_manifest = without_manifest.clone();
    with_manifest
        .grid_groups
        .iter_mut()
        .find(|group| group.id == "group-eligible")
        .unwrap()
        .manifest_sha256 = Some(MANIFEST_D.to_string());
    let preview = policy.evaluate(&with_manifest, NOW, &no_claims());
    assert_eq!(
        codes(candidate(&preview, "group-eligible")),
        vec!["archive-mismatch"]
    );

    let mut verified = snapshot.clone();
    verified
        .grid_groups
        .iter_mut()
        .find(|group| group.id == "group-eligible")
        .unwrap()
        .manifest_sha256 = Some(MANIFEST_C.to_string());
    verified
        .archives
        .iter_mut()
        .find(|archive| archive.subject_id == "group-eligible")
        .unwrap()
        .verified = true;
    let preview = policy.evaluate(&verified, NOW, &no_claims());
    let eligible = candidate(&preview, "group-eligible");
    assert_eq!(eligible.action, CleanupAction::ArchiveBeforeRemoval);
    assert_eq!(eligible.archive_id.as_deref(), Some("archive-c"));
    assert!(codes(eligible).contains(&"archive-verified"));

    let mut invalid = verified.clone();
    invalid
        .archives
        .iter_mut()
        .find(|archive| archive.subject_id == "group-eligible")
        .unwrap()
        .archive_id = "   ".into();
    let preview = policy.evaluate(&invalid, NOW, &no_claims());
    assert_eq!(
        codes(candidate(&preview, "group-eligible")),
        vec!["archive-invalid"]
    );

    // Without the archive requirement the same group is a plain removal.
    let mut policy = grid_policy();
    policy.archive_before_removal = false;
    let preview = policy.evaluate(&snapshot, NOW, &no_claims());
    assert_eq!(
        candidate(&preview, "group-eligible").action,
        CleanupAction::Remove
    );
}

#[test]
fn filters_exclude_each_configured_dimension() {
    let snapshot = base_snapshot();
    let scenario = |mutate: &dyn Fn(&mut CleanupPolicy)| -> CleanupCandidate {
        let mut policy = grid_policy();
        mutate(&mut policy);
        let preview = policy.evaluate(&snapshot, NOW, &no_claims());
        candidate(&preview, "group-archived").clone()
    };

    let owner = scenario(&|policy| {
        policy.filters.ownership =
            heimdall_controller::cleanup::OwnershipFilter::OwnerIds(vec!["player-owner".into()]);
    });
    assert_eq!(owner.action, CleanupAction::Excluded);
    assert_eq!(codes(&owner), vec!["owner-not-selected"]);

    let power = scenario(&|policy| policy.filters.power = PowerFilter::Powered);
    assert_eq!(power.action, CleanupAction::Excluded);
    assert_eq!(codes(&power), vec!["power-not-selected"]);

    let too_small = scenario(&|policy| policy.filters.min_blocks = Some(100));
    assert_eq!(too_small.action, CleanupAction::Excluded);
    assert_eq!(codes(&too_small), vec!["size-below-minimum"]);

    let too_large = scenario(&|policy| policy.filters.max_blocks = Some(10));
    assert_eq!(too_large.action, CleanupAction::Excluded);
    assert_eq!(codes(&too_large), vec!["size-above-maximum"]);

    let too_young = scenario(&|policy| policy.filters.min_age_ms = Some(10_000_000));
    assert_eq!(too_young.action, CleanupAction::Excluded);
    assert_eq!(codes(&too_young), vec!["too-young"]);

    let too_active = scenario(&|policy| policy.filters.max_idle_ms = Some(10_000_000));
    assert_eq!(too_active.action, CleanupAction::Excluded);
    assert_eq!(codes(&too_active), vec!["recent-activity"]);

    let too_close = scenario(&|policy| policy.filters.min_player_distance_m = Some(5_000.0));
    assert_eq!(too_close.action, CleanupAction::Excluded);
    assert_eq!(codes(&too_close), vec!["player-in-range"]);
}

#[test]
fn unknown_observations_hold_instead_of_matching() {
    let snapshot = base_snapshot();
    let policy = grid_policy();
    let scenario = |mutate: &dyn Fn(&mut GridMember)| -> CleanupCandidate {
        let mut snapshot = snapshot.clone();
        let member = snapshot
            .grid_groups
            .iter_mut()
            .find(|group| group.id == "group-archived")
            .unwrap();
        mutate(&mut member.members[0]);
        let preview = policy.evaluate(&snapshot, NOW, &no_claims());
        candidate(&preview, "group-archived").clone()
    };

    let powered = scenario(&|member| member.powered = None);
    assert_eq!(powered.action, CleanupAction::Held);
    assert_eq!(codes(&powered), vec!["power-unknown"]);

    let blocks = scenario(&|member| member.blocks = None);
    assert_eq!(blocks.action, CleanupAction::Held);
    assert_eq!(codes(&blocks), vec!["size-unknown"]);

    let age = scenario(&|member| member.built_at_unix_ms = None);
    assert_eq!(age.action, CleanupAction::Held);
    assert_eq!(codes(&age), vec!["age-unknown"]);

    let activity = scenario(&|member| member.last_activity_unix_ms = None);
    assert_eq!(activity.action, CleanupAction::Held);
    assert_eq!(codes(&activity), vec!["activity-unknown"]);

    let owner = scenario(&|member| {
        member.owner = OwnerRef {
            kind: OwnerKind::Unknown,
            id: None,
            source: None,
        }
    });
    assert_eq!(owner.action, CleanupAction::Held);
    assert_eq!(codes(&owner), vec!["ownership-unknown"]);

    let occupied = scenario(&|member| member.occupied = None);
    assert_eq!(occupied.action, CleanupAction::Held);
    assert_eq!(codes(&occupied), vec!["occupancy-unknown"]);

    let transfer = scenario(&|member| member.in_transfer = None);
    assert_eq!(transfer.action, CleanupAction::Held);
    assert_eq!(codes(&transfer), vec!["authority-unknown"]);
}

#[test]
fn floating_items_respect_subtypes_zones_and_batch_limit() {
    let snapshot = base_snapshot();
    let policy = item_policy();
    let preview = policy.evaluate(&snapshot, NOW, &no_claims());

    assert_eq!(
        candidate(&preview, "item-stone").action,
        CleanupAction::Remove
    );
    assert_eq!(
        codes(candidate(&preview, "item-stone")),
        vec!["matched-floating-item"]
    );
    let datapad = candidate(&preview, "item-datapad");
    assert_eq!(datapad.action, CleanupAction::Excluded);
    assert_eq!(codes(datapad), vec!["subtype-not-selected"]);

    let beacon = candidate(&preview, "item-beacon");
    assert_eq!(beacon.action, CleanupAction::Excluded);
    assert_eq!(codes(beacon), vec!["protected-zone"]);
    assert_eq!(beacon.zones, vec!["beacon-workspace-1"]);

    let mut limited = item_policy();
    limited.batch_limit = 1;
    let preview = limited.evaluate(&snapshot, NOW, &no_claims());
    // Candidates are ordered by subject id, so the first eligible item is
    // item-second-stone and item-stone is deferred.
    assert_eq!(
        candidate(&preview, "item-second-stone").action,
        CleanupAction::Remove
    );
    let deferred = candidate(&preview, "item-stone");
    assert_eq!(deferred.action, CleanupAction::Deferred);
    assert_eq!(codes(deferred), vec!["batch-limit-reached"]);
    assert_eq!(preview.counts.matched, 1);
    assert_eq!(preview.counts.deferred, 1);

    let mut recent = base_snapshot();
    recent
        .floating_items
        .iter_mut()
        .for_each(|item| item.dropped_at_unix_ms = Some(NOW - 1_000));
    let preview = policy.evaluate(&recent, NOW, &no_claims());
    assert_eq!(codes(candidate(&preview, "item-stone")), vec!["too-young"]);
}

#[test]
fn preview_example_for_report() {
    let snapshot = base_snapshot();
    let preview = grid_policy().evaluate(&snapshot, NOW, &no_claims());
    assert_eq!(preview.counts.evaluated, 7);
    assert_eq!(preview.counts.matched, 2);
    assert_eq!(preview.counts.excluded, 4);
    assert_eq!(preview.counts.held, 1);
    assert_eq!(preview.counts.deferred, 0);
    assert!(preview.dry_run);
    assert!(preview.signal_holds.is_empty());
    println!(
        "{}",
        serde_json::to_string_pretty(&preview).expect("preview serializes")
    );
    assert!(
        serde_json::to_string(&preview)
            .unwrap()
            .contains("archive-before-removal")
    );
    assert_eq!(
        serde_json::to_value(CleanupReason {
            code: "matched-policy",
            detail: None,
            member: None
        })
        .unwrap()["code"],
        "matched-policy"
    );
}

/// L2-24: an NPC-owned copy of a member (no big owner has a Steam account).
fn npc_member(grid_id: &str, position: [f64; 3], blocks: u64) -> GridMember {
    GridMember {
        owner: OwnerRef {
            kind: OwnerKind::Npc,
            id: Some("9101".into()),
            source: Some("engine.BigOwners".into()),
        },
        ..member(grid_id, position, blocks)
    }
}

fn snapshot_with(groups: Vec<GridGroup>) -> CleanupSnapshot {
    CleanupSnapshot {
        grid_groups: groups,
        archives: Vec::new(),
        ..base_snapshot()
    }
}

#[test]
fn l2_24_economy_station_is_held_whatever_the_policy() {
    let mut station = npc_member("grid-station", [2000.0, 0.0, 0.0], 50);
    station.economy_station = Some(true);
    let snapshot = snapshot_with(vec![
        group("group-station", None, vec![station.clone()]),
        // A player ship docked to the station is part of its group: also held.
        group(
            "group-docked",
            None,
            vec![member("grid-ship", [2010.0, 0.0, 0.0], 30), station],
        ),
    ]);
    let mut any = grid_policy();
    any.filters.ownership = heimdall_controller::cleanup::OwnershipFilter::Any;
    for policy in [grid_policy(), any, backup_policy()] {
        let preview = policy.evaluate(&snapshot, NOW, &no_claims());
        for id in ["group-station", "group-docked"] {
            let held = candidate(&preview, id);
            assert_eq!(held.action, CleanupAction::Held, "{} {id}", policy.id);
            assert_eq!(codes(held), vec!["economy-station"]);
            assert_eq!(held.reasons[0].member.as_deref(), Some("grid-station"));
        }
    }
}

#[test]
fn l2_24_npc_grid_is_removed_without_an_archive() {
    let snapshot = snapshot_with(vec![
        group(
            "group-npc",
            Some(MANIFEST_A),
            vec![npc_member("grid-n1", [2000.0, 0.0, 0.0], 50)],
        ),
        group(
            "group-player",
            Some(MANIFEST_B),
            vec![member("grid-p1", [2500.0, 0.0, 0.0], 50)],
        ),
        // Mixed ownership counts as a player grid (the safe side): archived first.
        group(
            "group-mixed",
            Some(MANIFEST_C),
            vec![
                npc_member("grid-m1", [3000.0, 0.0, 0.0], 30),
                member("grid-m2", [3010.0, 0.0, 0.0], 30),
            ],
        ),
    ]);
    let preview = grid_policy().evaluate(&snapshot, NOW, &no_claims());
    let npc = candidate(&preview, "group-npc");
    assert_eq!(npc.action, CleanupAction::Remove);
    assert_eq!(codes(npc), vec!["matched-policy", "not-a-player-grid"]);
    assert_eq!(
        codes(candidate(&preview, "group-player")),
        vec!["archive-required"]
    );
    assert_eq!(
        codes(candidate(&preview, "group-mixed")),
        vec!["archive-required"]
    );
    // An NPC grid still has to match the policy and pass every protection.
    let mut near = snapshot.clone();
    near.players[0].position = [2010.0, 0.0, 0.0];
    let preview = grid_policy().evaluate(&near, NOW, &no_claims());
    assert_eq!(
        candidate(&preview, "group-npc").action,
        CleanupAction::Excluded
    );
}

#[test]
fn l2_24_a_backup_job_skips_npc_grids() {
    let snapshot = snapshot_with(vec![
        group(
            "group-npc",
            Some(MANIFEST_A),
            vec![npc_member("grid-n1", [2000.0, 0.0, 0.0], 50)],
        ),
        group(
            "group-player",
            Some(MANIFEST_B),
            vec![member("grid-p1", [2500.0, 0.0, 0.0], 50)],
        ),
    ]);
    let preview = backup_policy().evaluate(&snapshot, NOW, &no_claims());
    let npc = candidate(&preview, "group-npc");
    assert_eq!(npc.action, CleanupAction::Excluded);
    assert_eq!(codes(npc), vec!["not-a-player-grid"]);
    assert_eq!(
        candidate(&preview, "group-player").action,
        CleanupAction::Archive
    );
}

#[test]
fn l2_24_older_observations_without_the_station_flag_still_parse() {
    let json = serde_json::to_value(member("grid-x", [0.0, 0.0, 0.0], 5)).unwrap();
    assert!(json.get("economyStation").is_none());
    let mut station = member("grid-x", [0.0, 0.0, 0.0], 5);
    station.economy_station = Some(true);
    let json = serde_json::to_value(&station).unwrap();
    assert_eq!(json["economyStation"], true);
    let back: GridMember = serde_json::from_value(json).unwrap();
    assert_eq!(back.economy_station, Some(true));
}

#[test]
fn l2_24b_a_ship_docked_to_a_station_is_judged_on_its_own() {
    // The plugin splits a group holding a station into its mechanical parts (L9-10 #3), so a
    // junk ship docked by connector or landing gear arrives as its own subject.
    let mut station = npc_member("grid-station", [2000.0, 0.0, 0.0], 50);
    station.economy_station = Some(true);
    let rotor_head = npc_member("grid-station-rotor", [2005.0, 0.0, 0.0], 3);
    let snapshot = snapshot_with(vec![
        group("group-station", None, vec![station, rotor_head]),
        group(
            "group-junk-docked",
            Some(MANIFEST_A),
            vec![npc_member("grid-junk", [2010.0, 0.0, 0.0], 30)],
        ),
        group(
            "group-player-docked",
            Some(MANIFEST_B),
            vec![member("grid-ship", [2020.0, 0.0, 0.0], 30)],
        ),
    ]);
    let preview = grid_policy().evaluate(&snapshot, NOW, &no_claims());
    let held = candidate(&preview, "group-station");
    assert_eq!(held.action, CleanupAction::Held);
    assert_eq!(codes(held), vec!["economy-station"]);
    let junk = candidate(&preview, "group-junk-docked");
    assert_eq!(junk.action, CleanupAction::Remove);
    assert_eq!(codes(junk), vec!["matched-policy", "not-a-player-grid"]);
    assert_eq!(
        codes(candidate(&preview, "group-player-docked")),
        vec!["archive-required"]
    );
}
