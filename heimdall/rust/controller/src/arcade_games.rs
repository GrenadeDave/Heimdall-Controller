//! L8 A2: the first games on the arcade ledger (heimdall/docs/ARCADE-DESIGN.md
//! §2.4, §3, §4, §5, §10 A2). Play tokens only, never real money.
//!
//! - **Catalogue and approval.** Blackjack, Klang Chess and Snake. Every game
//!   ships with `approved = false` and is closed until the owner approves it
//!   (`PUT /v1/arcade/games/{game}`); `where` limits it to home servers, the
//!   lobby or both.
//! - **Rounds** (§2.4, §3): a stake moves into the round's own account
//!   `round:<id>` (`bet.stake`), free tokens first, and leaves by
//!   `bet.settle` (pro-rata split, rounding toward free tokens) or
//!   `bet.refund`. The house is the mint. A chess wager is a pot of bought
//!   tokens from both players; the winner takes it.
//! - **Random numbers** (§4.1): each round's seed is
//!   `HMAC-SHA256(day secret, round id)`. The commit `SHA-256(seed)` is shown
//!   before play, the seed after it, and the day's secret the next day.
//! - **Player limits** (§5): a daily loss limit (lowered at once, raised after
//!   24 h) and self-exclusion for 1, 7 or 30 days or for good. Both apply to
//!   games with a stake; free games stay open.
//! - **Blackjack**: one hand at a time per player, rebuilt from (seed,
//!   actions). A hand left alone stands at its turn clock and settles.
//! - **Chess**: against the AI (free; Easy is the owner's AI, Medium and Hard
//!   search) or another player (free, or a wager in bought tokens). Turn
//!   clock 60 s; two missed clocks forfeit. Elo K = 32 from 1200 for games
//!   between players.
//! - **Snake** (and A3's **Tower Drop** and **Uranium Rush**): the Controller
//!   issues a run (seed, rules version, tick limit); the node replays the
//!   client's input log with the shared simulation and reports its own score
//!   and any bot flags; the Controller checks the run is the player's,
//!   unfinished, and not faster than the wall clock allows. A flagged run
//!   counts on no board until the owner clears it (`arcade_boards`).
//! - A3's puzzles (**Tower of Hanoi**, **Mine Sweep**) live in `arcade_puzzles`,
//!   the weekly boards and prizes in `arcade_boards`.

use crate::arcade::{
    ArcadeError, ArcadeStore, MINT, Result, Settings, TxMeta, audit, balance, digest,
    load_settings, notice, player, post, remember, replayed, wallet_json,
};
use crate::arcade_blackjack as bj;
use crate::arcade_chess as chess;
use crate::arcade_replay;
use crate::arcade_rng;
use rusqlite::{Connection, OptionalExtension, Transaction, TransactionBehavior, params};
use serde_json::{Value, json};

pub const GAME_TABLES: &str = "
CREATE TABLE IF NOT EXISTS arcade_epoch_reveals (
    day INTEGER PRIMARY KEY,
    revealed_unix_ms INTEGER NOT NULL
);
CREATE TABLE IF NOT EXISTS arcade_epochs (
    day INTEGER PRIMARY KEY,
    secret BLOB NOT NULL,
    commit_sha256 TEXT NOT NULL
);
CREATE TABLE IF NOT EXISTS arcade_games (
    game TEXT PRIMARY KEY,
    approved INTEGER NOT NULL,
    where_allowed TEXT NOT NULL,
    min_bet INTEGER NOT NULL,
    max_bet INTEGER NOT NULL,
    turn_seconds INTEGER NOT NULL,
    updated_unix_ms INTEGER NOT NULL,
    updated_by TEXT NOT NULL
) WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS arcade_rounds (
    round TEXT PRIMARY KEY,
    game TEXT NOT NULL,
    steam TEXT NOT NULL,
    node TEXT NOT NULL,
    state TEXT NOT NULL,
    stake_bonus INTEGER NOT NULL,
    stake_cashable INTEGER NOT NULL,
    payout_bonus INTEGER NOT NULL DEFAULT 0,
    payout_cashable INTEGER NOT NULL DEFAULT 0,
    seed_day INTEGER NOT NULL,
    commit_sha256 TEXT NOT NULL,
    data TEXT NOT NULL,
    deadline_unix_ms INTEGER NOT NULL,
    created_unix_ms INTEGER NOT NULL,
    updated_unix_ms INTEGER NOT NULL
) WITHOUT ROWID;
CREATE INDEX IF NOT EXISTS arcade_rounds_open ON arcade_rounds (state, deadline_unix_ms);
CREATE INDEX IF NOT EXISTS arcade_rounds_steam ON arcade_rounds (steam, created_unix_ms);
CREATE TABLE IF NOT EXISTS arcade_limits (
    steam TEXT PRIMARY KEY,
    loss_limit INTEGER,
    pending_limit INTEGER,
    pending_clear INTEGER NOT NULL DEFAULT 0,
    pending_from_unix_ms INTEGER,
    excluded_until_unix_ms INTEGER,
    updated_unix_ms INTEGER NOT NULL
) WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS arcade_rooms (
    room TEXT PRIMARY KEY,
    game TEXT NOT NULL,
    node TEXT NOT NULL,
    white TEXT NOT NULL,
    black TEXT,
    ai_level TEXT,
    invited TEXT,
    stake INTEGER NOT NULL,
    state TEXT NOT NULL,
    data TEXT NOT NULL,
    plies INTEGER NOT NULL,
    deadline_unix_ms INTEGER NOT NULL,
    missed_white INTEGER NOT NULL DEFAULT 0,
    missed_black INTEGER NOT NULL DEFAULT 0,
    result TEXT,
    created_unix_ms INTEGER NOT NULL,
    updated_unix_ms INTEGER NOT NULL
) WITHOUT ROWID;
CREATE INDEX IF NOT EXISTS arcade_rooms_state ON arcade_rooms (state, deadline_unix_ms);
CREATE TABLE IF NOT EXISTS arcade_ratings (
    game TEXT NOT NULL,
    steam TEXT NOT NULL,
    elo INTEGER NOT NULL,
    games INTEGER NOT NULL,
    PRIMARY KEY (game, steam)
) WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS arcade_runs (
    run TEXT PRIMARY KEY,
    game TEXT NOT NULL,
    steam TEXT NOT NULL,
    node TEXT NOT NULL,
    seed TEXT NOT NULL,
    issued_unix_ms INTEGER NOT NULL,
    state TEXT NOT NULL,
    score INTEGER,
    ticks INTEGER,
    reason TEXT,
    finished_unix_ms INTEGER
) WITHOUT ROWID;
CREATE INDEX IF NOT EXISTS arcade_runs_best ON arcade_runs (game, state, score);
";

/// How a game takes tokens (design §5, fixed per game).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Wager {
    Bet,
    FreeOrPot,
    Free,
}

pub struct CatalogEntry {
    pub id: &'static str,
    pub title: &'static str,
    pub category: &'static str,
    pub players: &'static str,
    pub wager: Wager,
    pub turn_seconds: i64,
    pub min_bet: i64,
    pub max_bet: i64,
    /// Games the client plays and the node replays (§4.3): their runs.
    pub run: Option<RunRules>,
}

/// A replayed game's runs: the run id prefix, the shared simulation's rules
/// version and the most ticks a run may take (60 ticks a second).
#[derive(Clone, Copy, Debug)]
pub struct RunRules {
    pub prefix: &'static str,
    pub rules: &'static str,
    pub max_ticks: i64,
    /// Starts a player may make in an hour (L9-12 A4: a fresh seed is not free).
    pub starts_per_hour: i64,
}

pub const CATALOG: [CatalogEntry; 13] = [
    CatalogEntry {
        id: "blackjack",
        title: "Blackjack",
        category: "Casino",
        players: "1",
        wager: Wager::Bet,
        turn_seconds: 60,
        min_bet: 1,
        max_bet: 100,
        run: None,
    },
    CatalogEntry {
        id: "chess",
        title: "Klang Chess",
        category: "Board",
        players: "1-2",
        wager: Wager::FreeOrPot,
        turn_seconds: 60,
        min_bet: 1,
        max_bet: 1000,
        run: None,
    },
    CatalogEntry {
        id: "snake",
        title: "Snake",
        category: "Arcade",
        players: "1",
        wager: Wager::Free,
        turn_seconds: 0,
        min_bet: 0,
        max_bet: 0,
        run: Some(RunRules {
            prefix: "sn",
            rules: SNAKE_RULES,
            max_ticks: SNAKE_MAX_TICKS,
            starts_per_hour: 60,
        }),
    },
    // A3. "Stacker" is LAI Games' trade name (design §8.1 #15).
    CatalogEntry {
        id: "tower_drop",
        title: "Tower Drop",
        category: "Arcade",
        players: "1",
        wager: Wager::Free,
        turn_seconds: 0,
        min_bet: 0,
        max_bet: 0,
        run: Some(RunRules {
            prefix: "td",
            rules: "tower-drop/1",
            max_ticks: 36_000,
            starts_per_hour: 60,
        }),
    },
    CatalogEntry {
        id: "uranium_rush",
        title: "Uranium Rush",
        category: "Arcade",
        players: "1",
        wager: Wager::Free,
        turn_seconds: 0,
        min_bet: 0,
        max_bet: 0,
        run: Some(RunRules {
            prefix: "ur",
            rules: "uranium-rush/1",
            max_ticks: 3_600,
            starts_per_hour: 30,
        }),
    },
    CatalogEntry {
        id: "hanoi",
        title: "Tower of Hanoi",
        category: "Puzzle",
        players: "1",
        wager: Wager::Free,
        turn_seconds: 0,
        min_bet: 0,
        max_bet: 0,
        run: None,
    },
    CatalogEntry {
        id: "mines",
        title: "Mine Sweep",
        category: "Puzzle",
        players: "1",
        wager: Wager::Free,
        turn_seconds: 0,
        min_bet: 0,
        max_bet: 0,
        run: None,
    },
    // A4, part 1 (arcade_casino): closed until the owner approves them.
    CatalogEntry {
        id: "roulette",
        title: "Klang Roulette",
        category: "Casino",
        players: "1",
        wager: Wager::Bet,
        turn_seconds: 30,
        min_bet: 1,
        max_bet: 100,
        run: None,
    },
    CatalogEntry {
        id: "ore_reels",
        title: "Ore Reels",
        category: "Casino",
        players: "1",
        wager: Wager::Bet,
        turn_seconds: 30,
        min_bet: 1,
        max_bet: 100,
        run: None,
    },
    CatalogEntry {
        id: "hilo",
        title: "Hi-Lo",
        category: "Casino",
        players: "1",
        wager: Wager::Bet,
        turn_seconds: 60,
        min_bet: 1,
        max_bet: 100,
        run: None,
    },
    // A4, part 3 (arcade_holdem, arcade_tables): the min and max bet bound the buy-in.
    CatalogEntry {
        id: "holdem",
        title: "Texas Hold'em",
        category: "Casino",
        players: "2-8",
        wager: Wager::Bet,
        turn_seconds: 30,
        min_bet: 20,
        max_bet: 1000,
        run: None,
    },
    // A4: the owner's 10,000 at a table, 2 to 6 players racing for a pot.
    CatalogEntry {
        id: "dice_table",
        title: "10,000 Dice Table",
        category: "Casino",
        players: "2-6",
        wager: Wager::Bet,
        turn_seconds: 60,
        min_bet: 1,
        max_bet: 100,
        run: None,
    },
    // A4, part 2 (arcade_dice): the owner's 10,000, solo for an entry fee.
    CatalogEntry {
        id: "dice",
        title: "10,000 Dice",
        category: "Casino",
        players: "1",
        wager: Wager::Bet,
        turn_seconds: 120,
        min_bet: 1,
        max_bet: 100,
        run: None,
    },
];

pub const SNAKE_RULES: &str = "snake/1";
pub const SNAKE_MAX_TICKS: i64 = 72_000;
/// The flag codes a node may report on a verified run (design §4.3).
pub const RUN_FLAGS: [&str; 3] = ["every-tick", "fast-reactions", "perfect-play"];
/// Runs one node may start in an hour, over all its players (L9-13 #6).
pub const MAX_NODE_STARTS_PER_HOUR: i64 = 5000;
/// The Controller's flag for a verified run it could not replay (no log).
pub const NOT_REPLAYED: &str = "not-replayed";
/// The longest input log a node may send with a finish (Snake, Uranium Rush).
pub const MAX_RUN_LOG: usize = arcade_replay::LONG_LOG_BYTES;
pub const ELO_START: i64 = 1200;
pub const ELO_K: f64 = 32.0;
pub const INVITE_MS: i64 = 120_000;
pub const LIMIT_RAISE_DELAY_MS: i64 = 86_400_000;
const AI_PREFIX: &str = "ai:";

/// How a player starts each game (L7-14: a usage hint on every games-list row).
/// The real-time games are played from the client's arcade panel.
pub fn play_hint(game: &str) -> &'static str {
    match game {
        "blackjack" => "!arcade blackjack <stake>",
        "chess" => "!arcade chess ai <easy|medium|hard> or !arcade chess invite <steamId> [stake]",
        "snake" | "tower_drop" | "uranium_rush" => "Play from the arcade panel.",
        "hanoi" => "!arcade hanoi new",
        "mines" => "!arcade mines new [easy|medium|hard]",
        "roulette" => "!arcade roulette <bet> <tokens>, or a shared wheel: !arcade wheel wheels",
        "ore_reels" => "!arcade reels <stake>",
        "hilo" => "!arcade hilo <stake>",
        "holdem" => "!arcade holdem tables",
        "dice_table" => "!arcade dicetable tables",
        "dice" => "!arcade dice <entry>",
        _ => "!arcade games",
    }
}

pub fn catalog(game: &str) -> Option<&'static CatalogEntry> {
    CATALOG.iter().find(|entry| entry.id == game)
}

/// The replayed game a run id belongs to, by its prefix (`sn-`, `td-`, `ur-`).
pub fn run_game(run: &str) -> Option<&'static CatalogEntry> {
    let (prefix, rest) = run.split_once('-')?;
    if rest.len() != 24 || !rest.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return None;
    }
    CATALOG
        .iter()
        .find(|entry| entry.run.is_some_and(|rules| rules.prefix == prefix))
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GameRow {
    pub game: String,
    pub approved: bool,
    pub where_allowed: String,
    pub min_bet: i64,
    pub max_bet: i64,
    pub turn_seconds: i64,
}

impl GameRow {
    fn to_json(&self) -> Value {
        let entry = catalog(&self.game);
        json!({
            "game": self.game,
            "title": entry.map(|entry| entry.title),
            "category": entry.map(|entry| entry.category),
            "players": entry.map(|entry| entry.players),
            "approved": self.approved,
            "where": self.where_allowed,
            "minBet": self.min_bet,
            "maxBet": self.max_bet,
            "turnSeconds": self.turn_seconds,
        })
    }
}

pub(crate) fn game_row(connection: &Connection, game: &str) -> Result<GameRow> {
    let entry = catalog(game).ok_or(ArcadeError::NotFound("no-game"))?;
    let stored: Option<GameRow> = connection
        .query_row(
            "SELECT approved, where_allowed, min_bet, max_bet, turn_seconds FROM arcade_games WHERE game = ?1",
            [game],
            |row| {
                Ok(GameRow {
                    game: game.to_string(),
                    approved: row.get::<_, i64>(0)? != 0,
                    where_allowed: row.get(1)?,
                    min_bet: row.get(2)?,
                    max_bet: row.get(3)?,
                    turn_seconds: row.get(4)?,
                })
            },
        )
        .optional()?;
    // Not stored: the shipped defaults, closed.
    Ok(stored.unwrap_or(GameRow {
        game: game.to_string(),
        approved: false,
        where_allowed: "both".into(),
        min_bet: entry.min_bet,
        max_bet: entry.max_bet,
        turn_seconds: entry.turn_seconds,
    }))
}

/// Why a game is not open on `node`, or `Ok` when it is.
fn available(
    settings: &Settings,
    row: &GameRow,
    node: &str,
) -> std::result::Result<(), &'static str> {
    if !settings.enabled {
        return Err("arcade-disabled");
    }
    if !row.approved {
        return Err("game-closed");
    }
    let home = settings.home_nodes.iter().any(|name| name == node);
    match row.where_allowed.as_str() {
        "home" if !home => Err("game-not-here"),
        "lobby" if home => Err("game-not-here"),
        _ => Ok(()),
    }
}

pub(crate) fn require_available(
    connection: &Connection,
    game: &str,
    node: &str,
) -> Result<(Settings, GameRow)> {
    let settings = load_settings(connection)?;
    let row = game_row(connection, game)?;
    available(&settings, &row, node).map_err(ArcadeError::Refused)?;
    Ok((settings, row))
}

/// One item of a sweep (a round, a table) in its own savepoint: if it fails
/// (a corrupt row, say), only its own writes roll back and it is logged, and
/// the rest of the sweep (blackjack, weeks, prizes) still runs (L9-14 note).
pub(crate) fn sweep_item<T>(
    tx: &Transaction<'_>,
    what: &str,
    work: impl FnOnce() -> Result<T>,
) -> Result<Option<T>> {
    tx.execute_batch("SAVEPOINT sweep_item")?;
    match work() {
        Ok(value) => {
            tx.execute_batch("RELEASE sweep_item")?;
            Ok(Some(value))
        }
        Err(error) => {
            tx.execute_batch("ROLLBACK TO sweep_item; RELEASE sweep_item")?;
            eprintln!("event=arcade-sweep-item-failed item={what} error={error:?}");
            Ok(None)
        }
    }
}

pub(crate) fn random_id() -> Result<String> {
    let bytes =
        arcade_rng::fresh_secret().map_err(|error| ArcadeError::Corrupt(error.to_string()))?;
    Ok(arcade_rng::hex(&bytes[..12]))
}

/// The day's secret, made on first use.
/// Whether a day's secret has been shown (from then on no new round may use it).
pub(crate) fn revealed(tx: &Connection, day: i64) -> Result<bool> {
    Ok(tx.query_row(
        "SELECT EXISTS (SELECT 1 FROM arcade_epoch_reveals WHERE day = ?1)",
        [day],
        |row| row.get(0),
    )?)
}

/// A day's secret, made on first use; the next day's is made with it, so
/// each day's commitment exists a day before its first round (L9-06 re-check).
/// A plain read for rounds already dealt: replaying an old hand never fails.
fn epoch_secret(tx: &Transaction<'_>, day: i64) -> Result<[u8; 32]> {
    let secret = epoch_secret_one(tx, day)?;
    epoch_secret_one(tx, day + 1)?;
    Ok(secret)
}

fn epoch_secret_one(tx: &Transaction<'_>, day: i64) -> Result<[u8; 32]> {
    let stored: Option<Vec<u8>> = tx
        .query_row(
            "SELECT secret FROM arcade_epochs WHERE day = ?1",
            [day],
            |row| row.get(0),
        )
        .optional()?;
    if let Some(stored) = stored {
        return stored
            .try_into()
            .map_err(|_| ArcadeError::Corrupt("epoch secret".into()));
    }
    let secret =
        arcade_rng::fresh_secret().map_err(|error| ArcadeError::Corrupt(error.to_string()))?;
    tx.execute(
        "INSERT INTO arcade_epochs (day, secret, commit_sha256) VALUES (?1, ?2, ?3)",
        params![day, &secret[..], arcade_rng::commit(&secret)],
    )?;
    Ok(secret)
}

/// The round's seed: `HMAC-SHA256(day secret, "<round>:<nonce>")`. The nonce is
/// the deal's request ID, which the node (later the client) chooses, so the
/// server can't redraw a round ID until a hand suits it (L9-06 #3).
pub(crate) fn seed_of(
    tx: &Transaction<'_>,
    day: i64,
    round: &str,
    nonce: &str,
) -> Result<[u8; 32]> {
    Ok(arcade_rng::round_seed(
        &epoch_secret(tx, day)?,
        &format!("{round}:{nonce}"),
    ))
}

/// [`seed_of`] for a round already under way (its day's secret exists), from
/// a plain connection: views read it without a write transaction.
pub(crate) fn seed_of_read(
    connection: &Connection,
    day: i64,
    round: &str,
    nonce: &str,
) -> Result<[u8; 32]> {
    let secret: Vec<u8> = connection
        .query_row(
            "SELECT secret FROM arcade_epochs WHERE day = ?1",
            [day],
            |row| row.get(0),
        )
        .optional()?
        .ok_or_else(|| ArcadeError::Corrupt(format!("no secret for day {day}")))?;
    Ok(arcade_rng::round_seed(&secret, &format!("{round}:{nonce}")))
}

/// Seeds are keyed by the UTC day, so the owner's day offset (which moves the
/// cluster day for gifts and limits) can never move a reveal (L9-06 #1).
pub fn seed_day(now: i64) -> i64 {
    now.div_euclid(crate::arcade::DAY_MS)
}

// ---- player limits -----------------------------------------------------------

#[derive(Debug, Default, Clone)]
struct Limits {
    loss_limit: Option<i64>,
    pending_limit: Option<i64>,
    pending_clear: bool,
    pending_from: Option<i64>,
    excluded_until: Option<i64>,
}

/// Forever is stored as `i64::MAX`.
const FOREVER: i64 = i64::MAX;

fn limits(connection: &Connection, steam: &str, now: i64) -> Result<Limits> {
    let mut found = connection
        .query_row(
            "SELECT loss_limit, pending_limit, pending_clear, pending_from_unix_ms, excluded_until_unix_ms FROM arcade_limits WHERE steam = ?1",
            [steam],
            |row| {
                Ok(Limits {
                    loss_limit: row.get(0)?,
                    pending_limit: row.get(1)?,
                    pending_clear: row.get::<_, i64>(2)? != 0,
                    pending_from: row.get(3)?,
                    excluded_until: row.get(4)?,
                })
            },
        )
        .optional()?
        .unwrap_or_default();
    // A raise (or a removal) takes effect 24 h after it was asked for.
    if let Some(from) = found.pending_from
        && now >= from
    {
        found.loss_limit = if found.pending_clear {
            None
        } else {
            found.pending_limit.or(found.loss_limit)
        };
        found.pending_limit = None;
        found.pending_clear = false;
        found.pending_from = None;
    }
    if found.excluded_until.is_some_and(|until| until <= now) {
        found.excluded_until = None;
    }
    Ok(found)
}

fn limits_json(limits: &Limits, lost_today: i64) -> Value {
    json!({
        "lossLimit": limits.loss_limit,
        "lostToday": lost_today,
        "pendingLimit": limits.pending_limit,
        "pendingClear": limits.pending_clear,
        "pendingFromUnixMs": limits.pending_from,
        "excludedForever": limits.excluded_until == Some(FOREVER),
        "excludedUntilUnixMs": limits.excluded_until.filter(|until| *until != FOREVER),
    })
}

fn store_limits(tx: &Transaction<'_>, steam: &str, limits: &Limits, now: i64) -> Result<()> {
    tx.execute(
        "INSERT INTO arcade_limits (steam, loss_limit, pending_limit, pending_clear, pending_from_unix_ms, excluded_until_unix_ms, updated_unix_ms)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)
         ON CONFLICT (steam) DO UPDATE SET loss_limit = excluded.loss_limit, pending_limit = excluded.pending_limit,
             pending_clear = excluded.pending_clear, pending_from_unix_ms = excluded.pending_from_unix_ms,
             excluded_until_unix_ms = excluded.excluded_until_unix_ms, updated_unix_ms = excluded.updated_unix_ms",
        params![
            steam,
            limits.loss_limit,
            limits.pending_limit,
            i64::from(limits.pending_clear),
            limits.pending_from,
            limits.excluded_until,
            now
        ],
    )?;
    Ok(())
}

/// Tokens staked minus tokens returned, today, on games with a stake.
fn lost_today(connection: &Connection, settings: &Settings, steam: &str, now: i64) -> Result<i64> {
    let start = settings.day_start(settings.day(now));
    let rounds: i64 = connection.query_row(
        "SELECT coalesce(sum(stake_bonus + stake_cashable - payout_bonus - payout_cashable), 0)
         FROM arcade_rounds WHERE steam = ?1 AND created_unix_ms >= ?2 AND state != 'refunded'",
        params![steam, start],
        |row| row.get(0),
    )?;
    // A4: hold'em buy-ins today less what came back from the tables.
    Ok(rounds + crate::arcade_tables::table_loss_today(connection, steam, start)?)
}

pub(crate) fn check_limits(
    connection: &Connection,
    settings: &Settings,
    steam: &str,
    stake: i64,
    now: i64,
) -> Result<()> {
    let found = limits(connection, steam, now)?;
    if found.excluded_until.is_some() {
        return Err(ArcadeError::Refused("self-excluded"));
    }
    if let Some(limit) = found.loss_limit
        && lost_today(connection, settings, steam, now)? + stake > limit
    {
        return Err(ArcadeError::Refused("loss-limit"));
    }
    Ok(())
}

// ---- stakes and payouts ------------------------------------------------------

fn round_account(round: &str) -> String {
    format!("round:{round}")
}

/// Free first, then bought (§3.1). `(bonus, cashable)`.
pub(crate) fn draw_stake(
    connection: &Connection,
    steam: &str,
    stake: i64,
    bought_only: bool,
) -> Result<(i64, i64)> {
    let account = player(steam);
    let bonus = if bought_only {
        0
    } else {
        balance(connection, &account, "bonus")?
    };
    let cashable = balance(connection, &account, "cashable")?;
    if bonus + cashable < stake {
        return Err(ArcadeError::Refused(if bought_only {
            "not-enough-bought"
        } else {
            "not-enough-tokens"
        }));
    }
    let from_bonus = bonus.min(stake);
    Ok((from_bonus, stake - from_bonus))
}

/// The pro-rata split of a payout (§3.2): the bought share rounds down, so
/// bought tokens never grow from rounding. `(bonus, cashable)`.
pub fn split_payout(payout: i64, stake_bonus: i64, stake_cashable: i64) -> (i64, i64) {
    let stake = stake_bonus + stake_cashable;
    if stake == 0 {
        return (payout, 0);
    }
    let cashable = payout * stake_cashable / stake;
    (payout - cashable, cashable)
}

pub(crate) struct RoundStake<'a> {
    pub(crate) round: &'a str,
    pub(crate) game: &'a str,
    pub(crate) steam: &'a str,
    pub(crate) node: &'a str,
    pub(crate) request_id: &'a str,
}

pub(crate) fn stake_round(
    tx: &Transaction<'_>,
    at: &RoundStake<'_>,
    bonus: i64,
    cashable: i64,
    now: i64,
) -> Result<()> {
    let account = player(at.steam);
    let escrow = round_account(at.round);
    let reason = format!("{} round {}", at.game, at.round);
    post(
        tx,
        &TxMeta {
            kind: "bet.stake",
            steam: Some(at.steam),
            node: Some(at.node),
            order_seq: None,
            request_id: Some(at.request_id),
            actor: "player",
            reason: &reason,
        },
        &[
            (&account, "bonus", -bonus),
            (&escrow, "bonus", bonus),
            (&account, "cashable", -cashable),
            (&escrow, "cashable", cashable),
        ],
        now,
    )?;
    Ok(())
}

/// The house pays (or keeps) the difference: payout from the round's escrow, the rest to or from the mint.
pub(crate) fn settle_house_round(
    tx: &Transaction<'_>,
    round: &str,
    steam: &str,
    stake: (i64, i64),
    payout: i64,
    kind: &str,
    now: i64,
) -> Result<(i64, i64)> {
    let (bonus, cashable) = stake;
    let (pay_bonus, pay_cashable) = split_payout(payout, bonus, cashable);
    let account = player(steam);
    let escrow = round_account(round);
    let reason = format!("round {round}");
    post(
        tx,
        &TxMeta {
            kind,
            steam: Some(steam),
            node: None,
            order_seq: None,
            request_id: None,
            actor: "system",
            reason: &reason,
        },
        &[
            (&escrow, "bonus", -bonus),
            (&escrow, "cashable", -cashable),
            (&account, "bonus", pay_bonus),
            (&account, "cashable", pay_cashable),
            (MINT, "bonus", bonus - pay_bonus),
            (MINT, "cashable", cashable - pay_cashable),
        ],
        now,
    )?;
    tx.execute(
        "UPDATE arcade_rounds SET payout_bonus = ?2, payout_cashable = ?3, updated_unix_ms = ?4 WHERE round = ?1",
        params![round, pay_bonus, pay_cashable, now],
    )?;
    Ok((pay_bonus, pay_cashable))
}

// ---- blackjack ---------------------------------------------------------------

struct BjRound {
    round: String,
    steam: String,
    state: String,
    stake_bonus: i64,
    stake_cashable: i64,
    seed_day: i64,
    commit: String,
    nonce: String,
    actions: Vec<bj::Action>,
}

fn bj_round(connection: &Connection, filter: &str, value: &str) -> Result<Option<BjRound>> {
    connection
        .query_row(
            &format!(
                "SELECT round, steam, node, state, stake_bonus, stake_cashable, seed_day, commit_sha256, data
                 FROM arcade_rounds WHERE game = 'blackjack' AND {filter} ORDER BY created_unix_ms DESC LIMIT 1"
            ),
            [value],
            |row| {
                let data: String = row.get(8)?;
                let data: Value = serde_json::from_str(&data).unwrap_or(Value::Null);
                let nonce = data["nonce"].as_str().unwrap_or_default().to_string();
                let actions = data["actions"]
                    .as_array()
                    .cloned()
                    .unwrap_or_default()
                    .iter()
                    .filter_map(|action| action.as_str().and_then(bj::Action::parse))
                    .collect();
                Ok(BjRound {
                    round: row.get(0)?,
                    steam: row.get(1)?,
                    state: row.get(3)?,
                    stake_bonus: row.get(4)?,
                    stake_cashable: row.get(5)?,
                    seed_day: row.get(6)?,
                    commit: row.get(7)?,
                    nonce,
                    actions,
                })
            },
        )
        .optional()
        .map_err(Into::into)
}

fn bj_rebuild(tx: &Transaction<'_>, round: &BjRound) -> Result<(bj::Hand, [u8; 32])> {
    let seed = seed_of(tx, round.seed_day, &round.round, &round.nonce)?;
    let hand = bj::Hand::replay(&seed, &round.actions)
        .ok_or_else(|| ArcadeError::Corrupt(format!("blackjack round {}", round.round)))?;
    Ok((hand, seed))
}

/// Settles a finished hand: payout, state, reveal. Returns the round's public record.
fn bj_finish(
    tx: &Transaction<'_>,
    round: &BjRound,
    hand: &bj::Hand,
    seed: &[u8; 32],
    now: i64,
) -> Result<Value> {
    let stake = round.stake_bonus + round.stake_cashable;
    let result = hand
        .result
        .ok_or_else(|| ArcadeError::Corrupt("unsettled".into()))?;
    let payout = result.payout(stake);
    let (pay_bonus, pay_cashable) = settle_house_round(
        tx,
        &round.round,
        &round.steam,
        (round.stake_bonus, round.stake_cashable),
        payout,
        "bet.settle",
        now,
    )?;
    tx.execute(
        "UPDATE arcade_rounds SET state = 'settled', data = ?2, updated_unix_ms = ?3 WHERE round = ?1",
        params![round.round, bj_data(hand, &round.nonce).to_string(), now],
    )?;
    Ok(json!({
        "stake": stake,
        "payout": payout,
        "payoutBonus": pay_bonus,
        "payoutCashable": pay_cashable,
        "seed": arcade_rng::hex(seed),
    }))
}

fn bj_data(hand: &bj::Hand, nonce: &str) -> Value {
    json!({"rules": bj::RULES_VERSION, "nonce": nonce, "actions": hand.actions.iter().map(|action| action.name()).collect::<Vec<_>>()})
}

fn bj_response(round: &BjRound, hand: &bj::Hand, settled: Option<Value>, wallet: Value) -> Value {
    json!({
        "schema": crate::arcade::SCHEMA,
        "game": "blackjack",
        "round": round.round,
        "nonce": round.nonce,
        "seedDay": round.seed_day,
        "commit": round.commit,
        "stake": round.stake_bonus + round.stake_cashable,
        "hand": hand.view(),
        "settled": settled,
        "wallet": wallet,
        "replay": false,
    })
}

// ---- chess -------------------------------------------------------------------

#[derive(Clone)]
struct Room {
    room: String,
    node: String,
    white: String,
    black: Option<String>,
    ai_level: Option<String>,
    invited: Option<String>,
    stake: i64,
    state: String,
    game: chess::Game,
    plies: i64,
    deadline: i64,
    missed_white: i64,
    missed_black: i64,
    result: Option<String>,
}

const ROOM_COLUMNS: &str = "room, node, white, black, ai_level, invited, stake, state, data, plies, deadline_unix_ms, missed_white, missed_black, result";

fn room_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<(Room, String)> {
    let data: String = row.get(8)?;
    Ok((
        Room {
            room: row.get(0)?,
            node: row.get(1)?,
            white: row.get(2)?,
            black: row.get(3)?,
            ai_level: row.get(4)?,
            invited: row.get(5)?,
            stake: row.get(6)?,
            state: row.get(7)?,
            game: chess::Game::new(),
            plies: row.get(9)?,
            deadline: row.get(10)?,
            missed_white: row.get(11)?,
            missed_black: row.get(12)?,
            result: row.get(13)?,
        },
        data,
    ))
}

fn load_room(connection: &Connection, room: &str) -> Result<Room> {
    let (mut found, data) = connection
        .query_row(
            &format!("SELECT {ROOM_COLUMNS} FROM arcade_rooms WHERE room = ?1"),
            [room],
            room_row,
        )
        .optional()?
        .ok_or(ArcadeError::NotFound("no-room"))?;
    let value: Value =
        serde_json::from_str(&data).map_err(|_| ArcadeError::Corrupt(format!("room {room}")))?;
    found.game =
        chess::Game::from_json(&value).map_err(|_| ArcadeError::Corrupt(format!("room {room}")))?;
    Ok(found)
}

fn save_room(tx: &Transaction<'_>, room: &Room, now: i64) -> Result<()> {
    tx.execute(
        "UPDATE arcade_rooms SET black = ?2, invited = ?3, state = ?4, data = ?5, plies = ?6, deadline_unix_ms = ?7,
             missed_white = ?8, missed_black = ?9, result = ?10, updated_unix_ms = ?11 WHERE room = ?1",
        params![
            room.room,
            room.black,
            room.invited,
            room.state,
            room.game.to_json().to_string(),
            room.plies,
            room.deadline,
            room.missed_white,
            room.missed_black,
            room.result,
            now
        ],
    )?;
    Ok(())
}

impl Room {
    fn seat_of(&self, steam: &str) -> Option<chess::Color> {
        if self.white == steam {
            Some(chess::Color::White)
        } else if self.black.as_deref() == Some(steam) {
            Some(chess::Color::Black)
        } else {
            None
        }
    }

    fn player_of(&self, color: chess::Color) -> Option<&str> {
        match color {
            chess::Color::White => Some(self.white.as_str()),
            chess::Color::Black => self.black.as_deref(),
        }
    }

    fn ai_to_move(&self) -> bool {
        self.state == "playing"
            && self
                .player_of(self.game.position().side_to_move())
                .is_some_and(|seat| seat.starts_with(AI_PREFIX))
    }

    fn versus_ai(&self) -> bool {
        self.ai_level.is_some()
    }

    fn view(&self, viewer: Option<&str>, turn_seconds: i64) -> Value {
        let position = self.game.position();
        let to_move = position.side_to_move();
        json!({
            "room": self.room,
            "game": "chess",
            "node": self.node,
            "white": self.white,
            "black": self.black,
            "invited": self.invited,
            "aiLevel": self.ai_level,
            "stake": self.stake,
            "state": self.state,
            "fen": position.to_fen(),
            "moves": self.game.moves().iter().map(|m| m.uci()).collect::<Vec<_>>(),
            "board": self.game.board_text(),
            "toMove": to_move.name().to_ascii_lowercase(),
            "yourColor": viewer.and_then(|steam| self.seat_of(steam)).map(|color| color.name().to_ascii_lowercase()),
            "yourTurn": viewer.is_some_and(|steam| self.state == "playing" && self.player_of(to_move) == Some(steam)),
            "inCheck": position.in_check(),
            "deadlineUnixMs": if self.state == "playing" { Some(self.deadline) } else { None },
            "turnSeconds": turn_seconds,
            "missed": {"white": self.missed_white, "black": self.missed_black},
            "result": self.result,
        })
    }
}

/// Elo with K = 32 (design §8.1 #7). `score` is White's: 1, 0.5 or 0.
fn rate(tx: &Transaction<'_>, white: &str, black: &str, score: f64) -> Result<(i64, i64)> {
    let get = |steam: &str| -> Result<i64> {
        Ok(tx
            .query_row(
                "SELECT elo FROM arcade_ratings WHERE game = 'chess' AND steam = ?1",
                [steam],
                |row| row.get(0),
            )
            .optional()?
            .unwrap_or(ELO_START))
    };
    let (rw, rb) = (get(white)?, get(black)?);
    let expected_white = 1.0 / (1.0 + 10f64.powf((rb - rw) as f64 / 400.0));
    let new_white = rw + (ELO_K * (score - expected_white)).round() as i64;
    let new_black = rb + (ELO_K * ((1.0 - score) - (1.0 - expected_white))).round() as i64;
    for (steam, elo) in [(white, new_white), (black, new_black)] {
        tx.execute(
            "INSERT INTO arcade_ratings (game, steam, elo, games) VALUES ('chess', ?1, ?2, 1)
             ON CONFLICT (game, steam) DO UPDATE SET elo = excluded.elo, games = games + 1",
            params![steam, elo],
        )?;
    }
    Ok((new_white, new_black))
}

/// Ends a room: result text, the pot, ratings and notices.
fn end_room(
    tx: &Transaction<'_>,
    room: &mut Room,
    winner: Option<chess::Color>,
    why: &str,
    now: i64,
) -> Result<()> {
    room.state = "over".into();
    room.result = Some(match winner {
        Some(color) => format!("{} wins ({why})", color.name()),
        None => format!("Draw ({why})"),
    });
    let pot_round = format!("chess-{}", room.room);
    if room.stake > 0
        && let Some(black) = room.black.clone()
    {
        let escrow = round_account(&pot_round);
        let reason = format!("chess room {}", room.room);
        let meta = |kind| TxMeta {
            kind,
            steam: None,
            node: Some(room.node.as_str()),
            order_seq: None,
            request_id: None,
            actor: "system",
            reason: &reason,
        };
        let white_account = player(&room.white);
        let black_account = player(&black);
        match winner {
            Some(color) => {
                let account = if color == chess::Color::White {
                    &white_account
                } else {
                    &black_account
                };
                post(
                    tx,
                    &meta("bet.settle"),
                    &[
                        (&escrow, "cashable", -2 * room.stake),
                        (account, "cashable", 2 * room.stake),
                    ],
                    now,
                )?;
            }
            None => {
                post(
                    tx,
                    &meta("bet.refund"),
                    &[
                        (&escrow, "cashable", -2 * room.stake),
                        (&white_account, "cashable", room.stake),
                        (&black_account, "cashable", room.stake),
                    ],
                    now,
                )?;
            }
        }
        // Each side's round row records what it got back (the daily loss limit reads these).
        let (white_back, black_back) = match winner {
            Some(chess::Color::White) => (2 * room.stake, 0),
            Some(chess::Color::Black) => (0, 2 * room.stake),
            None => (room.stake, room.stake),
        };
        let state = if winner.is_some() {
            "settled"
        } else {
            "refunded"
        };
        for (round, back) in [
            (pot_round.clone(), white_back),
            (format!("{pot_round}-b"), black_back),
        ] {
            tx.execute(
                "UPDATE arcade_rounds SET state = ?2, payout_cashable = ?3, updated_unix_ms = ?4 WHERE round = ?1",
                params![round, state, back, now],
            )?;
        }
    }
    if !room.versus_ai()
        && let Some(black) = room.black.clone()
    {
        let score = match winner {
            Some(chess::Color::White) => 1.0,
            Some(chess::Color::Black) => 0.0,
            None => 0.5,
        };
        rate(tx, &room.white.clone(), &black, score)?;
    }
    let text = format!(
        "Klang Chess {}: {}",
        room.room,
        room.result.clone().unwrap_or_default()
    );
    for seat in [Some(room.white.clone()), room.black.clone()]
        .into_iter()
        .flatten()
    {
        if !seat.starts_with(AI_PREFIX) {
            notice(tx, &seat, &text, now)?;
        }
    }
    Ok(())
}

fn after_move(tx: &Transaction<'_>, room: &mut Room, turn_seconds: i64, now: i64) -> Result<()> {
    room.plies = room.game.moves().len() as i64;
    room.deadline = now + turn_seconds * 1000;
    if let Some(outcome) = room.game.outcome() {
        let (winner, why) = match outcome {
            chess::Outcome::Checkmate { winner } => (Some(winner), "checkmate"),
            chess::Outcome::Stalemate => (None, "stalemate"),
            chess::Outcome::FiftyMove => (None, "fifty-move rule"),
            chess::Outcome::Repetition => (None, "threefold repetition"),
            chess::Outcome::InsufficientMaterial => (None, "insufficient material"),
        };
        end_room(tx, room, winner, why, now)?;
    }
    Ok(())
}

fn level_of(name: &str) -> Option<chess::Level> {
    chess::Level::from_name(name)
}

/// What the HTTP layer needs to compute an AI reply outside the store lock.
pub struct AiTurn {
    pub room: String,
    pub plies: i64,
    pub position: chess::Position,
    pub level: chess::Level,
    pub seed: u64,
}

impl ArcadeStore {
    // ---- catalogue -----------------------------------------------------------

    /// The games list for one node (the wallet snapshot's `games` field).
    pub fn games_for_node(&self, node: &str) -> Result<Vec<Value>> {
        let settings = load_settings(&self.connection)?;
        CATALOG
            .iter()
            .map(|entry| {
                let row = game_row(&self.connection, entry.id)?;
                let state = if available(&settings, &row, node).is_ok() {
                    "open"
                } else {
                    "closed"
                };
                Ok(json!({
                    "id": entry.id,
                    "title": entry.title,
                    "category": entry.category,
                    "players": entry.players,
                    "play": play_hint(entry.id),
                    "state": state,
                    "minBet": row.min_bet,
                    "maxBet": row.max_bet,
                }))
            })
            .collect()
    }

    /// Every game's owner settings (operator).
    pub fn games(&self) -> Result<Vec<Value>> {
        CATALOG
            .iter()
            .map(|entry| Ok(game_row(&self.connection, entry.id)?.to_json()))
            .collect()
    }

    /// Change one game's owner settings: `approved`, `where`, `minBet`, `maxBet`, `turnSeconds`.
    pub fn put_game(&mut self, game: &str, body: &Value, by: &str, now: i64) -> Result<Value> {
        let tx = self
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let before = game_row(&tx, game)?;
        let entry = catalog(game).ok_or(ArcadeError::NotFound("no-game"))?;
        let object = body
            .as_object()
            .ok_or(ArcadeError::Invalid("invalid-body"))?;
        let mut after = before.clone();
        for (key, value) in object {
            match key.as_str() {
                "approved" => {
                    after.approved = value.as_bool().ok_or(ArcadeError::Invalid("approved"))?
                }
                "where" => {
                    let place = value.as_str().ok_or(ArcadeError::Invalid("where"))?;
                    if !matches!(place, "home" | "lobby" | "both") {
                        return Err(ArcadeError::Invalid("where"));
                    }
                    after.where_allowed = place.into();
                }
                "minBet" => after.min_bet = value.as_i64().ok_or(ArcadeError::Invalid("minBet"))?,
                "maxBet" => after.max_bet = value.as_i64().ok_or(ArcadeError::Invalid("maxBet"))?,
                "turnSeconds" => {
                    after.turn_seconds =
                        value.as_i64().ok_or(ArcadeError::Invalid("turnSeconds"))?
                }
                "by" => {}
                _ => return Err(ArcadeError::Invalid("unknown-field")),
            }
        }
        if entry.wager != Wager::Free {
            if after.min_bet < 1 || after.max_bet < after.min_bet || after.max_bet > 1_000_000 {
                return Err(ArcadeError::Invalid("bet-range"));
            }
            if !(15..=600).contains(&after.turn_seconds) {
                return Err(ArcadeError::Invalid("turn-seconds"));
            }
        } else if after.min_bet != 0 || after.max_bet != 0 {
            return Err(ArcadeError::Invalid("free-game"));
        }
        tx.execute(
            "INSERT INTO arcade_games (game, approved, where_allowed, min_bet, max_bet, turn_seconds, updated_unix_ms, updated_by)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)
             ON CONFLICT (game) DO UPDATE SET approved = excluded.approved, where_allowed = excluded.where_allowed,
                 min_bet = excluded.min_bet, max_bet = excluded.max_bet, turn_seconds = excluded.turn_seconds,
                 updated_unix_ms = excluded.updated_unix_ms, updated_by = excluded.updated_by",
            params![
                game,
                i64::from(after.approved),
                after.where_allowed,
                after.min_bet,
                after.max_bet,
                after.turn_seconds,
                now,
                by
            ],
        )?;
        audit(
            &tx,
            by,
            "game",
            game,
            &json!({"before": before.to_json(), "after": after.to_json()}),
            now,
        )?;
        tx.commit()?;
        Ok(after.to_json())
    }

    /// A day's secret commitment (UTC days), and the secret itself once the
    /// day is over **and** no round seeded from it is still open (§4.1, L9-06
    /// #1): a hand dealt just before midnight keeps the secret hidden until it
    /// settles, at the latest one turn clock later.
    pub fn epoch(&mut self, day: i64, now: i64) -> Result<Value> {
        let tx = self
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let found: Option<(Vec<u8>, String)> = tx
            .query_row(
                "SELECT secret, commit_sha256 FROM arcade_epochs WHERE day = ?1",
                [day],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()?;
        let (secret, commit) = found.ok_or(ArcadeError::NotFound("no-epoch"))?;
        let open: bool = tx.query_row(
            "SELECT EXISTS (SELECT 1 FROM arcade_rounds WHERE seed_day = ?1 AND state = 'open')",
            [day],
            |row| row.get(0),
        )? || crate::arcade_tables::hand_on(&tx, day)?;
        let over = day < seed_day(now) && !open;
        if over {
            // Recorded the first time it is shown: no round is ever seeded from it again.
            tx.execute(
                "INSERT OR IGNORE INTO arcade_epoch_reveals (day, revealed_unix_ms) VALUES (?1, ?2)",
                params![day, now],
            )?;
        }
        tx.commit()?;
        Ok(json!({
            "schema": crate::arcade::SCHEMA,
            "day": day,
            "commit": commit,
            "secret": if over { Some(arcade_rng::hex(&secret)) } else { None },
            "roundsOpen": open,
        }))
    }

    // ---- limits ----------------------------------------------------------------

    pub fn player_limits(&self, steam: &str, now: i64) -> Result<Value> {
        let settings = load_settings(&self.connection)?;
        let found = limits(&self.connection, steam, now)?;
        Ok(limits_json(
            &found,
            lost_today(&self.connection, &settings, steam, now)?,
        ))
    }

    /// A daily loss limit. Lowering (or setting a first one) is immediate;
    /// raising or removing it takes effect after 24 h.
    pub fn set_loss_limit(&mut self, steam: &str, tokens: Option<i64>, now: i64) -> Result<Value> {
        if tokens.is_some_and(|tokens| !(0..=10_000_000).contains(&tokens)) {
            return Err(ArcadeError::Invalid("limit-range"));
        }
        let tx = self
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let settings = load_settings(&tx)?;
        let mut found = limits(&tx, steam, now)?;
        let tighter = match (found.loss_limit, tokens) {
            (None, Some(_)) => true,
            (Some(current), Some(new)) => new <= current,
            (_, None) => found.loss_limit.is_none(),
        };
        if tighter {
            found.loss_limit = tokens;
            found.pending_limit = None;
            found.pending_clear = false;
            found.pending_from = None;
        } else {
            found.pending_limit = tokens;
            found.pending_clear = tokens.is_none();
            found.pending_from = Some(now + LIMIT_RAISE_DELAY_MS);
        }
        store_limits(&tx, steam, &found, now)?;
        audit(
            &tx,
            steam,
            "loss-limit",
            steam,
            &json!({"tokens": tokens, "immediate": tighter}),
            now,
        )?;
        let lost = lost_today(&tx, &settings, steam, now)?;
        tx.commit()?;
        Ok(limits_json(&found, lost))
    }

    /// Self-exclusion from games with a stake: 1, 7 or 30 days, or `None` for good.
    /// It can't be shortened or lifted by the player.
    pub fn self_exclude(&mut self, steam: &str, days: Option<i64>, now: i64) -> Result<Value> {
        if days.is_some_and(|days| ![1, 7, 30].contains(&days)) {
            return Err(ArcadeError::Invalid("exclusion-days"));
        }
        let tx = self
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let settings = load_settings(&tx)?;
        let mut found = limits(&tx, steam, now)?;
        let until = days.map_or(FOREVER, |days| now + days * crate::arcade::DAY_MS);
        found.excluded_until = Some(
            found
                .excluded_until
                .map_or(until, |current| current.max(until)),
        );
        store_limits(&tx, steam, &found, now)?;
        audit(
            &tx,
            steam,
            "self-exclusion",
            steam,
            &json!({"days": days}),
            now,
        )?;
        let lost = lost_today(&tx, &settings, steam, now)?;
        tx.commit()?;
        Ok(limits_json(&found, lost))
    }

    // ---- blackjack -------------------------------------------------------------

    /// Deal a hand: stake (free tokens first), commit, the two cards each.
    pub fn blackjack_deal(
        &mut self,
        node: &str,
        steam: &str,
        stake: i64,
        request_id: &str,
        now: i64,
    ) -> Result<Value> {
        let body = digest(&["bj-deal", node, steam, &stake.to_string()]);
        let tx = self
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        if let Some(response) = replayed(&tx, request_id, "bj-deal", &body)? {
            return Ok(response);
        }
        let (settings, row) = require_available(&tx, "blackjack", node)?;
        if !(row.min_bet..=row.max_bet).contains(&stake) {
            return Err(ArcadeError::Refused("bet-range"));
        }
        if bj_round(&tx, "steam = ?1 AND state = 'open'", steam)?.is_some() {
            return Err(ArcadeError::Busy("hand-in-progress"));
        }
        check_limits(&tx, &settings, steam, stake, now)?;
        let (bonus, cashable) = draw_stake(&tx, steam, stake, false)?;
        // The round ID follows from the player and the nonce (the deal's request
        // ID), so the server can't redraw it, a verifier can recompute it, and a
        // reused nonce is refused by the primary key (L9-06 re-check of #3).
        let round = format!(
            "bj-{}",
            &arcade_rng::hex(&digest(&["bj-round", steam, request_id]))[..24]
        );
        let day = seed_day(now);
        // Never deal from a day whose secret was already shown (a clock that
        // stepped back across midnight). Only new deals are refused.
        if revealed(&tx, day)? {
            return Err(ArcadeError::Refused("clock-behind"));
        }
        let seed = seed_of(&tx, day, &round, request_id)?;
        let commit = arcade_rng::commit(&seed);
        let hand = bj::Hand::deal(&seed);
        tx.execute(
            "INSERT INTO arcade_rounds (round, game, steam, node, state, stake_bonus, stake_cashable, seed_day, commit_sha256, data, deadline_unix_ms, created_unix_ms, updated_unix_ms)
             VALUES (?1, 'blackjack', ?2, ?3, 'open', ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?10)",
            params![round, steam, node, bonus, cashable, day, commit, bj_data(&hand, request_id).to_string(), now + row.turn_seconds * 1000, now],
        )?;
        stake_round(
            &tx,
            &RoundStake {
                round: &round,
                game: "blackjack",
                steam,
                node,
                request_id,
            },
            bonus,
            cashable,
            now,
        )?;
        let record = BjRound {
            round: round.clone(),
            steam: steam.into(),
            state: "open".into(),
            stake_bonus: bonus,
            stake_cashable: cashable,
            seed_day: day,
            commit,
            nonce: request_id.to_string(),
            actions: Vec::new(),
        };
        let settled = if hand.settled() {
            Some(bj_finish(&tx, &record, &hand, &seed, now)?)
        } else {
            None
        };
        let response = bj_response(
            &record,
            &hand,
            settled,
            wallet_json(&tx, steam, &settings, now)?,
        );
        remember(&tx, request_id, "bj-deal", &body, &response, now)?;
        tx.commit()?;
        Ok(response)
    }

    /// Hit or stand on the player's open hand.
    pub fn blackjack_act(
        &mut self,
        node: &str,
        steam: &str,
        action: &str,
        request_id: &str,
        now: i64,
    ) -> Result<Value> {
        let body = digest(&["bj-act", node, steam, action]);
        let tx = self
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        if let Some(response) = replayed(&tx, request_id, "bj-act", &body)? {
            return Ok(response);
        }
        let action = bj::Action::parse(action).ok_or(ArcadeError::Invalid("action"))?;
        let settings = load_settings(&tx)?;
        let row = game_row(&tx, "blackjack")?;
        let mut record = bj_round(&tx, "steam = ?1 AND state = 'open'", steam)?
            .ok_or(ArcadeError::NotFound("no-hand"))?;
        let (mut hand, seed) = bj_rebuild(&tx, &record)?;
        hand.act(action).map_err(ArcadeError::Refused)?;
        record.actions = hand.actions.clone();
        tx.execute(
            "UPDATE arcade_rounds SET data = ?2, deadline_unix_ms = ?3, updated_unix_ms = ?4 WHERE round = ?1",
            params![record.round, bj_data(&hand, &record.nonce).to_string(), now + row.turn_seconds * 1000, now],
        )?;
        let settled = if hand.settled() {
            Some(bj_finish(&tx, &record, &hand, &seed, now)?)
        } else {
            None
        };
        let response = bj_response(
            &record,
            &hand,
            settled,
            wallet_json(&tx, steam, &settings, now)?,
        );
        remember(&tx, request_id, "bj-act", &body, &response, now)?;
        tx.commit()?;
        Ok(response)
    }

    /// The player's open hand, or the last one.
    pub fn blackjack_current(&mut self, steam: &str, now: i64) -> Result<Option<Value>> {
        let tx = self
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let settings = load_settings(&tx)?;
        let Some(record) = bj_round(&tx, "steam = ?1", steam)? else {
            return Ok(None);
        };
        let (hand, seed) = bj_rebuild(&tx, &record)?;
        let settled = (record.state != "open").then(|| json!({"seed": arcade_rng::hex(&seed)}));
        let response = bj_response(
            &record,
            &hand,
            settled,
            wallet_json(&tx, steam, &settings, now)?,
        );
        tx.commit()?;
        Ok(Some(response))
    }

    // ---- chess -----------------------------------------------------------------

    /// A free game against the computer. `color` is the player's.
    pub fn chess_ai_start(
        &mut self,
        node: &str,
        steam: &str,
        level: &str,
        color: chess::Color,
        request_id: &str,
        now: i64,
    ) -> Result<Value> {
        let body = digest(&["chess-ai", node, steam, level, color.name()]);
        let tx = self
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        if let Some(response) = replayed(&tx, request_id, "chess-ai", &body)? {
            return Ok(response);
        }
        let (_, row) = require_available(&tx, "chess", node)?;
        let level = level_of(level).ok_or(ArcadeError::Invalid("level"))?;
        let seats: i64 = tx.query_row(
            "SELECT count(*) FROM arcade_rooms WHERE state IN ('waiting', 'playing') AND (white = ?1 OR black = ?1)",
            [steam],
            |row| row.get(0),
        )?;
        if seats >= 3 {
            return Err(ArcadeError::Busy("too-many-rooms"));
        }
        let ai = format!("{AI_PREFIX}{}", level.name());
        let (white, black) = match color {
            chess::Color::White => (steam.to_string(), ai),
            chess::Color::Black => (ai, steam.to_string()),
        };
        let room = format!("ch-{}", random_id()?);
        let game = chess::Game::new();
        tx.execute(
            "INSERT INTO arcade_rooms (room, game, node, white, black, ai_level, stake, state, data, plies, deadline_unix_ms, created_unix_ms, updated_unix_ms)
             VALUES (?1, 'chess', ?2, ?3, ?4, ?5, 0, 'playing', ?6, 0, ?7, ?8, ?8)",
            params![room, node, white, black, level.name(), game.to_json().to_string(), now + row.turn_seconds * 1000, now],
        )?;
        let found = load_room(&tx, &room)?;
        let response = json!({"schema": crate::arcade::SCHEMA, "room": found.view(Some(steam), row.turn_seconds), "aiToMove": found.ai_to_move(), "replay": false});
        remember(&tx, request_id, "chess-ai", &body, &response, now)?;
        tx.commit()?;
        Ok(response)
    }

    /// Invite another player; `stake` > 0 is a wager in bought tokens from each side.
    pub fn chess_invite(
        &mut self,
        node: &str,
        steam: &str,
        opponent: &str,
        stake: i64,
        request_id: &str,
        now: i64,
    ) -> Result<Value> {
        let body = digest(&["chess-invite", node, steam, opponent, &stake.to_string()]);
        let tx = self
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        if let Some(response) = replayed(&tx, request_id, "chess-invite", &body)? {
            return Ok(response);
        }
        let (settings, row) = require_available(&tx, "chess", node)?;
        if opponent == steam {
            return Err(ArcadeError::Invalid("opponent"));
        }
        if stake != 0 && !(row.min_bet..=row.max_bet).contains(&stake) {
            return Err(ArcadeError::Refused("bet-range"));
        }
        if stake > 0 {
            check_limits(&tx, &settings, steam, stake, now)?;
            draw_stake(&tx, steam, stake, true)?;
        }
        let room = format!("ch-{}", random_id()?);
        let game = chess::Game::new();
        tx.execute(
            "INSERT INTO arcade_rooms (room, game, node, white, invited, stake, state, data, plies, deadline_unix_ms, created_unix_ms, updated_unix_ms)
             VALUES (?1, 'chess', ?2, ?3, ?4, ?5, 'waiting', ?6, 0, ?7, ?8, ?8)",
            params![room, node, steam, opponent, stake, game.to_json().to_string(), now + INVITE_MS, now],
        )?;
        let wager = if stake > 0 {
            format!(" for {stake} bought tokens each")
        } else {
            String::new()
        };
        notice(
            &tx,
            opponent,
            &format!(
                "Klang Chess: {steam} invites you to a game{wager}. Join with !arcade chess join {room}"
            ),
            now,
        )?;
        let found = load_room(&tx, &room)?;
        let response = json!({"schema": crate::arcade::SCHEMA, "room": found.view(Some(steam), row.turn_seconds), "replay": false});
        remember(&tx, request_id, "chess-invite", &body, &response, now)?;
        tx.commit()?;
        Ok(response)
    }

    /// Accept an invitation. A wager is staked by both sides here, as one pot.
    pub fn chess_join(
        &mut self,
        node: &str,
        steam: &str,
        room: &str,
        request_id: &str,
        now: i64,
    ) -> Result<Value> {
        let body = digest(&["chess-join", node, steam, room]);
        let tx = self
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        if let Some(response) = replayed(&tx, request_id, "chess-join", &body)? {
            return Ok(response);
        }
        let (settings, row) = require_available(&tx, "chess", node)?;
        let mut found = load_room(&tx, room)?;
        if found.state != "waiting" || found.invited.as_deref() != Some(steam) {
            return Err(ArcadeError::Refused("not-invited"));
        }
        if found.deadline < now {
            return Err(ArcadeError::Refused("invite-expired"));
        }
        if found.stake > 0 {
            for seat in [found.white.clone(), steam.to_string()] {
                check_limits(&tx, &settings, &seat, found.stake, now)?;
                draw_stake(&tx, &seat, found.stake, true)?;
            }
            // A pot has no seed (seed_day -1), so it never holds a day's reveal back.
            let pot = format!("chess-{}", found.room);
            tx.execute(
                "INSERT INTO arcade_rounds (round, game, steam, node, state, stake_bonus, stake_cashable, seed_day, commit_sha256, data, deadline_unix_ms, created_unix_ms, updated_unix_ms)
                 VALUES (?1, 'chess', ?2, ?3, 'open', 0, ?4, -1, '', '{}', 0, ?5, ?5)",
                params![pot, found.white, node, found.stake, now],
            )?;
            for seat in [found.white.clone(), steam.to_string()] {
                stake_round(
                    &tx,
                    &RoundStake {
                        round: &pot,
                        game: "chess",
                        steam: &seat,
                        node,
                        request_id,
                    },
                    0,
                    found.stake,
                    now,
                )?;
            }
            // The pot round's row records one side; the other side's stake is the same.
            tx.execute(
                "INSERT INTO arcade_rounds (round, game, steam, node, state, stake_bonus, stake_cashable, seed_day, commit_sha256, data, deadline_unix_ms, created_unix_ms, updated_unix_ms)
                 VALUES (?1, 'chess', ?2, ?3, 'open', 0, ?4, -1, '', '{}', 0, ?5, ?5)",
                params![format!("{pot}-b"), steam, node, found.stake, now],
            )?;
        }
        found.black = Some(steam.to_string());
        found.invited = None;
        found.state = "playing".into();
        found.deadline = now + row.turn_seconds * 1000;
        save_room(&tx, &found, now)?;
        notice(
            &tx,
            &found.white,
            &format!(
                "Klang Chess {}: {steam} joined. You play White.",
                found.room
            ),
            now,
        )?;
        let response = json!({"schema": crate::arcade::SCHEMA, "room": found.view(Some(steam), row.turn_seconds), "replay": false});
        remember(&tx, request_id, "chess-join", &body, &response, now)?;
        tx.commit()?;
        Ok(response)
    }

    /// A move by a player. Returns the room and whether the AI is to move.
    pub fn chess_move(
        &mut self,
        node: &str,
        steam: &str,
        room: &str,
        uci: &str,
        request_id: &str,
        now: i64,
    ) -> Result<Value> {
        let body = digest(&["chess-move", node, steam, room, uci]);
        let tx = self
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        if let Some(response) = replayed(&tx, request_id, "chess-move", &body)? {
            return Ok(response);
        }
        let row = game_row(&tx, "chess")?;
        let mut found = load_room(&tx, room)?;
        if found.state != "playing" {
            return Err(ArcadeError::Refused("game-over"));
        }
        let color = found
            .seat_of(steam)
            .ok_or(ArcadeError::Refused("not-seated"))?;
        if found.game.position().side_to_move() != color {
            return Err(ArcadeError::Refused("not-your-turn"));
        }
        found
            .game
            .play_uci(uci)
            .map_err(|_| ArcadeError::Refused("illegal-move"))?;
        after_move(&tx, &mut found, row.turn_seconds, now)?;
        save_room(&tx, &found, now)?;
        let response = json!({"schema": crate::arcade::SCHEMA, "room": found.view(Some(steam), row.turn_seconds), "aiToMove": found.ai_to_move(), "replay": false});
        remember(&tx, request_id, "chess-move", &body, &response, now)?;
        tx.commit()?;
        Ok(response)
    }

    /// The AI's turn, if it has one, for computing outside the store lock.
    pub fn chess_ai_turn(&self, room: &str) -> Result<Option<AiTurn>> {
        let found = load_room(&self.connection, room)?;
        if !found.ai_to_move() {
            return Ok(None);
        }
        let level = found
            .ai_level
            .as_deref()
            .and_then(level_of)
            .ok_or(ArcadeError::Corrupt(format!("room {room} level")))?;
        let seed = u64::from_le_bytes(
            digest(&["chess-ai-seed", room, &found.plies.to_string()])[..8]
                .try_into()
                .unwrap_or([0; 8]),
        );
        Ok(Some(AiTurn {
            room: room.into(),
            plies: found.plies,
            position: *found.game.position(),
            level,
            seed,
        }))
    }

    /// The AI's reply. Ignored when the room moved on meanwhile (`plies` changed).
    pub fn chess_ai_reply(&mut self, room: &str, plies: i64, uci: &str, now: i64) -> Result<bool> {
        let tx = self
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let row = game_row(&tx, "chess")?;
        let mut found = load_room(&tx, room)?;
        if found.plies != plies || !found.ai_to_move() {
            return Ok(false);
        }
        found
            .game
            .play_uci(uci)
            .map_err(|_| ArcadeError::Corrupt("ai move".into()))?;
        after_move(&tx, &mut found, row.turn_seconds, now)?;
        save_room(&tx, &found, now)?;
        tx.commit()?;
        Ok(true)
    }

    pub fn chess_resign(&mut self, steam: &str, room: &str, now: i64) -> Result<Value> {
        let tx = self
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let row = game_row(&tx, "chess")?;
        let mut found = load_room(&tx, room)?;
        match found.state.as_str() {
            "playing" => {
                let color = found
                    .seat_of(steam)
                    .ok_or(ArcadeError::Refused("not-seated"))?;
                end_room(
                    &tx,
                    &mut found,
                    Some(color.opposite()),
                    &format!("{} resigned", color.name()),
                    now,
                )?;
            }
            "waiting" if found.white == steam || found.invited.as_deref() == Some(steam) => {
                found.state = "over".into();
                found.result = Some("invitation withdrawn".into());
            }
            _ => return Err(ArcadeError::Refused("game-over")),
        }
        save_room(&tx, &found, now)?;
        let view = found.view(Some(steam), row.turn_seconds);
        tx.commit()?;
        Ok(json!({"schema": crate::arcade::SCHEMA, "room": view}))
    }

    /// A room's public view (players and spectators: chess hides nothing).
    pub fn chess_view(&self, room: &str, viewer: Option<&str>) -> Result<Value> {
        let row = game_row(&self.connection, "chess")?;
        let found = load_room(&self.connection, room)?;
        Ok(
            json!({"schema": crate::arcade::SCHEMA, "room": found.view(viewer, row.turn_seconds), "aiToMove": found.ai_to_move()}),
        )
    }

    /// The player's rooms, newest first, plus open invitations to them.
    pub fn chess_rooms(&self, steam: &str) -> Result<Vec<Value>> {
        let row = game_row(&self.connection, "chess")?;
        let mut statement = self.connection.prepare(&format!(
            "SELECT {ROOM_COLUMNS} FROM arcade_rooms WHERE (white = ?1 OR black = ?1 OR invited = ?1) ORDER BY created_unix_ms DESC LIMIT 10"
        ))?;
        let rows: Vec<(Room, String)> = statement
            .query_map([steam], room_row)?
            .collect::<std::result::Result<_, _>>()?;
        rows.into_iter()
            .map(|(mut found, data)| {
                let value: Value =
                    serde_json::from_str(&data).map_err(|_| ArcadeError::Corrupt("room".into()))?;
                found.game = chess::Game::from_json(&value)
                    .map_err(|_| ArcadeError::Corrupt("room".into()))?;
                Ok(found.view(Some(steam), row.turn_seconds))
            })
            .collect()
    }

    pub fn chess_rating(&self, steam: &str) -> Result<Value> {
        let found: Option<(i64, i64)> = self
            .connection
            .query_row(
                "SELECT elo, games FROM arcade_ratings WHERE game = 'chess' AND steam = ?1",
                [steam],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()?;
        let (elo, games) = found.unwrap_or((ELO_START, 0));
        Ok(json!({"game": "chess", "steam": steam, "elo": elo, "games": games}))
    }

    // ---- replayed runs (snake, Tower Drop, Uranium Rush) ------------------------

    /// Issue a snake run (A2's route; [`ArcadeStore::run_start`] for any replayed game).
    pub fn snake_start(
        &mut self,
        node: &str,
        steam: &str,
        request_id: &str,
        now: i64,
    ) -> Result<Value> {
        self.run_start(node, steam, "snake", request_id, now)
    }

    /// Issue a run of a replayed game: the client plays it with this seed and
    /// sends the input log to the node, which replays it.
    pub fn run_start(
        &mut self,
        node: &str,
        steam: &str,
        game: &str,
        request_id: &str,
        now: i64,
    ) -> Result<Value> {
        let rules = catalog(game)
            .and_then(|entry| entry.run)
            .ok_or(ArcadeError::NotFound("no-game"))?;
        // Snake keeps A2's request digest, so a retried A2 start still replays.
        let body = if game == "snake" {
            digest(&["snake-start", node, steam])
        } else {
            digest(&["run-start", node, steam, game])
        };
        let scope = if game == "snake" {
            "snake-start"
        } else {
            "run-start"
        };
        let tx = self
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        if let Some(response) = replayed(&tx, request_id, scope, &body)? {
            return Ok(response);
        }
        require_available(&tx, game, node)?;
        // L9-12 A4: a seed is drawn per start, so starts are limited per player
        // and game; replaced (unfinished) runs count.
        let recent: i64 = tx.query_row(
            "SELECT count(*) FROM arcade_runs WHERE steam = ?1 AND game = ?2 AND issued_unix_ms > ?3",
            params![steam, game, now - 3_600_000],
            |row| row.get(0),
        )?;
        if recent >= rules.starts_per_hour {
            return Err(ArcadeError::Refused("too-many-starts"));
        }
        // L9-13 #6: a node can't fill the table with made-up players either.
        let from_node: i64 = tx.query_row(
            "SELECT count(*) FROM arcade_runs WHERE node = ?1 AND issued_unix_ms > ?2",
            params![node, now - 3_600_000],
            |row| row.get(0),
        )?;
        if from_node >= MAX_NODE_STARTS_PER_HOUR {
            return Err(ArcadeError::Refused("node-too-many-starts"));
        }
        // One open run per player (L9-06 #2), across all replayed games: a new
        // start ends the old one, so nobody can hold many seeds and play the best.
        tx.execute(
            "UPDATE arcade_runs SET state = 'expired', reason = 'replaced', finished_unix_ms = ?2 WHERE steam = ?1 AND state = 'issued'",
            params![steam, now],
        )?;
        let run = format!("{}-{}", rules.prefix, random_id()?);
        let seed = arcade_rng::hex(
            &arcade_rng::fresh_secret().map_err(|error| ArcadeError::Corrupt(error.to_string()))?,
        );
        tx.execute(
            "INSERT INTO arcade_runs (run, game, steam, node, seed, issued_unix_ms, state) VALUES (?1, ?2, ?3, ?4, ?5, ?6, 'issued')",
            params![run, game, steam, node, seed, now],
        )?;
        let response = json!({
            "schema": crate::arcade::SCHEMA,
            "game": game,
            "run": run,
            "seed": seed,
            "rulesVersion": rules.rules,
            "maxTicks": rules.max_ticks,
            "issuedAtUnixMs": now,
            "replay": false,
        });
        remember(&tx, request_id, scope, &body, &response, now)?;
        tx.commit()?;
        Ok(response)
    }

    /// A2's snake finish, with no flags (A2 nodes send none).
    #[allow(clippy::too_many_arguments)]
    pub fn snake_finish(
        &mut self,
        node: &str,
        steam: &str,
        run: &str,
        verified: bool,
        reason: &str,
        score: i64,
        ticks: i64,
        request_id: &str,
        now: i64,
    ) -> Result<Value> {
        self.run_finish(
            node,
            steam,
            run,
            verified,
            reason,
            score,
            ticks,
            &[],
            "",
            request_id,
            now,
        )
    }

    /// The node's verdict on a run it replayed. The Controller checks the run
    /// is the player's, issued and unfinished, and that its length fits the
    /// time since it was issued (plus 10 %). A verified run with flags
    /// (design §4.3) is kept but counts on no board until the owner clears it.
    #[allow(clippy::too_many_arguments)]
    pub fn run_finish(
        &mut self,
        node: &str,
        steam: &str,
        run: &str,
        verified: bool,
        reason: &str,
        score: i64,
        ticks: i64,
        flags: &[String],
        log: &str,
        request_id: &str,
        now: i64,
    ) -> Result<Value> {
        let entry = run_game(run).ok_or(ArcadeError::NotFound("no-run"))?;
        let rules = entry.run.ok_or(ArcadeError::NotFound("no-run"))?;
        let mut flags: Vec<String> = flags
            .iter()
            .filter(|flag| RUN_FLAGS.contains(&flag.as_str()))
            .cloned()
            .collect();
        flags.sort();
        flags.dedup();
        let joined = flags.join(",");
        let (scope, body) = if entry.id == "snake" && flags.is_empty() {
            (
                "snake-finish",
                digest(&[
                    "snake-finish",
                    node,
                    steam,
                    run,
                    &verified.to_string(),
                    reason,
                    &score.to_string(),
                    &ticks.to_string(),
                ]),
            )
        } else {
            (
                "run-finish",
                digest(&[
                    "run-finish",
                    node,
                    steam,
                    run,
                    &verified.to_string(),
                    reason,
                    &score.to_string(),
                    &ticks.to_string(),
                    &joined,
                    log,
                ]),
            )
        };
        let tx = self
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        if let Some(response) = replayed(&tx, request_id, scope, &body)? {
            return Ok(response);
        }
        let found: Option<(String, String, i64, String, String)> = tx
            .query_row(
                "SELECT steam, state, issued_unix_ms, seed, node FROM arcade_runs WHERE run = ?1 AND game = ?2",
                params![run, entry.id],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?, row.get(4)?)),
            )
            .optional()?;
        let (owner, state, issued, seed, started_on) =
            found.ok_or(ArcadeError::NotFound("no-run"))?;
        if owner != steam {
            return Err(ArcadeError::Refused("not-your-run"));
        }
        // L9-12 A9: only the node that issued the run may finish it, and only
        // while the game is open there (closed mid-run: the run never counts).
        if started_on != node {
            return Err(ArcadeError::Refused("not-your-node"));
        }
        require_available(&tx, entry.id, node)?;
        if state != "issued" {
            return Err(ArcadeError::Refused("run-finished"));
        }
        // The node's own rule (SnakeVerifier.AllowedTicks): 60 ticks/s plus 10 %, plus 60.
        let allowed = (now - issued).max(0) * 66 / 1000 + 60;
        // L9-12 A3, L9-13 #2: the Controller replays every replayed game from
        // its log (arcade_replay). A verdict that comes without a log (an A2
        // node) is flagged `not-replayed`: it counts once the owner clears it.
        let derived = match entry.id {
            _ if !verified || log.is_empty() => None,
            "tower_drop" => Some(arcade_replay::tower_replay(&seed, log)),
            "uranium_rush" => Some(arcade_replay::rush_replay(&seed, log)),
            "snake" => Some(arcade_replay::snake_replay(&seed, log)),
            _ => None,
        };
        if verified && derived.is_none() {
            flags.push(NOT_REPLAYED.to_string());
        }
        let bound_ok = match entry.id {
            "snake" => score % 10 == 0 && score <= arcade_replay::snake_max_score(ticks),
            "uranium_rush" => {
                ticks == arcade_replay::RUSH_SHIFT_TICKS
                    && arcade_replay::rush_max_score(&seed).is_some_and(|max| score <= max)
            }
            _ => true,
        };
        let (state, reason) = if !verified {
            ("refused", reason.to_string())
        } else if !(0..=rules.max_ticks).contains(&ticks) || score < 0 || !bound_ok {
            ("refused", "out-of-range".to_string())
        } else if ticks > allowed {
            ("refused", "too-fast".to_string())
        } else if let Some(Err(code)) = &derived {
            ("refused", format!("controller-{code}"))
        } else if let Some(Ok(replay)) = &derived
            && (replay.score != score || replay.ticks != ticks)
        {
            ("refused", "score-mismatch".to_string())
        } else {
            ("verified", String::new())
        };
        // The Controller's own flags join the node's.
        if let Some(Ok(replay)) = &derived {
            for flag in &replay.flags {
                if !flags.contains(flag) {
                    flags.push(flag.clone());
                }
            }
        }
        flags.sort();
        tx.execute(
            "UPDATE arcade_runs SET state = ?2, score = ?3, ticks = ?4, reason = ?5, finished_unix_ms = ?6 WHERE run = ?1",
            params![run, state, score, ticks, reason, now],
        )?;
        let flagged = state == "verified" && !flags.is_empty();
        if flagged {
            crate::arcade_boards::flag_run(&tx, run, entry.id, steam, score, &flags, now)?;
        }
        let best: Option<i64> = tx.query_row(
            "SELECT max(score) FROM arcade_runs WHERE game = ?1 AND steam = ?2 AND state = 'verified'",
            params![entry.id, steam],
            |row| row.get(0),
        )?;
        let response = json!({
            "schema": crate::arcade::SCHEMA,
            "game": entry.id,
            "run": run,
            "state": state,
            "reason": if reason.is_empty() { None } else { Some(reason) },
            "score": score,
            "ticks": ticks,
            "best": best,
            "flags": if flagged { flags.clone() } else { Vec::new() },
            "counted": state == "verified" && !flagged,
            "replay": false,
        });
        remember(&tx, request_id, scope, &body, &response, now)?;
        tx.commit()?;
        Ok(response)
    }
    /// The best verified snake scores (A3 builds the weekly boards on this).
    pub fn snake_best(&self, limit: i64) -> Result<Vec<Value>> {
        let mut statement = self.connection.prepare(
            "SELECT steam, max(score), count(*) FROM arcade_runs WHERE game = 'snake' AND state = 'verified' GROUP BY steam ORDER BY max(score) DESC LIMIT ?1",
        )?;
        let rows = statement
            .query_map([limit.clamp(1, 100)], |row| {
                Ok(json!({"steam": row.get::<_, String>(0)?, "best": row.get::<_, i64>(1)?, "runs": row.get::<_, i64>(2)?}))
            })?
            .collect::<std::result::Result<Vec<_>, _>>()?;
        Ok(rows)
    }

    // ---- the sweeper -----------------------------------------------------------

    /// Turn clocks (§4.4): a blackjack hand left alone stands and settles; a
    /// chess player who misses the clock twice forfeits; old invitations and
    /// unfinished snake runs expire. Safe to run any time, as often as wanted.
    pub fn sweep_games(&mut self, now: i64) -> Result<Value> {
        // L9-13 #4: a file whose tables lack a column this build writes is
        // not swept at all (one failing step would undo every other).
        let problems = self.schema_problems()?;
        if !problems.is_empty() {
            return Err(ArcadeError::Corrupt(format!(
                "schema-mismatch: {}",
                problems.join("; ")
            )));
        }
        let tx = self
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        // Today's and tomorrow's secrets exist even on a day with no deals, so
        // each day's commitment is published before its first round (L9-06).
        epoch_secret(&tx, seed_day(now))?;
        let mut stood = 0;
        let stale: Vec<String> = {
            let mut statement = tx.prepare(
                "SELECT round FROM arcade_rounds WHERE game = 'blackjack' AND state = 'open' AND deadline_unix_ms < ?1",
            )?;
            statement
                .query_map([now], |row| row.get(0))?
                .collect::<std::result::Result<_, _>>()?
        };
        for round in stale {
            if let Some(mut record) = bj_round(&tx, "round = ?1", &round)? {
                let (mut hand, seed) = bj_rebuild(&tx, &record)?;
                if !hand.settled() {
                    hand.act(bj::Action::Stand).map_err(ArcadeError::Refused)?;
                }
                record.actions = hand.actions.clone();
                bj_finish(&tx, &record, &hand, &seed, now)?;
                notice(
                    &tx,
                    &record.steam,
                    "Blackjack: your hand stood on the turn clock and was settled.",
                    now,
                )?;
                stood += 1;
            }
        }
        let row = game_row(&tx, "chess")?;
        let rooms: Vec<String> = {
            let mut statement = tx.prepare(
                "SELECT room FROM arcade_rooms WHERE state IN ('waiting', 'playing') AND deadline_unix_ms < ?1",
            )?;
            statement
                .query_map([now], |row| row.get(0))?
                .collect::<std::result::Result<_, _>>()?
        };
        let (mut expired, mut forfeited) = (0, 0);
        for room in rooms {
            let mut found = load_room(&tx, &room)?;
            if found.state == "waiting" {
                found.state = "over".into();
                found.result = Some("invitation expired".into());
                expired += 1;
            } else if found.ai_to_move() {
                // The AI never runs out of time; the HTTP layer moves it.
                continue;
            } else {
                let color = found.game.position().side_to_move();
                let missed = match color {
                    chess::Color::White => {
                        found.missed_white += 1;
                        found.missed_white
                    }
                    chess::Color::Black => {
                        found.missed_black += 1;
                        found.missed_black
                    }
                };
                if missed >= 2 {
                    end_room(
                        &tx,
                        &mut found,
                        Some(color.opposite()),
                        &format!("{} missed the clock twice", color.name()),
                        now,
                    )?;
                    forfeited += 1;
                } else {
                    found.deadline = now + row.turn_seconds * 1000;
                    if let Some(seat) = found.player_of(color).map(str::to_string) {
                        notice(
                            &tx,
                            &seat,
                            &format!(
                                "Klang Chess {}: your clock ran out once. Miss it again and you forfeit.",
                                found.room
                            ),
                            now,
                        )?;
                    }
                }
            }
            save_room(&tx, &found, now)?;
        }
        let runs = tx.execute(
            "UPDATE arcade_runs SET state = 'expired', finished_unix_ms = ?1 WHERE state = 'issued' AND issued_unix_ms < ?2",
            params![now, now - (SNAKE_MAX_TICKS * 1000 / 60) * 11 / 10 - 120_000],
        )?;
        // A4: Hi-Lo hands left alone cash out.
        let hilo = crate::arcade_casino::sweep_hilo(&tx, now)?;
        // A4: games of 10,000 left alone are played out by the reference strategy.
        let dice = crate::arcade_dice::sweep_dice(&tx, now)?;
        // A4: hold'em turn clocks.
        let holdem = crate::arcade_tables::sweep_tables(&tx, now)?;
        let pots = crate::arcade_tables::sweep_pots(&tx, now)?;
        // A4: shared roulette wheels whose betting window has closed.
        let wheels = crate::arcade_tables::sweep_wheels(&tx, now)?;
        // L9-15 #11: closed tables are kept 30 days, then dropped.
        crate::arcade_tables::sweep_closed(&tx, now)?;
        // A3: close every week that has ended and pay its prizes, once.
        let weeks = crate::arcade_boards::close_weeks(&tx, now)?;
        // L9-12 A7: expired puzzles and old game requests.
        let (puzzles, requests) = crate::arcade_boards::sweep_rows(&tx, now)?;
        // L9-13 #6: old finished runs (each player's best is kept).
        let old_runs = crate::arcade_boards::sweep_runs(&tx, now)?;
        tx.commit()?;
        Ok(
            json!({"blackjackStood": stood, "invitesExpired": expired, "chessForfeited": forfeited, "snakeExpired": runs, "weeksClosed": weeks, "puzzlesExpired": puzzles, "requestsSwept": requests, "runsSwept": old_runs, "hiloCashed": hilo, "dicePlayedOut": dice, "holdemTimedOut": holdem, "diceTableTurns": pots, "wheelsSpun": wheels}),
        )
    }
}
