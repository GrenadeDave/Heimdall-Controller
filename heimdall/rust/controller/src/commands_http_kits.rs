//! L5-09: kit routes (`heimdall/COMMANDS.md` section 17). A child of the
//! commands HTTP module, so it shares its gate, store and reply helpers.

use super::super::kits::{self, KitDraft};
use super::super::store::Reserve;
use super::super::{valid_request_id, valid_subject};
use super::{Shared, invalid, node, operator, parse, respond, with_store};
use axum::Router;
use axum::body::Bytes;
use axum::extract::{DefaultBodyLimit, Path as UrlPath, Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::Response;
use axum::routing::{get, post, put};
use serde::Deserialize;
use serde_json::{Value, json};
use std::sync::Arc;

/// An editor body: one kit with an icon of at most 16 KiB.
pub const KIT_BODY_LIMIT: usize = 64 * 1024;

pub fn routes() -> Router<Arc<Shared>> {
    Router::new()
        .route("/v1/kits/catalog", get(list_kits))
        .route(
            "/v1/kits/catalog/{id}",
            put(put_kit)
                .delete(delete_kit)
                .layer(DefaultBodyLimit::max(KIT_BODY_LIMIT)),
        )
        .route("/v1/kits/claims", get(list_claims).post(reserve))
        .route("/v1/kits/claims/{claim}/outcome", post(outcome))
        .route("/v1/kits/claims/{claim}/resolve", post(resolve))
        .route("/v1/kits/sync", post(sync))
        .route("/v1/kits/reconcile", get(reconcile))
}

fn now_ms() -> i64 {
    super::now_ms()
}

// ---- operator: the editor ----------------------------------------------------

async fn list_kits(State(shared): State<Arc<Shared>>, headers: HeaderMap) -> Response {
    if let Err(error) = operator(&shared, &headers) {
        return respond(Err(error));
    }
    respond(with_store(&shared, |store| Ok((StatusCode::OK, store.kits()?))).await)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct PutKit {
    /// The revision the editor read; absent to create.
    #[serde(default)]
    revision: Option<u32>,
    kit: KitDraft,
}

async fn put_kit(
    State(shared): State<Arc<Shared>>,
    headers: HeaderMap,
    UrlPath(id): UrlPath<String>,
    body: Bytes,
) -> Response {
    if let Err(error) = operator(&shared, &headers) {
        return respond(Err(error));
    }
    if !kits::valid_kit_id(&id) {
        return respond(Err(invalid("id")));
    }
    let body = match parse::<PutKit>(&body, "invalid-kit") {
        Ok(body) => body,
        Err(error) => return respond(Err(error)),
    };
    if let Err(field) = kits::validate(&body.kit) {
        return respond(Err(invalid(field)));
    }
    let now = now_ms();
    let created = body.revision.is_none();
    respond(
        with_store(&shared, move |store| {
            let kit = store.put_kit(&id, body.revision, body.kit, now)?;
            let status = if created {
                StatusCode::CREATED
            } else {
                StatusCode::OK
            };
            Ok((status, kit))
        })
        .await,
    )
}

#[derive(Deserialize)]
struct RevisionQuery {
    revision: Option<u32>,
}

async fn delete_kit(
    State(shared): State<Arc<Shared>>,
    headers: HeaderMap,
    UrlPath(id): UrlPath<String>,
    Query(query): Query<RevisionQuery>,
) -> Response {
    if let Err(error) = operator(&shared, &headers) {
        return respond(Err(error));
    }
    let Some(revision) = query.revision.filter(|_| kits::valid_kit_id(&id)) else {
        return respond(Err(invalid("revision")));
    };
    let now = now_ms();
    respond(
        with_store(&shared, move |store| {
            store.delete_kit(&id, revision, now)?;
            Ok((StatusCode::OK, json!({"deleted": id})))
        })
        .await,
    )
}

#[derive(Deserialize)]
struct ClaimsQuery {
    subject: Option<String>,
    kit: Option<String>,
    before: Option<i64>,
    limit: Option<i64>,
}

async fn list_claims(
    State(shared): State<Arc<Shared>>,
    headers: HeaderMap,
    Query(query): Query<ClaimsQuery>,
) -> Response {
    if let Err(error) = operator(&shared, &headers) {
        return respond(Err(error));
    }
    if query
        .subject
        .as_deref()
        .is_some_and(|subject| !valid_subject(subject))
    {
        return respond(Err(invalid("subject")));
    }
    if query
        .kit
        .as_deref()
        .is_some_and(|kit| !kits::valid_kit_id(kit))
    {
        return respond(Err(invalid("kit")));
    }
    respond(
        with_store(&shared, move |store| {
            let claims = store.kit_claims(
                query.subject.as_deref(),
                query.kit.as_deref(),
                query.before,
                query.limit.unwrap_or(100),
            )?;
            Ok((StatusCode::OK, json!({"claims": claims})))
        })
        .await,
    )
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ResolveBody {
    state: String,
}

async fn resolve(
    State(shared): State<Arc<Shared>>,
    headers: HeaderMap,
    UrlPath(claim): UrlPath<String>,
    body: Bytes,
) -> Response {
    if let Err(error) = operator(&shared, &headers) {
        return respond(Err(error));
    }
    if !valid_request_id(&claim) {
        return respond(Err(invalid("claim")));
    }
    let body = match parse::<ResolveBody>(&body, "invalid-resolve") {
        Ok(body) => body,
        Err(error) => return respond(Err(error)),
    };
    let now = now_ms();
    respond(
        with_store(&shared, move |store| {
            Ok((
                StatusCode::OK,
                store.resolve_kit_claim(&claim, &body.state, now)?,
            ))
        })
        .await,
    )
}

// ---- node: sync, reserve, outcome, reconcile ---------------------------------

#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct SyncBody {
    #[serde(default)]
    catalog_revision: i64,
    #[serde(default)]
    players: Vec<String>,
}

async fn sync(State(shared): State<Arc<Shared>>, headers: HeaderMap, body: Bytes) -> Response {
    if let Err(error) = node(&shared, &headers) {
        return respond(Err(error));
    }
    let body = match parse::<SyncBody>(&body, "invalid-kit-sync") {
        Ok(body) => body,
        Err(error) => return respond(Err(error)),
    };
    if body.players.len() > kits::MAX_SYNC_PLAYERS
        || body.players.iter().any(|player| !valid_subject(player))
    {
        return respond(Err(invalid("players")));
    }
    let now = now_ms();
    respond(
        with_store(&shared, move |store| {
            Ok((
                StatusCode::OK,
                store.kit_sync(body.catalog_revision, &body.players, now)?,
            ))
        })
        .await,
    )
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct ReserveBody {
    request_id: String,
    subject: String,
    kit_id: String,
    #[serde(default)]
    kit_revision: Option<u32>,
}

async fn reserve(State(shared): State<Arc<Shared>>, headers: HeaderMap, body: Bytes) -> Response {
    let caller = match node(&shared, &headers) {
        Ok(caller) => caller,
        Err(error) => return respond(Err(error)),
    };
    let body = match parse::<ReserveBody>(&body, "invalid-kit-claim") {
        Ok(body) => body,
        Err(error) => return respond(Err(error)),
    };
    if !valid_request_id(&body.request_id) {
        return respond(Err(invalid("requestId")));
    }
    if !valid_subject(&body.subject) {
        return respond(Err(invalid("subject")));
    }
    if !kits::valid_kit_id(&body.kit_id) {
        return respond(Err(invalid("kitId")));
    }
    let now = now_ms();
    respond(
        with_store(&shared, move |store| {
            let reply = match store.reserve_kit(
                &caller,
                &body.request_id,
                &body.subject,
                &body.kit_id,
                body.kit_revision,
                now,
            )? {
                Reserve::Reserved { claim, replayed } => (
                    if replayed {
                        StatusCode::OK
                    } else {
                        StatusCode::CREATED
                    },
                    json!({"state": "reserved", "claim": claim, "replayed": replayed}),
                ),
                Reserve::Refused {
                    reason,
                    next_claim_at,
                } => (
                    StatusCode::OK,
                    json!({"state": "refused", "reason": reason, "nextClaimAtUnixMs": next_claim_at}),
                ),
            };
            Ok(reply)
        })
        .await,
    )
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct OutcomeBody {
    state: String,
    #[serde(default)]
    reason: Option<String>,
}

async fn outcome(
    State(shared): State<Arc<Shared>>,
    headers: HeaderMap,
    UrlPath(claim): UrlPath<String>,
    body: Bytes,
) -> Response {
    let caller = match node(&shared, &headers) {
        Ok(caller) => caller,
        Err(error) => return respond(Err(error)),
    };
    if !valid_request_id(&claim) {
        return respond(Err(invalid("claim")));
    }
    let body = match parse::<OutcomeBody>(&body, "invalid-kit-outcome") {
        Ok(body) => body,
        Err(error) => return respond(Err(error)),
    };
    if !matches!(
        body.state.as_str(),
        "delivered" | "cancelled" | "rolled-back"
    ) {
        return respond(Err(invalid("state")));
    }
    if body
        .reason
        .as_deref()
        .is_some_and(|reason| !kits::valid_reason(reason))
    {
        return respond(Err(invalid("reason")));
    }
    let now = now_ms();
    respond(
        with_store(&shared, move |store| {
            Ok((
                StatusCode::OK,
                store.kit_outcome(&caller, &claim, &body.state, body.reason.as_deref(), now)?,
            ))
        })
        .await,
    )
}

async fn reconcile(State(shared): State<Arc<Shared>>, headers: HeaderMap) -> Response {
    let caller = match node(&shared, &headers) {
        Ok(caller) => caller,
        Err(error) => return respond(Err(error)),
    };
    let now = now_ms();
    respond(
        with_store(&shared, move |store| {
            let claims: Vec<Value> = store.kit_reconcile(&caller, now)?;
            Ok((StatusCode::OK, json!({"claims": claims})))
        })
        .await,
    )
}
