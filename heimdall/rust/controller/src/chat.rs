//! L1 cross-server chat bus (slice F4 contract, built with F1): an append-only,
//! bounded log of global chat that every node long-polls and rebroadcasts.
//! The contract is agreed with L5 (`heimdall/COMMANDS.md` section 12):
//!
//! - `POST /v1/chat` (node credential): `{requestId, author, authorName,
//!   channel: "global", text, sentUnixMs}`. The origin node comes from the
//!   credential. `requestId` is an idempotent retry key. A muted or banned
//!   author is refused with 403 in the same transaction as the insert.
//! - `GET /v1/chat?after=<seq>|latest&wait=0..25` (node credential, or the
//!   operator token read-only): at most 100 messages after the cursor, from
//!   every node; the plugin skips its own. 410 `cursor-expired` when the
//!   cursor is older than the retained log or newer than its end.
//!
//! The log keeps the newest 10,000 messages and nothing older than 24 hours.
//! Store work runs on the blocking pool, never on the async runtime.

use crate::bridge::{Gate, Principal, Refusal};
use axum::body::Bytes;
use axum::extract::{DefaultBodyLimit, Query, State};
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::{Json, Router};
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use serde::Deserialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tokio::sync::Notify;

pub const SCHEMA: &str = "heimdall.chat.v1";
/// Body cap for a chat post.
pub const BODY_LIMIT: usize = 4 * 1024;
pub const MAX_TEXT_CHARS: usize = 512;
pub const MAX_AUTHOR_NAME_CHARS: usize = 64;
pub const MAX_BATCH: usize = 100;
pub const MAX_WAIT_SECONDS: u64 = 25;
pub const RETAIN_MESSAGES: i64 = 10_000;
pub const RETAIN_MS: i64 = 24 * 60 * 60 * 1000;
const APPLICATION_ID: i32 = 0x48524D4E;
const SCHEMA_VERSION: i32 = 8;
/// Measured from the request; as long as the authority store's write limit,
/// because every write here replays safely (request IDs and revisions).
const STORE_LIMIT: Duration = Duration::from_secs(30);

#[derive(Debug)]
pub enum ChatError {
    Sql(rusqlite::Error),
    NotMigrated { application_id: i32, version: i32 },
    Muted,
    Banned,
    RequestConflict,
    CursorExpired { next: i64 },
}

impl From<rusqlite::Error> for ChatError {
    fn from(error: rusqlite::Error) -> Self {
        Self::Sql(error)
    }
}

type Result<T> = std::result::Result<T, ChatError>;

/// One validated post. `origin_node` is the caller's credential node.
#[derive(Clone, Debug)]
pub struct Post {
    pub request_id: String,
    pub origin_node: String,
    pub author: String,
    pub author_name: String,
    pub text: String,
    pub sent_unix_ms: i64,
}

impl Post {
    fn digest(&self) -> [u8; 32] {
        let mut hash = Sha256::new();
        for part in [
            self.origin_node.as_str(),
            self.author.as_str(),
            self.author_name.as_str(),
            self.text.as_str(),
        ] {
            hash.update((part.len() as u64).to_be_bytes());
            hash.update(part.as_bytes());
        }
        hash.update(self.sent_unix_ms.to_be_bytes());
        hash.finalize().into()
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Message {
    pub seq: i64,
    pub origin_node: String,
    pub author: String,
    pub author_name: String,
    pub text: String,
    pub at_unix_ms: i64,
}

impl Message {
    fn to_json(&self) -> Value {
        json!({
            "seq": self.seq,
            "originNode": self.origin_node,
            "author": self.author,
            "authorName": self.author_name,
            "text": self.text,
            "atUnixMs": self.at_unix_ms,
        })
    }
}

#[derive(Debug, PartialEq, Eq)]
pub struct Posted {
    pub seq: i64,
    pub replay: bool,
}

#[derive(Debug, PartialEq, Eq)]
pub struct Batch {
    pub messages: Vec<Message>,
    pub next: i64,
}

pub enum Cursor {
    Latest,
    After(i64),
}

pub struct ChatStore {
    connection: Connection,
}

impl ChatStore {
    /// The authority store must have brought the database to v8 first.
    pub fn open(path: &Path) -> Result<Self> {
        let connection = Connection::open(path)?;
        connection.busy_timeout(Duration::from_secs(10))?;
        connection.pragma_update(None, "trusted_schema", false)?;
        let application_id: i32 =
            connection.pragma_query_value(None, "application_id", |row| row.get(0))?;
        let version: i32 = connection.pragma_query_value(None, "user_version", |row| row.get(0))?;
        if application_id != APPLICATION_ID || version < SCHEMA_VERSION {
            return Err(ChatError::NotMigrated {
                application_id,
                version,
            });
        }
        connection.pragma_update(None, "synchronous", "FULL")?;
        Ok(Self { connection })
    }

    /// Append one message, or replay the one recorded under its request ID.
    /// Mutes and bans are checked in the same transaction as the insert.
    pub fn post(&mut self, post: &Post, now: i64) -> Result<Posted> {
        let digest = post.digest();
        let transaction = self
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let recorded: Option<(i64, Vec<u8>)> = transaction
            .query_row(
                "SELECT sequence, body_sha256 FROM chat_messages WHERE request_id = ?1",
                [&post.request_id],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()?;
        if let Some((seq, recorded)) = recorded {
            return if recorded == digest {
                Ok(Posted { seq, replay: true })
            } else {
                Err(ChatError::RequestConflict)
            };
        }
        if active(&transaction, "command_bans", &post.author, now)? {
            return Err(ChatError::Banned);
        }
        if active(&transaction, "command_mutes", &post.author, now)? {
            return Err(ChatError::Muted);
        }
        transaction.execute(
            "INSERT INTO chat_messages (channel, origin_node, author, author_name, text, sent_unix_ms, request_id, body_sha256, at_unix_ms)
             VALUES ('global', ?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
            params![
                post.origin_node,
                post.author,
                post.author_name,
                post.text,
                post.sent_unix_ms,
                post.request_id,
                &digest[..],
                now
            ],
        )?;
        let seq = transaction.last_insert_rowid();
        // Retention: the newest RETAIN_MESSAGES, none older than RETAIN_MS.
        // The message just written is never pruned.
        transaction.execute(
            "DELETE FROM chat_messages WHERE sequence <= ?1 - ?2 OR (at_unix_ms < ?3 AND sequence < ?1)",
            params![seq, RETAIN_MESSAGES, now - RETAIN_MS],
        )?;
        transaction.commit()?;
        Ok(Posted { seq, replay: false })
    }

    /// The last sequence ever assigned (0 before the first message).
    pub fn latest(&self) -> Result<i64> {
        Ok(self
            .connection
            .query_row(
                "SELECT seq FROM sqlite_sequence WHERE name = 'chat_messages'",
                [],
                |row| row.get(0),
            )
            .optional()?
            .unwrap_or(0))
    }

    /// Messages after the cursor, oldest first, at most `MAX_BATCH`.
    pub fn read(&self, cursor: Cursor, now: i64) -> Result<Batch> {
        let latest = self.latest()?;
        let after = match cursor {
            Cursor::Latest => {
                return Ok(Batch {
                    messages: Vec::new(),
                    next: latest,
                });
            }
            Cursor::After(after) => after,
        };
        if after > latest {
            return Err(ChatError::CursorExpired { next: latest });
        }
        // The retained window starts at the oldest message still in the log
        // and inside the age limit; without one it starts after `latest`.
        let oldest: Option<i64> = self.connection.query_row(
            "SELECT min(sequence) FROM chat_messages WHERE at_unix_ms >= ?1",
            [now - RETAIN_MS],
            |row| row.get(0),
        )?;
        let first_retained = oldest.unwrap_or(latest + 1);
        if after + 1 < first_retained {
            return Err(ChatError::CursorExpired { next: latest });
        }
        let mut statement = self.connection.prepare(
            "SELECT sequence, origin_node, author, author_name, text, at_unix_ms FROM chat_messages
             WHERE sequence > ?1 AND at_unix_ms >= ?2 ORDER BY sequence LIMIT ?3",
        )?;
        let messages: Vec<Message> = statement
            .query_map(params![after, now - RETAIN_MS, MAX_BATCH as i64], |row| {
                Ok(Message {
                    seq: row.get(0)?,
                    origin_node: row.get(1)?,
                    author: row.get(2)?,
                    author_name: row.get(3)?,
                    text: row.get(4)?,
                    at_unix_ms: row.get(5)?,
                })
            })?
            .collect::<std::result::Result<_, _>>()?;
        let next = messages.last().map_or(after, |message| message.seq);
        Ok(Batch { messages, next })
    }
}

/// An active mute or ban: `subject = ?1 AND (expires_unix_ms IS NULL OR
/// expires_unix_ms > ?2)`, as agreed with L5.
fn active(connection: &Connection, table: &str, subject: &str, now: i64) -> Result<bool> {
    let sql = format!(
        "SELECT 1 FROM {table} WHERE subject = ?1 AND (expires_unix_ms IS NULL OR expires_unix_ms > ?2)"
    );
    Ok(connection
        .query_row(&sql, params![subject, now], |_| Ok(()))
        .optional()?
        .is_some())
}

pub fn valid_request_id(value: &str) -> bool {
    value.len() == 32
        && value
            .bytes()
            .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
}

/// A Steam ID: 1-20 decimal digits, nonzero.
pub fn valid_steam(value: &str) -> bool {
    (1..=20).contains(&value.len())
        && value.bytes().all(|byte| byte.is_ascii_digit())
        && value.parse::<u64>().is_ok_and(|steam| steam != 0)
}

// ---- HTTP -------------------------------------------------------------------

struct Shared {
    gate: Arc<Gate>,
    store: Mutex<ChatStore>,
    posted: Notify,
}

type Reply = std::result::Result<(StatusCode, Value), (StatusCode, Value)>;

/// Build the chat router. The authority store must already have opened the
/// database (it migrates it to v8).
pub fn routes(gate: Arc<Gate>, database: &Path) -> std::result::Result<Router, String> {
    let store = ChatStore::open(database)
        .map_err(|error| format!("could not open the chat store: {error:?}"))?;
    let shared = Arc::new(Shared {
        gate,
        store: Mutex::new(store),
        posted: Notify::new(),
    });
    Ok(Router::new()
        .route("/v1/chat", get(read_chat).post(post_chat))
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

fn principal(
    shared: &Shared,
    headers: &HeaderMap,
) -> std::result::Result<Principal, (StatusCode, Value)> {
    let authorization = headers
        .get(header::AUTHORIZATION)
        .and_then(|value| value.to_str().ok());
    shared.gate.authenticate(authorization).map_err(refusal)
}

fn chat_error(error: ChatError) -> (StatusCode, Value) {
    match error {
        ChatError::Muted => coded(StatusCode::FORBIDDEN, "muted"),
        ChatError::Banned => coded(StatusCode::FORBIDDEN, "banned"),
        ChatError::RequestConflict => coded(StatusCode::CONFLICT, "request-conflict"),
        ChatError::CursorExpired { next } => (
            StatusCode::GONE,
            json!({"error": "cursor-expired", "next": next}),
        ),
        ChatError::Sql(rusqlite::Error::SqliteFailure(failure, _))
            if failure.code == rusqlite::ErrorCode::DatabaseBusy =>
        {
            coded(StatusCode::SERVICE_UNAVAILABLE, "store-busy")
        }
        _ => coded(StatusCode::INTERNAL_SERVER_ERROR, "internal"),
    }
}

async fn with_store<T, F>(
    shared: &Arc<Shared>,
    work: F,
) -> std::result::Result<T, (StatusCode, Value)>
where
    T: Send + 'static,
    F: FnOnce(&mut ChatStore) -> Result<T> + Send + 'static,
{
    let shared = shared.clone();
    let task = tokio::task::spawn_blocking(move || {
        let mut store = shared
            .store
            .lock()
            .map_err(|_| coded(StatusCode::INTERNAL_SERVER_ERROR, "internal"))?;
        work(&mut store).map_err(chat_error)
    });
    match tokio::time::timeout(STORE_LIMIT, task).await {
        Ok(Ok(result)) => result,
        Ok(Err(_)) => Err(coded(StatusCode::INTERNAL_SERVER_ERROR, "internal")),
        // A timed-out post may still commit; the retry with the same
        // requestId replays it.
        Err(_) => Err(coded(StatusCode::GATEWAY_TIMEOUT, "store-timeout")),
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct PostBody {
    request_id: String,
    author: String,
    #[serde(default)]
    author_name: String,
    channel: String,
    text: String,
    sent_unix_ms: i64,
}

/// Control characters (newlines included), bidirectional overrides and
/// isolates, and zero-width or invisible formatting characters.
pub fn unsafe_text_char(character: char) -> bool {
    character.is_control()
        || matches!(
            character,
            '\u{061C}'
                | '\u{180E}'
                | '\u{200B}'..='\u{200F}'
                | '\u{202A}'..='\u{202E}'
                | '\u{2060}'..='\u{2064}'
                | '\u{2066}'..='\u{2069}'
                | '\u{FEFF}'
                | '\u{FFF9}'..='\u{FFFB}'
        )
}

/// Validate a post body. The origin node is supplied by the caller.
fn validate(body: &[u8], origin_node: &str) -> std::result::Result<Post, (StatusCode, Value)> {
    let body: PostBody =
        serde_json::from_slice(body).map_err(|_| coded(StatusCode::BAD_REQUEST, "invalid-chat"))?;
    if body.channel != "global" {
        return Err(coded(StatusCode::BAD_REQUEST, "bad-channel"));
    }
    let length = body.text.chars().count();
    if length == 0 || length > MAX_TEXT_CHARS {
        return Err(coded(StatusCode::BAD_REQUEST, "text-length"));
    }
    if !valid_request_id(&body.request_id) || !valid_steam(&body.author) || body.sent_unix_ms < 0 {
        return Err(coded(StatusCode::BAD_REQUEST, "invalid-chat"));
    }
    // L5-07 #4: a line with control, bidi or zero-width characters could
    // fake a "[Server]" line or reorder text on other servers. Refused.
    if body.text.chars().any(unsafe_text_char) {
        return Err(coded(StatusCode::BAD_REQUEST, "text-characters"));
    }
    // Names are display text only; trimmed to the column limit, never refused.
    let author_name: String = body
        .author_name
        .trim()
        .chars()
        .filter(|character| !unsafe_text_char(*character))
        .take(MAX_AUTHOR_NAME_CHARS)
        .collect();
    Ok(Post {
        request_id: body.request_id,
        origin_node: origin_node.to_owned(),
        author: body.author,
        author_name,
        text: body.text,
        sent_unix_ms: body.sent_unix_ms,
    })
}

async fn post_chat(State(shared): State<Arc<Shared>>, headers: HeaderMap, body: Bytes) -> Response {
    let session = match principal(&shared, &headers) {
        Ok(Principal::Node(session)) => session,
        Ok(Principal::Operator) => return respond(Err(refusal(Refusal::NODE_REQUIRED))),
        Err(error) => return respond(Err(error)),
    };
    let post = match validate(&body, session.node.as_str()) {
        Ok(post) => post,
        Err(error) => return respond(Err(error)),
    };
    let result = with_store(&shared, move |store| store.post(&post, now_ms())).await;
    if matches!(result, Ok(Posted { replay: false, .. })) {
        shared.posted.notify_waiters();
    }
    respond(result.map(|posted| {
        let status = if posted.replay {
            StatusCode::OK
        } else {
            StatusCode::CREATED
        };
        (
            status,
            json!({"schema": SCHEMA, "seq": posted.seq, "replay": posted.replay}),
        )
    }))
}

#[derive(Deserialize)]
struct ReadQuery {
    after: Option<String>,
    wait: Option<u64>,
}

async fn read_chat(
    State(shared): State<Arc<Shared>>,
    headers: HeaderMap,
    Query(query): Query<ReadQuery>,
) -> Response {
    if let Err(error) = principal(&shared, &headers) {
        return respond(Err(error));
    }
    let after = match query.after.as_deref() {
        None | Some("latest") => None,
        Some(value) => match value.parse::<i64>() {
            Ok(after) if after >= 0 => Some(after),
            _ => return respond(Err(coded(StatusCode::BAD_REQUEST, "invalid-cursor"))),
        },
    };
    let wait = match query.wait {
        None => 0,
        Some(wait) if wait <= MAX_WAIT_SECONDS => wait,
        Some(_) => return respond(Err(coded(StatusCode::BAD_REQUEST, "invalid-wait"))),
    };
    let read = |shared: &Arc<Shared>| {
        let shared = shared.clone();
        async move {
            with_store(&shared, move |store| {
                store.read(after.map_or(Cursor::Latest, Cursor::After), now_ms())
            })
            .await
        }
    };
    // Register for the wake-up before the first read so a post between the
    // read and the wait is not missed.
    let posted = shared.posted.notified();
    tokio::pin!(posted);
    posted.as_mut().enable();
    let mut batch = read(&shared).await;
    if after.is_some()
        && wait > 0
        && matches!(&batch, Ok(batch) if batch.messages.is_empty())
        && tokio::time::timeout(Duration::from_secs(wait), posted)
            .await
            .is_ok()
    {
        batch = read(&shared).await;
    }
    respond(batch.map(|batch| {
        (
            StatusCode::OK,
            json!({
                "schema": SCHEMA,
                "messages": batch.messages.iter().map(Message::to_json).collect::<Vec<_>>(),
                "next": batch.next,
            }),
        )
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Lab(std::path::PathBuf);

    impl Lab {
        fn new(name: &str) -> Self {
            let root = std::env::temp_dir().join(format!(
                "heimdall-chat-{name}-{}-{}",
                std::process::id(),
                now_ms()
            ));
            std::fs::create_dir_all(&root).unwrap();
            let path = root.join("controller.sqlite");
            crate::AuthorityStore::open(
                &path,
                heimdall_authority::ClusterId(std::num::NonZeroU128::new(1).unwrap()),
            )
            .unwrap();
            Self(path)
        }
    }

    impl Drop for Lab {
        fn drop(&mut self) {
            if let Some(parent) = self.0.parent() {
                let _ = std::fs::remove_dir_all(parent);
            }
        }
    }

    fn post(request: u128, author: &str, text: &str) -> Post {
        Post {
            request_id: format!("{request:032x}"),
            origin_node: "alpha".into(),
            author: author.into(),
            author_name: "Pilot".into(),
            text: text.into(),
            sent_unix_ms: 5,
        }
    }

    #[test]
    fn posts_are_sequenced_replayed_and_conflicts_refused() {
        let lab = Lab::new("seq");
        let mut store = ChatStore::open(&lab.0).unwrap();
        assert_eq!(store.latest().unwrap(), 0);
        let first = store
            .post(&post(1, "76561198000000001", "hi"), 1_000)
            .unwrap();
        assert_eq!(
            first,
            Posted {
                seq: 1,
                replay: false
            }
        );
        assert_eq!(
            store
                .post(&post(1, "76561198000000001", "hi"), 2_000)
                .unwrap(),
            Posted {
                seq: 1,
                replay: true
            }
        );
        assert!(matches!(
            store.post(&post(1, "76561198000000001", "changed"), 2_000),
            Err(ChatError::RequestConflict)
        ));
        let second = store
            .post(&post(2, "76561198000000002", "yo"), 3_000)
            .unwrap();
        assert_eq!(second.seq, 2);
        let batch = store.read(Cursor::After(0), 3_000).unwrap();
        assert_eq!(batch.next, 2);
        assert_eq!(
            batch
                .messages
                .iter()
                .map(|m| m.text.as_str())
                .collect::<Vec<_>>(),
            ["hi", "yo"]
        );
        assert_eq!(batch.messages[0].origin_node, "alpha");
        assert_eq!(store.read(Cursor::After(2), 3_000).unwrap().messages, []);
        assert_eq!(store.read(Cursor::Latest, 3_000).unwrap().next, 2);
        assert!(matches!(
            store.read(Cursor::After(3), 3_000),
            Err(ChatError::CursorExpired { next: 2 })
        ));
    }

    #[test]
    fn active_mutes_and_bans_are_refused_and_expired_ones_are_not() {
        let lab = Lab::new("mute");
        let mut store = ChatStore::open(&lab.0).unwrap();
        store
            .connection
            .execute_batch(
                "INSERT INTO command_mutes VALUES ('11', 'spam', 'operator', NULL, 0, NULL);
                 INSERT INTO command_mutes VALUES ('12', 'spam', 'operator', NULL, 0, 500);
                 INSERT INTO command_bans VALUES ('13', 'grief', 'operator', NULL, 0, 10000);",
            )
            .unwrap();
        assert!(matches!(
            store.post(&post(1, "11", "x"), 1_000),
            Err(ChatError::Muted)
        ));
        assert!(store.post(&post(2, "12", "x"), 1_000).is_ok());
        assert!(matches!(
            store.post(&post(3, "13", "x"), 1_000),
            Err(ChatError::Banned)
        ));
        assert!(store.post(&post(4, "13", "x"), 20_000).is_ok());
        // A refused post records nothing.
        assert_eq!(
            store.read(Cursor::After(0), 20_000).unwrap().messages.len(),
            2
        );
    }

    #[test]
    fn retention_drops_old_messages_and_expires_stale_cursors() {
        let lab = Lab::new("retain");
        let mut store = ChatStore::open(&lab.0).unwrap();
        store.post(&post(1, "1", "old"), 0).unwrap();
        store.post(&post(2, "1", "new"), RETAIN_MS + 10).unwrap();
        // The first message aged out when the second was written.
        assert!(matches!(
            store.read(Cursor::After(0), RETAIN_MS + 10),
            Err(ChatError::CursorExpired { next: 2 })
        ));
        let batch = store.read(Cursor::After(1), RETAIN_MS + 10).unwrap();
        assert_eq!(batch.messages.len(), 1);
        // Count limit: a cursor more than RETAIN_MESSAGES behind expires.
        let lab = Lab::new("count");
        let mut store = ChatStore::open(&lab.0).unwrap();
        store
            .connection
            .execute(
                "INSERT INTO sqlite_sequence (name, seq) VALUES ('chat_messages', ?1)",
                [RETAIN_MESSAGES + 5],
            )
            .unwrap();
        let posted = store.post(&post(9, "1", "late"), 1).unwrap();
        assert_eq!(posted.seq, RETAIN_MESSAGES + 6);
        assert!(store.read(Cursor::After(posted.seq - 1), 1).is_ok());
        assert!(matches!(
            store.read(Cursor::After(0), 1),
            Err(ChatError::CursorExpired { .. })
        ));
    }

    #[test]
    fn batches_are_capped() {
        let lab = Lab::new("cap");
        let mut store = ChatStore::open(&lab.0).unwrap();
        for index in 0..(MAX_BATCH as u128 + 5) {
            store.post(&post(index + 1, "1", "m"), 1).unwrap();
        }
        let first = store.read(Cursor::After(0), 1).unwrap();
        assert_eq!(first.messages.len(), MAX_BATCH);
        assert_eq!(first.next, MAX_BATCH as i64);
        let rest = store.read(Cursor::After(first.next), 1).unwrap();
        assert_eq!(rest.messages.len(), 5);
    }

    #[test]
    fn post_bodies_are_validated() {
        let good = br#"{"requestId":"0000000000000000000000000000000a","author":"7","authorName":"  A\u0007B  ","channel":"global","text":"hey","sentUnixMs":1}"#;
        let post = validate(good, "beta").unwrap();
        assert_eq!(post.origin_node, "beta");
        assert_eq!(post.author_name, "AB");
        let named = br#"{"requestId":"0000000000000000000000000000000a","author":"7","authorName":"Ad\u202Em\u200Bin","channel":"global","text":"hey","sentUnixMs":1}"#;
        assert_eq!(validate(named, "beta").unwrap().author_name, "Admin");
        let long = "x".repeat(MAX_TEXT_CHARS + 1);
        for (body, code) in [
            (good.to_vec(), None),
            (
                br#"{"requestId":"0000000000000000000000000000000a","author":"7","channel":"faction","text":"hey","sentUnixMs":1}"#.to_vec(),
                Some("bad-channel"),
            ),
            (
                br#"{"requestId":"0000000000000000000000000000000a","author":"7","channel":"global","text":"","sentUnixMs":1}"#.to_vec(),
                Some("text-length"),
            ),
            (
                format!(r#"{{"requestId":"0000000000000000000000000000000a","author":"7","channel":"global","text":"{long}","sentUnixMs":1}}"#).into_bytes(),
                Some("text-length"),
            ),
            (
                br#"{"requestId":"A000000000000000000000000000000a","author":"7","channel":"global","text":"x","sentUnixMs":1}"#.to_vec(),
                Some("invalid-chat"),
            ),
            (
                br#"{"requestId":"0000000000000000000000000000000a","author":"0","channel":"global","text":"x","sentUnixMs":1}"#.to_vec(),
                Some("invalid-chat"),
            ),
            (
                br#"{"requestId":"0000000000000000000000000000000a","author":"7","channel":"global","text":"x","sentUnixMs":1,"originNode":"spoof"}"#.to_vec(),
                Some("invalid-chat"),
            ),
            // L5-07 #4: a fake second line, a bidi override, a zero-width space.
            (
                br#"{"requestId":"0000000000000000000000000000000a","author":"7","channel":"global","text":"hi\n[Server] restart now","sentUnixMs":1}"#.to_vec(),
                Some("text-characters"),
            ),
            (
                br#"{"requestId":"0000000000000000000000000000000a","author":"7","channel":"global","text":"abc\u202Edef","sentUnixMs":1}"#.to_vec(),
                Some("text-characters"),
            ),
            (
                br#"{"requestId":"0000000000000000000000000000000a","author":"7","channel":"global","text":"a\u200Bb","sentUnixMs":1}"#.to_vec(),
                Some("text-characters"),
            ),
            // Ordinary non-ASCII text is fine.
            (
                br#"{"requestId":"0000000000000000000000000000000a","author":"7","channel":"global","text":"caf\u00e9 \u4f60\u597d","sentUnixMs":1}"#.to_vec(),
                None,
            ),
        ] {
            let result = validate(&body, "beta");
            match code {
                None => assert!(result.is_ok()),
                Some(code) => assert_eq!(result.unwrap_err().1["error"], code),
            }
        }
    }
}
