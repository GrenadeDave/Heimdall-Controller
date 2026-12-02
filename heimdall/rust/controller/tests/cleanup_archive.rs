use heimdall_authority::Phase;
use heimdall_controller::cleanup_archive::{
    ArchivePreflightFixture, ArchiveVaultEntry, InterruptedAttempt, RestorePlacement,
    preflight_archive, preflight_restore, validate_fixture,
};
use std::path::Path;

fn fixture() -> ArchivePreflightFixture {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../../verification/fixtures/cleanup-archive.f21.v1.json");
    let text = std::fs::read_to_string(path).unwrap();
    let fixture: ArchivePreflightFixture = serde_json::from_str(&text).unwrap();
    validate_fixture(&fixture).unwrap();
    fixture
}

fn archive_unchanged(
    request: &heimdall_controller::cleanup_archive::ArchivePreflightRequest,
    before: &ArchiveVaultEntry,
) {
    assert_eq!(
        request.archive.as_ref(),
        Some(before),
        "a refusal must preserve the archive bytes and manifest"
    );
}

#[test]
fn eligible_archive_and_restore_are_ready() {
    let fixture = fixture();
    let archive = preflight_archive(&fixture.archive_request);
    assert!(archive.ready, "{:?}", archive.reason);
    assert_eq!(archive.readiness, "ready");
    assert_eq!(archive.archive_id.as_deref(), Some("archive-f21-eligible"));
    assert_eq!(archive.owner.as_deref(), Some("player-f21"));
    assert_eq!(archive.required_definitions.len(), 2);
    assert!(archive.preserved.archive_preserved);
    assert!(archive.preserved.ownership_preserved);

    let restore = preflight_restore(&fixture.restore_request);
    assert!(restore.ready, "{:?}", restore.reason);
    assert_eq!(restore.readiness, "ready");
    assert_eq!(
        restore.mode,
        heimdall_controller::cleanup_archive::RestoreMode::Fresh
    );
    assert_eq!(restore.owner, None);
    assert_eq!(
        restore.placement.as_ref().unwrap().world_id,
        "00000000000000000000000000000008"
    );
    assert!(restore.preserved.archive_preserved);
    assert!(restore.preserved.ownership_preserved);
}

#[test]
fn group_changed_after_preview_is_refused_and_preserved() {
    let fixture = fixture();
    let base_current = fixture.archive_request.current_group.clone();
    let mut request = fixture.archive_request;
    let before = request.archive.clone().unwrap();
    let owner_before = request.current_group.owner.clone();

    request
        .current_group
        .member_grid_ids
        .push("grid-f21-new".to_string());
    let result = preflight_archive(&request);
    assert!(!result.ready);
    assert_eq!(
        result.reason.as_ref().map(|reason| reason.code),
        Some("group-members-changed")
    );
    assert!(result.preserved.archive_preserved && result.preserved.ownership_preserved);
    assert_eq!(request.current_group.owner, owner_before);
    archive_unchanged(&request, &before);

    request.current_group.member_grid_ids.pop();
    request.current_group.manifest_sha256 =
        "2222222222222222222222222222222222222222222222222222222222222222".into();
    let result = preflight_archive(&request);
    assert_eq!(
        result.reason.as_ref().map(|reason| reason.code),
        Some("group-manifest-changed")
    );
    archive_unchanged(&request, &before);

    request.current_group = base_current;
    request.authority.phase = Phase::DestinationGranted;
    let result = preflight_archive(&request);
    assert_eq!(
        result.reason.as_ref().map(|reason| reason.code),
        Some("authority-not-stable")
    );
    archive_unchanged(&request, &before);
    assert_eq!(request.current_group.owner, owner_before);

    request.authority.phase = Phase::SourceOwns;
    request.authority.in_transfer = true;
    let result = preflight_archive(&request);
    assert_eq!(
        result.reason.as_ref().map(|reason| reason.code),
        Some("authority-not-stable")
    );
    archive_unchanged(&request, &before);
    assert_eq!(request.current_group.owner, owner_before);
}

#[test]
fn missing_and_corrupt_archives_are_refused() {
    let fixture = fixture();

    let mut archive_request = fixture.archive_request.clone();
    archive_request.archive.as_mut().unwrap().payload_hex =
        "ff0102030405060708090a0b0c0d0e0f".into();
    let before = archive_request.archive.clone().unwrap();
    let result = preflight_archive(&archive_request);
    assert_eq!(
        result.reason.as_ref().map(|reason| reason.code),
        Some("archive-corrupt")
    );
    assert!(result.preserved.archive_preserved);
    archive_unchanged(&archive_request, &before);

    let mut missing = fixture.restore_request.clone();
    missing.archive = None;
    let result = preflight_restore(&missing);
    assert_eq!(
        result.reason.as_ref().map(|reason| reason.code),
        Some("archive-missing")
    );
    assert!(!result.ready);
    assert!(result.preserved.archive_preserved);

    let mut corrupt = fixture.restore_request.clone();
    corrupt.archive.as_mut().unwrap().payload_hex = "ff0102030405060708090a0b0c0d0e0f".into();
    let before = corrupt.archive.clone().unwrap();
    let result = preflight_restore(&corrupt);
    assert_eq!(
        result.reason.as_ref().map(|reason| reason.code),
        Some("archive-corrupt")
    );
    assert_eq!(corrupt.archive.as_ref(), Some(&before));
    assert!(result.preserved.ownership_preserved);
}

#[test]
fn duplicate_restore_and_missing_definition_are_refused() {
    let fixture = fixture();
    let mut duplicate = fixture.restore_request.clone();
    duplicate.current_group = Some(fixture.archive_request.current_group.clone());
    let owner_before = duplicate.current_group.as_ref().unwrap().owner.clone();
    let before = duplicate.archive.clone().unwrap();
    let result = preflight_restore(&duplicate);
    assert_eq!(
        result.reason.as_ref().map(|reason| reason.code),
        Some("original-exists")
    );
    assert_eq!(result.owner, owner_before);
    assert!(result.preserved.archive_preserved && result.preserved.ownership_preserved);
    assert_eq!(duplicate.archive.as_ref(), Some(&before));

    let mut missing_definition = fixture.restore_request.clone();
    missing_definition
        .available_definitions
        .retain(|definition| definition.mod_id.is_none());
    let before = missing_definition.archive.clone().unwrap();
    let result = preflight_restore(&missing_definition);
    assert_eq!(
        result.reason.as_ref().map(|reason| reason.code),
        Some("missing-definition")
    );
    assert_eq!(
        result
            .reason
            .as_ref()
            .and_then(|reason| reason.required_definition.as_ref())
            .map(|definition| definition.id.as_str()),
        Some("MyObjectBuilder_CubeBlock/IndustrialConveyor")
    );
    assert_eq!(missing_definition.archive.as_ref(), Some(&before));

    let mut archive_missing_definition = fixture.archive_request.clone();
    archive_missing_definition
        .available_definitions
        .retain(|definition| definition.mod_id.is_none());
    let before = archive_missing_definition.archive.clone().unwrap();
    let result = preflight_archive(&archive_missing_definition);
    assert_eq!(
        result.reason.as_ref().map(|reason| reason.code),
        Some("missing-definition")
    );
    assert_eq!(archive_missing_definition.archive.as_ref(), Some(&before));
}

#[test]
fn unverified_placement_is_refused() {
    let fixture = fixture();
    let mut request = fixture.restore_request.clone();
    let before = request.archive.clone().unwrap();
    request.placement = None;
    let result = preflight_restore(&request);
    assert_eq!(
        result.reason.as_ref().map(|reason| reason.code),
        Some("placement-unverified")
    );
    assert_eq!(request.archive.as_ref(), Some(&before));

    request.placement = Some(RestorePlacement {
        world_id: "00000000000000000000000000000008".into(),
        position: [1000.0, 0.0, 0.0],
        verified: false,
    });
    let result = preflight_restore(&request);
    assert_eq!(
        result.reason.as_ref().map(|reason| reason.code),
        Some("placement-unverified")
    );
    assert_eq!(request.archive.as_ref(), Some(&before));
}

#[test]
fn interrupted_attempt_can_retry_without_losing_the_archive() {
    let fixture = fixture();
    let mut request = fixture.restore_request.clone();
    request.interrupted_attempt = Some(InterruptedAttempt {
        attempt_id: "attempt-f21-1".into(),
        archive_id: "archive-f21-eligible".into(),
        subject_id: "group-f21-eligible".into(),
    });
    let before = request.archive.clone().unwrap();

    request.placement = None;
    let interrupted = preflight_restore(&request);
    assert!(!interrupted.ready);
    assert_eq!(
        interrupted.mode,
        heimdall_controller::cleanup_archive::RestoreMode::Retry
    );
    assert_eq!(
        interrupted.reason.as_ref().map(|reason| reason.code),
        Some("placement-unverified")
    );
    assert!(interrupted.preserved.archive_preserved);
    assert_eq!(request.archive.as_ref(), Some(&before));

    request.placement = Some(RestorePlacement {
        world_id: "00000000000000000000000000000008".into(),
        position: [1000.0, 0.0, 0.0],
        verified: true,
    });
    let retry = preflight_restore(&request);
    assert!(retry.ready, "{:?}", retry.reason);
    assert_eq!(
        retry.mode,
        heimdall_controller::cleanup_archive::RestoreMode::Retry
    );
    assert_eq!(retry.archive_id.as_deref(), Some("archive-f21-eligible"));
    assert!(retry.preserved.archive_preserved && retry.preserved.ownership_preserved);
    assert_eq!(request.archive.as_ref(), Some(&before));
}

#[test]
fn sample_duplicate_refusal_for_report() {
    let fixture = fixture();
    let mut request = fixture.restore_request;
    request.current_group = Some(fixture.archive_request.current_group);
    let result = preflight_restore(&request);
    println!("{}", serde_json::to_string_pretty(&result).unwrap());
    assert_eq!(
        result.reason.as_ref().map(|reason| reason.code),
        Some("original-exists")
    );
}
