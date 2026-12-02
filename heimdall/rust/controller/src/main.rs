use axum::body::Bytes;
use axum::extract::{DefaultBodyLimit, Path, Query, Request, State};
use axum::http::{HeaderMap, StatusCode, Uri, header};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use heimdall_authority::{ClusterId, GridKey, LogicalGridId, NodeId, Session, SessionId, WorldId};
use heimdall_controller::atlas::{AtlasLobby, AtlasSnapshot, AtlasSun};
use heimdall_controller::bridge::{
    self, AuthorizedWrite, Gate, MIN_OPERATOR_TOKEN_LEN, Principal, Refusal, WriteRequest,
};
use heimdall_controller::cleanup::CleanupPolicy;
use heimdall_controller::cleanup_jobs::{CLEANUP_HISTORY_LIMIT, CleanupJobSet};
use heimdall_controller::cleanup_observation::CleanupObservation;
use heimdall_controller::{
    AuthorityStore, HoldAction, HoldSide, HoldView, NodeEnrollment, StoreError,
};
use heimdall_sector::{CompiledMap, Shape, compile_json};
use serde::Deserialize;
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::ffi::OsString;
use std::net::SocketAddr;
use std::num::NonZeroU128;
use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tokio::net::TcpListener;
use tokio::sync::{Semaphore, mpsc, oneshot};

const QUEUE_CAPACITY: usize = 32;
/// Store deadlines, measured from when the request is queued. Health stays
/// short so a probe fails fast. Under heavy disk I/O (Keen saves, backups, an
/// archive move) a commit's fsync can take seconds, so other reads get 15 s
/// and writes 30 s: a queued write is applied even after its caller has gone,
/// and the caller's retry with the same request ID replays it, so waiting
/// longer never changes an outcome.
const HEALTH_LIMIT: Duration = Duration::from_secs(3);
const READ_LIMIT: Duration = Duration::from_secs(15);
const WRITE_LIMIT: Duration = Duration::from_secs(30);
/// Largest cleanup observation the preview route will read (bytes).
const OBSERVATION_LIMIT: u64 = 16 * 1024 * 1024;
/// Largest cleanup policy the preview route will read (bytes).
const POLICY_LIMIT: u64 = 256 * 1024;
/// Previews evaluated at the same time on the blocking pool.
const PREVIEW_CONCURRENCY: usize = 2;
/// Body cap for transfer commands: a 4 MiB payload as hex plus the envelope.
const COMMAND_BODY_LIMIT: usize = 9 * 1024 * 1024;
/// Body cap for an enrollment request.
const ENROLL_BODY_LIMIT: usize = 4 * 1024;
const USAGE: &str = "usage: heimdall-controller serve <loopback-address:port> <database-path> <cluster-id-hex> [--sector-plan <path> --sector-revision <n>] [--atlas-lobby <path>] [--atlas-sun <path>] [--lobby-sun <path>] [--cleanup-observation <path> --cleanup-policy <path>] [--cleanup-jobs <path>] [--operator-token-file <path>] [--allow-host <host:port>]... [--allow-origin <origin>]... [--player-transfer]\n       heimdall-controller tick <database-path> <cluster-id-hex> <cleanup-jobs-path> <cleanup-observation-path> [--now <unix-ms>] [--history <n>]";

#[derive(Clone)]
struct Service {
    pending: mpsc::Sender<Read>,
    cluster: String,
    sector: Option<Arc<CompiledMap>>,
    cleanup: Option<CleanupSource>,
    atlas_context: AtlasContext,
    previews: Arc<Semaphore>,
    health: Arc<HealthCache>,
    gate: Arc<Gate>,
    player_transfer: bool,
    /// Slice F3: auto-grant policy and the per-entity boundary trackers.
    /// Memory only; a restart falls back to operator grants (fail closed).
    policy: Arc<std::sync::Mutex<heimdall_controller::auto_grant::Policy>>,
    trackers: Arc<std::sync::Mutex<TrackerBook>>,
}

/// Boundary trackers keyed by (node, entity), bounded.
#[derive(Default)]
struct TrackerBook {
    trackers: std::collections::HashMap<(String, i64), heimdall_sector::EntryTracker>,
}

const MAX_TRACKERS: usize = 8192;
const MAX_TRAVEL_SAMPLES: usize = 256;

struct AutoGrantRequest {
    logical_id: LogicalGridId,
    caller: heimdall_authority::Session,
    current: Option<u128>,
    policy: Arc<std::sync::Mutex<heimdall_controller::auto_grant::Policy>>,
    map: Option<Arc<CompiledMap>>,
    now: u64,
}

#[derive(Clone, Default)]
struct AtlasContext {
    lobby: Option<AtlasLobby>,
    sun: Option<PathBuf>,
    lobby_sun: Option<PathBuf>,
}

#[derive(Clone)]
struct CleanupSource {
    observation: PathBuf,
    policy: PathBuf,
}

#[derive(Deserialize)]
struct PreviewQuery {
    at: Option<u64>,
}

enum StoreQuery {
    Health,
    Grid(LogicalGridId, Principal),
    Activation(LogicalGridId, Principal),
    Offer(LogicalGridId, Principal),
    Reservations(String, Principal),
    /// L1-14a: the transfers still arriving at a node (node sessions only).
    Arrivals(String, Principal),
    CleanupJobs {
        now_unix_ms: u64,
        history: usize,
    },
    Apply(Box<AuthorizedWrite>),
    /// (session, credential hash, now, may re-issue an unbound session)
    Enroll(Box<(Session, [u8; 32], u64, bool)>),
    Revoke(Box<(NodeId, SessionId, u64)>),
    ReportHold(Box<HoldReport>),
    GridHolds(LogicalGridId, Principal),
    Holds(Option<String>),
    HoldDetail(i64),
    ResolveHold(Box<(i64, HoldAction, Option<String>, i64, u64)>),
    SetKind(LogicalGridId, heimdall_controller::player::SubjectKind),
    /// A row's kind, for the F2 gate on transfer commands (no principal
    /// check: the answer only decides whether to refuse).
    Kind(LogicalGridId),
    /// F3: the destination asks for its staged attempt to be granted by policy.
    AutoGrant(Box<AutoGrantRequest>),
    /// L1-16: the calling node's joining players (deduplicated Steam IDs).
    RegisterPlayers(Box<(NodeId, Vec<u64>)>),
}

struct HoldReport {
    logical_id: LogicalGridId,
    proposal: heimdall_authority::Proposal,
    side: HoldSide,
    reason: String,
    detail: String,
    reporter: Session,
    now: u64,
}

type Reply = Result<Value, (StatusCode, Value)>;

fn plain(status: StatusCode) -> (StatusCode, Value) {
    (status, json!({"error": status.as_u16()}))
}

fn coded(status: StatusCode, code: &str) -> (StatusCode, Value) {
    (status, json!({ "error": code }))
}

fn refused(refusal: Refusal) -> (StatusCode, Value) {
    let status = StatusCode::from_u16(refusal.status).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR);
    coded(status, refusal.code)
}

struct Read {
    query: StoreQuery,
    reply: oneshot::Sender<Reply>,
}

impl Service {
    async fn query(&self, query: StoreQuery) -> Reply {
        let limit = query.limit();
        let (reply, result) = oneshot::channel();
        self.pending
            .try_send(Read { query, reply })
            .map_err(|_| plain(StatusCode::SERVICE_UNAVAILABLE))?;
        // A timed-out write may still commit. The caller retries with the same
        // request ID and receives the recorded decision as a replay.
        tokio::time::timeout(limit, result)
            .await
            .map_err(|_| plain(StatusCode::GATEWAY_TIMEOUT))?
            .map_err(|_| plain(StatusCode::SERVICE_UNAVAILABLE))?
    }
}

impl StoreQuery {
    fn is_write(&self) -> bool {
        matches!(
            self,
            StoreQuery::Apply(_)
                | StoreQuery::Enroll(_)
                | StoreQuery::Revoke(_)
                | StoreQuery::ReportHold(_)
                | StoreQuery::ResolveHold(_)
                | StoreQuery::SetKind(..)
                | StoreQuery::AutoGrant(_)
                | StoreQuery::RegisterPlayers(_)
        )
    }

    fn limit(&self) -> Duration {
        match self {
            StoreQuery::Health => HEALTH_LIMIT,
            query if query.is_write() => WRITE_LIMIT,
            _ => READ_LIMIT,
        }
    }
}

fn read_loop(mut store: AuthorityStore, cluster: ClusterId, mut pending: mpsc::Receiver<Read>) {
    while let Some(read) = pending.blocking_recv() {
        // A write is applied even if its caller has gone: the retry with the
        // same request ID must find the recorded decision.
        if read.reply.is_closed() && !read.query.is_write() {
            continue;
        }
        let result = match read.query {
            StoreQuery::Health => store.check_database()
                .map(|()| json!({"status": "ok", "authority_database": "ready", "runtime": "rust", "game_writes_enabled": false}))
                .map_err(|_| plain(StatusCode::SERVICE_UNAVAILABLE)),
            StoreQuery::Grid(logical_id, principal) => store.load(GridKey { cluster, logical_id })
                .map_err(|_| plain(StatusCode::INTERNAL_SERVER_ERROR))
                .and_then(|row| {
                    let (revision, authority) = row.ok_or(plain(StatusCode::NOT_FOUND))?;
                    if !bridge::may_read_authority(&principal, &authority.owner().node, authority.proposal()) {
                        return Err(refused(Refusal::FORBIDDEN));
                    }
                    let mut view = json!({
                        "cluster_id": format!("{:032x}", cluster.0),
                        "logical_grid_id": format!("{:032x}", logical_id.0),
                        "revision": revision.to_string(),
                        "phase": authority.phase(),
                        "owner_node": authority.owner().node.as_str(),
                        "owner_epoch": authority.owner().epoch.0.to_string(),
                        "hold": authority.hold(),
                        "kind": store.kind(GridKey { cluster, logical_id }).ok().flatten().unwrap_or_else(|| "grid".into()),
                    });
                    // The source removes its copy only after the destination
                    // saved; its retire must carry the checkpoint the store
                    // derived from committed state. Only the operator and the
                    // proposal's source node see it.
                    if let (Some(proposal), Some(expectation)) =
                        (authority.proposal(), authority.cleanup_expectation())
                    {
                        let source_node = match &principal {
                            Principal::Operator => true,
                            Principal::Node(session) => session.node == proposal.source.node,
                        };
                        if source_node {
                            view["cleanupCheckpointSha256"] =
                                json!(expectation.checkpoint_digest.iter().map(|byte| format!("{byte:02x}")).collect::<String>());
                        }
                    }
                    Ok(view)
                }),
            StoreQuery::Offer(logical_id, principal) => {
                // Only the committed destination session (or the operator)
                // receives the bytes; everyone else learns nothing.
                let grid = GridKey { cluster, logical_id };
                match store.load_offer(grid) {
                    Err(_) => Err(plain(StatusCode::INTERNAL_SERVER_ERROR)),
                    Ok(None) => Err(plain(StatusCode::NOT_FOUND)),
                    Ok(Some((_, authority, _)))
                        if !bridge::may_read_activation(&principal, authority.proposal())
                            && !successor_reads(&store, grid, &principal) =>
                    {
                        Err(refused(Refusal::FORBIDDEN))
                    }
                    Ok(Some((revision, authority, payload))) => {
                        match (authority.proposal(), authority.staged_grid()) {
                            (Some(proposal), Some(staged)) => {
                                let phase = serde_json::to_value(authority.phase())
                                    .ok()
                                    .and_then(|value| value.as_str().map(str::to_owned))
                                    .unwrap_or_default();
                                let mut offer = heimdall_controller::bridge_wire::offer_to_wire(
                                    revision, &phase, proposal, &staged, &payload,
                                );
                                // L1-19: a re-granted later session is told it acts
                                // for the proposal's destination session.
                                if let Principal::Node(session) = &principal
                                    && proposal.destination != *session
                                {
                                    offer["successorSession"] =
                                        json!(format!("{:032x}", session.id.0.get()));
                                }
                                Ok(offer)
                            }
                            _ => Err(plain(StatusCode::NOT_FOUND)),
                        }
                    }
                }
            }
            StoreQuery::Activation(logical_id, principal) => {
                let grid = GridKey { cluster, logical_id };
                match store.load(grid) {
                    Err(_) => Err(plain(StatusCode::INTERNAL_SERVER_ERROR)),
                    Ok(None) => Err(plain(StatusCode::NOT_FOUND)),
                    Ok(Some((_, authority)))
                        if !bridge::may_read_activation(&principal, authority.proposal())
                            && !successor_reads(&store, grid, &principal) =>
                    {
                        Err(refused(Refusal::FORBIDDEN))
                    }
                    Ok(Some((_, authority))) => match store.activation_grant(grid) {
                        Err(_) => Err(plain(StatusCode::INTERNAL_SERVER_ERROR)),
                        Ok(None) => Err(plain(StatusCode::NOT_FOUND)),
                        Ok(Some(grant)) => {
                            let mut grant = json!(grant);
                            // L1-19: a re-granted later session reads the grant
                            // too, and is told it acts for the proposal's session.
                            if let Principal::Node(session) = &principal
                                && authority.proposal().is_some_and(|proposal| proposal.destination != *session)
                            {
                                grant["successorSession"] = json!(format!("{:032x}", session.id.0.get()));
                            }
                            Ok(grant)
                        }
                    },
                }
            }
            StoreQuery::Reservations(node, principal) => {
                let allowed = match &principal {
                    Principal::Operator => true,
                    Principal::Node(session) => session.node.as_str() == node,
                };
                if allowed {
                    match store.load_reservations(&node) {
                        Err(StoreError::InvalidNode) => Err(plain(StatusCode::BAD_REQUEST)),
                        Err(_) => Err(plain(StatusCode::INTERNAL_SERVER_ERROR)),
                        Ok(None) => Err(plain(StatusCode::NOT_FOUND)),
                        Ok(Some((revision, snapshot))) => Ok(json!({
                            "node": node,
                            "revision": revision.to_string(),
                            "snapshot": snapshot,
                        })),
                    }
                } else {
                    Err(refused(Refusal::FORBIDDEN))
                }
            }
            StoreQuery::Arrivals(node, principal) => match &principal {
                // Node-auth only: the listing tells a node what to receive.
                Principal::Operator => Err(coded(StatusCode::FORBIDDEN, "node-only")),
                Principal::Node(session) if session.node.as_str() != node => {
                    // A node asking for another node's arrivals is refused and
                    // audited (stdout, never a panic if it is closed).
                    use std::io::Write as _;
                    let _ = writeln!(
                        std::io::stdout().lock(),
                        "event=arrivals-forbidden caller={} asked={}",
                        session.node.as_str(),
                        // L9-01: no control characters (a `%0A` in the path
                        // would forge a second log line).
                        node.chars()
                            .take(64)
                            .map(|c| if c.is_control() { '?' } else { c })
                            .collect::<String>()
                    );
                    Err(refused(Refusal::FORBIDDEN))
                }
                Principal::Node(session) => store
                    .arrivals(&session.node, ARRIVALS_LIMIT)
                    .map_err(|_| plain(StatusCode::INTERNAL_SERVER_ERROR))
                    .map(|arrivals| {
                        let rows: Vec<Value> = arrivals
                            .iter()
                            .map(|arrival| {
                                json!({
                                    "logicalGrid": format!("{:032x}", arrival.proposal.grid.logical_id.0.get()),
                                    "revision": arrival.revision.to_string(),
                                    "phase": arrival.phase,
                                    "hold": arrival.hold,
                                    "kind": arrival.kind,
                                    "proposal": heimdall_controller::bridge_wire::proposal_to_wire(&arrival.proposal),
                                })
                            })
                            .collect();
                        json!({
                            "schema": ARRIVALS_SCHEMA,
                            "node": session.node.as_str(),
                            "truncated": rows.len() >= ARRIVALS_LIMIT,
                            "arrivals": rows,
                        })
                    }),
            },
            StoreQuery::CleanupJobs {
                now_unix_ms,
                history,
            } => store
                .cleanup_job_contract(now_unix_ms, history)
                .map(|contract| json!(contract))
                .map_err(|_| plain(StatusCode::INTERNAL_SERVER_ERROR)),
            // L1-19: activate or hold from a later session of the destination
            // node is allowed only after its revoked predecessor was re-granted.
            StoreQuery::Apply(write)
                if write.destination_successor().is_some_and(|session| {
                    !store.acts_as_destination(write.grid, session).unwrap_or(false)
                }) =>
            {
                Err(refused(Refusal::STALE_SESSION))
            }
            StoreQuery::Apply(write) => store
                .apply(
                    write.grid,
                    write.expected_revision,
                    write.request,
                    write.store_command(),
                )
                .map(|decision| {
                    json!({
                        "revision": decision.revision.to_string(),
                        "replayedRequest": decision.replayed_request,
                        "newActivation": decision.new_activation,
                    })
                })
                .map_err(store_refusal),
            StoreQuery::Revoke(revoke) => {
                let (node, session, now) = *revoke;
                store
                    .revoke_session(&node, session, now)
                    .map(|revoked| {
                        json!({
                            "schema": "heimdall.revocation.v1",
                            "node": node.as_str(),
                            "session": format!("{:032x}", session.0),
                            "sequence": revoked.sequence.to_string(),
                            "revokedAtUnixMs": revoked.revoked_at_unix_ms.to_string(),
                            "already": revoked.already,
                            // L1-19: destination-session-revoked holds opened, and re-granted.
                            "held": revoked.held,
                            "regranted": revoked.regranted,
                            // Attempts never granted to this session: abandoned.
                            "abandoned": revoked.abandoned,
                        })
                    })
                    .map_err(store_refusal)
            }
            StoreQuery::ReportHold(report) => {
                let report = *report;
                store
                    .report_hold(
                        GridKey { cluster, logical_id: report.logical_id },
                        &report.proposal,
                        report.side,
                        &report.reason,
                        &report.detail,
                        &report.reporter,
                        report.now,
                    )
                    .map(|(hold, existing)| json!({"hold": hold, "existing": existing}))
                    .map_err(store_refusal)
            }
            StoreQuery::GridHolds(logical_id, principal) => {
                let grid = GridKey { cluster, logical_id };
                match store.load(grid) {
                    Err(_) => Err(plain(StatusCode::INTERNAL_SERVER_ERROR)),
                    Ok(None) => Err(plain(StatusCode::NOT_FOUND)),
                    Ok(Some((_, authority)))
                        if !bridge::may_read_authority(&principal, &authority.owner().node, authority.proposal()) =>
                    {
                        Err(refused(Refusal::FORBIDDEN))
                    }
                    Ok(Some(_)) => store
                        .holds_for_grid(grid)
                        .map(|holds| json!({"schema": "heimdall.transfer-holds.v1", "holds": holds}))
                        .map_err(store_refusal),
                }
            }
            StoreQuery::Holds(status) => store
                .holds(status.as_deref(), 500)
                .map(|holds| {
                    let rows: Vec<Value> = holds
                        .into_iter()
                        .map(|hold| hold_with_authority(&store, cluster, hold))
                        .collect();
                    json!({"schema": "heimdall.transfer-holds.v1", "holds": rows})
                })
                .map_err(store_refusal),
            StoreQuery::HoldDetail(id) => match store.hold(id) {
                Err(error) => Err(store_refusal(error)),
                Ok(None) => Err(coded(StatusCode::NOT_FOUND, "hold-not-found")),
                Ok(Some(hold)) => store
                    .hold_audit(id)
                    .map(|audit| {
                        json!({
                            "schema": "heimdall.transfer-hold.v1",
                            "hold": hold_with_authority(&store, cluster, hold),
                            "audit": audit,
                        })
                    })
                    .map_err(store_refusal),
            },
            StoreQuery::ResolveHold(resolve) => {
                let (id, action, note, expected, now) = *resolve;
                store
                    .resolve_hold(id, action, note.as_deref(), expected, now)
                    .map(|(hold, revision)| {
                        json!({
                            "schema": "heimdall.transfer-hold.v1",
                            "hold": hold,
                            "revision": revision.to_string(),
                        })
                    })
                    .map_err(store_refusal)
            }
            StoreQuery::SetKind(logical_id, kind) => store
                .set_kind(GridKey { cluster, logical_id }, kind)
                .map(|changed| {
                    json!({
                        "schema": "heimdall.authority-kind.v1",
                        "logical_grid_id": format!("{:032x}", logical_id.0),
                        "kind": kind.as_str(),
                        "changed": changed,
                    })
                })
                .map_err(store_refusal),
            StoreQuery::AutoGrant(request) => auto_grant_in_store(&mut store, cluster, *request),
            StoreQuery::RegisterPlayers(request) => register_players_in_store(&mut store, cluster, *request),
            StoreQuery::Kind(logical_id) => store
                .kind(GridKey { cluster, logical_id })
                .map(|kind| json!({ "kind": kind }))
                .map_err(|_| plain(StatusCode::INTERNAL_SERVER_ERROR)),
            StoreQuery::Enroll(enrollment) => {
                let (session, credential, now, may_reissue) = *enrollment;
                let recorded = match store.record_enrollment(&session, credential, now) {
                    Err(StoreError::SessionAlreadyEnrolled) if may_reissue => store
                        .reissue_enrollment(&session, credential)
                        .map(|recorded| (recorded, true)),
                    other => other.map(|recorded| (recorded, false)),
                };
                recorded
                    .map_err(store_refusal)
                    .map(|(recorded, reissued)| {
                        // L1-19: a restarted destination takes over the attempts
                        // its revoked session left before DestinationSaved. The
                        // enrollment stands even if this fails; the operator can
                        // still retry the hold.
                        let regranted = store
                            .regrant_destinations(&session.node, now)
                            .unwrap_or_default();
                        json!({
                            "sequence": recorded.sequence,
                            "enrolledAtUnixMs": recorded.enrolled_at_unix_ms,
                            "reissued": reissued,
                            "regranted": regranted,
                        })
                    })
            }
        };
        let _ = read.reply.send(result);
    }
}

/// Map a store refusal to a status and a stable code. Internal errors carry no
/// detail in the response body.
fn store_refusal(error: StoreError) -> (StatusCode, Value) {
    match error {
        StoreError::StaleRevision { current } => (
            StatusCode::CONFLICT,
            json!({"error": "stale-revision", "current": current.to_string()}),
        ),
        StoreError::Transition(transition) => (
            StatusCode::CONFLICT,
            json!({"error": "transition-refused", "reason": transition_code(&transition)}),
        ),
        StoreError::RequestConflict => coded(StatusCode::CONFLICT, "request-conflict"),
        StoreError::AlreadyRegistered => coded(StatusCode::CONFLICT, "already-registered"),
        StoreError::MissingGrid => coded(StatusCode::NOT_FOUND, "unknown-grid"),
        StoreError::KindLocked => coded(StatusCode::CONFLICT, "kind-locked"),
        StoreError::InvalidRevision => coded(StatusCode::BAD_REQUEST, "invalid-revision"),
        StoreError::WrongCluster => coded(StatusCode::BAD_REQUEST, "wrong-cluster"),
        StoreError::CommandTooLarge => coded(StatusCode::PAYLOAD_TOO_LARGE, "command-too-large"),
        StoreError::PayloadSize => coded(StatusCode::PAYLOAD_TOO_LARGE, "payload-size"),
        StoreError::PayloadDigest => coded(StatusCode::UNPROCESSABLE_ENTITY, "payload-digest"),
        StoreError::StagingFull => coded(StatusCode::INSUFFICIENT_STORAGE, "staging-full"),
        StoreError::MissingPayload => coded(StatusCode::CONFLICT, "payload-missing"),
        StoreError::MissingCleanupExpectation => {
            coded(StatusCode::CONFLICT, "cleanup-expectation-missing")
        }
        StoreError::SessionAlreadyEnrolled => {
            coded(StatusCode::CONFLICT, "session-already-enrolled")
        }
        StoreError::SuccessionUnproven => coded(StatusCode::CONFLICT, "succession-unproven"),
        StoreError::NoSuccessorSession => coded(StatusCode::CONFLICT, "no-successor-session"),
        StoreError::SessionNotEnrolled => coded(StatusCode::NOT_FOUND, "session-not-enrolled"),
        StoreError::HoldNotFound => coded(StatusCode::NOT_FOUND, "hold-not-found"),
        StoreError::HoldResolved => coded(StatusCode::CONFLICT, "hold-already-resolved"),
        StoreError::HoldReason => coded(StatusCode::BAD_REQUEST, "invalid-hold"),
        StoreError::HoldStale => coded(StatusCode::CONFLICT, "hold-attempt-superseded"),
        StoreError::HoldProposalMismatch => coded(StatusCode::CONFLICT, "proposal-mismatch"),
        StoreError::AbandonAfterGrant => coded(StatusCode::CONFLICT, "abandon-after-grant"),
        StoreError::CleanupExpectationConflict => {
            coded(StatusCode::CONFLICT, "cleanup-expectation-conflict")
        }
        _ => coded(StatusCode::INTERNAL_SERVER_ERROR, "internal"),
    }
}

/// L5-07 INFO: a stable, documented code for each transition refusal
/// (never Rust Debug text, which can change with a refactor).
fn transition_code(error: &heimdall_authority::TransitionError) -> &'static str {
    use heimdall_authority::TransitionError as E;
    match error {
        E::ScopeMismatch => "scope-mismatch",
        E::UnexpectedOwner => "unexpected-owner",
        E::UnexpectedEpoch => "unexpected-epoch",
        E::AttemptInProgress => "attempt-in-progress",
        E::WrongPhase => "wrong-phase",
        E::EpochExhausted => "epoch-exhausted",
        E::Held => "held",
        E::EvidenceConflict => "evidence-conflict",
    }
}

fn header_text(headers: &HeaderMap, name: header::HeaderName) -> Option<&str> {
    headers.get(name).and_then(|value| value.to_str().ok())
}

fn authenticate(service: &Service, headers: &HeaderMap) -> Result<Principal, Refusal> {
    service
        .gate
        .authenticate(header_text(headers, header::AUTHORIZATION))
}

fn unauthenticated(refusal: Refusal) -> Response {
    let mut response = json_response(Err(refused(refusal)));
    response.headers_mut().insert(
        header::WWW_AUTHENTICATE,
        header::HeaderValue::from_static("Bearer"),
    );
    response
}

/// Host and Origin checks for every route. They add to authentication and
/// never replace it.
async fn host_and_origin(State(gate): State<Arc<Gate>>, request: Request, next: Next) -> Response {
    let headers = request.headers();
    if let Err(refusal) = gate
        .check_host(header_text(headers, header::HOST))
        .and_then(|()| gate.check_origin(header_text(headers, header::ORIGIN)))
    {
        return json_response(Err(refused(refusal)));
    }
    next.run(request).await
}

/// L5-07 #1: connection and request limits.
/// Connections served at once; beyond it a new connection is closed at once.
const MAX_CONNECTIONS: usize = 64;
/// A client must finish a request's headers within this time, counted from
/// when the connection starts waiting for the request (so an idle
/// keep-alive connection is closed after it too).
const HEADER_READ_TIMEOUT: Duration = Duration::from_secs(10);
/// A request body must arrive within this time once its headers did.
const BODY_READ_TIMEOUT: Duration = Duration::from_secs(30);
/// No route takes a body larger than this (the backup plan, 16 MiB); routes
/// keep their own, smaller caps.
const MAX_ANY_BODY: usize = 16 * 1024 * 1024;

fn closing(mut response: Response) -> Response {
    response.headers_mut().insert(
        header::CONNECTION,
        header::HeaderValue::from_static("close"),
    );
    response
}

/// L5-07 #1: a request that carries a body must present a valid credential
/// (operator or a bound node) before any of its body is read. Routes still
/// decide what each principal may do. Bodies are read here under a deadline
/// and a global cap, then handed on whole, so the per-route caps still apply.
async fn body_gate(State(gate): State<Arc<Gate>>, request: Request, next: Next) -> Response {
    let headers = request.headers();
    let declared = header_text(headers, header::CONTENT_LENGTH).map(|value| value.parse::<u64>());
    let has_body = headers.contains_key(header::TRANSFER_ENCODING)
        || matches!(declared, Some(Ok(length)) if length > 0)
        || matches!(declared, Some(Err(_)));
    if !has_body {
        return next.run(request).await;
    }
    if let Err(refusal) = gate.authenticate(header_text(headers, header::AUTHORIZATION)) {
        return closing(unauthenticated(refusal));
    }
    if matches!(declared, Some(Ok(length)) if length > MAX_ANY_BODY as u64) {
        return closing(json_response(Err(coded(
            StatusCode::PAYLOAD_TOO_LARGE,
            "body-too-large",
        ))));
    }
    let (parts, body) = request.into_parts();
    match tokio::time::timeout(BODY_READ_TIMEOUT, axum::body::to_bytes(body, MAX_ANY_BODY)).await {
        Ok(Ok(bytes)) => {
            next.run(Request::from_parts(parts, axum::body::Body::from(bytes)))
                .await
        }
        Ok(Err(_)) => closing(json_response(Err(coded(
            StatusCode::PAYLOAD_TOO_LARGE,
            "body-unreadable",
        )))),
        Err(_) => closing(json_response(Err(coded(
            StatusCode::REQUEST_TIMEOUT,
            "body-timeout",
        )))),
    }
}

/// L5-07 #1: the accept loop. At most [`MAX_CONNECTIONS`] connections, a
/// header-read (and keep-alive idle) timeout, one request at a time per
/// connection (HTTP/1.1), and a graceful stop on Ctrl+C.
async fn serve(listener: TcpListener, router: Router) {
    use hyper_util::rt::{TokioIo, TokioTimer};
    let slots = Arc::new(Semaphore::new(MAX_CONNECTIONS));
    let (stop, stopping) = tokio::sync::watch::channel(false);
    let shutdown = tokio::signal::ctrl_c();
    tokio::pin!(shutdown);
    loop {
        let stream = tokio::select! {
            accepted = listener.accept() => match accepted {
                Ok((stream, _)) => stream,
                Err(_) => {
                    // Out of handles or a reset before accept: back off briefly.
                    tokio::time::sleep(Duration::from_millis(50)).await;
                    continue;
                }
            },
            _ = &mut shutdown => break,
        };
        let Ok(slot) = slots.clone().try_acquire_owned() else {
            drop(stream);
            continue;
        };
        let _ = stream.set_nodelay(true);
        let service = hyper_util::service::TowerToHyperService::new(router.clone());
        let mut stopping = stopping.clone();
        tokio::spawn(async move {
            let _slot = slot;
            let connection = hyper::server::conn::http1::Builder::new()
                .timer(TokioTimer::new())
                .header_read_timeout(HEADER_READ_TIMEOUT)
                .serve_connection(TokioIo::new(stream), service);
            tokio::pin!(connection);
            tokio::select! {
                _ = connection.as_mut() => {}
                _ = stopping.changed() => {
                    connection.as_mut().graceful_shutdown();
                    let _ = connection.await;
                }
            }
        });
    }
    let _ = stop.send(true);
    drop(router);
    let _ = tokio::time::timeout(
        Duration::from_secs(10),
        slots.acquire_many(MAX_CONNECTIONS as u32),
    )
    .await;
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
#[serde(rename_all = "camelCase")]
struct EnrollRequest {
    node: String,
    world: String,
    session: String,
    /// L1-17: where players join this node (`host:port`), from the
    /// supervisor's `public_host` and the server's game port.
    #[serde(default)]
    join_address: Option<String>,
    /// `public_host` or `lan` (the supervisor's LAN guess).
    #[serde(default)]
    join_address_source: Option<String>,
}

/// Operator only: bind a node to a new boot session and return its credential
/// once. Any previous binding for the node is replaced.
async fn enroll(State(service): State<Service>, headers: HeaderMap, body: Bytes) -> Response {
    let principal = match authenticate(&service, &headers) {
        Ok(principal) => principal,
        Err(refusal) => return unauthenticated(refusal),
    };
    if principal != Principal::Operator {
        return json_response(Err(refused(Refusal::OPERATOR_REQUIRED)));
    }
    let Ok(request) = serde_json::from_slice::<EnrollRequest>(&body) else {
        return json_response(Err(coded(StatusCode::BAD_REQUEST, "invalid-enrollment")));
    };
    let (Some(node), Some(world), Some(session)) = (
        NodeId::new(&request.node).filter(|node| node.as_str() == request.node),
        parse_id(&request.world),
        parse_id(&request.session),
    ) else {
        return json_response(Err(coded(StatusCode::BAD_REQUEST, "invalid-enrollment")));
    };
    let join = match (
        &request.join_address,
        request.join_address_source.as_deref(),
    ) {
        (None, None) => None,
        (Some(address), Some(source @ ("public_host" | "lan")))
            if heimdall_controller::lobby::valid_address(address) =>
        {
            Some((address.clone(), source == "lan"))
        }
        _ => return json_response(Err(coded(StatusCode::BAD_REQUEST, "invalid-enrollment"))),
    };
    if !service.gate.has_room_for(&node) {
        return json_response(Err(coded(
            StatusCode::INSUFFICIENT_STORAGE,
            "enrollment-full",
        )));
    }
    // A retry for a session the gate never bound (the first response was
    // lost after its write committed) re-issues; a bound session's credential
    // was delivered and is never replaced.
    let may_reissue = !service.gate.has_bound(&node, SessionId(session));
    let Ok(issued) = service.gate.issue(node, WorldId(world), SessionId(session)) else {
        return json_response(Err(coded(StatusCode::INTERNAL_SERVER_ERROR, "internal")));
    };
    // Durable first: the row (credential hash only) commits before the
    // credential can authenticate.
    let recorded = service
        .query(StoreQuery::Enroll(Box::new((
            issued.session.clone(),
            issued.sha256,
            now_unix_ms(),
            may_reissue,
        ))))
        .await;
    let recorded = match recorded {
        Ok(recorded) => recorded,
        Err(refusal) => return json_response(Err(refusal)),
    };
    let reissued = recorded["reissued"].as_bool() == Some(true);
    let (Some(sequence), Some(enrolled_at)) = (
        recorded["sequence"].as_i64(),
        recorded["enrolledAtUnixMs"].as_u64(),
    ) else {
        return json_response(Err(coded(StatusCode::INTERNAL_SERVER_ERROR, "internal")));
    };
    let enrollment = NodeEnrollment {
        sequence,
        session: issued.session.clone(),
        credential_sha256: issued.sha256,
        enrolled_at_unix_ms: enrolled_at,
    };
    let bound = if reissued {
        service.gate.rebind(&enrollment)
    } else {
        service.gate.bind(&enrollment)
    };
    if bound.is_err() {
        return json_response(Err(coded(StatusCode::INTERNAL_SERVER_ERROR, "internal")));
    }
    if let (Some((address, guessed)), Some(lobby)) = (join, heimdall_controller::lobby::current())
        && let Ok(mut lobby) = lobby.lock()
    {
        lobby.set_join_address(issued.session.node.as_str(), address, guessed);
    }
    json_response(Ok(json!({
        "schema": "heimdall.enrollment.v1",
        "cluster": service.cluster,
        "node": issued.session.node.as_str(),
        "world": format!("{:032x}", issued.session.world.0),
        "session": format!("{:032x}", issued.session.id.0),
        "sequence": sequence.to_string(),
        "enrolledAtUnixMs": enrolled_at.to_string(),
        "credential": issued.token,
        "reissued": reissued,
        // L1-19: destination-session-revoked holds this enrollment re-granted.
        "regranted": recorded.get("regranted").cloned().unwrap_or_else(|| json!([])),
    })))
}

/// L1-19: a later session of the destination's node that may read the offer
/// and the grant, because its revoked predecessor was re-granted.
fn successor_reads(store: &AuthorityStore, grid: GridKey, principal: &Principal) -> bool {
    matches!(principal, Principal::Node(session)
        if store.acts_as_destination(grid, session).unwrap_or(false))
}

/// The hold with the authority's current phase and revision (what an operator
/// needs to choose an action and send `expectedRevision`).
fn hold_with_authority(store: &AuthorityStore, cluster: ClusterId, hold: HoldView) -> Value {
    let current = bridge::parse_hex_id(&hold.logical_grid).and_then(|logical| {
        store
            .load(GridKey {
                cluster,
                logical_id: LogicalGridId(logical),
            })
            .ok()
            .flatten()
    });
    let mut view = json!(hold);
    if let Some((revision, authority)) = current {
        view["phase"] = json!(authority.phase());
        view["revision"] = json!(revision.to_string());
        view["ownerNode"] = json!(authority.owner().node.as_str());
        view["authorityHold"] = json!(authority.hold());
    }
    view
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RevokeRequest {
    session: String,
}

/// Operator: revoke one boot's credential (L4 calls this at every boot end).
async fn revoke(
    State(service): State<Service>,
    Path(node): Path<String>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let principal = match authenticate(&service, &headers) {
        Ok(principal) => principal,
        Err(refusal) => return unauthenticated(refusal),
    };
    if principal != Principal::Operator {
        return json_response(Err(refused(Refusal::OPERATOR_REQUIRED)));
    }
    let Ok(request) = serde_json::from_slice::<RevokeRequest>(&body) else {
        return json_response(Err(coded(StatusCode::BAD_REQUEST, "invalid-revocation")));
    };
    let (Some(node), Some(session)) = (
        NodeId::new(&node).filter(|parsed| parsed.as_str() == node),
        parse_id(&request.session),
    ) else {
        return json_response(Err(coded(StatusCode::BAD_REQUEST, "invalid-revocation")));
    };
    // Durable first, then the cache: a crash in between still refuses the
    // credential after the restart (current_enrollments skips revoked rows).
    let result = service
        .query(StoreQuery::Revoke(Box::new((
            node.clone(),
            SessionId(session),
            now_unix_ms(),
        ))))
        .await;
    if result.is_ok() {
        service.gate.revoke(&node, SessionId(session));
    }
    json_response(result)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct HoldRequest {
    schema: String,
    proposal: heimdall_controller::bridge_wire::WireProposal,
    side: String,
    reason: String,
    #[serde(default)]
    detail: String,
}

/// A plugin reports that it holds the current attempt for operator review.
/// Only a session of the side's own node may report it.
async fn report_hold(
    State(service): State<Service>,
    Path(id): Path<String>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let principal = match authenticate(&service, &headers) {
        Ok(principal) => principal,
        Err(refusal) => return unauthenticated(refusal),
    };
    let Principal::Node(reporter) = principal else {
        return json_response(Err(refused(Refusal::NODE_REQUIRED)));
    };
    let Some(logical) = parse_id(&id) else {
        return json_response(Err(plain(StatusCode::BAD_REQUEST)));
    };
    let Ok(request) = serde_json::from_slice::<HoldRequest>(&body) else {
        return json_response(Err(coded(StatusCode::BAD_REQUEST, "invalid-hold")));
    };
    let (true, Some(side), Ok(proposal)) = (
        request.schema == "heimdall.transfer-hold.v1",
        HoldSide::parse(&request.side),
        request.proposal.decode(),
    ) else {
        return json_response(Err(coded(StatusCode::BAD_REQUEST, "invalid-hold")));
    };
    if proposal.grid.logical_id.0 != logical || proposal.grid.cluster != reporter.cluster {
        return json_response(Err(refused(Refusal::GRID_MISMATCH)));
    }
    let own = match side {
        HoldSide::Source => &proposal.source.node,
        HoldSide::Destination => &proposal.destination.node,
    };
    if *own != reporter.node {
        return json_response(Err(refused(Refusal::WRONG_NODE)));
    }
    json_response(
        service
            .query(StoreQuery::ReportHold(Box::new(HoldReport {
                logical_id: LogicalGridId(logical),
                proposal,
                side,
                reason: request.reason,
                detail: request.detail,
                reporter,
                now: now_unix_ms(),
            })))
            .await,
    )
}

/// Holds of one grid, for the plugins of the proposal's nodes (node-level read).
async fn grid_holds(
    State(service): State<Service>,
    Path(id): Path<String>,
    headers: HeaderMap,
) -> Response {
    let principal = match authenticate(&service, &headers) {
        Ok(principal) => principal,
        Err(refusal) => return unauthenticated(refusal),
    };
    let result = match parse_id(&id) {
        Some(id) => {
            service
                .query(StoreQuery::GridHolds(LogicalGridId(id), principal))
                .await
        }
        None => Err(plain(StatusCode::BAD_REQUEST)),
    };
    json_response(result)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct KindRequest {
    schema: String,
    kind: String,
    #[serde(default)]
    steam: Option<String>,
}

/// Operator (slice F2): say what a just-registered row moves. A `player` row
/// must be named by its Steam ID's player key, so every server agrees which
/// row is which player.
async fn set_kind(
    State(service): State<Service>,
    Path(id): Path<String>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    match authenticate(&service, &headers) {
        Ok(Principal::Operator) => {}
        Ok(_) => return json_response(Err(refused(Refusal::OPERATOR_REQUIRED))),
        Err(refusal) => return unauthenticated(refusal),
    }
    let Some(logical) = parse_id(&id) else {
        return json_response(Err(plain(StatusCode::BAD_REQUEST)));
    };
    let Ok(request) = serde_json::from_slice::<KindRequest>(&body) else {
        return json_response(Err(coded(StatusCode::BAD_REQUEST, "invalid-kind")));
    };
    let (true, Some(kind)) = (
        request.schema == "heimdall.authority-kind.v1",
        heimdall_controller::player::SubjectKind::parse(&request.kind),
    ) else {
        return json_response(Err(coded(StatusCode::BAD_REQUEST, "invalid-kind")));
    };
    if kind != heimdall_controller::player::SubjectKind::Grid && !service.player_transfer {
        return json_response(Err(coded(
            StatusCode::FORBIDDEN,
            "player-transfer-disabled",
        )));
    }
    if kind == heimdall_controller::player::SubjectKind::Player {
        let key = request
            .steam
            .as_deref()
            .filter(|steam| heimdall_controller::chat::valid_steam(steam))
            .and_then(|steam| steam.parse::<u64>().ok())
            .and_then(heimdall_controller::player::player_key);
        if key.map(|key| key.0) != Some(logical) {
            return json_response(Err(coded(StatusCode::BAD_REQUEST, "player-key-mismatch")));
        }
    } else if request.steam.is_some() {
        return json_response(Err(coded(StatusCode::BAD_REQUEST, "invalid-kind")));
    }
    json_response(
        service
            .query(StoreQuery::SetKind(LogicalGridId(logical), kind))
            .await,
    )
}

#[derive(Deserialize)]
struct HoldsQuery {
    status: Option<String>,
}

/// Operator: holds, newest first; `?status=open|resolved` (default all).
async fn holds(
    State(service): State<Service>,
    Query(query): Query<HoldsQuery>,
    headers: HeaderMap,
) -> Response {
    match authenticate(&service, &headers) {
        Ok(Principal::Operator) => {}
        Ok(_) => return json_response(Err(refused(Refusal::OPERATOR_REQUIRED))),
        Err(refusal) => return unauthenticated(refusal),
    }
    let status = match query.status.as_deref() {
        None | Some("all") => None,
        Some(status @ ("open" | "resolved")) => Some(status.to_owned()),
        Some(_) => return json_response(Err(coded(StatusCode::BAD_REQUEST, "invalid-status"))),
    };
    json_response(service.query(StoreQuery::Holds(status)).await)
}

/// Operator: one hold with its audit trail.
async fn hold_detail(
    State(service): State<Service>,
    Path(id): Path<String>,
    headers: HeaderMap,
) -> Response {
    match authenticate(&service, &headers) {
        Ok(Principal::Operator) => {}
        Ok(_) => return json_response(Err(refused(Refusal::OPERATOR_REQUIRED))),
        Err(refusal) => return unauthenticated(refusal),
    }
    let Ok(id) = id.parse::<i64>() else {
        return json_response(Err(plain(StatusCode::BAD_REQUEST)));
    };
    json_response(service.query(StoreQuery::HoldDetail(id)).await)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct ResolveRequest {
    action: String,
    #[serde(default)]
    note: Option<String>,
    expected_revision: String,
}

/// Operator: resolve one open hold by release, retry or abandon.
async fn resolve_hold(
    State(service): State<Service>,
    Path(id): Path<String>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    match authenticate(&service, &headers) {
        Ok(Principal::Operator) => {}
        Ok(_) => return json_response(Err(refused(Refusal::OPERATOR_REQUIRED))),
        Err(refusal) => return unauthenticated(refusal),
    }
    let Ok(id) = id.parse::<i64>() else {
        return json_response(Err(plain(StatusCode::BAD_REQUEST)));
    };
    let Ok(request) = serde_json::from_slice::<ResolveRequest>(&body) else {
        return json_response(Err(coded(StatusCode::BAD_REQUEST, "invalid-resolution")));
    };
    let (Some(action), Ok(expected)) = (
        HoldAction::parse(&request.action),
        request.expected_revision.parse::<i64>(),
    ) else {
        return json_response(Err(coded(StatusCode::BAD_REQUEST, "invalid-resolution")));
    };
    json_response(
        service
            .query(StoreQuery::ResolveHold(Box::new((
                id,
                action,
                request.note,
                expected,
                now_unix_ms(),
            ))))
            .await,
    )
}

/// The joined-transfer write route. Authentication, authorization, decoding
/// and size checks all happen before the store sees the command.
async fn transfer_command(
    State(service): State<Service>,
    Path(id): Path<String>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let principal = match authenticate(&service, &headers) {
        Ok(principal) => principal,
        Err(refusal) => return unauthenticated(refusal),
    };
    let (Some(logical), Some(cluster)) = (parse_id(&id), parse_id(&service.cluster)) else {
        return json_response(Err(plain(StatusCode::BAD_REQUEST)));
    };
    let grid = GridKey {
        cluster: ClusterId(cluster),
        logical_id: LogicalGridId(logical),
    };
    // Parsing and hex-decoding a multi-megabyte stage body is blocking work.
    let decoded = tokio::task::spawn_blocking(move || {
        let request: WriteRequest = serde_json::from_slice(&body)
            .map_err(|_| coded(StatusCode::BAD_REQUEST, "invalid-command"))?;
        let request = request.decode().map_err(|invalid| {
            (
                StatusCode::BAD_REQUEST,
                json!({"error": "invalid-field", "field": invalid.0}),
            )
        })?;
        bridge::authorize(&principal, grid, request).map_err(refused)
    })
    .await;
    let write = match decoded {
        Ok(Ok(write)) => write,
        Ok(Err(refusal)) => return json_response(Err(refusal)),
        Err(_) => return json_response(Err(plain(StatusCode::INTERNAL_SERVER_ERROR))),
    };
    // F2 end to end: a row made a player (or ship-with-players) while the
    // flag was on does not move after a restart without it. Refused before
    // the write, so nothing changes. Unknown rows fall through to the store's
    // own answer.
    if !service.player_transfer {
        match service
            .query(StoreQuery::Kind(grid.logical_id))
            .await
            .map(|view| view["kind"].as_str().map(str::to_owned))
        {
            Ok(Some(kind)) if kind != "grid" => {
                return json_response(Err(coded(
                    StatusCode::FORBIDDEN,
                    "player-transfer-disabled",
                )));
            }
            Ok(_) => {}
            Err(refusal) => return json_response(Err(refusal)),
        }
    }
    json_response(service.query(StoreQuery::Apply(Box::new(write))).await)
}

// ------------------------------------------------------------------
// Slice F3: boundary travel, trigger intents and the auto-grant policy
// (all behind --player-transfer; see auto_grant.rs).
// ------------------------------------------------------------------

/// The grant's request ID for an attempt: deterministic, so a retried
/// auto-grant replays in the store instead of granting twice.
fn auto_grant_request(attempt: &str) -> NonZeroU128 {
    use sha2::{Digest, Sha256};
    let digest = Sha256::digest(format!("heimdall-auto-grant\n{attempt}").as_bytes());
    let mut bytes = [0u8; 16];
    bytes.copy_from_slice(&digest[..16]);
    NonZeroU128::new(u128::from_be_bytes(bytes)).unwrap_or(NonZeroU128::MIN)
}

/// Store thread: the row must be DestinationStaged with a proposal naming
/// the caller as destination; the policy decides; the grant is applied with
/// the deterministic request ID. A repeat after the grant replays.
fn auto_grant_in_store(
    store: &mut AuthorityStore,
    cluster: ClusterId,
    request: AutoGrantRequest,
) -> Reply {
    use heimdall_authority::Phase;
    use heimdall_controller::Command;
    let grid = GridKey {
        cluster,
        logical_id: request.logical_id,
    };
    let (revision, authority) = store
        .load(grid)
        .map_err(|_| plain(StatusCode::INTERNAL_SERVER_ERROR))?
        .ok_or_else(|| coded(StatusCode::NOT_FOUND, "unknown-grid"))?;
    let proposal = authority
        .proposal()
        .cloned()
        .ok_or_else(|| coded(StatusCode::CONFLICT, "not-staged"))?;
    let attempt = heimdall_controller::auto_grant::attempt_text(&proposal);
    let request_id = auto_grant_request(&attempt);
    if authority.phase() != Phase::DestinationStaged {
        // Already granted (or later): only an exact replay is answered.
        return match store.apply(grid, revision - 1, request_id, Command::Grant(&proposal)) {
            Ok(decision) if decision.replayed_request => Ok(json!({
                "schema": "heimdall.auto-grant.v1",
                "revision": decision.revision.to_string(),
                "replayedRequest": true,
            })),
            _ => Err(coded(StatusCode::CONFLICT, "not-staged")),
        };
    }
    let decision = {
        let mut policy = request
            .policy
            .lock()
            .map_err(|_| plain(StatusCode::INTERNAL_SERVER_ERROR))?;
        policy.decide(
            request.map.as_deref(),
            request.logical_id.0.get(),
            &proposal,
            &request.caller.node,
            request.caller.id.0.get(),
            request.current,
            request.now,
        )
    }
    .map_err(|refusal| {
        (
            StatusCode::from_u16(refusal.status()).unwrap_or(StatusCode::FORBIDDEN),
            json!({"error": refusal.code(), "policy": "auto-grant"}),
        )
    })?;
    let applied = store
        .apply(grid, revision, request_id, Command::Grant(&proposal))
        .map_err(store_refusal)?;
    Ok(json!({
        "schema": "heimdall.auto-grant.v1",
        "revision": applied.revision.to_string(),
        "replayedRequest": applied.replayed_request,
        "trigger": decision.trigger,
        "destination": decision.destination,
        "arrival": decision.arrival,
        "radius": decision.radius,
        "gate": decision.gate,
        "reservation": decision.reservation_id,
    }))
}

fn node_session(service: &Service, headers: &HeaderMap) -> Result<Session, Box<Response>> {
    match authenticate(service, headers) {
        Ok(Principal::Node(session)) => Ok(session),
        Ok(Principal::Operator) => Err(Box::new(json_response(Err(refused(
            Refusal::NODE_REQUIRED,
        ))))),
        Err(refusal) => Err(Box::new(unauthenticated(refusal))),
    }
}

async fn auto_grant(
    State(service): State<Service>,
    Path(id): Path<String>,
    headers: HeaderMap,
) -> Response {
    let caller = match node_session(&service, &headers) {
        Ok(session) => session,
        Err(response) => return *response,
    };
    if !service.player_transfer {
        return json_response(Err(coded(
            StatusCode::FORBIDDEN,
            "player-transfer-disabled",
        )));
    }
    let Some(logical) = parse_id(&id) else {
        return json_response(Err(plain(StatusCode::BAD_REQUEST)));
    };
    let current = service
        .gate
        .current(&caller.node)
        .map(|session| session.id.0.get());
    json_response(
        service
            .query(StoreQuery::AutoGrant(Box::new(AutoGrantRequest {
                logical_id: LogicalGridId(logical),
                caller,
                current,
                policy: service.policy.clone(),
                map: service.sector.clone(),
                now: unix_ms(),
            })))
            .await,
    )
}

// ------------------------------------------------------------------
// L1-16: automatic player registration (behind --player-transfer)
// ------------------------------------------------------------------

pub const PLAYER_REGISTER_SCHEMA: &str = "heimdall.player-register.v1";
/// Most Steam IDs one registration call may carry.
const PLAYER_REGISTER_LIMIT: usize = 64;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct PlayerRegisterRequest {
    schema: String,
    players: Vec<String>,
}

/// The request ID a player's registration uses: deterministic per Steam ID,
/// so a resent call (after a lost reply or a `504`) can never register twice.
fn player_register_request(steam: u64) -> NonZeroU128 {
    use sha2::{Digest, Sha256};
    let digest = Sha256::digest(format!("heimdall-player-register\n{steam}").as_bytes());
    let mut bytes = [0u8; 16];
    bytes.copy_from_slice(&digest[..16]);
    NonZeroU128::new(u128::from_be_bytes(bytes)).unwrap_or(NonZeroU128::MIN)
}

/// A node reports the players who joined it. Each one without a row gets a
/// `player` row owned by the calling node (epoch 1), keyed by its player key.
/// A row that already exists is never changed, so an operator's row (the
/// admin override, `PUT /v1/authority/{key}/kind` and the register command)
/// always wins. Idempotent: the same body again answers `existing`.
async fn register_players(
    State(service): State<Service>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let caller = match node_session(&service, &headers) {
        Ok(session) => session,
        Err(response) => return *response,
    };
    if !service.player_transfer {
        return json_response(Err(coded(
            StatusCode::FORBIDDEN,
            "player-transfer-disabled",
        )));
    }
    let Ok(request) = serde_json::from_slice::<PlayerRegisterRequest>(&body) else {
        return json_response(Err(coded(StatusCode::BAD_REQUEST, "invalid-players")));
    };
    let mut steams = Vec::new();
    for steam in &request.players {
        let parsed = steam
            .parse::<u64>()
            .ok()
            .filter(|_| heimdall_controller::chat::valid_steam(steam));
        match parsed {
            Some(steam) if !steams.contains(&steam) => steams.push(steam),
            _ => return json_response(Err(coded(StatusCode::BAD_REQUEST, "invalid-players"))),
        }
    }
    if request.schema != PLAYER_REGISTER_SCHEMA
        || steams.is_empty()
        || steams.len() > PLAYER_REGISTER_LIMIT
    {
        return json_response(Err(coded(StatusCode::BAD_REQUEST, "invalid-players")));
    }
    // L9-02 #3: a node may register only players it reports online (its
    // fresh presence list), so it can't pre-claim players who never joined
    // it. The others are answered `not-present` and nothing is written; the
    // node asks again once its presence report lists them.
    let now = heimdall_controller::presence::now_ms();
    let reported = heimdall_controller::lobby::roster_from_presence(now)
        .remove(caller.node.as_str())
        .unwrap_or_default();
    let (present, absent): (Vec<u64>, Vec<u64>) = steams
        .into_iter()
        .partition(|steam| reported.contains(steam));
    let absent: Vec<Value> = absent
        .iter()
        .map(|steam| json!({"steamId": steam.to_string(), "status": "not-present"}))
        .collect();
    let node = caller.node.clone();
    if present.is_empty() {
        return json_response(Ok(json!({
            "schema": PLAYER_REGISTER_SCHEMA,
            "node": node.as_str(),
            "players": absent,
        })));
    }
    let reply = service
        .query(StoreQuery::RegisterPlayers(Box::new((
            caller.node,
            present,
        ))))
        .await
        .map(|mut reply| {
            add_home_redirects(&service, &node, &mut reply);
            if let Some(players) = reply["players"].as_array_mut() {
                players.extend(absent);
            }
            reply
        });
    json_response(reply)
}

/// L1-17: a player whose row is owned by another node joined the wrong
/// server. The lobby decides where their client goes (home, the lobby, or
/// stay); the node's Fence sends the move and removes any character the
/// player got here. Every decision is audited (stdout and `GET /v1/lobby`).
/// A row in the middle of a transfer is not a stray: it changes owner when
/// the transfer lands.
fn add_home_redirects(service: &Service, node: &NodeId, reply: &mut Value) {
    use std::io::Write as _;
    let Some(players) = reply["players"].as_array_mut() else {
        return;
    };
    let lobby = heimdall_controller::lobby::current();
    let now = heimdall_controller::presence::now_ms();
    for entry in players {
        if entry["status"] != "existing" || entry["kind"] != "player" {
            continue;
        }
        let (Some(home), Some(steam)) = (
            entry["owner"].as_str().map(str::to_owned),
            entry["steamId"]
                .as_str()
                .and_then(|s| s.parse::<u64>().ok()),
        ) else {
            continue;
        };
        if home == node.as_str() {
            continue;
        }
        if !matches!(
            entry["phase"].as_str(),
            Some("SourceOwns" | "DestinationSaved" | "SourceRetired")
        ) {
            entry["redirect"] = json!({"action": "none", "reason": "transfer-in-flight"});
            continue;
        }
        let home_bound =
            NodeId::new(&home).is_some_and(|home| service.gate.current(&home).is_some());
        let Some(decision) = lobby
            .as_ref()
            .and_then(|lobby| lobby.lock().ok())
            .map(|mut lobby| lobby.stray(node.as_str(), steam, &home, home_bound, now))
        else {
            continue;
        };
        let _ = writeln!(
            std::io::stdout().lock(),
            "event=home-redirect node={} steam={steam} home={home} action={} reason={} address={}",
            node.as_str(),
            decision.action.as_str(),
            decision.reason,
            decision.address.as_deref().unwrap_or("-"),
        );
        entry["redirect"] = json!({
            "action": decision.action.as_str(),
            "reason": decision.reason,
            "address": decision.address,
            "notice": decision.notice,
        });
    }
}

fn register_players_in_store(
    store: &mut AuthorityStore,
    cluster: ClusterId,
    (node, steams): (NodeId, Vec<u64>),
) -> Reply {
    use heimdall_controller::PlayerRegistration;
    use std::io::Write as _;
    let owner = heimdall_authority::Owner {
        node: node.clone(),
        epoch: heimdall_authority::OwnerEpoch(1),
    };
    let mut players = Vec::with_capacity(steams.len());
    for steam in steams {
        let Some(logical_id) = heimdall_controller::player::player_key(steam) else {
            players.push(json!({"steamId": steam.to_string(), "status": "unnamed"}));
            continue;
        };
        let grid = GridKey {
            cluster,
            logical_id,
        };
        let found = store
            .register_player(grid, &owner, player_register_request(steam))
            .map_err(store_refusal)?;
        let mut entry = json!({
            "steamId": steam.to_string(),
            "logicalGrid": format!("{:032x}", logical_id.0),
        });
        match found {
            PlayerRegistration::Registered { owner } => {
                entry["status"] = json!("registered");
                entry["owner"] = json!(owner);
                entry["kind"] = json!("player");
                let _ = writeln!(
                    std::io::stdout().lock(),
                    "event=player-registered node={} steam={steam} key={:032x}",
                    node.as_str(),
                    logical_id.0
                );
            }
            PlayerRegistration::Existing {
                owner,
                kind,
                revision,
                phase,
            } => {
                entry["status"] = json!("existing");
                entry["owner"] = json!(owner);
                entry["kind"] = json!(kind);
                entry["revision"] = json!(revision.to_string());
                entry["phase"] = json!(phase);
            }
        }
        players.push(entry);
    }
    Ok(json!({
        "schema": PLAYER_REGISTER_SCHEMA,
        "node": node.as_str(),
        "players": players,
    }))
}

fn unix_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|elapsed| elapsed.as_millis() as u64)
        .unwrap_or(0)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct IntentRequest {
    schema: String,
    logical_grid: String,
    attempt_key: String,
    trigger: String,
    point: [f64; 3],
    radius: f64,
    #[serde(default)]
    gate: Option<String>,
}

/// The source node records why it is about to propose (boundary or gate),
/// before the propose. Without an intent an attempt is an operator move.
async fn transfer_intent(
    State(service): State<Service>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    use heimdall_controller::auto_grant::{Intent, Trigger};
    let caller = match node_session(&service, &headers) {
        Ok(session) => session,
        Err(response) => return *response,
    };
    let Ok(request) = serde_json::from_slice::<IntentRequest>(&body) else {
        return json_response(Err(coded(StatusCode::BAD_REQUEST, "invalid-intent")));
    };
    let (true, Some(logical)) = (
        request.schema == "heimdall.transfer-intent.v1",
        parse_id(&request.logical_grid),
    ) else {
        return json_response(Err(coded(StatusCode::BAD_REQUEST, "invalid-intent")));
    };
    // The attempt must be one this node originates.
    let prefix = format!(
        "heimdall-attempt.v1:{}:{}:",
        service.cluster,
        caller.node.as_str()
    );
    if !request.attempt_key.starts_with(&prefix) {
        return json_response(Err(coded(StatusCode::FORBIDDEN, "intent-source-mismatch")));
    }
    let trigger = match (request.trigger.as_str(), request.gate) {
        ("boundary", None) => Trigger::Boundary {
            point: request.point,
            radius: request.radius,
        },
        ("gate", Some(gate)) => Trigger::Gate {
            gate,
            point: request.point,
            radius: request.radius,
        },
        _ => return json_response(Err(coded(StatusCode::BAD_REQUEST, "invalid-intent"))),
    };
    let kind = trigger.kind();
    let recorded = service
        .policy
        .lock()
        .map_err(|_| plain(StatusCode::INTERNAL_SERVER_ERROR))
        .and_then(|mut policy| {
            policy
                .record(
                    logical.get(),
                    &request.attempt_key,
                    Intent {
                        source_node: caller.node.as_str().to_string(),
                        source_session: caller.id.0.get(),
                        trigger,
                        recorded_unix_ms: unix_ms(),
                    },
                )
                .map_err(|refusal| {
                    (
                        StatusCode::from_u16(refusal.status()).unwrap_or(StatusCode::FORBIDDEN),
                        json!({"error": refusal.code()}),
                    )
                })
        });
    json_response(recorded.map(
        |()| json!({"schema": "heimdall.transfer-intent.v1", "recorded": true, "trigger": kind}),
    ))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct TravelSample {
    entity: String,
    point: [f64; 3],
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct TravelRequest {
    schema: String,
    #[serde(default)]
    margin: Option<f64>,
    samples: Vec<TravelSample>,
}

/// The node's boundary watcher posts one sample per tracked entity. Each
/// (node, entity) has an `EntryTracker` (entry hysteresis): a crossing is
/// reported only once a point is at least `margin` inside the new sector, so
/// hovering on a boundary never oscillates and a slow mover crosses once. A crossing names the
/// destination's current binding, which the node needs for the proposal.
async fn travel_observe(
    State(service): State<Service>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let caller = match node_session(&service, &headers) {
        Ok(session) => session,
        Err(response) => return *response,
    };
    if !service.player_transfer {
        return json_response(Err(coded(
            StatusCode::FORBIDDEN,
            "player-transfer-disabled",
        )));
    }
    let Some(map) = service.sector.clone() else {
        return unavailable("sector-plan-unavailable");
    };
    let Ok(request) = serde_json::from_slice::<TravelRequest>(&body) else {
        return json_response(Err(coded(StatusCode::BAD_REQUEST, "invalid-travel")));
    };
    let margin = request.margin.unwrap_or(25.0);
    if request.schema != "heimdall.travel-observe.v1"
        || request.samples.len() > MAX_TRAVEL_SAMPLES
        || !margin.is_finite()
        || !(0.0..=10_000.0).contains(&margin)
    {
        return json_response(Err(coded(StatusCode::BAD_REQUEST, "invalid-travel")));
    }
    let mut crossings = Vec::new();
    {
        let Ok(mut book) = service.trackers.lock() else {
            return json_response(Err(plain(StatusCode::INTERNAL_SERVER_ERROR)));
        };
        for sample in &request.samples {
            let Ok(entity) = sample.entity.parse::<i64>() else {
                return json_response(Err(coded(StatusCode::BAD_REQUEST, "invalid-travel")));
            };
            let key = (caller.node.as_str().to_string(), entity);
            if !book.trackers.contains_key(&key) && book.trackers.len() >= MAX_TRACKERS {
                return json_response(Err(coded(
                    StatusCode::TOO_MANY_REQUESTS,
                    "too-many-tracked",
                )));
            }
            let tracker = book.trackers.entry(key).or_default();
            if let Some(crossing) = tracker.observe(&map, sample.point, margin) {
                // Only a crossing out of this node's own space moves anything.
                if crossing.owner == caller.node.as_str() {
                    continue;
                }
                let destination =
                    NodeId::new(&crossing.owner).and_then(|node| service.gate.current(&node));
                crossings.push(json!({
                    "entity": sample.entity,
                    "point": sample.point,
                    "fromSector": crossing.from_sector,
                    "toSector": crossing.to_sector,
                    "owner": crossing.owner,
                    "contested": crossing.contested,
                    "general": crossing.general,
                    "destination": destination.map(|session| json!({
                        "node": session.node.as_str(),
                        "world": format!("{:032x}", session.world.0),
                        "session": format!("{:032x}", session.id.0),
                    })),
                }));
            }
        }
    }
    no_store(
        StatusCode::OK,
        json!({"schema": "heimdall.travel-observe.v1", "crossings": crossings}),
    )
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct DrainingRequest {
    draining: bool,
}

/// Operator: mark a destination draining (auto-grants to it are refused).
async fn set_draining(
    State(service): State<Service>,
    Path(node): Path<String>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    match authenticate(&service, &headers) {
        Ok(Principal::Operator) => {}
        Ok(_) => return json_response(Err(refused(Refusal::OPERATOR_REQUIRED))),
        Err(refusal) => return unauthenticated(refusal),
    }
    let (Some(node), Ok(request)) = (
        NodeId::new(&node),
        serde_json::from_slice::<DrainingRequest>(&body),
    ) else {
        return json_response(Err(plain(StatusCode::BAD_REQUEST)));
    };
    let Ok(mut policy) = service.policy.lock() else {
        return json_response(Err(plain(StatusCode::INTERNAL_SERVER_ERROR)));
    };
    let changed = policy.set_draining(node.as_str(), request.draining);
    json_response(Ok(json!({
        "node": node.as_str(),
        "draining": request.draining,
        "changed": changed,
        "drainingNodes": policy.draining(),
    })))
}

/// A node's gate block names a gate; the node asks where it leads. Only a
/// node the gate allows may use it, and only while the destination sector's
/// owner is enrolled.
async fn gate_destination(
    State(service): State<Service>,
    Path(id): Path<String>,
    headers: HeaderMap,
) -> Response {
    let caller = match node_session(&service, &headers) {
        Ok(session) => session,
        Err(response) => return *response,
    };
    if !service.player_transfer {
        return json_response(Err(coded(
            StatusCode::FORBIDDEN,
            "player-transfer-disabled",
        )));
    }
    let Some(map) = service.sector.clone() else {
        return unavailable("sector-plan-unavailable");
    };
    let gate = {
        let Ok(policy) = service.policy.lock() else {
            return json_response(Err(plain(StatusCode::INTERNAL_SERVER_ERROR)));
        };
        policy.gates().iter().find(|gate| gate.id == id).cloned()
    };
    let Some(gate) = gate else {
        return json_response(Err(coded(StatusCode::NOT_FOUND, "unknown-gate")));
    };
    if !gate.allowed_principals.contains(caller.node.as_str()) {
        return json_response(Err(coded(StatusCode::FORBIDDEN, "gate-permission-denied")));
    }
    let (Some(from), Some(to)) = (map.sector(&gate.from_sector), map.sector(&gate.to_sector))
    else {
        return json_response(Err(coded(StatusCode::CONFLICT, "gate-sector-missing")));
    };
    if from.owner != caller.node.as_str() {
        return json_response(Err(coded(StatusCode::FORBIDDEN, "gate-source-mismatch")));
    }
    let destination = NodeId::new(&to.owner).and_then(|node| service.gate.current(&node));
    json_response(Ok(json!({
        "schema": "heimdall.gate.v1",
        "gate": gate.id,
        "fromSector": gate.from_sector,
        "toSector": gate.to_sector,
        "owner": to.owner,
        "arrivalRadius": gate.arrival_radius,
        "destination": destination.map(|session| json!({
            "node": session.node.as_str(),
            "world": format!("{:032x}", session.world.0),
            "session": format!("{:032x}", session.id.0),
        })),
    })))
}

/// Operator: the auto-grant policy's configuration and state.
async fn auto_grant_status(State(service): State<Service>, headers: HeaderMap) -> Response {
    match authenticate(&service, &headers) {
        Ok(Principal::Operator) => {}
        Ok(_) => return json_response(Err(refused(Refusal::OPERATOR_REQUIRED))),
        Err(refusal) => return unauthenticated(refusal),
    }
    let Ok(policy) = service.policy.lock() else {
        return json_response(Err(plain(StatusCode::INTERNAL_SERVER_ERROR)));
    };
    json_response(Ok(json!({
        "schema": "heimdall.auto-grant-status.v1",
        "enabled": policy.enabled,
        "gates": policy.gates().iter().map(|gate| json!({
            "id": gate.id, "fromSector": gate.from_sector, "toSector": gate.to_sector,
            "sourceAnchor": gate.source_anchor, "destinationAnchor": gate.destination_anchor,
            "yawDegrees": gate.yaw_degrees, "arrivalRadius": gate.arrival_radius,
            "allowed": gate.allowed_principals,
        })).collect::<Vec<_>>(),
        "drainingNodes": policy.draining(),
    })))
}

/// L5-07 #2: `/health` never touches the store queue. A background probe
/// (one queue slot at most, every [`HEALTH_PROBE_EVERY`]) records the last
/// good database check; `/health` answers from that record, so no number of
/// unauthenticated callers can delay node commands, enroll or revoke.
#[derive(Default)]
struct HealthCache {
    last_ok_unix_ms: std::sync::atomic::AtomicU64,
}

const HEALTH_PROBE_EVERY: Duration = Duration::from_secs(2);
/// Older than this, the store is reported unavailable (a probe is stuck
/// behind a long commit, or the database check failed).
const HEALTH_STALE_MS: u64 = 15_000;

impl HealthCache {
    fn record_ok(&self, now: u64) {
        self.last_ok_unix_ms
            .store(now, std::sync::atomic::Ordering::Relaxed);
    }

    fn fresh(&self, now: u64) -> bool {
        let last = self
            .last_ok_unix_ms
            .load(std::sync::atomic::Ordering::Relaxed);
        last != 0 && now.saturating_sub(last) <= HEALTH_STALE_MS
    }
}

async fn probe_health(service: Service) {
    loop {
        tokio::time::sleep(HEALTH_PROBE_EVERY).await;
        if service.query(StoreQuery::Health).await.is_ok() {
            service.health.record_ok(now_unix_ms());
        }
    }
}

async fn health(State(service): State<Service>) -> impl IntoResponse {
    if !service.health.fresh(now_unix_ms()) {
        return json_response(Err(coded(
            StatusCode::SERVICE_UNAVAILABLE,
            "authority-database-unavailable",
        )));
    }
    json_response(Ok(json!({
        "status": "ok",
        "authority_database": "ready",
        "runtime": "rust",
        "game_writes_enabled": false,
    })))
}

async fn grid(
    State(service): State<Service>,
    Path(id): Path<String>,
    headers: HeaderMap,
) -> Response {
    let principal = match authenticate(&service, &headers) {
        Ok(principal) => principal,
        Err(refusal) => return unauthenticated(refusal),
    };
    let result = match parse_id(&id) {
        Some(id) => {
            service
                .query(StoreQuery::Grid(LogicalGridId(id), principal))
                .await
        }
        None => Err(plain(StatusCode::BAD_REQUEST)),
    };
    json_response(result)
}

async fn activation(
    State(service): State<Service>,
    Path(id): Path<String>,
    headers: HeaderMap,
) -> Response {
    let principal = match authenticate(&service, &headers) {
        Ok(principal) => principal,
        Err(refusal) => return unauthenticated(refusal),
    };
    let result = match parse_id(&id) {
        Some(id) => {
            service
                .query(StoreQuery::Activation(LogicalGridId(id), principal))
                .await
        }
        None => Err(plain(StatusCode::BAD_REQUEST)),
    };
    json_response(result)
}

async fn offer(
    State(service): State<Service>,
    Path(id): Path<String>,
    headers: HeaderMap,
) -> Response {
    let principal = match authenticate(&service, &headers) {
        Ok(principal) => principal,
        Err(refusal) => return unauthenticated(refusal),
    };
    let result = match parse_id(&id) {
        Some(id) => {
            service
                .query(StoreQuery::Offer(LogicalGridId(id), principal))
                .await
        }
        None => Err(plain(StatusCode::BAD_REQUEST)),
    };
    json_response(result)
}

async fn reservations(
    State(service): State<Service>,
    Path(node): Path<String>,
    headers: HeaderMap,
) -> Response {
    let principal = match authenticate(&service, &headers) {
        Ok(principal) => principal,
        Err(refusal) => return unauthenticated(refusal),
    };
    json_response(
        service
            .query(StoreQuery::Reservations(node, principal))
            .await,
    )
}

/// L1-14a: `GET /v1/nodes/{node}/arrivals`, the schema of its body.
const ARRIVALS_SCHEMA: &str = "heimdall.arrivals.v1";
/// At most this many arrivals per answer (`truncated` says when there are more).
const ARRIVALS_LIMIT: usize = 64;

async fn arrivals(
    State(service): State<Service>,
    Path(node): Path<String>,
    headers: HeaderMap,
) -> Response {
    let principal = match authenticate(&service, &headers) {
        Ok(principal) => principal,
        Err(refusal) => return unauthenticated(refusal),
    };
    json_response(service.query(StoreQuery::Arrivals(node, principal)).await)
}

async fn atlas(State(service): State<Service>) -> Response {
    let mut snapshot = AtlasSnapshot::from_map(service.sector.as_deref());
    let context = service.atlas_context;
    snapshot.sun_tracking = context.sun.is_some() || context.lobby_sun.is_some();
    snapshot.sun = read_sun(context.sun.as_ref(), snapshot.topology.world.id.as_deref());
    snapshot.lobby_sun = read_sun(
        context.lobby_sun.as_ref(),
        context.lobby.as_ref().map(|lobby| lobby.world_id.as_str()),
    );
    snapshot.lobby = context.lobby;
    snapshot.presence = heimdall_controller::presence::atlas_presence(
        &snapshot
            .hosts
            .iter()
            .map(|host| host.id.clone())
            .collect::<Vec<_>>(),
    );
    no_store(StatusCode::OK, json!(snapshot))
}

fn read_sun(path: Option<&PathBuf>, world: Option<&str>) -> Option<AtlasSun> {
    use std::io::Read;
    let mut text = String::new();
    std::fs::File::open(path?)
        .ok()?
        .take(4097)
        .read_to_string(&mut text)
        .ok()?;
    if text.len() > 4096 {
        return None;
    }
    let sun: AtlasSun = serde_json::from_str(&text).ok()?;
    (sun.valid_for(world) && sun.observed_at_unix_ms <= now_unix_ms().saturating_add(1_000))
        .then_some(sun)
}

/// Operator only (L5-07 #2): a store read, so it must not be open to any
/// local process. The app sends the operator token.
async fn cleanup_jobs_status(
    State(service): State<Service>,
    Query(query): Query<PreviewQuery>,
    headers: HeaderMap,
) -> Response {
    match authenticate(&service, &headers) {
        Ok(Principal::Operator) => {}
        Ok(_) => return json_response(Err(refused(Refusal::OPERATOR_REQUIRED))),
        Err(refusal) => return unauthenticated(refusal),
    }
    json_response(
        service
            .query(StoreQuery::CleanupJobs {
                now_unix_ms: query.at.unwrap_or_else(now_unix_ms),
                history: CLEANUP_HISTORY_LIMIT,
            })
            .await,
    )
}

async fn cleanup_preview(
    State(service): State<Service>,
    Query(query): Query<PreviewQuery>,
) -> Response {
    let Some(source) = service.cleanup.clone() else {
        return unavailable("cleanup-observation-unavailable");
    };
    // File reads and the policy evaluation are blocking work. They run on the
    // blocking pool so `/health` and the authority routes keep answering, and
    // at most PREVIEW_CONCURRENCY previews run at once.
    let Ok(permit) = service.previews.clone().try_acquire_owned() else {
        return no_store(
            StatusCode::SERVICE_UNAVAILABLE,
            json!({"error": "cleanup-preview-busy"}),
        );
    };
    let cluster = service.cluster.clone();
    let evaluated_at = query.at.unwrap_or_else(now_unix_ms);
    let evaluated = tokio::task::spawn_blocking(move || {
        let _permit = permit;
        evaluate_cleanup_preview(&source, &cluster, evaluated_at)
    })
    .await;
    match evaluated {
        Ok((status, body)) => no_store(status, body),
        Err(_) => no_store(
            StatusCode::INTERNAL_SERVER_ERROR,
            json!({"error": "cleanup-preview-failed"}),
        ),
    }
}

enum CappedRead {
    Unavailable,
    TooLarge,
    Text(String),
}

/// Read at most `limit` bytes. A larger file is refused rather than truncated,
/// so a partial document is never parsed as if it were whole.
fn read_capped(path: &std::path::Path, limit: u64) -> CappedRead {
    use std::io::Read;
    let Ok(file) = std::fs::File::open(path) else {
        return CappedRead::Unavailable;
    };
    let mut bytes = Vec::new();
    if file.take(limit + 1).read_to_end(&mut bytes).is_err() {
        return CappedRead::Unavailable;
    }
    if bytes.len() as u64 > limit {
        return CappedRead::TooLarge;
    }
    match String::from_utf8(bytes) {
        Ok(text) => CappedRead::Text(text),
        Err(_) => CappedRead::Unavailable,
    }
}

fn evaluate_cleanup_preview(
    source: &CleanupSource,
    cluster: &str,
    evaluated_at: u64,
) -> (StatusCode, Value) {
    let observation_text = match read_capped(&source.observation, OBSERVATION_LIMIT) {
        CappedRead::Text(text) => text,
        CappedRead::Unavailable => {
            return (
                StatusCode::NOT_FOUND,
                json!({"error": "cleanup-observation-unavailable"}),
            );
        }
        CappedRead::TooLarge => {
            return (
                StatusCode::PAYLOAD_TOO_LARGE,
                json!({"error": "cleanup-observation-too-large", "limitBytes": OBSERVATION_LIMIT}),
            );
        }
    };
    let observation: CleanupObservation = match serde_json::from_str(&observation_text) {
        Ok(observation) => observation,
        Err(error) => {
            return (
                StatusCode::UNPROCESSABLE_ENTITY,
                // L5-07 INFO: position only, never the parser's text.
                json!({"error": "cleanup-observation-invalid", "line": error.line(), "column": error.column()}),
            );
        }
    };
    if let Err(detail) = observation.validate() {
        // The operator sees why on the Controller's console; the response
        // carries the stable code only.
        eprintln!("cleanup-observation-invalid: {detail}");
        return (
            StatusCode::UNPROCESSABLE_ENTITY,
            json!({"error": "cleanup-observation-invalid"}),
        );
    }
    if observation.cluster_id != cluster {
        return (
            StatusCode::CONFLICT,
            json!({"error": "cleanup-cluster-mismatch"}),
        );
    }
    let policy_text = match read_capped(&source.policy, POLICY_LIMIT) {
        CappedRead::Text(text) => text,
        CappedRead::Unavailable => {
            return (
                StatusCode::NOT_FOUND,
                json!({"error": "cleanup-policy-unavailable"}),
            );
        }
        CappedRead::TooLarge => {
            return (
                StatusCode::PAYLOAD_TOO_LARGE,
                json!({"error": "cleanup-policy-too-large", "limitBytes": POLICY_LIMIT}),
            );
        }
    };
    let policy: CleanupPolicy = match serde_json::from_str(&policy_text) {
        Ok(policy) => policy,
        Err(error) => {
            return (
                StatusCode::UNPROCESSABLE_ENTITY,
                json!({"error": "cleanup-policy-invalid", "line": error.line(), "column": error.column()}),
            );
        }
    };
    if let Err(field) = policy.filters.validate_exemptions() {
        return (
            StatusCode::UNPROCESSABLE_ENTITY,
            json!({"error": "cleanup-policy-invalid", "field": field}),
        );
    }
    let preview = observation.preview(&policy, evaluated_at, &BTreeMap::new());
    (StatusCode::OK, json!(preview))
}

fn now_unix_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_millis() as u64)
        .unwrap_or(0)
}

async fn sector_map(State(service): State<Service>) -> Response {
    let Some(map) = service.sector.as_deref() else {
        return unavailable("sector-plan-unavailable");
    };
    let nodes: Vec<Value> = map
        .nodes
        .iter()
        .map(|node| json!({"id": node.id, "index": node.index}))
        .collect();
    let sectors: Vec<Value> = map
        .sectors
        .iter()
        .map(|sector| {
            let shape = match &sector.shape {
                Shape::Sphere { radius } => json!({"kind": "sphere", "radius": radius}),
                Shape::Box { half_extents } => {
                    json!({"kind": "box", "halfExtents": half_extents})
                }
            };
            json!({
                "id": sector.id,
                "owner": sector.owner,
                "nodeIndex": sector.node_index,
                "center": sector.center,
                "shape": shape,
            })
        })
        .collect();
    no_store(
        StatusCode::OK,
        json!({
            "schemaVersion": map.schema_version,
            "revision": map.revision,
            "units": map.units,
            "rootNode": map.root_node,
            "rootSector": map.root_sector,
            "nodes": nodes,
            "sectors": sectors,
        }),
    )
}

async fn route(State(service): State<Service>, uri: Uri) -> Response {
    let Some(map) = service.sector.as_deref() else {
        return unavailable("sector-plan-unavailable");
    };
    let Some(point) = parse_point(uri.query()) else {
        return no_store(
            StatusCode::BAD_REQUEST,
            json!({"error": "invalid-coordinate"}),
        );
    };
    if !point.iter().all(|value| value.is_finite()) {
        return no_store(
            StatusCode::BAD_REQUEST,
            json!({"error": "invalid-coordinate"}),
        );
    }
    match map.route(point) {
        Some(route) => no_store(
            StatusCode::OK,
            json!({
                "units": "m",
                "sectorId": route.sector_id,
                "owner": route.owner,
                "nodeIndex": route.node_index,
                "contested": route.contested,
            }),
        ),
        None => unavailable("sector-uncovered"),
    }
}

fn parse_point(query: Option<&str>) -> Option<[f64; 3]> {
    let mut point = [None; 3];
    for pair in query?.split('&') {
        let (key, value) = pair.split_once('=')?;
        let slot = match key {
            "x" => &mut point[0],
            "y" => &mut point[1],
            "z" => &mut point[2],
            _ => return None,
        };
        if slot.is_some() {
            return None;
        }
        *slot = Some(value.parse().ok()?);
    }
    Some([point[0]?, point[1]?, point[2]?])
}

fn unavailable(code: &str) -> Response {
    no_store(StatusCode::NOT_FOUND, json!({ "error": code }))
}

fn no_store(status: StatusCode, body: Value) -> Response {
    (status, [(header::CACHE_CONTROL, "no-store")], Json(body)).into_response()
}

fn json_response(result: Reply) -> Response {
    match result {
        Ok(body) => no_store(StatusCode::OK, body),
        Err((status, body)) => no_store(status, body),
    }
}

fn parse_id(value: &str) -> Option<NonZeroU128> {
    bridge::parse_hex_id(value)
}

struct LoadedOptions {
    sector: Option<Arc<CompiledMap>>,
    cleanup: Option<CleanupSource>,
    cleanup_jobs: Option<PathBuf>,
    atlas_context: AtlasContext,
    operator_token_file: Option<PathBuf>,
    hosts: Vec<String>,
    origins: Vec<String>,
    player_transfer: bool,
    gates: Vec<heimdall_sector::Gate>,
    auto_capacity: u32,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct GateFileEntry {
    id: String,
    from_sector: String,
    to_sector: String,
    source_anchor: [f64; 3],
    destination_anchor: [f64; 3],
    #[serde(default)]
    yaw_degrees: f64,
    arrival_radius: f64,
    allowed: Vec<String>,
}

/// The operator's gate list, each validated against the sector plan.
fn load_gates(
    path: &std::path::Path,
    map: Option<&CompiledMap>,
) -> Result<Vec<heimdall_sector::Gate>, String> {
    let map = map.ok_or("--gates requires --sector-plan")?;
    let text = std::fs::read_to_string(path).map_err(|error| format!("--gates: {error}"))?;
    let entries: Vec<GateFileEntry> =
        serde_json::from_str(&text).map_err(|error| format!("--gates: {error}"))?;
    if entries.len() > 256 {
        return Err("--gates: at most 256 gates".into());
    }
    let mut gates = Vec::new();
    for entry in entries {
        let gate = heimdall_sector::Gate {
            id: entry.id,
            from_sector: entry.from_sector,
            to_sector: entry.to_sector,
            source_anchor: entry.source_anchor,
            destination_anchor: entry.destination_anchor,
            yaw_degrees: entry.yaw_degrees,
            arrival_radius: entry.arrival_radius,
            allowed_principals: entry.allowed.into_iter().collect(),
        };
        if gates
            .iter()
            .any(|known: &heimdall_sector::Gate| known.id == gate.id)
        {
            return Err(format!("--gates: duplicate gate {}", gate.id));
        }
        gate.validate(map)
            .map_err(|refusal| format!("--gates: gate {} is invalid: {refusal:?}", gate.id))?;
        gates.push(gate);
    }
    Ok(gates)
}

fn load_options(options: &[OsString]) -> Result<LoadedOptions, String> {
    let mut plan: Option<PathBuf> = None;
    let mut revision: Option<u64> = None;
    let mut observation: Option<PathBuf> = None;
    let mut policy: Option<PathBuf> = None;
    let mut cleanup_jobs: Option<PathBuf> = None;
    let mut atlas_context = AtlasContext::default();
    let mut operator_token_file: Option<PathBuf> = None;
    let mut hosts = Vec::new();
    let mut origins = Vec::new();
    let mut player_transfer = false;
    let mut gates_file: Option<PathBuf> = None;
    let mut auto_capacity = heimdall_controller::auto_grant::DEFAULT_CAPACITY;
    let mut index = 0;
    while index < options.len() {
        match options[index].to_str() {
            // Slice F2 (player transfer) stays off until the owner's F0
            // client test passes: without it no row can become a player.
            Some("--player-transfer") => player_transfer = true,
            // Slice F3: operator-named Heimdall gates (JSON list) and the
            // in-flight auto arrivals each destination may hold.
            Some("--gates") => {
                if gates_file.is_some() {
                    return Err("--gates may be supplied only once".into());
                }
                index += 1;
                gates_file = Some(PathBuf::from(
                    options.get(index).ok_or("--gates requires a path")?,
                ));
            }
            Some("--auto-capacity") => {
                index += 1;
                auto_capacity = options
                    .get(index)
                    .and_then(|value| value.to_str())
                    .and_then(|value| value.parse().ok())
                    .filter(|value| *value > 0 && *value <= 1024)
                    .ok_or("--auto-capacity requires 1..1024")?;
            }
            Some("--operator-token-file") => {
                if operator_token_file.is_some() {
                    return Err("--operator-token-file may be supplied only once".into());
                }
                index += 1;
                operator_token_file = Some(PathBuf::from(
                    options
                        .get(index)
                        .ok_or("--operator-token-file requires a path")?,
                ));
            }
            Some("--allow-host") => {
                index += 1;
                let host = options
                    .get(index)
                    .and_then(|value| value.to_str())
                    .filter(|value| !value.is_empty())
                    .ok_or("--allow-host requires host:port")?;
                hosts.push(host.to_string());
            }
            Some("--allow-origin") => {
                index += 1;
                let origin = options
                    .get(index)
                    .and_then(|value| value.to_str())
                    .filter(|value| value.starts_with("http://") || value.starts_with("https://"))
                    .ok_or("--allow-origin requires an http(s) origin")?;
                origins.push(origin.to_string());
            }
            Some("--sector-plan") => {
                if plan.is_some() {
                    return Err("--sector-plan may be supplied only once".into());
                }
                index += 1;
                plan = Some(PathBuf::from(
                    options.get(index).ok_or("--sector-plan requires a path")?,
                ));
            }
            Some("--sector-revision") => {
                if revision.is_some() {
                    return Err("--sector-revision may be supplied only once".into());
                }
                index += 1;
                revision = Some(
                    options
                        .get(index)
                        .and_then(|value| value.to_str())
                        .and_then(|value| value.parse().ok())
                        .ok_or("--sector-revision requires a positive integer")?,
                );
            }
            Some("--cleanup-observation") => {
                if observation.is_some() {
                    return Err("--cleanup-observation may be supplied only once".into());
                }
                index += 1;
                observation = Some(PathBuf::from(
                    options
                        .get(index)
                        .ok_or("--cleanup-observation requires a path")?,
                ));
            }
            Some("--cleanup-policy") => {
                if policy.is_some() {
                    return Err("--cleanup-policy may be supplied only once".into());
                }
                index += 1;
                policy = Some(PathBuf::from(
                    options
                        .get(index)
                        .ok_or("--cleanup-policy requires a path")?,
                ));
            }
            Some("--cleanup-jobs") => {
                if cleanup_jobs.is_some() {
                    return Err("--cleanup-jobs may be supplied only once".into());
                }
                index += 1;
                cleanup_jobs = Some(PathBuf::from(
                    options.get(index).ok_or("--cleanup-jobs requires a path")?,
                ));
            }
            Some("--atlas-lobby") => {
                if atlas_context.lobby.is_some() {
                    return Err("Only one lobby may be configured".into());
                }
                index += 1;
                let path = options.get(index).ok_or("--atlas-lobby requires a path")?;
                let content = std::fs::read_to_string(path)
                    .map_err(|error| format!("Could not read lobby: {error}"))?;
                let lobby: AtlasLobby = serde_json::from_str(&content)
                    .map_err(|error| format!("Invalid lobby: {error}"))?;
                if lobby.world_id.trim().is_empty() || lobby.name.trim().is_empty() {
                    return Err("A lobby needs a world ID and a name".into());
                }
                atlas_context.lobby = Some(lobby);
            }
            Some("--atlas-sun" | "--lobby-sun") => {
                let target = if options[index] == "--atlas-sun" {
                    &mut atlas_context.sun
                } else {
                    &mut atlas_context.lobby_sun
                };
                if target.is_some() {
                    return Err("Duplicate sun observation path".into());
                }
                index += 1;
                *target = Some(PathBuf::from(
                    options.get(index).ok_or("A sun observation needs a path")?,
                ));
            }
            _ => return Err(USAGE.into()),
        }
        index += 1;
    }

    let sector = match (plan, revision) {
        (None, None) => None,
        (Some(plan), Some(revision)) => Some(Arc::new(compile_plan(&plan, revision)?)),
        _ => return Err("--sector-plan and --sector-revision must be supplied together".into()),
    };
    if let Some(lobby) = &atlas_context.lobby
        && sector
            .as_ref()
            .and_then(|map| map.world.as_ref())
            .is_some_and(|world| world.id == lobby.world_id)
    {
        return Err("Lobby and sector map must be separate worlds".into());
    }
    let cleanup = match (observation, policy) {
        (None, None) => None,
        (Some(observation), Some(policy)) => Some(CleanupSource {
            observation,
            policy,
        }),
        _ => {
            return Err(
                "--cleanup-observation and --cleanup-policy must be supplied together".into(),
            );
        }
    };
    let gates = match gates_file {
        None => Vec::new(),
        Some(path) => load_gates(&path, sector.as_deref())?,
    };
    Ok(LoadedOptions {
        sector,
        cleanup,
        cleanup_jobs,
        atlas_context,
        operator_token_file,
        hosts,
        origins,
        player_transfer,
        gates,
        auto_capacity,
    })
}

/// Load the operator credential. A missing file is created with a fresh
/// random token (create-new, never overwritten) so the operator console can
/// read it. An existing file must hold at least 32 non-space characters.
fn load_operator_token(path: &PathBuf) -> Result<String, String> {
    use heimdall_controller::token_file;
    use std::io::Read;
    match std::fs::File::open(path) {
        Ok(file) => {
            // L5-07 LOW: warn (once, at startup) when anyone else can read it.
            match token_file::readers_beyond_owner(path) {
                Ok(readers) if !readers.is_empty() => eprintln!(
                    "warning=operator-token-readable-by-others readers={} path={}",
                    readers.join(","),
                    path.display()
                ),
                Ok(_) => {}
                Err(error) => eprintln!(
                    "warning=operator-token-acl-unreadable error={} path={}",
                    error.kind(),
                    path.display()
                ),
            }
            let mut text = String::new();
            file.take(4096)
                .read_to_string(&mut text)
                .map_err(|error| format!("could not read operator token file: {error}"))?;
            let token = text.trim().to_string();
            if token.len() < MIN_OPERATOR_TOKEN_LEN || token.chars().any(char::is_whitespace) {
                return Err(format!(
                    "operator token must be at least {MIN_OPERATOR_TOKEN_LEN} non-space characters"
                ));
            }
            Ok(token)
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            let mut secret = [0u8; 32];
            bridge::fill_random(&mut secret)
                .map_err(|error| format!("could not generate operator token: {error}"))?;
            let token: String = secret.iter().map(|byte| format!("{byte:02x}")).collect();
            // Readable only by this account and SYSTEM from the first byte.
            token_file::create_private(path, token.as_bytes())
                .map_err(|error| format!("could not create operator token file: {error}"))?;
            Ok(token)
        }
        Err(error) => Err(format!("could not open operator token file: {error}")),
    }
}

fn read_cleanup_job_set(path: &PathBuf) -> Result<CleanupJobSet, String> {
    let text = std::fs::read_to_string(path).map_err(|error| {
        format!(
            "could not read cleanup job definitions {}: {error}",
            path.display()
        )
    })?;
    let jobs: CleanupJobSet = serde_json::from_str(&text)
        .map_err(|error| format!("cleanup job definitions are invalid: {error}"))?;
    jobs.validate()
        .map_err(|error| format!("cleanup job definitions are invalid: {error:?}"))?;
    Ok(jobs)
}

fn read_cleanup_observation(path: &PathBuf) -> Result<CleanupObservation, String> {
    let text = std::fs::read_to_string(path).map_err(|error| {
        format!(
            "could not read cleanup observation {}: {error}",
            path.display()
        )
    })?;
    let observation: CleanupObservation = serde_json::from_str(&text)
        .map_err(|error| format!("cleanup observation is invalid: {error}"))?;
    observation
        .validate()
        .map_err(|error| format!("cleanup observation is invalid: {error}"))?;
    Ok(observation)
}

fn run_cleanup_tick(rest: &[OsString]) -> Result<(), String> {
    let [database, cluster, jobs_path, observation_path, options @ ..] = rest else {
        return Err(USAGE.into());
    };
    let cluster = ClusterId(
        cluster
            .to_str()
            .and_then(parse_id)
            .ok_or("cluster ID must be 32 hexadecimal digits and nonzero")?,
    );
    let mut now = now_unix_ms();
    let mut history = CLEANUP_HISTORY_LIMIT;
    let mut index = 0;
    while index < options.len() {
        match options[index].to_str() {
            Some("--now") => {
                index += 1;
                now = options
                    .get(index)
                    .and_then(|value| value.to_str())
                    .and_then(|value| value.parse().ok())
                    .ok_or("--now requires a Unix millisecond timestamp")?;
            }
            Some("--history") => {
                index += 1;
                history = options
                    .get(index)
                    .and_then(|value| value.to_str())
                    .and_then(|value| value.parse().ok())
                    .filter(|value: &usize| *value > 0)
                    .ok_or("--history requires a positive integer")?;
            }
            _ => return Err(USAGE.into()),
        }
        index += 1;
    }

    let jobs_path = PathBuf::from(jobs_path);
    let observation_path = PathBuf::from(observation_path);
    let jobs = read_cleanup_job_set(&jobs_path)?;
    let observation = read_cleanup_observation(&observation_path)?;
    let cluster_text = format!("{:032x}", cluster.0);
    if observation.cluster_id != cluster_text {
        return Err("cleanup observation cluster does not match the Controller cluster".into());
    }
    let mut store = AuthorityStore::open(&PathBuf::from(database), cluster)
        .map_err(|error| format!("could not open authority database: {error:?}"))?;
    store
        .cleanup_apply_job_set(&jobs, now)
        .map_err(|error| format!("could not import cleanup job definitions: {error:?}"))?;
    let result = store
        .cleanup_run_tick(&observation, now, history)
        .map_err(|error| format!("cleanup tick failed: {error:?}"))?;
    println!(
        "{}",
        serde_json::to_string_pretty(&result)
            .map_err(|error| format!("could not render cleanup tick result: {error}"))?
    );
    Ok(())
}

fn compile_plan(plan: &PathBuf, revision: u64) -> Result<CompiledMap, String> {
    let input = std::fs::read_to_string(plan)
        .map_err(|error| format!("could not read sector plan {}: {error}", plan.display()))?;
    let compiled = compile_json(&input, revision).map_err(|errors| {
        let details = errors
            .iter()
            .map(|error| format!("{} {}: {}", error.code, error.path, error.message))
            .collect::<Vec<_>>()
            .join("; ");
        format!("sector plan is invalid: {details}")
    })?;
    for warning in compiled.warnings {
        eprintln!(
            "sector warning {} {}: {}",
            warning.code, warning.path, warning.message
        );
    }
    Ok(compiled.map)
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> ExitCode {
    match run().await {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("{error}");
            ExitCode::FAILURE
        }
    }
}

async fn run() -> Result<(), String> {
    let args: Vec<_> = std::env::args_os().skip(1).collect();
    let Some((command, rest)) = args.split_first() else {
        return Err(USAGE.into());
    };
    if command == "tick" {
        return run_cleanup_tick(rest);
    }
    if command != "serve" {
        return Err("the Controller supports only serve and tick commands".into());
    }
    let [address, database, cluster, options @ ..] = rest else {
        return Err(USAGE.into());
    };
    let address: SocketAddr = address
        .to_str()
        .and_then(|value| value.parse().ok())
        .ok_or("invalid listen address")?;
    if !address.ip().is_loopback() {
        return Err("the diagnostic Controller requires a loopback listen address".into());
    }
    let cluster = ClusterId(
        cluster
            .to_str()
            .and_then(parse_id)
            .ok_or("cluster ID must be 32 hexadecimal digits and nonzero")?,
    );
    let listener = TcpListener::bind(address)
        .await
        .map_err(|error| format!("could not bind Controller: {error}"))?;
    let mut store = AuthorityStore::open(&PathBuf::from(database), cluster)
        .map_err(|error| format!("could not open authority database: {error:?}"))?;
    let cluster_text = format!("{:032x}", cluster.0);
    let loaded = load_options(options)?;
    if let Some(path) = &loaded.cleanup_jobs {
        let jobs = read_cleanup_job_set(path)?;
        store
            .cleanup_apply_job_set(&jobs, now_unix_ms())
            .map_err(|error| format!("could not import cleanup job definitions: {error:?}"))?;
    }
    let operator_token = loaded
        .operator_token_file
        .as_ref()
        .map(load_operator_token)
        .transpose()?;
    let local = listener.local_addr().map_err(|error| error.to_string())?;
    let mut hosts = vec![
        format!("127.0.0.1:{}", local.port()),
        format!("localhost:{}", local.port()),
        format!("[::1]:{}", local.port()),
    ];
    hosts.extend(loaded.hosts);
    let current = store
        .current_enrollments()
        .map_err(|error| format!("could not load node enrollments: {error:?}"))?;
    let gate = Arc::new(Gate::new(
        cluster,
        operator_token.as_deref(),
        hosts,
        loaded.origins,
        current,
    ));
    let health_cache = Arc::new(HealthCache::default());
    if store.check_database().is_ok() {
        health_cache.record_ok(now_unix_ms());
    }
    let (pending, worker) = mpsc::channel(QUEUE_CAPACITY);
    let worker = std::thread::Builder::new()
        .name("heimdall-authority-store".into())
        .spawn(move || read_loop(store, cluster, worker))
        .map_err(|error| error.to_string())?;
    // L2-11: the terrain reset filters cells to the node's own sector with this plan.
    let terrain_sector = loaded.sector.clone();
    let lobby_enabled = loaded.player_transfer;
    let service = Service {
        pending,
        cluster: cluster_text,
        sector: loaded.sector,
        cleanup: loaded.cleanup,
        atlas_context: loaded.atlas_context,
        previews: Arc::new(Semaphore::new(PREVIEW_CONCURRENCY)),
        health: health_cache,
        gate: gate.clone(),
        player_transfer: loaded.player_transfer,
        policy: Arc::new(std::sync::Mutex::new(
            heimdall_controller::auto_grant::Policy::new(
                loaded.player_transfer,
                loaded.gates.clone(),
                loaded.auto_capacity,
            ),
        )),
        trackers: Arc::new(std::sync::Mutex::new(TrackerBook::default())),
    };
    let prober = tokio::spawn(probe_health(service.clone()));
    let router = Router::new()
        .route("/health", get(health))
        .route("/v1/authority/{id}", get(grid))
        .route("/v1/authority/{id}/activation", get(activation))
        .route("/v1/authority/{id}/offer", get(offer))
        .route(
            "/v1/authority/{id}/holds",
            get(grid_holds).post(report_hold),
        )
        .route("/v1/authority/{id}/kind", axum::routing::put(set_kind))
        .route("/v1/players/register", post(register_players))
        .route("/v1/holds", get(holds))
        .route("/v1/holds/{hold}", get(hold_detail))
        .route("/v1/holds/{hold}/resolve", post(resolve_hold))
        .route("/v1/nodes/{node}/revoke", post(revoke))
        .route("/v1/reservations/{node}", get(reservations))
        .route("/v1/nodes/{node}/arrivals", get(arrivals))
        .route("/v1/sector", get(sector_map))
        .route("/v1/route", get(route))
        .route("/v1/travel/observe", post(travel_observe))
        .route("/v1/transfers/intent", post(transfer_intent))
        .route("/v1/authority/{id}/auto-grant", post(auto_grant))
        .route("/v1/auto-grant", get(auto_grant_status))
        .route("/v1/gates/{id}", get(gate_destination))
        .route(
            "/v1/nodes/{node}/draining",
            axum::routing::put(set_draining),
        )
        .route("/v1/atlas", get(atlas))
        .route("/v1/cleanup/preview", get(cleanup_preview))
        .route("/v1/cleanup/jobs", get(cleanup_jobs_status))
        .route(
            "/v1/nodes/enroll",
            post(enroll).layer(DefaultBodyLimit::max(ENROLL_BODY_LIMIT)),
        )
        .route(
            "/v1/authority/{id}/commands",
            post(transfer_command).layer(DefaultBodyLimit::max(COMMAND_BODY_LIMIT)),
        )
        .with_state(service.clone())
        .merge(heimdall_controller::backup::routes(
            heimdall_controller::backup::BackupConfig::from_env(PathBuf::from(database)),
            gate.clone(),
        ))
        .merge(heimdall_controller::refresh::routes(
            &heimdall_controller::backup::BackupConfig::from_env(PathBuf::from(database)),
            gate.clone(),
        ))
        // L4-27: view and sync distance, applied by the host at each server's start.
        .merge(heimdall_controller::distance_settings::routes(
            gate.clone(),
            std::path::Path::new(database),
        ))
        // L1-18: backup settings and the scheduler loop (BACKUP-SCHEDULES.md §1, §6).
        .merge(heimdall_controller::backup_schedule::routes(
            gate.clone(),
            std::path::Path::new(database),
            heimdall_controller::backup::BackupConfig::from_env(PathBuf::from(database))
                .vaults()
                .into_iter()
                .map(|(node, _)| node)
                .collect(),
        ))
        .merge(heimdall_controller::terrain::routes(
            &heimdall_controller::backup::BackupConfig::from_env(PathBuf::from(database)),
            gate.clone(),
            terrain_sector,
        ))
        .merge(heimdall_controller::commands::routes(
            gate.clone(),
            std::path::Path::new(database),
        )?)
        .merge(heimdall_controller::panel_settings::routes(
            gate.clone(),
            std::path::Path::new(database),
        )?)
        .merge(heimdall_controller::registry::routes(
            gate.clone(),
            std::path::Path::new(database),
        )?)
        .merge(heimdall_controller::chat::routes(
            gate.clone(),
            std::path::Path::new(database),
        )?)
        .merge(heimdall_controller::presence::routes(gate.clone()))
        // L8 A1: the arcade wallet, in its own arcade.db beside the authority database.
        .merge(heimdall_controller::arcade_http::routes(
            gate.clone(),
            std::path::Path::new(database),
        )?)
        .merge(heimdall_controller::lobby::routes(
            gate.clone(),
            std::path::Path::new(database),
            lobby_enabled,
        ))
        // Applied after the merge so every route gets the same checks. The
        // last layer runs first: Host/Origin, then the body gate.
        .layer(middleware::from_fn_with_state(gate.clone(), body_gate))
        .layer(middleware::from_fn_with_state(gate, host_and_origin));
    drop(service);

    println!("listening={local}");
    serve(listener, router).await;
    prober.abort();
    let _ = prober.await;
    worker.join().map_err(|_| "authority read worker failed")?;
    Ok(())
}
