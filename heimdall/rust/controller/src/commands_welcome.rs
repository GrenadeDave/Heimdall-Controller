//! L5-18 (0.2.0, POST-RELEASE §0b): the player panel's Welcome page and
//! first-join tutorial, Controller side.
//!
//! One row per player for the whole cluster, in its own `welcome.db` beside
//! `authority.db` (so the authority schema chain is untouched):
//!
//! - **First join.** A node reports every join (`POST /v1/welcome/join`) with
//!   a fresh 32-hex `joinId`. The first report for a Steam ID anywhere in the
//!   cluster creates the row and answers `firstJoin: true`. A retry with the
//!   same `joinId` answers the same, so a lost reply never costs the player
//!   their welcome; any other `joinId` answers `firstJoin: false`.
//! - **Tutorial.** `new` until the player finishes the tour (`done`) or picks
//!   "Don't show again" (`never`); `new` again replays it from the start.
//!
//! The owner's switch (first join, every join or off) is the `join` setting's
//! `welcome` key (`commands_settings.rs`); the text is the MOTD.

use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use serde_json::{Value, json};
use std::path::Path;
use std::time::Duration;

pub const SCHEMA: &str = "heimdall.welcome.v1";
/// `HRWL`: a welcome database, never confused with `authority.db` (`HRMN`).
pub const APPLICATION_ID: i32 = 0x4852_574C;
pub const SCHEMA_VERSION: i32 = 1;
/// The file beside the authority database.
pub const FILE_NAME: &str = "welcome.db";
/// Tutorial states.
pub const TUTORIAL_STATES: [&str; 3] = ["new", "done", "never"];
/// L9-13 #16: at most this many rows. A new player past the cap pushes out
/// the one seen longest ago (who then gets the Welcome page once more).
pub const MAX_PLAYERS: i64 = 200_000;
/// L9-13 #16: a player unseen for this long is forgotten when a new one arrives.
pub const STALE_AFTER_MS: i64 = 400 * 24 * 60 * 60 * 1000;

/// Kept outside the v1 migration so files made before it get it too.
const INDEXES: &str =
    "CREATE INDEX IF NOT EXISTS welcome_players_last_seen ON welcome_players (last_seen_unix_ms);";

const MIGRATION_V1: &str = "
CREATE TABLE IF NOT EXISTS welcome_players (
    steam_id TEXT PRIMARY KEY CHECK (length(steam_id) BETWEEN 1 AND 20),
    first_seen_unix_ms INTEGER NOT NULL,
    first_node TEXT NOT NULL CHECK (length(first_node) <= 64),
    first_join_id TEXT NOT NULL,
    last_join_id TEXT NOT NULL,
    last_seen_unix_ms INTEGER NOT NULL,
    last_node TEXT NOT NULL CHECK (length(last_node) <= 64),
    joins INTEGER NOT NULL CHECK (joins >= 0),
    tutorial TEXT NOT NULL CHECK (tutorial IN ('new', 'done', 'never')),
    tutorial_unix_ms INTEGER
);
";

#[derive(Debug)]
pub enum WelcomeError {
    Sql(rusqlite::Error),
    NotWelcomeDatabase {
        application_id: i32,
        version: i32,
    },
    UnknownPlayer,
    /// L9-13 #15: a node asked about a player whose last join it didn't report.
    NotYourPlayer,
}

impl From<rusqlite::Error> for WelcomeError {
    fn from(error: rusqlite::Error) -> Self {
        WelcomeError::Sql(error)
    }
}

pub type Result<T> = std::result::Result<T, WelcomeError>;

/// A Steam ID as the routes accept it: 1 to 20 digits, not zero, and no
/// leading zero (so `007` and `7` can't be two rows).
pub fn valid_steam_id(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 20
        && !value.starts_with('0')
        && value.bytes().all(|byte| byte.is_ascii_digit())
        && value.parse::<u64>().map(|id| id != 0).unwrap_or(false)
}

pub fn valid_tutorial(value: &str) -> bool {
    TUTORIAL_STATES.contains(&value)
}

/// One player's row.
#[derive(Clone, Debug, PartialEq)]
pub struct Player {
    pub steam_id: String,
    pub first_seen_unix_ms: i64,
    pub first_node: String,
    pub last_seen_unix_ms: i64,
    pub last_node: String,
    pub joins: i64,
    pub tutorial: String,
    pub tutorial_unix_ms: Option<i64>,
}

impl Player {
    pub fn to_json(&self) -> Value {
        json!({
            "steamId": self.steam_id,
            "firstSeenUnixMs": self.first_seen_unix_ms,
            "firstNode": self.first_node,
            "lastSeenUnixMs": self.last_seen_unix_ms,
            "lastNode": self.last_node,
            "joins": self.joins,
            "tutorial": self.tutorial,
            "tutorialUnixMs": self.tutorial_unix_ms,
        })
    }
}

/// What a join report answers.
#[derive(Clone, Debug, PartialEq)]
pub struct Joined {
    pub first_join: bool,
    pub player: Player,
}

impl Joined {
    pub fn to_json(&self) -> Value {
        let mut value = self.player.to_json();
        value["schema"] = json!(SCHEMA);
        value["firstJoin"] = json!(self.first_join);
        value
    }
}

pub struct WelcomeStore {
    connection: Connection,
    max_players: i64,
}

/// Who asks. A node may read or change only players whose last join it
/// reported (L9-13 #15); the operator may touch any row.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Asker<'a> {
    Node(&'a str),
    Operator,
}

fn check_asker(player: &Player, asker: Asker<'_>) -> Result<()> {
    match asker {
        Asker::Node(node) if player.last_node != node => Err(WelcomeError::NotYourPlayer),
        _ => Ok(()),
    }
}

const COLUMNS: &str = "steam_id, first_seen_unix_ms, first_node, last_seen_unix_ms, last_node, joins, tutorial, tutorial_unix_ms";

fn player_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<Player> {
    Ok(Player {
        steam_id: row.get(0)?,
        first_seen_unix_ms: row.get(1)?,
        first_node: row.get(2)?,
        last_seen_unix_ms: row.get(3)?,
        last_node: row.get(4)?,
        joins: row.get(5)?,
        tutorial: row.get(6)?,
        tutorial_unix_ms: row.get(7)?,
    })
}

fn load(connection: &Connection, steam_id: &str) -> Result<Option<Player>> {
    Ok(connection
        .query_row(
            &format!("SELECT {COLUMNS} FROM welcome_players WHERE steam_id = ?1"),
            params![steam_id],
            player_row,
        )
        .optional()?)
}

/// L9-13 #16: before a new row, forget players unseen for
/// [`STALE_AFTER_MS`], then, if still at the cap, the ones seen longest ago.
fn make_room(connection: &Connection, max_players: i64, now: i64) -> Result<()> {
    connection.execute(
        "DELETE FROM welcome_players WHERE last_seen_unix_ms < ?1",
        params![now.saturating_sub(STALE_AFTER_MS)],
    )?;
    let count: i64 =
        connection.query_row("SELECT count(*) FROM welcome_players", [], |row| row.get(0))?;
    if count >= max_players {
        connection.execute(
            "DELETE FROM welcome_players WHERE steam_id IN (
                 SELECT steam_id FROM welcome_players ORDER BY last_seen_unix_ms, steam_id LIMIT ?1)",
            params![count - max_players + 1],
        )?;
    }
    Ok(())
}

impl WelcomeStore {
    /// Open or create `welcome.db`. A file that is some other database (or a
    /// newer welcome schema) is refused, never changed.
    pub fn open(path: &Path) -> Result<WelcomeStore> {
        let mut connection = Connection::open(path)?;
        connection.busy_timeout(Duration::from_secs(2))?;
        connection.pragma_update(None, "trusted_schema", false)?;
        connection.pragma_update(None, "journal_mode", "WAL")?;
        connection.pragma_update(None, "synchronous", "FULL")?;
        let transaction = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let application_id: i32 =
            transaction.pragma_query_value(None, "application_id", |row| row.get(0))?;
        let version: i32 =
            transaction.pragma_query_value(None, "user_version", |row| row.get(0))?;
        let empty: i64 = transaction.query_row(
            "SELECT count(*) FROM sqlite_master WHERE type = 'table'",
            [],
            |row| row.get(0),
        )?;
        if application_id == 0 && version == 0 && empty == 0 {
            transaction.pragma_update(None, "application_id", APPLICATION_ID)?;
            transaction.execute_batch(MIGRATION_V1)?;
            transaction.pragma_update(None, "user_version", SCHEMA_VERSION)?;
        } else if application_id != APPLICATION_ID || version != SCHEMA_VERSION {
            return Err(WelcomeError::NotWelcomeDatabase {
                application_id,
                version,
            });
        }
        transaction.execute_batch(INDEXES)?;
        transaction.commit()?;
        Ok(WelcomeStore {
            connection,
            max_players: MAX_PLAYERS,
        })
    }

    /// Tests: a small cap.
    #[cfg(test)]
    fn with_max_players(mut self, max_players: i64) -> WelcomeStore {
        self.max_players = max_players;
        self
    }

    /// One player's row, if `asker` may see it.
    pub fn player(&self, steam_id: &str, asker: Asker<'_>) -> Result<Option<Player>> {
        match load(&self.connection, steam_id)? {
            Some(player) => {
                check_asker(&player, asker)?;
                Ok(Some(player))
            }
            None => Ok(None),
        }
    }

    /// A node reports a join. The caller validated every field.
    pub fn join(&mut self, steam_id: &str, node: &str, join_id: &str, now: i64) -> Result<Joined> {
        let transaction = self
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let ids: Option<(String, String)> = transaction
            .query_row(
                "SELECT first_join_id, last_join_id FROM welcome_players WHERE steam_id = ?1",
                params![steam_id],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()?;
        let first_join = match ids {
            None => {
                make_room(&transaction, self.max_players, now)?;
                transaction.execute(
                    "INSERT INTO welcome_players (steam_id, first_seen_unix_ms, first_node, first_join_id,
                         last_join_id, last_seen_unix_ms, last_node, joins, tutorial, tutorial_unix_ms)
                     VALUES (?1, ?2, ?3, ?4, ?4, ?2, ?3, 1, 'new', NULL)",
                    params![steam_id, now, node, join_id],
                )?;
                true
            }
            // The same report again (a lost reply): the same answer, nothing counted twice.
            Some((first, _)) if first == join_id => true,
            Some((_, last)) if last == join_id => false,
            Some(_) => {
                transaction.execute(
                    "UPDATE welcome_players SET last_join_id = ?2, last_seen_unix_ms = ?3, last_node = ?4,
                         joins = joins + 1 WHERE steam_id = ?1",
                    params![steam_id, join_id, now, node],
                )?;
                false
            }
        };
        let player = load(&transaction, steam_id)?.ok_or(WelcomeError::UnknownPlayer)?;
        transaction.commit()?;
        Ok(Joined { first_join, player })
    }

    /// Set the tutorial flag of a player who has joined. A node may set it
    /// only for a player whose last join it reported (L9-13 #15), so no
    /// node can make rows or change flags for anyone else.
    pub fn set_tutorial(
        &mut self,
        steam_id: &str,
        state: &str,
        asker: Asker<'_>,
        now: i64,
    ) -> Result<Player> {
        let transaction = self
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let player = load(&transaction, steam_id)?.ok_or(WelcomeError::UnknownPlayer)?;
        check_asker(&player, asker)?;
        transaction.execute(
            "UPDATE welcome_players SET tutorial = ?2, tutorial_unix_ms = ?3 WHERE steam_id = ?1",
            params![steam_id, state, now],
        )?;
        let player = load(&transaction, steam_id)?.ok_or(WelcomeError::UnknownPlayer)?;
        transaction.commit()?;
        Ok(player)
    }

    /// The operator forgets a player: their next join is a first join again.
    pub fn forget(&mut self, steam_id: &str) -> Result<bool> {
        Ok(self.connection.execute(
            "DELETE FROM welcome_players WHERE steam_id = ?1",
            params![steam_id],
        )? > 0)
    }

    /// How many players the cluster has seen.
    pub fn count(&self) -> Result<i64> {
        Ok(self
            .connection
            .query_row("SELECT count(*) FROM welcome_players", [], |row| row.get(0))?)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Scratch(std::path::PathBuf);
    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn scratch(label: &str) -> (Scratch, std::path::PathBuf) {
        let directory = std::env::temp_dir().join(format!(
            "heimdall-welcome-{label}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&directory).unwrap();
        let path = directory.join(FILE_NAME);
        (Scratch(directory), path)
    }

    const A: &str = "0123456789abcdef0123456789abcdef";
    const B: &str = "fedcba9876543210fedcba9876543210";
    const C: &str = "00000000000000000000000000000001";

    #[test]
    fn the_first_join_is_once_per_cluster_and_a_retry_keeps_it() {
        let (_scratch, path) = scratch("first");
        let mut store = WelcomeStore::open(&path).unwrap();
        let first = store.join("76561198000000001", "alpha", A, 10).unwrap();
        assert!(first.first_join);
        assert_eq!(first.player.joins, 1);
        assert_eq!(first.player.tutorial, "new");
        // A lost reply: the same joinId answers the same and counts nothing.
        let again = store.join("76561198000000001", "alpha", A, 11).unwrap();
        assert!(again.first_join);
        assert_eq!(again.player.joins, 1);
        // Another server in the cluster: not a first join.
        let beta = store.join("76561198000000001", "beta", B, 20).unwrap();
        assert!(!beta.first_join);
        assert_eq!(beta.player.joins, 2);
        assert_eq!(beta.player.first_node, "alpha");
        assert_eq!(beta.player.last_node, "beta");
        let replay = store.join("76561198000000001", "beta", B, 21).unwrap();
        assert!(!replay.first_join);
        assert_eq!(replay.player.joins, 2);
        // Survives a reopen.
        drop(store);
        let mut store = WelcomeStore::open(&path).unwrap();
        assert!(
            !store
                .join("76561198000000001", "alpha", C, 30)
                .unwrap()
                .first_join
        );
        assert!(
            store
                .join("76561198000000002", "beta", C, 30)
                .unwrap()
                .first_join
        );
        assert_eq!(store.count().unwrap(), 2);
    }

    #[test]
    fn tutorial_flags_are_kept_and_forget_starts_over() {
        let (_scratch, path) = scratch("tutorial");
        let mut store = WelcomeStore::open(&path).unwrap();
        // L9-13 #15: no flag, and no row, before a join.
        assert!(matches!(
            store.set_tutorial("7", "never", Asker::Node("alpha"), 5),
            Err(WelcomeError::UnknownPlayer)
        ));
        assert!(matches!(
            store.set_tutorial("7", "never", Asker::Operator, 5),
            Err(WelcomeError::UnknownPlayer)
        ));
        assert_eq!(store.count().unwrap(), 0);
        let joined = store.join("7", "alpha", A, 6).unwrap();
        assert!(joined.first_join);
        let never = store
            .set_tutorial("7", "never", Asker::Node("alpha"), 7)
            .unwrap();
        assert_eq!(never.tutorial, "never");
        // Another node can neither change nor read alpha's player.
        assert!(matches!(
            store.set_tutorial("7", "new", Asker::Node("beta"), 8),
            Err(WelcomeError::NotYourPlayer)
        ));
        assert!(matches!(
            store.player("7", Asker::Node("beta")),
            Err(WelcomeError::NotYourPlayer)
        ));
        // Once the player joins beta, beta may, and alpha may not.
        store.join("7", "beta", B, 9).unwrap();
        let done = store
            .set_tutorial("7", "done", Asker::Node("beta"), 10)
            .unwrap();
        assert_eq!(
            (done.tutorial.as_str(), done.tutorial_unix_ms),
            ("done", Some(10))
        );
        assert!(matches!(
            store.set_tutorial("7", "new", Asker::Node("alpha"), 11),
            Err(WelcomeError::NotYourPlayer)
        ));
        // The operator may do either.
        assert!(store.player("7", Asker::Operator).unwrap().is_some());
        store.set_tutorial("7", "new", Asker::Operator, 12).unwrap();
        assert!(store.forget("7").unwrap());
        assert!(!store.forget("7").unwrap());
        assert!(store.player("7", Asker::Operator).unwrap().is_none());
        assert!(store.join("7", "alpha", C, 13).unwrap().first_join);
    }

    #[test]
    fn rows_are_capped_and_stale_players_are_forgotten() {
        let (_scratch, path) = scratch("cap");
        let mut store = WelcomeStore::open(&path).unwrap().with_max_players(3);
        let day = 24 * 60 * 60 * 1000;
        store.join("1", "alpha", A, 0).unwrap();
        store.join("2", "alpha", A, 10 * day).unwrap();
        store.join("3", "alpha", A, 20 * day).unwrap();
        // "1" comes back: seen again, so not the oldest any more.
        store.join("1", "alpha", B, 30 * day).unwrap();
        // A fourth player pushes out the one seen longest ago ("2").
        assert!(store.join("4", "alpha", A, 40 * day).unwrap().first_join);
        assert_eq!(store.count().unwrap(), 3);
        assert!(store.player("2", Asker::Operator).unwrap().is_none());
        assert!(store.player("1", Asker::Operator).unwrap().is_some());
        // Long after: a new player forgets everyone unseen for 400 days.
        let later = 40 * day + STALE_AFTER_MS + 1;
        assert!(store.join("5", "alpha", A, later).unwrap().first_join);
        assert_eq!(store.count().unwrap(), 1);
        // Reopening keeps working (the index is made if missing).
        drop(store);
        assert_eq!(WelcomeStore::open(&path).unwrap().count().unwrap(), 1);
    }

    #[test]
    fn another_database_is_refused_and_inputs_are_checked() {
        let (_scratch, path) = scratch("foreign");
        let connection = Connection::open(&path).unwrap();
        connection
            .execute_batch("CREATE TABLE t (x INTEGER)")
            .unwrap();
        drop(connection);
        assert!(matches!(
            WelcomeStore::open(&path),
            Err(WelcomeError::NotWelcomeDatabase { .. })
        ));
        assert!(valid_steam_id("76561198000000001"));
        assert!(!valid_steam_id("0"));
        assert!(!valid_steam_id("007"));
        assert!(!valid_steam_id(""));
        assert!(!valid_steam_id("123456789012345678901"));
        assert!(!valid_steam_id("12a"));
        assert!(!valid_steam_id("99999999999999999999"));
        assert!(valid_tutorial("done") && valid_tutorial("never") && valid_tutorial("new"));
        assert!(!valid_tutorial("skip"));
    }
}
