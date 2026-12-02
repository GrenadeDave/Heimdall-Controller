//! L5 routes: ranks, bans, MOTD and audit for the operator; authorize,
//! outcome, rank lookup, bans and MOTD for a node session (the
//! `Heimdall.Native.Commands` plugin). See `heimdall/COMMANDS.md`.
//!
//! Authentication uses the Controller's [`Gate`]. The Host/Origin layer is
//! applied by `main.rs` after this router is merged. Store work runs on the
//! blocking pool, never on the async runtime.

#[path = "commands_http_kits.rs"]
mod kits_http;
#[path = "commands_http_welcome.rs"]
mod welcome_http;

use super::store::{AuthorizeRequest, Ban, Caller, CommandStore, CommandStoreError};
use super::{
    CATALOG, Level, Rank, assignable_subject, custom_rank, ext, extension_name, pve, settings,
    spec, valid_rank_name, valid_request_id, valid_subject,
};
use crate::bridge::{Gate, Principal, Refusal};
use axum::body::Bytes;
use axum::extract::{DefaultBodyLimit, Path as UrlPath, Query, State};
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post, put};
use axum::{Json, Router};
use serde::Deserialize;
use serde_json::{Value, json};
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

/// Body cap for every command route.
pub const BODY_LIMIT: usize = 16 * 1024;
/// Slice H: a node's whole spawn-point list (up to 256 points and 64 events).
pub const RESPAWN_BODY_LIMIT: usize = 128 * 1024;
/// How long one store operation may take before the route answers 504.
const STORE_LIMIT: Duration = Duration::from_secs(3);
/// Test override for `STORE_LIMIT`, in milliseconds (1000 to 120000). The route
/// tests set it high so a loaded machine slows them down instead of turning a
/// committed write into a 504 plus a retry (L5-12). Unset in production.
pub const STORE_LIMIT_ENV: &str = "HEIMDALL_COMMANDS_STORE_LIMIT_MS";
const MAX_ARGUMENTS: usize = 16;
const MAX_ARGUMENT_CHARS: usize = 256;
const MAX_TARGET_CHARS: usize = 128;
const MAX_DETAIL_CHARS: usize = 512;
const MAX_MOTD_CHARS: usize = 1024;
const MAX_REASON_CHARS: usize = 256;

struct Shared {
    gate: Arc<Gate>,
    store: Mutex<CommandStore>,
    /// L5-18: first joins and tutorial flags, in `welcome.db` beside the database.
    welcome: Mutex<super::welcome::WelcomeStore>,
}

type Reply = Result<(StatusCode, Value), (StatusCode, Value)>;

/// Open the v7 tables on the Controller's database and build the router.
/// The database must already be at schema v6 or later (the authority store
/// opens it first).
pub fn routes(gate: Arc<Gate>, database: &Path) -> Result<Router, String> {
    let store = CommandStore::open(database)
        .map_err(|error| format!("could not open the command store: {error:?}"))?;
    let welcome_path = database.with_file_name(super::welcome::FILE_NAME);
    let welcome = super::welcome::WelcomeStore::open(&welcome_path)
        .map_err(|error| format!("could not open {}: {error:?}", welcome_path.display()))?;
    let shared = Arc::new(Shared {
        gate,
        store: Mutex::new(store),
        welcome: Mutex::new(welcome),
    });
    Ok(Router::new()
        .route("/v1/commands/catalog", get(catalog))
        .route("/v1/commands/ranks", get(list_ranks))
        .route(
            "/v1/commands/ranks/{name}",
            put(put_rank).delete(delete_rank),
        )
        .route(
            "/v1/commands/subjects/{subject}/rank",
            put(assign).delete(unassign),
        )
        .route("/v1/commands/rank/{subject}", get(rank_lookup))
        .route("/v1/commands/capabilities/{subject}", get(capabilities))
        .route("/v1/commands/bans", get(list_bans))
        .route(
            "/v1/commands/bans/{subject}",
            put(put_ban).delete(delete_ban),
        )
        .route(
            "/v1/respawn/points",
            get(list_respawn_points)
                .post(report_respawn_points)
                .layer(DefaultBodyLimit::max(RESPAWN_BODY_LIMIT)),
        )
        .route(
            "/v1/respawn/points/{node}/{block}",
            axum::routing::delete(revoke_respawn_point),
        )
        .route("/v1/commands/mutes", get(list_mutes))
        .route(
            "/v1/commands/mutes/{subject}",
            put(put_mute).delete(delete_mute),
        )
        .route("/v1/commands/motd", get(get_motd).put(put_motd))
        .route("/v1/commands/settings", get(get_settings))
        .route("/v1/commands/settings/{key}", put(put_setting))
        .route("/v1/pve/status", get(pve_status))
        .route(
            "/v1/commands/restart-request",
            get(get_restart_request).delete(clear_restart_request),
        )
        .route("/v1/commands/audit", get(audit))
        .route("/v1/commands/extensions", post(register_extensions))
        .route("/v1/commands/authorize", post(authorize))
        .route("/v1/commands/outcome", post(outcome))
        .route("/v1/commands/node-warning", post(node_warning))
        .merge(kits_http::routes())
        .merge(welcome_http::routes())
        .layer(DefaultBodyLimit::max(BODY_LIMIT))
        .with_state(shared))
}

fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|elapsed| i64::try_from(elapsed.as_millis()).unwrap_or(i64::MAX))
        .unwrap_or(0)
}

fn coded(status: StatusCode, code: &str) -> (StatusCode, Value) {
    (status, json!({ "error": code }))
}

fn refusal(refusal: Refusal) -> (StatusCode, Value) {
    coded(
        StatusCode::from_u16(refusal.status).unwrap_or(StatusCode::FORBIDDEN),
        refusal.code,
    )
}

fn respond(reply: Reply) -> Response {
    let (status, body) = reply.unwrap_or_else(|error| error);
    let mut response = (status, Json(body)).into_response();
    response.headers_mut().insert(
        header::CACHE_CONTROL,
        header::HeaderValue::from_static("no-store"),
    );
    if status == StatusCode::UNAUTHORIZED {
        response.headers_mut().insert(
            header::WWW_AUTHENTICATE,
            header::HeaderValue::from_static("Bearer"),
        );
    }
    response
}

fn principal(shared: &Shared, headers: &HeaderMap) -> Result<Principal, (StatusCode, Value)> {
    let authorization = headers
        .get(header::AUTHORIZATION)
        .and_then(|value| value.to_str().ok());
    shared.gate.authenticate(authorization).map_err(refusal)
}

fn operator(shared: &Shared, headers: &HeaderMap) -> Result<(), (StatusCode, Value)> {
    match principal(shared, headers)? {
        Principal::Operator => Ok(()),
        Principal::Node(_) => Err(refusal(Refusal::OPERATOR_REQUIRED)),
    }
}

fn node(shared: &Shared, headers: &HeaderMap) -> Result<Caller, (StatusCode, Value)> {
    match principal(shared, headers)? {
        Principal::Node(session) => Ok(Caller {
            node: Some(session.node.as_str().to_string()),
            session: Some(format!("{:032x}", session.id.0.get())),
        }),
        Principal::Operator => Err(refusal(Refusal::NODE_REQUIRED)),
    }
}

/// Operator or node: read-only routes both need.
fn any(shared: &Shared, headers: &HeaderMap) -> Result<(), (StatusCode, Value)> {
    principal(shared, headers).map(|_| ())
}

fn store_error(error: CommandStoreError) -> (StatusCode, Value) {
    match error {
        CommandStoreError::UnknownRank => coded(StatusCode::NOT_FOUND, "unknown-rank"),
        CommandStoreError::UnknownCommand => coded(StatusCode::BAD_REQUEST, "unknown-command"),
        CommandStoreError::UnknownSpawnPoint => coded(StatusCode::NOT_FOUND, "unknown-spawn-point"),
        CommandStoreError::RankInUse => coded(StatusCode::CONFLICT, "rank-in-use"),
        CommandStoreError::UnknownRequest => coded(StatusCode::NOT_FOUND, "unknown-request"),
        CommandStoreError::RequestConflict => coded(StatusCode::CONFLICT, "request-conflict"),
        CommandStoreError::WrongNode => coded(StatusCode::FORBIDDEN, "wrong-node"),
        CommandStoreError::NotAllowed => coded(StatusCode::CONFLICT, "not-allowed"),
        CommandStoreError::OutcomeConflict => coded(StatusCode::CONFLICT, "outcome-conflict"),
        CommandStoreError::MissingTarget => coded(StatusCode::CONFLICT, "missing-target"),
        CommandStoreError::UnknownKit => coded(StatusCode::NOT_FOUND, "unknown-kit"),
        CommandStoreError::KitConflict => coded(StatusCode::CONFLICT, "kit-revision-conflict"),
        CommandStoreError::CatalogFull => coded(StatusCode::CONFLICT, "kit-catalog-full"),
        CommandStoreError::UnknownClaim => coded(StatusCode::NOT_FOUND, "unknown-claim"),
        CommandStoreError::Sql(rusqlite::Error::SqliteFailure(failure, _))
            if failure.code == rusqlite::ErrorCode::DatabaseBusy =>
        {
            coded(StatusCode::SERVICE_UNAVAILABLE, "store-busy")
        }
        _ => coded(StatusCode::INTERNAL_SERVER_ERROR, "internal"),
    }
}

/// `STORE_LIMIT`, or the test override when it is set and in range.
fn store_limit() -> Duration {
    static LIMIT: std::sync::OnceLock<Duration> = std::sync::OnceLock::new();
    *LIMIT.get_or_init(|| {
        std::env::var(STORE_LIMIT_ENV)
            .ok()
            .and_then(|text| text.trim().parse::<u64>().ok())
            .filter(|ms| (1000..=120_000).contains(ms))
            .map(Duration::from_millis)
            .unwrap_or(STORE_LIMIT)
    })
}

/// Run one store operation on the blocking pool with a deadline.
async fn with_store<T, F>(shared: &Arc<Shared>, work: F) -> Result<T, (StatusCode, Value)>
where
    T: Send + 'static,
    F: FnOnce(&mut CommandStore) -> Result<T, CommandStoreError> + Send + 'static,
{
    let shared = shared.clone();
    let task = tokio::task::spawn_blocking(move || {
        let mut store = shared
            .store
            .lock()
            .map_err(|_| coded(StatusCode::INTERNAL_SERVER_ERROR, "internal"))?;
        work(&mut store).map_err(store_error)
    });
    match tokio::time::timeout(store_limit(), task).await {
        Ok(Ok(result)) => result,
        Ok(Err(_)) => Err(coded(StatusCode::INTERNAL_SERVER_ERROR, "internal")),
        // A timed-out write may still commit; a retry with the same request
        // ID replays it.
        Err(_) => Err(coded(StatusCode::GATEWAY_TIMEOUT, "store-timeout")),
    }
}

fn parse<T: for<'de> Deserialize<'de>>(body: &Bytes, code: &str) -> Result<T, (StatusCode, Value)> {
    serde_json::from_slice(body).map_err(|_| coded(StatusCode::BAD_REQUEST, code))
}

fn rank_json(rank: &Rank) -> Value {
    json!({
        "name": rank.name,
        "base": rank.base.name(),
        "builtin": rank.is_builtin(),
        "grants": rank.grants,
        "denies": rank.denies,
        "commands": rank.allowed_commands(),
    })
}

// ---- shared reads ----------------------------------------------------------

async fn catalog(State(shared): State<Arc<Shared>>, headers: HeaderMap) -> Response {
    if let Err(error) = any(&shared, &headers) {
        return respond(Err(error));
    }
    let commands: Vec<Value> = CATALOG
        .iter()
        .map(|spec| {
            json!({
                "name": spec.name,
                "level": spec.level.name(),
                "targetsPlayer": spec.targets_player,
                "internal": spec.internal,
                "usage": spec.usage,
                "summary": spec.summary,
            })
        })
        .collect();
    respond(
        with_store(&shared, move |store| {
            let extensions = store.extensions_json()?;
            Ok((
                StatusCode::OK,
                json!({
                    "schema": "heimdall.command-catalog.v1",
                    "commands": commands,
                    "extensions": extensions,
                }),
            ))
        })
        .await,
    )
}

async fn rank_lookup(
    State(shared): State<Arc<Shared>>,
    headers: HeaderMap,
    UrlPath(subject): UrlPath<String>,
) -> Response {
    if let Err(error) = any(&shared, &headers) {
        return respond(Err(error));
    }
    if !valid_subject(&subject) {
        return respond(Err(coded(StatusCode::BAD_REQUEST, "invalid-subject")));
    }
    let now = now_ms();
    respond(
        with_store(&shared, move |store| {
            let rank = store.effective_rank(&subject)?;
            let banned = store.ban(&subject, now)?.is_some();
            let muted = store.mute(&subject, now)?.is_some();
            Ok((
                StatusCode::OK,
                json!({
                    "schema": "heimdall.command-rank.v1",
                    "subject": subject,
                    "rank": rank.name,
                    "base": rank.base.name(),
                    "commands": rank.allowed_commands(),
                    "banned": banned,
                    "muted": muted,
                }),
            ))
        })
        .await,
    )
}

/// L5-19 (COMMANDS.md §24.1): what a player may run on the calling node.
/// Node only: extension commands are the caller's own registrations.
async fn capabilities(
    State(shared): State<Arc<Shared>>,
    headers: HeaderMap,
    UrlPath(subject): UrlPath<String>,
) -> Response {
    let caller = match node(&shared, &headers) {
        Ok(caller) => caller,
        Err(error) => return respond(Err(error)),
    };
    if !assignable_subject(&subject) || subject == super::CONSOLE {
        return respond(Err(coded(StatusCode::BAD_REQUEST, "invalid-subject")));
    }
    let node = caller.node.unwrap_or_default();
    let now = now_ms();
    respond(
        with_store(&shared, move |store| {
            Ok((StatusCode::OK, store.capabilities(&node, &subject, now)?))
        })
        .await,
    )
}

async fn list_bans(State(shared): State<Arc<Shared>>, headers: HeaderMap) -> Response {
    if let Err(error) = any(&shared, &headers) {
        return respond(Err(error));
    }
    let now = now_ms();
    respond(
        with_store(&shared, move |store| {
            let bans: Vec<Value> = store.bans(now)?.iter().map(Ban::to_json).collect();
            Ok((
                StatusCode::OK,
                json!({"schema": "heimdall.command-bans.v1", "bans": bans}),
            ))
        })
        .await,
    )
}

async fn get_motd(State(shared): State<Arc<Shared>>, headers: HeaderMap) -> Response {
    if let Err(error) = any(&shared, &headers) {
        return respond(Err(error));
    }
    respond(
        with_store(&shared, |store| {
            Ok((StatusCode::OK, json!({"motd": store.motd()?})))
        })
        .await,
    )
}

// ---- operator --------------------------------------------------------------

async fn list_ranks(State(shared): State<Arc<Shared>>, headers: HeaderMap) -> Response {
    if let Err(error) = operator(&shared, &headers) {
        return respond(Err(error));
    }
    respond(
        with_store(&shared, |store| {
            let builtin: Vec<Value> = Level::ALL
                .iter()
                .map(|level| rank_json(&Rank::builtin(*level)))
                .collect();
            let custom: Vec<Value> = store.custom_ranks()?.iter().map(rank_json).collect();
            let assignments: Vec<Value> = store
                .assignments()?
                .into_iter()
                .map(|(subject, rank, at)| {
                    json!({"subject": subject, "rank": rank, "updatedUnixMs": at.to_string()})
                })
                .collect();
            Ok((
                StatusCode::OK,
                json!({
                    "schema": "heimdall.command-ranks.v1",
                    "default": "player",
                    "builtin": builtin,
                    "custom": custom,
                    "assignments": assignments,
                }),
            ))
        })
        .await,
    )
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RankBody {
    base: String,
    #[serde(default)]
    grants: Vec<String>,
    #[serde(default)]
    denies: Vec<String>,
}

async fn put_rank(
    State(shared): State<Arc<Shared>>,
    headers: HeaderMap,
    UrlPath(name): UrlPath<String>,
    body: Bytes,
) -> Response {
    if let Err(error) = operator(&shared, &headers) {
        return respond(Err(error));
    }
    let request: RankBody = match parse(&body, "invalid-rank") {
        Ok(request) => request,
        Err(error) => return respond(Err(error)),
    };
    let rank = match custom_rank(&name, &request.base, &request.grants, &request.denies) {
        Ok(rank) => rank,
        Err(refused) => return respond(Err(coded(StatusCode::BAD_REQUEST, refused.code()))),
    };
    let now = now_ms();
    respond(
        with_store(&shared, move |store| {
            let created = store.put_rank(&rank, now)?;
            Ok((
                if created {
                    StatusCode::CREATED
                } else {
                    StatusCode::OK
                },
                rank_json(&rank),
            ))
        })
        .await,
    )
}

async fn delete_rank(
    State(shared): State<Arc<Shared>>,
    headers: HeaderMap,
    UrlPath(name): UrlPath<String>,
) -> Response {
    if let Err(error) = operator(&shared, &headers) {
        return respond(Err(error));
    }
    if Level::parse(&name).is_some() {
        return respond(Err(coded(StatusCode::CONFLICT, "builtin-rank")));
    }
    if !valid_rank_name(&name) {
        return respond(Err(coded(StatusCode::BAD_REQUEST, "invalid-rank-name")));
    }
    let now = now_ms();
    respond(
        with_store(&shared, move |store| {
            store.delete_rank(&name, now)?;
            Ok((StatusCode::OK, json!({"deleted": name})))
        })
        .await,
    )
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct AssignBody {
    rank: String,
}

async fn assign(
    State(shared): State<Arc<Shared>>,
    headers: HeaderMap,
    UrlPath(subject): UrlPath<String>,
    body: Bytes,
) -> Response {
    if let Err(error) = operator(&shared, &headers) {
        return respond(Err(error));
    }
    if !assignable_subject(&subject) {
        return respond(Err(coded(StatusCode::BAD_REQUEST, "invalid-subject")));
    }
    let request: AssignBody = match parse(&body, "invalid-assignment") {
        Ok(request) => request,
        Err(error) => return respond(Err(error)),
    };
    if !valid_rank_name(&request.rank) {
        return respond(Err(coded(StatusCode::BAD_REQUEST, "invalid-rank-name")));
    }
    let now = now_ms();
    respond(
        with_store(&shared, move |store| {
            store.assign(&subject, &request.rank, now)?;
            let rank = store.effective_rank(&subject)?;
            Ok((
                StatusCode::OK,
                json!({"subject": subject, "rank": rank.name, "commands": rank.allowed_commands()}),
            ))
        })
        .await,
    )
}

async fn unassign(
    State(shared): State<Arc<Shared>>,
    headers: HeaderMap,
    UrlPath(subject): UrlPath<String>,
) -> Response {
    if let Err(error) = operator(&shared, &headers) {
        return respond(Err(error));
    }
    if !valid_subject(&subject) {
        return respond(Err(coded(StatusCode::BAD_REQUEST, "invalid-subject")));
    }
    let now = now_ms();
    respond(
        with_store(&shared, move |store| {
            let removed = store.unassign(&subject, now)?;
            Ok((
                StatusCode::OK,
                json!({"subject": subject, "removed": removed, "rank": "player"}),
            ))
        })
        .await,
    )
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct BanBody {
    reason: String,
    #[serde(default)]
    expires_unix_ms: Option<String>,
}

async fn put_ban(
    State(shared): State<Arc<Shared>>,
    headers: HeaderMap,
    UrlPath(subject): UrlPath<String>,
    body: Bytes,
) -> Response {
    if let Err(error) = operator(&shared, &headers) {
        return respond(Err(error));
    }
    if !assignable_subject(&subject) || subject == super::CONSOLE {
        return respond(Err(coded(StatusCode::BAD_REQUEST, "invalid-subject")));
    }
    let request: BanBody = match parse(&body, "invalid-ban") {
        Ok(request) => request,
        Err(error) => return respond(Err(error)),
    };
    if request.reason.chars().count() > MAX_REASON_CHARS {
        return respond(Err(coded(StatusCode::BAD_REQUEST, "invalid-ban")));
    }
    let expires = match request.expires_unix_ms.as_deref().map(str::parse::<i64>) {
        None => None,
        Some(Ok(value)) if value > 0 => Some(value),
        Some(_) => return respond(Err(coded(StatusCode::BAD_REQUEST, "invalid-ban"))),
    };
    let ban = Ban {
        subject,
        reason: request.reason,
        banned_by: "operator".into(),
        request_id: None,
        created_unix_ms: now_ms(),
        expires_unix_ms: expires,
    };
    respond(
        with_store(&shared, move |store| {
            store.put_ban(&ban)?;
            Ok((StatusCode::OK, ban.to_json()))
        })
        .await,
    )
}

async fn delete_ban(
    State(shared): State<Arc<Shared>>,
    headers: HeaderMap,
    UrlPath(subject): UrlPath<String>,
) -> Response {
    if let Err(error) = operator(&shared, &headers) {
        return respond(Err(error));
    }
    if !valid_subject(&subject) {
        return respond(Err(coded(StatusCode::BAD_REQUEST, "invalid-subject")));
    }
    let now = now_ms();
    respond(
        with_store(&shared, move |store| {
            let removed = store.delete_ban(&subject, now)?;
            Ok((
                StatusCode::OK,
                json!({"subject": subject, "removed": removed}),
            ))
        })
        .await,
    )
}

// ---- mutes (slice D): the chat bus refuses a muted author ------------------

async fn list_mutes(State(shared): State<Arc<Shared>>, headers: HeaderMap) -> Response {
    if let Err(error) = any(&shared, &headers) {
        return respond(Err(error));
    }
    let now = now_ms();
    respond(
        with_store(&shared, move |store| {
            let mutes: Vec<Value> = store.mutes(now)?.iter().map(Ban::to_mute_json).collect();
            Ok((
                StatusCode::OK,
                json!({"schema": "heimdall.command-mutes.v1", "mutes": mutes}),
            ))
        })
        .await,
    )
}

async fn put_mute(
    State(shared): State<Arc<Shared>>,
    headers: HeaderMap,
    UrlPath(subject): UrlPath<String>,
    body: Bytes,
) -> Response {
    if let Err(error) = operator(&shared, &headers) {
        return respond(Err(error));
    }
    if !assignable_subject(&subject) || subject == super::CONSOLE {
        return respond(Err(coded(StatusCode::BAD_REQUEST, "invalid-subject")));
    }
    let request: BanBody = match parse(&body, "invalid-mute") {
        Ok(request) => request,
        Err(error) => return respond(Err(error)),
    };
    if request.reason.chars().count() > MAX_REASON_CHARS {
        return respond(Err(coded(StatusCode::BAD_REQUEST, "invalid-mute")));
    }
    let expires = match request.expires_unix_ms.as_deref().map(str::parse::<i64>) {
        None => None,
        Some(Ok(value)) if value > 0 => Some(value),
        Some(_) => return respond(Err(coded(StatusCode::BAD_REQUEST, "invalid-mute"))),
    };
    let mute = Ban {
        subject,
        reason: request.reason,
        banned_by: "operator".into(),
        request_id: None,
        created_unix_ms: now_ms(),
        expires_unix_ms: expires,
    };
    respond(
        with_store(&shared, move |store| {
            store.put_mute(&mute)?;
            Ok((StatusCode::OK, mute.to_mute_json()))
        })
        .await,
    )
}

async fn delete_mute(
    State(shared): State<Arc<Shared>>,
    headers: HeaderMap,
    UrlPath(subject): UrlPath<String>,
) -> Response {
    if let Err(error) = operator(&shared, &headers) {
        return respond(Err(error));
    }
    if !valid_subject(&subject) {
        return respond(Err(coded(StatusCode::BAD_REQUEST, "invalid-subject")));
    }
    let now = now_ms();
    respond(
        with_store(&shared, move |store| {
            let removed = store.delete_mute(&subject, now)?;
            Ok((
                StatusCode::OK,
                json!({"subject": subject, "removed": removed}),
            ))
        })
        .await,
    )
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct MotdBody {
    motd: String,
}

async fn put_motd(State(shared): State<Arc<Shared>>, headers: HeaderMap, body: Bytes) -> Response {
    if let Err(error) = operator(&shared, &headers) {
        return respond(Err(error));
    }
    let request: MotdBody = match parse(&body, "invalid-motd") {
        Ok(request) => request,
        Err(error) => return respond(Err(error)),
    };
    if request.motd.chars().count() > MAX_MOTD_CHARS {
        return respond(Err(coded(StatusCode::BAD_REQUEST, "invalid-motd")));
    }
    let now = now_ms();
    respond(
        with_store(&shared, move |store| {
            store.set_motd(&request.motd, now)?;
            Ok((StatusCode::OK, json!({"motd": request.motd})))
        })
        .await,
    )
}

#[derive(Deserialize)]
struct AuditQuery {
    after: Option<i64>,
    limit: Option<i64>,
}

async fn audit(
    State(shared): State<Arc<Shared>>,
    headers: HeaderMap,
    Query(query): Query<AuditQuery>,
) -> Response {
    if let Err(error) = operator(&shared, &headers) {
        return respond(Err(error));
    }
    let after = query.after.unwrap_or(0).max(0);
    let limit = query.limit.unwrap_or(100);
    respond(
        with_store(&shared, move |store| {
            let entries = store.audit_page(after, limit)?;
            let next = entries
                .last()
                .and_then(|entry| entry["seq"].as_str())
                .map(str::to_string);
            Ok((
                StatusCode::OK,
                json!({"schema": "heimdall.command-audit.v1", "entries": entries, "next": next}),
            ))
        })
        .await,
    )
}

// ---- node ------------------------------------------------------------------

#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct AuthorizeBody {
    schema: String,
    request_id: String,
    actor: String,
    command: String,
    #[serde(default)]
    target: Option<String>,
    #[serde(default)]
    target_subject: Option<String>,
    #[serde(default)]
    arguments: Vec<String>,
    /// L7: `panel` for requests from the in-game player panel; absent for chat.
    #[serde(default)]
    origin: Option<String>,
}

/// Longest `origin` an authorize body may carry: `[a-z][a-z0-9-]*`.
pub const MAX_ORIGIN_CHARS: usize = 16;

pub const AUTHORIZE_SCHEMA: &str = "heimdall.command-authorize.v1";
pub const OUTCOME_SCHEMA: &str = "heimdall.command-outcome-report.v1";

fn invalid(field: &str) -> (StatusCode, Value) {
    (
        StatusCode::BAD_REQUEST,
        json!({"error": "invalid-field", "field": field}),
    )
}

fn validate_authorize(body: AuthorizeBody) -> Result<AuthorizeRequest, (StatusCode, Value)> {
    if body.schema != AUTHORIZE_SCHEMA {
        return Err(invalid("schema"));
    }
    if !valid_request_id(&body.request_id) {
        return Err(invalid("requestId"));
    }
    if !valid_subject(&body.actor) {
        return Err(invalid("actor"));
    }
    // Extension commands are resolved against the caller's registration in
    // the store; here only their shape is checked.
    let builtin = spec(&body.command);
    if builtin.is_none() && extension_name(&body.command).is_none() {
        return Err(coded(StatusCode::BAD_REQUEST, "unknown-command"));
    }
    if body
        .target
        .as_ref()
        .is_some_and(|target| target.is_empty() || target.chars().count() > MAX_TARGET_CHARS)
    {
        return Err(invalid("target"));
    }
    if body
        .target_subject
        .as_ref()
        .is_some_and(|subject| !valid_subject(subject))
    {
        return Err(invalid("targetSubject"));
    }
    if builtin.is_some_and(|command| {
        matches!(
            command.name,
            "ban" | "unban" | "promote" | "demote" | "mute" | "unmute"
        )
    }) && body.target_subject.is_none()
    {
        return Err(invalid("targetSubject"));
    }
    if body.arguments.len() > MAX_ARGUMENTS
        || body
            .arguments
            .iter()
            .any(|argument| argument.chars().count() > MAX_ARGUMENT_CHARS)
    {
        return Err(invalid("arguments"));
    }
    if body.origin.as_ref().is_some_and(|origin| {
        origin.is_empty()
            || origin.len() > MAX_ORIGIN_CHARS
            || !origin.starts_with(|c: char| c.is_ascii_lowercase())
            || !origin
                .chars()
                .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
    }) {
        return Err(invalid("origin"));
    }
    Ok(AuthorizeRequest {
        request_id: body.request_id,
        actor: body.actor,
        command: body.command,
        target: body.target,
        target_subject: body.target_subject,
        arguments: body.arguments,
        origin: body.origin,
    })
}

/// A node posts the extension commands its SDK plugins registered. The set
/// replaces the node's previous one (`commands::ext`).
async fn register_extensions(
    State(shared): State<Arc<Shared>>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let caller = match node(&shared, &headers) {
        Ok(caller) => caller,
        Err(error) => return respond(Err(error)),
    };
    let (commands, refused) = match parse::<ext::RegistrationBody>(&body, "invalid-registration")
        .and_then(|body| ext::validate(body).map_err(invalid))
    {
        Ok(result) => result,
        Err(error) => return respond(Err(error)),
    };
    let node = caller.node.unwrap_or_default();
    let now = now_ms();
    respond(
        with_store(&shared, move |store| {
            let accepted: Vec<String> = commands.iter().map(|spec| spec.name.clone()).collect();
            store.register_extensions(&node, commands, now);
            Ok((
                StatusCode::OK,
                json!({
                    "schema": "heimdall.command-extensions-result.v1",
                    "node": node,
                    "accepted": accepted,
                    "refused": refused,
                }),
            ))
        })
        .await,
    )
}

async fn authorize(State(shared): State<Arc<Shared>>, headers: HeaderMap, body: Bytes) -> Response {
    let caller = match node(&shared, &headers) {
        Ok(caller) => caller,
        Err(error) => return respond(Err(error)),
    };
    let request = match parse::<AuthorizeBody>(&body, "invalid-command-request")
        .and_then(validate_authorize)
    {
        Ok(request) => request,
        Err(error) => return respond(Err(error)),
    };
    let now = now_ms();
    respond(
        with_store(&shared, move |store| {
            let (decision, _) = store.authorize(&caller, &request, now)?;
            Ok((StatusCode::OK, decision))
        })
        .await,
    )
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct OutcomeBody {
    schema: String,
    request_id: String,
    outcome: String,
    #[serde(default)]
    detail: String,
}

async fn outcome(State(shared): State<Arc<Shared>>, headers: HeaderMap, body: Bytes) -> Response {
    let caller = match node(&shared, &headers) {
        Ok(caller) => caller,
        Err(error) => return respond(Err(error)),
    };
    let request: OutcomeBody = match parse(&body, "invalid-outcome") {
        Ok(request) => request,
        Err(error) => return respond(Err(error)),
    };
    if request.schema != OUTCOME_SCHEMA {
        return respond(Err(invalid("schema")));
    }
    if !valid_request_id(&request.request_id) {
        return respond(Err(invalid("requestId")));
    }
    let succeeded = match request.outcome.as_str() {
        "succeeded" => true,
        "failed" => false,
        _ => return respond(Err(invalid("outcome"))),
    };
    if request.detail.chars().count() > MAX_DETAIL_CHARS {
        return respond(Err(invalid("detail")));
    }
    let now = now_ms();
    respond(
        with_store(&shared, move |store| {
            let (reply, _) = store.outcome(
                &caller,
                &request.request_id,
                succeeded,
                &request.detail,
                now,
            )?;
            Ok((StatusCode::OK, reply))
        })
        .await,
    )
}

// ---- slice B: settings and restart requests --------------------------------

async fn get_settings(State(shared): State<Arc<Shared>>, headers: HeaderMap) -> Response {
    let node = match principal(&shared, &headers) {
        Ok(Principal::Node(session)) => Some(session.node.as_str().to_string()),
        Ok(Principal::Operator) => None,
        Err(error) => return respond(Err(error)),
    };
    respond(
        with_store(&shared, move |store| {
            Ok((StatusCode::OK, store.plugin_settings(node.as_deref())?))
        })
        .await,
    )
}

#[derive(serde::Deserialize)]
struct PveStatusQuery {
    node: Option<String>,
    x: Option<f64>,
    y: Option<f64>,
    z: Option<f64>,
}

/// L5-10: is a position in PvE. A node asks about itself; the operator names
/// the node. Without a position only the cluster and node scopes are answered.
async fn pve_status(
    State(shared): State<Arc<Shared>>,
    headers: HeaderMap,
    Query(query): Query<PveStatusQuery>,
) -> Response {
    let node = match (principal(&shared, &headers), query.node) {
        (Err(error), _) => return respond(Err(error)),
        (Ok(Principal::Node(session)), None) => session.node.as_str().to_string(),
        (Ok(Principal::Node(session)), Some(named)) if named == session.node.as_str() => named,
        (Ok(Principal::Node(_)), Some(_)) => {
            return respond(Err(coded(StatusCode::FORBIDDEN, "wrong-node")));
        }
        (Ok(Principal::Operator), Some(named)) if pve::valid_node(&named) => named,
        (Ok(Principal::Operator), _) => {
            return respond(Err(coded(StatusCode::BAD_REQUEST, "invalid-node")));
        }
    };
    let position = match (query.x, query.y, query.z) {
        (None, None, None) => None,
        (Some(x), Some(y), Some(z)) if [x, y, z].iter().all(|v| v.is_finite()) => Some([x, y, z]),
        _ => return respond(Err(coded(StatusCode::BAD_REQUEST, "invalid-position"))),
    };
    respond(
        with_store(&shared, move |store| {
            Ok((StatusCode::OK, store.pve_status(&node, position)?))
        })
        .await,
    )
}

async fn put_setting(
    State(shared): State<Arc<Shared>>,
    headers: HeaderMap,
    UrlPath(key): UrlPath<String>,
    body: Bytes,
) -> Response {
    if let Err(error) = operator(&shared, &headers) {
        return respond(Err(error));
    }
    if !settings::KEYS.contains(&key.as_str()) {
        return respond(Err(coded(StatusCode::NOT_FOUND, "unknown-setting")));
    }
    let value: Value = match parse(&body, "invalid-settings") {
        Ok(value) => value,
        Err(error) => return respond(Err(error)),
    };
    let canonical = match settings::validate(&key, &value) {
        Ok(value) => value,
        Err(code) => return respond(Err(coded(StatusCode::BAD_REQUEST, code))),
    };
    let now = now_ms();
    respond(
        with_store(&shared, move |store| {
            store.put_setting(&key, &canonical, now)?;
            Ok((StatusCode::OK, json!({ "key": key, "value": canonical })))
        })
        .await,
    )
}

async fn get_restart_request(State(shared): State<Arc<Shared>>, headers: HeaderMap) -> Response {
    if let Err(error) = operator(&shared, &headers) {
        return respond(Err(error));
    }
    respond(
        with_store(&shared, |store| {
            Ok((
                StatusCode::OK,
                json!({"schema": "heimdall.restart-request.v1", "request": store.restart_request()?}),
            ))
        })
        .await,
    )
}

async fn clear_restart_request(State(shared): State<Arc<Shared>>, headers: HeaderMap) -> Response {
    if let Err(error) = operator(&shared, &headers) {
        return respond(Err(error));
    }
    let now = now_ms();
    respond(
        with_store(&shared, move |store| {
            let removed = store.clear_restart_request(now)?;
            Ok((StatusCode::OK, json!({ "removed": removed })))
        })
        .await,
    )
}

// ---- shared faction respawn (slice H) ----------------------------------------

/// Node: its whole live grant list plus events; the reply carries any
/// operator revokes waiting for it.
async fn report_respawn_points(
    State(shared): State<Arc<Shared>>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let caller = match node(&shared, &headers) {
        Ok(caller) => caller,
        Err(error) => return respond(Err(error)),
    };
    let (points, events) =
        match parse::<super::respawn::ReportBody>(&body, "invalid-respawn-report")
            .and_then(|body| super::respawn::validate(body).map_err(invalid))
        {
            Ok(result) => result,
            Err(error) => return respond(Err(error)),
        };
    let now = now_ms();
    respond(
        with_store(&shared, move |store| {
            let count = points.len();
            let audited = events.len();
            let revoke = store.respawn_report(&caller, points, events, now)?;
            Ok((
                StatusCode::OK,
                json!({
                    "schema": super::respawn::LIST_SCHEMA,
                    "points": count,
                    "audited": audited,
                    "revoke": revoke,
                }),
            ))
        })
        .await,
    )
}

/// L5-16 (L9-05): the warning codes a node may report about itself.
pub const NODE_WARNINGS: &[&str] = &["world-offline-mode"];

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct NodeWarningBody {
    code: String,
    #[serde(default)]
    detail: String,
}

/// Node: a warning about itself, audited once per node, session and code
/// (`node.warning` in `GET /v1/commands/audit`, which the app shows).
async fn node_warning(
    State(shared): State<Arc<Shared>>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let caller = match node(&shared, &headers) {
        Ok(caller) => caller,
        Err(error) => return respond(Err(error)),
    };
    let body = match parse::<NodeWarningBody>(&body, "invalid-node-warning") {
        Ok(body) => body,
        Err(error) => return respond(Err(error)),
    };
    if !NODE_WARNINGS.contains(&body.code.as_str())
        || body.detail.chars().count() > MAX_DETAIL_CHARS
        || body.detail.chars().any(char::is_control)
    {
        return respond(Err(coded(StatusCode::BAD_REQUEST, "invalid-node-warning")));
    }
    let now = now_ms();
    respond(
        with_store(&shared, move |store| {
            let recorded = store.node_warning(&caller, &body.code, &body.detail, now)?;
            Ok((
                StatusCode::OK,
                json!({ "code": body.code, "recorded": recorded, "replayed": !recorded }),
            ))
        })
        .await,
    )
}

/// Operator: every node's shared spawn points (with grantor Steam IDs).
async fn list_respawn_points(State(shared): State<Arc<Shared>>, headers: HeaderMap) -> Response {
    if let Err(error) = operator(&shared, &headers) {
        return respond(Err(error));
    }
    let now = now_ms();
    respond(
        with_store(&shared, move |store| {
            Ok((StatusCode::OK, store.respawn_points(now)?))
        })
        .await,
    )
}

/// Operator: revoke one shared spawn point. 202: the node applies it within
/// one report (30 s) and its list then no longer shows the block.
async fn revoke_respawn_point(
    State(shared): State<Arc<Shared>>,
    headers: HeaderMap,
    UrlPath((node_id, block)): UrlPath<(String, String)>,
) -> Response {
    if let Err(error) = operator(&shared, &headers) {
        return respond(Err(error));
    }
    if node_id.is_empty() || node_id.len() > 64 || !super::respawn::valid_entity(&block) {
        return respond(Err(coded(StatusCode::BAD_REQUEST, "invalid-spawn-point")));
    }
    let now = now_ms();
    respond(
        with_store(&shared, move |store| {
            let queued = store.request_respawn_revoke(&node_id, &block, now)?;
            Ok((
                StatusCode::ACCEPTED,
                json!({"node": node_id, "block": block, "queued": queued, "state": "pending-node"}),
            ))
        })
        .await,
    )
}
