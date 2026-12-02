//! L5-18: welcome routes (first join and the tutorial flag, POST-RELEASE §0b).
//! A child of the commands HTTP module, so it shares its gate and reply
//! helpers. The store is `welcome.db` ([`super::super::welcome`]).
//!
//! | Route | Caller | Does |
//! |---|---|---|
//! | `POST /v1/welcome/join` `{steamId, joinId}` | node | records a join; answers `firstJoin` |
//! | `PUT /v1/welcome/players/{steamId}/tutorial` `{state}` | node or operator | `new`, `done` or `never` |
//! | `GET /v1/welcome/players/{steamId}` | node or operator | the player's row, 404 `unknown-player` |
//!
//! L9-13 #15: a node may read or change only a player whose last join it
//! reported (403 `not-your-player`), and a flag needs a join first (404).
//! | `DELETE /v1/welcome/players/{steamId}` | operator | forget: the next join is a first join |

use super::super::valid_request_id;
use super::super::welcome::{self, Asker, WelcomeError, WelcomeStore};
use super::{Shared, coded, invalid, node, operator, parse, principal, respond, store_limit};
use crate::bridge::Principal;
use axum::Router;
use axum::body::Bytes;
use axum::extract::{Path as UrlPath, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::Response;
use axum::routing::{get, post, put};
use serde::Deserialize;
use serde_json::{Value, json};
use std::sync::Arc;

pub fn routes() -> Router<Arc<Shared>> {
    Router::new()
        .route("/v1/welcome/join", post(join))
        .route(
            "/v1/welcome/players/{steam}",
            get(get_player).delete(forget),
        )
        .route("/v1/welcome/players/{steam}/tutorial", put(put_tutorial))
}

fn welcome_error(error: WelcomeError) -> (StatusCode, Value) {
    match error {
        WelcomeError::UnknownPlayer => coded(StatusCode::NOT_FOUND, "unknown-player"),
        WelcomeError::NotYourPlayer => coded(StatusCode::FORBIDDEN, "not-your-player"),
        WelcomeError::Sql(rusqlite::Error::SqliteFailure(failure, _))
            if failure.code == rusqlite::ErrorCode::DatabaseBusy =>
        {
            coded(StatusCode::SERVICE_UNAVAILABLE, "store-busy")
        }
        _ => coded(StatusCode::INTERNAL_SERVER_ERROR, "internal"),
    }
}

/// Run one welcome-store operation on the blocking pool with the commands deadline.
async fn with_welcome<T, F>(shared: &Arc<Shared>, work: F) -> Result<T, (StatusCode, Value)>
where
    T: Send + 'static,
    F: FnOnce(&mut WelcomeStore) -> Result<T, WelcomeError> + Send + 'static,
{
    let shared = shared.clone();
    let task = tokio::task::spawn_blocking(move || {
        let mut store = shared
            .welcome
            .lock()
            .map_err(|_| coded(StatusCode::INTERNAL_SERVER_ERROR, "internal"))?;
        work(&mut store).map_err(welcome_error)
    });
    match tokio::time::timeout(store_limit(), task).await {
        Ok(Ok(result)) => result,
        Ok(Err(_)) => Err(coded(StatusCode::INTERNAL_SERVER_ERROR, "internal")),
        // A timed-out join may still commit; a retry with the same joinId answers the same.
        Err(_) => Err(coded(StatusCode::GATEWAY_TIMEOUT, "store-timeout")),
    }
}

/// The node's name (`Some`), or `None` for the operator.
fn asker(shared: &Arc<Shared>, headers: &HeaderMap) -> Result<Option<String>, (StatusCode, Value)> {
    match principal(shared, headers)? {
        Principal::Node(session) => Ok(Some(session.node.as_str().to_string())),
        Principal::Operator => Ok(None),
    }
}

fn steam_id(raw: &str) -> Result<String, (StatusCode, Value)> {
    if welcome::valid_steam_id(raw) {
        Ok(raw.to_string())
    } else {
        Err(invalid("steamId"))
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct JoinBody {
    steam_id: String,
    join_id: String,
}

async fn join(State(shared): State<Arc<Shared>>, headers: HeaderMap, body: Bytes) -> Response {
    let caller = match node(&shared, &headers) {
        Ok(caller) => caller,
        Err(error) => return respond(Err(error)),
    };
    let request: JoinBody = match parse(&body, "invalid-join") {
        Ok(request) => request,
        Err(error) => return respond(Err(error)),
    };
    let steam = match steam_id(&request.steam_id) {
        Ok(steam) => steam,
        Err(error) => return respond(Err(error)),
    };
    if !valid_request_id(&request.join_id) {
        return respond(Err(invalid("joinId")));
    }
    let node_name = caller.node.unwrap_or_default();
    let now = super::now_ms();
    respond(
        with_welcome(&shared, move |store| {
            let joined = store.join(&steam, &node_name, &request.join_id, now)?;
            Ok((StatusCode::OK, joined.to_json()))
        })
        .await,
    )
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct TutorialBody {
    state: String,
}

async fn put_tutorial(
    State(shared): State<Arc<Shared>>,
    headers: HeaderMap,
    UrlPath(raw): UrlPath<String>,
    body: Bytes,
) -> Response {
    let who = match asker(&shared, &headers) {
        Ok(who) => who,
        Err(error) => return respond(Err(error)),
    };
    let steam = match steam_id(&raw) {
        Ok(steam) => steam,
        Err(error) => return respond(Err(error)),
    };
    let request: TutorialBody = match parse(&body, "invalid-tutorial") {
        Ok(request) => request,
        Err(error) => return respond(Err(error)),
    };
    if !welcome::valid_tutorial(&request.state) {
        return respond(Err(invalid("state")));
    }
    let now = super::now_ms();
    respond(
        with_welcome(&shared, move |store| {
            let asker = match &who {
                Some(node) => Asker::Node(node),
                None => Asker::Operator,
            };
            let player = store.set_tutorial(&steam, &request.state, asker, now)?;
            Ok((StatusCode::OK, player.to_json()))
        })
        .await,
    )
}

async fn get_player(
    State(shared): State<Arc<Shared>>,
    headers: HeaderMap,
    UrlPath(raw): UrlPath<String>,
) -> Response {
    let who = match asker(&shared, &headers) {
        Ok(who) => who,
        Err(error) => return respond(Err(error)),
    };
    let steam = match steam_id(&raw) {
        Ok(steam) => steam,
        Err(error) => return respond(Err(error)),
    };
    respond(
        with_welcome(&shared, move |store| {
            let asker = match &who {
                Some(node) => Asker::Node(node),
                None => Asker::Operator,
            };
            match store.player(&steam, asker)? {
                Some(player) => Ok((StatusCode::OK, player.to_json())),
                None => Err(WelcomeError::UnknownPlayer),
            }
        })
        .await,
    )
}

async fn forget(
    State(shared): State<Arc<Shared>>,
    headers: HeaderMap,
    UrlPath(raw): UrlPath<String>,
) -> Response {
    if let Err(error) = operator(&shared, &headers) {
        return respond(Err(error));
    }
    let steam = match steam_id(&raw) {
        Ok(steam) => steam,
        Err(error) => return respond(Err(error)),
    };
    respond(
        with_welcome(&shared, move |store| {
            if store.forget(&steam)? {
                Ok((StatusCode::OK, json!({"forgotten": steam})))
            } else {
                Err(WelcomeError::UnknownPlayer)
            }
        })
        .await,
    )
}
