//! L1 slice F1: the cluster identity and faction registry (schema v8).
//!
//! The Controller is authoritative. A node applies a local faction change only
//! after the Controller commits it, and mirrors the snapshot at boot and after
//! every change it sees (`GET /v1/factions?after=<sequence>&wait=..`), so two
//! servers cannot fork a faction: a conflicting write loses with 409
//! `stale-revision` and the node re-reads.
//!
//! Routes (node credential or the operator token, both read and write):
//! - `GET|PUT /v1/identities/{steam}`
//! - `GET|POST /v1/factions`
//! - `PUT|DELETE /v1/factions/{id}`
//! - `PUT|DELETE /v1/factions/{id}/members/{steam}`
//! - `PUT /v1/faction-relations/{a}/{b}`
//!
//! Store work runs on the blocking pool, never on the async runtime.

use crate::bridge::{Gate, Principal, Refusal};
use crate::chat::{valid_request_id, valid_steam};
use axum::body::Bytes;
use axum::extract::{DefaultBodyLimit, Path as UrlPath, Query, State};
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, put};
use axum::{Json, Router};
use rusqlite::{Connection, OptionalExtension, Transaction, TransactionBehavior, params};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tokio::sync::Notify;

pub const IDENTITY_SCHEMA: &str = "heimdall.identity.v1";
pub const FACTIONS_SCHEMA: &str = "heimdall.factions.v1";
pub const BODY_LIMIT: usize = 32 * 1024;
pub const MAX_WAIT_SECONDS: u64 = 25;
const MAX_RECORD_BYTES: usize = 16 * 1024;
const MAX_REPUTATION: usize = 128;
const MAX_BLOCK_LIMITS: usize = 256;

/// L5-07 LOW: row caps. A full table refuses new rows (`507 registry-full`);
/// changes to existing rows still apply. The log keeps its newest rows.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Limits {
    pub identities: i64,
    pub factions: i64,
    pub members: i64,
    pub relations: i64,
    pub log_rows: i64,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            identities: 250_000,
            factions: 10_000,
            members: 250_000,
            relations: 100_000,
            log_rows: 250_000,
        }
    }
}
const APPLICATION_ID: i32 = 0x48524D4E;
const SCHEMA_VERSION: i32 = 8;
/// Measured from the request; as long as the authority store's write limit,
/// because every write here replays safely (request IDs and revisions).
const STORE_LIMIT: Duration = Duration::from_secs(30);

#[derive(Debug)]
pub enum RegistryError {
    Sql(rusqlite::Error),
    NotMigrated {
        application_id: i32,
        version: i32,
    },
    Invalid,
    StaleRevision {
        current: i64,
    },
    UnknownIdentity,
    UnknownFaction,
    UnknownMember,
    TagTaken,
    NameTaken,
    MemberOfOtherFaction,
    FounderExists,
    FounderRequired,
    RequestConflict,
    /// A row cap was reached ([`Limits`]).
    Full,
}

impl From<rusqlite::Error> for RegistryError {
    fn from(error: rusqlite::Error) -> Self {
        Self::Sql(error)
    }
}

type Result<T> = std::result::Result<T, RegistryError>;

// ---- records ----------------------------------------------------------------

/// The cluster identity of one Steam ID. The destination plugin finds or
/// creates the local identity from it on arrival.
#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct IdentityRecord {
    pub display_name: String,
    #[serde(default)]
    pub model: String,
    /// The suit colour mask (hue, saturation, value) as the engine stores it.
    #[serde(default)]
    pub color_mask_hsv: Option<[f32; 3]>,
    /// Reputation with each NPC faction, by tag.
    #[serde(default)]
    pub reputation: BTreeMap<String, i32>,
    /// Built blocks per block-limit group, so limits follow the player.
    #[serde(default)]
    pub block_limits: BTreeMap<String, u32>,
    #[serde(default)]
    pub pcu: Option<u32>,
}

impl IdentityRecord {
    pub fn valid(&self) -> bool {
        let name = self.display_name.chars().count();
        (1..=64).contains(&name)
            && !self.display_name.chars().any(char::is_control)
            && self.model.chars().count() <= 128
            && self
                .color_mask_hsv
                .is_none_or(|hsv| hsv.iter().all(|part| part.is_finite() && part.abs() <= 1.0))
            && self.reputation.len() <= MAX_REPUTATION
            && self
                .reputation
                .iter()
                .all(|(tag, value)| valid_tag(tag) && (-1500..=1500).contains(value))
            && self.block_limits.len() <= MAX_BLOCK_LIMITS
            && self
                .block_limits
                .keys()
                .all(|group| (1..=128).contains(&group.chars().count()))
    }
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Rank {
    Founder,
    Leader,
    Member,
    Applicant,
}

impl Rank {
    fn as_str(self) -> &'static str {
        match self {
            Rank::Founder => "founder",
            Rank::Leader => "leader",
            Rank::Member => "member",
            Rank::Applicant => "applicant",
        }
    }

    fn parse(value: &str) -> Option<Self> {
        Some(match value {
            "founder" => Rank::Founder,
            "leader" => Rank::Leader,
            "member" => Rank::Member,
            "applicant" => Rank::Applicant,
            _ => return None,
        })
    }
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Relation {
    War,
    Peace,
    Friends,
}

impl Relation {
    fn as_str(self) -> &'static str {
        match self {
            Relation::War => "war",
            Relation::Peace => "peace",
            Relation::Friends => "friends",
        }
    }

    fn parse(value: &str) -> Option<Self> {
        Some(match value {
            "war" => Relation::War,
            "peace" => Relation::Peace,
            "friends" => Relation::Friends,
            _ => return None,
        })
    }
}

/// Faction tags: 1-8 printable characters with no spaces (the game itself
/// accepts 3-4; the registry does not narrow what a mod or the game allows).
pub fn valid_tag(tag: &str) -> bool {
    (1..=8).contains(&tag.chars().count())
        && tag
            .chars()
            .all(|character| !character.is_control() && !character.is_whitespace())
}

#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Identity {
    pub steam: String,
    pub revision: i64,
    pub record: IdentityRecord,
    pub updated_by: String,
    pub updated_unix_ms: i64,
}

/// A row of `GET /v1/identities` (L3's Players page).
#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct IdentitySummary {
    pub steam: String,
    pub display_name: String,
    pub faction_tag: Option<String>,
    pub faction_rank: Option<String>,
    /// The node whose identity sync last wrote this record; `None` when the
    /// operator wrote it.
    pub last_seen_node: Option<String>,
    pub updated_unix_ms: i64,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Member {
    pub steam: String,
    pub rank: Rank,
    pub joined_unix_ms: i64,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Faction {
    pub id: i64,
    pub tag: String,
    pub name: String,
    pub description: String,
    pub private_info: String,
    pub open_join: bool,
    pub revision: i64,
    pub members: Vec<Member>,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RelationRow {
    pub a: i64,
    pub b: i64,
    pub state: Relation,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Snapshot {
    pub sequence: i64,
    pub factions: Vec<Faction>,
    pub relations: Vec<RelationRow>,
}

/// The editable fields of a faction.
#[derive(Clone, Debug, Deserialize, PartialEq)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct FactionFields {
    pub tag: String,
    pub name: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub private_info: String,
    #[serde(default)]
    pub open_join: bool,
}

impl FactionFields {
    pub fn valid(&self) -> bool {
        valid_tag(&self.tag)
            && (1..=64).contains(&self.name.chars().count())
            && !self.name.chars().any(char::is_control)
            && self.description.chars().count() <= 512
            && self.private_info.chars().count() <= 512
    }
}

pub struct Created {
    pub faction: Faction,
    pub replay: bool,
}

// ---- store ------------------------------------------------------------------

pub struct RegistryStore {
    connection: Connection,
    limits: Limits,
}

impl RegistryStore {
    /// The authority store must have brought the database to v8 first.
    pub fn open(path: &Path) -> Result<Self> {
        let connection = Connection::open(path)?;
        connection.busy_timeout(Duration::from_secs(10))?;
        connection.pragma_update(None, "trusted_schema", false)?;
        let application_id: i32 =
            connection.pragma_query_value(None, "application_id", |row| row.get(0))?;
        let version: i32 = connection.pragma_query_value(None, "user_version", |row| row.get(0))?;
        if application_id != APPLICATION_ID || version < SCHEMA_VERSION {
            return Err(RegistryError::NotMigrated {
                application_id,
                version,
            });
        }
        connection.pragma_update(None, "synchronous", "FULL")?;
        Ok(Self {
            connection,
            limits: Limits::default(),
        })
    }

    /// Replace the row caps (tests use small ones).
    pub fn set_limits(&mut self, limits: Limits) {
        self.limits = limits;
    }

    /// A write transaction. The log is trimmed to its cap first.
    fn write(&mut self) -> Result<Transaction<'_>> {
        let keep = self.limits.log_rows;
        let transaction = self
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        trim_log(&transaction, keep)?;
        Ok(transaction)
    }

    // ---- identities ----

    pub fn identity(&self, steam: &str) -> Result<Option<Identity>> {
        identity(&self.connection, steam)
    }

    /// One page of identities in numeric Steam ID order, after `after`
    /// (exclusive), with each one's faction tag and last writer. Returns the
    /// rows and whether more follow.
    pub fn identity_page(
        &self,
        after: Option<&str>,
        limit: usize,
    ) -> Result<(Vec<IdentitySummary>, bool)> {
        let after = after.unwrap_or("");
        let mut statement = self.connection.prepare(
            "SELECT i.steam, i.record, i.updated_by, i.updated_unix_ms, f.tag, m.rank
             FROM identities i
             LEFT JOIN faction_members m ON m.steam = i.steam
             LEFT JOIN factions f ON f.id = m.faction
             WHERE length(i.steam) > length(?1) OR (length(i.steam) = length(?1) AND i.steam > ?1)
             ORDER BY length(i.steam), i.steam
             LIMIT ?2",
        )?;
        let fetch = i64::try_from(limit + 1).unwrap_or(i64::MAX);
        let rows = statement.query_map(params![after, fetch], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
                row.get::<_, i64>(3)?,
                row.get::<_, Option<String>>(4)?,
                row.get::<_, Option<String>>(5)?,
            ))
        })?;
        let mut page = Vec::new();
        for row in rows {
            let (steam, record, updated_by, updated_unix_ms, faction_tag, rank) = row?;
            let record: IdentityRecord =
                serde_json::from_str(&record).map_err(|_| RegistryError::Invalid)?;
            page.push(IdentitySummary {
                steam,
                display_name: record.display_name,
                faction_tag,
                faction_rank: rank,
                last_seen_node: updated_by.strip_prefix("node:").map(str::to_owned),
                updated_unix_ms,
            });
        }
        let more = page.len() > limit;
        page.truncate(limit);
        Ok((page, more))
    }

    /// Store an identity. `expected` is the caller's revision (0 = must not
    /// exist yet); `None` writes unconditionally. An identical record changes
    /// nothing and keeps the revision. Returns `(revision, changed)`.
    pub fn put_identity(
        &mut self,
        steam: &str,
        record: &IdentityRecord,
        expected: Option<i64>,
        actor: &str,
        now: i64,
    ) -> Result<(i64, bool)> {
        if !valid_steam(steam) || !record.valid() {
            return Err(RegistryError::Invalid);
        }
        let text = serde_json::to_string(record).map_err(|_| RegistryError::Invalid)?;
        if text.len() > MAX_RECORD_BYTES {
            return Err(RegistryError::Invalid);
        }
        let limits = self.limits;
        let transaction = self.write()?;
        let current = identity(&transaction, steam)?;
        let current_revision = current.as_ref().map_or(0, |identity| identity.revision);
        if let Some(current) = &current
            && current.record == *record
            && expected.is_none_or(|expected| expected == current_revision)
        {
            return Ok((current_revision, false));
        }
        if expected.is_some_and(|expected| expected != current_revision) {
            return Err(RegistryError::StaleRevision {
                current: current_revision,
            });
        }
        if current.is_none() && count(&transaction, "identities")? >= limits.identities {
            return Err(RegistryError::Full);
        }
        let revision = current_revision + 1;
        transaction.execute(
            "INSERT INTO identities (steam, revision, record, updated_by, updated_unix_ms) VALUES (?1, ?2, ?3, ?4, ?5)
             ON CONFLICT (steam) DO UPDATE SET revision = excluded.revision, record = excluded.record,
                 updated_by = excluded.updated_by, updated_unix_ms = excluded.updated_unix_ms",
            params![steam, revision, text, actor, now],
        )?;
        log(&transaction, "identity", steam, "put", actor, None, now)?;
        transaction.commit()?;
        Ok((revision, true))
    }

    // ---- factions ----

    /// The registry's change sequence: the last faction, member or relation
    /// change (identity changes do not count).
    pub fn sequence(&self) -> Result<i64> {
        sequence(&self.connection)
    }

    pub fn snapshot(&self) -> Result<Snapshot> {
        let sequence = sequence(&self.connection)?;
        let mut statement = self.connection.prepare(
            "SELECT id, tag, name, description, private_info, open_join, revision FROM factions ORDER BY id",
        )?;
        let mut factions: Vec<Faction> = statement
            .query_map([], faction_row)?
            .collect::<std::result::Result<_, _>>()?;
        for faction in &mut factions {
            faction.members = members(&self.connection, faction.id)?;
        }
        let mut statement = self
            .connection
            .prepare("SELECT low, high, state FROM faction_relations ORDER BY low, high")?;
        let relations = statement
            .query_map([], |row| {
                let state: String = row.get(2)?;
                Ok(RelationRow {
                    a: row.get(0)?,
                    b: row.get(1)?,
                    state: Relation::parse(&state).unwrap_or(Relation::Peace),
                })
            })?
            .collect::<std::result::Result<_, _>>()?;
        Ok(Snapshot {
            sequence,
            factions,
            relations,
        })
    }

    pub fn faction(&self, id: i64) -> Result<Option<Faction>> {
        faction(&self.connection, id)
    }

    /// Create a faction with its founder. `request_id` makes the create
    /// idempotent: a replay returns the faction it created.
    pub fn create_faction(
        &mut self,
        request_id: &str,
        fields: &FactionFields,
        founder: &str,
        actor: &str,
        now: i64,
    ) -> Result<Created> {
        if !valid_request_id(request_id) || !fields.valid() || !valid_steam(founder) {
            return Err(RegistryError::Invalid);
        }
        let digest = create_digest(fields, founder);
        let limits = self.limits;
        let transaction = self.write()?;
        let recorded: Option<(Vec<u8>, String)> = transaction
            .query_row(
                "SELECT request_sha256, subject FROM registry_log WHERE request_id = ?1",
                [request_id],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()?;
        if let Some((recorded, subject)) = recorded {
            if recorded != digest {
                return Err(RegistryError::RequestConflict);
            }
            let id: i64 = subject.parse().map_err(|_| RegistryError::Invalid)?;
            // The faction may have changed or gone since; the replay reports
            // what is there now.
            let faction = faction(&transaction, id)?.ok_or(RegistryError::UnknownFaction)?;
            return Ok(Created {
                faction,
                replay: true,
            });
        }
        check_unique(&transaction, fields, None)?;
        if membership(&transaction, founder)?.is_some() {
            return Err(RegistryError::MemberOfOtherFaction);
        }
        if count(&transaction, "factions")? >= limits.factions
            || count(&transaction, "faction_members")? >= limits.members
        {
            return Err(RegistryError::Full);
        }
        transaction.execute(
            "INSERT INTO factions (tag, name, description, private_info, open_join, revision, created_by, created_unix_ms, updated_unix_ms)
             VALUES (?1, ?2, ?3, ?4, ?5, 1, ?6, ?7, ?7)",
            params![
                fields.tag,
                fields.name,
                fields.description,
                fields.private_info,
                fields.open_join,
                actor,
                now
            ],
        )?;
        let id = transaction.last_insert_rowid();
        transaction.execute(
            "INSERT INTO faction_members (steam, faction, rank, joined_unix_ms) VALUES (?1, ?2, 'founder', ?3)",
            params![founder, id, now],
        )?;
        transaction.execute(
            "INSERT INTO registry_log (subject_kind, subject, event, actor, request_id, request_sha256, result, at_unix_ms)
             VALUES ('faction', ?1, 'create', ?2, ?3, ?4, 'created', ?5)",
            params![id.to_string(), actor, request_id, &digest[..], now],
        )?;
        let faction = faction(&transaction, id)?.ok_or(RegistryError::UnknownFaction)?;
        transaction.commit()?;
        Ok(Created {
            faction,
            replay: false,
        })
    }

    pub fn update_faction(
        &mut self,
        id: i64,
        expected: i64,
        fields: &FactionFields,
        actor: &str,
        now: i64,
    ) -> Result<Faction> {
        if !fields.valid() {
            return Err(RegistryError::Invalid);
        }
        let transaction = self.write()?;
        let current = expect_revision(&transaction, id, expected)?;
        let unchanged = current.tag == fields.tag
            && current.name == fields.name
            && current.description == fields.description
            && current.private_info == fields.private_info
            && current.open_join == fields.open_join;
        if unchanged {
            return Ok(current);
        }
        check_unique(&transaction, fields, Some(id))?;
        transaction.execute(
            "UPDATE factions SET tag = ?2, name = ?3, description = ?4, private_info = ?5, open_join = ?6,
                 revision = revision + 1, updated_unix_ms = ?7 WHERE id = ?1",
            params![
                id,
                fields.tag,
                fields.name,
                fields.description,
                fields.private_info,
                fields.open_join,
                now
            ],
        )?;
        log(
            &transaction,
            "faction",
            &id.to_string(),
            "update",
            actor,
            None,
            now,
        )?;
        let faction = faction(&transaction, id)?.ok_or(RegistryError::UnknownFaction)?;
        transaction.commit()?;
        Ok(faction)
    }

    pub fn delete_faction(&mut self, id: i64, expected: i64, actor: &str, now: i64) -> Result<()> {
        let transaction = self.write()?;
        expect_revision(&transaction, id, expected)?;
        remove_faction(&transaction, id)?;
        log(
            &transaction,
            "faction",
            &id.to_string(),
            "delete",
            actor,
            None,
            now,
        )?;
        transaction.commit()?;
        Ok(())
    }

    /// Join, or change rank in, a faction. A player belongs to one faction at
    /// a time and must leave the old one first. One founder per faction.
    pub fn put_member(
        &mut self,
        id: i64,
        steam: &str,
        rank: Rank,
        expected: i64,
        actor: &str,
        now: i64,
    ) -> Result<Faction> {
        if !valid_steam(steam) {
            return Err(RegistryError::Invalid);
        }
        let limits = self.limits;
        let transaction = self.write()?;
        let current = expect_revision(&transaction, id, expected)?;
        let joined = match membership(&transaction, steam)? {
            Some((faction, _)) if faction != id => return Err(RegistryError::MemberOfOtherFaction),
            Some((_, existing)) if existing == rank => return Ok(current),
            Some(_) => false,
            None => true,
        };
        if joined && count(&transaction, "faction_members")? >= limits.members {
            return Err(RegistryError::Full);
        }
        let founder = current
            .members
            .iter()
            .find(|member| member.rank == Rank::Founder);
        if rank == Rank::Founder && founder.is_some_and(|founder| founder.steam != steam) {
            return Err(RegistryError::FounderExists);
        }
        if rank != Rank::Founder && founder.is_some_and(|founder| founder.steam == steam) {
            return Err(RegistryError::FounderRequired);
        }
        transaction.execute(
            "INSERT INTO faction_members (steam, faction, rank, joined_unix_ms) VALUES (?1, ?2, ?3, ?4)
             ON CONFLICT (steam) DO UPDATE SET rank = excluded.rank",
            params![steam, id, rank.as_str(), now],
        )?;
        bump(&transaction, id, now)?;
        log(
            &transaction,
            "member",
            steam,
            rank.as_str(),
            actor,
            None,
            now,
        )?;
        let faction = faction(&transaction, id)?.ok_or(RegistryError::UnknownFaction)?;
        transaction.commit()?;
        Ok(faction)
    }

    /// Leave or kick. The founder can leave only as the last member, which
    /// removes the faction (as the game does). Returns the faction if it
    /// still exists.
    pub fn remove_member(
        &mut self,
        id: i64,
        steam: &str,
        expected: i64,
        actor: &str,
        now: i64,
    ) -> Result<Option<Faction>> {
        let transaction = self.write()?;
        let current = expect_revision(&transaction, id, expected)?;
        let Some(member) = current.members.iter().find(|member| member.steam == steam) else {
            return Err(RegistryError::UnknownMember);
        };
        let last = current.members.len() == 1;
        if member.rank == Rank::Founder && !last {
            return Err(RegistryError::FounderRequired);
        }
        log(&transaction, "member", steam, "remove", actor, None, now)?;
        let remaining = if last {
            remove_faction(&transaction, id)?;
            log(
                &transaction,
                "faction",
                &id.to_string(),
                "delete",
                actor,
                None,
                now,
            )?;
            None
        } else {
            transaction.execute("DELETE FROM faction_members WHERE steam = ?1", [steam])?;
            bump(&transaction, id, now)?;
            faction(&transaction, id)?
        };
        transaction.commit()?;
        Ok(remaining)
    }

    /// Set the relation between two factions (order does not matter).
    /// Returns whether anything changed.
    pub fn set_relation(
        &mut self,
        a: i64,
        b: i64,
        state: Relation,
        actor: &str,
        now: i64,
    ) -> Result<bool> {
        if a == b {
            return Err(RegistryError::Invalid);
        }
        let (low, high) = if a < b { (a, b) } else { (b, a) };
        let limits = self.limits;
        let transaction = self.write()?;
        for id in [low, high] {
            if faction(&transaction, id)?.is_none() {
                return Err(RegistryError::UnknownFaction);
            }
        }
        let current: Option<String> = transaction
            .query_row(
                "SELECT state FROM faction_relations WHERE low = ?1 AND high = ?2",
                params![low, high],
                |row| row.get(0),
            )
            .optional()?;
        if current.as_deref().unwrap_or("peace") == state.as_str() {
            return Ok(false);
        }
        if current.is_none() && count(&transaction, "faction_relations")? >= limits.relations {
            return Err(RegistryError::Full);
        }
        transaction.execute(
            "INSERT INTO faction_relations (low, high, state, updated_unix_ms) VALUES (?1, ?2, ?3, ?4)
             ON CONFLICT (low, high) DO UPDATE SET state = excluded.state, updated_unix_ms = excluded.updated_unix_ms",
            params![low, high, state.as_str(), now],
        )?;
        log(
            &transaction,
            "relation",
            &format!("{low}:{high}"),
            state.as_str(),
            actor,
            None,
            now,
        )?;
        transaction.commit()?;
        Ok(true)
    }
}

fn identity(connection: &Connection, steam: &str) -> Result<Option<Identity>> {
    let row: Option<(i64, String, String, i64)> = connection
        .query_row(
            "SELECT revision, record, updated_by, updated_unix_ms FROM identities WHERE steam = ?1",
            [steam],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
        )
        .optional()?;
    row.map(|(revision, record, updated_by, updated_unix_ms)| {
        Ok(Identity {
            steam: steam.to_owned(),
            revision,
            record: serde_json::from_str(&record).map_err(|_| RegistryError::Invalid)?,
            updated_by,
            updated_unix_ms,
        })
    })
    .transpose()
}

/// Rows in one of the registry's own tables (a fixed name, never input).
fn count(connection: &Connection, table: &'static str) -> Result<i64> {
    Ok(
        connection.query_row(&format!("SELECT count(*) FROM {table}"), [], |row| {
            row.get(0)
        })?,
    )
}

/// Keep the newest `keep` log rows. The newest row (the change sequence) is
/// never removed. A pruned faction-create request ID no longer replays; a
/// resend then meets `tag-taken`, never a second faction with the same tag.
fn trim_log(connection: &Connection, keep: i64) -> Result<()> {
    connection.execute(
        "DELETE FROM registry_log WHERE sequence <= (SELECT max(sequence) FROM registry_log) - ?1",
        [keep.max(1)],
    )?;
    Ok(())
}

fn sequence(connection: &Connection) -> Result<i64> {
    Ok(connection.query_row(
        "SELECT coalesce(max(sequence), 0) FROM registry_log WHERE subject_kind != 'identity'",
        [],
        |row| row.get(0),
    )?)
}

fn faction_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<Faction> {
    Ok(Faction {
        id: row.get(0)?,
        tag: row.get(1)?,
        name: row.get(2)?,
        description: row.get(3)?,
        private_info: row.get(4)?,
        open_join: row.get(5)?,
        revision: row.get(6)?,
        members: Vec::new(),
    })
}

fn members(connection: &Connection, id: i64) -> Result<Vec<Member>> {
    let mut statement = connection.prepare(
        "SELECT steam, rank, joined_unix_ms FROM faction_members WHERE faction = ?1 ORDER BY steam",
    )?;
    let rows = statement
        .query_map([id], |row| {
            let rank: String = row.get(1)?;
            Ok((row.get::<_, String>(0)?, rank, row.get::<_, i64>(2)?))
        })?
        .collect::<std::result::Result<Vec<_>, _>>()?;
    rows.into_iter()
        .map(|(steam, rank, joined_unix_ms)| {
            Ok(Member {
                steam,
                rank: Rank::parse(&rank).ok_or(RegistryError::Invalid)?,
                joined_unix_ms,
            })
        })
        .collect()
}

fn faction(connection: &Connection, id: i64) -> Result<Option<Faction>> {
    let found = connection
        .query_row(
            "SELECT id, tag, name, description, private_info, open_join, revision FROM factions WHERE id = ?1",
            [id],
            faction_row,
        )
        .optional()?;
    found
        .map(|mut faction| {
            faction.members = members(connection, id)?;
            Ok(faction)
        })
        .transpose()
}

fn membership(connection: &Connection, steam: &str) -> Result<Option<(i64, Rank)>> {
    let row: Option<(i64, String)> = connection
        .query_row(
            "SELECT faction, rank FROM faction_members WHERE steam = ?1",
            [steam],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()?;
    row.map(|(faction, rank)| Ok((faction, Rank::parse(&rank).ok_or(RegistryError::Invalid)?)))
        .transpose()
}

fn expect_revision(connection: &Connection, id: i64, expected: i64) -> Result<Faction> {
    let current = faction(connection, id)?.ok_or(RegistryError::UnknownFaction)?;
    if current.revision != expected {
        return Err(RegistryError::StaleRevision {
            current: current.revision,
        });
    }
    Ok(current)
}

fn check_unique(
    connection: &Connection,
    fields: &FactionFields,
    except: Option<i64>,
) -> Result<()> {
    let except = except.unwrap_or(0);
    let tag: Option<i64> = connection
        .query_row(
            "SELECT id FROM factions WHERE tag = ?1 AND id != ?2",
            params![fields.tag, except],
            |row| row.get(0),
        )
        .optional()?;
    if tag.is_some() {
        return Err(RegistryError::TagTaken);
    }
    let name: Option<i64> = connection
        .query_row(
            "SELECT id FROM factions WHERE name = ?1 AND id != ?2",
            params![fields.name, except],
            |row| row.get(0),
        )
        .optional()?;
    if name.is_some() {
        return Err(RegistryError::NameTaken);
    }
    Ok(())
}

fn bump(connection: &Connection, id: i64, now: i64) -> Result<()> {
    connection.execute(
        "UPDATE factions SET revision = revision + 1, updated_unix_ms = ?2 WHERE id = ?1",
        params![id, now],
    )?;
    Ok(())
}

fn remove_faction(connection: &Connection, id: i64) -> Result<()> {
    connection.execute("DELETE FROM faction_members WHERE faction = ?1", [id])?;
    connection.execute(
        "DELETE FROM faction_relations WHERE low = ?1 OR high = ?1",
        [id],
    )?;
    connection.execute("DELETE FROM factions WHERE id = ?1", [id])?;
    Ok(())
}

fn log(
    connection: &Connection,
    kind: &str,
    subject: &str,
    event: &str,
    actor: &str,
    request_id: Option<&str>,
    now: i64,
) -> Result<()> {
    connection.execute(
        "INSERT INTO registry_log (subject_kind, subject, event, actor, request_id, at_unix_ms) VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
        params![kind, subject, event, actor, request_id, now],
    )?;
    Ok(())
}

fn create_digest(fields: &FactionFields, founder: &str) -> [u8; 32] {
    let mut hash = Sha256::new();
    for part in [
        fields.tag.as_str(),
        fields.name.as_str(),
        fields.description.as_str(),
        fields.private_info.as_str(),
        founder,
    ] {
        hash.update((part.len() as u64).to_be_bytes());
        hash.update(part.as_bytes());
    }
    hash.update([u8::from(fields.open_join)]);
    hash.finalize().into()
}

// ---- HTTP -------------------------------------------------------------------

struct Shared {
    gate: Arc<Gate>,
    store: Mutex<RegistryStore>,
    changed: Notify,
}

type Reply = std::result::Result<(StatusCode, Value), (StatusCode, Value)>;

pub fn routes(gate: Arc<Gate>, database: &Path) -> std::result::Result<Router, String> {
    let store = RegistryStore::open(database)
        .map_err(|error| format!("could not open the identity registry: {error:?}"))?;
    let shared = Arc::new(Shared {
        gate,
        store: Mutex::new(store),
        changed: Notify::new(),
    });
    Ok(Router::new()
        .route("/v1/identities", get(list_identities))
        .route(
            "/v1/identities/{steam}",
            get(get_identity).put(put_identity),
        )
        .route("/v1/factions", get(get_factions).post(create_faction))
        .route(
            "/v1/factions/{id}",
            put(update_faction).delete(delete_faction),
        )
        .route(
            "/v1/factions/{id}/members/{steam}",
            put(put_member).delete(remove_member),
        )
        .route("/v1/faction-relations/{a}/{b}", put(set_relation))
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

/// The caller's audit name: the node, or `operator`.
fn actor(shared: &Shared, headers: &HeaderMap) -> std::result::Result<String, (StatusCode, Value)> {
    let authorization = headers
        .get(header::AUTHORIZATION)
        .and_then(|value| value.to_str().ok());
    match shared.gate.authenticate(authorization).map_err(refusal)? {
        Principal::Operator => Ok("operator".into()),
        Principal::Node(session) => Ok(format!("node:{}", session.node.as_str())),
    }
}

fn registry_error(error: RegistryError) -> (StatusCode, Value) {
    match error {
        RegistryError::Invalid => coded(StatusCode::BAD_REQUEST, "invalid-registry"),
        RegistryError::StaleRevision { current } => (
            StatusCode::CONFLICT,
            json!({"error": "stale-revision", "current": current.to_string()}),
        ),
        RegistryError::UnknownIdentity => coded(StatusCode::NOT_FOUND, "unknown-identity"),
        RegistryError::UnknownFaction => coded(StatusCode::NOT_FOUND, "unknown-faction"),
        RegistryError::UnknownMember => coded(StatusCode::NOT_FOUND, "unknown-member"),
        RegistryError::TagTaken => coded(StatusCode::CONFLICT, "tag-taken"),
        RegistryError::NameTaken => coded(StatusCode::CONFLICT, "name-taken"),
        RegistryError::MemberOfOtherFaction => {
            coded(StatusCode::CONFLICT, "member-of-other-faction")
        }
        RegistryError::FounderExists => coded(StatusCode::CONFLICT, "founder-exists"),
        RegistryError::FounderRequired => coded(StatusCode::CONFLICT, "founder-required"),
        RegistryError::RequestConflict => coded(StatusCode::CONFLICT, "request-conflict"),
        RegistryError::Full => coded(StatusCode::INSUFFICIENT_STORAGE, "registry-full"),
        RegistryError::Sql(rusqlite::Error::SqliteFailure(failure, _))
            if failure.code == rusqlite::ErrorCode::DatabaseBusy =>
        {
            coded(StatusCode::SERVICE_UNAVAILABLE, "store-busy")
        }
        _ => coded(StatusCode::INTERNAL_SERVER_ERROR, "internal"),
    }
}

pub const IDENTITY_PAGE_DEFAULT: usize = 100;
pub const IDENTITY_PAGE_MAX: usize = 500;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct IdentityPageQuery {
    #[serde(default)]
    after: Option<String>,
    #[serde(default)]
    limit: Option<usize>,
}

/// Operator: every known identity, paged in numeric Steam ID order.
/// `after` is the previous page's `next` (a Steam ID); `next` is null on the
/// last page.
async fn list_identities(
    State(shared): State<Arc<Shared>>,
    headers: HeaderMap,
    Query(query): Query<IdentityPageQuery>,
) -> Response {
    let reply = async {
        if actor(&shared, &headers)? != "operator" {
            return Err(refusal(Refusal::OPERATOR_REQUIRED));
        }
        let limit = query.limit.unwrap_or(IDENTITY_PAGE_DEFAULT);
        if !(1..=IDENTITY_PAGE_MAX).contains(&limit) {
            return Err(coded(StatusCode::BAD_REQUEST, "invalid-limit"));
        }
        let after = match query.after {
            Some(after) => Some(
                steam_path(&after).map_err(|_| coded(StatusCode::BAD_REQUEST, "invalid-cursor"))?,
            ),
            None => None,
        };
        let (page, more) = with_store(&shared, move |store| {
            store.identity_page(after.as_deref(), limit)
        })
        .await?;
        let next = if more {
            page.last().map(|row| row.steam.clone())
        } else {
            None
        };
        Ok((
            StatusCode::OK,
            json!({
                "schema": "heimdall.identity-page.v1",
                "identities": page,
                "next": next,
            }),
        ))
    }
    .await;
    respond(reply)
}

async fn with_store<T, F>(
    shared: &Arc<Shared>,
    work: F,
) -> std::result::Result<T, (StatusCode, Value)>
where
    T: Send + 'static,
    F: FnOnce(&mut RegistryStore) -> Result<T> + Send + 'static,
{
    let shared = shared.clone();
    let task = tokio::task::spawn_blocking(move || {
        let mut store = shared
            .store
            .lock()
            .map_err(|_| coded(StatusCode::INTERNAL_SERVER_ERROR, "internal"))?;
        work(&mut store).map_err(registry_error)
    });
    match tokio::time::timeout(STORE_LIMIT, task).await {
        Ok(Ok(result)) => result,
        Ok(Err(_)) => Err(coded(StatusCode::INTERNAL_SERVER_ERROR, "internal")),
        Err(_) => Err(coded(StatusCode::GATEWAY_TIMEOUT, "store-timeout")),
    }
}

fn parse<T: for<'de> Deserialize<'de>>(
    body: &Bytes,
) -> std::result::Result<T, (StatusCode, Value)> {
    serde_json::from_slice(body).map_err(|_| coded(StatusCode::BAD_REQUEST, "invalid-registry"))
}

/// Revisions travel as decimal strings, like the authority routes.
fn revision(value: &str) -> std::result::Result<i64, (StatusCode, Value)> {
    value
        .parse::<i64>()
        .ok()
        .filter(|revision| *revision >= 0)
        .ok_or_else(|| coded(StatusCode::BAD_REQUEST, "invalid-revision"))
}

fn faction_id(value: &str) -> std::result::Result<i64, (StatusCode, Value)> {
    value
        .parse::<i64>()
        .ok()
        .filter(|id| *id > 0)
        .ok_or_else(|| coded(StatusCode::BAD_REQUEST, "invalid-faction"))
}

fn steam_path(value: &str) -> std::result::Result<String, (StatusCode, Value)> {
    if valid_steam(value) {
        Ok(value.to_owned())
    } else {
        Err(coded(StatusCode::BAD_REQUEST, "invalid-steam"))
    }
}

fn faction_json(faction: &Faction) -> Value {
    let mut value = json!(faction);
    value["revision"] = json!(faction.revision.to_string());
    value
}

async fn get_identity(
    State(shared): State<Arc<Shared>>,
    headers: HeaderMap,
    UrlPath(steam): UrlPath<String>,
) -> Response {
    let reply = async {
        actor(&shared, &headers)?;
        let steam = steam_path(&steam)?;
        let (identity, faction) = with_store(&shared, move |store| {
            let identity = store
                .identity(&steam)?
                .ok_or(RegistryError::UnknownIdentity)?;
            let faction = membership(&store.connection, &steam)?
                .map(|(id, rank)| {
                    store
                        .faction(id)
                        .map(|faction| faction.map(|faction| (faction, rank)))
                })
                .transpose()?
                .flatten();
            Ok((identity, faction))
        })
        .await?;
        Ok((
            StatusCode::OK,
            json!({
                "schema": IDENTITY_SCHEMA,
                "steam": identity.steam,
                "revision": identity.revision.to_string(),
                "record": identity.record,
                "faction": faction.map(|(faction, rank)| json!({"id": faction.id, "tag": faction.tag, "rank": rank})),
                "updatedBy": identity.updated_by,
                "updatedUnixMs": identity.updated_unix_ms,
            }),
        ))
    }
    .await;
    respond(reply)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct IdentityBody {
    schema: String,
    record: IdentityRecord,
    #[serde(default)]
    expected_revision: Option<String>,
}

async fn put_identity(
    State(shared): State<Arc<Shared>>,
    headers: HeaderMap,
    UrlPath(steam): UrlPath<String>,
    body: Bytes,
) -> Response {
    let reply = async {
        let actor = actor(&shared, &headers)?;
        let steam = steam_path(&steam)?;
        let body: IdentityBody = parse(&body)?;
        if body.schema != IDENTITY_SCHEMA {
            return Err(coded(StatusCode::BAD_REQUEST, "invalid-registry"));
        }
        let expected = body.expected_revision.as_deref().map(revision).transpose()?;
        let (revision, changed) = with_store(&shared, move |store| {
            store.put_identity(&steam, &body.record, expected, &actor, now_ms())
        })
        .await?;
        Ok((
            StatusCode::OK,
            json!({"schema": IDENTITY_SCHEMA, "revision": revision.to_string(), "changed": changed}),
        ))
    }
    .await;
    respond(reply)
}

#[derive(Deserialize)]
struct FactionsQuery {
    after: Option<String>,
    wait: Option<u64>,
}

/// The whole registry snapshot, or `{changed: false}` when nothing changed
/// after the caller's sequence (long-polled up to `wait` seconds).
async fn get_factions(
    State(shared): State<Arc<Shared>>,
    headers: HeaderMap,
    Query(query): Query<FactionsQuery>,
) -> Response {
    let reply = async {
        actor(&shared, &headers)?;
        let after = query
            .after
            .as_deref()
            .map(|value| {
                value
                    .parse::<i64>()
                    .ok()
                    .filter(|after| *after >= 0)
                    .ok_or_else(|| coded(StatusCode::BAD_REQUEST, "invalid-cursor"))
            })
            .transpose()?;
        let wait = match query.wait {
            None => 0,
            Some(wait) if wait <= MAX_WAIT_SECONDS => wait,
            Some(_) => return Err(coded(StatusCode::BAD_REQUEST, "invalid-wait")),
        };
        let changed = shared.changed.notified();
        tokio::pin!(changed);
        changed.as_mut().enable();
        if let Some(after) = after {
            let mut sequence = with_store(&shared, |store| store.sequence()).await?;
            if sequence <= after && wait > 0 {
                let _ = tokio::time::timeout(Duration::from_secs(wait), changed).await;
                sequence = with_store(&shared, |store| store.sequence()).await?;
            }
            if sequence <= after {
                return Ok((
                    StatusCode::OK,
                    json!({"schema": FACTIONS_SCHEMA, "changed": false, "sequence": sequence.to_string()}),
                ));
            }
        }
        let snapshot = with_store(&shared, |store| store.snapshot()).await?;
        Ok((
            StatusCode::OK,
            json!({
                "schema": FACTIONS_SCHEMA,
                "changed": true,
                "sequence": snapshot.sequence.to_string(),
                "factions": snapshot.factions.iter().map(faction_json).collect::<Vec<_>>(),
                "relations": snapshot.relations,
            }),
        ))
    }
    .await;
    respond(reply)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct CreateBody {
    request_id: String,
    founder: String,
    #[serde(flatten)]
    fields: FactionFieldsLoose,
}

/// `FactionFields` without `deny_unknown_fields`, for use under `flatten`
/// (serde does not support both); the outer struct denies unknown fields.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct FactionFieldsLoose {
    tag: String,
    name: String,
    #[serde(default)]
    description: String,
    #[serde(default)]
    private_info: String,
    #[serde(default)]
    open_join: bool,
}

impl From<FactionFieldsLoose> for FactionFields {
    fn from(fields: FactionFieldsLoose) -> Self {
        Self {
            tag: fields.tag,
            name: fields.name,
            description: fields.description,
            private_info: fields.private_info,
            open_join: fields.open_join,
        }
    }
}

async fn notify_after<T>(shared: &Shared, result: &std::result::Result<T, (StatusCode, Value)>) {
    if result.is_ok() {
        shared.changed.notify_waiters();
    }
}

async fn create_faction(
    State(shared): State<Arc<Shared>>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let reply = async {
        let actor = actor(&shared, &headers)?;
        let body: CreateBody = parse(&body)?;
        let fields: FactionFields = body.fields.into();
        let result = with_store(&shared, move |store| {
            store.create_faction(&body.request_id, &fields, &body.founder, &actor, now_ms())
        })
        .await;
        notify_after(&shared, &result).await;
        let created = result?;
        Ok((
            if created.replay {
                StatusCode::OK
            } else {
                StatusCode::CREATED
            },
            json!({"schema": FACTIONS_SCHEMA, "faction": faction_json(&created.faction), "replay": created.replay}),
        ))
    }
    .await;
    respond(reply)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct UpdateBody {
    expected_revision: String,
    #[serde(flatten)]
    fields: FactionFieldsLoose,
}

async fn update_faction(
    State(shared): State<Arc<Shared>>,
    headers: HeaderMap,
    UrlPath(id): UrlPath<String>,
    body: Bytes,
) -> Response {
    let reply = async {
        let actor = actor(&shared, &headers)?;
        let id = faction_id(&id)?;
        let body: UpdateBody = parse(&body)?;
        let expected = revision(&body.expected_revision)?;
        let fields: FactionFields = body.fields.into();
        let result = with_store(&shared, move |store| {
            store.update_faction(id, expected, &fields, &actor, now_ms())
        })
        .await;
        notify_after(&shared, &result).await;
        Ok((
            StatusCode::OK,
            json!({"schema": FACTIONS_SCHEMA, "faction": faction_json(&result?)}),
        ))
    }
    .await;
    respond(reply)
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ExpectQuery {
    expected_revision: String,
}

async fn delete_faction(
    State(shared): State<Arc<Shared>>,
    headers: HeaderMap,
    UrlPath(id): UrlPath<String>,
    Query(query): Query<ExpectQuery>,
) -> Response {
    let reply = async {
        let actor = actor(&shared, &headers)?;
        let id = faction_id(&id)?;
        let expected = revision(&query.expected_revision)?;
        let result = with_store(&shared, move |store| {
            store.delete_faction(id, expected, &actor, now_ms())
        })
        .await;
        notify_after(&shared, &result).await;
        result?;
        Ok((
            StatusCode::OK,
            json!({"schema": FACTIONS_SCHEMA, "deleted": id}),
        ))
    }
    .await;
    respond(reply)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct MemberBody {
    rank: String,
    expected_revision: String,
}

async fn put_member(
    State(shared): State<Arc<Shared>>,
    headers: HeaderMap,
    UrlPath((id, steam)): UrlPath<(String, String)>,
    body: Bytes,
) -> Response {
    let reply = async {
        let actor = actor(&shared, &headers)?;
        let id = faction_id(&id)?;
        let steam = steam_path(&steam)?;
        let body: MemberBody = parse(&body)?;
        let rank = Rank::parse(&body.rank)
            .ok_or_else(|| coded(StatusCode::BAD_REQUEST, "invalid-rank"))?;
        let expected = revision(&body.expected_revision)?;
        let result = with_store(&shared, move |store| {
            store.put_member(id, &steam, rank, expected, &actor, now_ms())
        })
        .await;
        notify_after(&shared, &result).await;
        Ok((
            StatusCode::OK,
            json!({"schema": FACTIONS_SCHEMA, "faction": faction_json(&result?)}),
        ))
    }
    .await;
    respond(reply)
}

async fn remove_member(
    State(shared): State<Arc<Shared>>,
    headers: HeaderMap,
    UrlPath((id, steam)): UrlPath<(String, String)>,
    Query(query): Query<ExpectQuery>,
) -> Response {
    let reply = async {
        let actor = actor(&shared, &headers)?;
        let id = faction_id(&id)?;
        let steam = steam_path(&steam)?;
        let expected = revision(&query.expected_revision)?;
        let result = with_store(&shared, move |store| {
            store.remove_member(id, &steam, expected, &actor, now_ms())
        })
        .await;
        notify_after(&shared, &result).await;
        Ok((
            StatusCode::OK,
            json!({"schema": FACTIONS_SCHEMA, "faction": result?.as_ref().map(faction_json)}),
        ))
    }
    .await;
    respond(reply)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RelationBody {
    state: String,
}

async fn set_relation(
    State(shared): State<Arc<Shared>>,
    headers: HeaderMap,
    UrlPath((a, b)): UrlPath<(String, String)>,
    body: Bytes,
) -> Response {
    let reply = async {
        let actor = actor(&shared, &headers)?;
        let (a, b) = (faction_id(&a)?, faction_id(&b)?);
        let body: RelationBody = parse(&body)?;
        let state = Relation::parse(&body.state)
            .ok_or_else(|| coded(StatusCode::BAD_REQUEST, "invalid-relation"))?;
        let result = with_store(&shared, move |store| {
            store.set_relation(a, b, state, &actor, now_ms())
        })
        .await;
        if matches!(result, Ok(true)) {
            shared.changed.notify_waiters();
        }
        Ok((
            StatusCode::OK,
            json!({"schema": FACTIONS_SCHEMA, "changed": result?}),
        ))
    }
    .await;
    respond(reply)
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Lab(std::path::PathBuf);

    impl Lab {
        fn new(name: &str) -> Self {
            let root = std::env::temp_dir().join(format!(
                "heimdall-registry-{name}-{}-{}",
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

    fn record(name: &str) -> IdentityRecord {
        IdentityRecord {
            display_name: name.into(),
            model: "Default_Astronaut".into(),
            color_mask_hsv: Some([0.5, -0.2, 0.1]),
            reputation: BTreeMap::from([("SPRT".to_string(), -500)]),
            block_limits: BTreeMap::from([("Turrets".to_string(), 4)]),
            pcu: Some(1200),
        }
    }

    fn fields(tag: &str, name: &str) -> FactionFields {
        FactionFields {
            tag: tag.into(),
            name: name.into(),
            description: "d".into(),
            private_info: String::new(),
            open_join: false,
        }
    }

    const A: &str = "76561198000000001";
    const B: &str = "76561198000000002";
    const C: &str = "76561198000000003";

    #[test]
    fn full_tables_refuse_new_rows_but_existing_rows_still_change() {
        let lab = Lab::new("limits");
        let mut store = RegistryStore::open(&lab.0).unwrap();
        store.set_limits(Limits {
            identities: 2,
            factions: 1,
            members: 2,
            relations: 0,
            log_rows: 3,
        });
        store
            .put_identity(A, &record("a"), None, "operator", 1)
            .unwrap();
        store
            .put_identity(B, &record("b"), None, "operator", 2)
            .unwrap();
        assert!(matches!(
            store.put_identity(C, &record("c"), None, "operator", 3),
            Err(RegistryError::Full)
        ));
        // An existing identity still updates.
        assert_eq!(
            store
                .put_identity(A, &record("a2"), None, "operator", 4)
                .unwrap(),
            (2, true)
        );
        let created = store
            .create_faction(
                "0000000000000000000000000000a001",
                &fields("ONE", "One"),
                A,
                "operator",
                5,
            )
            .unwrap();
        assert!(matches!(
            store.create_faction(
                "0000000000000000000000000000a002",
                &fields("TWO", "Two"),
                B,
                "operator",
                6
            ),
            Err(RegistryError::Full)
        ));
        let id = created.faction.id;
        let faction = store
            .put_member(id, B, Rank::Member, created.faction.revision, "operator", 7)
            .unwrap();
        assert!(matches!(
            store.put_member(id, C, Rank::Member, faction.revision, "operator", 8),
            Err(RegistryError::Full)
        ));
        // The log kept only its newest rows, and the change sequence holds.
        let rows: i64 = store
            .connection
            .query_row("SELECT count(*) FROM registry_log", [], |row| row.get(0))
            .unwrap();
        assert!(rows <= 5, "log rows {rows}");
        assert!(store.sequence().unwrap() > 0);
        assert_eq!(
            registry_error(RegistryError::Full).1["error"],
            "registry-full"
        );
    }

    #[test]
    fn identities_are_versioned_and_identical_writes_change_nothing() {
        let lab = Lab::new("identity");
        let mut store = RegistryStore::open(&lab.0).unwrap();
        assert_eq!(store.identity(A).unwrap(), None);
        assert_eq!(
            store
                .put_identity(A, &record("Ann"), Some(0), "node:alpha", 1)
                .unwrap(),
            (1, true)
        );
        assert_eq!(
            store
                .put_identity(A, &record("Ann"), None, "node:beta", 2)
                .unwrap(),
            (1, false)
        );
        assert!(matches!(
            store.put_identity(A, &record("Ann 2"), Some(0), "node:beta", 3),
            Err(RegistryError::StaleRevision { current: 1 })
        ));
        assert_eq!(
            store
                .put_identity(A, &record("Ann 2"), Some(1), "node:beta", 3)
                .unwrap(),
            (2, true)
        );
        let stored = store.identity(A).unwrap().unwrap();
        assert_eq!(stored.record, record("Ann 2"));
        assert_eq!(stored.updated_by, "node:beta");
        let mut bad = record("");
        assert!(matches!(
            store.put_identity(A, &bad, None, "operator", 4),
            Err(RegistryError::Invalid)
        ));
        bad = record("x");
        bad.color_mask_hsv = Some([f32::NAN, 0.0, 0.0]);
        assert!(matches!(
            store.put_identity(A, &bad, None, "operator", 4),
            Err(RegistryError::Invalid)
        ));
        assert!(matches!(
            store.put_identity("0", &record("x"), None, "operator", 4),
            Err(RegistryError::Invalid)
        ));
        // Identity writes do not move the faction sequence.
        assert_eq!(store.sequence().unwrap(), 0);
    }

    #[test]
    fn faction_lifecycle_with_members_ranks_and_relations() {
        let lab = Lab::new("faction");
        let mut store = RegistryStore::open(&lab.0).unwrap();
        let request = format!("{:032x}", 1);
        let created = store
            .create_faction(&request, &fields("HRM", "Heimdall"), A, "node:alpha", 10)
            .unwrap();
        assert!(!created.replay);
        let id = created.faction.id;
        assert_eq!(created.faction.revision, 1);
        assert_eq!(created.faction.members[0].rank, Rank::Founder);
        // Replay returns the same faction; a different body conflicts.
        let replay = store
            .create_faction(&request, &fields("HRM", "Heimdall"), A, "node:alpha", 11)
            .unwrap();
        assert!(replay.replay);
        assert_eq!(replay.faction.id, id);
        assert!(matches!(
            store.create_faction(&request, &fields("HRX", "Heimdall"), A, "node:alpha", 11),
            Err(RegistryError::RequestConflict)
        ));
        // Tag and name are unique; a member can't found a second faction.
        let other = format!("{:032x}", 2);
        assert!(matches!(
            store.create_faction(&other, &fields("HRM", "Other"), B, "node:beta", 12),
            Err(RegistryError::TagTaken)
        ));
        assert!(matches!(
            store.create_faction(&other, &fields("OTH", "Heimdall"), B, "node:beta", 12),
            Err(RegistryError::NameTaken)
        ));
        assert!(matches!(
            store.create_faction(&other, &fields("OTH", "Other"), A, "node:beta", 12),
            Err(RegistryError::MemberOfOtherFaction)
        ));

        let joined = store
            .put_member(id, B, Rank::Member, 1, "node:beta", 13)
            .unwrap();
        assert_eq!(joined.revision, 2);
        // The same change twice is a no-op at the new revision.
        assert_eq!(
            store
                .put_member(id, B, Rank::Member, 2, "node:beta", 14)
                .unwrap()
                .revision,
            2
        );
        // A concurrent writer at the old revision loses (the Controller wins).
        assert!(matches!(
            store.put_member(id, C, Rank::Member, 1, "node:alpha", 14),
            Err(RegistryError::StaleRevision { current: 2 })
        ));
        assert!(matches!(
            store.put_member(id, B, Rank::Founder, 2, "node:beta", 15),
            Err(RegistryError::FounderExists)
        ));
        assert!(matches!(
            store.put_member(id, A, Rank::Leader, 2, "node:beta", 15),
            Err(RegistryError::FounderRequired)
        ));
        let promoted = store
            .put_member(id, B, Rank::Leader, 2, "node:beta", 16)
            .unwrap();
        assert_eq!(promoted.revision, 3);

        let other_faction = store
            .create_faction(&other, &fields("OTH", "Other"), C, "node:beta", 17)
            .unwrap()
            .faction;
        assert!(matches!(
            store.put_member(other_faction.id, B, Rank::Member, 1, "node:beta", 18),
            Err(RegistryError::MemberOfOtherFaction)
        ));
        assert!(
            store
                .set_relation(other_faction.id, id, Relation::War, "operator", 19)
                .unwrap()
        );
        assert!(
            !store
                .set_relation(id, other_faction.id, Relation::War, "operator", 20)
                .unwrap()
        );
        assert!(matches!(
            store.set_relation(id, id, Relation::War, "operator", 20),
            Err(RegistryError::Invalid)
        ));

        let updated = store
            .update_faction(id, 3, &fields("HRM", "Heimdall Prime"), "operator", 21)
            .unwrap();
        assert_eq!(updated.revision, 4);
        assert!(matches!(
            store.update_faction(id, 3, &fields("HRM", "Again"), "operator", 22),
            Err(RegistryError::StaleRevision { current: 4 })
        ));

        let snapshot = store.snapshot().unwrap();
        assert_eq!(snapshot.factions.len(), 2);
        assert_eq!(snapshot.relations.len(), 1);
        assert_eq!(snapshot.relations[0].state, Relation::War);
        let before = snapshot.sequence;

        // The founder can leave only last; leaving last removes the faction
        // and its relations.
        assert!(matches!(
            store.remove_member(id, A, 4, "node:alpha", 23),
            Err(RegistryError::FounderRequired)
        ));
        let left = store
            .remove_member(id, B, 4, "node:beta", 24)
            .unwrap()
            .unwrap();
        assert_eq!(left.members.len(), 1);
        assert!(
            store
                .remove_member(id, A, 5, "node:alpha", 25)
                .unwrap()
                .is_none()
        );
        let snapshot = store.snapshot().unwrap();
        assert_eq!(snapshot.factions.len(), 1);
        assert!(snapshot.relations.is_empty());
        assert!(snapshot.sequence > before);
        // A freed founder can found again.
        store
            .create_faction(
                &format!("{:032x}", 3),
                &fields("NEW", "New"),
                A,
                "node:alpha",
                26,
            )
            .unwrap();
        store
            .delete_faction(other_faction.id, 1, "operator", 27)
            .unwrap();
        assert!(store.faction(other_faction.id).unwrap().is_none());
    }

    #[test]
    fn registry_survives_reopen() {
        let lab = Lab::new("reopen");
        let id = {
            let mut store = RegistryStore::open(&lab.0).unwrap();
            store
                .put_identity(A, &record("Ann"), None, "node:alpha", 1)
                .unwrap();
            store
                .create_faction(
                    &format!("{:032x}", 1),
                    &fields("HRM", "Heimdall"),
                    A,
                    "node:alpha",
                    2,
                )
                .unwrap()
                .faction
                .id
        };
        crate::AuthorityStore::open(
            &lab.0,
            heimdall_authority::ClusterId(std::num::NonZeroU128::new(1).unwrap()),
        )
        .unwrap();
        let store = RegistryStore::open(&lab.0).unwrap();
        assert_eq!(store.identity(A).unwrap().unwrap().revision, 1);
        assert_eq!(store.faction(id).unwrap().unwrap().tag, "HRM");
    }

    #[test]
    fn identity_bodies_reject_unknown_fields() {
        assert!(
            serde_json::from_str::<IdentityBody>(
                r#"{"schema":"heimdall.identity.v1","record":{"displayName":"A"}}"#
            )
            .is_ok()
        );
        assert!(
            serde_json::from_str::<IdentityBody>(
                r#"{"schema":"heimdall.identity.v1","record":{"displayName":"A","steam":"1"}}"#
            )
            .is_err()
        );
        assert!(
            serde_json::from_str::<CreateBody>(
                r#"{"requestId":"x","founder":"1","tag":"T","name":"N","extra":1}"#
            )
            .is_err()
        );
    }
}
