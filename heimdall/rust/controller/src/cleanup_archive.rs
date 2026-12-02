//! Offline archive-and-restore preflight for cleanup.
//!
//! This module is deliberately a pure check. It reads a candidate, the current
//! group identity, the committed authority state, a verified vault entry and the
//! loaded definition set, then returns a readiness result. It never mutates the
//! archive, the current ownership or the candidate, so every refusal preserves
//! the only copy of the archive and the live group's ownership.
//!
//! The C# vault (`FileGridStore` + journal) already owns the durable bytes and
//! the vault epoch. The Rust authority owns `Phase` and `Owner`. This preflight
//! composes those concepts without adding a second persistence layer. It does
//! not replace the live game-thread revalidation or the activation grant.
//!
//! The F21 fixture is labelled `fixtureMode: true`; engine-dependent checks are
//! listed in `engineChecksRequired`. Nothing here starts an engine or writes a
//! save, archive or game entity.

use crate::cleanup::ArchiveRecord;
use heimdall_authority::{Owner, Phase};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

pub const ARCHIVE_PREFLIGHT_CONTRACT: &str = "heimdall.cleanup.archive-preflight";
pub const ARCHIVE_FIXTURE_CONTRACT: &str = "heimdall.cleanup.archive-preflight.fixture";
pub const ARCHIVE_PREFLIGHT_SCHEMA_VERSION: u32 = 1;

pub const REASON_GROUP_IDENTITY_CHANGED: &str = "group-identity-changed";
pub const REASON_GROUP_MEMBERS_CHANGED: &str = "group-members-changed";
pub const REASON_GROUP_MANIFEST_CHANGED: &str = "group-manifest-changed";
pub const REASON_CLUSTER_MISMATCH: &str = "cluster-mismatch";
pub const REASON_OWNER_CHANGED: &str = "owner-changed";
pub const REASON_AUTHORITY_NOT_STABLE: &str = "authority-not-stable";
pub const REASON_ARCHIVE_MISSING: &str = "archive-missing";
pub const REASON_ARCHIVE_UNVERIFIED: &str = "archive-unverified";
pub const REASON_ARCHIVE_INVALID: &str = "archive-invalid";
pub const REASON_ARCHIVE_CORRUPT: &str = "archive-corrupt";
pub const REASON_ARCHIVE_SUBJECT_MISMATCH: &str = "archive-subject-mismatch";
pub const REASON_ARCHIVE_ID_MISMATCH: &str = "archive-id-mismatch";
pub const REASON_ARCHIVE_MANIFEST_MISMATCH: &str = "archive-manifest-mismatch";
pub const REASON_MISSING_DEFINITION: &str = "missing-definition";
pub const REASON_ORIGINAL_EXISTS: &str = "original-exists";
pub const REASON_PLACEMENT_UNVERIFIED: &str = "placement-unverified";
pub const REASON_ATTEMPT_MISMATCH: &str = "attempt-mismatch";

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ArchiveCandidate {
    pub cluster_id: String,
    pub subject_id: String,
    pub member_grid_ids: Vec<String>,
    pub manifest_sha256: String,
    pub owner: Option<String>,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CurrentGroup {
    pub cluster_id: String,
    pub subject_id: String,
    pub member_grid_ids: Vec<String>,
    pub manifest_sha256: String,
    pub owner: Option<String>,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AuthorityState {
    pub phase: Phase,
    pub owner: Owner,
    pub in_transfer: bool,
}

#[derive(Clone, Debug, Deserialize, Eq, Ord, PartialEq, PartialOrd, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DefinitionRef {
    pub id: String,
    pub mod_id: Option<String>,
    pub version: Option<String>,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ArchiveVaultEntry {
    /// The same receipt shape the cleanup evaluator accepts.
    pub record: ArchiveRecord,
    /// Fixture bytes standing in for the opaque vault payload. The live vault
    /// stores the C# `GridDescriptor` JSON and verifies its FNV checksum; this
    /// SHA-256 is the archive-manifest integrity check.
    pub payload_hex: String,
    pub payload_sha256: String,
    pub required_definitions: Vec<DefinitionRef>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ArchivePreflightRequest {
    pub candidate: ArchiveCandidate,
    pub current_group: CurrentGroup,
    pub authority: AuthorityState,
    pub archive: Option<ArchiveVaultEntry>,
    pub available_definitions: Vec<DefinitionRef>,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RestoreRequest {
    pub archive_id: String,
    pub subject_id: String,
    pub manifest_sha256: String,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RestorePlacement {
    pub world_id: String,
    pub position: [f64; 3],
    pub verified: bool,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct InterruptedAttempt {
    pub attempt_id: String,
    pub archive_id: String,
    pub subject_id: String,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RestorePreflightRequest {
    pub request: RestoreRequest,
    pub archive: Option<ArchiveVaultEntry>,
    /// `Some` means the original entity is still present. Restore must refuse a
    /// duplicate rather than overwrite or merge it.
    pub current_group: Option<CurrentGroup>,
    pub available_definitions: Vec<DefinitionRef>,
    pub placement: Option<RestorePlacement>,
    pub interrupted_attempt: Option<InterruptedAttempt>,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ArchiveRefusal {
    pub code: &'static str,
    pub detail: String,
    pub required_definition: Option<DefinitionRef>,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Preservation {
    /// The preflight is pure; these flags make the refusal contract explicit.
    pub archive_preserved: bool,
    pub ownership_preserved: bool,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ArchivePreflightResult {
    pub ready: bool,
    pub readiness: &'static str,
    pub subject_id: String,
    pub archive_id: Option<String>,
    pub manifest_sha256: String,
    pub owner: Option<String>,
    pub required_definitions: Vec<DefinitionRef>,
    pub reason: Option<ArchiveRefusal>,
    pub preserved: Preservation,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum RestoreMode {
    Fresh,
    Retry,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RestorePreflightResult {
    pub ready: bool,
    pub readiness: &'static str,
    pub mode: RestoreMode,
    pub subject_id: String,
    pub archive_id: Option<String>,
    pub manifest_sha256: String,
    pub owner: Option<String>,
    pub placement: Option<RestorePlacement>,
    pub reason: Option<ArchiveRefusal>,
    pub preserved: Preservation,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ArchivePreflightFixture {
    pub contract: String,
    pub schema_version: u32,
    pub fixture_mode: bool,
    pub engine_checks_required: Vec<String>,
    pub archive_request: ArchivePreflightRequest,
    pub restore_request: RestorePreflightRequest,
}

fn preserved() -> Preservation {
    Preservation {
        archive_preserved: true,
        ownership_preserved: true,
    }
}

fn refusal(code: &'static str, detail: impl Into<String>) -> ArchiveRefusal {
    ArchiveRefusal {
        code,
        detail: detail.into(),
        required_definition: None,
    }
}

fn missing_definition(definition: DefinitionRef) -> ArchiveRefusal {
    ArchiveRefusal {
        code: REASON_MISSING_DEFINITION,
        detail: format!(
            "required definition {} (mod {}, version {}) is not loaded",
            definition.id,
            definition.mod_id.as_deref().unwrap_or("vanilla"),
            definition.version.as_deref().unwrap_or("any")
        ),
        required_definition: Some(definition),
    }
}

fn same_hex(left: &str, right: &str) -> bool {
    left.len() == right.len()
        && left.bytes().all(|byte| byte.is_ascii_hexdigit())
        && left.eq_ignore_ascii_case(right)
}

fn identity_refusal(
    candidate: &ArchiveCandidate,
    current: &CurrentGroup,
) -> Option<ArchiveRefusal> {
    if candidate.cluster_id != current.cluster_id {
        return Some(refusal(
            REASON_CLUSTER_MISMATCH,
            format!(
                "candidate cluster {} does not match current cluster {}",
                candidate.cluster_id, current.cluster_id
            ),
        ));
    }
    if candidate.subject_id != current.subject_id {
        return Some(refusal(
            REASON_GROUP_IDENTITY_CHANGED,
            format!(
                "candidate subject {} is now {}",
                candidate.subject_id, current.subject_id
            ),
        ));
    }
    let mut candidate_members = candidate.member_grid_ids.clone();
    let mut current_members = current.member_grid_ids.clone();
    candidate_members.sort();
    current_members.sort();
    if candidate_members != current_members {
        return Some(refusal(
            REASON_GROUP_MEMBERS_CHANGED,
            format!(
                "preview members [{}] no longer match current members [{}]",
                candidate.member_grid_ids.join(","),
                current.member_grid_ids.join(",")
            ),
        ));
    }
    if !same_hex(&candidate.manifest_sha256, &current.manifest_sha256) {
        return Some(refusal(
            REASON_GROUP_MANIFEST_CHANGED,
            format!(
                "preview manifest {} does not match current manifest {}",
                candidate.manifest_sha256, current.manifest_sha256
            ),
        ));
    }
    if candidate.owner != current.owner {
        return Some(refusal(
            REASON_OWNER_CHANGED,
            format!(
                "preview owner {:?} does not match current owner {:?}",
                candidate.owner, current.owner
            ),
        ));
    }
    None
}

fn authority_refusal(authority: &AuthorityState) -> Option<ArchiveRefusal> {
    if authority.in_transfer || authority.phase != Phase::SourceOwns {
        return Some(refusal(
            REASON_AUTHORITY_NOT_STABLE,
            format!(
                "authority phase {:?}, inTransfer {}, owner {} epoch {}",
                authority.phase,
                authority.in_transfer,
                authority.owner.node.as_str(),
                authority.owner.epoch.0
            ),
        ));
    }
    None
}

fn payload_is_intact(entry: &ArchiveVaultEntry) -> bool {
    if entry.payload_sha256.len() != 64
        || !entry
            .payload_sha256
            .bytes()
            .all(|byte| byte.is_ascii_hexdigit())
    {
        return false;
    }
    let Some(bytes) = decode_hex(&entry.payload_hex) else {
        return false;
    };
    if bytes.is_empty() {
        return false;
    }
    let actual = sha256_hex(&bytes);
    actual.eq_ignore_ascii_case(&entry.payload_sha256)
}

fn decode_hex(value: &str) -> Option<Vec<u8>> {
    if !value.len().is_multiple_of(2) {
        return None;
    }
    let mut bytes = Vec::with_capacity(value.len() / 2);
    let raw = value.as_bytes();
    for pair in raw.as_chunks::<2>().0 {
        let text = std::str::from_utf8(pair).ok()?;
        bytes.push(u8::from_str_radix(text, 16).ok()?);
    }
    Some(bytes)
}

fn sha256_hex(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    let mut text = String::with_capacity(digest.len() * 2);
    for byte in digest {
        text.push_str(&format!("{byte:02x}"));
    }
    text
}

fn missing_definition_for(
    required: &[DefinitionRef],
    available: &[DefinitionRef],
) -> Option<ArchiveRefusal> {
    required
        .iter()
        .find(|definition| !available.contains(definition))
        .cloned()
        .map(missing_definition)
}

fn verified_archive_refusal(
    entry: &ArchiveVaultEntry,
    subject_id: &str,
    manifest_sha256: &str,
) -> Option<ArchiveRefusal> {
    if entry.record.archive_id.trim().is_empty() {
        return Some(refusal(REASON_ARCHIVE_INVALID, "archive id is blank"));
    }
    if entry.record.subject_id != subject_id {
        return Some(refusal(
            REASON_ARCHIVE_SUBJECT_MISMATCH,
            format!(
                "archive {} was recorded for {}",
                entry.record.archive_id, entry.record.subject_id
            ),
        ));
    }
    if !entry.record.verified {
        return Some(refusal(
            REASON_ARCHIVE_UNVERIFIED,
            format!("archive {} has not been verified", entry.record.archive_id),
        ));
    }
    if !same_hex(&entry.record.manifest_sha256, manifest_sha256) {
        return Some(refusal(
            REASON_ARCHIVE_MANIFEST_MISMATCH,
            format!(
                "archive manifest {} does not match current manifest {}",
                entry.record.manifest_sha256, manifest_sha256
            ),
        ));
    }
    if !payload_is_intact(entry) {
        return Some(refusal(
            REASON_ARCHIVE_CORRUPT,
            format!(
                "archive {} payload does not match payloadSha256",
                entry.record.archive_id
            ),
        ));
    }
    None
}

/// Check a cleanup candidate against its current identity, authority state,
/// verified archive and loaded definitions. The request is borrowed and never
/// modified.
pub fn preflight_archive(request: &ArchivePreflightRequest) -> ArchivePreflightResult {
    let base = |owner: Option<String>,
                archive_id: Option<String>,
                reason: Option<ArchiveRefusal>|
     -> ArchivePreflightResult {
        ArchivePreflightResult {
            ready: reason.is_none(),
            readiness: if reason.is_none() { "ready" } else { "refused" },
            subject_id: request.candidate.subject_id.clone(),
            archive_id,
            manifest_sha256: request.candidate.manifest_sha256.clone(),
            owner,
            required_definitions: request
                .archive
                .as_ref()
                .map(|archive| archive.required_definitions.clone())
                .unwrap_or_default(),
            reason,
            preserved: preserved(),
        }
    };

    let existing_archive_id = request
        .archive
        .as_ref()
        .map(|archive| archive.record.archive_id.clone());
    if let Some(reason) = identity_refusal(&request.candidate, &request.current_group) {
        return base(
            request.current_group.owner.clone(),
            existing_archive_id.clone(),
            Some(reason),
        );
    }
    if let Some(reason) = authority_refusal(&request.authority) {
        return base(
            request.current_group.owner.clone(),
            existing_archive_id.clone(),
            Some(reason),
        );
    }
    let Some(archive) = request.archive.as_ref() else {
        return base(
            request.current_group.owner.clone(),
            existing_archive_id,
            Some(refusal(
                REASON_ARCHIVE_MISSING,
                format!(
                    "no verified archive exists for {}",
                    request.candidate.subject_id
                ),
            )),
        );
    };
    let archive_id = existing_archive_id;
    if let Some(reason) = verified_archive_refusal(
        archive,
        &request.candidate.subject_id,
        &request.candidate.manifest_sha256,
    ) {
        return base(
            request.current_group.owner.clone(),
            archive_id,
            Some(reason),
        );
    }
    if let Some(reason) = missing_definition_for(
        &archive.required_definitions,
        &request.available_definitions,
    ) {
        return base(
            request.current_group.owner.clone(),
            archive_id,
            Some(reason),
        );
    }
    base(request.current_group.owner.clone(), archive_id, None)
}

/// Check whether a verified vault entry can be restored. Placement is only
/// accepted when the adapter marked it verified and supplied a world id and
/// finite position; an offline fixture cannot claim the live engine check.
pub fn preflight_restore(request: &RestorePreflightRequest) -> RestorePreflightResult {
    let mode = if request.interrupted_attempt.is_some() {
        RestoreMode::Retry
    } else {
        RestoreMode::Fresh
    };
    let current_owner = request
        .current_group
        .as_ref()
        .and_then(|group| group.owner.clone());
    let base =
        |archive_id: Option<String>, reason: Option<ArchiveRefusal>| -> RestorePreflightResult {
            RestorePreflightResult {
                ready: reason.is_none(),
                readiness: if reason.is_none() { "ready" } else { "refused" },
                mode,
                subject_id: request.request.subject_id.clone(),
                archive_id,
                manifest_sha256: request.request.manifest_sha256.clone(),
                owner: current_owner.clone(),
                placement: request.placement.clone(),
                reason,
                preserved: preserved(),
            }
        };

    let Some(archive) = request.archive.as_ref() else {
        return base(
            None,
            Some(refusal(
                REASON_ARCHIVE_MISSING,
                format!(
                    "archive {} is not present in the fixture vault",
                    request.request.archive_id
                ),
            )),
        );
    };
    let archive_id = Some(archive.record.archive_id.clone());
    if archive.record.archive_id != request.request.archive_id {
        return base(
            archive_id,
            Some(refusal(
                REASON_ARCHIVE_ID_MISMATCH,
                format!(
                    "requested archive {} but vault entry is {}",
                    request.request.archive_id, archive.record.archive_id
                ),
            )),
        );
    }
    if let Some(reason) = verified_archive_refusal(
        archive,
        &request.request.subject_id,
        &request.request.manifest_sha256,
    ) {
        return base(archive_id, Some(reason));
    }
    if let Some(attempt) = request.interrupted_attempt.as_ref()
        && (attempt.archive_id != request.request.archive_id
            || attempt.subject_id != request.request.subject_id
            || attempt.attempt_id.trim().is_empty())
    {
        return base(
            archive_id,
            Some(refusal(
                REASON_ATTEMPT_MISMATCH,
                "interrupted attempt does not name this archive and subject",
            )),
        );
    }
    if request.current_group.is_some() {
        return base(
            archive_id,
            Some(refusal(
                REASON_ORIGINAL_EXISTS,
                format!(
                    "original group {} is still present; restore would duplicate it",
                    request.request.subject_id
                ),
            )),
        );
    }
    if let Some(reason) = missing_definition_for(
        &archive.required_definitions,
        &request.available_definitions,
    ) {
        return base(archive_id, Some(reason));
    }
    let placement_ok = request.placement.as_ref().is_some_and(|placement| {
        placement.verified
            && !placement.world_id.trim().is_empty()
            && placement.position.iter().all(|value| value.is_finite())
    });
    if !placement_ok {
        return base(
            archive_id,
            Some(refusal(
                REASON_PLACEMENT_UNVERIFIED,
                "no engine-verified placement (world id, finite position and adapter verification) is available",
            )),
        );
    }
    base(archive_id, None)
}

/// Validate the labelled fixture before use so a test cannot silently exercise
/// a live-looking case.
pub fn validate_fixture(fixture: &ArchivePreflightFixture) -> Result<(), String> {
    if fixture.contract != ARCHIVE_FIXTURE_CONTRACT {
        return Err(format!("contract must be {ARCHIVE_FIXTURE_CONTRACT}"));
    }
    if fixture.schema_version != ARCHIVE_PREFLIGHT_SCHEMA_VERSION {
        return Err(format!(
            "schemaVersion must be {ARCHIVE_PREFLIGHT_SCHEMA_VERSION}"
        ));
    }
    if !fixture.fixture_mode {
        return Err("fixtureMode must be true for the offline preflight".into());
    }
    if fixture.engine_checks_required.is_empty() {
        return Err("engineChecksRequired must list the live checks".into());
    }
    if fixture.archive_request.archive.is_none() {
        return Err("archiveRequest.archive must be present".into());
    }
    Ok(())
}
