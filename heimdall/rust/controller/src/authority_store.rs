use crate::activation::ActivationGrant;
use crate::cleanup::CleanupPolicy;
use crate::cleanup_jobs::{
    self, CleanupClaim, CleanupJobSet, CleanupJobSetResult, CleanupJobsContract, CleanupRunOutcome,
    CleanupRunState, CleanupRunView, CleanupTickResult,
};
use crate::cleanup_observation::CleanupObservation;
use heimdall_authority::{
    Authority, CleanupExpectation, CleanupReceipt, ClusterId, GridKey, Hold, NodeId, Owner,
    Proposal, SaveReceipt, Session, SessionId, SnapshotError, StagedGrid, TransitionError, WorldId,
};
use heimdall_sector::{RESERVATION_SCHEMA_VERSION, ReservationSnapshot};
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use serde::Serialize;
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::num::NonZeroU128;
use std::path::Path;
use std::time::Duration;

const APPLICATION_ID: i32 = 0x48524D4E;
const SCHEMA_VERSION: i32 = 9;
const MAX_PAYLOAD_BYTES: usize = 4 * 1024 * 1024;
const MAX_STAGING_BYTES: i64 = 64 * 1024 * 1024;
const MAX_RESERVATION_SNAPSHOT_BYTES: usize = 1024 * 1024;

const SCHEMA: &str = "
CREATE TABLE metadata (
    singleton INTEGER PRIMARY KEY CHECK (singleton = 1),
    cluster BLOB NOT NULL CHECK (length(cluster) = 16)
) STRICT;
CREATE TABLE authority (
    grid BLOB PRIMARY KEY CHECK (length(grid) = 16),
    revision INTEGER NOT NULL CHECK (revision > 0),
    snapshot BLOB NOT NULL CHECK (length(snapshot) BETWEEN 1 AND 8192)
) STRICT;
CREATE TABLE requests (
    id BLOB PRIMARY KEY CHECK (length(id) = 16),
    command BLOB NOT NULL CHECK (length(command) BETWEEN 1 AND 8192),
    revision INTEGER NOT NULL CHECK (revision > 0)
) STRICT;
CREATE TABLE staged_payloads (
    scope BLOB PRIMARY KEY CHECK (length(scope) BETWEEN 1 AND 4096),
    digest BLOB NOT NULL CHECK (length(digest) = 32),
    payload BLOB NOT NULL CHECK (length(payload) BETWEEN 1 AND 4194304)
) STRICT;
CREATE TABLE reservation_snapshots (
    node TEXT PRIMARY KEY CHECK (length(node) BETWEEN 1 AND 128),
    revision INTEGER NOT NULL CHECK (revision > 0),
    snapshot BLOB NOT NULL CHECK (length(snapshot) BETWEEN 1 AND 1048576)
) STRICT;
CREATE TABLE cleanup_expectations (
    grid BLOB PRIMARY KEY CHECK (length(grid) = 16),
    expectation BLOB NOT NULL CHECK (length(expectation) BETWEEN 1 AND 4096)
) STRICT;";

const MIGRATION_V2: &str = "
CREATE TABLE reservation_snapshots (
    node TEXT PRIMARY KEY CHECK (length(node) BETWEEN 1 AND 128),
    revision INTEGER NOT NULL CHECK (revision > 0),
    snapshot BLOB NOT NULL CHECK (length(snapshot) BETWEEN 1 AND 1048576)
) STRICT;";

const MIGRATION_V3: &str = "
CREATE TABLE cleanup_expectations (
    grid BLOB PRIMARY KEY CHECK (length(grid) = 16),
    expectation BLOB NOT NULL CHECK (length(expectation) BETWEEN 1 AND 4096)
) STRICT;";

const MIGRATION_V4: &str = "
CREATE TABLE cleanup_policy_revisions (
    policy_id TEXT NOT NULL CHECK (length(policy_id) BETWEEN 1 AND 128),
    revision INTEGER NOT NULL CHECK (revision > 0),
    policy BLOB NOT NULL CHECK (length(policy) BETWEEN 1 AND 65536),
    recorded_at_unix_ms INTEGER NOT NULL CHECK (recorded_at_unix_ms >= 0),
    PRIMARY KEY (policy_id, revision)
) STRICT;
CREATE TABLE cleanup_jobs (
    job_id TEXT PRIMARY KEY CHECK (length(job_id) BETWEEN 1 AND 128),
    policy_id TEXT NOT NULL CHECK (length(policy_id) BETWEEN 1 AND 128),
    policy_revision INTEGER NOT NULL CHECK (policy_revision > 0),
    kind TEXT NOT NULL CHECK (kind IN ('floating-items', 'grid-groups', 'grid-backup')),
    interval_ms INTEGER NOT NULL CHECK (interval_ms > 0),
    first_run_at_unix_ms INTEGER NOT NULL CHECK (first_run_at_unix_ms >= 0),
    enabled INTEGER NOT NULL CHECK (enabled IN (0, 1)),
    updated_at_unix_ms INTEGER NOT NULL CHECK (updated_at_unix_ms >= 0)
) STRICT;
CREATE TABLE cleanup_runs (
    run_id INTEGER PRIMARY KEY AUTOINCREMENT,
    job_id TEXT NOT NULL CHECK (length(job_id) BETWEEN 1 AND 128),
    scheduled_at_unix_ms INTEGER NOT NULL CHECK (scheduled_at_unix_ms >= 0),
    policy_id TEXT NOT NULL CHECK (length(policy_id) BETWEEN 1 AND 128),
    policy_revision INTEGER NOT NULL CHECK (policy_revision > 0),
    state TEXT NOT NULL CHECK (state IN ('claimed', 'completed', 'failed', 'abandoned')),
    claimed_at_unix_ms INTEGER NOT NULL CHECK (claimed_at_unix_ms >= 0),
    finished_at_unix_ms INTEGER CHECK (finished_at_unix_ms >= 0),
    skipped_slots INTEGER NOT NULL DEFAULT 0 CHECK (skipped_slots >= 0),
    evaluated_at_unix_ms INTEGER CHECK (evaluated_at_unix_ms >= 0),
    snapshot_captured_at_unix_ms INTEGER CHECK (snapshot_captured_at_unix_ms >= 0),
    snapshot_age_ms INTEGER CHECK (snapshot_age_ms >= 0),
    snapshot_stale INTEGER CHECK (snapshot_stale IN (0, 1)),
    source_node TEXT CHECK (source_node IS NULL OR length(source_node) BETWEEN 1 AND 128),
    source_session TEXT CHECK (source_session IS NULL OR length(source_session) BETWEEN 1 AND 128),
    counts_json BLOB,
    reason_counts_json BLOB,
    error TEXT,
    UNIQUE (job_id, scheduled_at_unix_ms)
) STRICT;
CREATE INDEX cleanup_runs_job_slot
    ON cleanup_runs (job_id, scheduled_at_unix_ms DESC);
CREATE TABLE cleanup_subject_claims (
    subject_id TEXT PRIMARY KEY CHECK (length(subject_id) BETWEEN 1 AND 256),
    run_id INTEGER NOT NULL,
    policy_id TEXT NOT NULL CHECK (length(policy_id) BETWEEN 1 AND 128),
    claimed_at_unix_ms INTEGER NOT NULL CHECK (claimed_at_unix_ms >= 0)
) STRICT;
CREATE INDEX cleanup_subject_claims_run ON cleanup_subject_claims (run_id);";

/// v5 (L1): durable node enrollments. Only the SHA-256 of each credential is
/// stored. Rows are never deleted, and only one column is ever updated: a
/// re-issue after a lost enroll response replaces `credential` of the node's
/// newest, unrevoked row (see `reissue_enrollment`). The newest row per node is
/// its current binding and the whole table is the enrollment history that a
/// successor-session retire is checked against.
const MIGRATION_V5: &str = "
CREATE TABLE node_enrollments (
    sequence INTEGER PRIMARY KEY AUTOINCREMENT,
    node TEXT NOT NULL CHECK (length(node) BETWEEN 1 AND 64),
    world BLOB NOT NULL CHECK (length(world) = 16),
    session BLOB NOT NULL CHECK (length(session) = 16),
    credential BLOB NOT NULL UNIQUE CHECK (length(credential) = 32),
    enrolled_by TEXT NOT NULL CHECK (enrolled_by = 'operator'),
    enrolled_at_unix_ms INTEGER NOT NULL CHECK (enrolled_at_unix_ms >= 0),
    UNIQUE (node, session)
) STRICT;
CREATE INDEX node_enrollments_node ON node_enrollments (node, sequence DESC);";

/// L1's part of schema v7 (slice E): credential revocations and the operator
/// hold review with its audit trail. `IF NOT EXISTS` so the bump is safe to
/// re-run.
const MIGRATION_V7: &str = "
CREATE TABLE IF NOT EXISTS node_revocations (
    sequence INTEGER PRIMARY KEY AUTOINCREMENT,
    node TEXT NOT NULL CHECK (length(node) BETWEEN 1 AND 64),
    session BLOB NOT NULL CHECK (length(session) = 16),
    revoked_by TEXT NOT NULL CHECK (revoked_by = 'operator'),
    revoked_at_unix_ms INTEGER NOT NULL CHECK (revoked_at_unix_ms >= 0),
    UNIQUE (node, session)
) STRICT;
CREATE TABLE IF NOT EXISTS transfer_holds (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    grid BLOB NOT NULL CHECK (length(grid) = 16),
    attempt TEXT NOT NULL CHECK (length(attempt) BETWEEN 1 AND 256),
    side TEXT NOT NULL CHECK (side IN ('source', 'destination')),
    reason TEXT NOT NULL CHECK (length(reason) BETWEEN 1 AND 64),
    detail TEXT NOT NULL CHECK (length(detail) <= 512),
    reported_node TEXT NOT NULL CHECK (length(reported_node) BETWEEN 1 AND 64),
    reported_session BLOB NOT NULL CHECK (length(reported_session) = 16),
    reported_at_unix_ms INTEGER NOT NULL CHECK (reported_at_unix_ms >= 0),
    status TEXT NOT NULL CHECK (status IN ('open', 'resolved')),
    action TEXT CHECK (action IN ('release', 'retry', 'abandon')),
    note TEXT CHECK (note IS NULL OR length(note) <= 512),
    resolved_at_unix_ms INTEGER
) STRICT;
CREATE INDEX IF NOT EXISTS transfer_holds_status ON transfer_holds (status, id);
CREATE INDEX IF NOT EXISTS transfer_holds_grid ON transfer_holds (grid, id);
CREATE TABLE IF NOT EXISTS transfer_hold_audit (
    sequence INTEGER PRIMARY KEY AUTOINCREMENT,
    hold INTEGER NOT NULL REFERENCES transfer_holds (id),
    event TEXT NOT NULL CHECK (event IN ('reported', 'resolved')),
    actor TEXT NOT NULL CHECK (length(actor) BETWEEN 1 AND 128),
    action TEXT,
    note TEXT,
    revision INTEGER NOT NULL,
    at_unix_ms INTEGER NOT NULL CHECK (at_unix_ms >= 0)
) STRICT;";

/// L1's part of schema v8 (slice F1 and the chat bus): the cluster identity
/// and faction registry, its change log, and the chat log. The authority
/// `kind` column is added by [`migrate_v8`], because `ADD COLUMN` has no
/// `IF NOT EXISTS`.
pub(crate) const MIGRATION_V8: &str = "
CREATE TABLE IF NOT EXISTS identities (
    steam TEXT PRIMARY KEY CHECK (length(steam) BETWEEN 1 AND 20 AND steam NOT GLOB '*[^0-9]*'),
    revision INTEGER NOT NULL CHECK (revision > 0),
    record TEXT NOT NULL CHECK (length(record) BETWEEN 2 AND 16384),
    updated_by TEXT NOT NULL CHECK (length(updated_by) BETWEEN 1 AND 128),
    updated_unix_ms INTEGER NOT NULL CHECK (updated_unix_ms >= 0)
) STRICT;
CREATE TABLE IF NOT EXISTS factions (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    tag TEXT NOT NULL UNIQUE CHECK (length(tag) BETWEEN 1 AND 8),
    name TEXT NOT NULL UNIQUE CHECK (length(name) BETWEEN 1 AND 64),
    description TEXT NOT NULL CHECK (length(description) <= 512),
    private_info TEXT NOT NULL CHECK (length(private_info) <= 512),
    open_join INTEGER NOT NULL CHECK (open_join IN (0, 1)),
    revision INTEGER NOT NULL CHECK (revision > 0),
    created_by TEXT NOT NULL CHECK (length(created_by) BETWEEN 1 AND 128),
    created_unix_ms INTEGER NOT NULL CHECK (created_unix_ms >= 0),
    updated_unix_ms INTEGER NOT NULL CHECK (updated_unix_ms >= 0)
) STRICT;
CREATE TABLE IF NOT EXISTS faction_members (
    steam TEXT PRIMARY KEY CHECK (length(steam) BETWEEN 1 AND 20 AND steam NOT GLOB '*[^0-9]*'),
    faction INTEGER NOT NULL,
    rank TEXT NOT NULL CHECK (rank IN ('founder', 'leader', 'member', 'applicant')),
    joined_unix_ms INTEGER NOT NULL CHECK (joined_unix_ms >= 0)
) STRICT;
CREATE INDEX IF NOT EXISTS faction_members_faction ON faction_members (faction);
CREATE TABLE IF NOT EXISTS faction_relations (
    low INTEGER NOT NULL,
    high INTEGER NOT NULL,
    state TEXT NOT NULL CHECK (state IN ('war', 'peace', 'friends')),
    updated_unix_ms INTEGER NOT NULL CHECK (updated_unix_ms >= 0),
    PRIMARY KEY (low, high),
    CHECK (low < high)
) STRICT;
CREATE TABLE IF NOT EXISTS registry_log (
    sequence INTEGER PRIMARY KEY AUTOINCREMENT,
    subject_kind TEXT NOT NULL CHECK (subject_kind IN ('identity', 'faction', 'member', 'relation')),
    subject TEXT NOT NULL CHECK (length(subject) BETWEEN 1 AND 64),
    event TEXT NOT NULL CHECK (length(event) BETWEEN 1 AND 32),
    actor TEXT NOT NULL CHECK (length(actor) BETWEEN 1 AND 128),
    request_id TEXT UNIQUE CHECK (request_id IS NULL OR length(request_id) = 32),
    request_sha256 BLOB CHECK (request_sha256 IS NULL OR length(request_sha256) = 32),
    result TEXT CHECK (result IS NULL OR length(result) <= 64),
    at_unix_ms INTEGER NOT NULL CHECK (at_unix_ms >= 0)
) STRICT;
CREATE TABLE IF NOT EXISTS chat_messages (
    sequence INTEGER PRIMARY KEY AUTOINCREMENT,
    channel TEXT NOT NULL CHECK (channel = 'global'),
    origin_node TEXT NOT NULL CHECK (length(origin_node) BETWEEN 1 AND 64),
    author TEXT NOT NULL CHECK (length(author) BETWEEN 1 AND 20 AND author NOT GLOB '*[^0-9]*'),
    author_name TEXT NOT NULL CHECK (length(author_name) <= 64),
    text TEXT NOT NULL CHECK (length(text) BETWEEN 1 AND 512),
    sent_unix_ms INTEGER NOT NULL CHECK (sent_unix_ms >= 0),
    request_id TEXT NOT NULL UNIQUE CHECK (length(request_id) = 32),
    body_sha256 BLOB NOT NULL CHECK (length(body_sha256) = 32),
    at_unix_ms INTEGER NOT NULL CHECK (at_unix_ms >= 0)
) STRICT;
CREATE INDEX IF NOT EXISTS chat_messages_at ON chat_messages (at_unix_ms);";

/// The v8 step, safe to run on any v1-v7 layout the chain has brought to v7.
/// It is never run on a v8 database.
fn migrate_v8(transaction: &rusqlite::Transaction<'_>) -> Result<(), StoreError> {
    // (has the table, has the column); a table without columns doesn't exist.
    let (columns, has_kind): (i64, i64) = transaction.query_row(
        "SELECT count(*), count(*) FILTER (WHERE name = 'kind') FROM pragma_table_info('authority')",
        [],
        |row| Ok((row.get(0)?, row.get(1)?)),
    )?;
    if columns > 0 && has_kind == 0 {
        // Every existing row is a grid group: players arrive in slice F2.
        transaction.execute_batch(
            "ALTER TABLE authority ADD COLUMN kind TEXT NOT NULL DEFAULT 'grid' \
             CHECK (kind IN ('grid', 'player', 'ship-with-players'));",
        )?;
    }
    // L5's part first (command_mutes), then L1's.
    transaction.execute_batch(crate::commands::store::MIGRATION_V8)?;
    transaction.execute_batch(MIGRATION_V8)?;
    Ok(())
}

/// The v9 step (L5-09, approved 29 Nov): the kit catalog and claims log.
/// Only `CREATE ... IF NOT EXISTS`, owned by L5 in `commands_store_kits.rs`.
fn migrate_v9(transaction: &rusqlite::Transaction<'_>) -> Result<(), StoreError> {
    transaction.execute_batch(crate::commands::store::MIGRATION_V9)?;
    Ok(())
}

/// Reasons a plugin may hold an attempt for operator review.
pub const HOLD_REASONS: &[&str] = &[
    "dest-save-contradicted",
    "dest-save-uncertain",
    "structure-hash",
    "builder-structure",
    "deserialize-blueprint",
    "block-count",
    "spawn-timeout",
    "member-missing",
    "stage-refused",
    "activate-refused",
    "group-changed",
    "export-failed",
    "offer-refused",
    "source-save-contradicted",
    "source-save-uncertain",
    // L1-19: a resumed destination found its own claim from before a crash
    // and cannot prove the spawn missed the saved world.
    "dest-claim-unsaved",
    // L1-19: the source could not resolve what it was asked to move.
    "character-missing",
    "character-dead",
    "character-controlled",
    "grid-missing",
    "group-unresolved",
    // L1-21a: the destination saved, and the Controller refused its save
    // acknowledgement for good. The owner sees it; retry resends the ack.
    "ack-refused",
];

/// L1-19: the hold the Controller opens itself when the session acting as an
/// attempt's destination is revoked after the grant and before
/// DestinationSaved. A plugin never reports it. Its `retry` (by the operator,
/// or by the Controller when the node re-enrolls) lets the node's later
/// session act as that destination.
pub const DESTINATION_REVOKED: &str = "destination-session-revoked";

/// The phases in which a destination has been granted but has not saved: the
/// only ones in which another session of its node may take over.
fn regrantable(phase: heimdall_authority::Phase) -> bool {
    use heimdall_authority::Phase;
    matches!(phase, Phase::DestinationGranted | Phase::ActivationStarted)
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum HoldSide {
    Source,
    Destination,
}

impl HoldSide {
    pub fn parse(text: &str) -> Option<Self> {
        match text {
            "source" => Some(Self::Source),
            "destination" => Some(Self::Destination),
            _ => None,
        }
    }

    fn as_str(self) -> &'static str {
        match self {
            Self::Source => "source",
            Self::Destination => "destination",
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum HoldAction {
    Release,
    Retry,
    Abandon,
}

impl HoldAction {
    pub fn parse(text: &str) -> Option<Self> {
        match text {
            "release" => Some(Self::Release),
            "retry" => Some(Self::Retry),
            "abandon" => Some(Self::Abandon),
            _ => None,
        }
    }

    fn as_str(self) -> &'static str {
        match self {
            Self::Release => "release",
            Self::Retry => "retry",
            Self::Abandon => "abandon",
        }
    }
}

/// One hold as the operator routes show it.
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct HoldView {
    pub id: i64,
    pub logical_grid: String,
    pub attempt_key: String,
    pub side: String,
    pub reason: String,
    pub detail: String,
    pub reported_node: String,
    pub reported_session: String,
    pub reported_at_unix_ms: i64,
    pub status: String,
    pub action: Option<String>,
    pub note: Option<String>,
    pub resolved_at_unix_ms: Option<i64>,
}

/// A revocation row.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Revocation {
    pub sequence: i64,
    pub revoked_at_unix_ms: i64,
    pub already: bool,
    /// L1-19: holds opened because this session was an attempt's destination.
    pub held: Vec<i64>,
    /// L1-19: of those, the ones already re-granted to a later session.
    pub regranted: Vec<i64>,
    /// L1-19: holds of attempts this session was to receive but was never
    /// granted; the Controller abandoned them, so the source keeps the grid.
    pub abandoned: Vec<i64>,
}

#[derive(Serialize)]
pub enum Command<'a> {
    Register(&'a Owner),
    Begin(&'a Proposal),
    Fence(&'a Proposal, &'a Session),
    Stage(
        &'a Proposal,
        &'a Session,
        StagedGrid,
        #[serde(skip)] &'a [u8],
    ),
    Grant(&'a Proposal),
    StartActivation(&'a Proposal, &'a Session),
    Hold(&'a Proposal, &'a Session, Hold),
    Accept(&'a Proposal, &'a SaveReceipt),
    Retire(&'a Proposal, &'a CleanupReceipt),
    /// Retire reported by a later session of the source node in the same
    /// world. Accepted only if the store's own enrollment history shows that
    /// session was enrolled after the proposal's source session.
    RetireBySuccessor(&'a Proposal, &'a CleanupReceipt, &'a Session),
    /// Save receipt reported by a later session of the destination node in
    /// the same world (a restart after the save, before the reply arrived).
    /// Accepted only on the same enrollment-history proof as
    /// [`Command::RetireBySuccessor`].
    AcceptBySuccessor(&'a Proposal, &'a SaveReceipt, &'a Session),
    /// The fenced source hands the exact bytes to the Coordinator, which then
    /// delivers them to the granted destination (no out-of-band relay).
    Offer(
        &'a Proposal,
        &'a Session,
        StagedGrid,
        #[serde(skip)] &'a [u8],
    ),
}

impl<'a> Command<'a> {
    /// The form recorded for request replay. A successor command records the
    /// same bytes as the plain command it stands in for, so a request first
    /// sent by the original session and re-sent after a restart by its
    /// successor replays instead of conflicting. The reporter is not part of
    /// the transition: it only changes who may submit it.
    fn replay_form(&self) -> Command<'a> {
        match *self {
            Command::RetireBySuccessor(proposal, receipt, _) => Command::Retire(proposal, receipt),
            Command::AcceptBySuccessor(proposal, receipt, _) => Command::Accept(proposal, receipt),
            Command::Register(owner) => Command::Register(owner),
            Command::Begin(proposal) => Command::Begin(proposal),
            Command::Fence(proposal, reporter) => Command::Fence(proposal, reporter),
            Command::Stage(proposal, reporter, staged, payload) => {
                Command::Stage(proposal, reporter, staged, payload)
            }
            Command::Grant(proposal) => Command::Grant(proposal),
            Command::StartActivation(proposal, reporter) => {
                Command::StartActivation(proposal, reporter)
            }
            Command::Hold(proposal, reporter, reason) => Command::Hold(proposal, reporter, reason),
            Command::Accept(proposal, receipt) => Command::Accept(proposal, receipt),
            Command::Retire(proposal, receipt) => Command::Retire(proposal, receipt),
            Command::Offer(proposal, reporter, staged, payload) => {
                Command::Offer(proposal, reporter, staged, payload)
            }
        }
    }
}

#[derive(Debug, Eq, PartialEq)]
pub struct Decision {
    pub revision: i64,
    pub replayed_request: bool,
    pub new_activation: bool,
}

/// L1-16: what [`AuthorityStore::register_player`] found or did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PlayerRegistration {
    /// The row is now a player row owned by the caller.
    Registered { owner: String },
    /// A row was already there; nothing changed.
    Existing {
        owner: String,
        kind: String,
        revision: i64,
        /// The row's phase, as the authority view names it (`SourceOwns`, ...).
        phase: String,
    },
}

#[derive(Debug)]
pub enum StoreError {
    Sqlite(rusqlite::Error),
    Snapshot(SnapshotError),
    Transition(TransitionError),
    WrongDatabase,
    WrongCluster,
    InvalidRevision,
    StaleRevision {
        current: i64,
    },
    CommandTooLarge,
    MissingGrid,
    /// The kind of a row whose transfer has begun cannot change.
    KindLocked,
    AlreadyRegistered,
    RequestConflict,
    CorruptState,
    PayloadSize,
    PayloadDigest,
    StagingFull,
    MissingPayload,
    InvalidNode,
    CorruptReservationSnapshot,
    ReservationSnapshotTooLarge,
    MissingCleanupExpectation,
    CleanupExpectationConflict,
    InvalidCleanupJobSet,
    InvalidCleanupObservation,
    CleanupPolicyConflict,
    CleanupPolicyMissing,
    CleanupJobMissing,
    CleanupJobDisabled,
    CleanupJobRevisionRegression,
    CleanupKindMismatch,
    CleanupSlotInvalid,
    CleanupSlotNotCurrent,
    CleanupRunMissing,
    CleanupRunNotActive,
    CleanupSubjectConflict,
    CorruptCleanupRun,
    SessionAlreadyEnrolled,
    CredentialConflict,
    CorruptEnrollment,
    SuccessionUnproven,
    SessionNotEnrolled,
    HoldNotFound,
    HoldResolved,
    HoldReason,
    HoldStale,
    HoldProposalMismatch,
    AbandonAfterGrant,
    /// L1-19: retry of a destination-session-revoked hold, but the node has
    /// no session enrolled after the revoked one (it has not restarted yet).
    NoSuccessorSession,
}

/// One durable enrollment row. `sequence` orders the history.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct NodeEnrollment {
    pub sequence: i64,
    pub session: Session,
    pub credential_sha256: [u8; 32],
    pub enrolled_at_unix_ms: u64,
}

impl From<rusqlite::Error> for StoreError {
    fn from(error: rusqlite::Error) -> Self {
        Self::Sqlite(error)
    }
}

impl From<TransitionError> for StoreError {
    fn from(error: TransitionError) -> Self {
        Self::Transition(error)
    }
}

/// L1-14a: one transfer still arriving at a node (see [`AuthorityStore::arrivals`]).
#[derive(Clone, Debug)]
pub struct Arrival {
    pub revision: i64,
    pub phase: heimdall_authority::Phase,
    pub hold: Option<Hold>,
    pub kind: String,
    pub proposal: Proposal,
}

/// The phases in which the destination still has work to do.
fn arriving(phase: heimdall_authority::Phase) -> bool {
    use heimdall_authority::Phase;
    matches!(
        phase,
        Phase::IntentRecorded
            | Phase::SourceFenced
            | Phase::DestinationStaged
            | Phase::DestinationGranted
            | Phase::ActivationStarted
    )
}

pub struct AuthorityStore {
    connection: Connection,
    cluster: ClusterId,
}

impl AuthorityStore {
    pub fn open(path: &Path, cluster: ClusterId) -> Result<Self, StoreError> {
        let mut connection = Connection::open(path)?;
        // Several stores share this file; under disk pressure another
        // connection's commit can hold the lock for seconds.
        connection.busy_timeout(Duration::from_secs(10))?;
        connection.pragma_update(None, "trusted_schema", false)?;
        connection.pragma_update(None, "temp_store", "MEMORY")?;

        let transaction = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let application: i32 =
            transaction.pragma_query_value(None, "application_id", |row| row.get(0))?;
        let version: i32 =
            transaction.pragma_query_value(None, "user_version", |row| row.get(0))?;
        let cluster_key = cluster.0.get().to_be_bytes();
        match (application, version) {
            (0, 0) => {
                let object_count: i64 = transaction.query_row(
                    "SELECT count(*) FROM sqlite_schema WHERE name NOT LIKE 'sqlite_%'",
                    [],
                    |row| row.get(0),
                )?;
                if object_count != 0 {
                    return Err(StoreError::WrongDatabase);
                }
                transaction.execute_batch(SCHEMA)?;
                transaction.execute_batch(MIGRATION_V4)?;
                transaction.execute_batch(MIGRATION_V5)?;
                transaction.execute_batch(crate::backup_index::MIGRATION_V6)?;
                transaction.execute_batch(crate::commands::store::MIGRATION_V7)?;
                transaction.execute_batch(MIGRATION_V7)?;
                migrate_v8(&transaction)?;
                migrate_v9(&transaction)?;
                transaction.execute("INSERT INTO metadata VALUES (1, ?1)", [&cluster_key[..]])?;
                transaction.pragma_update(None, "application_id", APPLICATION_ID)?;
                transaction.pragma_update(None, "user_version", SCHEMA_VERSION)?;
            }
            (APPLICATION_ID, 1) => {
                let stored: Vec<u8> = transaction.query_row(
                    "SELECT cluster FROM metadata WHERE singleton = 1",
                    [],
                    |row| row.get(0),
                )?;
                if stored != cluster_key {
                    return Err(StoreError::WrongCluster);
                }
                transaction.execute_batch(MIGRATION_V2)?;
                transaction.execute_batch(MIGRATION_V3)?;
                transaction.execute_batch(MIGRATION_V4)?;
                transaction.execute_batch(MIGRATION_V5)?;
                transaction.execute_batch(crate::backup_index::MIGRATION_V6)?;
                transaction.execute_batch(crate::commands::store::MIGRATION_V7)?;
                transaction.execute_batch(MIGRATION_V7)?;
                migrate_v8(&transaction)?;
                migrate_v9(&transaction)?;
                transaction.pragma_update(None, "user_version", SCHEMA_VERSION)?;
            }
            (APPLICATION_ID, 2) => {
                let stored: Vec<u8> = transaction.query_row(
                    "SELECT cluster FROM metadata WHERE singleton = 1",
                    [],
                    |row| row.get(0),
                )?;
                if stored != cluster_key {
                    return Err(StoreError::WrongCluster);
                }
                transaction.execute_batch(MIGRATION_V3)?;
                transaction.execute_batch(MIGRATION_V4)?;
                transaction.execute_batch(MIGRATION_V5)?;
                transaction.execute_batch(crate::backup_index::MIGRATION_V6)?;
                transaction.execute_batch(crate::commands::store::MIGRATION_V7)?;
                transaction.execute_batch(MIGRATION_V7)?;
                migrate_v8(&transaction)?;
                migrate_v9(&transaction)?;
                transaction.pragma_update(None, "user_version", SCHEMA_VERSION)?;
            }
            (APPLICATION_ID, 3) => {
                let stored: Vec<u8> = transaction.query_row(
                    "SELECT cluster FROM metadata WHERE singleton = 1",
                    [],
                    |row| row.get(0),
                )?;
                if stored != cluster_key {
                    return Err(StoreError::WrongCluster);
                }
                transaction.execute_batch(MIGRATION_V4)?;
                transaction.execute_batch(MIGRATION_V5)?;
                transaction.execute_batch(crate::backup_index::MIGRATION_V6)?;
                transaction.execute_batch(crate::commands::store::MIGRATION_V7)?;
                transaction.execute_batch(MIGRATION_V7)?;
                migrate_v8(&transaction)?;
                migrate_v9(&transaction)?;
                transaction.pragma_update(None, "user_version", SCHEMA_VERSION)?;
            }
            (APPLICATION_ID, 4) => {
                let stored: Vec<u8> = transaction.query_row(
                    "SELECT cluster FROM metadata WHERE singleton = 1",
                    [],
                    |row| row.get(0),
                )?;
                if stored != cluster_key {
                    return Err(StoreError::WrongCluster);
                }
                transaction.execute_batch(MIGRATION_V5)?;
                transaction.execute_batch(crate::backup_index::MIGRATION_V6)?;
                transaction.execute_batch(crate::commands::store::MIGRATION_V7)?;
                transaction.execute_batch(MIGRATION_V7)?;
                migrate_v8(&transaction)?;
                migrate_v9(&transaction)?;
                transaction.pragma_update(None, "user_version", SCHEMA_VERSION)?;
            }
            (APPLICATION_ID, 5) => {
                let stored: Vec<u8> = transaction.query_row(
                    "SELECT cluster FROM metadata WHERE singleton = 1",
                    [],
                    |row| row.get(0),
                )?;
                if stored != cluster_key {
                    return Err(StoreError::WrongCluster);
                }
                transaction.execute_batch(crate::backup_index::MIGRATION_V6)?;
                transaction.execute_batch(crate::commands::store::MIGRATION_V7)?;
                transaction.execute_batch(MIGRATION_V7)?;
                migrate_v8(&transaction)?;
                migrate_v9(&transaction)?;
                transaction.pragma_update(None, "user_version", SCHEMA_VERSION)?;
            }
            (APPLICATION_ID, 6) => {
                let stored: Vec<u8> = transaction.query_row(
                    "SELECT cluster FROM metadata WHERE singleton = 1",
                    [],
                    |row| row.get(0),
                )?;
                if stored != cluster_key {
                    return Err(StoreError::WrongCluster);
                }
                // IF NOT EXISTS throughout: a v6 database the commands store
                // already extended keeps every row.
                transaction.execute_batch(crate::commands::store::MIGRATION_V7)?;
                transaction.execute_batch(MIGRATION_V7)?;
                migrate_v8(&transaction)?;
                migrate_v9(&transaction)?;
                transaction.pragma_update(None, "user_version", SCHEMA_VERSION)?;
            }
            (APPLICATION_ID, 7) => {
                let stored: Vec<u8> = transaction.query_row(
                    "SELECT cluster FROM metadata WHERE singleton = 1",
                    [],
                    |row| row.get(0),
                )?;
                if stored != cluster_key {
                    return Err(StoreError::WrongCluster);
                }
                migrate_v8(&transaction)?;
                migrate_v9(&transaction)?;
                transaction.pragma_update(None, "user_version", SCHEMA_VERSION)?;
            }
            (APPLICATION_ID, 8) => {
                let stored: Vec<u8> = transaction.query_row(
                    "SELECT cluster FROM metadata WHERE singleton = 1",
                    [],
                    |row| row.get(0),
                )?;
                if stored != cluster_key {
                    return Err(StoreError::WrongCluster);
                }
                migrate_v9(&transaction)?;
                transaction.pragma_update(None, "user_version", SCHEMA_VERSION)?;
            }
            (APPLICATION_ID, SCHEMA_VERSION) => {
                let stored: Vec<u8> = transaction.query_row(
                    "SELECT cluster FROM metadata WHERE singleton = 1",
                    [],
                    |row| row.get(0),
                )?;
                if stored != cluster_key {
                    return Err(StoreError::WrongCluster);
                }
            }
            _ => return Err(StoreError::WrongDatabase),
        }
        transaction.commit()?;

        let journal_mode: String =
            connection.pragma_update_and_check(None, "journal_mode", "WAL", |row| row.get(0))?;
        if !journal_mode.eq_ignore_ascii_case("wal") {
            return Err(StoreError::WrongDatabase);
        }
        connection.pragma_update(None, "synchronous", "FULL")?;
        Ok(Self {
            connection,
            cluster,
        })
    }

    pub fn load(&self, grid: GridKey) -> Result<Option<(i64, Authority)>, StoreError> {
        self.require_cluster(grid)?;
        load(&self.connection, grid)
    }

    pub fn check_database(&self) -> Result<(), StoreError> {
        let stored: Vec<u8> = self.connection.query_row(
            "SELECT cluster FROM metadata WHERE singleton = 1",
            [],
            |row| row.get(0),
        )?;
        if stored != self.cluster.0.get().to_be_bytes() {
            return Err(StoreError::WrongCluster);
        }
        Ok(())
    }

    pub fn load_reservations(
        &self,
        node: &str,
    ) -> Result<Option<(i64, ReservationSnapshot)>, StoreError> {
        if !valid_node(node) {
            return Err(StoreError::InvalidNode);
        }
        let row = self
            .connection
            .query_row(
                "SELECT revision, snapshot FROM reservation_snapshots WHERE node = ?1",
                [node],
                |row| Ok((row.get::<_, i64>(0)?, row.get::<_, Vec<u8>>(1)?)),
            )
            .optional()?;
        row.map(|(revision, bytes)| {
            if revision <= 0 || bytes.len() > MAX_RESERVATION_SNAPSHOT_BYTES {
                return Err(StoreError::CorruptReservationSnapshot);
            }
            let snapshot: ReservationSnapshot = serde_json::from_slice(&bytes)
                .map_err(|_| StoreError::CorruptReservationSnapshot)?;
            if !valid_reservation_snapshot(&snapshot) {
                return Err(StoreError::CorruptReservationSnapshot);
            }
            Ok((revision, snapshot))
        })
        .transpose()
    }

    /// Store a node's reservation snapshot behind a revision guard. This is a
    /// persistence primitive only: it does not authorize an arrival or expose
    /// a Controller mutation route.
    pub fn save_reservations(
        &mut self,
        node: &str,
        expected_revision: i64,
        snapshot: &ReservationSnapshot,
    ) -> Result<i64, StoreError> {
        if !valid_node(node) {
            return Err(StoreError::InvalidNode);
        }
        if expected_revision < 0 || expected_revision == i64::MAX {
            return Err(StoreError::InvalidRevision);
        }
        if !valid_reservation_snapshot(snapshot) {
            return Err(StoreError::CorruptReservationSnapshot);
        }
        let wire =
            serde_json::to_vec(snapshot).map_err(|_| StoreError::CorruptReservationSnapshot)?;
        if wire.len() > MAX_RESERVATION_SNAPSHOT_BYTES {
            return Err(StoreError::ReservationSnapshotTooLarge);
        }

        let transaction = self
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let current: i64 = transaction
            .query_row(
                "SELECT revision FROM reservation_snapshots WHERE node = ?1",
                [node],
                |row| row.get(0),
            )
            .optional()?
            .unwrap_or(0);
        if expected_revision != current {
            return Err(StoreError::StaleRevision { current });
        }
        let next = current
            .checked_add(1)
            .filter(|revision| *revision > 0)
            .ok_or(StoreError::InvalidRevision)?;
        transaction.execute(
            "INSERT INTO reservation_snapshots VALUES (?1, ?2, ?3)
             ON CONFLICT(node) DO UPDATE SET revision = excluded.revision, snapshot = excluded.snapshot",
            params![node, next, wire],
        )?;
        transaction.commit()?;
        Ok(next)
    }

    /// Derive the read-only activation grant the destination guard validates
    /// before it dispatches a spawn. It comes from the committed authority row
    /// and the retained payload; no caller supplies any part of it.
    /// The bytes the source offered (or the destination staged) for the
    /// current proposal, with their committed digests. `None` before any offer.
    pub fn load_offer(
        &self,
        grid: GridKey,
    ) -> Result<Option<(i64, Authority, Vec<u8>)>, StoreError> {
        self.require_cluster(grid)?;
        let Some((revision, authority)) = load(&self.connection, grid)? else {
            return Ok(None);
        };
        let (Some(proposal), Some(_)) = (authority.proposal(), authority.staged_grid()) else {
            return Ok(None);
        };
        let Some(payload) = self.load_payload(proposal)? else {
            return Ok(None);
        };
        Ok(Some((revision, authority, payload)))
    }

    pub fn activation_grant(&self, grid: GridKey) -> Result<Option<ActivationGrant>, StoreError> {
        self.require_cluster(grid)?;
        let Some((revision, authority)) = load(&self.connection, grid)? else {
            return Ok(None);
        };
        let payload_state = match authority.proposal() {
            None => "unknown",
            Some(proposal) => match self.load_payload(proposal) {
                Ok(Some(_)) => "retained",
                Ok(None) => "missing",
                Err(_) => "corrupt",
            },
        };
        Ok(Some(ActivationGrant::derive(
            grid.cluster,
            grid.logical_id,
            revision,
            Some(&authority),
            payload_state,
        )))
    }

    pub fn load_payload(&self, proposal: &Proposal) -> Result<Option<Vec<u8>>, StoreError> {
        self.require_cluster(proposal.grid)?;
        let scope = payload_scope(proposal)?;
        let row = self
            .connection
            .query_row(
                "SELECT digest, payload FROM staged_payloads WHERE scope = ?1",
                [&scope],
                |row| Ok((row.get::<_, Vec<u8>>(0)?, row.get::<_, Vec<u8>>(1)?)),
            )
            .optional()?;
        row.map(|(digest, payload)| {
            check_payload(&payload, &digest)?;
            Ok(payload)
        })
        .transpose()
    }

    /// Only the caller whose new activation transaction committed can dispatch it.
    /// An uncertain commit or lost response requires reconciliation by request ID.
    pub fn apply(
        &mut self,
        grid: GridKey,
        expected_revision: i64,
        request: NonZeroU128,
        command: Command<'_>,
    ) -> Result<Decision, StoreError> {
        self.require_cluster(grid)?;
        if expected_revision < 0 || expected_revision == i64::MAX {
            return Err(StoreError::InvalidRevision);
        }
        if let Command::Stage(_, _, staged, payload) | Command::Offer(_, _, staged, payload) =
            &command
        {
            check_payload(payload, &staged.payload_digest)?;
        }
        let wire = serde_json::to_vec(&(1u8, grid, expected_revision, &command.replay_form()))
            .map_err(|_| StoreError::CorruptState)?;
        if wire.len() > 8192 {
            return Err(StoreError::CommandTooLarge);
        }
        let request_key = request.get().to_be_bytes();
        let transaction = self
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let replay = transaction
            .query_row(
                "SELECT command, revision FROM requests WHERE id = ?1",
                [&request_key[..]],
                |row| Ok((row.get::<_, Vec<u8>>(0)?, row.get::<_, i64>(1)?)),
            )
            .optional()?;
        if let Some((recorded, revision)) = replay {
            if recorded != wire {
                return Err(StoreError::RequestConflict);
            }
            return Ok(Decision {
                revision,
                replayed_request: true,
                new_activation: false,
            });
        }

        let current = load(&transaction, grid)?;
        let revision = current.as_ref().map_or(0, |(revision, _)| *revision);
        if expected_revision != revision {
            return Err(StoreError::StaleRevision { current: revision });
        }
        let existing = current.as_ref().map(|(_, state)| state);
        let (next, new_activation) = evaluate(grid, existing, &command)?;
        match &command {
            Command::Stage(proposal, _, staged, payload)
            | Command::Offer(proposal, _, staged, payload) => {
                persist_payload(&transaction, proposal, &staged.payload_digest, payload)?;
            }
            Command::Grant(proposal) | Command::StartActivation(proposal, _) => {
                let staged = next.staged_grid().ok_or(StoreError::CorruptState)?;
                let actual = staged_digest(&transaction, &payload_scope(proposal)?)?
                    .ok_or(StoreError::MissingPayload)?;
                if actual != staged.payload_digest {
                    return Err(StoreError::PayloadDigest);
                }
            }
            Command::Accept(_, _) | Command::AcceptBySuccessor(_, _, _) => {
                if let Command::AcceptBySuccessor(proposal, _, successor) = &command {
                    require_succession(&transaction, &proposal.destination, successor)?;
                }
                let expectation = next.cleanup_expectation().ok_or(StoreError::CorruptState)?;
                persist_cleanup_expectation(&transaction, grid, &expectation)?;
            }
            Command::Retire(proposal, cleanup)
            | Command::RetireBySuccessor(proposal, cleanup, _) => {
                if let Command::RetireBySuccessor(_, _, successor) = &command {
                    require_succession(&transaction, &proposal.source, successor)?;
                }
                // The committed expectation, not the caller's receipt, is what
                // authorizes releasing the staged bytes. A missing or divergent
                // expectation is corruption, not permission.
                let committed = load_cleanup_expectation(&transaction, grid)?
                    .ok_or(StoreError::MissingCleanupExpectation)?;
                let derived = next.cleanup_expectation().ok_or(StoreError::CorruptState)?;
                if committed != derived {
                    return Err(StoreError::CleanupExpectationConflict);
                }
                if committed.checkpoint_digest != cleanup.checkpoint_digest {
                    return Err(StoreError::Transition(TransitionError::EvidenceConflict));
                }
                transaction.execute(
                    "DELETE FROM staged_payloads WHERE scope = ?1",
                    [payload_scope(proposal)?],
                )?;
            }
            Command::Register(_)
            | Command::Begin(_)
            | Command::Fence(_, _)
            | Command::Hold(_, _, _) => {}
        }
        let mut committed_revision = revision;
        if existing != Some(&next) {
            committed_revision += 1;
            let id = grid.logical_id.0.get().to_be_bytes();
            let snapshot = next.snapshot().map_err(StoreError::Snapshot)?;
            transaction.execute(
                "INSERT INTO authority (grid, revision, snapshot) VALUES (?1, ?2, ?3)
                 ON CONFLICT(grid) DO UPDATE SET revision = excluded.revision, snapshot = excluded.snapshot",
                params![&id[..], committed_revision, snapshot],
            )?;
        }
        transaction.execute(
            "INSERT INTO requests VALUES (?1, ?2, ?3)",
            params![&request_key[..], wire, committed_revision],
        )?;
        transaction.commit()?;
        Ok(Decision {
            revision: committed_revision,
            replayed_request: false,
            new_activation,
        })
    }

    pub fn cleanup_apply_job_set(
        &mut self,
        set: &CleanupJobSet,
        now_unix_ms: u64,
    ) -> Result<CleanupJobSetResult, StoreError> {
        cleanup_jobs::apply_job_set(&mut self.connection, set, now_unix_ms)
    }

    pub fn cleanup_claim_due(
        &mut self,
        now_unix_ms: u64,
    ) -> Result<Vec<CleanupRunView>, StoreError> {
        cleanup_jobs::claim_due(&mut self.connection, now_unix_ms)
    }

    pub fn cleanup_claim_slot(
        &mut self,
        job_id: &str,
        scheduled_at_unix_ms: u64,
        now_unix_ms: u64,
    ) -> Result<CleanupClaim, StoreError> {
        cleanup_jobs::claim_slot(
            &mut self.connection,
            job_id,
            scheduled_at_unix_ms,
            now_unix_ms,
        )
    }

    pub fn cleanup_subject_claims(&self) -> Result<BTreeMap<String, String>, StoreError> {
        cleanup_jobs::subject_claims(&self.connection)
    }

    pub fn cleanup_record_preview(
        &mut self,
        run_id: i64,
        outcome: &CleanupRunOutcome,
        matched_subjects: &[String],
    ) -> Result<(), StoreError> {
        cleanup_jobs::record_preview(&mut self.connection, run_id, outcome, matched_subjects)
    }

    pub fn cleanup_finish_run(
        &mut self,
        run_id: i64,
        state: CleanupRunState,
        now_unix_ms: u64,
        error: Option<&str>,
    ) -> Result<CleanupRunView, StoreError> {
        cleanup_jobs::finish_run(&mut self.connection, run_id, state, now_unix_ms, error)
    }

    pub fn cleanup_run_tick(
        &mut self,
        observation: &CleanupObservation,
        now_unix_ms: u64,
        history_limit: usize,
    ) -> Result<CleanupTickResult, StoreError> {
        cleanup_jobs::run_tick(
            &mut self.connection,
            observation,
            now_unix_ms,
            history_limit,
        )
    }

    pub fn cleanup_job_contract(
        &self,
        now_unix_ms: u64,
        history_limit: usize,
    ) -> Result<CleanupJobsContract, StoreError> {
        cleanup_jobs::job_contract(&self.connection, now_unix_ms, history_limit)
    }

    pub fn cleanup_run(&self, run_id: i64) -> Result<Option<CleanupRunView>, StoreError> {
        cleanup_jobs::load_run(&self.connection, run_id)
    }

    pub fn cleanup_policy(
        &self,
        policy_id: &str,
        revision: u64,
    ) -> Result<Option<CleanupPolicy>, StoreError> {
        cleanup_jobs::load_policy(&self.connection, policy_id, revision)
    }

    /// Append an operator enrollment. A node may enroll a given session only
    /// once, so a superseded session can never become current again.
    pub fn record_enrollment(
        &mut self,
        session: &Session,
        credential_sha256: [u8; 32],
        now_unix_ms: u64,
    ) -> Result<NodeEnrollment, StoreError> {
        if session.cluster != self.cluster {
            return Err(StoreError::WrongCluster);
        }
        let transaction = self
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let session_key = session.id.0.get().to_be_bytes();
        let existing: Option<i64> = transaction
            .query_row(
                "SELECT sequence FROM node_enrollments WHERE node = ?1 AND session = ?2",
                params![session.node.as_str(), &session_key[..]],
                |row| row.get(0),
            )
            .optional()?;
        if existing.is_some() {
            return Err(StoreError::SessionAlreadyEnrolled);
        }
        let duplicate: Option<i64> = transaction
            .query_row(
                "SELECT sequence FROM node_enrollments WHERE credential = ?1",
                [&credential_sha256[..]],
                |row| row.get(0),
            )
            .optional()?;
        if duplicate.is_some() {
            return Err(StoreError::CredentialConflict);
        }
        let at = i64::try_from(now_unix_ms).map_err(|_| StoreError::InvalidRevision)?;
        transaction.execute(
            "INSERT INTO node_enrollments (node, world, session, credential, enrolled_by, enrolled_at_unix_ms)
             VALUES (?1, ?2, ?3, ?4, 'operator', ?5)",
            params![
                session.node.as_str(),
                &session.world.0.get().to_be_bytes()[..],
                &session_key[..],
                &credential_sha256[..],
                at
            ],
        )?;
        let sequence = transaction.last_insert_rowid();
        transaction.commit()?;
        Ok(NodeEnrollment {
            sequence,
            session: session.clone(),
            credential_sha256,
            enrolled_at_unix_ms: now_unix_ms,
        })
    }

    /// Replace the credential of an enrollment whose response never reached
    /// the operator (a retry after a 504 whose write had committed). Only the
    /// node's newest row qualifies, with the same world, never revoked. The
    /// caller must first check that the gate never bound that session: a bound
    /// session's credential was delivered, and stays the only one.
    pub fn reissue_enrollment(
        &mut self,
        session: &Session,
        credential_sha256: [u8; 32],
    ) -> Result<NodeEnrollment, StoreError> {
        if session.cluster != self.cluster {
            return Err(StoreError::WrongCluster);
        }
        let transaction = self
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let session_key = session.id.0.get().to_be_bytes();
        let row: Option<(i64, Vec<u8>, i64)> = transaction
            .query_row(
                "SELECT sequence, world, enrolled_at_unix_ms FROM node_enrollments AS e
                 WHERE node = ?1 AND session = ?2
                   AND sequence = (SELECT max(sequence) FROM node_enrollments WHERE node = e.node)
                   AND NOT EXISTS (SELECT 1 FROM node_revocations AS r
                                   WHERE r.node = e.node AND r.session = e.session)",
                params![session.node.as_str(), &session_key[..]],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )
            .optional()?;
        let Some((sequence, world, enrolled_at)) = row else {
            return Err(StoreError::SessionAlreadyEnrolled);
        };
        if world != session.world.0.get().to_be_bytes() {
            return Err(StoreError::SessionAlreadyEnrolled);
        }
        let duplicate: Option<i64> = transaction
            .query_row(
                "SELECT sequence FROM node_enrollments WHERE credential = ?1",
                [&credential_sha256[..]],
                |row| row.get(0),
            )
            .optional()?;
        if duplicate.is_some() {
            return Err(StoreError::CredentialConflict);
        }
        transaction.execute(
            "UPDATE node_enrollments SET credential = ?2 WHERE sequence = ?1",
            params![sequence, &credential_sha256[..]],
        )?;
        transaction.commit()?;
        Ok(NodeEnrollment {
            sequence,
            session: session.clone(),
            credential_sha256,
            enrolled_at_unix_ms: u64::try_from(enrolled_at).unwrap_or(0),
        })
    }

    /// The newest enrollment of every node: the bindings that authenticate.
    pub fn current_enrollments(&self) -> Result<Vec<NodeEnrollment>, StoreError> {
        let mut statement = self.connection.prepare(
            "SELECT sequence, node, world, session, credential, enrolled_at_unix_ms
             FROM node_enrollments AS e
             WHERE sequence = (SELECT max(sequence) FROM node_enrollments WHERE node = e.node)
               AND NOT EXISTS (SELECT 1 FROM node_revocations AS r
                               WHERE r.node = e.node AND r.session = e.session)
             ORDER BY sequence",
        )?;
        let rows = statement.query_map([], enrollment_row)?;
        rows.map(|row| row?.into_enrollment(self.cluster)).collect()
    }

    /// Every enrollment of `node`, oldest first.
    pub fn enrollment_history(&self, node: &NodeId) -> Result<Vec<NodeEnrollment>, StoreError> {
        let mut statement = self.connection.prepare(
            "SELECT sequence, node, world, session, credential, enrolled_at_unix_ms
             FROM node_enrollments WHERE node = ?1 ORDER BY sequence",
        )?;
        let rows = statement.query_map([node.as_str()], enrollment_row)?;
        rows.map(|row| row?.into_enrollment(self.cluster)).collect()
    }

    /// Operator: revoke one enrolled session of `node` (L4 calls this at every
    /// boot end). The row is durable history; a revoked session never
    /// authenticates again, even after a Controller restart. Revoking twice
    /// returns the first row with `already: true`.
    pub fn revoke_session(
        &mut self,
        node: &NodeId,
        session: SessionId,
        now_unix_ms: u64,
    ) -> Result<Revocation, StoreError> {
        let transaction = self
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let key = session.0.get().to_be_bytes();
        let enrolled: Option<i64> = transaction
            .query_row(
                "SELECT sequence FROM node_enrollments WHERE node = ?1 AND session = ?2",
                params![node.as_str(), &key[..]],
                |row| row.get(0),
            )
            .optional()?;
        if enrolled.is_none() {
            return Err(StoreError::SessionNotEnrolled);
        }
        let existing: Option<(i64, i64)> = transaction
            .query_row(
                "SELECT sequence, revoked_at_unix_ms FROM node_revocations WHERE node = ?1 AND session = ?2",
                params![node.as_str(), &key[..]],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()?;
        if let Some((sequence, revoked_at_unix_ms)) = existing {
            return Ok(Revocation {
                sequence,
                revoked_at_unix_ms,
                already: true,
                held: Vec::new(),
                regranted: Vec::new(),
                abandoned: Vec::new(),
            });
        }
        let at = i64::try_from(now_unix_ms).map_err(|_| StoreError::CorruptState)?;
        // L1-19: decided before the revocation row exists, while the session
        // still counts as acting.
        let acting = acting_destination_rows(&transaction, self.cluster, node, &key)?;
        let ungranted = ungranted_destination_rows(&transaction, self.cluster, node, &key)?;
        transaction.execute(
            "INSERT INTO node_revocations (node, session, revoked_by, revoked_at_unix_ms)
             VALUES (?1, ?2, 'operator', ?3)",
            params![node.as_str(), &key[..], at],
        )?;
        let sequence = transaction.last_insert_rowid();
        let mut held = Vec::new();
        for (grid, revision, proposal) in acting {
            if let Some(id) = open_revoked_hold(
                &transaction,
                grid,
                revision,
                &proposal,
                (node, &key),
                REVOKED_AFTER_GRANT,
                at,
            )? {
                held.push(id);
            }
        }
        // Before the grant the destination cannot have spawned anything, so
        // the attempt is abandoned at once: the source keeps the grid at the
        // same epoch, and the owner sees the hold, resolved by the Controller.
        let mut abandoned = Vec::new();
        for (grid, revision, state) in ungranted {
            let Some(proposal) = state.proposal().cloned() else {
                continue;
            };
            let Ok(next) = state.abandon(&proposal) else {
                continue;
            };
            let Some(id) = open_revoked_hold(
                &transaction,
                grid,
                revision,
                &proposal,
                (node, &key),
                REVOKED_BEFORE_GRANT,
                at,
            )?
            else {
                continue;
            };
            let committed = revision + 1;
            let grid_key = grid.logical_id.0.get().to_be_bytes();
            let snapshot = next.snapshot().map_err(StoreError::Snapshot)?;
            transaction.execute(
                "UPDATE authority SET revision = ?2, snapshot = ?3 WHERE grid = ?1",
                params![&grid_key[..], committed, snapshot],
            )?;
            transaction.execute(
                "DELETE FROM staged_payloads WHERE scope = ?1",
                [payload_scope(&proposal)?],
            )?;
            let note = format!("auto: {} session revoked before the grant", node.as_str());
            transaction.execute(
                "UPDATE transfer_holds SET status = 'resolved', action = 'abandon', note = ?3,
                     resolved_at_unix_ms = ?4
                 WHERE grid = ?1 AND attempt = ?2 AND status = 'open'",
                params![&grid_key[..], attempt_text(&proposal), note, at],
            )?;
            transaction.execute(
                "INSERT INTO transfer_hold_audit (hold, event, actor, action, note, revision, at_unix_ms)
                 VALUES (?1, 'resolved', 'controller', 'abandon', ?2, ?3, ?4)",
                params![id, note, committed, at],
            )?;
            abandoned.push(id);
        }
        // A node that re-enrolled before its old boot was revoked already has
        // the session that takes over.
        let regranted = regrant_in(&transaction, self.cluster, node, at)?;
        transaction.commit()?;
        Ok(Revocation {
            sequence,
            revoked_at_unix_ms: at,
            already: false,
            held,
            regranted,
            abandoned,
        })
    }

    /// L1-19: after `node` enrolled a new session, re-grant every attempt
    /// held only because the node's earlier session was revoked (see
    /// [`DESTINATION_REVOKED`]), while it is still before DestinationSaved.
    /// Returns the holds it resolved.
    pub fn regrant_destinations(
        &mut self,
        node: &NodeId,
        now_unix_ms: u64,
    ) -> Result<Vec<i64>, StoreError> {
        let at = i64::try_from(now_unix_ms).map_err(|_| StoreError::CorruptState)?;
        let transaction = self
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let regranted = regrant_in(&transaction, self.cluster, node, at)?;
        transaction.commit()?;
        Ok(regranted)
    }

    /// L1-19: whether `session` may act as the destination of the attempt
    /// committed on `grid`: it is the proposal's own destination session, or
    /// a later, unrevoked session of the same node and world after a
    /// destination-session-revoked hold of this attempt was retried.
    pub fn acts_as_destination(
        &self,
        grid: GridKey,
        session: &Session,
    ) -> Result<bool, StoreError> {
        self.require_cluster(grid)?;
        let Some((_, state)) = load(&self.connection, grid)? else {
            return Ok(false);
        };
        let Some(proposal) = state.proposal() else {
            return Ok(false);
        };
        if *session == proposal.destination {
            return Ok(true);
        }
        if !regrantable(state.phase()) {
            return Ok(false);
        }
        successor_destination(&self.connection, grid, proposal, session)
    }

    /// Whether `session` of `node` was revoked.
    pub fn is_revoked(&self, node: &NodeId, session: SessionId) -> Result<bool, StoreError> {
        let key = session.0.get().to_be_bytes();
        Ok(self
            .connection
            .query_row(
                "SELECT 1 FROM node_revocations WHERE node = ?1 AND session = ?2",
                params![node.as_str(), &key[..]],
                |_| Ok(()),
            )
            .optional()?
            .is_some())
    }

    /// A plugin reports that it holds the current attempt for operator review.
    /// The proposal must be the committed one. An open hold with the same
    /// attempt, side and reason is returned as is (`true` = already open).
    #[allow(clippy::too_many_arguments)]
    pub fn report_hold(
        &mut self,
        grid: GridKey,
        proposal: &Proposal,
        side: HoldSide,
        reason: &str,
        detail: &str,
        reporter: &Session,
        now_unix_ms: u64,
    ) -> Result<(HoldView, bool), StoreError> {
        self.require_cluster(grid)?;
        if !HOLD_REASONS.contains(&reason) || detail.len() > 512 {
            return Err(StoreError::HoldReason);
        }
        let transaction = self
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let (revision, state) = load(&transaction, grid)?.ok_or(StoreError::MissingGrid)?;
        if state.proposal() != Some(proposal) {
            return Err(StoreError::HoldProposalMismatch);
        }
        let attempt = attempt_text(proposal);
        let grid_key = grid.logical_id.0.get().to_be_bytes();
        let existing: Option<i64> = transaction
            .query_row(
                "SELECT id FROM transfer_holds WHERE grid = ?1 AND attempt = ?2 AND side = ?3
                 AND reason = ?4 AND status = 'open'",
                params![&grid_key[..], attempt, side.as_str(), reason],
                |row| row.get(0),
            )
            .optional()?;
        if let Some(id) = existing {
            let view = hold_by_id(&transaction, id)?.ok_or(StoreError::CorruptState)?;
            return Ok((view, true));
        }
        let at = i64::try_from(now_unix_ms).map_err(|_| StoreError::CorruptState)?;
        let session_key = reporter.id.0.get().to_be_bytes();
        transaction.execute(
            "INSERT INTO transfer_holds (grid, attempt, side, reason, detail, reported_node,
                 reported_session, reported_at_unix_ms, status)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, 'open')",
            params![
                &grid_key[..],
                attempt,
                side.as_str(),
                reason,
                detail,
                reporter.node.as_str(),
                &session_key[..],
                at
            ],
        )?;
        let id = transaction.last_insert_rowid();
        transaction.execute(
            "INSERT INTO transfer_hold_audit (hold, event, actor, action, note, revision, at_unix_ms)
             VALUES (?1, 'reported', ?2, NULL, ?3, ?4, ?5)",
            params![
                id,
                format!("{}:{:032x}", reporter.node.as_str(), reporter.id.0.get()),
                reason,
                revision,
                at
            ],
        )?;
        let view = hold_by_id(&transaction, id)?.ok_or(StoreError::CorruptState)?;
        transaction.commit()?;
        Ok((view, false))
    }

    /// Holds, newest first. `status` is `open`, `resolved` or `None` (all).
    pub fn holds(&self, status: Option<&str>, limit: i64) -> Result<Vec<HoldView>, StoreError> {
        let mut statement = self.connection.prepare(
            "SELECT id FROM transfer_holds WHERE (?1 IS NULL OR status = ?1) ORDER BY id DESC LIMIT ?2",
        )?;
        let ids: Vec<i64> = statement
            .query_map(params![status, limit.clamp(1, 500)], |row| row.get(0))?
            .collect::<Result<_, _>>()?;
        ids.into_iter()
            .map(|id| hold_by_id(&self.connection, id)?.ok_or(StoreError::CorruptState))
            .collect()
    }

    /// Every hold of one grid, newest first (what a plugin polls).
    pub fn holds_for_grid(&self, grid: GridKey) -> Result<Vec<HoldView>, StoreError> {
        self.require_cluster(grid)?;
        let key = grid.logical_id.0.get().to_be_bytes();
        let mut statement = self
            .connection
            .prepare("SELECT id FROM transfer_holds WHERE grid = ?1 ORDER BY id DESC LIMIT 100")?;
        let ids: Vec<i64> = statement
            .query_map([&key[..]], |row| row.get(0))?
            .collect::<Result<_, _>>()?;
        ids.into_iter()
            .map(|id| hold_by_id(&self.connection, id)?.ok_or(StoreError::CorruptState))
            .collect()
    }

    pub fn hold(&self, id: i64) -> Result<Option<HoldView>, StoreError> {
        hold_by_id(&self.connection, id)
    }

    /// The hold's audit trail, oldest first.
    pub fn hold_audit(&self, id: i64) -> Result<Vec<serde_json::Value>, StoreError> {
        let mut statement = self.connection.prepare(
            "SELECT sequence, event, actor, action, note, revision, at_unix_ms
             FROM transfer_hold_audit WHERE hold = ?1 ORDER BY sequence",
        )?;
        let rows = statement.query_map([id], |row| {
            Ok(serde_json::json!({
                "sequence": row.get::<_, i64>(0)?,
                "event": row.get::<_, String>(1)?,
                "actor": row.get::<_, String>(2)?,
                "action": row.get::<_, Option<String>>(3)?,
                "note": row.get::<_, Option<String>>(4)?,
                "revision": row.get::<_, i64>(5)?.to_string(),
                "atUnixMs": row.get::<_, i64>(6)?,
            }))
        })?;
        Ok(rows.collect::<Result<_, _>>()?)
    }

    /// Operator: resolve an open hold, atomically with its effect.
    /// - `release`: clears an authority activation hold if one is set; the
    ///   plugin continues (or re-checks its save).
    /// - `retry`: no authority change; the plugin re-runs its failed step.
    /// - `abandon`: before the grant only, the attempt is dropped, the source
    ///   keeps ownership at the same epoch and the staged bytes are released.
    ///
    /// The hold must be open, its attempt must still be the committed one,
    /// and `expected_revision` must be the current authority revision.
    /// Every refusal leaves every row unchanged.
    pub fn resolve_hold(
        &mut self,
        id: i64,
        action: HoldAction,
        note: Option<&str>,
        expected_revision: i64,
        now_unix_ms: u64,
    ) -> Result<(HoldView, i64), StoreError> {
        if note.is_some_and(|note| note.len() > 512) {
            return Err(StoreError::HoldReason);
        }
        let transaction = self
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let hold = hold_by_id(&transaction, id)?.ok_or(StoreError::HoldNotFound)?;
        if hold.status != "open" {
            return Err(StoreError::HoldResolved);
        }
        let logical = parse_hex_u128(&hold.logical_grid).ok_or(StoreError::CorruptState)?;
        let grid = GridKey {
            cluster: self.cluster,
            logical_id: heimdall_authority::LogicalGridId(logical),
        };
        let (revision, state) = load(&transaction, grid)?.ok_or(StoreError::MissingGrid)?;
        if expected_revision != revision {
            return Err(StoreError::StaleRevision { current: revision });
        }
        let proposal = state.proposal().cloned().ok_or(StoreError::HoldStale)?;
        if attempt_text(&proposal) != hold.attempt_key {
            return Err(StoreError::HoldStale);
        }
        // L1-19: retrying a revoked destination hands the attempt to the
        // node's later session, so that session must exist, and the attempt
        // must still be before DestinationSaved.
        if hold.reason == DESTINATION_REVOKED && action == HoldAction::Retry {
            if !regrantable(state.phase()) {
                return Err(StoreError::HoldStale);
            }
            let node = NodeId::new(&hold.reported_node).ok_or(StoreError::CorruptState)?;
            let revoked = parse_hex_u128(&hold.reported_session).ok_or(StoreError::CorruptState)?;
            let world = proposal.destination.world.0.get().to_be_bytes();
            if successor_after(&transaction, &node, &world, &revoked.get().to_be_bytes())?.is_none()
            {
                return Err(StoreError::NoSuccessorSession);
            }
        }
        let next = match action {
            HoldAction::Retry => None,
            HoldAction::Release => match state.hold() {
                Some(_) => Some(state.release_hold(&proposal)?),
                None => None,
            },
            HoldAction::Abandon => Some(
                state
                    .abandon(&proposal)
                    .map_err(|_| StoreError::AbandonAfterGrant)?,
            ),
        };
        let mut committed = revision;
        if let Some(next) = next {
            committed += 1;
            let key = grid.logical_id.0.get().to_be_bytes();
            let snapshot = next.snapshot().map_err(StoreError::Snapshot)?;
            transaction.execute(
                "UPDATE authority SET revision = ?2, snapshot = ?3 WHERE grid = ?1",
                params![&key[..], committed, snapshot],
            )?;
            if action == HoldAction::Abandon {
                transaction.execute(
                    "DELETE FROM staged_payloads WHERE scope = ?1",
                    [payload_scope(&proposal)?],
                )?;
            }
        }
        let at = i64::try_from(now_unix_ms).map_err(|_| StoreError::CorruptState)?;
        transaction.execute(
            "UPDATE transfer_holds SET status = 'resolved', action = ?2, note = ?3,
                 resolved_at_unix_ms = ?4 WHERE id = ?1",
            params![id, action.as_str(), note, at],
        )?;
        // An abandoned attempt closes every other open hold of the attempt too.
        if action == HoldAction::Abandon {
            transaction.execute(
                "UPDATE transfer_holds SET status = 'resolved', action = 'abandon', note = ?3,
                     resolved_at_unix_ms = ?4
                 WHERE grid = (SELECT grid FROM transfer_holds WHERE id = ?1)
                   AND attempt = ?2 AND status = 'open'",
                params![id, hold.attempt_key, note, at],
            )?;
        }
        transaction.execute(
            "INSERT INTO transfer_hold_audit (hold, event, actor, action, note, revision, at_unix_ms)
             VALUES (?1, 'resolved', 'operator', ?2, ?3, ?4, ?5)",
            params![id, action.as_str(), note, committed, at],
        )?;
        let view = hold_by_id(&transaction, id)?.ok_or(StoreError::CorruptState)?;
        transaction.commit()?;
        Ok((view, committed))
    }

    /// L1-14a: every transfer still arriving at `node`: rows whose committed
    /// proposal names `node` as the destination and whose phase is before
    /// `DestinationSaved` (the destination still has work: stage, activate,
    /// spawn, save, acknowledge). Ordered by logical id; at most `limit` rows.
    /// No payload is read. A row that cannot be restored is skipped, not fatal:
    /// one corrupt row must not stop every other arrival on the node.
    pub fn arrivals(&self, node: &NodeId, limit: usize) -> Result<Vec<Arrival>, StoreError> {
        let mut statement = self
            .connection
            .prepare("SELECT revision, snapshot, kind FROM authority ORDER BY grid")?;
        let mut rows = statement.query([])?;
        let mut arrivals = Vec::new();
        while let Some(row) = rows.next()? {
            let revision: i64 = row.get(0)?;
            let bytes: Vec<u8> = row.get(1)?;
            let kind: Option<String> = row.get(2)?;
            let Ok(state) = Authority::restore(&bytes) else {
                continue;
            };
            if state.grid().cluster != self.cluster || !arriving(state.phase()) {
                continue;
            }
            let Some(proposal) = state.proposal() else {
                continue;
            };
            if proposal.destination.node != *node {
                continue;
            }
            arrivals.push(Arrival {
                revision,
                phase: state.phase(),
                hold: state.hold(),
                kind: kind.unwrap_or_else(|| "grid".into()),
                proposal: proposal.clone(),
            });
            if arrivals.len() >= limit {
                break;
            }
        }
        Ok(arrivals)
    }

    /// What the row moves (schema v8): `grid`, `player` or `ship-with-players`.
    pub fn kind(&self, grid: GridKey) -> Result<Option<String>, StoreError> {
        self.require_cluster(grid)?;
        let key = grid.logical_id.0.get().to_be_bytes();
        Ok(self
            .connection
            .query_row(
                "SELECT kind FROM authority WHERE grid = ?1",
                [&key[..]],
                |row| row.get(0),
            )
            .optional()?)
    }

    /// Set what the row moves. Allowed only while the subject is just
    /// registered (revision 1: no transfer has begun), so a row never changes
    /// meaning mid-transfer. Setting the kind it already has is a no-op at any
    /// revision. The caller checks a player row's key (`player::player_key`).
    pub fn set_kind(
        &mut self,
        grid: GridKey,
        kind: crate::player::SubjectKind,
    ) -> Result<bool, StoreError> {
        self.require_cluster(grid)?;
        let key = grid.logical_id.0.get().to_be_bytes();
        let transaction = self
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let row: Option<(i64, String)> = transaction
            .query_row(
                "SELECT revision, kind FROM authority WHERE grid = ?1",
                [&key[..]],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()?;
        let Some((revision, current)) = row else {
            return Err(StoreError::MissingGrid);
        };
        if current == kind.as_str() {
            return Ok(false);
        }
        if revision != 1 {
            return Err(StoreError::KindLocked);
        }
        transaction.execute(
            "UPDATE authority SET kind = ?2 WHERE grid = ?1",
            params![&key[..], kind.as_str()],
        )?;
        transaction.commit()?;
        Ok(true)
    }

    /// L1-16: make sure a joining player has a player row. The caller derives
    /// `grid` from the Steam ID (`player::player_key`) and passes the joining
    /// node as `owner` (epoch 1).
    /// - No row: register it with `request` (deterministic per Steam ID) and
    ///   mark it a player. A retry after a lost reply finds the row and
    ///   answers `Existing` with the same owner, so nothing is written twice.
    /// - A row this node registered whose kind was never set (a crash between
    ///   the two writes): mark it a player (revision 1 only).
    /// - Any other row is left exactly as it is (an operator's row, or a
    ///   player whose character lives on another node) and reported.
    pub fn register_player(
        &mut self,
        grid: GridKey,
        owner: &Owner,
        request: NonZeroU128,
    ) -> Result<PlayerRegistration, StoreError> {
        use crate::player::SubjectKind;
        self.require_cluster(grid)?;
        match self.load(grid)? {
            None => {
                self.apply(grid, 0, request, Command::Register(owner))?;
                self.set_kind(grid, SubjectKind::Player)?;
                Ok(PlayerRegistration::Registered {
                    owner: owner.node.as_str().to_owned(),
                })
            }
            Some((revision, state)) => {
                let kind = self.kind(grid)?.unwrap_or_else(|| "grid".into());
                if kind == SubjectKind::Grid.as_str() && revision == 1 && state.owner() == owner {
                    self.set_kind(grid, SubjectKind::Player)?;
                    return Ok(PlayerRegistration::Registered {
                        owner: owner.node.as_str().to_owned(),
                    });
                }
                let phase = serde_json::to_value(state.phase())
                    .ok()
                    .and_then(|value| value.as_str().map(str::to_owned))
                    .unwrap_or_default();
                Ok(PlayerRegistration::Existing {
                    owner: state.owner().node.as_str().to_owned(),
                    kind,
                    revision,
                    phase,
                })
            }
        }
    }

    fn require_cluster(&self, grid: GridKey) -> Result<(), StoreError> {
        if grid.cluster == self.cluster {
            Ok(())
        } else {
            Err(StoreError::WrongCluster)
        }
    }
}

struct EnrollmentRow {
    sequence: i64,
    node: String,
    world: Vec<u8>,
    session: Vec<u8>,
    credential: Vec<u8>,
    enrolled_at_unix_ms: i64,
}

fn enrollment_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<EnrollmentRow> {
    Ok(EnrollmentRow {
        sequence: row.get(0)?,
        node: row.get(1)?,
        world: row.get(2)?,
        session: row.get(3)?,
        credential: row.get(4)?,
        enrolled_at_unix_ms: row.get(5)?,
    })
}

fn id_from_bytes(bytes: &[u8]) -> Option<NonZeroU128> {
    NonZeroU128::new(u128::from_be_bytes(bytes.try_into().ok()?))
}

impl EnrollmentRow {
    fn into_enrollment(self, cluster: ClusterId) -> Result<NodeEnrollment, StoreError> {
        let node = NodeId::new(&self.node)
            .filter(|node| node.as_str() == self.node)
            .ok_or(StoreError::CorruptEnrollment)?;
        let world = id_from_bytes(&self.world).ok_or(StoreError::CorruptEnrollment)?;
        let session = id_from_bytes(&self.session).ok_or(StoreError::CorruptEnrollment)?;
        let credential_sha256: [u8; 32] = self
            .credential
            .as_slice()
            .try_into()
            .map_err(|_| StoreError::CorruptEnrollment)?;
        Ok(NodeEnrollment {
            sequence: self.sequence,
            session: Session {
                cluster,
                node,
                world: WorldId(world),
                id: SessionId(session),
            },
            credential_sha256,
            enrolled_at_unix_ms: u64::try_from(self.enrolled_at_unix_ms)
                .map_err(|_| StoreError::CorruptEnrollment)?,
        })
    }
}

/// The sequence of the enrollment row for exactly this session (node, world
/// and session ID all match), if the Controller ever enrolled it.
/// Ordering comes only from the durable enrollment history, never from the
/// request: both sessions must have been enrolled here, and the successor
/// strictly later.
fn require_succession(
    transaction: &Connection,
    original: &Session,
    successor: &Session,
) -> Result<(), StoreError> {
    let original = enrollment_sequence(transaction, original)?;
    let later = enrollment_sequence(transaction, successor)?;
    match (original, later) {
        (Some(original), Some(later)) if later > original => Ok(()),
        _ => Err(StoreError::SuccessionUnproven),
    }
}

/// L1-19: the rows on which the session `session_key` of `node` currently acts
/// as the destination, in a phase where the destination may still spawn.
fn acting_destination_rows(
    connection: &Connection,
    cluster: ClusterId,
    node: &NodeId,
    session_key: &[u8; 16],
) -> Result<Vec<(GridKey, i64, Proposal)>, StoreError> {
    let Some(revoked) = sequence_of(connection, node, session_key)? else {
        return Ok(Vec::new());
    };
    let mut statement =
        connection.prepare("SELECT revision, snapshot FROM authority ORDER BY grid")?;
    let mut rows = statement.query([])?;
    let mut acting = Vec::new();
    while let Some(row) = rows.next()? {
        let revision: i64 = row.get(0)?;
        let bytes: Vec<u8> = row.get(1)?;
        // One corrupt row must not stop the revocation.
        let Ok(state) = Authority::restore(&bytes) else {
            continue;
        };
        if state.grid().cluster != cluster || !regrantable(state.phase()) {
            continue;
        }
        let Some(proposal) = state.proposal() else {
            continue;
        };
        let destination = &proposal.destination;
        if destination.node != *node {
            continue;
        }
        let own = destination.id.0.get().to_be_bytes() == *session_key;
        // A successor acts only after a retry, and only if it is later than
        // the proposal's own session.
        let successor = !own
            && regranted(connection, state.grid(), &attempt_text(proposal))?
            && enrollment_sequence(connection, destination)?
                .is_some_and(|original| original < revoked);
        if own || successor {
            acting.push((state.grid(), revision, proposal.clone()));
        }
    }
    Ok(acting)
}

const REVOKED_AFTER_GRANT: &str = "The destination server stopped after it was granted the \
     transfer and before it saved. The original stays fenced on the source. Retry once the \
     destination has restarted; the Controller retries by itself when it re-enrolls.";

const REVOKED_BEFORE_GRANT: &str = "The destination server stopped before it was granted the \
     transfer, so nothing was sent. The Controller abandoned the attempt: the grid stays on the \
     source and is released there. Request the transfer again once the destination is back.";

/// L1-19: rows whose proposal names exactly the session `session_key` of
/// `node` as the destination and that are still before the grant
/// (IntentRecorded, SourceFenced, DestinationStaged), with their state.
fn ungranted_destination_rows(
    connection: &Connection,
    cluster: ClusterId,
    node: &NodeId,
    session_key: &[u8; 16],
) -> Result<Vec<(GridKey, i64, Authority)>, StoreError> {
    use heimdall_authority::Phase;
    let mut statement =
        connection.prepare("SELECT revision, snapshot FROM authority ORDER BY grid")?;
    let mut rows = statement.query([])?;
    let mut found = Vec::new();
    while let Some(row) = rows.next()? {
        let revision: i64 = row.get(0)?;
        let bytes: Vec<u8> = row.get(1)?;
        let Ok(state) = Authority::restore(&bytes) else {
            continue;
        };
        if state.grid().cluster != cluster
            || !matches!(
                state.phase(),
                Phase::IntentRecorded | Phase::SourceFenced | Phase::DestinationStaged
            )
        {
            continue;
        }
        let names = state.proposal().is_some_and(|proposal| {
            proposal.destination.node == *node
                && proposal.destination.id.0.get().to_be_bytes() == *session_key
        });
        if names {
            found.push((state.grid(), revision, state));
        }
    }
    Ok(found)
}

/// L1-19: open the Controller's own destination-session-revoked hold, unless
/// one is already open for this attempt. Returns the new hold's id.
fn open_revoked_hold(
    connection: &Connection,
    grid: GridKey,
    revision: i64,
    proposal: &Proposal,
    (node, session_key): (&NodeId, &[u8; 16]),
    detail: &str,
    at: i64,
) -> Result<Option<i64>, StoreError> {
    let attempt = attempt_text(proposal);
    let grid_key = grid.logical_id.0.get().to_be_bytes();
    let open: Option<i64> = connection
        .query_row(
            "SELECT id FROM transfer_holds WHERE grid = ?1 AND attempt = ?2 AND reason = ?3
             AND status = 'open'",
            params![&grid_key[..], attempt, DESTINATION_REVOKED],
            |row| row.get(0),
        )
        .optional()?;
    if open.is_some() {
        return Ok(None);
    }
    connection.execute(
        "INSERT INTO transfer_holds (grid, attempt, side, reason, detail, reported_node,
             reported_session, reported_at_unix_ms, status)
         VALUES (?1, ?2, 'destination', ?3, ?4, ?5, ?6, ?7, 'open')",
        params![
            &grid_key[..],
            attempt,
            DESTINATION_REVOKED,
            detail,
            node.as_str(),
            &session_key[..],
            at
        ],
    )?;
    let id = connection.last_insert_rowid();
    connection.execute(
        "INSERT INTO transfer_hold_audit (hold, event, actor, action, note, revision, at_unix_ms)
         VALUES (?1, 'reported', 'controller', NULL, ?2, ?3, ?4)",
        params![id, DESTINATION_REVOKED, revision, at],
    )?;
    Ok(Some(id))
}

/// L1-19: resolve with `retry` every open destination-session-revoked hold
/// of `node` whose attempt is still before DestinationSaved, once the node
/// has an unrevoked session enrolled after the revoked one.
fn regrant_in(
    connection: &Connection,
    cluster: ClusterId,
    node: &NodeId,
    at: i64,
) -> Result<Vec<i64>, StoreError> {
    let ids: Vec<i64> = {
        let mut statement = connection.prepare(
            "SELECT id FROM transfer_holds WHERE reason = ?1 AND status = 'open' AND reported_node = ?2
             ORDER BY id",
        )?;
        statement
            .query_map(params![DESTINATION_REVOKED, node.as_str()], |row| {
                row.get(0)
            })?
            .collect::<Result<_, _>>()?
    };
    let mut regranted = Vec::new();
    for id in ids {
        let hold = hold_by_id(connection, id)?.ok_or(StoreError::CorruptState)?;
        let (Some(logical), Some(revoked)) = (
            parse_hex_u128(&hold.logical_grid),
            parse_hex_u128(&hold.reported_session),
        ) else {
            continue;
        };
        let grid = GridKey {
            cluster,
            logical_id: heimdall_authority::LogicalGridId(logical),
        };
        let Some((revision, state)) = load(connection, grid)? else {
            continue;
        };
        let Some(proposal) = state
            .proposal()
            .filter(|proposal| attempt_text(proposal) == hold.attempt_key)
        else {
            continue;
        };
        // Saved (or moved on): nothing to re-grant; the hold stays for the
        // operator to see and close.
        if !regrantable(state.phase()) {
            continue;
        }
        let world = proposal.destination.world.0.get().to_be_bytes();
        let Some(successor) =
            successor_after(connection, node, &world, &revoked.get().to_be_bytes())?
        else {
            continue;
        };
        let note = format!(
            "auto: {} re-enrolled as session {}",
            node.as_str(),
            successor
                .iter()
                .map(|byte| format!("{byte:02x}"))
                .collect::<String>()
        );
        connection.execute(
            "UPDATE transfer_holds SET status = 'resolved', action = 'retry', note = ?2,
                 resolved_at_unix_ms = ?3 WHERE id = ?1",
            params![id, note, at],
        )?;
        connection.execute(
            "INSERT INTO transfer_hold_audit (hold, event, actor, action, note, revision, at_unix_ms)
             VALUES (?1, 'resolved', 'controller', 'retry', ?2, ?3, ?4)",
            params![id, note, revision, at],
        )?;
        regranted.push(id);
    }
    Ok(regranted)
}

/// L1-19: a later session of the destination's node and world, unrevoked,
/// after a destination-session-revoked hold of this attempt was retried.
fn successor_destination(
    connection: &Connection,
    grid: GridKey,
    proposal: &Proposal,
    session: &Session,
) -> Result<bool, StoreError> {
    let destination = &proposal.destination;
    if session.cluster != destination.cluster
        || session.node != destination.node
        || session.world != destination.world
        || session.id == destination.id
    {
        return Ok(false);
    }
    if !regranted(connection, grid, &attempt_text(proposal))? {
        return Ok(false);
    }
    let key = session.id.0.get().to_be_bytes();
    let revoked: bool = connection
        .query_row(
            "SELECT 1 FROM node_revocations WHERE node = ?1 AND session = ?2",
            params![session.node.as_str(), &key[..]],
            |_| Ok(()),
        )
        .optional()?
        .is_some();
    Ok(!revoked
        && matches!(
            (enrollment_sequence(connection, destination)?, enrollment_sequence(connection, session)?),
            (Some(original), Some(later)) if later > original
        ))
}

/// Whether a destination-session-revoked hold of this attempt was retried.
fn regranted(connection: &Connection, grid: GridKey, attempt: &str) -> Result<bool, StoreError> {
    let key = grid.logical_id.0.get().to_be_bytes();
    Ok(connection
        .query_row(
            "SELECT 1 FROM transfer_holds WHERE grid = ?1 AND attempt = ?2 AND reason = ?3
             AND status = 'resolved' AND action = 'retry' LIMIT 1",
            params![&key[..], attempt, DESTINATION_REVOKED],
            |_| Ok(()),
        )
        .optional()?
        .is_some())
}

/// The enrollment sequence of one session of `node`, by its id alone.
fn sequence_of(
    connection: &Connection,
    node: &NodeId,
    session_key: &[u8; 16],
) -> Result<Option<i64>, StoreError> {
    Ok(connection
        .query_row(
            "SELECT sequence FROM node_enrollments WHERE node = ?1 AND session = ?2",
            params![node.as_str(), &session_key[..]],
            |row| row.get(0),
        )
        .optional()?)
}

/// The newest unrevoked session of `node` in `world` enrolled after
/// `session_key`. L1-20 (L9-12 low 5): a node back on another world is no
/// successor, so the hold stays open instead of closing as retried.
fn successor_after(
    connection: &Connection,
    node: &NodeId,
    world: &[u8; 16],
    session_key: &[u8; 16],
) -> Result<Option<Vec<u8>>, StoreError> {
    let Some(after) = sequence_of(connection, node, session_key)? else {
        return Ok(None);
    };
    // The node's newest unrevoked later session must itself be in `world`:
    // an older same-world session the node has since left can't take over.
    let newest: Option<(Vec<u8>, Vec<u8>)> = connection
        .query_row(
            "SELECT e.session, e.world FROM node_enrollments AS e
             WHERE e.node = ?1 AND e.sequence > ?2
               AND NOT EXISTS (SELECT 1 FROM node_revocations AS r
                               WHERE r.node = e.node AND r.session = e.session)
             ORDER BY e.sequence DESC LIMIT 1",
            params![node.as_str(), after],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()?;
    Ok(newest
        .and_then(|(session, enrolled_world)| (enrolled_world == world[..]).then_some(session)))
}

fn attempt_text(proposal: &Proposal) -> String {
    crate::activation::attempt_key(
        proposal.key.transfer.cluster,
        proposal.key.transfer.origin.as_str(),
        proposal.key.transfer.sequence.get(),
        proposal.key.attempt.0.get(),
    )
}

fn parse_hex_u128(text: &str) -> Option<NonZeroU128> {
    if text.len() != 32 {
        return None;
    }
    u128::from_str_radix(text, 16)
        .ok()
        .and_then(NonZeroU128::new)
}

fn hold_by_id(connection: &Connection, id: i64) -> Result<Option<HoldView>, StoreError> {
    Ok(connection
        .query_row(
            "SELECT id, grid, attempt, side, reason, detail, reported_node, reported_session,
                    reported_at_unix_ms, status, action, note, resolved_at_unix_ms
             FROM transfer_holds WHERE id = ?1",
            [id],
            |row| {
                let grid: Vec<u8> = row.get(1)?;
                let session: Vec<u8> = row.get(7)?;
                Ok(HoldView {
                    id: row.get(0)?,
                    logical_grid: grid.iter().map(|byte| format!("{byte:02x}")).collect(),
                    attempt_key: row.get(2)?,
                    side: row.get(3)?,
                    reason: row.get(4)?,
                    detail: row.get(5)?,
                    reported_node: row.get(6)?,
                    reported_session: session.iter().map(|byte| format!("{byte:02x}")).collect(),
                    reported_at_unix_ms: row.get(8)?,
                    status: row.get(9)?,
                    action: row.get(10)?,
                    note: row.get(11)?,
                    resolved_at_unix_ms: row.get(12)?,
                })
            },
        )
        .optional()?)
}

fn enrollment_sequence(
    connection: &Connection,
    session: &Session,
) -> Result<Option<i64>, StoreError> {
    Ok(connection
        .query_row(
            "SELECT sequence FROM node_enrollments WHERE node = ?1 AND world = ?2 AND session = ?3",
            params![
                session.node.as_str(),
                &session.world.0.get().to_be_bytes()[..],
                &session.id.0.get().to_be_bytes()[..]
            ],
            |row| row.get(0),
        )
        .optional()?)
}

fn valid_node(node: &str) -> bool {
    !node.trim().is_empty() && node.len() <= 128
}

fn valid_reservation_snapshot(snapshot: &ReservationSnapshot) -> bool {
    snapshot.schema_version == RESERVATION_SCHEMA_VERSION
        && snapshot.max_reservations > 0
        && snapshot.reservations.len() <= snapshot.max_reservations
}

fn payload_scope(proposal: &Proposal) -> Result<Vec<u8>, StoreError> {
    serde_json::to_vec(proposal).map_err(|_| StoreError::CorruptState)
}

fn check_payload(bytes: &[u8], expected: &[u8]) -> Result<(), StoreError> {
    if bytes.is_empty() || bytes.len() > MAX_PAYLOAD_BYTES {
        return Err(StoreError::PayloadSize);
    }
    let actual: [u8; 32] = Sha256::digest(bytes).into();
    if actual != expected {
        return Err(StoreError::PayloadDigest);
    }
    Ok(())
}

fn persist_payload(
    connection: &Connection,
    proposal: &Proposal,
    digest: &[u8; 32],
    payload: &[u8],
) -> Result<(), StoreError> {
    let scope = payload_scope(proposal)?;
    let existing = staged_digest(connection, &scope)?;
    if let Some(existing) = existing {
        return if existing == *digest {
            Ok(())
        } else {
            Err(StoreError::PayloadDigest)
        };
    }
    let used: i64 = connection.query_row(
        "SELECT COALESCE(sum(length(payload)), 0) FROM staged_payloads",
        [],
        |row| row.get(0),
    )?;
    if used.saturating_add(payload.len() as i64) > MAX_STAGING_BYTES {
        return Err(StoreError::StagingFull);
    }
    connection.execute(
        "INSERT INTO staged_payloads VALUES (?1, ?2, ?3)",
        params![scope, &digest[..], payload],
    )?;
    Ok(())
}

fn staged_digest(connection: &Connection, scope: &[u8]) -> Result<Option<Vec<u8>>, StoreError> {
    Ok(connection
        .query_row(
            "SELECT digest FROM staged_payloads WHERE scope = ?1",
            [scope],
            |row| row.get(0),
        )
        .optional()?)
}

fn load_cleanup_expectation(
    connection: &Connection,
    grid: GridKey,
) -> Result<Option<CleanupExpectation>, StoreError> {
    let bytes: Option<Vec<u8>> = connection
        .query_row(
            "SELECT expectation FROM cleanup_expectations WHERE grid = ?1",
            [&grid.logical_id.0.get().to_be_bytes()[..]],
            |row| row.get(0),
        )
        .optional()?;
    bytes
        .map(|bytes| {
            let expectation: CleanupExpectation =
                serde_json::from_slice(&bytes).map_err(|_| StoreError::CorruptState)?;
            if expectation.logical_grid != grid {
                return Err(StoreError::CorruptState);
            }
            Ok(expectation)
        })
        .transpose()
}

fn persist_cleanup_expectation(
    connection: &Connection,
    grid: GridKey,
    expectation: &CleanupExpectation,
) -> Result<(), StoreError> {
    if let Some(existing) = load_cleanup_expectation(connection, grid)? {
        // A later attempt on the same grid (a round trip) replaces the spent
        // expectation of the earlier one: a new attempt can only begin from
        // SourceOwns or SourceRetired, so the earlier attempt already retired
        // (or never accepted). The same attempt must still match exactly.
        if existing.attempt == expectation.attempt {
            return if existing == *expectation {
                Ok(())
            } else {
                Err(StoreError::CleanupExpectationConflict)
            };
        }
    }
    let bytes = serde_json::to_vec(expectation).map_err(|_| StoreError::CorruptState)?;
    connection.execute(
        "INSERT INTO cleanup_expectations VALUES (?1, ?2)
         ON CONFLICT(grid) DO UPDATE SET expectation = excluded.expectation",
        params![&grid.logical_id.0.get().to_be_bytes()[..], bytes],
    )?;
    Ok(())
}

fn load(connection: &Connection, grid: GridKey) -> Result<Option<(i64, Authority)>, StoreError> {
    let row = connection
        .query_row(
            "SELECT revision, snapshot FROM authority WHERE grid = ?1",
            [&grid.logical_id.0.get().to_be_bytes()[..]],
            |row| Ok((row.get::<_, i64>(0)?, row.get::<_, Vec<u8>>(1)?)),
        )
        .optional()?;
    row.map(|(revision, bytes)| {
        let state = Authority::restore(&bytes).map_err(StoreError::Snapshot)?;
        if state.grid() != grid || revision <= 0 {
            return Err(StoreError::CorruptState);
        }
        Ok((revision, state))
    })
    .transpose()
}

fn evaluate(
    grid: GridKey,
    state: Option<&Authority>,
    command: &Command<'_>,
) -> Result<(Authority, bool), StoreError> {
    if let Command::Register(owner) = command {
        if state.is_some() {
            return Err(StoreError::AlreadyRegistered);
        }
        return Ok((Authority::new(grid, (*owner).clone()), false));
    }
    let state = state.ok_or(StoreError::MissingGrid)?;
    let next = match command {
        Command::Register(_) => unreachable!(),
        Command::Begin(proposal) => state.begin(proposal)?,
        Command::Fence(proposal, reporter) => state.source_fenced(proposal, reporter)?,
        Command::Stage(proposal, reporter, staged, _) => {
            state.destination_staged(proposal, reporter, *staged)?
        }
        Command::Grant(proposal) => state.grant_destination(proposal)?,
        Command::StartActivation(proposal, reporter) => {
            return match state.start_activation(proposal, reporter)? {
                Some(next) => Ok((next, true)),
                None => Ok((state.clone(), false)),
            };
        }
        Command::Hold(proposal, reporter, reason) => {
            state.hold_activation(proposal, reporter, *reason)?
        }
        Command::Accept(proposal, receipt) => state.accept_saved(proposal, receipt)?,
        Command::AcceptBySuccessor(proposal, receipt, successor) => {
            state.accept_saved_by_successor(proposal, receipt, successor)?
        }
        Command::Offer(proposal, reporter, offered, _) => {
            state.source_offered(proposal, reporter, *offered)?
        }
        Command::Retire(proposal, receipt) => state.retire_source(proposal, receipt)?,
        Command::RetireBySuccessor(proposal, receipt, successor) => {
            state.retire_source_by_successor(proposal, receipt, successor)?
        }
    };
    Ok((next, false))
}

#[cfg(test)]
mod tests {
    use super::*;
    use heimdall_authority::{
        AttemptId, AttemptKey, LogicalGridId, NodeId, OwnerEpoch, Phase, SessionId, TransferId,
        WorldId,
    };
    use heimdall_sector::{ArrivalReservation, RESERVATION_SCHEMA_VERSION, ReservationSnapshot};
    use std::num::NonZeroU64;
    use std::path::PathBuf;
    use std::time::SystemTime;

    const PAYLOAD: &[u8] = b"opaque fixture payload";

    fn staged() -> StagedGrid {
        StagedGrid {
            payload_digest: Sha256::digest(PAYLOAD).into(),
            structural_digest: [4; 32],
        }
    }

    fn assert_cleanup_state(
        store: &AuthorityStore,
        proposal: &Proposal,
        revision: i64,
        phase: Phase,
        writer: Option<&str>,
        payload: Option<&[u8]>,
    ) {
        let (actual_revision, authority) = store.load(proposal.grid).unwrap().unwrap();
        assert_eq!(actual_revision, revision);
        assert_eq!(authority.phase(), phase);
        assert_eq!(authority.writer().map(|node| node.as_str()), writer);
        assert_eq!(authority.staged_grid(), Some(staged()));
        assert_eq!(store.load_payload(proposal).unwrap().as_deref(), payload);
    }

    struct Lab(PathBuf);

    impl Lab {
        fn new() -> Self {
            let stamp = SystemTime::now()
                .duration_since(SystemTime::UNIX_EPOCH)
                .unwrap()
                .as_nanos();
            let directory = std::env::temp_dir()
                .join(format!("heimdall-authority-{}-{stamp}", std::process::id()));
            std::fs::create_dir(&directory).unwrap();
            Self(directory)
        }

        fn path(&self) -> PathBuf {
            self.0.join("authority.db")
        }
    }

    impl Drop for Lab {
        fn drop(&mut self) {
            let _ = std::fs::remove_file(self.path());
            let _ = std::fs::remove_dir(&self.0);
        }
    }

    fn id(value: u128) -> NonZeroU128 {
        NonZeroU128::new(value).unwrap()
    }

    fn cleanup_for(store: &AuthorityStore, proposal: &Proposal) -> CleanupReceipt {
        let expectation = store
            .load(proposal.grid)
            .unwrap()
            .unwrap()
            .1
            .cleanup_expectation()
            .unwrap();
        CleanupReceipt {
            attempt: proposal.key.clone(),
            logical_grid: proposal.grid,
            removed: expectation.removed,
            save_generation: NonZeroU64::new(2).unwrap(),
            checkpoint_digest: expectation.checkpoint_digest,
        }
    }

    fn fixture() -> (Proposal, Owner) {
        let cluster = ClusterId(id(1));
        let session = |node, world, generation| Session {
            cluster,
            node: NodeId::new(node).unwrap(),
            world: WorldId(id(world)),
            id: SessionId(id(generation)),
        };
        let source = session("alpha", 6, 16);
        let owner = Owner {
            node: source.node.clone(),
            epoch: OwnerEpoch(3),
        };
        let proposal = Proposal {
            key: AttemptKey {
                transfer: TransferId {
                    cluster,
                    origin: source.node.clone(),
                    sequence: NonZeroU64::new(1).unwrap(),
                },
                attempt: AttemptId(id(1000)),
            },
            grid: GridKey {
                cluster,
                logical_id: LogicalGridId(id(u128::MAX)),
            },
            source,
            source_local_entity: 41,
            destination: session("beta", 8, 18),
            expected_epoch: owner.epoch,
        };
        (proposal, owner)
    }

    #[test]
    fn reopen_retains_activation_and_replayed_requests_never_dispatch_again() {
        let lab = Lab::new();
        let (proposal, owner) = fixture();
        let grid = proposal.grid;
        let mut store = AuthorityStore::open(&lab.path(), grid.cluster).unwrap();
        let staged = staged();
        for (index, command) in [
            Command::Register(&owner),
            Command::Begin(&proposal),
            Command::Fence(&proposal, &proposal.source),
            Command::Stage(&proposal, &proposal.destination, staged, PAYLOAD),
            Command::Grant(&proposal),
            Command::StartActivation(&proposal, &proposal.destination),
        ]
        .into_iter()
        .enumerate()
        {
            let revision = i64::try_from(index).unwrap();
            let outcome = store
                .apply(grid, revision, id(index as u128 + 1), command)
                .unwrap();
            assert_eq!(outcome.revision, revision + 1);
            assert_eq!(outcome.new_activation, index == 5);
        }
        drop(store);

        let mut store = AuthorityStore::open(&lab.path(), grid.cluster).unwrap();
        let (revision, authority) = store.load(grid).unwrap().unwrap();
        assert_eq!(revision, 6);
        assert_eq!(authority.phase(), Phase::ActivationStarted);
        assert_eq!(authority.owner().node, proposal.destination.node);
        assert_eq!(authority.writer(), None);
        assert_eq!(
            store.load_payload(&proposal).unwrap().as_deref(),
            Some(PAYLOAD)
        );
        let replay = store
            .apply(
                grid,
                5,
                id(6),
                Command::StartActivation(&proposal, &proposal.destination),
            )
            .unwrap();
        assert_eq!(
            replay,
            Decision {
                revision,
                replayed_request: true,
                new_activation: false
            }
        );
        let same_attempt = store
            .apply(
                grid,
                6,
                id(7),
                Command::StartActivation(&proposal, &proposal.destination),
            )
            .unwrap();
        assert_eq!(
            same_attempt,
            Decision {
                revision,
                replayed_request: false,
                new_activation: false
            }
        );
        assert!(matches!(
            store.apply(
                grid,
                6,
                id(7),
                Command::Hold(&proposal, &proposal.destination, Hold::SaveUncertain)
            ),
            Err(StoreError::RequestConflict)
        ));
        let receipt = SaveReceipt {
            attempt: proposal.key.clone(),
            logical_grid: grid,
            replica: heimdall_authority::Replica {
                session: proposal.destination.clone(),
                local_entity: 400,
            },
            save_generation: NonZeroU64::new(1).unwrap(),
            grid: staged,
        };
        store
            .apply(grid, 6, id(8), Command::Accept(&proposal, &receipt))
            .unwrap();
        let cleanup = cleanup_for(&store, &proposal);
        store
            .apply(grid, 7, id(9), Command::Retire(&proposal, &cleanup))
            .unwrap();
        drop(store);
        let mut store = AuthorityStore::open(&lab.path(), grid.cluster).unwrap();
        assert_eq!(store.load_payload(&proposal).unwrap(), None);
        assert_eq!(
            store.load(grid).unwrap().unwrap().1.phase(),
            Phase::SourceRetired
        );
        assert!(
            store
                .apply(grid, 7, id(9), Command::Retire(&proposal, &cleanup))
                .unwrap()
                .replayed_request
        );
        let mut conflicting = cleanup.clone();
        conflicting.checkpoint_digest[0] ^= 1;
        assert!(matches!(
            store.apply(grid, 8, id(10), Command::Retire(&proposal, &conflicting)),
            Err(StoreError::Transition(TransitionError::EvidenceConflict))
        ));
    }

    /// L1-14 run 3: every return leg spawned, saved, and was then refused its
    /// save acknowledgement with cleanup-expectation-conflict, because the
    /// first leg's spent expectation was still stored for the grid. The return
    /// leg must replace it and retire, and a replay of the same attempt with a
    /// different expectation must still conflict.
    #[test]
    fn a_round_trip_replaces_the_spent_cleanup_expectation() {
        let lab = Lab::new();
        let (out, owner) = fixture();
        let grid = out.grid;
        let mut store = AuthorityStore::open(&lab.path(), grid.cluster).unwrap();
        let staged = staged();
        let receipt = |proposal: &Proposal, local_entity| SaveReceipt {
            attempt: proposal.key.clone(),
            logical_grid: grid,
            replica: heimdall_authority::Replica {
                session: proposal.destination.clone(),
                local_entity,
            },
            save_generation: NonZeroU64::new(1).unwrap(),
            grid: staged,
        };
        let there = receipt(&out, 400);
        let mut revision = 0;
        let mut request = 1;
        let mut step = |store: &mut AuthorityStore, command| {
            let outcome = store.apply(grid, revision, id(request), command).unwrap();
            revision = outcome.revision;
            request += 1;
        };
        for command in [
            Command::Register(&owner),
            Command::Begin(&out),
            Command::Fence(&out, &out.source),
            Command::Stage(&out, &out.destination, staged, PAYLOAD),
            Command::Grant(&out),
            Command::StartActivation(&out, &out.destination),
            Command::Accept(&out, &there),
        ] {
            step(&mut store, command);
        }
        let cleanup = cleanup_for(&store, &out);
        step(&mut store, Command::Retire(&out, &cleanup));
        let (_, retired) = store.load(grid).unwrap().unwrap();
        assert_eq!(retired.phase(), Phase::SourceRetired);
        assert_eq!(retired.owner().node, out.destination.node);

        // The return leg: beta's replica goes back to alpha.
        let back = Proposal {
            key: AttemptKey {
                transfer: TransferId {
                    cluster: grid.cluster,
                    origin: out.destination.node.clone(),
                    sequence: NonZeroU64::new(1).unwrap(),
                },
                attempt: AttemptId(id(2000)),
            },
            grid,
            source: out.destination.clone(),
            source_local_entity: 400,
            destination: out.source.clone(),
            expected_epoch: retired.owner().epoch,
        };
        let home = receipt(&back, 500);
        for command in [
            Command::Begin(&back),
            Command::Fence(&back, &back.source),
            Command::Stage(&back, &back.destination, staged, PAYLOAD),
            Command::Grant(&back),
            Command::StartActivation(&back, &back.destination),
            Command::Accept(&back, &home),
        ] {
            step(&mut store, command);
        }
        let expectation = load_cleanup_expectation(&store.connection, grid)
            .unwrap()
            .unwrap();
        assert_eq!(expectation.attempt, back.key);
        // The same attempt cannot commit a different expectation.
        let mut other = expectation.clone();
        other.checkpoint_digest[0] ^= 1;
        assert!(matches!(
            persist_cleanup_expectation(&store.connection, grid, &other),
            Err(StoreError::CleanupExpectationConflict)
        ));
        let cleanup = cleanup_for(&store, &back);
        step(&mut store, Command::Retire(&back, &cleanup));
        let (_, home_again) = store.load(grid).unwrap().unwrap();
        assert_eq!(home_again.phase(), Phase::SourceRetired);
        assert_eq!(home_again.owner().node, out.source.node);
        assert_eq!(store.load_payload(&back).unwrap(), None);
    }

    #[test]
    fn cleanup_evidence_requires_exact_identity_and_replays_after_reopen() {
        let lab = Lab::new();
        let (proposal, owner) = fixture();
        let grid = proposal.grid;
        let mut store = AuthorityStore::open(&lab.path(), grid.cluster).unwrap();
        let staged = staged();
        let receipt = SaveReceipt {
            attempt: proposal.key.clone(),
            logical_grid: grid,
            replica: heimdall_authority::Replica {
                session: proposal.destination.clone(),
                local_entity: 400,
            },
            save_generation: NonZeroU64::new(1).unwrap(),
            grid: staged,
        };
        for (index, command) in [
            Command::Register(&owner),
            Command::Begin(&proposal),
            Command::Fence(&proposal, &proposal.source),
            Command::Stage(&proposal, &proposal.destination, staged, PAYLOAD),
            Command::Grant(&proposal),
            Command::StartActivation(&proposal, &proposal.destination),
            Command::Accept(&proposal, &receipt),
        ]
        .into_iter()
        .enumerate()
        {
            let revision = i64::try_from(index).unwrap();
            let outcome = store
                .apply(grid, revision, id(index as u128 + 1), command)
                .unwrap();
            assert_eq!(outcome.revision, revision + 1);
            assert_eq!(outcome.new_activation, index == 5);
        }

        let cleanup = cleanup_for(&store, &proposal);
        assert_cleanup_state(
            &store,
            &proposal,
            7,
            Phase::DestinationSaved,
            Some("beta"),
            Some(PAYLOAD),
        );

        let mut wrong_replica = cleanup.clone();
        wrong_replica.removed.local_entity += 1;
        assert!(matches!(
            store.apply(grid, 7, id(9), Command::Retire(&proposal, &wrong_replica)),
            Err(StoreError::Transition(TransitionError::ScopeMismatch))
        ));
        assert_cleanup_state(
            &store,
            &proposal,
            7,
            Phase::DestinationSaved,
            Some("beta"),
            Some(PAYLOAD),
        );

        let mut wrong_attempt = cleanup.clone();
        wrong_attempt.attempt.attempt = AttemptId(id(1001));
        assert!(matches!(
            store.apply(grid, 7, id(10), Command::Retire(&proposal, &wrong_attempt)),
            Err(StoreError::Transition(TransitionError::ScopeMismatch))
        ));
        assert_cleanup_state(
            &store,
            &proposal,
            7,
            Phase::DestinationSaved,
            Some("beta"),
            Some(PAYLOAD),
        );

        let mut wrong_session = cleanup.clone();
        wrong_session.removed.session.id = SessionId(id(17));
        assert!(matches!(
            store.apply(grid, 7, id(11), Command::Retire(&proposal, &wrong_session)),
            Err(StoreError::Transition(TransitionError::ScopeMismatch))
        ));
        assert_cleanup_state(
            &store,
            &proposal,
            7,
            Phase::DestinationSaved,
            Some("beta"),
            Some(PAYLOAD),
        );

        let committed: i64 = store
            .connection
            .query_row("SELECT count(*) FROM cleanup_expectations", [], |row| {
                row.get(0)
            })
            .unwrap();
        assert_eq!(committed, 1);

        // A first cleanup carrying any value other than the committed
        // checkpoint must not retire the source or release the bytes.
        let mut wrong_first_checkpoint = cleanup.clone();
        wrong_first_checkpoint.checkpoint_digest = [7; 32];
        assert!(matches!(
            store.apply(
                grid,
                7,
                id(12),
                Command::Retire(&proposal, &wrong_first_checkpoint)
            ),
            Err(StoreError::Transition(TransitionError::EvidenceConflict))
        ));
        assert_cleanup_state(
            &store,
            &proposal,
            7,
            Phase::DestinationSaved,
            Some("beta"),
            Some(PAYLOAD),
        );

        // A checkpoint derived for a different attempt is also refused: the
        // expectation is bound to this attempt, replica and staged payload.
        let mut other = proposal.clone();
        other.key.attempt = AttemptId(id(1001));
        let mut other_save = receipt.clone();
        other_save.attempt = other.key.clone();
        let mut foreign_checkpoint = cleanup.clone();
        foreign_checkpoint.checkpoint_digest =
            heimdall_authority::CleanupExpectation::derive(&other, &staged, &other_save)
                .checkpoint_digest;
        assert!(matches!(
            store.apply(
                grid,
                7,
                id(13),
                Command::Retire(&proposal, &foreign_checkpoint)
            ),
            Err(StoreError::Transition(TransitionError::EvidenceConflict))
        ));
        assert_cleanup_state(
            &store,
            &proposal,
            7,
            Phase::DestinationSaved,
            Some("beta"),
            Some(PAYLOAD),
        );

        let retired = store
            .apply(grid, 7, id(14), Command::Retire(&proposal, &cleanup))
            .unwrap();
        assert_eq!(
            retired,
            Decision {
                revision: 8,
                replayed_request: false,
                new_activation: false,
            }
        );
        assert_cleanup_state(
            &store,
            &proposal,
            8,
            Phase::SourceRetired,
            Some("beta"),
            None,
        );
        drop(store);

        let mut store = AuthorityStore::open(&lab.path(), grid.cluster).unwrap();
        assert_cleanup_state(
            &store,
            &proposal,
            8,
            Phase::SourceRetired,
            Some("beta"),
            None,
        );
        let replay = store
            .apply(grid, 7, id(14), Command::Retire(&proposal, &cleanup))
            .unwrap();
        assert_eq!(
            replay,
            Decision {
                revision: 8,
                replayed_request: true,
                new_activation: false,
            }
        );
        assert_cleanup_state(
            &store,
            &proposal,
            8,
            Phase::SourceRetired,
            Some("beta"),
            None,
        );
        let request_key = id(14).get().to_be_bytes();
        let request_count: i64 = store
            .connection
            .query_row(
                "SELECT count(*) FROM requests WHERE id = ?1",
                [&request_key[..]],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(request_count, 1);

        let mut conflict = cleanup.clone();
        conflict.checkpoint_digest[0] ^= 1;
        assert!(matches!(
            store.apply(grid, 8, id(15), Command::Retire(&proposal, &conflict)),
            Err(StoreError::Transition(TransitionError::EvidenceConflict))
        ));
        assert_cleanup_state(
            &store,
            &proposal,
            8,
            Phase::SourceRetired,
            Some("beta"),
            None,
        );
    }

    #[test]
    fn failed_request_insert_rolls_back_the_authority_update() {
        let lab = Lab::new();
        let (proposal, owner) = fixture();
        let grid = proposal.grid;
        let mut store = AuthorityStore::open(&lab.path(), grid.cluster).unwrap();
        store
            .apply(grid, 0, id(1), Command::Register(&owner))
            .unwrap();
        store
            .connection
            .execute_batch(
                "CREATE TRIGGER fail_ack BEFORE INSERT ON requests
             BEGIN SELECT RAISE(ABORT, 'test forced request insert failure'); END;",
            )
            .unwrap();
        assert!(matches!(
            store.apply(grid, 1, id(2), Command::Begin(&proposal)),
            Err(StoreError::Sqlite(_))
        ));
        assert_eq!(
            store.load(grid).unwrap(),
            Some((1, Authority::new(grid, owner)))
        );
        store
            .connection
            .execute_batch("DROP TRIGGER fail_ack")
            .unwrap();
        assert_eq!(
            store
                .apply(grid, 1, id(2), Command::Begin(&proposal))
                .unwrap()
                .revision,
            2
        );
        store
            .apply(grid, 2, id(3), Command::Fence(&proposal, &proposal.source))
            .unwrap();
        assert!(matches!(
            store.apply(
                grid,
                3,
                id(4),
                Command::Stage(&proposal, &proposal.destination, staged(), b"wrong")
            ),
            Err(StoreError::PayloadDigest)
        ));
        assert!(matches!(
            store.apply(
                grid,
                3,
                id(4),
                Command::Stage(&proposal, &proposal.destination, staged(), b"")
            ),
            Err(StoreError::PayloadSize)
        ));
        store
            .connection
            .execute_batch(
                "CREATE TRIGGER fail_stage_ack BEFORE INSERT ON requests
             BEGIN SELECT RAISE(ABORT, 'test forced stage acknowledgment failure'); END;",
            )
            .unwrap();
        assert!(matches!(
            store.apply(
                grid,
                3,
                id(4),
                Command::Stage(&proposal, &proposal.destination, staged(), PAYLOAD)
            ),
            Err(StoreError::Sqlite(_))
        ));
        assert_eq!(store.load_payload(&proposal).unwrap(), None);
        assert_eq!(
            store.load(grid).unwrap().unwrap().1.phase(),
            Phase::SourceFenced
        );
    }

    #[test]
    fn competing_writers_need_the_current_revision_and_same_cluster() {
        let lab = Lab::new();
        let (proposal, owner) = fixture();
        let grid = proposal.grid;
        let mut first = AuthorityStore::open(&lab.path(), grid.cluster).unwrap();
        let mut second = AuthorityStore::open(&lab.path(), grid.cluster).unwrap();
        first
            .apply(grid, 0, id(1), Command::Register(&owner))
            .unwrap();
        first
            .apply(grid, 1, id(2), Command::Begin(&proposal))
            .unwrap();
        assert!(matches!(
            second.apply(grid, 1, id(3), Command::Begin(&proposal)),
            Err(StoreError::StaleRevision { current: 2 })
        ));
        assert!(matches!(
            AuthorityStore::open(&lab.path(), ClusterId(id(2))),
            Err(StoreError::WrongCluster)
        ));
    }

    fn reservation_snapshot() -> ReservationSnapshot {
        ReservationSnapshot {
            schema_version: RESERVATION_SCHEMA_VERSION,
            max_reservations: 4,
            reservations: vec![ArrivalReservation {
                request_id: 9,
                gate_id: "gate-1".into(),
                principal: "player-1".into(),
                arrival: [100_000.0, 0.0, 0.0],
                radius: 100.0,
                expires_at: 120,
            }],
        }
    }

    #[test]
    fn reservation_snapshots_round_trip_and_guard_revisions() {
        let lab = Lab::new();
        let cluster = ClusterId(id(1));
        let mut store = AuthorityStore::open(&lab.path(), cluster).unwrap();
        let snapshot = reservation_snapshot();
        assert_eq!(store.save_reservations("node-a", 0, &snapshot).unwrap(), 1);
        assert_eq!(
            store.load_reservations("node-a").unwrap(),
            Some((1, snapshot.clone()))
        );
        assert_eq!(store.load_reservations("node-b").unwrap(), None);
        assert!(matches!(
            store.save_reservations("node-a", 0, &snapshot),
            Err(StoreError::StaleRevision { current: 1 })
        ));

        let mut invalid = snapshot.clone();
        invalid.schema_version = 0;
        assert!(matches!(
            store.save_reservations("node-a", 1, &invalid),
            Err(StoreError::CorruptReservationSnapshot)
        ));
        assert!(matches!(
            store.save_reservations(" ", 1, &snapshot),
            Err(StoreError::InvalidNode)
        ));
        drop(store);

        let store = AuthorityStore::open(&lab.path(), cluster).unwrap();
        assert_eq!(
            store.load_reservations("node-a").unwrap(),
            Some((1, snapshot))
        );
    }

    #[test]
    fn migrates_v1_reservation_storage_without_losing_the_cluster_binding() {
        let lab = Lab::new();
        let cluster = ClusterId(id(1));
        let key = cluster.0.get().to_be_bytes();
        {
            let connection = Connection::open(lab.path()).unwrap();
            connection
                .execute_batch(
                    "CREATE TABLE metadata (
                         singleton INTEGER PRIMARY KEY CHECK (singleton = 1),
                         cluster BLOB NOT NULL CHECK (length(cluster) = 16)
                     ) STRICT;",
                )
                .unwrap();
            connection
                .execute("INSERT INTO metadata VALUES (1, ?1)", [&key[..]])
                .unwrap();
            connection
                .pragma_update(None, "application_id", APPLICATION_ID)
                .unwrap();
            connection.pragma_update(None, "user_version", 1).unwrap();
        }

        let mut store = AuthorityStore::open(&lab.path(), cluster).unwrap();
        assert_eq!(
            store
                .save_reservations("node-a", 0, &reservation_snapshot())
                .unwrap(),
            1
        );
        assert!(matches!(
            AuthorityStore::open(&lab.path(), ClusterId(id(2))),
            Err(StoreError::WrongCluster)
        ));
    }

    fn table_rows(path: &Path) -> BTreeMap<String, Vec<String>> {
        let connection = Connection::open(path).unwrap();
        let tables: Vec<String> = connection
            .prepare("SELECT name FROM sqlite_schema WHERE type = 'table' AND name NOT LIKE 'sqlite_%' ORDER BY name")
            .unwrap()
            .query_map([], |row| row.get(0))
            .unwrap()
            .map(Result::unwrap)
            .collect();
        tables
            .into_iter()
            .map(|table| {
                let mut statement = connection
                    .prepare(&format!("SELECT * FROM \"{table}\" ORDER BY rowid"))
                    .unwrap();
                let columns = statement.column_count();
                let rows = statement
                    .query_map([], |row| {
                        let values: Vec<rusqlite::types::Value> = (0..columns)
                            .map(|index| row.get(index))
                            .collect::<Result<_, _>>()?;
                        Ok(format!("{values:?}"))
                    })
                    .unwrap()
                    .map(Result::unwrap)
                    .collect();
                (table, rows)
            })
            .collect()
    }

    /// Every older layout (v1 to v7) migrates to v8 keeping every row of
    /// every table it had (slice E item 1, extended by slice F1). Each case is built at the current
    /// version, filled, then rewound to the old layout (tables introduced
    /// later are dropped, which an older database never had).
    #[test]
    fn every_v1_to_v7_database_migrates_to_v8_keeping_every_row() {
        let introduced: &[(i32, &[&str])] = &[
            (2, &["reservation_snapshots"]),
            (3, &["cleanup_expectations"]),
            (
                4,
                &[
                    "cleanup_policy_revisions",
                    "cleanup_jobs",
                    "cleanup_runs",
                    "cleanup_subject_claims",
                ],
            ),
            (5, &["node_enrollments"]),
            (
                6,
                &[
                    "backup_schedules",
                    "backup_archives",
                    "backup_restores",
                    "cleanup_actions",
                ],
            ),
        ];
        // v7 is everything a fresh store has beyond the v1 base and the tables
        // above, so tables L5 adds to MIGRATION_V7 later are covered too.
        let v8: &[&str] = &[
            "command_mutes",
            "identities",
            "factions",
            "faction_members",
            "faction_relations",
            "registry_log",
            "chat_messages",
        ];
        // L5-09.
        let v9: &[&str] = &["kit_catalog", "kit_claims"];
        let fresh = Lab::new();
        AuthorityStore::open(&fresh.path(), ClusterId(id(1))).unwrap();
        let base = ["metadata", "authority", "requests", "staged_payloads"];
        let v7: Vec<String> = table_rows(&fresh.path())
            .into_keys()
            .filter(|table| {
                !base.contains(&table.as_str())
                    && !v8.contains(&table.as_str())
                    && !v9.contains(&table.as_str())
                    && !introduced
                        .iter()
                        .any(|(_, tables)| tables.contains(&table.as_str()))
            })
            .collect();
        for required in [
            "command_ranks",
            "command_audit",
            "node_revocations",
            "transfer_holds",
            "transfer_hold_audit",
        ] {
            assert!(
                v7.iter().any(|table| table == required),
                "{required} not in v7: {v7:?}"
            );
        }
        let v7_refs: Vec<&str> = v7.iter().map(String::as_str).collect();
        let mut introduced: Vec<(i32, &[&str])> = introduced.to_vec();
        introduced.push((7, &v7_refs));
        introduced.push((8, v8));
        introduced.push((9, v9));
        for version in 1..=7 {
            let lab = Lab::new();
            let cluster = ClusterId(id(1));
            let (proposal, owner) = fixture();
            {
                let mut store = AuthorityStore::open(&lab.path(), cluster).unwrap();
                for (index, command) in [
                    Command::Register(&owner),
                    Command::Begin(&proposal),
                    Command::Fence(&proposal, &proposal.source),
                    Command::Stage(&proposal, &proposal.destination, staged(), PAYLOAD),
                ]
                .into_iter()
                .enumerate()
                {
                    store
                        .apply(proposal.grid, index as i64, id(index as u128 + 1), command)
                        .unwrap();
                }
                if version >= 2 {
                    store
                        .save_reservations("node-a", 0, &reservation_snapshot())
                        .unwrap();
                }
                if version >= 5 {
                    store
                        .record_enrollment(&proposal.source, [7; 32], 5)
                        .unwrap();
                    store
                        .record_enrollment(&proposal.destination, [8; 32], 6)
                        .unwrap();
                }
            }
            {
                let connection = Connection::open(lab.path()).unwrap();
                for (since, tables) in &introduced {
                    if *since > version {
                        for table in tables.iter().rev() {
                            connection
                                .execute_batch(&format!("DROP TABLE {table}"))
                                .unwrap();
                        }
                    }
                }
                connection
                    .execute_batch("ALTER TABLE authority DROP COLUMN kind")
                    .unwrap();
                connection
                    .pragma_update(None, "user_version", version)
                    .unwrap();
            }
            let before = table_rows(&lab.path());
            let store = AuthorityStore::open(&lab.path(), cluster).unwrap();
            let migrated: i32 = store
                .connection
                .pragma_query_value(None, "user_version", |row| row.get(0))
                .unwrap();
            assert_eq!(migrated, SCHEMA_VERSION, "from v{version}");
            drop(store);
            let after = table_rows(&lab.path());
            for (table, rows) in &before {
                // v8 appends `kind` to every authority row; existing rows are grids.
                let rows: Vec<String> = if table == "authority" {
                    rows.iter()
                        .map(|row| format!("{}, Text(\"grid\")]", &row[..row.len() - 1]))
                        .collect()
                } else {
                    rows.clone()
                };
                let rows = &rows;
                assert_eq!(
                    after.get(table),
                    Some(rows),
                    "v{version}: table {table} changed"
                );
            }
            for (_, tables) in &introduced {
                for table in tables.iter() {
                    assert!(
                        after.contains_key(*table),
                        "v{version}: {table} missing after migration"
                    );
                    if !before.contains_key(*table) {
                        assert!(
                            after[*table].is_empty(),
                            "v{version}: new {table} not empty"
                        );
                    }
                }
            }
            // The cluster binding survives, and the store is usable.
            assert!(matches!(
                AuthorityStore::open(&lab.path(), ClusterId(id(2))),
                Err(StoreError::WrongCluster)
            ));
            let store = AuthorityStore::open(&lab.path(), cluster).unwrap();
            assert_eq!(
                store.load(proposal.grid).unwrap().unwrap().0,
                4,
                "from v{version}"
            );
        }
    }

    /// L5-09: a v8 database gains the kit tables and keeps every row; a fresh
    /// store starts at v9 with them; a database newer than this binary knows is
    /// refused (exactly how a v8 binary refuses a v9 file).
    #[test]
    fn v8_migrates_to_v9_with_the_kit_tables_and_a_newer_version_is_refused() {
        let kit_tables = |connection: &Connection| -> i64 {
            connection
                .query_row(
                    "SELECT count(*) FROM sqlite_schema WHERE type = 'table' AND name IN ('kit_catalog', 'kit_claims')",
                    [],
                    |row| row.get(0),
                )
                .unwrap()
        };
        let lab = Lab::new();
        let cluster = ClusterId(id(1));
        let (proposal, owner) = fixture();
        {
            let mut store = AuthorityStore::open(&lab.path(), cluster).unwrap();
            assert_eq!(kit_tables(&store.connection), 2);
            store
                .apply(proposal.grid, 0, id(1), Command::Register(&owner))
                .unwrap();
        }
        {
            // Rewind to a v8 layout: no kit tables.
            let connection = Connection::open(lab.path()).unwrap();
            connection
                .execute_batch("DROP TABLE kit_claims; DROP TABLE kit_catalog;")
                .unwrap();
            connection.pragma_update(None, "user_version", 8).unwrap();
        }
        {
            let store = AuthorityStore::open(&lab.path(), cluster).unwrap();
            let version: i32 = store
                .connection
                .pragma_query_value(None, "user_version", |row| row.get(0))
                .unwrap();
            assert_eq!(version, 9);
            assert_eq!(kit_tables(&store.connection), 2);
            assert_eq!(store.load(proposal.grid).unwrap().unwrap().0, 1);
        }
        // Reopening a v9 file is a no-op.
        assert!(AuthorityStore::open(&lab.path(), cluster).is_ok());
        {
            let connection = Connection::open(lab.path()).unwrap();
            connection
                .pragma_update(None, "user_version", SCHEMA_VERSION + 1)
                .unwrap();
        }
        assert!(matches!(
            AuthorityStore::open(&lab.path(), cluster),
            Err(StoreError::WrongDatabase)
        ));
    }

    #[test]
    fn migrates_v4_to_v5_and_keeps_existing_authority_rows() {
        let lab = Lab::new();
        let cluster = ClusterId(id(1));
        let (proposal, owner) = fixture();
        {
            let mut store = AuthorityStore::open(&lab.path(), cluster).unwrap();
            store
                .apply(proposal.grid, 0, id(1), Command::Register(&owner))
                .unwrap();
        }
        {
            // Rewind the file to a v4 layout: no enrollment table.
            let connection = Connection::open(lab.path()).unwrap();
            connection
                .execute_batch(
                    "DROP TABLE node_enrollments; DROP TABLE backup_archives; DROP TABLE backup_restores; DROP TABLE backup_schedules; DROP TABLE cleanup_actions;",
                )
                .unwrap();
            connection.pragma_update(None, "user_version", 4).unwrap();
        }
        let mut store = AuthorityStore::open(&lab.path(), cluster).unwrap();
        let version: i32 = store
            .connection
            .pragma_query_value(None, "user_version", |row| row.get(0))
            .unwrap();
        assert_eq!(version, SCHEMA_VERSION);
        assert_eq!(store.load(proposal.grid).unwrap().unwrap().0, 1);
        assert!(store.current_enrollments().unwrap().is_empty());
        let recorded = store
            .record_enrollment(&proposal.source, [7; 32], 5)
            .unwrap();
        assert_eq!(store.current_enrollments().unwrap(), vec![recorded]);
        assert!(matches!(
            store.record_enrollment(&proposal.source, [8; 32], 6),
            Err(StoreError::SessionAlreadyEnrolled)
        ));
    }

    /// Slice F2: a row's kind is set while it is only registered, and is
    /// locked once a transfer begins.
    #[test]
    fn kind_is_set_while_registered_and_locked_after_begin() {
        use crate::player::SubjectKind;
        let lab = Lab::new();
        let (proposal, owner) = fixture();
        let mut store = AuthorityStore::open(&lab.path(), proposal.grid.cluster).unwrap();
        assert!(matches!(
            store.set_kind(proposal.grid, SubjectKind::Player),
            Err(StoreError::MissingGrid)
        ));
        store
            .apply(proposal.grid, 0, id(1), Command::Register(&owner))
            .unwrap();
        assert_eq!(store.kind(proposal.grid).unwrap().as_deref(), Some("grid"));
        assert!(store.set_kind(proposal.grid, SubjectKind::Player).unwrap());
        assert!(!store.set_kind(proposal.grid, SubjectKind::Player).unwrap());
        assert_eq!(
            store.kind(proposal.grid).unwrap().as_deref(),
            Some("player")
        );
        store
            .apply(proposal.grid, 1, id(2), Command::Begin(&proposal))
            .unwrap();
        assert!(matches!(
            store.set_kind(proposal.grid, SubjectKind::Grid),
            Err(StoreError::KindLocked)
        ));
        // Same kind stays a no-op after the lock, and the row is unchanged.
        assert!(!store.set_kind(proposal.grid, SubjectKind::Player).unwrap());
        assert_eq!(store.load(proposal.grid).unwrap().unwrap().0, 2);
    }

    /// L1-16: a joining player gets one player row, owned by the node they
    /// joined; a retry, another node or an operator's row changes nothing.
    #[test]
    fn a_joining_player_is_registered_once_and_existing_rows_are_left_alone() {
        let lab = Lab::new();
        let (proposal, owner) = fixture();
        let grid = proposal.grid;
        let mut store = AuthorityStore::open(&lab.path(), grid.cluster).unwrap();
        let mine = Owner {
            node: NodeId::new("alpha").unwrap(),
            epoch: OwnerEpoch(1),
        };
        let theirs = Owner {
            node: NodeId::new("beta").unwrap(),
            epoch: OwnerEpoch(1),
        };
        assert_eq!(
            store.register_player(grid, &mine, id(40)).unwrap(),
            PlayerRegistration::Registered {
                owner: "alpha".into()
            }
        );
        assert_eq!(store.kind(grid).unwrap().as_deref(), Some("player"));
        // The same call again (a 504 retry with the same bytes), and another
        // node seeing the same player: nothing changes.
        let existing = PlayerRegistration::Existing {
            owner: "alpha".into(),
            kind: "player".into(),
            revision: 1,
            phase: "SourceOwns".into(),
        };
        assert_eq!(
            store.register_player(grid, &mine, id(40)).unwrap(),
            existing
        );
        assert_eq!(
            store.register_player(grid, &theirs, id(40)).unwrap(),
            existing
        );
        assert_eq!(store.load(grid).unwrap().unwrap().1.owner(), &mine);

        // A crash between the register and the kind leaves a bare row of
        // ours at revision 1: the next call finishes it.
        let other = GridKey {
            cluster: grid.cluster,
            logical_id: heimdall_authority::LogicalGridId(id(77)),
        };
        store
            .apply(other, 0, id(41), Command::Register(&mine))
            .unwrap();
        assert_eq!(
            store.register_player(other, &mine, id(41)).unwrap(),
            PlayerRegistration::Registered {
                owner: "alpha".into()
            }
        );
        assert_eq!(store.kind(other).unwrap().as_deref(), Some("player"));

        // An operator's row (another owner, or a row past revision 1) is
        // reported as it is, never rewritten.
        let operator = GridKey {
            cluster: grid.cluster,
            logical_id: heimdall_authority::LogicalGridId(id(78)),
        };
        store
            .apply(operator, 0, id(42), Command::Register(&owner))
            .unwrap();
        assert_eq!(
            store.register_player(operator, &mine, id(43)).unwrap(),
            PlayerRegistration::Existing {
                owner: owner.node.as_str().into(),
                kind: "grid".into(),
                revision: 1,
                phase: "SourceOwns".into(),
            }
        );
        assert_eq!(store.kind(operator).unwrap().as_deref(), Some("grid"));
    }

    /// An enroll retry after a lost response re-issues the newest, unrevoked
    /// enrollment of the node with a new credential; nothing else qualifies.
    #[test]
    fn reissue_replaces_only_the_newest_unrevoked_credential() {
        let lab = Lab::new();
        let cluster = ClusterId(id(1));
        let (proposal, _) = fixture();
        let mut store = AuthorityStore::open(&lab.path(), cluster).unwrap();
        let first = store
            .record_enrollment(&proposal.source, [7; 32], 5)
            .unwrap();
        let reissued = store.reissue_enrollment(&proposal.source, [9; 32]).unwrap();
        assert_eq!(reissued.sequence, first.sequence);
        assert_eq!(reissued.enrolled_at_unix_ms, 5);
        assert_eq!(reissued.credential_sha256, [9; 32]);
        assert_eq!(store.current_enrollments().unwrap(), vec![reissued]);
        // A credential already in use anywhere is refused.
        store
            .record_enrollment(&proposal.destination, [3; 32], 6)
            .unwrap();
        assert!(matches!(
            store.reissue_enrollment(&proposal.source, [3; 32]),
            Err(StoreError::CredentialConflict)
        ));
        // A different world is not the same enrollment.
        let mut other_world = proposal.source.clone();
        other_world.world = WorldId(id(99));
        assert!(matches!(
            store.reissue_enrollment(&other_world, [10; 32]),
            Err(StoreError::SessionAlreadyEnrolled)
        ));
        // A superseded session never comes back.
        let mut next = proposal.source.clone();
        next.id = SessionId(id(0x77));
        store.record_enrollment(&next, [11; 32], 7).unwrap();
        assert!(matches!(
            store.reissue_enrollment(&proposal.source, [12; 32]),
            Err(StoreError::SessionAlreadyEnrolled)
        ));
        // Nor does a revoked one.
        store.revoke_session(&next.node, next.id, 8).unwrap();
        assert!(matches!(
            store.reissue_enrollment(&next, [13; 32]),
            Err(StoreError::SessionAlreadyEnrolled)
        ));
        // An unknown session has nothing to re-issue.
        let mut unknown = proposal.destination.clone();
        unknown.id = SessionId(id(0x78));
        assert!(matches!(
            store.reissue_enrollment(&unknown, [14; 32]),
            Err(StoreError::SessionAlreadyEnrolled)
        ));
    }

    #[test]
    fn activation_commit_survives_a_separate_process_exit() {
        let (proposal, owner) = fixture();
        let grid = proposal.grid;
        const PATH_ENV: &str = "HEIMDALL_AUTHORITY_TEST_CHILD_DB";
        const COMMIT_ENV: &str = "HEIMDALL_AUTHORITY_TEST_CHILD_COMMIT";
        if let Some(path) = std::env::var_os(PATH_ENV) {
            let mut store = AuthorityStore::open(Path::new(&path), grid.cluster).unwrap();
            if std::env::var_os(COMMIT_ENV).is_some() {
                let decision = store
                    .apply(
                        grid,
                        5,
                        id(6),
                        Command::StartActivation(&proposal, &proposal.destination),
                    )
                    .unwrap();
                assert!(decision.new_activation);
                // Exit without dropping the live connection or acknowledging the request.
                std::process::exit(42);
            }
            std::process::exit(41);
        }

        let lab = Lab::new();
        let path = lab.path();
        let mut store = AuthorityStore::open(&path, grid.cluster).unwrap();
        let staged = staged();
        for (index, command) in [
            Command::Register(&owner),
            Command::Begin(&proposal),
            Command::Fence(&proposal, &proposal.source),
            Command::Stage(&proposal, &proposal.destination, staged, PAYLOAD),
            Command::Grant(&proposal),
        ]
        .into_iter()
        .enumerate()
        {
            store
                .apply(grid, index as i64, id(index as u128 + 1), command)
                .unwrap();
        }
        drop(store);

        for (commit, exit_code, revision, phase) in [
            (false, 41, 5, Phase::DestinationGranted),
            (true, 42, 6, Phase::ActivationStarted),
        ] {
            let mut child = std::process::Command::new(std::env::current_exe().unwrap());
            child.args([
                "--exact",
                "authority_store::tests::activation_commit_survives_a_separate_process_exit",
            ]);
            child.env(PATH_ENV, &path).env_remove(COMMIT_ENV);
            if commit {
                child.env(COMMIT_ENV, "1");
            }
            let output = child.output().unwrap();
            assert_eq!(
                output.status.code(),
                Some(exit_code),
                "{}",
                String::from_utf8_lossy(&output.stderr)
            );
            let store = AuthorityStore::open(&path, grid.cluster).unwrap();
            let (found, state) = store.load(grid).unwrap().unwrap();
            assert_eq!(found, revision);
            assert_eq!(state.phase(), phase);
            assert_eq!(state.writer(), None);
        }
        let mut reopened = AuthorityStore::open(&path, grid.cluster).unwrap();
        let outcome = reopened
            .apply(
                grid,
                5,
                id(6),
                Command::StartActivation(&proposal, &proposal.destination),
            )
            .unwrap();
        assert_eq!(
            outcome,
            Decision {
                revision: 6,
                replayed_request: true,
                new_activation: false
            }
        );
    }

    #[test]
    fn failed_activation_transaction_preserves_grant_epoch_and_permission() {
        let lab = Lab::new();
        let (proposal, owner) = fixture();
        let grid = proposal.grid;
        let mut store = AuthorityStore::open(&lab.path(), grid.cluster).unwrap();
        let staged = staged();
        for (index, command) in [
            Command::Register(&owner),
            Command::Begin(&proposal),
            Command::Fence(&proposal, &proposal.source),
            Command::Stage(&proposal, &proposal.destination, staged, PAYLOAD),
            Command::Grant(&proposal),
        ]
        .into_iter()
        .enumerate()
        {
            let outcome = store
                .apply(grid, index as i64, id(index as u128 + 1), command)
                .unwrap();
            assert_eq!(outcome.revision, index as i64 + 1);
        }

        let (grant_revision, grant_state) = store.load(grid).unwrap().unwrap();
        assert_eq!(grant_revision, 5);
        assert_eq!(grant_state.phase(), Phase::DestinationGranted);
        assert_eq!(grant_state.owner().node, proposal.destination.node);
        assert_eq!(grant_state.owner().epoch, OwnerEpoch(4));
        assert_eq!(grant_state.writer(), None);

        store
            .connection
            .execute_batch(
                "CREATE TRIGGER fail_activation_ack BEFORE INSERT ON requests
             BEGIN SELECT RAISE(ABORT, 'test forced activation acknowledgment failure'); END;",
            )
            .unwrap();
        assert!(matches!(
            store.apply(
                grid,
                5,
                id(6),
                Command::StartActivation(&proposal, &proposal.destination)
            ),
            Err(StoreError::Sqlite(_))
        ));
        drop(store);

        let mut store = AuthorityStore::open(&lab.path(), grid.cluster).unwrap();
        let (revision, state) = store.load(grid).unwrap().unwrap();
        assert_eq!(revision, 5);
        assert_eq!(state.phase(), Phase::DestinationGranted);
        assert_eq!(state.owner().node, proposal.destination.node);
        assert_eq!(state.owner().epoch, OwnerEpoch(4));
        assert_eq!(state.writer(), None);
        let request_key = id(6).get().to_be_bytes();
        let request_count: i64 = store
            .connection
            .query_row(
                "SELECT count(*) FROM requests WHERE id = ?1",
                [&request_key[..]],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(request_count, 0);
        assert_eq!(
            store.load_payload(&proposal).unwrap().as_deref(),
            Some(PAYLOAD)
        );

        store
            .connection
            .execute_batch("DROP TRIGGER fail_activation_ack")
            .unwrap();
        let retry = store
            .apply(
                grid,
                5,
                id(6),
                Command::StartActivation(&proposal, &proposal.destination),
            )
            .unwrap();
        assert_eq!(
            retry,
            Decision {
                revision: 6,
                replayed_request: false,
                new_activation: true
            }
        );
        let (revision, state) = store.load(grid).unwrap().unwrap();
        assert_eq!(revision, 6);
        assert_eq!(state.phase(), Phase::ActivationStarted);
        assert_eq!(state.owner().epoch, OwnerEpoch(4));
        assert_eq!(state.writer(), None);
    }
}
