//! L8 A1: the arcade wallet's HTTP routes (`heimdall/docs/ARCADE-DESIGN.md` Â§5).
//!
//! Node routes (bridge credential; the node and its boot session come from the
//! credential, never the body, and the session is the reconcile's `boot_id`):
//! - `POST /v1/arcade/node/reconcile` `{worldBankSeq}`
//! - `GET  /v1/arcade/node/players/{steam}` (wallet)
//! - `GET  /v1/arcade/node/players/{steam}/history?limit=`
//! - `POST /v1/arcade/node/players/{steam}/notices/ack` `{upTo}`
//! - `POST /v1/arcade/node/gift` `{requestId, steam}`
//! - `POST /v1/arcade/node/orders` `{requestId, steam, identity, kind, tokens}`
//! - `POST /v1/arcade/node/orders/{seq}/applied` `{requestId, worldBankSeq, creditsMoved}` or `{requestId, failed: true}`
//! - `POST /v1/arcade/node/saved` `{savedBankSeq}`
//!
//! Operator routes (operator token):
//! - `GET /v1/arcade/settings`, `PUT /v1/arcade/settings/{key}` `{value, by?}`
//! - `POST /v1/arcade/no-real-money` `{confirm: true, by}`
//! - `GET /v1/arcade/players/{steam}`, `POST /v1/arcade/players/{steam}/adjust`,
//!   `PUT /v1/arcade/players/{steam}/block`
//! - `GET /v1/arcade/report?day=YYYY-MM-DD`, `GET /v1/arcade/journal?after=&limit=`
//! - `GET /v1/arcade/nodes`, `GET /v1/arcade/nodes/{node}/orders`,
//!   `POST /v1/arcade/nodes/{node}/retire` `{by}`
//!
//! Store work runs on the blocking pool, never on the async runtime.

use crate::arcade::{Applied, ArcadeError, ArcadeStore, OrderKind, SCHEMA, parse_day};
use crate::bridge::{Gate, Principal, Refusal};
use crate::chat::{valid_request_id, valid_steam};
use axum::body::Bytes;
use axum::extract::{DefaultBodyLimit, Path as UrlPath, Query, State};
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post, put};
use axum::{Json, Router};
use heimdall_authority::Session;
use serde::Deserialize;
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

pub const BODY_LIMIT: usize = 4 * 1024;
/// A run finish carries its input log (L9-13 #2: up to 32 KB, JSON-escaped).
pub const RUN_FINISH_BODY_LIMIT: usize = 40 * 1024;
const STORE_LIMIT: Duration = Duration::from_secs(30);
/// Test override for `STORE_LIMIT`, in milliseconds (1000 to 120000). The
/// route tests set it low to force the 504-then-commit path on demand (A1.5,
/// after L5-12). Unset in production.
pub const STORE_LIMIT_ENV: &str = "HEIMDALL_ARCADE_STORE_LIMIT_MS";
const MAX_BY_CHARS: usize = 64;

/// `arcade.db` beside the authority database (design T1).
pub fn database_path(authority: &Path) -> PathBuf {
    authority
        .parent()
        .map_or_else(|| PathBuf::from("arcade.db"), |dir| dir.join("arcade.db"))
}

struct Shared {
    gate: Arc<Gate>,
    store: Mutex<ArcadeStore>,
}

type Failure = (StatusCode, Value);
type Reply = std::result::Result<(StatusCode, Value), Failure>;

pub fn routes(gate: Arc<Gate>, authority: &Path) -> std::result::Result<Router, String> {
    let path = database_path(authority);
    let store = ArcadeStore::open(&path).map_err(|error| {
        format!(
            "could not open the arcade store {}: {error:?}",
            path.display()
        )
    })?;
    let shared = Arc::new(Shared {
        gate,
        store: Mutex::new(store),
    });
    let games = game_routes(shared.clone());
    Ok(Router::new()
        .route("/v1/arcade/node/reconcile", post(node_reconcile))
        .route("/v1/arcade/node/players/{steam}", get(node_wallet))
        .route("/v1/arcade/node/players/{steam}/history", get(node_history))
        .route(
            "/v1/arcade/node/players/{steam}/notices/ack",
            post(node_ack),
        )
        .route("/v1/arcade/node/gift", post(node_gift))
        .route("/v1/arcade/node/orders", post(node_order))
        .route("/v1/arcade/node/orders/{seq}/applied", post(node_applied))
        .route("/v1/arcade/node/saved", post(node_saved))
        .route("/v1/arcade/settings", get(get_settings))
        .route("/v1/arcade/settings/{key}", put(put_setting))
        .route("/v1/arcade/no-real-money", post(no_real_money))
        .route("/v1/arcade/players/{steam}", get(operator_wallet))
        .route("/v1/arcade/players/{steam}/adjust", post(operator_adjust))
        .route("/v1/arcade/players/{steam}/block", put(operator_block))
        .route("/v1/arcade/report", get(report))
        .route("/v1/arcade/journal", get(journal))
        .route("/v1/arcade/nodes", get(nodes))
        .route("/v1/arcade/nodes/{node}/orders", get(node_orders))
        .route("/v1/arcade/nodes/{node}/retire", post(retire))
        .layer(DefaultBodyLimit::max(BODY_LIMIT))
        .with_state(shared)
        .merge(games))
}

fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|elapsed| i64::try_from(elapsed.as_millis()).unwrap_or(i64::MAX))
        .unwrap_or(0)
}

fn coded(status: StatusCode, code: &str) -> Failure {
    (status, json!({ "error": code }))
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

fn refusal(refusal: Refusal) -> Failure {
    coded(
        StatusCode::from_u16(refusal.status).unwrap_or(StatusCode::FORBIDDEN),
        refusal.code,
    )
}

fn principal(shared: &Shared, headers: &HeaderMap) -> std::result::Result<Principal, Failure> {
    let authorization = headers
        .get(header::AUTHORIZATION)
        .and_then(|value| value.to_str().ok());
    shared.gate.authenticate(authorization).map_err(refusal)
}

/// The node's name and boot session (`boot_id`), from its credential.
fn node_session(
    shared: &Shared,
    headers: &HeaderMap,
) -> std::result::Result<(String, String), Failure> {
    match principal(shared, headers)? {
        Principal::Node(session) => Ok(session_names(&session)),
        Principal::Operator => Err(refusal(Refusal::NODE_REQUIRED)),
    }
}

fn session_names(session: &Session) -> (String, String) {
    (
        session.node.as_str().to_string(),
        format!("{:032x}", session.id.0.get()),
    )
}

fn operator(shared: &Shared, headers: &HeaderMap) -> std::result::Result<(), Failure> {
    match principal(shared, headers)? {
        Principal::Operator => Ok(()),
        Principal::Node(_) => Err(coded(StatusCode::FORBIDDEN, "operator-required")),
    }
}

fn arcade_error(error: ArcadeError) -> Failure {
    match error {
        ArcadeError::Invalid(code) => coded(StatusCode::BAD_REQUEST, code),
        ArcadeError::Refused(code) => coded(StatusCode::FORBIDDEN, code),
        ArcadeError::NotFound(code) => coded(StatusCode::NOT_FOUND, code),
        ArcadeError::Conflict(code) => coded(StatusCode::CONFLICT, code),
        ArcadeError::Busy(code) => coded(StatusCode::CONFLICT, code),
        ArcadeError::Sql(rusqlite::Error::SqliteFailure(failure, _))
            if failure.code == rusqlite::ErrorCode::DatabaseBusy =>
        {
            coded(StatusCode::SERVICE_UNAVAILABLE, "store-busy")
        }
        ArcadeError::Corrupt(text) if text.starts_with("schema-mismatch") => {
            coded(StatusCode::INTERNAL_SERVER_ERROR, "schema-mismatch")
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

async fn with_store<T, F>(shared: &Arc<Shared>, work: F) -> std::result::Result<T, Failure>
where
    T: Send + 'static,
    F: FnOnce(&mut ArcadeStore) -> crate::arcade::Result<T> + Send + 'static,
{
    let shared = shared.clone();
    let task = tokio::task::spawn_blocking(move || {
        // L9-14 #1: a panic inside a store call (an overflow check, say) rolls its
        // SQLite transaction back when it unwinds, so the store is consistent:
        // take the lock back instead of answering "internal" until a restart.
        let mut store = shared.store.lock().unwrap_or_else(|poisoned| {
            eprintln!("event=arcade-store-recovered-after-panic");
            poisoned.into_inner()
        });
        work(&mut store).map_err(arcade_error)
    });
    match tokio::time::timeout(store_limit(), task).await {
        Ok(Ok(result)) => result,
        Ok(Err(_)) => Err(coded(StatusCode::INTERNAL_SERVER_ERROR, "internal")),
        // A timed-out write may still commit; the retry with the same
        // requestId replays it.
        Err(_) => Err(coded(StatusCode::GATEWAY_TIMEOUT, "store-timeout")),
    }
}

fn parse<T: for<'de> Deserialize<'de>>(body: &[u8]) -> std::result::Result<T, Failure> {
    serde_json::from_slice(body).map_err(|_| coded(StatusCode::BAD_REQUEST, "invalid-body"))
}

fn steam_ok(steam: &str) -> std::result::Result<(), Failure> {
    if valid_steam(steam) {
        Ok(())
    } else {
        Err(coded(StatusCode::BAD_REQUEST, "invalid-steam"))
    }
}

fn request_ok(request_id: &str) -> std::result::Result<(), Failure> {
    if valid_request_id(request_id) {
        Ok(())
    } else {
        Err(coded(StatusCode::BAD_REQUEST, "invalid-request-id"))
    }
}

fn by_name(by: Option<String>) -> std::result::Result<String, Failure> {
    let by = by.unwrap_or_else(|| "operator".into());
    let by = by.trim().to_string();
    if by.is_empty() || by.chars().count() > MAX_BY_CHARS || by.chars().any(char::is_control) {
        return Err(coded(StatusCode::BAD_REQUEST, "invalid-by"));
    }
    Ok(by)
}

fn ok(value: Value) -> (StatusCode, Value) {
    (StatusCode::OK, value)
}

// ---- node routes ------------------------------------------------------------

#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct ReconcileBody {
    world_bank_seq: i64,
}

async fn node_reconcile(
    State(shared): State<Arc<Shared>>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let reply = async {
        let (node, session) = node_session(&shared, &headers)?;
        let body: ReconcileBody = parse(&body)?;
        let plan = with_store(&shared, move |store| {
            store.reconcile(&node, &session, body.world_bank_seq, now_ms())
        })
        .await?;
        Ok(ok(json!({
            "schema": SCHEMA,
            "open": plan.open,
            "apply": plan.apply.iter().map(|ticket| ticket.to_json()).collect::<Vec<_>>(),
            "voided": plan.voided,
            "settled": plan.settled,
        })))
    }
    .await;
    respond(reply)
}

async fn node_wallet(
    State(shared): State<Arc<Shared>>,
    headers: HeaderMap,
    UrlPath(steam): UrlPath<String>,
) -> Response {
    let reply = async {
        node_session(&shared, &headers)?;
        steam_ok(&steam)?;
        let wallet = with_store(&shared, move |store| store.wallet(&steam, now_ms())).await?;
        Ok(ok(json!({"schema": SCHEMA, "wallet": wallet})))
    }
    .await;
    respond(reply)
}

#[derive(Deserialize)]
struct HistoryQuery {
    limit: Option<i64>,
}

async fn node_history(
    State(shared): State<Arc<Shared>>,
    headers: HeaderMap,
    UrlPath(steam): UrlPath<String>,
    Query(query): Query<HistoryQuery>,
) -> Response {
    let reply = async {
        node_session(&shared, &headers)?;
        steam_ok(&steam)?;
        let limit = query.limit.unwrap_or(10);
        let history = with_store(&shared, move |store| store.history(&steam, limit)).await?;
        Ok(ok(json!({"schema": SCHEMA, "history": history})))
    }
    .await;
    respond(reply)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct AckBody {
    up_to: i64,
}

async fn node_ack(
    State(shared): State<Arc<Shared>>,
    headers: HeaderMap,
    UrlPath(steam): UrlPath<String>,
    body: Bytes,
) -> Response {
    let reply = async {
        node_session(&shared, &headers)?;
        steam_ok(&steam)?;
        let body: AckBody = parse(&body)?;
        let marked =
            with_store(&shared, move |store| store.ack_notices(&steam, body.up_to)).await?;
        Ok(ok(json!({"schema": SCHEMA, "marked": marked})))
    }
    .await;
    respond(reply)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct GiftBody {
    request_id: String,
    steam: String,
}

async fn node_gift(State(shared): State<Arc<Shared>>, headers: HeaderMap, body: Bytes) -> Response {
    let reply = async {
        node_session(&shared, &headers)?;
        let body: GiftBody = parse(&body)?;
        request_ok(&body.request_id)?;
        steam_ok(&body.steam)?;
        let response = with_store(&shared, move |store| {
            store.claim_gift(&body.steam, &body.request_id, now_ms())
        })
        .await?;
        Ok(ok(response))
    }
    .await;
    respond(reply)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct OrderBody {
    request_id: String,
    steam: String,
    /// The player's identity on this node, as a decimal string.
    identity: String,
    kind: String,
    tokens: i64,
}

async fn node_order(
    State(shared): State<Arc<Shared>>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let reply = async {
        let (node, session) = node_session(&shared, &headers)?;
        let body: OrderBody = parse(&body)?;
        request_ok(&body.request_id)?;
        steam_ok(&body.steam)?;
        let kind = OrderKind::parse(&body.kind)
            .ok_or_else(|| coded(StatusCode::BAD_REQUEST, "invalid-kind"))?;
        let identity: i64 = body
            .identity
            .parse()
            .map_err(|_| coded(StatusCode::BAD_REQUEST, "no-identity"))?;
        let response = with_store(&shared, move |store| {
            store.begin_order(
                &node,
                &session,
                &body.request_id,
                &body.steam,
                identity,
                kind,
                body.tokens,
                now_ms(),
            )
        })
        .await?;
        Ok(ok(response))
    }
    .await;
    respond(reply)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct AppliedBody {
    request_id: String,
    #[serde(default)]
    world_bank_seq: Option<i64>,
    #[serde(default)]
    credits_moved: Option<i64>,
    #[serde(default)]
    failed: bool,
}

async fn node_applied(
    State(shared): State<Arc<Shared>>,
    headers: HeaderMap,
    UrlPath(seq): UrlPath<i64>,
    body: Bytes,
) -> Response {
    let reply = async {
        let (node, session) = node_session(&shared, &headers)?;
        let body: AppliedBody = parse(&body)?;
        request_ok(&body.request_id)?;
        let applied = match (body.failed, body.world_bank_seq, body.credits_moved) {
            (true, None, None) => Applied::Failed,
            (false, Some(world_bank_seq), Some(credits_moved)) if credits_moved >= 0 => {
                Applied::Done {
                    world_bank_seq,
                    credits_moved,
                }
            }
            _ => return Err(coded(StatusCode::BAD_REQUEST, "invalid-body")),
        };
        let response = with_store(&shared, move |store| {
            store.report_applied(&node, &session, &body.request_id, seq, applied, now_ms())
        })
        .await?;
        Ok(ok(response))
    }
    .await;
    respond(reply)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct SavedBody {
    saved_bank_seq: i64,
}

async fn node_saved(
    State(shared): State<Arc<Shared>>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let reply = async {
        let (node, session) = node_session(&shared, &headers)?;
        let body: SavedBody = parse(&body)?;
        let settled = with_store(&shared, move |store| {
            store.report_saved(&node, &session, body.saved_bank_seq, now_ms())
        })
        .await?;
        Ok(ok(json!({"schema": SCHEMA, "settled": settled})))
    }
    .await;
    respond(reply)
}

// ---- operator routes --------------------------------------------------------

async fn get_settings(State(shared): State<Arc<Shared>>, headers: HeaderMap) -> Response {
    let reply = async {
        operator(&shared, &headers)?;
        let settings = with_store(&shared, |store| store.settings()).await?;
        Ok(ok(
            json!({"schema": SCHEMA, "settings": settings.to_json()}),
        ))
    }
    .await;
    respond(reply)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SettingBody {
    value: Value,
    #[serde(default)]
    by: Option<String>,
}

async fn put_setting(
    State(shared): State<Arc<Shared>>,
    headers: HeaderMap,
    UrlPath(key): UrlPath<String>,
    body: Bytes,
) -> Response {
    let reply = async {
        operator(&shared, &headers)?;
        let body: SettingBody = parse(&body)?;
        let by = by_name(body.by)?;
        // L9-14 #3: the dice par table's simulation (a few seconds) runs before
        // the store lock is taken, so node requests never wait behind it.
        let par_checked = key == "dice_par_table";
        if par_checked {
            let value = body.value.clone();
            tokio::task::spawn_blocking(move || crate::arcade_dice::check_par_table(&value))
                .await
                .map_err(|_| coded(StatusCode::INTERNAL_SERVER_ERROR, "internal"))?
                .map_err(|code| coded(StatusCode::BAD_REQUEST, code))?;
        }
        let settings = with_store(&shared, move |store| {
            store.put_setting_checked(&key, &body.value, &by, now_ms(), par_checked)
        })
        .await?;
        Ok(ok(
            json!({"schema": SCHEMA, "settings": settings.to_json()}),
        ))
    }
    .await;
    respond(reply)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ConfirmBody {
    confirm: bool,
    by: String,
}

async fn no_real_money(
    State(shared): State<Arc<Shared>>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let reply = async {
        operator(&shared, &headers)?;
        let body: ConfirmBody = parse(&body)?;
        if !body.confirm {
            return Err(coded(StatusCode::BAD_REQUEST, "confirm-required"));
        }
        let by = by_name(Some(body.by))?;
        let settings = with_store(&shared, move |store| {
            store.confirm_no_real_money(&by, now_ms())
        })
        .await?;
        Ok(ok(
            json!({"schema": SCHEMA, "settings": settings.to_json()}),
        ))
    }
    .await;
    respond(reply)
}

async fn operator_wallet(
    State(shared): State<Arc<Shared>>,
    headers: HeaderMap,
    UrlPath(steam): UrlPath<String>,
) -> Response {
    let reply = async {
        operator(&shared, &headers)?;
        steam_ok(&steam)?;
        let (wallet, history) = with_store(&shared, move |store| {
            Ok((store.wallet(&steam, now_ms())?, store.history(&steam, 100)?))
        })
        .await?;
        Ok(ok(
            json!({"schema": SCHEMA, "wallet": wallet, "history": history}),
        ))
    }
    .await;
    respond(reply)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct AdjustBody {
    request_id: String,
    bucket: String,
    delta: i64,
    reason: String,
    #[serde(default)]
    by: Option<String>,
}

async fn operator_adjust(
    State(shared): State<Arc<Shared>>,
    headers: HeaderMap,
    UrlPath(steam): UrlPath<String>,
    body: Bytes,
) -> Response {
    let reply = async {
        operator(&shared, &headers)?;
        steam_ok(&steam)?;
        let body: AdjustBody = parse(&body)?;
        request_ok(&body.request_id)?;
        let by = by_name(body.by)?;
        let response = with_store(&shared, move |store| {
            store.adjust(
                &steam,
                &body.bucket,
                body.delta,
                &body.reason,
                &by,
                &body.request_id,
                now_ms(),
            )
        })
        .await?;
        Ok(ok(response))
    }
    .await;
    respond(reply)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct BlockBody {
    cashout: bool,
    #[serde(default)]
    reason: String,
    #[serde(default)]
    by: Option<String>,
}

async fn operator_block(
    State(shared): State<Arc<Shared>>,
    headers: HeaderMap,
    UrlPath(steam): UrlPath<String>,
    body: Bytes,
) -> Response {
    let reply = async {
        operator(&shared, &headers)?;
        steam_ok(&steam)?;
        let body: BlockBody = parse(&body)?;
        let by = by_name(body.by)?;
        with_store(&shared, move |store| {
            store.set_block(&steam, body.cashout, &body.reason, &by, now_ms())
        })
        .await?;
        Ok(ok(
            json!({"schema": SCHEMA, "cashoutBlocked": body.cashout}),
        ))
    }
    .await;
    respond(reply)
}

#[derive(Deserialize)]
struct ReportQuery {
    day: Option<String>,
}

async fn report(
    State(shared): State<Arc<Shared>>,
    headers: HeaderMap,
    Query(query): Query<ReportQuery>,
) -> Response {
    let reply = async {
        operator(&shared, &headers)?;
        let day = match query.day.as_deref() {
            Some(day) => {
                Some(parse_day(day).ok_or_else(|| coded(StatusCode::BAD_REQUEST, "invalid-day"))?)
            }
            None => None,
        };
        let report = with_store(&shared, move |store| {
            let day = match day {
                Some(day) => day,
                None => store.settings()?.day(now_ms()),
            };
            store.report(day)
        })
        .await?;
        Ok(ok(report))
    }
    .await;
    respond(reply)
}

#[derive(Deserialize)]
struct JournalQuery {
    after: Option<i64>,
    limit: Option<i64>,
}

async fn journal(
    State(shared): State<Arc<Shared>>,
    headers: HeaderMap,
    Query(query): Query<JournalQuery>,
) -> Response {
    let reply = async {
        operator(&shared, &headers)?;
        let after = query.after.unwrap_or(0);
        let limit = query.limit.unwrap_or(500);
        let rows = with_store(&shared, move |store| store.journal(after, limit)).await?;
        Ok(ok(json!({"schema": SCHEMA, "journal": rows})))
    }
    .await;
    respond(reply)
}

async fn nodes(State(shared): State<Arc<Shared>>, headers: HeaderMap) -> Response {
    let reply = async {
        operator(&shared, &headers)?;
        let rows = with_store(&shared, |store| store.nodes()).await?;
        Ok(ok(json!({"schema": SCHEMA, "nodes": rows})))
    }
    .await;
    respond(reply)
}

async fn node_orders(
    State(shared): State<Arc<Shared>>,
    headers: HeaderMap,
    UrlPath(node): UrlPath<String>,
) -> Response {
    let reply = async {
        operator(&shared, &headers)?;
        let rows = with_store(&shared, move |store| store.orders(&node)).await?;
        Ok(ok(json!({"schema": SCHEMA, "orders": rows})))
    }
    .await;
    respond(reply)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RetireBody {
    #[serde(default)]
    by: Option<String>,
}

async fn retire(
    State(shared): State<Arc<Shared>>,
    headers: HeaderMap,
    UrlPath(node): UrlPath<String>,
    body: Bytes,
) -> Response {
    let reply = async {
        operator(&shared, &headers)?;
        let body: RetireBody = if body.is_empty() {
            RetireBody { by: None }
        } else {
            parse(&body)?
        };
        let by = by_name(body.by)?;
        let detail = with_store(&shared, move |store| {
            store.retire_node(&node, &by, now_ms())
        })
        .await?;
        Ok(ok(json!({"schema": SCHEMA, "retired": detail})))
    }
    .await;
    respond(reply)
}

// ---- A2: games -------------------------------------------------------------
//
// Node routes (bridge credential; `steam` is the authenticated player the node
// relays, as for the wallet routes):
// - `GET  /v1/arcade/node/games` (the panel's `games` list for this node)
// - `POST /v1/arcade/node/blackjack/deal` `{requestId, steam, stake}`
// - `POST /v1/arcade/node/blackjack/act` `{requestId, steam, action: hit|stand}`
// - `GET  /v1/arcade/node/blackjack/{steam}`
// A4, part 1:
// - `POST /v1/arcade/node/roulette/spin` `{requestId, steam, bets: [{bet, tokens}]}` (up to 8 bets)
// - `POST /v1/arcade/node/reels/spin` `{requestId, steam, stake}`
// - `POST /v1/arcade/node/hilo/deal` `{requestId, steam, stake}`, `POST /v1/arcade/node/hilo/act` `{requestId, steam, action: higher|lower|cash}`
// - `GET  /v1/arcade/node/hilo/{steam}`
// A4, part 2: `POST /v1/arcade/node/dice/start` `{requestId, steam, entry}`,
// `POST /v1/arcade/node/dice/act` `{requestId, steam, action: roll:<faces>|bank:<faces>}`, `GET /v1/arcade/node/dice/{steam}`
// A4, part 3 (hold'em): `GET /v1/arcade/node/holdem/tables`,
// `POST /v1/arcade/node/holdem/open` `{requestId, steam, smallBlind, buyIn, seats?}`,
// `POST /v1/arcade/node/holdem/join` `{requestId, steam, table, buyIn}`,
// `POST /v1/arcade/node/holdem/act` `{requestId, steam, action: fold|check|call|allin|raise:<to>}`,
// `POST /v1/arcade/node/holdem/leave` `{requestId, steam}`, `GET /v1/arcade/node/holdem/{steam}?table=`;
// operator: `GET /v1/arcade/holdem/flows?days=&min=` (pairs whose chips flowed one way).
// - `GET|POST /v1/arcade/node/players/{steam}/limits` `{lossLimit: n|null}`
// - `POST /v1/arcade/node/players/{steam}/exclude` `{days: 1|7|30|null}`
// - `POST /v1/arcade/node/chess/ai` `{requestId, steam, level, color?}`
// - `POST /v1/arcade/node/chess/invite` `{requestId, steam, opponent, stake?}`
// - `POST /v1/arcade/node/chess/{room}/join|move|resign` `{requestId, steam, uci?}`
// - `GET  /v1/arcade/node/chess/{room}?steam=`, `GET /v1/arcade/node/players/{steam}/chess`
// - `POST /v1/arcade/node/snake/start` `{requestId, steam}`
// - `POST /v1/arcade/node/snake/{run}/finish` `{requestId, steam, verified, reason, score, ticks}`
// Operator routes: `GET /v1/arcade/games`, `PUT /v1/arcade/games/{game}`,
// `GET /v1/arcade/snake/best`, `POST /v1/arcade/sweep`. Any credential:
// `GET /v1/arcade/epochs/{day}` (a day's commit; its secret once the day is over).
//
// A3 node routes:
// - `POST /v1/arcade/node/runs/start` `{requestId, steam, game}` (snake, tower_drop, uranium_rush)
// - `POST /v1/arcade/node/runs/{run}/finish` `{requestId, steam, verified, reason, score, ticks, flags: [..]}`
//   (the snake finish route takes `flags` too)
// - `POST /v1/arcade/node/hanoi` `{requestId, steam, action: new|move, from?, to?}`, `GET /v1/arcade/node/hanoi/{steam}`
// - `POST /v1/arcade/node/mines` `{requestId, steam, action: new|open|flag, level?, cell?}`, `GET /v1/arcade/node/mines/{steam}`
// - `GET /v1/arcade/node/players/{steam}/boards` (this week's boards, the player's place)
// The prize switch (owner decision): `GET /v1/arcade/prizes` and
// `PUT /v1/arcade/prizes {enabled, revision, by, boardsOff?}` (operator; 409
// `revision-mismatch` when the revision is not the current one).
// A3 operator routes: `GET /v1/arcade/boards?week=&rows=`, `GET /v1/arcade/flags?state=open|cleared|all`,
// `POST /v1/arcade/flags/{run}/clear` `{by, reason}`. A lab build (feature `lab-clock`)
// also takes `POST /v1/arcade/sweep {atUnixMs}`, to close a week on a test clock.

/// How long the Medium and Hard chess AI may think (design Â§8.1 #7).
pub const AI_BUDGET: Duration = Duration::from_millis(200);
/// The turn-clock sweeper's period.
pub const SWEEP_EVERY: Duration = Duration::from_secs(5);

fn game_routes(shared: Arc<Shared>) -> Router {
    // The sweeper runs only where there is a runtime (the serving binary).
    if tokio::runtime::Handle::try_current().is_ok() {
        let sweeper = shared.clone();
        tokio::spawn(async move {
            // The first sweep comes one period after start, not at once: on a busy
            // disk its commit held the store long enough that the first request
            // behind it passed its deadline (L8, master's arcade_routes 504s).
            let mut every =
                tokio::time::interval_at(tokio::time::Instant::now() + SWEEP_EVERY, SWEEP_EVERY);
            // L9-13 #4: a failing sweep is logged (once per distinct error, and
            // again when it recovers), not dropped.
            let mut failing: Option<String> = None;
            loop {
                every.tick().await;
                // The store's own error (its detail), not the HTTP code.
                let swept = with_store(&sweeper, move |store| {
                    Ok(store
                        .sweep_games(now_ms())
                        .map_err(|error| format!("{error:?}")))
                })
                .await;
                let outcome = match swept {
                    Ok(inner) => inner,
                    Err((status, body)) => Err(format!("{status} {body}")),
                };
                match outcome {
                    Ok(_) => {
                        if failing.take().is_some() {
                            eprintln!("event=arcade-sweep-recovered");
                        }
                    }
                    Err(error) => {
                        if failing.as_deref() != Some(error.as_str()) {
                            eprintln!("event=arcade-sweep-failed error={error}");
                            failing = Some(error);
                        }
                    }
                }
            }
        });
    }
    Router::new()
        .route("/v1/arcade/node/games", get(node_games))
        .route("/v1/arcade/node/blackjack/deal", post(bj_deal))
        .route("/v1/arcade/node/blackjack/act", post(bj_act))
        .route("/v1/arcade/node/blackjack/{steam}", get(bj_current))
        // A4, part 1: Klang Roulette, Ore Reels, Hi-Lo.
        .route("/v1/arcade/node/roulette/spin", post(roulette_spin))
        .route("/v1/arcade/node/reels/spin", post(reels_spin))
        .route("/v1/arcade/node/hilo/deal", post(hilo_deal))
        .route("/v1/arcade/node/hilo/act", post(hilo_act))
        .route("/v1/arcade/node/hilo/{steam}", get(hilo_current))
        // A4, part 2: 10,000 dice.
        .route("/v1/arcade/node/dice/start", post(dice_start))
        .route("/v1/arcade/node/dice/act", post(dice_act))
        .route("/v1/arcade/node/dice/{steam}", get(dice_current))
        // A4, part 3: Texas hold'em tables.
        .route("/v1/arcade/node/holdem/tables", get(holdem_tables))
        .route("/v1/arcade/node/holdem/open", post(holdem_open))
        .route("/v1/arcade/node/holdem/join", post(holdem_join))
        .route("/v1/arcade/node/holdem/act", post(holdem_act))
        .route("/v1/arcade/node/holdem/leave", post(holdem_leave))
        .route("/v1/arcade/node/holdem/{steam}", get(holdem_view))
        .route("/v1/arcade/holdem/flows", get(holdem_flows))
        // A4: 10,000 dice pot tables.
        .route("/v1/arcade/node/dicetable/tables", get(dice_tables))
        .route("/v1/arcade/node/dicetable/open", post(dice_table_open))
        .route("/v1/arcade/node/dicetable/join", post(dice_table_join))
        .route("/v1/arcade/node/dicetable/act", post(dice_table_act))
        .route("/v1/arcade/node/dicetable/leave", post(dice_table_leave))
        .route("/v1/arcade/node/dicetable/{steam}", get(dice_table_view))
        // A4: Klang Roulette's shared wheel.
        .route("/v1/arcade/node/wheel/wheels", get(wheels))
        .route("/v1/arcade/node/wheel/open", post(wheel_open))
        .route("/v1/arcade/node/wheel/join", post(wheel_join))
        .route("/v1/arcade/node/wheel/bet", post(wheel_bet))
        .route("/v1/arcade/node/wheel/ready", post(wheel_ready))
        .route("/v1/arcade/node/wheel/leave", post(wheel_leave))
        .route("/v1/arcade/node/wheel/{steam}", get(wheel_view))
        .route(
            "/v1/arcade/node/players/{steam}/limits",
            get(limits_get).post(limits_set),
        )
        .route("/v1/arcade/node/players/{steam}/exclude", post(exclude))
        .route("/v1/arcade/node/players/{steam}/chess", get(chess_mine))
        .route("/v1/arcade/node/chess/ai", post(chess_ai))
        .route("/v1/arcade/node/chess/invite", post(chess_invite))
        .route("/v1/arcade/node/chess/{room}", get(chess_view))
        .route("/v1/arcade/node/chess/{room}/join", post(chess_join))
        .route("/v1/arcade/node/chess/{room}/move", post(chess_move))
        .route("/v1/arcade/node/chess/{room}/resign", post(chess_resign))
        .route("/v1/arcade/node/snake/start", post(snake_start))
        .route("/v1/arcade/node/snake/{run}/finish", post(snake_finish))
        .route("/v1/arcade/games", get(games_get))
        .route("/v1/arcade/games/{game}", put(games_put))
        .route("/v1/arcade/snake/best", get(snake_best))
        .route("/v1/arcade/sweep", post(sweep))
        .route("/v1/arcade/epochs/{day}", get(epoch))
        // A3: replayed runs for any game, the puzzles, boards, flags.
        .route("/v1/arcade/node/runs/start", post(run_start))
        .route(
            "/v1/arcade/node/runs/{run}/finish",
            post(run_finish).layer(DefaultBodyLimit::max(RUN_FINISH_BODY_LIMIT)),
        )
        .route("/v1/arcade/node/hanoi", post(hanoi_play))
        .route("/v1/arcade/node/hanoi/{steam}", get(hanoi_current))
        .route("/v1/arcade/node/mines", post(mines_play))
        .route("/v1/arcade/node/mines/{steam}", get(mines_current))
        .route("/v1/arcade/node/players/{steam}/boards", get(player_boards))
        .route("/v1/arcade/boards", get(boards))
        .route("/v1/arcade/flags", get(flags))
        .route("/v1/arcade/flags/{run}/clear", post(clear_flag))
        .route("/v1/arcade/prizes", get(prizes_get).put(prizes_put))
        .layer(DefaultBodyLimit::max(BODY_LIMIT))
        .with_state(shared)
}

type Fields = serde_json::Map<String, Value>;

fn object(body: &[u8]) -> std::result::Result<Fields, Failure> {
    match serde_json::from_slice::<Value>(body) {
        Ok(Value::Object(map)) => Ok(map),
        _ => Err(coded(StatusCode::BAD_REQUEST, "invalid-body")),
    }
}

fn text_field(body: &Fields, key: &'static str) -> std::result::Result<String, Failure> {
    body.get(key)
        .and_then(Value::as_str)
        .map(str::to_string)
        .ok_or_else(|| coded(StatusCode::BAD_REQUEST, key))
}

fn int_field(
    body: &Fields,
    key: &'static str,
    default: Option<i64>,
) -> std::result::Result<i64, Failure> {
    match body.get(key) {
        None | Some(Value::Null) => default.ok_or_else(|| coded(StatusCode::BAD_REQUEST, key)),
        Some(value) => value
            .as_i64()
            .ok_or_else(|| coded(StatusCode::BAD_REQUEST, key)),
    }
}

/// An integer or `null`; the key itself is required.
fn nullable_int(body: &Fields, key: &'static str) -> std::result::Result<Option<i64>, Failure> {
    match body.get(key) {
        Some(Value::Null) => Ok(None),
        Some(value) => value
            .as_i64()
            .map(Some)
            .ok_or_else(|| coded(StatusCode::BAD_REQUEST, key)),
        None => Err(coded(StatusCode::BAD_REQUEST, key)),
    }
}

/// `requestId` and `steam`, both checked.
fn who(body: &Fields) -> std::result::Result<(String, String), Failure> {
    let request = text_field(body, "requestId")?;
    request_ok(&request)?;
    let steam = text_field(body, "steam")?;
    steam_ok(&steam)?;
    Ok((request, steam))
}

fn room_ok(room: &str) -> std::result::Result<(), Failure> {
    if room.len() == 27
        && room.starts_with("ch-")
        && room[3..].bytes().all(|byte| byte.is_ascii_hexdigit())
    {
        Ok(())
    } else {
        Err(coded(StatusCode::BAD_REQUEST, "invalid-room"))
    }
}

/// Let the AI answer if it is its turn: search outside the store lock, then
/// commit the reply (dropped if the room moved on meanwhile).
async fn ai_follow(shared: &Arc<Shared>, room: &str) -> std::result::Result<(), Failure> {
    let id = room.to_string();
    let Some(turn) = with_store(shared, move |store| store.chess_ai_turn(&id)).await? else {
        return Ok(());
    };
    let reply = tokio::task::spawn_blocking(move || {
        crate::arcade_chess::ai_move(&turn.position, turn.level, turn.seed, AI_BUDGET)
            .map(|chosen| (turn.room, turn.plies, chosen.uci()))
    })
    .await
    .map_err(|_| coded(StatusCode::INTERNAL_SERVER_ERROR, "internal"))?;
    if let Some((room, plies, uci)) = reply {
        with_store(shared, move |store| {
            store.chess_ai_reply(&room, plies, &uci, now_ms())
        })
        .await?;
    }
    Ok(())
}

async fn chess_after(
    shared: &Arc<Shared>,
    room: String,
    steam: String,
    mut response: Value,
) -> Reply {
    if response["aiToMove"] == true {
        ai_follow(shared, &room).await?;
        let viewer = (!steam.is_empty()).then_some(steam);
        let view = with_store(shared, move |store| {
            store.chess_view(&room, viewer.as_deref())
        })
        .await?;
        response["room"] = view["room"].clone();
        response["aiToMove"] = view["aiToMove"].clone();
    }
    Ok(ok(response))
}

async fn node_games(State(shared): State<Arc<Shared>>, headers: HeaderMap) -> Response {
    let reply = async {
        let (node, _) = node_session(&shared, &headers)?;
        let (games, prizes) = with_store(&shared, move |store| {
            Ok((store.games_for_node(&node)?, store.prizes_this_week()?))
        })
        .await?;
        Ok(ok(
            json!({"schema": SCHEMA, "games": games, "prizesThisWeek": prizes}),
        ))
    }
    .await;
    respond(reply)
}

async fn bj_deal(State(shared): State<Arc<Shared>>, headers: HeaderMap, body: Bytes) -> Response {
    let reply = async {
        let (node, _) = node_session(&shared, &headers)?;
        let body = object(&body)?;
        let (request, steam) = who(&body)?;
        let stake = int_field(&body, "stake", None)?;
        let response = with_store(&shared, move |store| {
            store.blackjack_deal(&node, &steam, stake, &request, now_ms())
        })
        .await?;
        Ok(ok(response))
    }
    .await;
    respond(reply)
}

async fn bj_act(State(shared): State<Arc<Shared>>, headers: HeaderMap, body: Bytes) -> Response {
    let reply = async {
        let (node, _) = node_session(&shared, &headers)?;
        let body = object(&body)?;
        let (request, steam) = who(&body)?;
        let action = text_field(&body, "action")?;
        let response = with_store(&shared, move |store| {
            store.blackjack_act(&node, &steam, &action, &request, now_ms())
        })
        .await?;
        Ok(ok(response))
    }
    .await;
    respond(reply)
}

async fn bj_current(
    State(shared): State<Arc<Shared>>,
    headers: HeaderMap,
    UrlPath(steam): UrlPath<String>,
) -> Response {
    let reply = async {
        node_session(&shared, &headers)?;
        steam_ok(&steam)?;
        let hand = with_store(&shared, move |store| {
            store.blackjack_current(&steam, now_ms())
        })
        .await?;
        Ok(ok(json!({"schema": SCHEMA, "hand": hand})))
    }
    .await;
    respond(reply)
}

/// Up to 8 roulette bets `[{bet, tokens}]`, each 1 to 1,000,000 tokens (L9-14 #1).
fn roulette_bets(body: &Fields) -> std::result::Result<Vec<(String, i64)>, Failure> {
    match body.get("bets") {
        Some(Value::Array(items))
            if (1..=crate::arcade_casino::ROULETTE_MAX_BETS).contains(&items.len()) =>
        {
            items
                .iter()
                .map(|item| {
                    let bet = item
                        .get("bet")
                        .and_then(Value::as_str)
                        .filter(|bet| bet.len() <= 16);
                    // L9-14 #1: no bet above the largest table maximum (1,000,000).
                    let tokens = item
                        .get("tokens")
                        .and_then(Value::as_i64)
                        .filter(|tokens| (1..=1_000_000).contains(tokens));
                    match (bet, tokens) {
                        (Some(bet), Some(tokens)) => Ok((bet.to_string(), tokens)),
                        _ => Err(coded(StatusCode::BAD_REQUEST, "bets")),
                    }
                })
                .collect::<std::result::Result<Vec<_>, _>>()
        }
        _ => Err(coded(StatusCode::BAD_REQUEST, "bets")),
    }
}

async fn roulette_spin(
    State(shared): State<Arc<Shared>>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let reply = async {
        let (node, _) = node_session(&shared, &headers)?;
        let body = object(&body)?;
        let (request, steam) = who(&body)?;
        let bets = roulette_bets(&body)?;
        let response = with_store(&shared, move |store| {
            store.roulette_spin(&node, &steam, &bets, &request, now_ms())
        })
        .await?;
        Ok(ok(response))
    }
    .await;
    respond(reply)
}

async fn reels_spin(
    State(shared): State<Arc<Shared>>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let reply = async {
        let (node, _) = node_session(&shared, &headers)?;
        let body = object(&body)?;
        let (request, steam) = who(&body)?;
        let stake = int_field(&body, "stake", None)?;
        let response = with_store(&shared, move |store| {
            store.reels_spin(&node, &steam, stake, &request, now_ms())
        })
        .await?;
        Ok(ok(response))
    }
    .await;
    respond(reply)
}

async fn hilo_deal(State(shared): State<Arc<Shared>>, headers: HeaderMap, body: Bytes) -> Response {
    let reply = async {
        let (node, _) = node_session(&shared, &headers)?;
        let body = object(&body)?;
        let (request, steam) = who(&body)?;
        let stake = int_field(&body, "stake", None)?;
        let response = with_store(&shared, move |store| {
            store.hilo_deal(&node, &steam, stake, &request, now_ms())
        })
        .await?;
        Ok(ok(response))
    }
    .await;
    respond(reply)
}

async fn hilo_act(State(shared): State<Arc<Shared>>, headers: HeaderMap, body: Bytes) -> Response {
    let reply = async {
        let (node, _) = node_session(&shared, &headers)?;
        let body = object(&body)?;
        let (request, steam) = who(&body)?;
        let action = text_field(&body, "action")?;
        let response = with_store(&shared, move |store| {
            store.hilo_act(&node, &steam, &action, &request, now_ms())
        })
        .await?;
        Ok(ok(response))
    }
    .await;
    respond(reply)
}

async fn hilo_current(
    State(shared): State<Arc<Shared>>,
    headers: HeaderMap,
    UrlPath(steam): UrlPath<String>,
) -> Response {
    let reply = async {
        node_session(&shared, &headers)?;
        steam_ok(&steam)?;
        let hand = with_store(&shared, move |store| store.hilo_current(&steam, now_ms())).await?;
        Ok(ok(json!({"schema": SCHEMA, "hand": hand})))
    }
    .await;
    respond(reply)
}

async fn dice_start(
    State(shared): State<Arc<Shared>>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let reply = async {
        let (node, _) = node_session(&shared, &headers)?;
        let body = object(&body)?;
        let (request, steam) = who(&body)?;
        let entry = int_field(&body, "entry", None)?;
        let response = with_store(&shared, move |store| {
            store.dice_start(&node, &steam, entry, &request, now_ms())
        })
        .await?;
        Ok(ok(response))
    }
    .await;
    respond(reply)
}

async fn dice_act(State(shared): State<Arc<Shared>>, headers: HeaderMap, body: Bytes) -> Response {
    let reply = async {
        let (node, _) = node_session(&shared, &headers)?;
        let body = object(&body)?;
        let (request, steam) = who(&body)?;
        let action = text_field(&body, "action")?;
        let response = with_store(&shared, move |store| {
            store.dice_act(&node, &steam, &action, &request, now_ms())
        })
        .await?;
        Ok(ok(response))
    }
    .await;
    respond(reply)
}

async fn dice_current(
    State(shared): State<Arc<Shared>>,
    headers: HeaderMap,
    UrlPath(steam): UrlPath<String>,
) -> Response {
    let reply = async {
        node_session(&shared, &headers)?;
        steam_ok(&steam)?;
        let game = with_store(&shared, move |store| store.dice_current(&steam, now_ms())).await?;
        Ok(ok(json!({"schema": SCHEMA, "game": game})))
    }
    .await;
    respond(reply)
}

#[derive(Deserialize)]
struct TableQuery {
    table: Option<String>,
}

async fn holdem_tables(State(shared): State<Arc<Shared>>, headers: HeaderMap) -> Response {
    let reply = async {
        node_session(&shared, &headers)?;
        let tables = with_store(&shared, |store| store.holdem_tables()).await?;
        Ok(ok(json!({"schema": SCHEMA, "tables": tables})))
    }
    .await;
    respond(reply)
}

async fn holdem_open(
    State(shared): State<Arc<Shared>>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let reply = async {
        let (node, _) = node_session(&shared, &headers)?;
        let body = object(&body)?;
        let (request, steam) = who(&body)?;
        let small = int_field(&body, "smallBlind", None)?;
        let buy_in = int_field(&body, "buyIn", None)?;
        let seats = int_field(
            &body,
            "seats",
            Some(crate::arcade_tables::DEFAULT_SEATS as i64),
        )?;
        let response = with_store(&shared, move |store| {
            store.holdem_open(&node, &steam, small, buy_in, seats, &request, now_ms())
        })
        .await?;
        Ok(ok(response))
    }
    .await;
    respond(reply)
}

async fn holdem_join(
    State(shared): State<Arc<Shared>>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let reply = async {
        let (node, _) = node_session(&shared, &headers)?;
        let body = object(&body)?;
        let (request, steam) = who(&body)?;
        let table = text_field(&body, "table")?;
        if table.len() > 40 || !table.starts_with("ht-") {
            return Err(coded(StatusCode::BAD_REQUEST, "table"));
        }
        let buy_in = int_field(&body, "buyIn", None)?;
        let response = with_store(&shared, move |store| {
            store.holdem_join(&node, &steam, &table, buy_in, &request, now_ms())
        })
        .await?;
        Ok(ok(response))
    }
    .await;
    respond(reply)
}

async fn holdem_act(
    State(shared): State<Arc<Shared>>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let reply = async {
        let (node, _) = node_session(&shared, &headers)?;
        let body = object(&body)?;
        let (request, steam) = who(&body)?;
        let action = text_field(&body, "action")?;
        // L9-15 #7: optional hand number and street, so a late click is refused, not misapplied.
        let at = match (body.get("hand"), body.get("street")) {
            (None | Some(Value::Null), None | Some(Value::Null)) => None,
            _ => {
                let hand = int_field(&body, "hand", None)?;
                let street = text_field(&body, "street")?;
                if hand < 1 || street.len() > 16 {
                    return Err(coded(StatusCode::BAD_REQUEST, "hand"));
                }
                Some((hand as u64, street))
            }
        };
        let response = with_store(&shared, move |store| {
            store.holdem_act_at(&node, &steam, &action, at, &request, now_ms())
        })
        .await?;
        Ok(ok(response))
    }
    .await;
    respond(reply)
}

async fn holdem_leave(
    State(shared): State<Arc<Shared>>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let reply = async {
        let (node, _) = node_session(&shared, &headers)?;
        let body = object(&body)?;
        let (request, steam) = who(&body)?;
        let response = with_store(&shared, move |store| {
            store.holdem_leave(&node, &steam, &request, now_ms())
        })
        .await?;
        Ok(ok(response))
    }
    .await;
    respond(reply)
}

async fn holdem_view(
    State(shared): State<Arc<Shared>>,
    headers: HeaderMap,
    UrlPath(steam): UrlPath<String>,
    Query(query): Query<TableQuery>,
) -> Response {
    let reply = async {
        let (node, _) = node_session(&shared, &headers)?;
        steam_ok(&steam)?;
        // L9-15 #3: a player's cards only to the node they sat down from.
        let view = with_store(&shared, move |store| {
            store.holdem_view_from(Some(&node), &steam, query.table.as_deref(), now_ms())
        })
        .await?;
        Ok(ok(json!({"schema": SCHEMA, "view": view})))
    }
    .await;
    respond(reply)
}

#[derive(Deserialize)]
struct FlowQuery {
    days: Option<i64>,
    min: Option<i64>,
}

async fn holdem_flows(
    State(shared): State<Arc<Shared>>,
    headers: HeaderMap,
    Query(query): Query<FlowQuery>,
) -> Response {
    let reply = async {
        operator(&shared, &headers)?;
        let flows = with_store(&shared, move |store| {
            store.holdem_flows(query.days.unwrap_or(7), query.min.unwrap_or(500), now_ms())
        })
        .await?;
        Ok(ok(json!({"schema": SCHEMA, "flows": flows})))
    }
    .await;
    respond(reply)
}

async fn dice_tables(State(shared): State<Arc<Shared>>, headers: HeaderMap) -> Response {
    let reply = async {
        node_session(&shared, &headers)?;
        let tables = with_store(&shared, |store| store.dice_tables()).await?;
        Ok(ok(json!({"schema": SCHEMA, "tables": tables})))
    }
    .await;
    respond(reply)
}

async fn dice_table_open(
    State(shared): State<Arc<Shared>>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let reply = async {
        let (node, _) = node_session(&shared, &headers)?;
        let body = object(&body)?;
        let (request, steam) = who(&body)?;
        let entry = int_field(&body, "entry", None)?;
        let seats = int_field(&body, "seats", Some(2))?;
        let response = with_store(&shared, move |store| {
            store.dice_table_open(&node, &steam, entry, seats, &request, now_ms())
        })
        .await?;
        Ok(ok(response))
    }
    .await;
    respond(reply)
}

async fn dice_table_join(
    State(shared): State<Arc<Shared>>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let reply = async {
        let (node, _) = node_session(&shared, &headers)?;
        let body = object(&body)?;
        let (request, steam) = who(&body)?;
        let table = text_field(&body, "table")?;
        if table.len() > 40 || !table.starts_with("dt-") {
            return Err(coded(StatusCode::BAD_REQUEST, "table"));
        }
        let response = with_store(&shared, move |store| {
            store.dice_table_join(&node, &steam, &table, &request, now_ms())
        })
        .await?;
        Ok(ok(response))
    }
    .await;
    respond(reply)
}

async fn dice_table_act(
    State(shared): State<Arc<Shared>>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let reply = async {
        let (node, _) = node_session(&shared, &headers)?;
        let body = object(&body)?;
        let (request, steam) = who(&body)?;
        let action = text_field(&body, "action")?;
        let response = with_store(&shared, move |store| {
            store.dice_table_act(&node, &steam, &action, &request, now_ms())
        })
        .await?;
        Ok(ok(response))
    }
    .await;
    respond(reply)
}

async fn dice_table_leave(
    State(shared): State<Arc<Shared>>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let reply = async {
        let (node, _) = node_session(&shared, &headers)?;
        let body = object(&body)?;
        let (request, steam) = who(&body)?;
        let response = with_store(&shared, move |store| {
            store.dice_table_leave(&node, &steam, &request, now_ms())
        })
        .await?;
        Ok(ok(response))
    }
    .await;
    respond(reply)
}

async fn dice_table_view(
    State(shared): State<Arc<Shared>>,
    headers: HeaderMap,
    UrlPath(steam): UrlPath<String>,
    Query(query): Query<TableQuery>,
) -> Response {
    let reply = async {
        node_session(&shared, &headers)?;
        steam_ok(&steam)?;
        let view = with_store(&shared, move |store| {
            store.dice_table_view(&steam, query.table.as_deref())
        })
        .await?;
        Ok(ok(json!({"schema": SCHEMA, "view": view})))
    }
    .await;
    respond(reply)
}

async fn wheels(State(shared): State<Arc<Shared>>, headers: HeaderMap) -> Response {
    let reply = async {
        node_session(&shared, &headers)?;
        let wheels = with_store(&shared, |store| store.wheels()).await?;
        Ok(ok(json!({"schema": SCHEMA, "wheels": wheels})))
    }
    .await;
    respond(reply)
}

/// The wheel routes that take only the player: open, ready, leave.
async fn wheel_simple(
    shared: Arc<Shared>,
    headers: HeaderMap,
    body: Bytes,
    what: &'static str,
) -> Response {
    let reply = async {
        let (node, _) = node_session(&shared, &headers)?;
        let body = object(&body)?;
        let (request, steam) = who(&body)?;
        let response = with_store(&shared, move |store| match what {
            "open" => store.wheel_open(&node, &steam, &request, now_ms()),
            "ready" => store.wheel_ready(&node, &steam, &request, now_ms()),
            _ => store.wheel_leave(&node, &steam, &request, now_ms()),
        })
        .await?;
        Ok(ok(response))
    }
    .await;
    respond(reply)
}

async fn wheel_open(
    State(shared): State<Arc<Shared>>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    wheel_simple(shared, headers, body, "open").await
}

async fn wheel_ready(
    State(shared): State<Arc<Shared>>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    wheel_simple(shared, headers, body, "ready").await
}

async fn wheel_leave(
    State(shared): State<Arc<Shared>>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    wheel_simple(shared, headers, body, "leave").await
}

async fn wheel_join(
    State(shared): State<Arc<Shared>>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let reply = async {
        let (node, _) = node_session(&shared, &headers)?;
        let body = object(&body)?;
        let (request, steam) = who(&body)?;
        let wheel = text_field(&body, "wheel")?;
        if wheel.len() > 40 || !wheel.starts_with("rw-") {
            return Err(coded(StatusCode::BAD_REQUEST, "wheel"));
        }
        let response = with_store(&shared, move |store| {
            store.wheel_join(&node, &steam, &wheel, &request, now_ms())
        })
        .await?;
        Ok(ok(response))
    }
    .await;
    respond(reply)
}

async fn wheel_bet(State(shared): State<Arc<Shared>>, headers: HeaderMap, body: Bytes) -> Response {
    let reply = async {
        let (node, _) = node_session(&shared, &headers)?;
        let body = object(&body)?;
        let (request, steam) = who(&body)?;
        let bets = roulette_bets(&body)?;
        let response = with_store(&shared, move |store| {
            store.wheel_bet(&node, &steam, &bets, &request, now_ms())
        })
        .await?;
        Ok(ok(response))
    }
    .await;
    respond(reply)
}

async fn wheel_view(
    State(shared): State<Arc<Shared>>,
    headers: HeaderMap,
    UrlPath(steam): UrlPath<String>,
    Query(query): Query<WheelQuery>,
) -> Response {
    let reply = async {
        node_session(&shared, &headers)?;
        steam_ok(&steam)?;
        let view = with_store(&shared, move |store| {
            store.wheel_view(&steam, query.wheel.as_deref())
        })
        .await?;
        Ok(ok(json!({"schema": SCHEMA, "view": view})))
    }
    .await;
    respond(reply)
}

#[derive(Deserialize)]
struct WheelQuery {
    wheel: Option<String>,
}

async fn limits_get(
    State(shared): State<Arc<Shared>>,
    headers: HeaderMap,
    UrlPath(steam): UrlPath<String>,
) -> Response {
    let reply = async {
        node_session(&shared, &headers)?;
        steam_ok(&steam)?;
        let limits =
            with_store(&shared, move |store| store.player_limits(&steam, now_ms())).await?;
        Ok(ok(json!({"schema": SCHEMA, "limits": limits})))
    }
    .await;
    respond(reply)
}

async fn limits_set(
    State(shared): State<Arc<Shared>>,
    headers: HeaderMap,
    UrlPath(steam): UrlPath<String>,
    body: Bytes,
) -> Response {
    let reply = async {
        node_session(&shared, &headers)?;
        steam_ok(&steam)?;
        let tokens = nullable_int(&object(&body)?, "lossLimit")?;
        let limits = with_store(&shared, move |store| {
            store.set_loss_limit(&steam, tokens, now_ms())
        })
        .await?;
        Ok(ok(json!({"schema": SCHEMA, "limits": limits})))
    }
    .await;
    respond(reply)
}

async fn exclude(
    State(shared): State<Arc<Shared>>,
    headers: HeaderMap,
    UrlPath(steam): UrlPath<String>,
    body: Bytes,
) -> Response {
    let reply = async {
        node_session(&shared, &headers)?;
        steam_ok(&steam)?;
        let days = nullable_int(&object(&body)?, "days")?;
        let limits = with_store(&shared, move |store| {
            store.self_exclude(&steam, days, now_ms())
        })
        .await?;
        Ok(ok(json!({"schema": SCHEMA, "limits": limits})))
    }
    .await;
    respond(reply)
}

async fn chess_ai(State(shared): State<Arc<Shared>>, headers: HeaderMap, body: Bytes) -> Response {
    let reply = async {
        let (node, _) = node_session(&shared, &headers)?;
        let body = object(&body)?;
        let (request, steam) = who(&body)?;
        let level = text_field(&body, "level")?;
        let color = match body.get("color").and_then(Value::as_str).unwrap_or("white") {
            "white" => crate::arcade_chess::Color::White,
            "black" => crate::arcade_chess::Color::Black,
            _ => return Err(coded(StatusCode::BAD_REQUEST, "color")),
        };
        let player = steam.clone();
        let response = with_store(&shared, move |store| {
            store.chess_ai_start(&node, &player, &level, color, &request, now_ms())
        })
        .await?;
        let room = response["room"]["room"]
            .as_str()
            .unwrap_or_default()
            .to_string();
        chess_after(&shared, room, steam, response).await
    }
    .await;
    respond(reply)
}

async fn chess_invite(
    State(shared): State<Arc<Shared>>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let reply = async {
        let (node, _) = node_session(&shared, &headers)?;
        let body = object(&body)?;
        let (request, steam) = who(&body)?;
        let opponent = text_field(&body, "opponent")?;
        steam_ok(&opponent)?;
        let stake = int_field(&body, "stake", Some(0))?;
        let response = with_store(&shared, move |store| {
            store.chess_invite(&node, &steam, &opponent, stake, &request, now_ms())
        })
        .await?;
        Ok(ok(response))
    }
    .await;
    respond(reply)
}

async fn chess_join(
    State(shared): State<Arc<Shared>>,
    headers: HeaderMap,
    UrlPath(room): UrlPath<String>,
    body: Bytes,
) -> Response {
    let reply = async {
        let (node, _) = node_session(&shared, &headers)?;
        room_ok(&room)?;
        let body = object(&body)?;
        let (request, steam) = who(&body)?;
        let response = with_store(&shared, move |store| {
            store.chess_join(&node, &steam, &room, &request, now_ms())
        })
        .await?;
        Ok(ok(response))
    }
    .await;
    respond(reply)
}

async fn chess_move(
    State(shared): State<Arc<Shared>>,
    headers: HeaderMap,
    UrlPath(room): UrlPath<String>,
    body: Bytes,
) -> Response {
    let reply = async {
        let (node, _) = node_session(&shared, &headers)?;
        room_ok(&room)?;
        let body = object(&body)?;
        let (request, steam) = who(&body)?;
        let uci = text_field(&body, "uci")?;
        if uci.len() > 5 {
            return Err(coded(StatusCode::BAD_REQUEST, "uci"));
        }
        let (id, player) = (room.clone(), steam.clone());
        let response = with_store(&shared, move |store| {
            store.chess_move(&node, &player, &id, &uci, &request, now_ms())
        })
        .await?;
        chess_after(&shared, room, steam, response).await
    }
    .await;
    respond(reply)
}

async fn chess_resign(
    State(shared): State<Arc<Shared>>,
    headers: HeaderMap,
    UrlPath(room): UrlPath<String>,
    body: Bytes,
) -> Response {
    let reply = async {
        node_session(&shared, &headers)?;
        room_ok(&room)?;
        let steam = text_field(&object(&body)?, "steam")?;
        steam_ok(&steam)?;
        let response = with_store(&shared, move |store| {
            store.chess_resign(&steam, &room, now_ms())
        })
        .await?;
        Ok(ok(response))
    }
    .await;
    respond(reply)
}

#[derive(Deserialize)]
struct ViewerQuery {
    steam: Option<String>,
}

async fn chess_view(
    State(shared): State<Arc<Shared>>,
    headers: HeaderMap,
    UrlPath(room): UrlPath<String>,
    Query(query): Query<ViewerQuery>,
) -> Response {
    let reply = async {
        node_session(&shared, &headers)?;
        room_ok(&room)?;
        if let Some(steam) = &query.steam {
            steam_ok(steam)?;
        }
        let (id, viewer) = (room.clone(), query.steam.clone());
        let response = with_store(&shared, move |store| {
            store.chess_view(&id, viewer.as_deref())
        })
        .await?;
        // A reply lost to a restart (the AI still to move) is made now.
        chess_after(&shared, room, query.steam.unwrap_or_default(), response).await
    }
    .await;
    respond(reply)
}

async fn chess_mine(
    State(shared): State<Arc<Shared>>,
    headers: HeaderMap,
    UrlPath(steam): UrlPath<String>,
) -> Response {
    let reply = async {
        node_session(&shared, &headers)?;
        steam_ok(&steam)?;
        let (rooms, rating) = with_store(&shared, move |store| {
            Ok((store.chess_rooms(&steam)?, store.chess_rating(&steam)?))
        })
        .await?;
        Ok(ok(
            json!({"schema": SCHEMA, "rooms": rooms, "rating": rating}),
        ))
    }
    .await;
    respond(reply)
}

async fn snake_start(
    State(shared): State<Arc<Shared>>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let reply = async {
        let (node, _) = node_session(&shared, &headers)?;
        let (request, steam) = who(&object(&body)?)?;
        let response = with_store(&shared, move |store| {
            store.snake_start(&node, &steam, &request, now_ms())
        })
        .await?;
        Ok(ok(response))
    }
    .await;
    respond(reply)
}

async fn snake_finish(
    State(shared): State<Arc<Shared>>,
    headers: HeaderMap,
    UrlPath(run): UrlPath<String>,
    body: Bytes,
) -> Response {
    let reply = async {
        let (node, _) = node_session(&shared, &headers)?;
        if run.len() > 40 || !run.starts_with("sn-") {
            return Err(coded(StatusCode::BAD_REQUEST, "invalid-run"));
        }
        let body = object(&body)?;
        let (request, steam) = who(&body)?;
        let verified = body
            .get("verified")
            .and_then(Value::as_bool)
            .ok_or_else(|| coded(StatusCode::BAD_REQUEST, "verified"))?;
        let reason: String = body
            .get("reason")
            .and_then(Value::as_str)
            .unwrap_or("")
            .chars()
            .take(40)
            .collect();
        let score = int_field(&body, "score", Some(0))?;
        let ticks = int_field(&body, "ticks", Some(0))?;
        let flags = flag_list(&body)?;
        let response = with_store(&shared, move |store| {
            store.run_finish(
                &node,
                &steam,
                &run,
                verified,
                &reason,
                score,
                ticks,
                &flags,
                "",
                &request,
                now_ms(),
            )
        })
        .await?;
        Ok(ok(response))
    }
    .await;
    respond(reply)
}

async fn games_get(State(shared): State<Arc<Shared>>, headers: HeaderMap) -> Response {
    let reply = async {
        operator(&shared, &headers)?;
        let games = with_store(&shared, |store| store.games()).await?;
        Ok(ok(json!({"schema": SCHEMA, "games": games})))
    }
    .await;
    respond(reply)
}

async fn games_put(
    State(shared): State<Arc<Shared>>,
    headers: HeaderMap,
    UrlPath(game): UrlPath<String>,
    body: Bytes,
) -> Response {
    let reply = async {
        operator(&shared, &headers)?;
        let value: Value = parse(&body)?;
        let by = by_name(value.get("by").and_then(Value::as_str).map(str::to_string))?;
        let row = with_store(&shared, move |store| {
            store.put_game(&game, &value, &by, now_ms())
        })
        .await?;
        Ok(ok(json!({"schema": SCHEMA, "game": row})))
    }
    .await;
    respond(reply)
}

#[derive(Deserialize)]
struct LimitQuery {
    limit: Option<i64>,
}

async fn snake_best(
    State(shared): State<Arc<Shared>>,
    headers: HeaderMap,
    Query(query): Query<LimitQuery>,
) -> Response {
    let reply = async {
        operator(&shared, &headers)?;
        let best = with_store(&shared, move |store| {
            store.snake_best(query.limit.unwrap_or(20))
        })
        .await?;
        Ok(ok(json!({"schema": SCHEMA, "best": best})))
    }
    .await;
    respond(reply)
}

async fn sweep(State(shared): State<Arc<Shared>>, headers: HeaderMap, body: Bytes) -> Response {
    let reply = async {
        operator(&shared, &headers)?;
        let at = if body.is_empty() {
            None
        } else {
            nullable_int_or_absent(&object(&body)?, "atUnixMs")?
        };
        let now = match at {
            None => now_ms(),
            // A3's live proof closes a week on a test clock; release builds refuse it.
            Some(at) if cfg!(feature = "lab-clock") => at,
            Some(_) => return Err(coded(StatusCode::BAD_REQUEST, "lab-clock-not-built")),
        };
        let swept = with_store(&shared, move |store| store.sweep_games(now)).await?;
        Ok(ok(
            json!({"schema": SCHEMA, "swept": swept, "atUnixMs": now}),
        ))
    }
    .await;
    respond(reply)
}

/// An integer, `null` or absent.
fn nullable_int_or_absent(
    body: &Fields,
    key: &'static str,
) -> std::result::Result<Option<i64>, Failure> {
    match body.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(value) => value
            .as_i64()
            .map(Some)
            .ok_or_else(|| coded(StatusCode::BAD_REQUEST, key)),
    }
}

/// A node's run flags: up to 8 short kebab-case codes (unknown ones are dropped by the store).
fn flag_list(body: &Fields) -> std::result::Result<Vec<String>, Failure> {
    let Some(value) = body.get("flags") else {
        return Ok(Vec::new());
    };
    let items = match value {
        Value::Null => return Ok(Vec::new()),
        Value::Array(items) if items.len() <= 8 => items,
        _ => return Err(coded(StatusCode::BAD_REQUEST, "flags")),
    };
    items
        .iter()
        .map(|item| {
            item.as_str()
                .filter(|flag| {
                    (1..=32).contains(&flag.len())
                        && flag
                            .bytes()
                            .all(|byte| byte.is_ascii_lowercase() || byte == b'-')
                })
                .map(str::to_string)
                .ok_or_else(|| coded(StatusCode::BAD_REQUEST, "flags"))
        })
        .collect()
}

fn run_ok(run: &str) -> std::result::Result<(), Failure> {
    if heimdall_run(run) {
        Ok(())
    } else {
        Err(coded(StatusCode::BAD_REQUEST, "invalid-run"))
    }
}

fn heimdall_run(run: &str) -> bool {
    crate::arcade_games::run_game(run).is_some()
}

async fn run_start(State(shared): State<Arc<Shared>>, headers: HeaderMap, body: Bytes) -> Response {
    let reply = async {
        let (node, _) = node_session(&shared, &headers)?;
        let body = object(&body)?;
        let (request, steam) = who(&body)?;
        let game = text_field(&body, "game")?;
        let response = with_store(&shared, move |store| {
            store.run_start(&node, &steam, &game, &request, now_ms())
        })
        .await?;
        Ok(ok(response))
    }
    .await;
    respond(reply)
}

async fn run_finish(
    State(shared): State<Arc<Shared>>,
    headers: HeaderMap,
    UrlPath(run): UrlPath<String>,
    body: Bytes,
) -> Response {
    let reply = async {
        let (node, _) = node_session(&shared, &headers)?;
        run_ok(&run)?;
        let body = object(&body)?;
        let (request, steam) = who(&body)?;
        let verified = body
            .get("verified")
            .and_then(Value::as_bool)
            .ok_or_else(|| coded(StatusCode::BAD_REQUEST, "verified"))?;
        let reason: String = body
            .get("reason")
            .and_then(Value::as_str)
            .unwrap_or("")
            .chars()
            .take(40)
            .collect();
        let score = int_field(&body, "score", Some(0))?;
        let ticks = int_field(&body, "ticks", Some(0))?;
        let flags = flag_list(&body)?;
        // L9-12 A3, L9-13 #2: the input log (at most 32 KB), replayed by the Controller.
        let log = match body.get("log") {
            None | Some(Value::Null) => String::new(),
            Some(Value::String(text)) if text.len() <= crate::arcade_games::MAX_RUN_LOG => {
                text.clone()
            }
            _ => return Err(coded(StatusCode::BAD_REQUEST, "log")),
        };
        let response = with_store(&shared, move |store| {
            store.run_finish(
                &node,
                &steam,
                &run,
                verified,
                &reason,
                score,
                ticks,
                &flags,
                &log,
                &request,
                now_ms(),
            )
        })
        .await?;
        Ok(ok(response))
    }
    .await;
    respond(reply)
}

async fn hanoi_play(
    State(shared): State<Arc<Shared>>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let reply = async {
        let (node, _) = node_session(&shared, &headers)?;
        let body = object(&body)?;
        let (request, steam) = who(&body)?;
        let action = text_field(&body, "action")?;
        let from = int_field(&body, "from", Some(0))?;
        let to = int_field(&body, "to", Some(0))?;
        let response = with_store(&shared, move |store| {
            store.hanoi(&node, &steam, &action, from, to, &request, now_ms())
        })
        .await?;
        Ok(ok(response))
    }
    .await;
    respond(reply)
}

async fn hanoi_current(
    State(shared): State<Arc<Shared>>,
    headers: HeaderMap,
    UrlPath(steam): UrlPath<String>,
) -> Response {
    let reply = async {
        node_session(&shared, &headers)?;
        steam_ok(&steam)?;
        let game = with_store(&shared, move |store| store.hanoi_current(&steam)).await?;
        Ok(ok(json!({"schema": SCHEMA, "puzzle": game})))
    }
    .await;
    respond(reply)
}

async fn mines_play(
    State(shared): State<Arc<Shared>>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let reply = async {
        let (node, _) = node_session(&shared, &headers)?;
        let body = object(&body)?;
        let (request, steam) = who(&body)?;
        let action = text_field(&body, "action")?;
        let level: String = body
            .get("level")
            .and_then(Value::as_str)
            .unwrap_or("easy")
            .chars()
            .take(16)
            .collect();
        let cell: String = body
            .get("cell")
            .and_then(Value::as_str)
            .unwrap_or("")
            .chars()
            .take(8)
            .collect();
        let response = with_store(&shared, move |store| {
            store.mines(&node, &steam, &action, &level, &cell, &request, now_ms())
        })
        .await?;
        Ok(ok(response))
    }
    .await;
    respond(reply)
}

async fn mines_current(
    State(shared): State<Arc<Shared>>,
    headers: HeaderMap,
    UrlPath(steam): UrlPath<String>,
) -> Response {
    let reply = async {
        node_session(&shared, &headers)?;
        steam_ok(&steam)?;
        let game = with_store(&shared, move |store| store.mines_current(&steam)).await?;
        Ok(ok(json!({"schema": SCHEMA, "puzzle": game})))
    }
    .await;
    respond(reply)
}

#[derive(Deserialize)]
struct BoardsQuery {
    week: Option<i64>,
    rows: Option<usize>,
}

async fn player_boards(
    State(shared): State<Arc<Shared>>,
    headers: HeaderMap,
    UrlPath(steam): UrlPath<String>,
    Query(query): Query<BoardsQuery>,
) -> Response {
    let reply = async {
        node_session(&shared, &headers)?;
        steam_ok(&steam)?;
        let rows = query.rows.unwrap_or(5);
        let boards = with_store(&shared, move |store| {
            store.player_boards(&steam, rows, now_ms())
        })
        .await?;
        Ok(ok(boards))
    }
    .await;
    respond(reply)
}

async fn boards(
    State(shared): State<Arc<Shared>>,
    headers: HeaderMap,
    Query(query): Query<BoardsQuery>,
) -> Response {
    let reply = async {
        operator(&shared, &headers)?;
        let rows = query.rows.unwrap_or(10);
        let boards = with_store(&shared, move |store| {
            store.boards(query.week, rows, now_ms())
        })
        .await?;
        Ok(ok(boards))
    }
    .await;
    respond(reply)
}

#[derive(Deserialize)]
struct FlagsQuery {
    state: Option<String>,
    limit: Option<i64>,
}

async fn flags(
    State(shared): State<Arc<Shared>>,
    headers: HeaderMap,
    Query(query): Query<FlagsQuery>,
) -> Response {
    let reply = async {
        operator(&shared, &headers)?;
        let which = query.state.unwrap_or_else(|| "open".into());
        let limit = query.limit.unwrap_or(100);
        let rows = with_store(&shared, move |store| store.flags(&which, limit)).await?;
        Ok(ok(json!({"schema": SCHEMA, "flags": rows})))
    }
    .await;
    respond(reply)
}

async fn clear_flag(
    State(shared): State<Arc<Shared>>,
    headers: HeaderMap,
    UrlPath(run): UrlPath<String>,
    body: Bytes,
) -> Response {
    let reply = async {
        operator(&shared, &headers)?;
        if run.len() > 40 {
            return Err(coded(StatusCode::BAD_REQUEST, "invalid-run"));
        }
        let value: Value = parse(&body)?;
        let by = by_name(value.get("by").and_then(Value::as_str).map(str::to_string))?;
        let reason: String = value
            .get("reason")
            .and_then(Value::as_str)
            .unwrap_or("")
            .chars()
            .take(200)
            .collect();
        let cleared = with_store(&shared, move |store| {
            store.clear_flag(&run, &by, &reason, now_ms())
        })
        .await?;
        Ok(ok(cleared))
    }
    .await;
    respond(reply)
}

async fn epoch(
    State(shared): State<Arc<Shared>>,
    headers: HeaderMap,
    UrlPath(day): UrlPath<String>,
) -> Response {
    let reply = async {
        principal(&shared, &headers)?;
        let day = parse_day(&day).ok_or_else(|| coded(StatusCode::BAD_REQUEST, "invalid-day"))?;
        let epoch = with_store(&shared, move |store| store.epoch(day, now_ms())).await?;
        Ok(ok(epoch))
    }
    .await;
    respond(reply)
}

async fn prizes_get(State(shared): State<Arc<Shared>>, headers: HeaderMap) -> Response {
    let reply = async {
        operator(&shared, &headers)?;
        let state = with_store(&shared, |store| store.prizes_state(now_ms())).await?;
        Ok(ok(state))
    }
    .await;
    respond(reply)
}

async fn prizes_put(
    State(shared): State<Arc<Shared>>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let reply = async {
        operator(&shared, &headers)?;
        let body = object(&body)?;
        // L9-13 note: a field this route doesn't know (a typo such as
        // `boardOff`) is refused, never silently ignored.
        if body
            .keys()
            .any(|key| !["enabled", "revision", "by", "boardsOff"].contains(&key.as_str()))
        {
            return Err(coded(StatusCode::BAD_REQUEST, "unknown-field"));
        }
        let enabled = body
            .get("enabled")
            .and_then(Value::as_bool)
            .ok_or_else(|| coded(StatusCode::BAD_REQUEST, "enabled"))?;
        let revision = int_field(&body, "revision", None)?;
        let by = by_name(body.get("by").and_then(Value::as_str).map(str::to_string))?;
        let boards_off = match body.get("boardsOff") {
            None | Some(Value::Null) => None,
            Some(Value::Array(items)) if items.len() <= 16 => Some(
                items
                    .iter()
                    .map(|item| {
                        item.as_str()
                            .map(str::to_string)
                            .ok_or_else(|| coded(StatusCode::BAD_REQUEST, "boardsOff"))
                    })
                    .collect::<std::result::Result<Vec<_>, _>>()?,
            ),
            _ => return Err(coded(StatusCode::BAD_REQUEST, "boardsOff")),
        };
        let state = with_store(&shared, move |store| {
            store.set_prizes(enabled, boards_off, revision, &by, now_ms())
        })
        .await?;
        Ok(ok(state))
    }
    .await;
    respond(reply)
}
