//! L2-26: cleanup exemptions (BACKUP-SCHEDULES.md section 7): `exemptFactions` and
//! `exemptGridNames` in a policy's filters hold a whole group, before every other check.

use heimdall_authority::ClusterId;
use heimdall_controller::AuthorityStore;
use heimdall_controller::backup_jobs::{BackupJobStore, JobError, JobRequest};
use heimdall_controller::cleanup::{
    CleanupAction, CleanupFilters, CleanupJobKind, CleanupPolicy, CleanupPreview, CleanupSnapshot,
    GridGroup, GridMember, OwnerKind, OwnerRef, OwnershipFilter, grid_name_matches,
};
use serde_json::json;
use std::collections::BTreeMap;
use std::num::NonZeroU128;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU32, Ordering};

const NOW: u64 = 10_000_000;
static NEXT: AtomicU32 = AtomicU32::new(0);

fn member(grid_id: &str, name: Option<&str>, tags: Option<&[&str]>) -> GridMember {
    GridMember {
        grid_id: grid_id.into(),
        position: [0.0, 0.0, 0.0],
        owner: OwnerRef {
            // L2-28: only an NPC-owned grid can be exempt.
            kind: OwnerKind::Npc,
            id: Some("1001".into()),
            source: Some("engine.BigOwners".into()),
        },
        powered: Some(false),
        blocks: Some(50),
        built_at_unix_ms: Some(NOW - 3_600_000),
        last_activity_unix_ms: Some(NOW - 1_800_000),
        occupied: Some(false),
        in_transfer: Some(false),
        economy_station: None,
        faction_tags: tags.map(|tags| tags.iter().map(|t| (*t).to_owned()).collect()),
        name: name.map(str::to_owned),
    }
}

/// L2-28: a player's grid, which can never be exempt.
fn player(grid_id: &str, name: Option<&str>, tags: Option<&[&str]>) -> GridMember {
    let mut member = member(grid_id, name, tags);
    member.owner.kind = OwnerKind::Player;
    member
}

fn group(id: &str, members: Vec<GridMember>) -> GridGroup {
    GridGroup {
        id: id.into(),
        manifest_sha256: None,
        members,
    }
}

fn snapshot(groups: Vec<GridGroup>) -> CleanupSnapshot {
    CleanupSnapshot {
        schema_version: 1,
        cluster_id: "cluster-test".into(),
        captured_at_unix_ms: NOW,
        signals: Vec::new(),
        zones: Vec::new(),
        grid_groups: groups,
        floating_items: Vec::new(),
        players: Vec::new(),
        archives: Vec::new(),
    }
}

fn policy(job: CleanupJobKind, factions: &[&str], names: &[&str]) -> CleanupPolicy {
    let mut filters = CleanupFilters::defaults();
    filters.ownership = OwnershipFilter::Any;
    filters.protect_zones = false;
    filters.exempt_factions = factions.iter().map(|s| (*s).to_owned()).collect();
    filters.exempt_grid_names = names.iter().map(|s| (*s).to_owned()).collect();
    CleanupPolicy {
        id: "exempt".into(),
        revision: 1,
        name: "exemptions".into(),
        job,
        enabled: true,
        batch_limit: 50,
        archive_before_removal: true,
        required_signals: Vec::new(),
        required_zone_providers: Vec::new(),
        filters,
    }
}

fn verdict<'a>(
    preview: &'a CleanupPreview,
    id: &str,
) -> (CleanupAction, &'static str, Option<&'a str>) {
    let candidate = preview
        .candidates
        .iter()
        .find(|c| c.subject_id == id)
        .unwrap_or_else(|| panic!("no candidate {id}"));
    let first = candidate.reasons.first();
    (
        candidate.action,
        first.map(|r| r.code).unwrap_or(""),
        first.and_then(|r| r.member.as_deref()),
    )
}

#[test]
fn grid_name_patterns_are_whole_name_case_insensitive_globs() {
    for (pattern, name, expected) in [
        ("Trade Hub*", "Trade Hub", true),
        ("Trade Hub*", "trade hub north", true),
        ("Trade Hub*", "Old Trade Hub", false),
        ("*[keep]*", "Miner [KEEP] 2", true),
        ("*[keep]*", "Miner keep", false),
        ("Event Arena", "event arena", true),
        ("Event Arena", "Event Arena 2", false),
        ("Ship ?", "Ship 7", true),
        ("Ship ?", "Ship 12", false),
        ("Ship ?", "Ship ", false),
        ("a*b*c", "aXXbYYc", true),
        ("a*b*c", "aXXbYY", false),
        ("*a", "banana", true),
        ("**x", "x", true),
        ("Base.1", "Base.1", true),
        ("Base.1", "BaseX1", false),
        ("Ålesund*", "ålesund port", true),
    ] {
        assert_eq!(
            grid_name_matches(pattern, name),
            expected,
            "{pattern} vs {name}"
        );
    }
}

#[test]
fn exemption_lists_are_validated_with_the_field() {
    let ok = policy(
        CleanupJobKind::GridGroups,
        &["SPRT", "mine"],
        &["Trade Hub*", "*[keep]*", "Event Arena"],
    );
    assert_eq!(ok.filters.validate_exemptions(), Ok(()));
    assert_eq!(CleanupFilters::defaults().validate_exemptions(), Ok(()));

    let long_tag = "ABCDEFGHI";
    let long_name = "x".repeat(65);
    let many: Vec<String> = (0..101).map(|i| format!("T{i}")).collect();
    let many_refs: Vec<&str> = many.iter().map(String::as_str).collect();
    let factions = "filters.exemptFactions";
    let names = "filters.exemptGridNames";
    for (tags, patterns, field) in [
        (vec![""], vec![], factions),
        (vec![" "], vec![], factions),
        (vec![long_tag], vec![], factions),
        (vec!["SPRT", "sprt"], vec![], factions),
        (vec!["A\tB"], vec![], factions),
        (many_refs.clone(), vec![], factions),
        (vec![], vec![""], names),
        (vec![], vec!["*"], names),
        // L2-28 (L9-13 #14): no literal character, and leading or trailing spaces.
        (vec![], vec!["?*"], names),
        (vec![], vec!["*?"], names),
        (vec![], vec!["??"], names),
        (vec![], vec!["Trade Hub* "], names),
        (vec![" SPRT"], vec![], factions),
        (vec![], vec!["***"], names),
        (vec![], vec![long_name.as_str()], names),
        (vec![], vec!["Base", "BASE"], names),
        (vec![], many_refs.clone(), names),
    ] {
        let bad = policy(CleanupJobKind::GridGroups, &tags, &patterns);
        assert_eq!(
            bad.filters.validate_exemptions(),
            Err(field),
            "{tags:?} {patterns:?}"
        );
    }
    // The limits themselves are allowed.
    let hundred: Vec<&str> = many_refs[..100].to_vec();
    let edge = policy(CleanupJobKind::GridGroups, &hundred, &[&"y".repeat(64)]);
    assert_eq!(edge.filters.validate_exemptions(), Ok(()));
    let eight = policy(CleanupJobKind::GridGroups, &["ABCDEFGH"], &["a?"]);
    assert_eq!(eight.filters.validate_exemptions(), Ok(()));
}

#[test]
fn an_exemption_holds_the_whole_group_for_cleanup_and_backup() {
    let world = snapshot(vec![
        // A faction member's ship, docked to a stranger's: the whole group is held.
        group(
            "g-faction",
            vec![
                member("m-stranger", Some("Hauler"), Some(&[])),
                member("m-sprt", Some("Tug"), Some(&["sprt"])),
            ],
        ),
        group(
            "g-name",
            vec![member("m-hub", Some("Trade Hub East"), Some(&["XYZ"]))],
        ),
        group(
            "g-plain",
            vec![member("m-plain", Some("Wreck"), Some(&["XYZ"]))],
        ),
    ]);
    for job in [CleanupJobKind::GridGroups, CleanupJobKind::GridBackup] {
        let preview =
            policy(job, &["SPRT"], &["Trade Hub*"]).evaluate(&world, NOW, &BTreeMap::new());
        assert_eq!(
            verdict(&preview, "g-faction"),
            (CleanupAction::Held, "exempt-faction", Some("m-sprt")),
            "{job:?}"
        );
        assert_eq!(
            verdict(&preview, "g-name"),
            (CleanupAction::Held, "exempt-grid-name", Some("m-hub")),
            "{job:?}"
        );
        let (_, code, _) = verdict(&preview, "g-plain");
        assert!(!code.starts_with("exempt"), "{job:?} {code}");
        let held = preview
            .candidates
            .iter()
            .find(|c| c.subject_id == "g-name")
            .unwrap();
        assert_eq!(held.protected_members, vec!["m-hub".to_owned()]);
        assert!(
            held.reasons[0]
                .detail
                .as_deref()
                .unwrap()
                .contains("Trade Hub*")
        );
    }
}

#[test]
fn an_exemption_comes_before_every_other_check_but_after_a_station() {
    let mut occupied = member("m-occupied", Some("Event Arena"), Some(&[]));
    occupied.occupied = Some(true);
    occupied.in_transfer = Some(true);
    let mut station = member("m-station", Some("Event Arena"), Some(&[]));
    station.economy_station = Some(true);
    let world = snapshot(vec![
        group("g-occupied", vec![occupied]),
        group("g-station", vec![station]),
    ]);
    let mut claims = BTreeMap::new();
    claims.insert("g-occupied".to_owned(), "another-policy".to_owned());
    let preview =
        policy(CleanupJobKind::GridGroups, &[], &["event arena"]).evaluate(&world, NOW, &claims);
    assert_eq!(verdict(&preview, "g-occupied").1, "exempt-grid-name");
    assert_eq!(verdict(&preview, "g-station").1, "economy-station");
}

#[test]
fn an_observation_without_the_fields_holds_every_group_when_in_doubt() {
    let world = snapshot(vec![
        group("g-old", vec![member("m-old", None, None)]),
        group("g-no-tags", vec![member("m-no-tags", Some("Wreck"), None)]),
        group("g-no-name", vec![member("m-no-name", None, Some(&[]))]),
    ]);
    // Faction list only: a missing name doesn't matter, missing tags hold.
    let preview =
        policy(CleanupJobKind::GridGroups, &["SPRT"], &[]).evaluate(&world, NOW, &BTreeMap::new());
    assert_eq!(verdict(&preview, "g-old").1, "exemption-unknown");
    assert_eq!(verdict(&preview, "g-no-tags").1, "exemption-unknown");
    assert_ne!(verdict(&preview, "g-no-name").1, "exemption-unknown");
    // Name list only.
    let preview =
        policy(CleanupJobKind::GridGroups, &[], &["Hub*"]).evaluate(&world, NOW, &BTreeMap::new());
    assert_eq!(verdict(&preview, "g-old").1, "exemption-unknown");
    assert_ne!(verdict(&preview, "g-no-tags").1, "exemption-unknown");
    assert_eq!(verdict(&preview, "g-no-name").1, "exemption-unknown");
    // No lists: older observations behave as before.
    let preview =
        policy(CleanupJobKind::GridGroups, &[], &[]).evaluate(&world, NOW, &BTreeMap::new());
    for id in ["g-old", "g-no-tags", "g-no-name"] {
        assert!(!verdict(&preview, id).1.starts_with("exempt"), "{id}");
    }
    // A match in one member wins over a missing field in another.
    let mixed = snapshot(vec![group(
        "g-mixed",
        vec![
            member("m-a", None, None),
            member("m-b", Some("Hub 1"), Some(&[])),
        ],
    )]);
    let preview =
        policy(CleanupJobKind::GridGroups, &[], &["Hub*"]).evaluate(&mixed, NOW, &BTreeMap::new());
    assert_eq!(
        verdict(&preview, "g-mixed"),
        (CleanupAction::Held, "exempt-grid-name", Some("m-b"))
    );
}

#[test]
fn policies_and_observations_round_trip_and_old_ones_still_parse() {
    // An older policy without the fields parses with empty lists, and an empty list is
    // not written back, so a stored policy's text doesn't change.
    let mut value = serde_json::to_value(policy(CleanupJobKind::GridGroups, &[], &[])).unwrap();
    assert!(value["filters"].get("exemptFactions").is_none());
    assert!(value["filters"].get("exemptGridNames").is_none());
    value["filters"]["exemptFactions"] = json!(["SPRT"]);
    value["filters"]["exemptGridNames"] = json!(["Trade Hub*"]);
    let parsed: CleanupPolicy = serde_json::from_value(value).unwrap();
    assert_eq!(parsed.filters.exempt_factions, vec!["SPRT".to_owned()]);
    assert_eq!(
        parsed.filters.exempt_grid_names,
        vec!["Trade Hub*".to_owned()]
    );

    let old: GridMember = serde_json::from_value(json!({
        "gridId": "1", "position": [0.0, 0.0, 0.0], "owner": {"kind": "player", "id": "1", "source": "x"},
        "powered": null, "blocks": 1, "builtAtUnixMs": null, "lastActivityUnixMs": null,
        "occupied": false, "inTransfer": false
    }))
    .unwrap();
    assert!(old.faction_tags.is_none() && old.name.is_none());
    let new = serde_json::to_value(member("2", Some("Hub"), Some(&["SPRT"]))).unwrap();
    assert_eq!(new["factionTags"], json!(["SPRT"]));
    assert_eq!(new["name"], json!("Hub"));
}

struct Lab(PathBuf);

impl Drop for Lab {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

#[test]
fn a_cleanup_job_with_a_bad_list_is_refused_with_the_field() {
    let lab = Lab(std::env::temp_dir().join(format!(
        "heimdall-exemptions-{}-{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::SeqCst)
    )));
    let _ = std::fs::remove_dir_all(&lab.0);
    std::fs::create_dir_all(&lab.0).unwrap();
    let db = lab.0.join("authority.db");
    drop(AuthorityStore::open(&db, ClusterId(NonZeroU128::new(1).unwrap())).unwrap());
    let mut store = BackupJobStore::open(&db).unwrap();

    let job = |policy: CleanupPolicy| JobRequest::Cleanup {
        node: "alpha".into(),
        policy,
        mode: "dry-run".into(),
        max_removals: None,
        run_id: None,
    };
    let bad = job(policy(CleanupJobKind::GridGroups, &[], &["*"]));
    let error = store.create(&bad, "operator", None, NOW).unwrap_err();
    assert!(
        matches!(
            error,
            JobError::CleanupPolicyInvalid("filters.exemptGridNames")
        ),
        "{error:?}"
    );
    assert_eq!(error.status_code(), (400, "cleanup-policy-invalid"));
    let bad = job(policy(CleanupJobKind::GridGroups, &["TOOLONGTAG"], &[]));
    assert!(matches!(
        store.create(&bad, "operator", None, NOW),
        Err(JobError::CleanupPolicyInvalid("filters.exemptFactions"))
    ));
    let good = job(policy(
        CleanupJobKind::GridGroups,
        &["SPRT"],
        &["Trade Hub*"],
    ));
    let (view, _) = store.create(&good, "operator", None, NOW).unwrap();
    assert_eq!(
        view.request["policy"]["filters"]["exemptFactions"],
        json!(["SPRT"])
    );
}

#[test]
fn a_players_grid_never_shields_anything() {
    // L9-13 #7: a player's one-block grid named to match, locked onto a junk structure.
    // L9-13 #8: a player faction using an exempt tag.
    let world = snapshot(vec![
        group(
            "g-junk",
            vec![
                player("m-tag", Some("x [keep]"), Some(&[])),
                player("m-spam", Some("Spam"), Some(&[])),
            ],
        ),
        group(
            "g-player-sprt",
            vec![player("m-sprt", Some("Tug"), Some(&["SPRT"]))],
        ),
        // A player's grid without the fields doesn't hold anything either.
        group("g-player-unknown", vec![player("m-unknown", None, None)]),
        // The NPC grid with the name is held.
        group(
            "g-npc",
            vec![member("m-npc", Some("Base [keep]"), Some(&[]))],
        ),
    ]);
    let preview = policy(CleanupJobKind::GridGroups, &["SPRT"], &["*[keep]*"]).evaluate(
        &world,
        NOW,
        &BTreeMap::new(),
    );
    for id in ["g-junk", "g-player-sprt", "g-player-unknown"] {
        let (_, code, _) = verdict(&preview, id);
        assert!(!code.starts_with("exempt"), "{id}: {code}");
    }
    assert_eq!(
        verdict(&preview, "g-npc"),
        (CleanupAction::Held, "exempt-grid-name", Some("m-npc"))
    );
}

#[test]
fn a_claimed_capture_all_carries_the_queued_restores_archives() {
    let lab = Lab(std::env::temp_dir().join(format!(
        "heimdall-pins-{}-{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::SeqCst)
    )));
    let _ = std::fs::remove_dir_all(&lab.0);
    std::fs::create_dir_all(&lab.0).unwrap();
    let db = lab.0.join("authority.db");
    drop(AuthorityStore::open(&db, ClusterId(NonZeroU128::new(1).unwrap())).unwrap());
    let mut store = BackupJobStore::open(&db).unwrap();
    let restore = |archive: &str| -> JobRequest {
        serde_json::from_value(json!({"kind": "restore", "node": "beta", "archiveId": archive, "placement": "original"}))
            .unwrap()
    };
    store
        .create(&restore("a-pinned-1"), "operator", None, NOW)
        .unwrap();
    store
        .create(&restore("a-pinned-2"), "operator", None, NOW)
        .unwrap();
    let (done, _) = store
        .create(&restore("a-done"), "operator", None, NOW)
        .unwrap();
    store.cancel(&done.job_id, NOW).unwrap();

    // L9-13 #11: the generic route's path ignores a client runId and retention.
    let (job, _) = store
        .queue_capture_all_effective("alpha", "manual", "players", "operator", None, NOW + 1)
        .unwrap();
    assert_ne!(
        job.request["runId"],
        json!("0123456789abcdef0123456789abcdef")
    );
    assert_eq!(
        job.request["retention"],
        json!({"keepCount": 5, "keepDays": 14, "vaultCapGiB": 0})
    );
    assert!(matches!(
        store.queue_capture_all_effective("alpha", "never", "players", "operator", None, NOW),
        Err(JobError::Invalid("trigger"))
    ));

    let claimed = store.claim("alpha", "session-1", NOW + 2).unwrap().unwrap();
    assert_eq!(claimed.job_id, job.job_id);
    assert_eq!(
        claimed.request["pinnedArchives"],
        json!(["a-pinned-1", "a-pinned-2"])
    );
    // Only the claim's view carries the pins; the stored request is unchanged.
    assert!(
        store
            .get(&job.job_id)
            .unwrap()
            .request
            .get("pinnedArchives")
            .is_none()
    );
}
