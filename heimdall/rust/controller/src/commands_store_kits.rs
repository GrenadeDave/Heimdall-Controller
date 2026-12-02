//! L5-09: the kit catalog and the claims log in the authority database
//! (schema v9, `heimdall/COMMANDS.md` section 17). A child of `store`, so it
//! shares the audit helpers.

use super::super::Level;
use super::super::kits::{
    self, CANCEL_REASONS, ClaimFact, Kit, KitDraft, MAX_KITS, PlayerState, RECONCILE_WINDOW_MS,
    STALE_RESERVE_MS,
};
use super::{
    Caller, CommandStore, CommandStoreError, Result, audit_by_request, audit_operator,
    effective_rank, prune,
};
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use serde_json::{Value, json};
use std::collections::BTreeMap;

/// Schema v9 (L5): the kit catalog and the claims log. Only adds tables.
pub const MIGRATION_V9: &str = "
CREATE TABLE IF NOT EXISTS kit_catalog (
    id TEXT PRIMARY KEY CHECK (length(id) BETWEEN 1 AND 32),
    revision INTEGER NOT NULL CHECK (revision >= 1),
    data TEXT NOT NULL,
    updated_unix_ms INTEGER NOT NULL
);
CREATE TABLE IF NOT EXISTS kit_claims (
    claim_id TEXT PRIMARY KEY CHECK (length(claim_id) = 32),
    kit_id TEXT NOT NULL,
    kit_revision INTEGER NOT NULL,
    subject TEXT NOT NULL,
    node TEXT NOT NULL,
    session TEXT NOT NULL,
    price INTEGER NOT NULL CHECK (price >= 0),
    items TEXT NOT NULL,
    state TEXT NOT NULL CHECK (state IN ('reserved', 'delivered', 'cancelled', 'rolled-back')),
    reason TEXT,
    created_unix_ms INTEGER NOT NULL,
    resolved_unix_ms INTEGER
);
CREATE INDEX IF NOT EXISTS kit_claims_player ON kit_claims (subject, kit_id);
CREATE INDEX IF NOT EXISTS kit_claims_node ON kit_claims (node, state, created_unix_ms);
CREATE INDEX IF NOT EXISTS kit_claims_time ON kit_claims (created_unix_ms);
";

/// Newest claims kept; older resolved claims are pruned (open ones never).
pub const CLAIM_LIMIT: i64 = 200_000;
pub const CLAIM_PAGE_LIMIT: i64 = 500;
const CATALOG_REVISION_KEY: &str = "kits-catalog-revision";

/// The reply to a reserve request.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Reserve {
    /// The claim row exists (new, or a resend of the same claim).
    Reserved { claim: Value, replayed: bool },
    /// Nothing was written.
    Refused {
        reason: &'static str,
        next_claim_at: Option<i64>,
    },
}

/// One claims-log row.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ClaimRow {
    pub claim_id: String,
    pub kit_id: String,
    pub kit_revision: u32,
    pub subject: String,
    pub node: String,
    pub session: String,
    pub price: u64,
    pub items: String,
    pub state: String,
    pub reason: Option<String>,
    pub created_unix_ms: i64,
    pub resolved_unix_ms: Option<i64>,
}

impl ClaimRow {
    pub fn to_json(&self) -> Value {
        json!({
            "claimId": self.claim_id,
            "kitId": self.kit_id,
            "kitRevision": self.kit_revision,
            "subject": self.subject,
            "node": self.node,
            "price": self.price,
            "items": serde_json::from_str::<Value>(&self.items).unwrap_or(Value::Null),
            "state": self.state,
            "reason": self.reason,
            "createdUnixMs": self.created_unix_ms,
            "resolvedUnixMs": self.resolved_unix_ms,
        })
    }

    fn fact(&self) -> ClaimFact {
        ClaimFact {
            state: self.state.clone(),
            created_unix_ms: self.created_unix_ms,
            resolved_unix_ms: self.resolved_unix_ms,
        }
    }
}

const CLAIM_COLUMNS: &str = "claim_id, kit_id, kit_revision, subject, node, session, price, items, \
     state, reason, created_unix_ms, resolved_unix_ms";

fn claim_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<ClaimRow> {
    Ok(ClaimRow {
        claim_id: row.get(0)?,
        kit_id: row.get(1)?,
        kit_revision: row.get(2)?,
        subject: row.get(3)?,
        node: row.get(4)?,
        session: row.get(5)?,
        price: u64::try_from(row.get::<_, i64>(6)?).unwrap_or(0),
        items: row.get(7)?,
        state: row.get(8)?,
        reason: row.get(9)?,
        created_unix_ms: row.get(10)?,
        resolved_unix_ms: row.get(11)?,
    })
}

fn claim_by_id(connection: &Connection, claim_id: &str) -> Result<Option<ClaimRow>> {
    Ok(connection
        .query_row(
            &format!("SELECT {CLAIM_COLUMNS} FROM kit_claims WHERE claim_id = ?1"),
            [claim_id],
            claim_row,
        )
        .optional()?)
}

fn load_kits(connection: &Connection) -> Result<Vec<Kit>> {
    let mut statement =
        connection.prepare("SELECT id, revision, data FROM kit_catalog ORDER BY id")?;
    let rows = statement.query_map([], |row| {
        Ok((
            row.get::<_, String>(0)?,
            row.get::<_, u32>(1)?,
            row.get::<_, String>(2)?,
        ))
    })?;
    let mut kits = Vec::new();
    for row in rows {
        let (id, revision, data) = row?;
        let draft: KitDraft =
            serde_json::from_str(&data).map_err(|_| CommandStoreError::Corrupt)?;
        kits.push(Kit {
            id,
            revision,
            draft,
        });
    }
    Ok(kits)
}

fn load_kit(connection: &Connection, id: &str) -> Result<Option<Kit>> {
    Ok(load_kits(connection)?.into_iter().find(|kit| kit.id == id))
}

fn catalog_revision(connection: &Connection) -> Result<i64> {
    let stored: Option<String> = connection
        .query_row(
            "SELECT value FROM command_settings WHERE key = ?1",
            [CATALOG_REVISION_KEY],
            |row| row.get(0),
        )
        .optional()?;
    Ok(stored.and_then(|text| text.parse().ok()).unwrap_or(0))
}

fn bump_catalog_revision(connection: &Connection, now: i64) -> Result<i64> {
    let next = catalog_revision(connection)? + 1;
    connection.execute(
        "INSERT INTO command_settings (key, value, updated_unix_ms) VALUES (?1, ?2, ?3)
         ON CONFLICT (key) DO UPDATE SET value = excluded.value, updated_unix_ms = excluded.updated_unix_ms",
        params![CATALOG_REVISION_KEY, next.to_string(), now],
    )?;
    Ok(next)
}

fn player_claims(
    connection: &Connection,
    subject: &str,
) -> Result<BTreeMap<String, Vec<ClaimFact>>> {
    let mut statement = connection.prepare(&format!(
        "SELECT {CLAIM_COLUMNS} FROM kit_claims WHERE subject = ?1 AND state IN ('reserved', 'delivered')"
    ))?;
    let rows = statement.query_map([subject], claim_row)?;
    let mut by_kit: BTreeMap<String, Vec<ClaimFact>> = BTreeMap::new();
    for row in rows {
        let row = row?;
        by_kit
            .entry(row.kit_id.clone())
            .or_default()
            .push(row.fact());
    }
    Ok(by_kit)
}

fn prune_claims(connection: &Connection) -> Result<()> {
    connection.execute(
        "DELETE FROM kit_claims WHERE state != 'reserved' AND claim_id IN (
             SELECT claim_id FROM kit_claims ORDER BY created_unix_ms DESC LIMIT -1 OFFSET ?1)",
        [CLAIM_LIMIT],
    )?;
    Ok(())
}

/// Audit a claim's resolution (the authorize row holds the request; this is
/// the claims-log event).
fn audit_claim(
    connection: &Connection,
    caller_label: &str,
    row: &ClaimRow,
    event: &str,
    reason: &str,
    now: i64,
) -> Result<()> {
    connection.execute(
        "INSERT INTO command_audit (request_id, at_unix_ms, node, session, actor, actor_rank,
             command, target, target_subject, arguments, decision, reason, outcome, detail, outcome_unix_ms)
         VALUES (NULL, ?1, ?2, NULL, ?3, 'player', ?4, ?5, ?6, ?7, 'allowed', ?8, 'succeeded', ?9, ?1)",
        params![
            now,
            row.node,
            caller_label,
            format!("kits.{event}"),
            row.kit_id,
            row.subject,
            json!([row.claim_id, row.price]).to_string(),
            reason,
            row.claim_id,
        ],
    )?;
    prune(connection)
}

/// L5-13: did the operator resolve this claim (its `kits.delivered` audit row)?
fn operator_resolved(connection: &Connection, claim_id: &str) -> Result<bool> {
    Ok(connection
        .query_row(
            "SELECT 1 FROM command_audit WHERE actor = 'operator' AND detail = ?1
                 AND command IN ('kits.delivered', 'kits.cancelled') LIMIT 1",
            [claim_id],
            |_| Ok(()),
        )
        .optional()?
        .is_some())
}

impl CommandStore {
    /// Every kit, for the operator's editor.
    pub fn kits(&self) -> Result<Value> {
        let kits = load_kits(&self.connection)?;
        Ok(json!({
            "schema": kits::CATALOG_SCHEMA,
            "catalogRevision": catalog_revision(&self.connection)?,
            "kits": kits.iter().map(Kit::to_json).collect::<Vec<_>>(),
        }))
    }

    /// Create or replace a kit. `expected` is the revision the editor last
    /// read (`None` = create; the kit must not exist). A stale revision is
    /// `KitConflict`, so two editors never overwrite each other unseen.
    pub fn put_kit(
        &mut self,
        id: &str,
        expected: Option<u32>,
        draft: KitDraft,
        now: i64,
    ) -> Result<Value> {
        let transaction = self
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let current = load_kit(&transaction, id)?;
        let revision = match (&current, expected) {
            (None, None) => {
                let count: i64 =
                    transaction
                        .query_row("SELECT COUNT(*) FROM kit_catalog", [], |row| row.get(0))?;
                if count >= MAX_KITS as i64 {
                    return Err(CommandStoreError::CatalogFull);
                }
                1
            }
            (Some(kit), Some(seen)) if kit.revision == seen => kit.revision + 1,
            _ => return Err(CommandStoreError::KitConflict),
        };
        let data = serde_json::to_string(&draft).map_err(|_| CommandStoreError::Corrupt)?;
        transaction.execute(
            "INSERT INTO kit_catalog (id, revision, data, updated_unix_ms) VALUES (?1, ?2, ?3, ?4)
             ON CONFLICT (id) DO UPDATE SET revision = excluded.revision, data = excluded.data,
                 updated_unix_ms = excluded.updated_unix_ms",
            params![id, revision, data, now],
        )?;
        bump_catalog_revision(&transaction, now)?;
        audit_operator(
            &transaction,
            now,
            "kits.edit",
            Some(id),
            None,
            json!([revision, draft.price, draft.enabled]),
        )?;
        transaction.commit()?;
        Ok(Kit {
            id: id.to_owned(),
            revision,
            draft,
        }
        .to_json())
    }

    /// Remove a kit (its claims stay in the log).
    pub fn delete_kit(&mut self, id: &str, expected: u32, now: i64) -> Result<()> {
        let transaction = self
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        match load_kit(&transaction, id)? {
            None => return Err(CommandStoreError::UnknownKit),
            Some(kit) if kit.revision != expected => return Err(CommandStoreError::KitConflict),
            Some(_) => {}
        }
        transaction.execute("DELETE FROM kit_catalog WHERE id = ?1", [id])?;
        bump_catalog_revision(&transaction, now)?;
        audit_operator(
            &transaction,
            now,
            "kits.delete",
            Some(id),
            None,
            json!([expected]),
        )?;
        transaction.commit()?;
        Ok(())
    }

    /// A node's sync: the catalog when the node's copy is older, and each
    /// listed player's rank and per-kit state.
    pub fn kit_sync(&self, known_revision: i64, players: &[String], now: i64) -> Result<Value> {
        let revision = catalog_revision(&self.connection)?;
        let kits = load_kits(&self.connection)?;
        let mut states = serde_json::Map::new();
        for subject in players {
            let rank = effective_rank(&self.connection, subject)?;
            let claims = player_claims(&self.connection, subject)?;
            let tiles: Vec<Value> = kits
                .iter()
                .filter_map(|kit| {
                    let facts = claims.get(&kit.id).map(Vec::as_slice).unwrap_or(&[]);
                    match kits::player_state(kit, rank.base, facts, now) {
                        PlayerState::Hidden => None,
                        state => Some(kits::tile(kit, state, now)),
                    }
                })
                .take(kits::MAX_PLAYER_KITS)
                .collect();
            states.insert(
                subject.clone(),
                json!({"rank": rank.name, "base": rank.base.name(), "kits": tiles}),
            );
        }
        let catalog = (known_revision != revision).then(|| {
            kits.iter()
                .map(|kit| {
                    json!({
                        "id": kit.id,
                        "revision": kit.revision,
                        "items": kit.draft.items,
                        "iconPng": kit.draft.icon_png,
                    })
                })
                .collect::<Vec<_>>()
        });
        Ok(json!({
            "schema": kits::CATALOG_SCHEMA,
            "catalogRevision": revision,
            "nowUnixMs": now,
            "catalog": catalog,
            "players": states,
        }))
    }

    /// Reserve a claim for the command `request_id`, which this node must
    /// already have had authorized as `kits.claim` for `subject`.
    pub fn reserve_kit(
        &mut self,
        caller: &Caller,
        request_id: &str,
        subject: &str,
        kit_id: &str,
        kit_revision: Option<u32>,
        now: i64,
    ) -> Result<Reserve> {
        let node = caller.node.clone().ok_or(CommandStoreError::WrongNode)?;
        let transaction = self
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        if let Some(row) = claim_by_id(&transaction, request_id)? {
            if row.node != node || row.subject != subject || row.kit_id != kit_id {
                return Err(CommandStoreError::RequestConflict);
            }
            return Ok(Reserve::Reserved {
                claim: row.to_json(),
                replayed: true,
            });
        }
        let audit =
            audit_by_request(&transaction, request_id)?.ok_or(CommandStoreError::UnknownRequest)?;
        if audit.node.as_deref() != Some(node.as_str()) {
            return Err(CommandStoreError::WrongNode);
        }
        if audit.command != "kits.claim" || audit.actor != subject {
            return Err(CommandStoreError::RequestConflict);
        }
        if audit.decision != "allowed" {
            return Err(CommandStoreError::NotAllowed);
        }
        let refused = |reason: &'static str| Reserve::Refused {
            reason,
            next_claim_at: None,
        };
        let Some(kit) = load_kit(&transaction, kit_id)? else {
            return Ok(refused("unknown-kit"));
        };
        if kit_revision.is_some_and(|seen| seen != kit.revision) {
            return Ok(refused("kit-changed"));
        }
        let rank = effective_rank(&transaction, subject)?;
        let claims = player_claims(&transaction, subject)?;
        let facts = claims.get(kit_id).map(Vec::as_slice).unwrap_or(&[]);
        let state = kits::player_state(&kit, rank.base, facts, now);
        if let Some(reason) = state.refusal() {
            let next_claim_at = match state {
                PlayerState::Cooldown { next_claim_at } => Some(next_claim_at),
                _ => None,
            };
            return Ok(Reserve::Refused {
                reason,
                next_claim_at,
            });
        }
        let items = json!(kit.draft.items).to_string();
        let session = caller.session.clone().unwrap_or_default();
        transaction.execute(
            "INSERT INTO kit_claims (claim_id, kit_id, kit_revision, subject, node, session, price,
                 items, state, reason, created_unix_ms, resolved_unix_ms)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, 'reserved', NULL, ?9, NULL)",
            params![
                request_id,
                kit_id,
                kit.revision,
                subject,
                node,
                session,
                i64::try_from(kit.draft.price).unwrap_or(i64::MAX),
                items,
                now
            ],
        )?;
        prune_claims(&transaction)?;
        let row = claim_by_id(&transaction, request_id)?.ok_or(CommandStoreError::Corrupt)?;
        transaction.commit()?;
        Ok(Reserve::Reserved {
            claim: row.to_json(),
            replayed: false,
        })
    }

    /// The node's result for a claim. `delivered` and `cancelled` resolve a
    /// reserved claim; `rolled-back` (reconcile only) undoes a delivered one
    /// whose world marker is gone. A resend of the same result is a no-op.
    pub fn kit_outcome(
        &mut self,
        caller: &Caller,
        claim_id: &str,
        state: &str,
        reason: Option<&str>,
        now: i64,
    ) -> Result<Value> {
        let node = caller.node.clone().ok_or(CommandStoreError::WrongNode)?;
        if reason
            .is_some_and(|reason| !CANCEL_REASONS.contains(&reason) && !kits::valid_reason(reason))
        {
            return Err(CommandStoreError::OutcomeConflict);
        }
        let transaction = self
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let row = claim_by_id(&transaction, claim_id)?.ok_or(CommandStoreError::UnknownClaim)?;
        if row.node != node {
            return Err(CommandStoreError::WrongNode);
        }
        let allowed = matches!(
            (row.state.as_str(), state),
            ("reserved", "delivered") | ("reserved", "cancelled") | ("delivered", "rolled-back")
        );
        if row.state == state {
            return Ok(json!({"claim": row.to_json(), "replayed": true}));
        }
        if !allowed {
            return Err(CommandStoreError::OutcomeConflict);
        }
        let reason = match state {
            "rolled-back" => Some("rolled-back"),
            "cancelled" => Some(reason.unwrap_or("node-error")),
            _ => None,
        };
        transaction.execute(
            "UPDATE kit_claims SET state = ?1, reason = ?2, resolved_unix_ms = ?3 WHERE claim_id = ?4",
            params![state, reason, now, claim_id],
        )?;
        let updated = claim_by_id(&transaction, claim_id)?.ok_or(CommandStoreError::Corrupt)?;
        let event = match state {
            "delivered" => "delivered",
            "cancelled" => "cancelled",
            _ => "rolled-back",
        };
        audit_claim(
            &transaction,
            &format!("node:{node}"),
            &updated,
            event,
            reason.unwrap_or("delivered"),
            now,
        )?;
        transaction.commit()?;
        Ok(json!({"claim": updated.to_json(), "replayed": false}))
    }

    /// After a node restart: its claims from earlier sessions that are still
    /// open, and those delivered in the last [`RECONCILE_WINDOW_MS`]. The node
    /// answers each from its world markers.
    pub fn kit_reconcile(&self, caller: &Caller, now: i64) -> Result<Vec<Value>> {
        let node = caller.node.clone().ok_or(CommandStoreError::WrongNode)?;
        let session = caller.session.clone().unwrap_or_default();
        // L5-14: this session's own claims too, once a reserve has had no outcome
        // for STALE_RESERVE_MS (the node gave up on the reply, or its outcome was
        // lost). They come marked `stale`; the node settles each one from its
        // world marker: delivered, or released as `reserve-expired`.
        let mut statement = self.connection.prepare(&format!(
            "SELECT {CLAIM_COLUMNS} FROM kit_claims WHERE node = ?1
                 AND ((session != ?2 AND (state = 'reserved' OR (state = 'delivered' AND created_unix_ms >= ?3)))
                   OR (session = ?2 AND state = 'reserved' AND created_unix_ms <= ?4))
             ORDER BY created_unix_ms LIMIT 256"
        ))?;
        let rows = statement.query_map(
            params![
                node,
                session,
                now.saturating_sub(RECONCILE_WINDOW_MS),
                now.saturating_sub(STALE_RESERVE_MS)
            ],
            claim_row,
        )?;
        let mut claims = Vec::new();
        for row in rows {
            let row = row?;
            let mut claim = row.to_json();
            claim["stale"] = json!(row.session == session);
            claims.push(claim);
        }
        Ok(claims)
    }

    /// The claims log for the operator, newest first, optionally one player
    /// or one kit.
    pub fn kit_claims(
        &self,
        subject: Option<&str>,
        kit_id: Option<&str>,
        before: Option<i64>,
        limit: i64,
    ) -> Result<Vec<Value>> {
        let mut statement = self.connection.prepare(&format!(
            "SELECT {CLAIM_COLUMNS} FROM kit_claims
             WHERE (?1 IS NULL OR subject = ?1) AND (?2 IS NULL OR kit_id = ?2)
                 AND (?3 IS NULL OR created_unix_ms < ?3)
             ORDER BY created_unix_ms DESC, claim_id LIMIT ?4"
        ))?;
        let rows = statement.query_map(
            params![subject, kit_id, before, limit.clamp(1, CLAIM_PAGE_LIMIT)],
            claim_row,
        )?;
        let mut claims = Vec::new();
        for row in rows {
            claims.push(row?.to_json());
        }
        Ok(claims)
    }

    /// The operator settles an open claim the node never answered:
    /// `cancelled` (nothing was given) or `delivered`.
    pub fn resolve_kit_claim(&mut self, claim_id: &str, state: &str, now: i64) -> Result<Value> {
        if state != "cancelled" && state != "delivered" {
            return Err(CommandStoreError::OutcomeConflict);
        }
        let transaction = self
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let row = claim_by_id(&transaction, claim_id)?.ok_or(CommandStoreError::UnknownClaim)?;
        let reason = (state == "cancelled").then_some("operator");
        // L5-13: a resent resolve that already landed (a 504 whose work still
        // committed) answers the same claim, with no second change or audit row.
        // Only the operator's own resolve: a node's outcome of the same state
        // stays a conflict here.
        if row.state == state
            && row.reason.as_deref() == reason
            && (reason.is_some() || operator_resolved(&transaction, claim_id)?)
        {
            return Ok(row.to_json());
        }
        if row.state != "reserved" {
            return Err(CommandStoreError::OutcomeConflict);
        }
        transaction.execute(
            "UPDATE kit_claims SET state = ?1, reason = ?2, resolved_unix_ms = ?3 WHERE claim_id = ?4",
            params![state, reason, now, claim_id],
        )?;
        let updated = claim_by_id(&transaction, claim_id)?.ok_or(CommandStoreError::Corrupt)?;
        audit_claim(&transaction, "operator", &updated, state, "operator", now)?;
        transaction.commit()?;
        Ok(updated.to_json())
    }

    /// The rank level a subject has (for the plugin's `!kits list`).
    pub fn subject_level(&self, subject: &str) -> Result<Level> {
        Ok(effective_rank(&self.connection, subject)?.base)
    }
}
