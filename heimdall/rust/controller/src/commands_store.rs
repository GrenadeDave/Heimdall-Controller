//! Schemas v7 and v8 (L5): command ranks, rank assignments, bans, settings and
//! the command audit log (v7), and chat mutes (v8), in the Controller's
//! authority database.
//!
//! Both only add tables; they never rewrite an older row. The authority
//! store's migration chain runs [`MIGRATION_V7`] and [`MIGRATION_V8`] (L1);
//! [`CommandStore::open`] only checks the database is already at v8. Every
//! statement stays `CREATE TABLE IF NOT EXISTS`, so a v6 database that a
//! slice A/B Controller already extended migrates with every row kept.

#[path = "commands_store_kits.rs"]
mod kits_store;
pub use kits_store::{ClaimRow, MIGRATION_V9, Reserve};

use super::ext::{ExtensionSpec, Overrides, Registry};
use super::respawn;
use super::settings;
use super::{
    CommandSpec, EXTENSION_PREFIX, Level, Rank, Verdict, custom_rank, decide, rank_change, spec,
};
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use serde_json::{Value, json};
use std::path::Path;
use std::time::Duration;

/// The authority store's `application_id` ("HRMN").
pub const APPLICATION_ID: i32 = 0x48524D4E;
/// The schema v7 builds on (L2's backup index); used by the migration tests.
#[cfg(test)]
const BASE_SCHEMA_VERSION: i32 = 6;
/// The lowest store schema that has every command table (v8 adds mutes, v9 kits).
pub const COMMANDS_SCHEMA_VERSION: i32 = 9;
/// Newest audit rows kept; older rows are pruned on insert.
pub const AUDIT_LIMIT: i64 = 100_000;
/// Largest audit page.
pub const AUDIT_PAGE_LIMIT: i64 = 500;
/// Longest timed `!mute` (30 days).
pub const MAX_MUTE_MINUTES: i64 = 30 * 24 * 60;

pub const MIGRATION_V7: &str = "
CREATE TABLE IF NOT EXISTS command_ranks (
    name TEXT PRIMARY KEY CHECK (length(name) BETWEEN 1 AND 32),
    base TEXT NOT NULL CHECK (base IN ('player', 'moderator', 'admin')),
    grants TEXT NOT NULL,
    denies TEXT NOT NULL,
    updated_unix_ms INTEGER NOT NULL
);
CREATE TABLE IF NOT EXISTS command_rank_assignments (
    subject TEXT PRIMARY KEY CHECK (length(subject) BETWEEN 1 AND 20),
    rank TEXT NOT NULL CHECK (length(rank) BETWEEN 1 AND 32),
    updated_unix_ms INTEGER NOT NULL
);
CREATE TABLE IF NOT EXISTS command_bans (
    subject TEXT PRIMARY KEY CHECK (length(subject) BETWEEN 1 AND 20),
    reason TEXT NOT NULL CHECK (length(reason) <= 256),
    banned_by TEXT NOT NULL,
    request_id TEXT,
    created_unix_ms INTEGER NOT NULL,
    expires_unix_ms INTEGER
);
CREATE TABLE IF NOT EXISTS command_settings (
    key TEXT PRIMARY KEY,
    value TEXT NOT NULL,
    updated_unix_ms INTEGER NOT NULL
);
CREATE TABLE IF NOT EXISTS command_audit (
    seq INTEGER PRIMARY KEY AUTOINCREMENT,
    request_id TEXT UNIQUE,
    at_unix_ms INTEGER NOT NULL,
    node TEXT,
    session TEXT,
    actor TEXT NOT NULL,
    actor_rank TEXT NOT NULL,
    command TEXT NOT NULL,
    target TEXT,
    target_subject TEXT,
    arguments TEXT NOT NULL,
    decision TEXT NOT NULL CHECK (decision IN ('allowed', 'denied')),
    reason TEXT NOT NULL,
    outcome TEXT CHECK (outcome IN ('pending', 'succeeded', 'failed')),
    detail TEXT,
    outcome_unix_ms INTEGER
);
CREATE INDEX IF NOT EXISTS command_audit_actor ON command_audit (actor, seq);
CREATE TABLE IF NOT EXISTS command_rank_changes (
    request_id TEXT PRIMARY KEY,
    subject TEXT NOT NULL CHECK (length(subject) BETWEEN 1 AND 20),
    previous_rank TEXT NOT NULL,
    new_rank TEXT NOT NULL CHECK (length(new_rank) BETWEEN 1 AND 32)
);
";

/// Schema v8 (L5 part): chat mutes for the cross-server chat bus, mirroring
/// `command_bans`. The single source: L1's authority-store chain refers to this
/// constant and runs it in every branch that reaches v8 (`heimdall/COMMANDS.md`
/// section 12). Order (L1-06): this text runs first, on the v7 schema, then
/// L1's own v8 statements. `CREATE TABLE IF NOT EXISTS` throughout.
pub const MIGRATION_V8: &str = "
CREATE TABLE IF NOT EXISTS command_mutes (
    subject TEXT PRIMARY KEY CHECK (length(subject) BETWEEN 1 AND 20),
    reason TEXT NOT NULL CHECK (length(reason) <= 256),
    muted_by TEXT NOT NULL,
    request_id TEXT,
    created_unix_ms INTEGER NOT NULL,
    expires_unix_ms INTEGER
);
CREATE INDEX IF NOT EXISTS command_mutes_expiry ON command_mutes (expires_unix_ms);
";

#[derive(Debug)]
pub enum CommandStoreError {
    Sql(rusqlite::Error),
    NotMigrated {
        application_id: i32,
        version: i32,
    },
    UnknownRank,
    UnknownCommand,
    UnknownSpawnPoint,
    RankInUse,
    UnknownRequest,
    RequestConflict,
    WrongNode,
    NotAllowed,
    OutcomeConflict,
    MissingTarget,
    Corrupt,
    /// L5-09: no kit with that ID.
    UnknownKit,
    /// L5-09: the kit's revision is not the one the editor read.
    KitConflict,
    /// L5-09: the catalog holds `kits::MAX_KITS` kits.
    CatalogFull,
    /// L5-09: no claim with that ID.
    UnknownClaim,
}

impl From<rusqlite::Error> for CommandStoreError {
    fn from(error: rusqlite::Error) -> Self {
        CommandStoreError::Sql(error)
    }
}

type Result<T> = std::result::Result<T, CommandStoreError>;

/// Who asked: a node session (plugin) or the operator.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Caller {
    pub node: Option<String>,
    pub session: Option<String>,
}

impl Caller {
    pub fn operator() -> Caller {
        Caller {
            node: None,
            session: None,
        }
    }

    fn label(&self) -> String {
        match &self.node {
            Some(node) => format!("node:{node}"),
            None => "operator".to_string(),
        }
    }
}

/// One authorize request from a node.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AuthorizeRequest {
    pub request_id: String,
    pub actor: String,
    pub command: String,
    pub target: Option<String>,
    pub target_subject: Option<String>,
    pub arguments: Vec<String>,
    /// L7: where the request came from when not chat (`panel`). There is no
    /// audit column for it (that would be schema v9); it is kept as the row's
    /// `detail`, `origin=<value>`, until an outcome with its own detail replaces it.
    pub origin: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Ban {
    pub subject: String,
    pub reason: String,
    pub banned_by: String,
    pub request_id: Option<String>,
    pub created_unix_ms: i64,
    pub expires_unix_ms: Option<i64>,
}

impl Ban {
    pub fn to_json(&self) -> Value {
        json!({
            "subject": self.subject,
            "reason": self.reason,
            "bannedBy": self.banned_by,
            "requestId": self.request_id,
            "createdUnixMs": self.created_unix_ms.to_string(),
            "expiresUnixMs": self.expires_unix_ms.map(|v| v.to_string()),
        })
    }

    /// The same row read from `command_mutes`.
    pub fn to_mute_json(&self) -> Value {
        json!({
            "subject": self.subject,
            "reason": self.reason,
            "mutedBy": self.banned_by,
            "requestId": self.request_id,
            "createdUnixMs": self.created_unix_ms.to_string(),
            "expiresUnixMs": self.expires_unix_ms.map(|v| v.to_string()),
        })
    }
}

pub struct CommandStore {
    connection: Connection,
    /// SDK extension commands per node (in memory, see `commands::ext`).
    extensions: Registry,
    /// Slice H: each node's live shared spawn points (in memory).
    respawn: respawn::Mirror,
}

fn set_json(values: &std::collections::BTreeSet<String>) -> String {
    serde_json::to_string(values).unwrap_or_else(|_| "[]".into())
}

fn parse_set(text: &str) -> Result<Vec<String>> {
    serde_json::from_str(text).map_err(|_| CommandStoreError::Corrupt)
}

impl CommandStore {
    /// Open the authority database the Controller already migrated to v9 or
    /// later (`AuthorityStore::open` runs the migration). Nothing is created
    /// or changed here: an older or foreign database is refused.
    pub fn open(path: &Path) -> Result<CommandStore> {
        let connection = Connection::open(path)?;
        connection.busy_timeout(Duration::from_secs(2))?;
        connection.pragma_update(None, "trusted_schema", false)?;
        let application_id: i32 =
            connection.pragma_query_value(None, "application_id", |row| row.get(0))?;
        let version: i32 = connection.pragma_query_value(None, "user_version", |row| row.get(0))?;
        if application_id != APPLICATION_ID || version < COMMANDS_SCHEMA_VERSION {
            return Err(CommandStoreError::NotMigrated {
                application_id,
                version,
            });
        }
        connection.pragma_update(None, "synchronous", "FULL")?;
        Ok(CommandStore {
            connection,
            extensions: Registry::default(),
            respawn: respawn::Mirror::default(),
        })
    }

    // ---- ranks -------------------------------------------------------------

    pub fn custom_ranks(&self) -> Result<Vec<Rank>> {
        let mut statement = self
            .connection
            .prepare("SELECT name, base, grants, denies FROM command_ranks ORDER BY name")?;
        let rows = statement.query_map([], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
                row.get::<_, String>(3)?,
            ))
        })?;
        let mut ranks = Vec::new();
        for row in rows {
            let (name, base, grants, denies) = row?;
            ranks.push(
                custom_rank(&name, &base, &parse_set(&grants)?, &parse_set(&denies)?)
                    .map_err(|_| CommandStoreError::Corrupt)?,
            );
        }
        Ok(ranks)
    }

    /// A built-in rank, or a custom rank from the table.
    pub fn rank(&self, name: &str) -> Result<Option<Rank>> {
        if let Some(level) = Level::parse(name) {
            return Ok(Some(Rank::builtin(level)));
        }
        let row = self
            .connection
            .query_row(
                "SELECT base, grants, denies FROM command_ranks WHERE name = ?1",
                [name],
                |row| {
                    Ok((
                        row.get::<_, String>(0)?,
                        row.get::<_, String>(1)?,
                        row.get::<_, String>(2)?,
                    ))
                },
            )
            .optional()?;
        match row {
            None => Ok(None),
            Some((base, grants, denies)) => Ok(Some(
                custom_rank(name, &base, &parse_set(&grants)?, &parse_set(&denies)?)
                    .map_err(|_| CommandStoreError::Corrupt)?,
            )),
        }
    }

    pub fn put_rank(&mut self, rank: &Rank, now: i64) -> Result<bool> {
        let transaction = self
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let existed: Option<String> = transaction
            .query_row(
                "SELECT name FROM command_ranks WHERE name = ?1",
                [&rank.name],
                |row| row.get(0),
            )
            .optional()?;
        transaction.execute(
            "INSERT INTO command_ranks (name, base, grants, denies, updated_unix_ms)
             VALUES (?1, ?2, ?3, ?4, ?5)
             ON CONFLICT (name) DO UPDATE SET base = excluded.base, grants = excluded.grants,
                 denies = excluded.denies, updated_unix_ms = excluded.updated_unix_ms",
            params![
                rank.name,
                rank.base.name(),
                set_json(&rank.grants),
                set_json(&rank.denies),
                now
            ],
        )?;
        audit_operator(
            &transaction,
            now,
            "rank.put",
            Some(&rank.name),
            None,
            json!({"base": rank.base.name(), "grants": rank.grants, "denies": rank.denies}),
        )?;
        transaction.commit()?;
        Ok(existed.is_none())
    }

    /// Refused while any subject is assigned to the rank.
    pub fn delete_rank(&mut self, name: &str, now: i64) -> Result<()> {
        let transaction = self
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let in_use: i64 = transaction.query_row(
            "SELECT count(*) FROM command_rank_assignments WHERE rank = ?1",
            [name],
            |row| row.get(0),
        )?;
        if in_use > 0 {
            return Err(CommandStoreError::RankInUse);
        }
        if transaction.execute("DELETE FROM command_ranks WHERE name = ?1", [name])? == 0 {
            return Err(CommandStoreError::UnknownRank);
        }
        audit_operator(
            &transaction,
            now,
            "rank.delete",
            Some(name),
            None,
            json!([]),
        )?;
        transaction.commit()?;
        Ok(())
    }

    // ---- assignments -------------------------------------------------------

    pub fn assignments(&self) -> Result<Vec<(String, String, i64)>> {
        let mut statement = self.connection.prepare(
            "SELECT subject, rank, updated_unix_ms FROM command_rank_assignments ORDER BY subject",
        )?;
        let rows = statement.query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))?;
        Ok(rows.collect::<std::result::Result<_, _>>()?)
    }

    /// The subject's effective rank: its assignment, or `player`.
    pub fn effective_rank(&self, subject: &str) -> Result<Rank> {
        effective_rank(&self.connection, subject)
    }

    pub fn assign(&mut self, subject: &str, rank: &str, now: i64) -> Result<()> {
        let transaction = self
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        if Level::parse(rank).is_none() {
            let known: Option<String> = transaction
                .query_row(
                    "SELECT name FROM command_ranks WHERE name = ?1",
                    [rank],
                    |row| row.get(0),
                )
                .optional()?;
            if known.is_none() {
                return Err(CommandStoreError::UnknownRank);
            }
        }
        transaction.execute(
            "INSERT INTO command_rank_assignments (subject, rank, updated_unix_ms) VALUES (?1, ?2, ?3)
             ON CONFLICT (subject) DO UPDATE SET rank = excluded.rank, updated_unix_ms = excluded.updated_unix_ms",
            params![subject, rank, now],
        )?;
        audit_operator(
            &transaction,
            now,
            "rank.assign",
            Some(subject),
            Some(subject),
            json!([rank]),
        )?;
        transaction.commit()?;
        Ok(())
    }

    pub fn unassign(&mut self, subject: &str, now: i64) -> Result<bool> {
        let transaction = self
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let removed = transaction.execute(
            "DELETE FROM command_rank_assignments WHERE subject = ?1",
            [subject],
        )? > 0;
        if removed {
            audit_operator(
                &transaction,
                now,
                "rank.unassign",
                Some(subject),
                Some(subject),
                json!([]),
            )?;
        }
        transaction.commit()?;
        Ok(removed)
    }

    // ---- bans --------------------------------------------------------------

    /// Bans in force at `now` (expired ones are kept but not listed).
    pub fn bans(&self, now: i64) -> Result<Vec<Ban>> {
        restrictions(&self.connection, Restriction::Ban, now)
    }

    // ---- mutes (slice D) ---------------------------------------------------

    /// Chat mutes in force at `now`; the chat bus refuses their posts. The
    /// row type is [`Ban`] (`banned_by` holds `muted_by`).
    pub fn mutes(&self, now: i64) -> Result<Vec<Ban>> {
        restrictions(&self.connection, Restriction::Mute, now)
    }

    pub fn mute(&self, subject: &str, now: i64) -> Result<Option<Ban>> {
        active_restriction(&self.connection, Restriction::Mute, subject, now)
    }

    pub fn put_mute(&mut self, mute: &Ban) -> Result<()> {
        let transaction = self
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        insert_restriction(&transaction, Restriction::Mute, mute)?;
        audit_operator(
            &transaction,
            mute.created_unix_ms,
            "mute.put",
            Some(&mute.subject),
            Some(&mute.subject),
            json!([mute.reason]),
        )?;
        transaction.commit()?;
        Ok(())
    }

    pub fn delete_mute(&mut self, subject: &str, now: i64) -> Result<bool> {
        let transaction = self
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let removed =
            transaction.execute("DELETE FROM command_mutes WHERE subject = ?1", [subject])? > 0;
        if removed {
            audit_operator(
                &transaction,
                now,
                "mute.delete",
                Some(subject),
                Some(subject),
                json!([]),
            )?;
        }
        transaction.commit()?;
        Ok(removed)
    }

    pub fn ban(&self, subject: &str, now: i64) -> Result<Option<Ban>> {
        active_ban(&self.connection, subject, now)
    }

    pub fn put_ban(&mut self, ban: &Ban) -> Result<()> {
        let transaction = self
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        insert_ban(&transaction, ban)?;
        audit_operator(
            &transaction,
            ban.created_unix_ms,
            "ban.put",
            Some(&ban.subject),
            Some(&ban.subject),
            json!([ban.reason]),
        )?;
        transaction.commit()?;
        Ok(())
    }

    pub fn delete_ban(&mut self, subject: &str, now: i64) -> Result<bool> {
        let transaction = self
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let removed =
            transaction.execute("DELETE FROM command_bans WHERE subject = ?1", [subject])? > 0;
        if removed {
            audit_operator(
                &transaction,
                now,
                "ban.delete",
                Some(subject),
                Some(subject),
                json!([]),
            )?;
        }
        transaction.commit()?;
        Ok(removed)
    }

    // ---- settings ----------------------------------------------------------

    pub fn motd(&self) -> Result<String> {
        Ok(self
            .connection
            .query_row(
                "SELECT value FROM command_settings WHERE key = 'motd'",
                [],
                |row| row.get(0),
            )
            .optional()?
            .unwrap_or_default())
    }

    pub fn set_motd(&mut self, motd: &str, now: i64) -> Result<()> {
        let transaction = self
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        transaction.execute(
            "INSERT INTO command_settings (key, value, updated_unix_ms) VALUES ('motd', ?1, ?2)
             ON CONFLICT (key) DO UPDATE SET value = excluded.value, updated_unix_ms = excluded.updated_unix_ms",
            params![motd, now],
        )?;
        audit_operator(&transaction, now, "motd.put", None, None, json!([motd]))?;
        transaction.commit()?;
        Ok(())
    }

    /// One validated setting (`votes`, `auto`, `join`), or its default.
    pub fn setting(&self, key: &str) -> Result<Value> {
        setting_row(&self.connection, key)
    }

    /// Everything the plugin reads in one call.
    /// Every setting. A node caller also gets `pveHere`, the PvE it enforces
    /// (L5-10); the operator sees only the stored `pve`.
    pub fn plugin_settings(&self, node: Option<&str>) -> Result<Value> {
        let pve = self.setting("pve")?;
        let mut settings = json!({
            "schema": "heimdall.command-settings.v1",
            "motd": self.motd()?,
            "votes": self.setting("votes")?,
            "auto": self.setting("auto")?,
            "join": self.setting("join")?,
            "extensions": self.setting("extensions")?,
            "chat": self.setting("chat")?,
            "respawn": self.setting("respawn")?,
            "pve": pve,
            "staff": self.setting("staff")?,
        });
        if let Some(node) = node {
            settings["pveHere"] = super::pve::for_node(&super::pve::parse(&settings["pve"]), node);
            if let Some(panel) = self.panel_for(node)? {
                settings["panel"] = panel;
            }
        }
        Ok(settings)
    }

    /// L5-11: the panel switches a node gets, as L7's `PUT /v1/panel/settings`
    /// stored them: its own `panel:<node>` row, else the cluster's `panel`
    /// row, else none (the plugin then uses its defaults). Served as stored;
    /// the plugin validates and keeps its last good value on a bad one, so an
    /// unreadable row is served as its raw text rather than failing the call.
    pub fn panel_for(&self, node: &str) -> Result<Option<Value>> {
        for key in [format!("{PANEL_KEY}:{node}"), PANEL_KEY.to_string()] {
            let stored: Option<String> = self
                .connection
                .query_row(
                    "SELECT value FROM command_settings WHERE key = ?1",
                    [&key],
                    |row| row.get(0),
                )
                .optional()?;
            if let Some(text) = stored {
                return Ok(Some(
                    serde_json::from_str(&text).unwrap_or(Value::String(text)),
                ));
            }
        }
        Ok(None)
    }

    /// L5-10: is this position on this node in PvE (desktop and badge).
    pub fn pve_status(&self, node: &str, position: Option<[f64; 3]>) -> Result<Value> {
        let pve = super::pve::parse(&self.setting("pve")?);
        let mut status = super::pve::status(&pve, node, position);
        status["node"] = json!(node);
        Ok(status)
    }

    // ---- shared faction respawn (slice H) ---------------------------------

    /// A node's report: replace its live grants, audit its events, and return
    /// the operator revokes still waiting for it. A pending revoke is done once
    /// the node no longer lists that block.
    pub fn respawn_report(
        &mut self,
        caller: &Caller,
        points: Vec<respawn::Point>,
        events: Vec<respawn::Event>,
        now: i64,
    ) -> Result<Vec<String>> {
        let node = caller.node.clone().unwrap_or_default();
        let transaction = self
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        for event in &events {
            let actor = match event.kind.as_str() {
                "use" | "refused" if !event.player.is_empty() => event.player.clone(),
                _ if !event.grantor_steam.is_empty() => event.grantor_steam.clone(),
                _ => format!("node:{node}"),
            };
            let decision = if event.kind == "refused" {
                "denied"
            } else {
                "allowed"
            };
            let reason = if event.reason.is_empty() {
                event.kind.clone()
            } else {
                event.reason.clone()
            };
            let subject = if event.player.is_empty() {
                &event.grantor_steam
            } else {
                &event.player
            };
            // L5-13: the node resends a report after a timeout or 503/504 (same
            // bytes), and folds unsent events into its next, different report.
            // The event's own key makes each one land once, however it arrives.
            transaction.execute(
                "INSERT INTO command_audit (request_id, at_unix_ms, node, session, actor, actor_rank,
                     command, target, target_subject, arguments, decision, reason, outcome, detail, outcome_unix_ms)
                 VALUES (?12, ?1, ?2, ?3, ?4, 'player', ?5, ?6, ?7, ?8, ?9, ?10, 'succeeded', ?11, ?1)
                 ON CONFLICT (request_id) DO NOTHING",
                params![
                    now,
                    node,
                    caller.session,
                    actor,
                    format!("respawn.{}", event.kind),
                    event.block,
                    (!subject.is_empty()).then_some(subject),
                    json!(event.factions).to_string(),
                    decision,
                    reason,
                    (!event.grid.is_empty()).then_some(&event.grid),
                    respawn::event_key(&node, event),
                ],
            )?;
        }
        if !events.is_empty() {
            prune(&transaction)?;
        }
        let listed: std::collections::BTreeSet<&str> =
            points.iter().map(|point| point.block.as_str()).collect();
        let mut pending =
            respawn::pending_from(&setting_row(&transaction, settings::RESPAWN_REVOKES_KEY)?);
        let before = pending.len();
        pending.retain(|item| item.node != node || listed.contains(item.block.as_str()));
        if pending.len() != before {
            put_setting_row(
                &transaction,
                settings::RESPAWN_REVOKES_KEY,
                &json!(pending).to_string(),
                now,
            )?;
        }
        transaction.commit()?;
        self.respawn.replace(&node, points, now);
        Ok(pending
            .into_iter()
            .filter(|item| item.node == node)
            .map(|item| item.block)
            .collect())
    }

    /// L5-16 (L9-05): a node's warning about itself (for now only `world-offline-mode`),
    /// recorded once per node, session and code as an audit row the app already shows
    /// (`command` = `node.warning`). A resend replays: returns false.
    pub fn node_warning(
        &mut self,
        caller: &Caller,
        code: &str,
        detail: &str,
        now: i64,
    ) -> Result<bool> {
        let node = caller.node.clone().unwrap_or_default();
        let session = caller.session.clone().unwrap_or_default();
        let key = format!("warning:{node}:{session}:{code}");
        let inserted = self.connection.execute(
            "INSERT INTO command_audit (request_id, at_unix_ms, node, session, actor, actor_rank,
                 command, target, arguments, decision, reason, outcome, detail, outcome_unix_ms)
             VALUES (?1, ?2, ?3, ?4, ?5, 'node', 'node.warning', ?6, '[]', 'allowed', ?6, 'succeeded', ?7, ?2)
             ON CONFLICT (request_id) DO NOTHING",
            params![
                key,
                now,
                node,
                caller.session,
                format!("node:{node}"),
                code,
                (!detail.is_empty()).then_some(detail),
            ],
        )?;
        if inserted > 0 {
            prune(&self.connection)?;
        }
        Ok(inserted > 0)
    }

    /// `GET /v1/respawn/points`: every node's live grants and pending revokes.
    pub fn respawn_points(&self, now: i64) -> Result<Value> {
        let pending = respawn::pending_from(&setting_row(
            &self.connection,
            settings::RESPAWN_REVOKES_KEY,
        )?);
        Ok(self.respawn.to_json(&pending, now))
    }

    /// The operator revokes one shared spawn point. It is pending until the
    /// node confirms it (its next report no longer lists the block).
    pub fn request_respawn_revoke(&mut self, node: &str, block: &str, now: i64) -> Result<bool> {
        let point = self
            .respawn
            .point(node, block)
            .cloned()
            .ok_or(CommandStoreError::UnknownSpawnPoint)?;
        let transaction = self
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let mut pending =
            respawn::pending_from(&setting_row(&transaction, settings::RESPAWN_REVOKES_KEY)?);
        let already = pending
            .iter()
            .any(|item| item.node == node && item.block == block);
        if !already {
            if pending.len() >= respawn::MAX_PENDING_REVOKES {
                pending.remove(0);
            }
            pending.push(respawn::Pending {
                node: node.to_owned(),
                block: block.to_owned(),
                at_unix_ms: now,
            });
            put_setting_row(
                &transaction,
                settings::RESPAWN_REVOKES_KEY,
                &json!(pending).to_string(),
                now,
            )?;
            audit_operator(
                &transaction,
                now,
                "respawn.revoke",
                Some(block),
                Some(&point.grantor_steam),
                json!([node, point.factions]),
            )?;
        }
        transaction.commit()?;
        Ok(!already)
    }

    // ---- SDK extension commands -------------------------------------------

    /// Replace `node`'s extension commands (an empty set removes them).
    pub fn register_extensions(&mut self, node: &str, commands: Vec<ExtensionSpec>, now: i64) {
        self.extensions.replace(node, commands, now);
    }

    /// L5-19 (COMMANDS.md §24.1): what `subject` may run on `node`, decided by
    /// `commands::decide` exactly as `authorize` would (the node's own
    /// extension commands, the operator's overrides, custom ranks, bans).
    pub fn capabilities(&self, node: &str, subject: &str, now: i64) -> Result<Value> {
        let actor = effective_rank(&self.connection, subject)?;
        let banned = active_ban(&self.connection, subject, now)?.is_some();
        let overrides = Overrides::from_setting(&self.setting("extensions")?);
        let mut registered: Vec<&ExtensionSpec> = self.extensions.of_node(node).iter().collect();
        registered.sort_by(|a, b| a.name.cmp(&b.name));
        let extensions: Vec<(CommandSpec<'_>, bool)> = registered
            .into_iter()
            .map(|spec| {
                (
                    spec.as_spec(overrides.level(spec)),
                    overrides.disabled(&spec.name),
                )
            })
            .collect();
        let customs = self.custom_ranks()?;
        let caps = super::capabilities(subject, &actor, banned, &extensions, &customs);
        let commands: Vec<Value> = caps
            .commands
            .iter()
            .map(|command| {
                json!({
                    "name": command.name,
                    "level": command.level.name(),
                    "targetsPlayer": command.targets_player,
                    "reason": command.reason,
                })
            })
            .collect();
        Ok(json!({
            "schema": "heimdall.command-capabilities.v1",
            "subject": subject,
            "rank": actor.name,
            "base": actor.base.name(),
            "banned": banned,
            "staff": caps.staff,
            "commands": commands,
            "ranks": caps.ranks,
        }))
    }

    /// Every node's extension commands, with the operator's overrides applied.
    pub fn extensions_json(&self) -> Result<Vec<Value>> {
        let overrides = Overrides::from_setting(&self.setting("extensions")?);
        Ok(self.extensions.to_json(&overrides))
    }

    /// `value` must already be canonical (`settings::validate`).
    pub fn put_setting(&mut self, key: &str, value: &Value, now: i64) -> Result<()> {
        let transaction = self
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        put_setting_row(&transaction, key, &value.to_string(), now)?;
        audit_operator(
            &transaction,
            now,
            "settings.put",
            Some(key),
            None,
            json!([value]),
        )?;
        transaction.commit()?;
        Ok(())
    }

    /// The newest restart a passed vote asked for, or `None`.
    pub fn restart_request(&self) -> Result<Option<Value>> {
        let stored: Option<String> = self
            .connection
            .query_row(
                "SELECT value FROM command_settings WHERE key = 'restart-request'",
                [],
                |row| row.get(0),
            )
            .optional()?;
        stored
            .map(|text| serde_json::from_str(&text).map_err(|_| CommandStoreError::Corrupt))
            .transpose()
    }

    pub fn clear_restart_request(&mut self, now: i64) -> Result<bool> {
        let transaction = self
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let removed = transaction.execute(
            "DELETE FROM command_settings WHERE key = 'restart-request'",
            [],
        )? > 0;
        if removed {
            audit_operator(
                &transaction,
                now,
                "restart-request.clear",
                None,
                None,
                json!([]),
            )?;
        }
        transaction.commit()?;
        Ok(removed)
    }

    // ---- authority ---------------------------------------------------------

    /// Decide one command and record it, in one transaction. The same request
    /// ID with the same body replays the recorded decision; with a different
    /// body it is refused.
    pub fn authorize(
        &mut self,
        caller: &Caller,
        request: &AuthorizeRequest,
        now: i64,
    ) -> Result<(Value, bool)> {
        let arguments =
            serde_json::to_string(&request.arguments).map_err(|_| CommandStoreError::Corrupt)?;
        let transaction = self
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        if let Some(row) = audit_by_request(&transaction, &request.request_id)? {
            let same = row.node == caller.node
                && row.actor == request.actor
                && row.command == request.command
                && row.target == request.target
                && row.target_subject == request.target_subject
                && row.arguments == arguments;
            if !same {
                return Err(CommandStoreError::RequestConflict);
            }
            let rank = effective_rank(&transaction, &row.actor)?;
            let change = rank_change_row(&transaction, &request.request_id)?;
            return Ok((decision_json(&row, &rank, change.as_ref(), true), true));
        }
        // A built-in command, or the caller node's own extension command at
        // the level the operator's overrides give it.
        let extension;
        let mut forced = None;
        let command: CommandSpec<'_> = if request.command.starts_with(EXTENSION_PREFIX) {
            let node = caller.node.as_deref().unwrap_or_default();
            extension = self
                .extensions
                .find(node, &request.command)
                .ok_or(CommandStoreError::UnknownCommand)?;
            let overrides = Overrides::from_setting(&setting_row(&transaction, "extensions")?);
            if overrides.disabled(&request.command) {
                forced = Some("disabled-by-operator");
            }
            let mut command = extension.as_spec(overrides.level(extension));
            // L5-19 (§24.3): a plugin command whose first argument is a player
            // sends that player as `targetSubject`, and target protection applies.
            command.targets_player = request.target_subject.is_some();
            command
        } else {
            *spec(&request.command).ok_or(CommandStoreError::UnknownCommand)?
        };
        let command = &command;
        let actor = effective_rank(&transaction, &request.actor)?;
        let banned = active_ban(&transaction, &request.actor, now)?.is_some();
        let target = match &request.target_subject {
            Some(subject) => Some(effective_rank(&transaction, subject)?),
            None => None,
        };
        let Verdict {
            mut allowed,
            mut reason,
        } = decide(&request.actor, &actor, banned, command, target.as_ref());
        if let (true, Some(code)) = (allowed, forced) {
            allowed = false;
            reason = code;
        }
        // !promote / !demote: the new rank is decided here and applied only
        // with the succeeded outcome.
        let mut change = None;
        if allowed && (command.name == "promote" || command.name == "demote") {
            let subject = request
                .target_subject
                .clone()
                .ok_or(CommandStoreError::MissingTarget)?;
            let current = target
                .clone()
                .unwrap_or_else(|| Rank::builtin(Level::Player));
            let requested = match request.arguments.get(1) {
                None => Ok(None),
                Some(name) => match rank_by_name(&transaction, name)? {
                    Some(rank) => Ok(Some(rank)),
                    None => Err("unknown-rank"),
                },
            };
            match requested.and_then(|requested| {
                rank_change(command.name == "promote", &actor, &current, requested)
            }) {
                Ok(new) => change = Some((subject, current.name, new.name)),
                Err(refused) => {
                    allowed = false;
                    reason = refused;
                }
            }
        }
        transaction.execute(
            "INSERT INTO command_audit (request_id, at_unix_ms, node, session, actor, actor_rank,
                 command, target, target_subject, arguments, decision, reason, outcome, detail)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14)",
            params![
                request.request_id,
                now,
                caller.node,
                caller.session,
                request.actor,
                actor.name,
                request.command,
                request.target,
                request.target_subject,
                arguments,
                if allowed { "allowed" } else { "denied" },
                reason,
                if allowed { Some("pending") } else { None },
                request
                    .origin
                    .as_ref()
                    .map(|origin| format!("origin={origin}")),
            ],
        )?;
        if let Some((subject, previous, new)) = &change {
            transaction.execute(
                "INSERT INTO command_rank_changes (request_id, subject, previous_rank, new_rank)
                 VALUES (?1, ?2, ?3, ?4)",
                params![request.request_id, subject, previous, new],
            )?;
        }
        prune(&transaction)?;
        let row = audit_by_request(&transaction, &request.request_id)?
            .ok_or(CommandStoreError::Corrupt)?;
        let change = rank_change_row(&transaction, &request.request_id)?;
        transaction.commit()?;
        Ok((decision_json(&row, &actor, change.as_ref(), false), false))
    }

    /// Record how an allowed command ended. `ban` and `unban` take effect
    /// here, in the same transaction, only on `succeeded`.
    pub fn outcome(
        &mut self,
        caller: &Caller,
        request_id: &str,
        succeeded: bool,
        detail: &str,
        now: i64,
    ) -> Result<(Value, bool)> {
        let transaction = self
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let row =
            audit_by_request(&transaction, request_id)?.ok_or(CommandStoreError::UnknownRequest)?;
        if row.node != caller.node {
            return Err(CommandStoreError::WrongNode);
        }
        if row.decision != "allowed" {
            return Err(CommandStoreError::NotAllowed);
        }
        let wanted = if succeeded { "succeeded" } else { "failed" };
        if row.outcome.as_deref() != Some("pending") {
            if row.outcome.as_deref() == Some(wanted) && row.detail.as_deref() == Some(detail) {
                return Ok((outcome_json(&row, true), true));
            }
            return Err(CommandStoreError::OutcomeConflict);
        }
        if succeeded && (row.command == "promote" || row.command == "demote") {
            let (subject, _, new) =
                rank_change_row(&transaction, request_id)?.ok_or(CommandStoreError::Corrupt)?;
            if new == Level::Player.name() {
                transaction.execute(
                    "DELETE FROM command_rank_assignments WHERE subject = ?1",
                    [&subject],
                )?;
            } else {
                transaction.execute(
                    "INSERT INTO command_rank_assignments (subject, rank, updated_unix_ms) VALUES (?1, ?2, ?3)
                     ON CONFLICT (subject) DO UPDATE SET rank = excluded.rank, updated_unix_ms = excluded.updated_unix_ms",
                    params![subject, new, now],
                )?;
            }
        }
        if succeeded && row.command == "vote.restart" {
            let value = json!({
                "requestId": request_id,
                "node": caller.node,
                "atUnixMs": now.to_string(),
            });
            put_setting_row(&transaction, "restart-request", &value.to_string(), now)?;
        }
        if succeeded && (row.command == "ban" || row.command == "unban") {
            let subject = row
                .target_subject
                .clone()
                .ok_or(CommandStoreError::MissingTarget)?;
            if row.command == "ban" {
                let arguments: Vec<String> =
                    serde_json::from_str(&row.arguments).map_err(|_| CommandStoreError::Corrupt)?;
                let reason = restriction_reason(&arguments, 1, format!("banned by {}", row.actor));
                insert_ban(
                    &transaction,
                    &Ban {
                        subject,
                        reason,
                        banned_by: row.actor.clone(),
                        request_id: Some(request_id.to_string()),
                        created_unix_ms: now,
                        expires_unix_ms: None,
                    },
                )?;
            } else {
                transaction.execute("DELETE FROM command_bans WHERE subject = ?1", [&subject])?;
            }
        }
        // Slice D: a mute, like a ban, takes effect only with its succeeded outcome.
        if succeeded && (row.command == "mute" || row.command == "unmute") {
            let subject = row
                .target_subject
                .clone()
                .ok_or(CommandStoreError::MissingTarget)?;
            if row.command == "mute" {
                let arguments: Vec<String> =
                    serde_json::from_str(&row.arguments).map_err(|_| CommandStoreError::Corrupt)?;
                let (expires, skip) = mute_terms(&arguments, now);
                let reason =
                    restriction_reason(&arguments, skip, format!("muted by {}", row.actor));
                insert_restriction(
                    &transaction,
                    Restriction::Mute,
                    &Ban {
                        subject,
                        reason,
                        banned_by: row.actor.clone(),
                        request_id: Some(request_id.to_string()),
                        created_unix_ms: now,
                        expires_unix_ms: expires,
                    },
                )?;
            } else {
                transaction.execute("DELETE FROM command_mutes WHERE subject = ?1", [&subject])?;
            }
        }
        transaction.execute(
            // An empty outcome detail keeps an `origin=` marker (L7); otherwise unchanged.
            "UPDATE command_audit SET outcome = ?1,
                 detail = CASE WHEN COALESCE(?2, '') = '' AND detail LIKE 'origin=%' THEN detail ELSE ?2 END,
                 outcome_unix_ms = ?3 WHERE request_id = ?4",
            params![wanted, detail, now, request_id],
        )?;
        let row = audit_by_request(&transaction, request_id)?.ok_or(CommandStoreError::Corrupt)?;
        transaction.commit()?;
        Ok((outcome_json(&row, false), false))
    }

    // ---- audit -------------------------------------------------------------

    pub fn audit_page(&self, after: i64, limit: i64) -> Result<Vec<Value>> {
        let limit = limit.clamp(1, AUDIT_PAGE_LIMIT);
        let mut statement = self.connection.prepare(&format!(
            "SELECT {AUDIT_COLUMNS} FROM command_audit WHERE seq > ?1 ORDER BY seq LIMIT ?2"
        ))?;
        let rows = statement.query_map(params![after, limit], audit_row)?;
        let mut entries = Vec::new();
        for row in rows {
            entries.push(row?.to_json());
        }
        Ok(entries)
    }
}

const AUDIT_COLUMNS: &str =
    "seq, request_id, at_unix_ms, node, session, actor, actor_rank, command, target,
    target_subject, arguments, decision, reason, outcome, detail, outcome_unix_ms";

#[derive(Clone, Debug)]
struct AuditRow {
    seq: i64,
    request_id: Option<String>,
    at_unix_ms: i64,
    node: Option<String>,
    session: Option<String>,
    actor: String,
    actor_rank: String,
    command: String,
    target: Option<String>,
    target_subject: Option<String>,
    arguments: String,
    decision: String,
    reason: String,
    outcome: Option<String>,
    detail: Option<String>,
    outcome_unix_ms: Option<i64>,
}

impl AuditRow {
    fn to_json(&self) -> Value {
        json!({
            "seq": self.seq.to_string(),
            "requestId": self.request_id,
            "atUnixMs": self.at_unix_ms.to_string(),
            "node": self.node,
            "session": self.session,
            "actor": self.actor,
            "actorRank": self.actor_rank,
            "command": self.command,
            "target": self.target,
            "targetSubject": self.target_subject,
            "arguments": serde_json::from_str::<Value>(&self.arguments).unwrap_or(Value::Null),
            "decision": self.decision,
            "reason": self.reason,
            "outcome": self.outcome,
            "detail": self.detail,
            "outcomeUnixMs": self.outcome_unix_ms.map(|v| v.to_string()),
        })
    }
}

fn audit_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<AuditRow> {
    Ok(AuditRow {
        seq: row.get(0)?,
        request_id: row.get(1)?,
        at_unix_ms: row.get(2)?,
        node: row.get(3)?,
        session: row.get(4)?,
        actor: row.get(5)?,
        actor_rank: row.get(6)?,
        command: row.get(7)?,
        target: row.get(8)?,
        target_subject: row.get(9)?,
        arguments: row.get(10)?,
        decision: row.get(11)?,
        reason: row.get(12)?,
        outcome: row.get(13)?,
        detail: row.get(14)?,
        outcome_unix_ms: row.get(15)?,
    })
}

fn audit_by_request(connection: &Connection, request_id: &str) -> Result<Option<AuditRow>> {
    Ok(connection
        .query_row(
            &format!("SELECT {AUDIT_COLUMNS} FROM command_audit WHERE request_id = ?1"),
            [request_id],
            audit_row,
        )
        .optional()?)
}

fn decision_json(
    row: &AuditRow,
    rank: &Rank,
    change: Option<&(String, String, String)>,
    replayed: bool,
) -> Value {
    json!({
        "newRank": change.map(|(_, _, new)| new.clone()),
        "previousRank": change.map(|(_, previous, _)| previous.clone()),
        "schema": "heimdall.command-decision.v1",
        "requestId": row.request_id,
        "allowed": row.decision == "allowed",
        "reason": row.reason,
        "rank": row.actor_rank,
        "base": rank.base.name(),
        "commands": rank.allowed_commands(),
        "auditSeq": row.seq.to_string(),
        "replayed": replayed,
    })
}

fn outcome_json(row: &AuditRow, replayed: bool) -> Value {
    json!({
        "schema": "heimdall.command-outcome.v1",
        "requestId": row.request_id,
        "outcome": row.outcome,
        "auditSeq": row.seq.to_string(),
        "replayed": replayed,
    })
}

fn effective_rank(connection: &Connection, subject: &str) -> Result<Rank> {
    let assigned: Option<String> = connection
        .query_row(
            "SELECT rank FROM command_rank_assignments WHERE subject = ?1",
            [subject],
            |row| row.get(0),
        )
        .optional()?;
    let Some(name) = assigned else {
        return Ok(Rank::builtin(Level::Player));
    };
    if let Some(level) = Level::parse(&name) {
        return Ok(Rank::builtin(level));
    }
    let row = connection
        .query_row(
            "SELECT base, grants, denies FROM command_ranks WHERE name = ?1",
            [&name],
            |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                ))
            },
        )
        .optional()?;
    // An assignment to a missing rank cannot be written (assign checks, delete
    // refuses in-use ranks); treat a corrupt one as the least privilege.
    match row {
        None => Ok(Rank::builtin(Level::Player)),
        Some((base, grants, denies)) => {
            custom_rank(&name, &base, &parse_set(&grants)?, &parse_set(&denies)?)
                .map_err(|_| CommandStoreError::Corrupt)
        }
    }
}

/// Bans and mutes share one shape: `(subject, reason, <by>, request_id,
/// created_unix_ms, expires_unix_ms)`. Only these two fixed tables are used.
#[derive(Clone, Copy)]
enum Restriction {
    Ban,
    Mute,
}

impl Restriction {
    fn table(self) -> &'static str {
        match self {
            Restriction::Ban => "command_bans",
            Restriction::Mute => "command_mutes",
        }
    }

    fn by(self) -> &'static str {
        match self {
            Restriction::Ban => "banned_by",
            Restriction::Mute => "muted_by",
        }
    }
}

fn ban_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<Ban> {
    Ok(Ban {
        subject: row.get(0)?,
        reason: row.get(1)?,
        banned_by: row.get(2)?,
        request_id: row.get(3)?,
        created_unix_ms: row.get(4)?,
        expires_unix_ms: row.get(5)?,
    })
}

fn restrictions(connection: &Connection, kind: Restriction, now: i64) -> Result<Vec<Ban>> {
    let mut statement = connection.prepare(&format!(
        "SELECT subject, reason, {by}, request_id, created_unix_ms, expires_unix_ms
         FROM {table} WHERE expires_unix_ms IS NULL OR expires_unix_ms > ?1 ORDER BY subject",
        by = kind.by(),
        table = kind.table()
    ))?;
    let rows = statement.query_map([now], ban_row)?;
    Ok(rows.collect::<std::result::Result<_, _>>()?)
}

fn active_restriction(
    connection: &Connection,
    kind: Restriction,
    subject: &str,
    now: i64,
) -> Result<Option<Ban>> {
    Ok(connection
        .query_row(
            &format!(
                "SELECT subject, reason, {by}, request_id, created_unix_ms, expires_unix_ms
                 FROM {table} WHERE subject = ?1 AND (expires_unix_ms IS NULL OR expires_unix_ms > ?2)",
                by = kind.by(),
                table = kind.table()
            ),
            params![subject, now],
            ban_row,
        )
        .optional()?)
}

fn insert_restriction(connection: &Connection, kind: Restriction, ban: &Ban) -> Result<()> {
    connection.execute(
        &format!(
            "INSERT INTO {table} (subject, reason, {by}, request_id, created_unix_ms, expires_unix_ms)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)
             ON CONFLICT (subject) DO UPDATE SET reason = excluded.reason, {by} = excluded.{by},
                 request_id = excluded.request_id, created_unix_ms = excluded.created_unix_ms,
                 expires_unix_ms = excluded.expires_unix_ms",
            by = kind.by(),
            table = kind.table()
        ),
        params![
            ban.subject,
            ban.reason,
            ban.banned_by,
            ban.request_id,
            ban.created_unix_ms,
            ban.expires_unix_ms
        ],
    )?;
    Ok(())
}

fn active_ban(connection: &Connection, subject: &str, now: i64) -> Result<Option<Ban>> {
    active_restriction(connection, Restriction::Ban, subject, now)
}

fn insert_ban(connection: &Connection, ban: &Ban) -> Result<()> {
    insert_restriction(connection, Restriction::Ban, ban)
}

/// The reason from `!ban`/`!mute` arguments after the target (and, for a
/// mute, an optional leading minute count), capped at 256 characters.
fn restriction_reason(arguments: &[String], skip: usize, fallback: String) -> String {
    let reason = arguments
        .iter()
        .skip(skip)
        .cloned()
        .collect::<Vec<_>>()
        .join(" ");
    let reason = if reason.trim().is_empty() {
        fallback
    } else {
        reason
    };
    reason.chars().take(256).collect()
}

/// `!mute <target> [minutes] [reason]`: minutes are 1..=MAX_MUTE_MINUTES;
/// anything else after the target is the reason, and the mute does not expire.
pub fn mute_terms(arguments: &[String], now: i64) -> (Option<i64>, usize) {
    match arguments.get(1).and_then(|value| value.parse::<i64>().ok()) {
        Some(minutes) if (1..=MAX_MUTE_MINUTES).contains(&minutes) => {
            (Some(now.saturating_add(minutes * 60_000)), 2)
        }
        _ => (None, 1),
    }
}

/// Operator writes are audited too (actor `operator`, no request ID).
fn audit_operator(
    connection: &Connection,
    now: i64,
    command: &str,
    target: Option<&str>,
    target_subject: Option<&str>,
    arguments: Value,
) -> Result<()> {
    connection.execute(
        "INSERT INTO command_audit (request_id, at_unix_ms, node, session, actor, actor_rank,
             command, target, target_subject, arguments, decision, reason, outcome, detail, outcome_unix_ms)
         VALUES (NULL, ?1, NULL, NULL, ?2, 'operator', ?3, ?4, ?5, ?6, 'allowed', 'operator',
             'succeeded', NULL, ?1)",
        params![
            now,
            Caller::operator().label(),
            command,
            target,
            target_subject,
            arguments.to_string()
        ],
    )?;
    prune(connection)
}

/// L5-11: the panel switches' settings key (L7 writes it); `panel:<node>` for one node.
pub const PANEL_KEY: &str = "panel";

fn setting_row(connection: &Connection, key: &str) -> Result<Value> {
    let stored: Option<String> = connection
        .query_row(
            "SELECT value FROM command_settings WHERE key = ?1",
            [key],
            |row| row.get(0),
        )
        .optional()?;
    match stored {
        Some(text) => serde_json::from_str(&text).map_err(|_| CommandStoreError::Corrupt),
        None => Ok(settings::default_value(key)),
    }
}

fn put_setting_row(connection: &Connection, key: &str, value: &str, now: i64) -> Result<()> {
    connection.execute(
        "INSERT INTO command_settings (key, value, updated_unix_ms) VALUES (?1, ?2, ?3)
         ON CONFLICT (key) DO UPDATE SET value = excluded.value, updated_unix_ms = excluded.updated_unix_ms",
        params![key, value, now],
    )?;
    Ok(())
}

fn rank_by_name(connection: &Connection, name: &str) -> Result<Option<Rank>> {
    if let Some(level) = Level::parse(name) {
        return Ok(Some(Rank::builtin(level)));
    }
    let row = connection
        .query_row(
            "SELECT base, grants, denies FROM command_ranks WHERE name = ?1",
            [name],
            |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                ))
            },
        )
        .optional()?;
    match row {
        None => Ok(None),
        Some((base, grants, denies)) => Ok(Some(
            custom_rank(name, &base, &parse_set(&grants)?, &parse_set(&denies)?)
                .map_err(|_| CommandStoreError::Corrupt)?,
        )),
    }
}

/// `(subject, previous_rank, new_rank)` decided for a promote/demote request.
fn rank_change_row(
    connection: &Connection,
    request_id: &str,
) -> Result<Option<(String, String, String)>> {
    Ok(connection
        .query_row(
            "SELECT subject, previous_rank, new_rank FROM command_rank_changes WHERE request_id = ?1",
            [request_id],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .optional()?)
}

fn prune(connection: &Connection) -> Result<()> {
    connection.execute(
        "DELETE FROM command_audit WHERE seq <= (SELECT max(seq) FROM command_audit) - ?1",
        [AUDIT_LIMIT],
    )?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::AuthorityStore;
    use heimdall_authority::{ClusterId, NodeId, Session, SessionId, WorldId};
    use std::num::NonZeroU128;
    use std::path::PathBuf;

    struct Scratch(PathBuf);
    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn scratch(label: &str) -> Scratch {
        let stamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let path = std::env::temp_dir().join(format!(
            "heimdall-l5-{label}-{}-{stamp}",
            std::process::id()
        ));
        std::fs::create_dir_all(&path).unwrap();
        Scratch(path)
    }

    fn cluster() -> ClusterId {
        ClusterId(NonZeroU128::new(1).unwrap())
    }

    fn node_caller() -> Caller {
        Caller {
            node: Some("alpha".into()),
            session: Some("00000000000000000000000000000010".into()),
        }
    }

    /// Every row of every table, as text, keyed by table name.
    fn dump(path: &Path) -> std::collections::BTreeMap<String, Vec<String>> {
        let connection = Connection::open(path).unwrap();
        let mut tables = connection
            .prepare("SELECT name FROM sqlite_schema WHERE type = 'table' AND name NOT LIKE 'sqlite_%' ORDER BY name")
            .unwrap();
        let names: Vec<String> = tables
            .query_map([], |row| row.get(0))
            .unwrap()
            .collect::<std::result::Result<_, _>>()
            .unwrap();
        let mut out = std::collections::BTreeMap::new();
        for name in names {
            let mut statement = connection
                .prepare(&format!("SELECT * FROM \"{name}\""))
                .unwrap();
            let columns = statement.column_count();
            let mut rows: Vec<String> = statement
                .query_map([], |row| {
                    let mut text = String::new();
                    for index in 0..columns {
                        let value: rusqlite::types::Value = row.get(index)?;
                        text.push_str(&format!("{value:?}|"));
                    }
                    Ok(text)
                })
                .unwrap()
                .collect::<std::result::Result<_, _>>()
                .unwrap();
            rows.sort();
            out.insert(name, rows);
        }
        out
    }

    /// A v6 database with rows in L1's enrollment table and L2's backup tables.
    fn seeded_v6(path: &Path) {
        let mut store = AuthorityStore::open(path, cluster()).unwrap();
        for (index, node) in ["alpha", "beta"].iter().enumerate() {
            let session = Session {
                cluster: cluster(),
                node: NodeId::new(node).unwrap(),
                world: WorldId(NonZeroU128::new(6).unwrap()),
                id: SessionId(NonZeroU128::new(0x10 + index as u128).unwrap()),
            };
            store
                .record_enrollment(&session, [index as u8 + 1; 32], 1_000 + index as u64)
                .unwrap();
        }
        drop(store);
        let connection = Connection::open(path).unwrap();
        connection
            .execute(
                "INSERT INTO backup_schedules (schedule_id, scope, subject, interval_ms, keep_count,
                     keep_age_ms, link_type, enabled, revision, imported_unix_ms)
                 VALUES ('nightly', 'player', '76561198000000001', 86400000, 3, NULL, 'Physical', 1, 1, 5)",
                [],
            )
            .unwrap();
        connection
            .execute(
                "INSERT INTO backup_archives (archive_id, node, subject_id, logical_group_id, identity_digest,
                     structure_digest, fingerprint_version, payload_sha256, payload_bytes, owner_key, link_type,
                     grid_count, block_count, names, created_unix_ms, reason, indexed_unix_ms)
                 VALUES ('a1', 'alpha', '76561198000000001', 'g1', NULL, ?1, 1, ?1, 10, NULL, 'Physical',
                     1, 5, '[]', 7, 'manual', 8)",
                ["ab".repeat(32)],
            )
            .unwrap();
        // The authority store now opens at v7 (L1 slice E); rewind to a real v6
        // layout so these tests start where a pre-bump database would.
        let mut v7: Vec<String> = connection
            .prepare(
                "SELECT name FROM sqlite_schema WHERE type = 'table' AND name LIKE 'command_%'",
            )
            .unwrap()
            .query_map([], |row| row.get::<_, String>(0))
            .unwrap()
            .map(|row| row.unwrap())
            .collect();
        v7.extend(["transfer_hold_audit", "transfer_holds", "node_revocations"].map(String::from));
        for table in &v7 {
            connection
                .execute_batch(&format!("DROP TABLE IF EXISTS {table}"))
                .unwrap();
        }
        connection
            .pragma_update(None, "user_version", BASE_SCHEMA_VERSION)
            .unwrap();
        let version: i32 = connection
            .pragma_query_value(None, "user_version", |row| row.get(0))
            .unwrap();
        assert_eq!(version, BASE_SCHEMA_VERSION);
    }

    #[test]
    fn v6_migrates_to_v8_keeping_every_row() {
        let scratch = scratch("migrate");
        let path = scratch.0.join("authority.db");
        seeded_v6(&path);
        let before = dump(&path);
        assert!(before["node_enrollments"].len() == 2);
        // Not migrated yet: the commands store refuses and creates nothing.
        assert!(matches!(
            CommandStore::open(&path),
            Err(CommandStoreError::NotMigrated { version: 6, .. })
        ));
        assert_eq!(dump(&path), before);
        AuthorityStore::open(&path, cluster()).unwrap();
        let after = dump(&path);
        for (table, rows) in &before {
            assert_eq!(after.get(table), Some(rows), "table {table} changed");
        }
        let added: Vec<_> = after
            .keys()
            .filter(|name| !before.contains_key(*name))
            .collect();
        assert_eq!(
            added,
            [
                "command_audit",
                "command_bans",
                "command_mutes",
                "command_rank_assignments",
                "command_rank_changes",
                "command_ranks",
                "command_settings",
                "node_revocations",
                "transfer_hold_audit",
                "transfer_holds"
            ]
        );
        assert!(added.iter().all(|table| after[*table].is_empty()));
        // The commands store now opens and changes nothing.
        CommandStore::open(&path).unwrap();
        assert_eq!(dump(&path), after);
    }

    #[test]
    fn a_v6_database_extended_by_an_older_controller_keeps_its_command_rows() {
        // Slice A/B Controllers created the command tables at v6. The 6 -> 7
        // step runs the same IF NOT EXISTS text and must keep every row.
        let scratch = scratch("extended");
        let path = scratch.0.join("authority.db");
        seeded_v6(&path);
        let connection = Connection::open(&path).unwrap();
        connection.execute_batch(MIGRATION_V7).unwrap();
        connection
            .execute_batch(
                "INSERT INTO command_rank_assignments (subject, rank, updated_unix_ms) VALUES ('76561198000000001', 'admin', 10);
                 INSERT INTO command_bans (subject, reason, banned_by, created_unix_ms) VALUES ('76561198000000009', 'griefing', 'console', 11);
                 INSERT INTO command_settings (key, value, updated_unix_ms) VALUES ('join', '{\"motd\":true,\"waitSeconds\":90}', 12);",
            )
            .unwrap();
        drop(connection);
        let before = dump(&path);
        AuthorityStore::open(&path, cluster()).unwrap();
        let after = dump(&path);
        for (table, rows) in &before {
            assert_eq!(after.get(table), Some(rows), "table {table} changed");
        }
        let store = CommandStore::open(&path).unwrap();
        assert_eq!(
            store.effective_rank("76561198000000001").unwrap().name,
            "admin"
        );
        assert!(store.ban("76561198000000009", 12).unwrap().is_some());
        assert_eq!(store.setting("join").unwrap()["waitSeconds"], 90);
    }

    #[test]
    fn the_v8_mute_table_text_is_idempotent_and_keeps_every_row() {
        let scratch = scratch("v8");
        let path = scratch.0.join("authority.db");
        seeded_v6(&path);
        AuthorityStore::open(&path, cluster()).unwrap();
        let before = dump(&path);
        let connection = Connection::open(&path).unwrap();
        connection.execute_batch(MIGRATION_V8).unwrap();
        connection
            .execute(
                "INSERT INTO command_mutes (subject, reason, muted_by, created_unix_ms) VALUES ('76561198000000009', 'spam', 'console', 1)",
                [],
            )
            .unwrap();
        connection.execute_batch(MIGRATION_V8).unwrap();
        drop(connection);
        let after = dump(&path);
        // The authority store already migrates to v8, so command_mutes exists
        // (empty) in `before`; the row this test inserts is the only change.
        for (table, rows) in &before {
            if table == "command_mutes" {
                continue;
            }
            assert_eq!(after.get(table), Some(rows), "table {table} changed");
        }
        assert_eq!(after["command_mutes"].len(), 1);
    }

    #[test]
    fn mute_minutes_are_optional_and_bounded() {
        let args = |items: &[&str]| items.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        assert_eq!(
            mute_terms(&args(&["42", "10", "spam"]), 1_000),
            (Some(601_000), 2)
        );
        assert_eq!(mute_terms(&args(&["42", "spam"]), 1_000), (None, 1));
        assert_eq!(mute_terms(&args(&["42"]), 1_000), (None, 1));
        assert_eq!(mute_terms(&args(&["42", "0"]), 1_000), (None, 1));
        assert_eq!(
            mute_terms(&args(&["42", &(MAX_MUTE_MINUTES + 1).to_string()]), 1_000),
            (None, 1)
        );
        assert_eq!(
            restriction_reason(&args(&["42", "10"]), 2, "muted by x".into()),
            "muted by x"
        );
        assert_eq!(
            restriction_reason(&args(&["42", &"r".repeat(300)]), 1, String::new())
                .chars()
                .count(),
            256
        );
    }

    #[test]
    fn an_unmigrated_or_foreign_database_is_refused() {
        let scratch = scratch("refuse");
        let foreign = scratch.0.join("foreign.db");
        Connection::open(&foreign)
            .unwrap()
            .execute_batch("CREATE TABLE t (x INTEGER)")
            .unwrap();
        assert!(matches!(
            CommandStore::open(&foreign),
            Err(CommandStoreError::NotMigrated {
                application_id: 0,
                version: 0
            })
        ));
        let old = scratch.0.join("old.db");
        let connection = Connection::open(&old).unwrap();
        connection
            .pragma_update(None, "application_id", APPLICATION_ID)
            .unwrap();
        connection.pragma_update(None, "user_version", 6).unwrap();
        drop(connection);
        assert!(matches!(
            CommandStore::open(&old),
            Err(CommandStoreError::NotMigrated { version: 6, .. })
        ));
        // Nothing was created in either.
        assert!(!dump(&old).contains_key("command_audit"));
        assert!(!dump(&foreign).contains_key("command_audit"));
    }

    fn request(
        id: u8,
        actor: &str,
        command: &str,
        target_subject: Option<&str>,
    ) -> AuthorizeRequest {
        AuthorizeRequest {
            request_id: format!("{:032x}", id),
            actor: actor.into(),
            command: command.into(),
            target: target_subject.map(str::to_string),
            target_subject: target_subject.map(str::to_string),
            arguments: target_subject
                .map(|s| vec![s.to_string(), "griefing".into()])
                .unwrap_or_default(),
            origin: None,
        }
    }

    #[test]
    fn authorize_records_every_decision_and_replays_by_request_id() {
        let scratch = scratch("authorize");
        let path = scratch.0.join("authority.db");
        AuthorityStore::open(&path, cluster()).unwrap();
        let mut store = CommandStore::open(&path).unwrap();
        let caller = node_caller();
        let (denied, replayed) = store
            .authorize(&caller, &request(1, "76561198000000009", "save", None), 100)
            .unwrap();
        assert!(!replayed);
        assert_eq!(denied["allowed"], false);
        assert_eq!(denied["reason"], "rank-too-low");
        assert_eq!(denied["rank"], "player");
        let (again, replayed) = store
            .authorize(&caller, &request(1, "76561198000000009", "save", None), 200)
            .unwrap();
        assert!(replayed);
        assert_eq!(again["auditSeq"], denied["auditSeq"]);
        assert!(matches!(
            store.authorize(&caller, &request(1, "76561198000000009", "help", None), 200),
            Err(CommandStoreError::RequestConflict)
        ));
        // A denied command has no outcome to report.
        assert!(matches!(
            store.outcome(&caller, &format!("{:032x}", 1), true, "x", 300),
            Err(CommandStoreError::NotAllowed)
        ));
        let audit = store.audit_page(0, 10).unwrap();
        assert_eq!(audit.len(), 1);
        assert_eq!(audit[0]["decision"], "denied");
        assert_eq!(audit[0]["node"], "alpha");
        assert_eq!(audit[0]["outcome"], Value::Null);
    }

    #[test]
    fn panel_origin_is_kept_as_detail_until_an_outcome_detail() {
        let scratch = scratch("origin");
        let path = scratch.0.join("authority.db");
        AuthorityStore::open(&path, cluster()).unwrap();
        let mut store = CommandStore::open(&path).unwrap();
        let caller = node_caller();
        // Denied: no outcome ever comes, the row says where it came from.
        let mut denied = request(1, "76561198000000009", "save", None);
        denied.origin = Some("panel".into());
        store.authorize(&caller, &denied, 10).unwrap();
        // Allowed, finished without detail: the marker stays.
        let mut quiet = request(2, "76561198000000009", "help", None);
        quiet.origin = Some("panel".into());
        store.authorize(&caller, &quiet, 11).unwrap();
        store
            .outcome(&caller, &quiet.request_id, true, "", 12)
            .unwrap();
        // Allowed, finished with detail: the outcome detail wins.
        let mut loud = request(3, "76561198000000009", "help", None);
        loud.origin = Some("panel".into());
        store.authorize(&caller, &loud, 13).unwrap();
        store
            .outcome(&caller, &loud.request_id, true, "listed", 14)
            .unwrap();
        // Chat (no origin) is unchanged: an empty detail stays empty.
        let chat = request(4, "76561198000000009", "help", None);
        store.authorize(&caller, &chat, 15).unwrap();
        store
            .outcome(&caller, &chat.request_id, true, "", 16)
            .unwrap();
        let audit = store.audit_page(0, 10).unwrap();
        let detail = |id: u8| {
            audit
                .iter()
                .find(|row| row["requestId"] == format!("{:032x}", id))
                .map(|row| row["detail"].clone())
                .unwrap()
        };
        assert_eq!(detail(1), "origin=panel");
        assert_eq!(detail(2), "origin=panel");
        assert_eq!(detail(3), "listed");
        assert_eq!(detail(4), "");
    }

    #[test]
    fn ban_takes_effect_only_with_its_succeeded_outcome() {
        let scratch = scratch("ban");
        let path = scratch.0.join("authority.db");
        AuthorityStore::open(&path, cluster()).unwrap();
        let mut store = CommandStore::open(&path).unwrap();
        store.assign("76561198000000001", "admin", 1).unwrap();
        let caller = node_caller();
        let ban = request(2, "76561198000000001", "ban", Some("76561198000000042"));
        let (decision, _) = store.authorize(&caller, &ban, 10).unwrap();
        assert_eq!(decision["allowed"], true);
        assert!(store.bans(11).unwrap().is_empty());
        // Another node cannot complete this node's request.
        let other = Caller {
            node: Some("beta".into()),
            session: None,
        };
        assert!(matches!(
            store.outcome(&other, &ban.request_id, true, "kicked", 12),
            Err(CommandStoreError::WrongNode)
        ));
        let (outcome, replayed) = store
            .outcome(&caller, &ban.request_id, true, "kicked", 12)
            .unwrap();
        assert!(!replayed);
        assert_eq!(outcome["outcome"], "succeeded");
        let bans = store.bans(13).unwrap();
        assert_eq!(bans.len(), 1);
        assert_eq!(bans[0].reason, "griefing");
        assert_eq!(bans[0].banned_by, "76561198000000001");
        assert!(
            store
                .outcome(&caller, &ban.request_id, true, "kicked", 14)
                .unwrap()
                .1
        );
        assert!(matches!(
            store.outcome(&caller, &ban.request_id, false, "kicked", 14),
            Err(CommandStoreError::OutcomeConflict)
        ));
        // The banned subject is refused even for help.
        let (help, _) = store
            .authorize(&caller, &request(3, "76561198000000042", "help", None), 15)
            .unwrap();
        assert_eq!(help["reason"], "actor-banned");
        // Unban through the same path.
        let mut unban = request(4, "76561198000000001", "unban", Some("76561198000000042"));
        unban.arguments = vec!["76561198000000042".into()];
        store.authorize(&caller, &unban, 16).unwrap();
        store
            .outcome(&caller, &unban.request_id, true, "unbanned", 17)
            .unwrap();
        assert!(store.bans(18).unwrap().is_empty());
    }

    #[test]
    fn ranks_in_use_cannot_be_deleted_and_assignments_need_a_known_rank() {
        let scratch = scratch("ranks");
        let path = scratch.0.join("authority.db");
        AuthorityStore::open(&path, cluster()).unwrap();
        let mut store = CommandStore::open(&path).unwrap();
        assert!(matches!(
            store.assign("console", "lab-console", 1),
            Err(CommandStoreError::UnknownRank)
        ));
        let rank = custom_rank("lab-console", "player", &["save".into()], &[]).unwrap();
        assert!(store.put_rank(&rank, 2).unwrap());
        assert!(!store.put_rank(&rank, 3).unwrap());
        store.assign("console", "lab-console", 4).unwrap();
        assert_eq!(store.effective_rank("console").unwrap(), rank);
        assert!(matches!(
            store.delete_rank("lab-console", 5),
            Err(CommandStoreError::RankInUse)
        ));
        assert!(store.unassign("console", 6).unwrap());
        store.delete_rank("lab-console", 7).unwrap();
        assert!(matches!(
            store.delete_rank("lab-console", 8),
            Err(CommandStoreError::UnknownRank)
        ));
        assert_eq!(
            store.effective_rank("console").unwrap(),
            Rank::builtin(Level::Player)
        );
        // Operator writes are in the audit log.
        let audit = store.audit_page(0, 50).unwrap();
        let commands: Vec<_> = audit
            .iter()
            .map(|e| e["command"].as_str().unwrap().to_string())
            .collect();
        assert_eq!(
            commands,
            [
                "rank.put",
                "rank.put",
                "rank.assign",
                "rank.unassign",
                "rank.delete"
            ]
        );
        assert!(audit.iter().all(|e| e["actor"] == "operator"));
    }

    #[test]
    fn expired_bans_are_not_in_force_and_audit_is_bounded() {
        let scratch = scratch("expiry");
        let path = scratch.0.join("authority.db");
        AuthorityStore::open(&path, cluster()).unwrap();
        let mut store = CommandStore::open(&path).unwrap();
        store
            .put_ban(&Ban {
                subject: "76561198000000005".into(),
                reason: "cooldown".into(),
                banned_by: "operator".into(),
                request_id: None,
                created_unix_ms: 10,
                expires_unix_ms: Some(20),
            })
            .unwrap();
        assert_eq!(store.bans(19).unwrap().len(), 1);
        assert!(store.bans(20).unwrap().is_empty());
        assert!(store.ban("76561198000000005", 21).unwrap().is_none());
        assert_eq!(store.audit_page(0, 0).unwrap().len(), 1);
        store.set_motd("Welcome", 30).unwrap();
        assert_eq!(store.motd().unwrap(), "Welcome");
    }

    fn rank_request(
        id: u8,
        actor: &str,
        command: &str,
        target: &str,
        rank: Option<&str>,
    ) -> AuthorizeRequest {
        let mut arguments = vec![target.to_string()];
        arguments.extend(rank.map(str::to_string));
        AuthorizeRequest {
            request_id: format!("{:032x}", id),
            actor: actor.into(),
            command: command.into(),
            target: Some(target.into()),
            target_subject: Some(target.into()),
            arguments,
            origin: None,
        }
    }

    #[test]
    fn promote_and_demote_apply_only_with_the_succeeded_outcome() {
        let scratch = scratch("promote");
        let path = scratch.0.join("authority.db");
        AuthorityStore::open(&path, cluster()).unwrap();
        let mut store = CommandStore::open(&path).unwrap();
        let admin = "76561198000000001";
        let player = "76561198000000042";
        store.assign(admin, "admin", 1).unwrap();
        let caller = node_caller();

        let up = rank_request(10, admin, "promote", player, None);
        let (decision, _) = store.authorize(&caller, &up, 2).unwrap();
        assert_eq!(
            (decision["allowed"].as_bool(), decision["newRank"].as_str()),
            (Some(true), Some("moderator"))
        );
        assert_eq!(decision["previousRank"], "player");
        // Not applied until the outcome.
        assert_eq!(store.effective_rank(player).unwrap().name, "player");
        let (_, replayed) = store.authorize(&caller, &up, 3).unwrap();
        assert!(replayed);
        store
            .outcome(&caller, &up.request_id, true, "promoted", 4)
            .unwrap();
        assert_eq!(store.effective_rank(player).unwrap().name, "moderator");

        // Never to the caller's own rank.
        let (refused, _) = store
            .authorize(
                &caller,
                &rank_request(11, admin, "promote", player, None),
                5,
            )
            .unwrap();
        assert_eq!(
            (refused["allowed"].as_bool(), refused["reason"].as_str()),
            (Some(false), Some("rank-above-caller"))
        );
        let (unknown, _) = store
            .authorize(
                &caller,
                &rank_request(12, admin, "promote", player, Some("emperor")),
                6,
            )
            .unwrap();
        assert_eq!(unknown["reason"], "unknown-rank");
        // A moderator cannot touch a moderator; a player cannot promote at all.
        let (refused, _) = store
            .authorize(
                &caller,
                &rank_request(13, "76561198000000099", "demote", admin, None),
                7,
            )
            .unwrap();
        assert_eq!(refused["reason"], "rank-too-low");
        store.assign("76561198000000077", "moderator", 7).unwrap();
        let (protected, _) = store
            .authorize(
                &caller,
                &rank_request(16, "76561198000000077", "demote", admin, None),
                7,
            )
            .unwrap();
        assert_eq!(protected["reason"], "target-outranks");

        // A failed outcome leaves the rank alone.
        let down = rank_request(14, admin, "demote", player, None);
        store.authorize(&caller, &down, 8).unwrap();
        store
            .outcome(&caller, &down.request_id, false, "x", 9)
            .unwrap();
        assert_eq!(store.effective_rank(player).unwrap().name, "moderator");
        let down = rank_request(15, admin, "demote", player, None);
        let (decision, _) = store.authorize(&caller, &down, 10).unwrap();
        assert_eq!(decision["newRank"], "player");
        store
            .outcome(&caller, &down.request_id, true, "demoted", 11)
            .unwrap();
        assert_eq!(store.effective_rank(player).unwrap().name, "player");
        // Demoting to player removes the assignment row.
        assert!(
            store
                .assignments()
                .unwrap()
                .iter()
                .all(|(subject, _, _)| subject != player)
        );
    }

    #[test]
    fn vote_restart_records_a_restart_request_and_settings_round_trip() {
        let scratch = scratch("vote");
        let path = scratch.0.join("authority.db");
        AuthorityStore::open(&path, cluster()).unwrap();
        let mut store = CommandStore::open(&path).unwrap();
        let caller = node_caller();
        let mut restart = request(20, "vote", "vote.restart", None);
        restart.arguments = vec!["yes=3".into(), "online=4".into()];
        let (decision, _) = store.authorize(&caller, &restart, 1).unwrap();
        assert_eq!(
            (decision["allowed"].as_bool(), decision["reason"].as_str()),
            (Some(true), Some("vote-passed"))
        );
        assert!(store.restart_request().unwrap().is_none());
        store
            .outcome(
                &caller,
                &restart.request_id,
                true,
                "saved;restart-requested",
                2,
            )
            .unwrap();
        let pending = store.restart_request().unwrap().unwrap();
        assert_eq!(pending["requestId"], restart.request_id);
        assert_eq!(pending["node"], "alpha");
        assert!(store.clear_restart_request(3).unwrap());
        assert!(store.restart_request().unwrap().is_none());

        let defaults = store.plugin_settings(None).unwrap();
        assert_eq!(defaults["votes"]["thresholdPercent"], 60);
        assert_eq!(defaults["auto"]["entries"], json!([]));
        let votes = settings::validate(
            "votes",
            &json!({"thresholdPercent": 50, "minimumVoters": 1}),
        )
        .unwrap();
        store.put_setting("votes", &votes, 4).unwrap();
        assert_eq!(
            store.plugin_settings(None).unwrap()["votes"]["minimumVoters"],
            1
        );
        // The scheduler may save but not ban.
        let (save, _) = store
            .authorize(&caller, &request(21, "scheduler", "save", None), 5)
            .unwrap();
        assert_eq!(save["reason"], "operator-schedule");
        let (ban, _) = store
            .authorize(
                &caller,
                &request(22, "scheduler", "ban", Some("76561198000000042")),
                6,
            )
            .unwrap();
        assert_eq!(ban["reason"], "not-schedulable");
    }

    // ---- L5-09 kits ----------------------------------------------------------

    fn kit_store(label: &str) -> (Scratch, CommandStore) {
        let scratch = scratch(label);
        let path = scratch.0.join("authority.db");
        AuthorityStore::open(&path, cluster()).unwrap();
        let store = CommandStore::open(&path).unwrap();
        // Idempotent: the v9 migration already ran it.
        store.connection.execute_batch(MIGRATION_V9).unwrap();
        (scratch, store)
    }

    fn kit_draft(price: u64, cooldown: Value) -> crate::commands::kits::KitDraft {
        serde_json::from_value(json!({
            "title": "Starter",
            "items": [{"item": "Component/SteelPlate", "amount": 50}],
            "price": price,
            "cooldown": cooldown,
        }))
        .unwrap()
    }

    fn claim_request(store: &mut CommandStore, id: u8, actor: &str) -> String {
        let mut request = request(id, actor, "kits.claim", None);
        request.arguments = vec!["starter".into()];
        let (decision, _) = store.authorize(&node_caller(), &request, 100).unwrap();
        assert_eq!(decision["allowed"], true);
        request.request_id
    }

    fn reserved(reply: &Reserve) -> bool {
        matches!(reply, Reserve::Reserved { .. })
    }

    fn refusal(reply: &Reserve) -> &'static str {
        match reply {
            Reserve::Refused { reason, .. } => reason,
            Reserve::Reserved { .. } => "reserved",
        }
    }

    const ADA: &str = "76561198000000001";
    const BO: &str = "76561198000000002";

    #[test]
    fn kit_claims_are_idempotent_one_open_per_kit_and_cooldowns_count_only_deliveries() {
        let (_scratch, mut store) = kit_store("kit-claims");
        let caller = node_caller();
        let repeat = json!({"mode": "repeat", "seconds": 60});
        let kit = store
            .put_kit("starter", None, kit_draft(250, repeat.clone()), 1_000)
            .unwrap();
        assert_eq!(kit["revision"], 1);

        // Spam: five clicks, each its own command request. Only the first reserves.
        let first = claim_request(&mut store, 1, ADA);
        let reply = store
            .reserve_kit(&caller, &first, ADA, "starter", Some(1), 2_000)
            .unwrap();
        assert!(reserved(&reply));
        for id in 2..=5 {
            let other = claim_request(&mut store, id, ADA);
            let reply = store
                .reserve_kit(&caller, &other, ADA, "starter", Some(1), 2_001)
                .unwrap();
            assert_eq!(refusal(&reply), "claim-pending");
        }
        // A resend of the same claim replays it; nothing new is written.
        match store
            .reserve_kit(&caller, &first, ADA, "starter", Some(1), 2_002)
            .unwrap()
        {
            Reserve::Reserved { replayed, claim } => {
                assert!(replayed);
                assert_eq!(claim["price"], 250);
                assert_eq!(claim["state"], "reserved");
            }
            other => panic!("{other:?}"),
        }
        let count: i64 = store
            .connection
            .query_row("SELECT COUNT(*) FROM kit_claims", [], |row| row.get(0))
            .unwrap();
        assert_eq!(count, 1);
        // The same request ID for another player is a conflict.
        assert!(matches!(
            store.reserve_kit(&caller, &first, BO, "starter", Some(1), 2_003),
            Err(CommandStoreError::RequestConflict)
        ));

        // Insufficient balance (found by the node): cancelled, nothing counted.
        store
            .kit_outcome(
                &caller,
                &first,
                "cancelled",
                Some("insufficient-credits"),
                2_100,
            )
            .unwrap();
        let again = claim_request(&mut store, 6, ADA);
        assert!(reserved(
            &store
                .reserve_kit(&caller, &again, ADA, "starter", Some(1), 2_200)
                .unwrap()
        ));
        store
            .kit_outcome(&caller, &again, "delivered", None, 2_300)
            .unwrap();
        // A resend of the outcome is a no-op; a contradicting one is refused.
        assert_eq!(
            store
                .kit_outcome(&caller, &again, "delivered", None, 2_301)
                .unwrap()["replayed"],
            true
        );
        assert!(matches!(
            store.kit_outcome(&caller, &again, "cancelled", Some("node-error"), 2_302),
            Err(CommandStoreError::OutcomeConflict)
        ));
        // Cooldown from the delivered claim's reservation.
        let early = claim_request(&mut store, 7, ADA);
        match store
            .reserve_kit(&caller, &early, ADA, "starter", Some(1), 30_000)
            .unwrap()
        {
            Reserve::Refused {
                reason,
                next_claim_at,
            } => {
                assert_eq!(reason, "cooldown");
                assert_eq!(next_claim_at, Some(2_200 + 60_000));
            }
            other => panic!("{other:?}"),
        }
        let late = claim_request(&mut store, 8, ADA);
        assert!(reserved(
            &store
                .reserve_kit(&caller, &late, ADA, "starter", Some(1), 62_200)
                .unwrap()
        ));

        // A stale revision from the panel is refused, not charged at the new price.
        store
            .put_kit("starter", Some(1), kit_draft(999, repeat), 70_000)
            .unwrap();
        let stale = claim_request(&mut store, 9, BO);
        assert_eq!(
            refusal(
                &store
                    .reserve_kit(&caller, &stale, BO, "starter", Some(1), 70_001)
                    .unwrap()
            ),
            "kit-changed"
        );
        // An editor working from revision 1 cannot overwrite revision 2.
        let once = json!({"mode": "once"});
        assert!(matches!(
            store.put_kit("starter", Some(1), kit_draft(1, once.clone()), 70_002),
            Err(CommandStoreError::KitConflict)
        ));
        assert!(matches!(
            store.put_kit("starter", None, kit_draft(1, once), 70_003),
            Err(CommandStoreError::KitConflict)
        ));

        // Claims log, newest first; the audit has the edit and each resolution.
        let log = store.kit_claims(Some(ADA), None, None, 10).unwrap();
        assert_eq!(log.len(), 3);
        assert_eq!(log[0]["state"], "reserved");
        assert_eq!(log[2]["reason"], "insufficient-credits");
        let audit = store.audit_page(0, 100).unwrap();
        let commands: Vec<&str> = audit
            .iter()
            .filter_map(|row| row["command"].as_str())
            .collect();
        for expected in [
            "kits.edit",
            "kits.claim",
            "kits.cancelled",
            "kits.delivered",
        ] {
            assert!(commands.contains(&expected), "{expected} in {commands:?}");
        }
    }

    #[test]
    fn a_claim_needs_its_own_authorized_command_on_the_same_node() {
        let (_scratch, mut store) = kit_store("kit-auth");
        store
            .put_kit("starter", None, kit_draft(0, json!({"mode": "once"})), 1)
            .unwrap();
        // No authorize row: refused before anything is written.
        let missing = format!("{:032x}", 40);
        assert!(matches!(
            store.reserve_kit(&node_caller(), &missing, ADA, "starter", None, 2),
            Err(CommandStoreError::UnknownRequest)
        ));
        // Another command's row.
        store
            .authorize(&node_caller(), &request(41, ADA, "help", None), 3)
            .unwrap();
        let help = format!("{:032x}", 41);
        assert!(matches!(
            store.reserve_kit(&node_caller(), &help, ADA, "starter", None, 4),
            Err(CommandStoreError::RequestConflict)
        ));
        // Another node.
        let id = claim_request(&mut store, 42, ADA);
        let beta = Caller {
            node: Some("beta".into()),
            session: Some("00000000000000000000000000000020".into()),
        };
        assert!(matches!(
            store.reserve_kit(&beta, &id, ADA, "starter", None, 5),
            Err(CommandStoreError::WrongNode)
        ));
        // A once kit: claimed after delivery.
        assert!(reserved(
            &store
                .reserve_kit(&node_caller(), &id, ADA, "starter", None, 6)
                .unwrap()
        ));
        assert!(matches!(
            store.kit_outcome(&beta, &id, "delivered", None, 7),
            Err(CommandStoreError::WrongNode)
        ));
        store
            .kit_outcome(&node_caller(), &id, "delivered", None, 8)
            .unwrap();
        let next = claim_request(&mut store, 43, ADA);
        assert_eq!(
            refusal(
                &store
                    .reserve_kit(&node_caller(), &next, ADA, "starter", None, 9)
                    .unwrap()
            ),
            "already-claimed"
        );
        let unknown = claim_request(&mut store, 44, ADA);
        assert_eq!(
            refusal(
                &store
                    .reserve_kit(&node_caller(), &unknown, ADA, "missing", None, 10)
                    .unwrap()
            ),
            "unknown-kit"
        );
    }

    #[test]
    fn reconcile_lists_earlier_sessions_claims_and_rollback_releases_the_cooldown() {
        let (_scratch, mut store) = kit_store("kit-reconcile");
        let hourly = json!({"mode": "repeat", "seconds": 3600});
        store
            .put_kit("starter", None, kit_draft(100, hourly), 1)
            .unwrap();
        let old = node_caller();
        let open = claim_request(&mut store, 50, ADA);
        store
            .reserve_kit(&old, &open, ADA, "starter", None, 10)
            .unwrap();
        let done = claim_request(&mut store, 51, BO);
        store
            .reserve_kit(&old, &done, BO, "starter", None, 11)
            .unwrap();
        store
            .kit_outcome(&old, &done, "delivered", None, 12)
            .unwrap();
        // The same session has nothing to reconcile.
        assert!(store.kit_reconcile(&old, 20).unwrap().is_empty());
        // After a restart (a new session), both come back.
        let restarted = Caller {
            node: Some("alpha".into()),
            session: Some("00000000000000000000000000000011".into()),
        };
        let listed = store.kit_reconcile(&restarted, 20).unwrap();
        let ids: Vec<&str> = listed
            .iter()
            .filter_map(|claim| claim["claimId"].as_str())
            .collect();
        assert_eq!(ids, [open.as_str(), done.as_str()]);
        // A crash between debit and deliver, or before the world save, leaves
        // no marker in the reloaded world: the open claim is cancelled, the
        // delivered one rolled back, and both players may claim again at once.
        store
            .kit_outcome(&restarted, &open, "cancelled", Some("rolled-back"), 30)
            .unwrap();
        store
            .kit_outcome(&restarted, &done, "rolled-back", None, 31)
            .unwrap();
        assert!(store.kit_reconcile(&restarted, 40).unwrap().is_empty());
        for (id, actor) in [(52, ADA), (53, BO)] {
            let again = claim_request(&mut store, id, actor);
            assert!(reserved(
                &store
                    .reserve_kit(&restarted, &again, actor, "starter", None, 50)
                    .unwrap()
            ));
        }
        // The operator settles an open claim the node never answered.
        let open_now = store.kit_claims(Some(ADA), None, None, 1).unwrap()[0]["claimId"]
            .as_str()
            .unwrap()
            .to_string();
        assert_eq!(
            store.resolve_kit_claim(&open_now, "cancelled", 60).unwrap()["reason"],
            "operator"
        );
        assert!(matches!(
            store.resolve_kit_claim(&open_now, "delivered", 61),
            Err(CommandStoreError::OutcomeConflict)
        ));
    }

    #[test]
    fn seasonal_and_rank_refusals_write_nothing() {
        let (_scratch, mut store) = kit_store("kit-season");
        let day = 86_400_000_i64;
        let start = 1_800_000_000_000_i64;
        let mut draft = kit_draft(0, json!({"mode": "once"}));
        draft.season = Some(crate::commands::kits::Season {
            start_unix_ms: start,
            end_unix_ms: start + 7 * day,
            reveal_lead_seconds: 3 * 86_400,
            grace_seconds: 86_400,
            yearly: false,
        });
        draft.required_rank = Level::Moderator;
        store.put_kit("starter", None, draft, 1).unwrap();
        store.assign(BO, "moderator", 1).unwrap();
        let caller = node_caller();
        let cases = [
            (start - 3 * day - 1, BO, "not-in-season"),
            (start - 1, BO, "not-yet-open"),
            (start, ADA, "rank-too-low"),
            (start + 8 * day, BO, "not-in-season"),
        ];
        for (index, (at, actor, reason)) in cases.into_iter().enumerate() {
            let id = claim_request(&mut store, 60 + index as u8, actor);
            let reply = store
                .reserve_kit(&caller, &id, actor, "starter", None, at)
                .unwrap();
            assert_eq!(refusal(&reply), reason, "at {at}");
        }
        // Inside the grace day: claimable.
        let id = claim_request(&mut store, 70, BO);
        let grace = start + 7 * day + 10;
        assert!(reserved(
            &store
                .reserve_kit(&caller, &id, BO, "starter", None, grace)
                .unwrap()
        ));
        let count: i64 = store
            .connection
            .query_row("SELECT COUNT(*) FROM kit_claims", [], |row| row.get(0))
            .unwrap();
        assert_eq!(count, 1);
        // The sync shows the moderator's claim pending and Ada's tile locked.
        let players = [ADA.to_string(), BO.to_string()];
        let sync = store.kit_sync(0, &players, grace + 10).unwrap();
        assert_eq!(sync["players"][BO]["kits"][0]["state"], "pending");
        assert_eq!(sync["players"][ADA]["kits"][0]["state"], "locked");
        assert_eq!(sync["players"][ADA]["kits"][0]["season"]["state"], "grace");
        assert!(sync["catalog"].is_array());
        let revision = sync["catalogRevision"].as_i64().unwrap();
        assert!(store.kit_sync(revision, &[], 0).unwrap()["catalog"].is_null());
    }
}
