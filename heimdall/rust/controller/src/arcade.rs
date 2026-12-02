//! L8 slice A1: the arcade wallet (`heimdall/docs/ARCADE-DESIGN.md` §2, §5).
//!
//! The Controller holds every player's arcade tokens in its own database,
//! `arcade.db` (design T1), beside `authority.db`. Nothing here touches the
//! authority tables.
//!
//! - **Journal, not counters.** Every change is one transaction of entries
//!   `(account, bucket, delta)` that sums to zero. Tokens enter circulation
//!   only from the `mint` account and leave only back into it, so the tokens in
//!   circulation are always `-mint`. `arcade_accounts` caches the sums and
//!   [`ArcadeStore::verify`] checks the cache against the journal.
//! - **Buckets.** `bonus` (free, never cashable), `cashable` (bought and their
//!   winnings), `arriving` (bought, not yet usable: the world has not saved
//!   the credit debit yet), `held` (being cashed out).
//! - **Idempotency.** Every write carries a 32-hex `requestId`. The same id
//!   with the same body returns the first response and changes nothing; a
//!   different body is refused (`request-conflict`).
//! - **Banking orders and `bank_seq` (§2.7a).** Each home node's orders get a
//!   strictly increasing sequence number. The node applies one order at a
//!   time on the game thread and writes the order's number into the world in
//!   the same tick, so the world's `bank_seq` says exactly which orders the
//!   world holds. On every boot (a new bridge session) banking on that node is
//!   closed until [`ArcadeStore::reconcile`] has compared the world's number
//!   with the ledger: lost buys are voided, lost cash-outs are paid again
//!   once, and settled buys a restored backup lost are charged again (claw
//!   back, then debt).
//!
//! Never real money: buying needs the owner's one-time confirmation that the
//! cluster does not sell Space Credits for real money (design §5, decision 8).

use rusqlite::{Connection, OptionalExtension, Transaction, TransactionBehavior, params};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::path::Path;
use std::time::Duration;

pub const SCHEMA: &str = "heimdall.arcade.v1";
/// `HRAC`: an arcade database, never confused with `authority.db` (`HRMN`).
pub const APPLICATION_ID: i32 = 0x4852_4143;
/// 2 (A2): adds the game tables; a version-1 file gains them on open.
/// 3 (A3): the board tables. 4 (L9-13 #4): `arcade_weeks` gained columns
/// during A3, so a file made by an early A3 build gains them on open
/// ([`migrate_columns`]); any other missing column stops the sweeper.
/// 5 (A4): the casino tables (`arcade_tables`), tables only.
pub const SCHEMA_VERSION: i32 = 5;
pub const DAY_MS: i64 = 86_400_000;
pub const MAX_HISTORY: i64 = 100;
pub const MAX_JOURNAL_PAGE: i64 = 1000;
pub const MAX_REASON_CHARS: usize = 200;
pub const MINT: &str = "mint";
pub const BUCKETS: [&str; 4] = ["bonus", "cashable", "arriving", "held"];

#[derive(Debug)]
pub enum ArcadeError {
    Sql(rusqlite::Error),
    NotArcadeDatabase {
        application_id: i32,
        version: i32,
    },
    /// 400: the request itself is malformed or out of range.
    Invalid(&'static str),
    /// 403: refused by a rule (disabled, cap, not a home node, ...).
    Refused(&'static str),
    /// 404.
    NotFound(&'static str),
    /// 409: the same request id with another body, a stale session, or a
    /// state that does not allow the step.
    Conflict(&'static str),
    /// 409 `busy`: one banking order at a time.
    Busy(&'static str),
    /// 500: the journal and its cache disagree.
    Corrupt(String),
}

impl From<rusqlite::Error> for ArcadeError {
    fn from(error: rusqlite::Error) -> Self {
        Self::Sql(error)
    }
}

pub type Result<T> = std::result::Result<T, ArcadeError>;

pub fn player(steam: &str) -> String {
    format!("p:{steam}")
}

// ---- settings ---------------------------------------------------------------

/// The cluster-wide settings A1 uses (design §5). Missing keys take these
/// defaults; game settings arrive with A2.
#[derive(Clone, Debug, PartialEq)]
pub struct Settings {
    pub enabled: bool,
    pub daily_gift: i64,
    pub free_cap: i64,
    /// Minutes east of UTC; `UTC` is 0.
    pub day_offset_minutes: i64,
    pub day_timezone: String,
    pub gift_gate: bool,
    pub buy_rate_sc: i64,
    pub sell_rate_sc: i64,
    pub max_tokens_per_order: i64,
    pub cashout_daily_cap_player: Option<i64>,
    pub cashout_daily_cap_cluster: Option<i64>,
    pub buy_daily_cap_player: Option<i64>,
    pub buying_enabled: bool,
    pub no_real_money_confirmed: Option<Value>,
    pub home_nodes: Vec<String>,
    pub casino_winners_board: bool,
    /// A3: prizes per board and place, paid once a week as free tokens.
    pub weekly_prizes: Vec<WeeklyPrize>,
    /// Always `false`: prizes are free (bonus) tokens and never cashable (§3.4).
    pub prizes_cashable: bool,
    /// Prizes may take a player's free tokens past the free cap, up to this many times it.
    pub prize_ceiling_multiplier: i64,
    /// Tower of Hanoi: disks in a new game (3 to 15).
    pub hanoi_disks: i64,
    /// A4: Ore Reels' pay table (its return is checked before it is saved).
    pub ore_reels_pays: crate::arcade_casino::OreReelsPays,
    /// A4: 10,000 dice's par table (its return is simulated before it is saved).
    pub dice_par_table: crate::arcade_dice::ParTable,
    /// A4: hold'em's rake, in percent of the pot (0 to 10), and its cap per hand.
    pub holdem_rake_percent: i64,
    pub holdem_rake_cap: i64,
}

/// One weekly prize: `tokens` for `place` on `board`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WeeklyPrize {
    pub board: String,
    pub place: i64,
    pub tokens: i64,
}

/// The shipped prize amounts: 50, 30 and 20 free tokens for the top three of
/// each arcade and puzzle board. The casino board and the Elo board carry none.
/// Nothing is paid until the owner turns prizes on (`/v1/arcade/prizes`, off by
/// default, the owner's decision replacing L9-12 A8).
pub fn default_weekly_prizes() -> Vec<WeeklyPrize> {
    let mut prizes = Vec::new();
    for board in crate::arcade_boards::SCORE_BOARDS {
        for (place, tokens) in [(1, 50), (2, 30), (3, 20)] {
            prizes.push(WeeklyPrize {
                board: board.to_string(),
                place,
                tokens,
            });
        }
    }
    prizes
}
impl Default for Settings {
    fn default() -> Self {
        Self {
            enabled: false,
            daily_gift: 15,
            free_cap: 100,
            day_offset_minutes: 0,
            day_timezone: "UTC".into(),
            gift_gate: false,
            buy_rate_sc: 1000,
            sell_rate_sc: 800,
            max_tokens_per_order: 100_000,
            cashout_daily_cap_player: None,
            cashout_daily_cap_cluster: None,
            buy_daily_cap_player: None,
            buying_enabled: false,
            no_real_money_confirmed: None,
            home_nodes: Vec::new(),
            casino_winners_board: true,
            weekly_prizes: default_weekly_prizes(),
            prizes_cashable: false,
            prize_ceiling_multiplier: 3,
            hanoi_disks: 7,
            ore_reels_pays: crate::arcade_casino::OreReelsPays::default(),
            dice_par_table: crate::arcade_dice::ParTable::default(),
            holdem_rake_percent: 5,
            holdem_rake_cap: 10,
        }
    }
}

pub const SETTING_KEYS: [&str; 23] = [
    "enabled",
    "daily_gift",
    "free_cap",
    "day_timezone",
    "gift_gate",
    "buy_rate_sc",
    "sell_rate_sc",
    "max_tokens_per_order",
    "cashout_daily_cap_player",
    "cashout_daily_cap_cluster",
    "buy_daily_cap_player",
    "buying_enabled",
    "no_real_money_confirmed",
    "home_nodes",
    "casino_winners_board",
    "weekly_prizes",
    "prizes_cashable",
    "prize_ceiling_multiplier",
    "hanoi_disks",
    "ore_reels_pays",
    "dice_par_table",
    "holdem_rake_percent",
    "holdem_rake_cap",
];

/// `UTC`, `+HH:MM` or `-HH:MM` to minutes east of UTC. A fixed offset only:
/// A1 carries no time-zone database, so daylight saving is not followed.
pub fn parse_timezone(value: &str) -> Option<i64> {
    if value == "UTC" {
        return Some(0);
    }
    let (sign, rest) = match value.as_bytes().first()? {
        b'+' => (1, &value[1..]),
        b'-' => (-1, &value[1..]),
        _ => return None,
    };
    let (hours, minutes) = rest.split_once(':')?;
    if hours.len() != 2 || minutes.len() != 2 {
        return None;
    }
    let hours: i64 = hours.parse().ok()?;
    let minutes: i64 = minutes.parse().ok()?;
    if hours > 14 || minutes > 59 {
        return None;
    }
    Some(sign * (hours * 60 + minutes))
}

fn valid_node_name(value: &str) -> bool {
    (1..=64).contains(&value.len())
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.'))
}

/// `[{board, place, tokens}]`: a board that may carry prizes, places 1 to 10,
/// 1 to 1,000 tokens, each (board, place) once, at most 100 rows.
fn parse_prizes(value: &Value) -> Option<Vec<WeeklyPrize>> {
    let rows = value.as_array()?;
    if rows.len() > 100 {
        return None;
    }
    let mut prizes: Vec<WeeklyPrize> = Vec::new();
    for row in rows {
        let board = row.get("board")?.as_str()?;
        if !crate::arcade_boards::PRIZE_BOARDS.contains(&board) {
            return None;
        }
        let place = row
            .get("place")?
            .as_i64()
            .filter(|place| (1..=10).contains(place))?;
        let tokens = row
            .get("tokens")?
            .as_i64()
            .filter(|tokens| (1..=1000).contains(tokens))?;
        if prizes
            .iter()
            .any(|known| known.board == board && known.place == place)
        {
            return None;
        }
        prizes.push(WeeklyPrize {
            board: board.to_string(),
            place,
            tokens,
        });
    }
    Some(prizes)
}

fn optional_cap(value: &Value) -> Option<Option<i64>> {
    match value {
        Value::Null => Some(None),
        Value::Number(_) => value.as_i64().filter(|cap| *cap > 0).map(Some),
        _ => None,
    }
}

impl Settings {
    /// Apply one stored value. `Err` names the invalid key.
    fn apply(&mut self, key: &str, value: &Value) -> std::result::Result<(), &'static str> {
        let positive = |value: &Value| value.as_i64().filter(|number| *number > 0);
        match key {
            "enabled" => self.enabled = value.as_bool().ok_or("enabled")?,
            "daily_gift" => {
                self.daily_gift = value
                    .as_i64()
                    .filter(|gift| (10..=20).contains(gift))
                    .ok_or("daily_gift")?
            }
            "free_cap" => {
                self.free_cap = value
                    .as_i64()
                    .filter(|cap| (1..=1_000_000).contains(cap))
                    .ok_or("free_cap")?
            }
            "day_timezone" => {
                let text = value.as_str().ok_or("day_timezone")?;
                self.day_offset_minutes = parse_timezone(text).ok_or("day_timezone")?;
                self.day_timezone = text.to_string();
            }
            "gift_gate" => {
                // The eligibility gate needs L1 playtime data; A1 ships it off
                // and refuses to turn it on rather than pretend to check it.
                if value.as_bool().ok_or("gift_gate")? {
                    return Err("gift_gate");
                }
                self.gift_gate = false;
            }
            // L9-14 audit: rates at most 1e9 SC a token, so tokens x rate and the
            // re-apply's shortfall + rate stay far from i64 overflow.
            "buy_rate_sc" => {
                self.buy_rate_sc = positive(value)
                    .filter(|rate| *rate <= 1_000_000_000)
                    .ok_or("buy_rate_sc")?
            }
            "sell_rate_sc" => {
                self.sell_rate_sc = positive(value)
                    .filter(|rate| *rate <= 1_000_000_000)
                    .ok_or("sell_rate_sc")?
            }
            "max_tokens_per_order" => {
                self.max_tokens_per_order = value
                    .as_i64()
                    .filter(|max| (1..=1_000_000_000).contains(max))
                    .ok_or("max_tokens_per_order")?
            }
            "cashout_daily_cap_player" => {
                self.cashout_daily_cap_player =
                    optional_cap(value).ok_or("cashout_daily_cap_player")?
            }
            "cashout_daily_cap_cluster" => {
                self.cashout_daily_cap_cluster =
                    optional_cap(value).ok_or("cashout_daily_cap_cluster")?
            }
            "buy_daily_cap_player" => {
                self.buy_daily_cap_player = optional_cap(value).ok_or("buy_daily_cap_player")?
            }
            "buying_enabled" => self.buying_enabled = value.as_bool().ok_or("buying_enabled")?,
            "no_real_money_confirmed" => {
                self.no_real_money_confirmed = match value {
                    Value::Null => None,
                    Value::Object(_) => Some(value.clone()),
                    _ => return Err("no_real_money_confirmed"),
                }
            }
            "home_nodes" => {
                let nodes = value.as_array().ok_or("home_nodes")?;
                let mut names = Vec::new();
                for node in nodes {
                    let name = node
                        .as_str()
                        .filter(|name| valid_node_name(name))
                        .ok_or("home_nodes")?;
                    if !names.iter().any(|known: &String| known == name) {
                        names.push(name.to_string());
                    }
                }
                if names.len() > 256 {
                    return Err("home_nodes");
                }
                self.home_nodes = names;
            }
            "casino_winners_board" => {
                self.casino_winners_board = value.as_bool().ok_or("casino_winners_board")?
            }
            "weekly_prizes" => self.weekly_prizes = parse_prizes(value).ok_or("weekly_prizes")?,
            "prizes_cashable" => {
                // Prizes are free tokens only (§3.4, coordinator A3): never cashable.
                if value.as_bool().ok_or("prizes_cashable")? {
                    return Err("prizes_cashable");
                }
                self.prizes_cashable = false;
            }
            "prize_ceiling_multiplier" => {
                self.prize_ceiling_multiplier = value
                    .as_i64()
                    .filter(|multiplier| (1..=10).contains(multiplier))
                    .ok_or("prize_ceiling_multiplier")?
            }
            "hanoi_disks" => {
                self.hanoi_disks = value
                    .as_i64()
                    .filter(|disks| (3..=15).contains(disks))
                    .ok_or("hanoi_disks")?
            }
            "ore_reels_pays" => {
                self.ore_reels_pays =
                    crate::arcade_casino::OreReelsPays::parse(value).ok_or("ore_reels_pays")?
            }
            "dice_par_table" => {
                // Its return is simulated in `put_setting`, once, when the owner saves it.
                self.dice_par_table =
                    crate::arcade_dice::ParTable::parse(value).ok_or("dice_par_table")?
            }
            "holdem_rake_percent" => {
                self.holdem_rake_percent = value
                    .as_i64()
                    .filter(|percent| (0..=10).contains(percent))
                    .ok_or("holdem_rake_percent")?
            }
            "holdem_rake_cap" => {
                self.holdem_rake_cap = value
                    .as_i64()
                    .filter(|cap| (0..=1000).contains(cap))
                    .ok_or("holdem_rake_cap")?
            }
            _ => return Err("unknown-setting"),
        }
        Ok(())
    }

    /// Rules across keys, checked before any change is stored.
    fn check(&self) -> std::result::Result<(), &'static str> {
        if self.sell_rate_sc > self.buy_rate_sc {
            return Err("sell-above-buy");
        }
        if self.buying_enabled && self.no_real_money_confirmed.is_none() {
            return Err("no-real-money-unconfirmed");
        }
        Ok(())
    }

    pub fn to_json(&self) -> Value {
        json!({
            "enabled": self.enabled,
            "daily_gift": self.daily_gift,
            "free_cap": self.free_cap,
            "day_timezone": self.day_timezone,
            "gift_gate": self.gift_gate,
            "buy_rate_sc": self.buy_rate_sc,
            "sell_rate_sc": self.sell_rate_sc,
            "max_tokens_per_order": self.max_tokens_per_order,
            "cashout_daily_cap_player": self.cashout_daily_cap_player,
            "cashout_daily_cap_cluster": self.cashout_daily_cap_cluster,
            "buy_daily_cap_player": self.buy_daily_cap_player,
            "buying_enabled": self.buying_enabled,
            "no_real_money_confirmed": self.no_real_money_confirmed,
            "home_nodes": self.home_nodes,
            "casino_winners_board": self.casino_winners_board,
            "weekly_prizes": self.weekly_prizes.iter().map(|prize| json!({"board": prize.board, "place": prize.place, "tokens": prize.tokens})).collect::<Vec<_>>(),
            "prizes_cashable": self.prizes_cashable,
            "prize_ceiling_multiplier": self.prize_ceiling_multiplier,
            "hanoi_disks": self.hanoi_disks,
            "ore_reels_pays": self.ore_reels_pays.to_json(),
            "ore_reels_rtp": self.ore_reels_pays.rtp(),
            "dice_par_table": self.dice_par_table.to_json(),
            "holdem_rake_percent": self.holdem_rake_percent,
            "holdem_rake_cap": self.holdem_rake_cap,
        })
    }

    /// The cluster day number of `now` in the owner's time zone.
    pub fn day(&self, now: i64) -> i64 {
        (now + self.day_offset_minutes * 60_000).div_euclid(DAY_MS)
    }

    /// The first Unix millisecond of cluster day `day`.
    pub fn day_start(&self, day: i64) -> i64 {
        day * DAY_MS - self.day_offset_minutes * 60_000
    }
}

// ---- orders -----------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OrderKind {
    Buy,
    Sell,
}

impl OrderKind {
    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "buy" => Some(Self::Buy),
            "sell" => Some(Self::Sell),
            _ => None,
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Self::Buy => "buy",
            Self::Sell => "sell",
        }
    }
}

/// One banking order as the node applies it: credits change on the player's
/// identity by `credit_delta` and the world's `bank_seq` becomes `seq`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Ticket {
    pub seq: i64,
    pub kind: OrderKind,
    pub steam: String,
    pub identity: i64,
    pub tokens: i64,
    /// Credits the world must change by: negative for a buy, positive for a
    /// sell. For a buy re-applied after a backup restore it is the part still
    /// owed (`credits_due`), and the node may take less if the player has less.
    pub credit_delta: i64,
    pub reapply: bool,
}

impl Ticket {
    pub fn to_json(&self) -> Value {
        json!({
            "seq": self.seq,
            "kind": self.kind.name(),
            "steam": self.steam,
            "identity": self.identity.to_string(),
            "tokens": self.tokens,
            "creditDelta": self.credit_delta,
            "reapply": self.reapply,
        })
    }
}

/// What the node did with a ticket.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Applied {
    /// The credits changed by `credits_moved` (absolute) and the world's
    /// `bank_seq` is now `world_bank_seq`, in one game tick.
    Done {
        world_bank_seq: i64,
        credits_moved: i64,
    },
    /// Nothing changed in the world (not enough credits, no account, banking
    /// unavailable). The world's `bank_seq` did not move.
    Failed,
}

#[derive(Debug, PartialEq, Eq)]
pub struct ReconcilePlan {
    pub open: bool,
    pub apply: Vec<Ticket>,
    pub voided: Vec<i64>,
    pub settled: Vec<i64>,
}

// ---- store ------------------------------------------------------------------

pub struct ArcadeStore {
    pub(crate) connection: Connection,
}

const TABLES: &str = "
CREATE TABLE IF NOT EXISTS arcade_accounts (
    account TEXT NOT NULL,
    bucket TEXT NOT NULL,
    balance INTEGER NOT NULL,
    PRIMARY KEY (account, bucket)
) WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS arcade_tx (
    tx INTEGER PRIMARY KEY AUTOINCREMENT,
    kind TEXT NOT NULL,
    steam TEXT,
    node TEXT,
    order_seq INTEGER,
    request_id TEXT,
    actor TEXT NOT NULL,
    reason TEXT NOT NULL,
    at_unix_ms INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS arcade_tx_steam ON arcade_tx (steam, tx);
CREATE TABLE IF NOT EXISTS arcade_entries (
    tx INTEGER NOT NULL REFERENCES arcade_tx (tx),
    account TEXT NOT NULL,
    bucket TEXT NOT NULL,
    delta INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS arcade_entries_tx ON arcade_entries (tx);
CREATE TABLE IF NOT EXISTS arcade_requests (
    request_id TEXT PRIMARY KEY,
    scope TEXT NOT NULL,
    body_sha256 BLOB NOT NULL,
    response TEXT NOT NULL,
    at_unix_ms INTEGER NOT NULL
) WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS arcade_settings (
    key TEXT PRIMARY KEY,
    value TEXT NOT NULL,
    updated_unix_ms INTEGER NOT NULL,
    updated_by TEXT NOT NULL
) WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS arcade_gifts (
    steam TEXT NOT NULL,
    day INTEGER NOT NULL,
    tokens INTEGER NOT NULL,
    tx INTEGER NOT NULL,
    PRIMARY KEY (steam, day)
) WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS arcade_nodes (
    node TEXT PRIMARY KEY,
    session TEXT NOT NULL,
    state TEXT NOT NULL,
    last_seq INTEGER NOT NULL,
    world_bank_seq INTEGER NOT NULL,
    saved_bank_seq INTEGER NOT NULL,
    retired INTEGER NOT NULL DEFAULT 0,
    updated_unix_ms INTEGER NOT NULL
) WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS arcade_orders (
    node TEXT NOT NULL,
    seq INTEGER NOT NULL,
    kind TEXT NOT NULL,
    steam TEXT NOT NULL,
    identity INTEGER NOT NULL,
    tokens INTEGER NOT NULL,
    rate INTEGER NOT NULL,
    credits INTEGER NOT NULL,
    credits_due INTEGER NOT NULL,
    debt_repaid INTEGER NOT NULL DEFAULT 0,
    state TEXT NOT NULL,
    reapply INTEGER NOT NULL DEFAULT 0,
    request_id TEXT NOT NULL,
    created_unix_ms INTEGER NOT NULL,
    updated_unix_ms INTEGER NOT NULL,
    PRIMARY KEY (node, seq)
) WITHOUT ROWID;
CREATE INDEX IF NOT EXISTS arcade_orders_steam ON arcade_orders (steam, state);
CREATE TABLE IF NOT EXISTS arcade_debts (
    steam TEXT PRIMARY KEY,
    credits INTEGER NOT NULL
) WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS arcade_blocks (
    steam TEXT PRIMARY KEY,
    cashout INTEGER NOT NULL,
    reason TEXT NOT NULL,
    updated_unix_ms INTEGER NOT NULL
) WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS arcade_audit (
    seq INTEGER PRIMARY KEY AUTOINCREMENT,
    actor TEXT NOT NULL,
    action TEXT NOT NULL,
    subject TEXT NOT NULL,
    detail TEXT NOT NULL,
    at_unix_ms INTEGER NOT NULL
);
CREATE TABLE IF NOT EXISTS arcade_notices (
    seq INTEGER PRIMARY KEY AUTOINCREMENT,
    steam TEXT NOT NULL,
    text TEXT NOT NULL,
    at_unix_ms INTEGER NOT NULL,
    delivered INTEGER NOT NULL DEFAULT 0
);
CREATE INDEX IF NOT EXISTS arcade_notices_steam ON arcade_notices (steam, delivered);
";

/// One journal entry: `(account, bucket, delta)`.
pub(crate) type Entry<'a> = (&'a str, &'a str, i64);

pub(crate) struct TxMeta<'a> {
    pub(crate) kind: &'a str,
    pub(crate) steam: Option<&'a str>,
    pub(crate) node: Option<&'a str>,
    pub(crate) order_seq: Option<i64>,
    pub(crate) request_id: Option<&'a str>,
    pub(crate) actor: &'a str,
    pub(crate) reason: &'a str,
}

struct OrderRow {
    seq: i64,
    kind: OrderKind,
    steam: String,
    identity: i64,
    tokens: i64,
    rate: i64,
    credits: i64,
    credits_due: i64,
    debt_repaid: i64,
    state: String,
    reapply: bool,
}

impl OrderRow {
    fn ticket(&self) -> Ticket {
        let credit_delta = match self.kind {
            OrderKind::Buy => -self.credits_due,
            OrderKind::Sell => self.credits,
        };
        Ticket {
            seq: self.seq,
            kind: self.kind,
            steam: self.steam.clone(),
            identity: self.identity,
            tokens: self.tokens,
            credit_delta,
            reapply: self.reapply,
        }
    }
}

const ORDER_COLUMNS: &str =
    "seq, kind, steam, identity, tokens, rate, credits, credits_due, debt_repaid, state, reapply";

fn order_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<OrderRow> {
    let kind: String = row.get(1)?;
    Ok(OrderRow {
        seq: row.get(0)?,
        kind: OrderKind::parse(&kind).unwrap_or(OrderKind::Buy),
        steam: row.get(2)?,
        identity: row.get(3)?,
        tokens: row.get(4)?,
        rate: row.get(5)?,
        credits: row.get(6)?,
        credits_due: row.get(7)?,
        debt_repaid: row.get(8)?,
        state: row.get(9)?,
        reapply: row.get::<_, i64>(10)? != 0,
    })
}

pub(crate) fn digest(parts: &[&str]) -> [u8; 32] {
    let mut hash = Sha256::new();
    for part in parts {
        hash.update((part.len() as u64).to_be_bytes());
        hash.update(part.as_bytes());
    }
    hash.finalize().into()
}

pub(crate) fn balance(tx: &Connection, account: &str, bucket: &str) -> Result<i64> {
    Ok(tx
        .query_row(
            "SELECT balance FROM arcade_accounts WHERE account = ?1 AND bucket = ?2",
            params![account, bucket],
            |row| row.get(0),
        )
        .optional()?
        .unwrap_or(0))
}

/// Append one balanced transaction and update the cache.
pub(crate) fn post(
    tx: &Transaction<'_>,
    meta: &TxMeta<'_>,
    entries: &[Entry<'_>],
    now: i64,
) -> Result<i64> {
    let sum: i64 = entries.iter().map(|(_, _, delta)| *delta).sum();
    if sum != 0 {
        return Err(ArcadeError::Corrupt(format!(
            "unbalanced {} transaction",
            meta.kind
        )));
    }
    tx.execute(
        "INSERT INTO arcade_tx (kind, steam, node, order_seq, request_id, actor, reason, at_unix_ms)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
        params![
            meta.kind,
            meta.steam,
            meta.node,
            meta.order_seq,
            meta.request_id,
            meta.actor,
            meta.reason,
            now
        ],
    )?;
    let id = tx.last_insert_rowid();
    for (account, bucket, delta) in entries {
        if *delta == 0 {
            continue;
        }
        tx.execute(
            "INSERT INTO arcade_entries (tx, account, bucket, delta) VALUES (?1, ?2, ?3, ?4)",
            params![id, account, bucket, delta],
        )?;
        tx.execute(
            "INSERT INTO arcade_accounts (account, bucket, balance) VALUES (?1, ?2, ?3)
             ON CONFLICT (account, bucket) DO UPDATE SET balance = balance + excluded.balance",
            params![account, bucket, delta],
        )?;
        // Only the mint may go below zero.
        if *account != MINT && balance(tx, account, bucket)? < 0 {
            return Err(ArcadeError::Corrupt(format!(
                "{account} {bucket} would go negative"
            )));
        }
    }
    Ok(id)
}

pub(crate) fn audit(
    tx: &Transaction<'_>,
    actor: &str,
    action: &str,
    subject: &str,
    detail: &Value,
    now: i64,
) -> Result<()> {
    tx.execute(
        "INSERT INTO arcade_audit (actor, action, subject, detail, at_unix_ms) VALUES (?1, ?2, ?3, ?4, ?5)",
        params![actor, action, subject, detail.to_string(), now],
    )?;
    Ok(())
}

pub(crate) fn notice(tx: &Transaction<'_>, steam: &str, text: &str, now: i64) -> Result<()> {
    tx.execute(
        "INSERT INTO arcade_notices (steam, text, at_unix_ms) VALUES (?1, ?2, ?3)",
        params![steam, text, now],
    )?;
    Ok(())
}

/// The stored response for a replayed request, or `None` for a new one.
pub(crate) fn replayed(
    tx: &Connection,
    request_id: &str,
    scope: &str,
    body: &[u8; 32],
) -> Result<Option<Value>> {
    let recorded: Option<(String, Vec<u8>, String)> = tx
        .query_row(
            "SELECT scope, body_sha256, response FROM arcade_requests WHERE request_id = ?1",
            [request_id],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .optional()?;
    match recorded {
        None => Ok(None),
        Some((recorded_scope, recorded_body, response))
            if recorded_scope == scope && recorded_body == body[..] =>
        {
            let mut value: Value = serde_json::from_str(&response)
                .map_err(|_| ArcadeError::Corrupt("stored response".into()))?;
            value["replay"] = Value::Bool(true);
            Ok(Some(value))
        }
        Some(_) => Err(ArcadeError::Conflict("request-conflict")),
    }
}

pub(crate) fn remember(
    tx: &Transaction<'_>,
    request_id: &str,
    scope: &str,
    body: &[u8; 32],
    response: &Value,
    now: i64,
) -> Result<()> {
    tx.execute(
        "INSERT INTO arcade_requests (request_id, scope, body_sha256, response, at_unix_ms) VALUES (?1, ?2, ?3, ?4, ?5)",
        params![request_id, scope, &body[..], response.to_string(), now],
    )?;
    Ok(())
}

pub(crate) fn load_settings(connection: &Connection) -> Result<Settings> {
    let mut settings = Settings::default();
    let mut statement = connection.prepare("SELECT key, value FROM arcade_settings")?;
    let rows: Vec<(String, String)> = statement
        .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?
        .collect::<std::result::Result<_, _>>()?;
    for (key, value) in rows {
        let value: Value = serde_json::from_str(&value)
            .map_err(|_| ArcadeError::Corrupt(format!("setting {key}")))?;
        settings
            .apply(&key, &value)
            .map_err(|_| ArcadeError::Corrupt(format!("setting {key}")))?;
    }
    Ok(settings)
}

struct NodeRow {
    session: String,
    state: String,
    last_seq: i64,
    retired: bool,
}

fn node_row(tx: &Connection, node: &str) -> Result<Option<NodeRow>> {
    Ok(tx
        .query_row(
            "SELECT session, state, last_seq, retired FROM arcade_nodes WHERE node = ?1",
            [node],
            |row| {
                Ok(NodeRow {
                    session: row.get(0)?,
                    state: row.get(1)?,
                    last_seq: row.get(2)?,
                    retired: row.get::<_, i64>(3)? != 0,
                })
            },
        )
        .optional()?)
}

fn orders_where(tx: &Connection, node: &str, filter: &str) -> Result<Vec<OrderRow>> {
    let sql = format!(
        "SELECT {ORDER_COLUMNS} FROM arcade_orders WHERE node = ?1 AND ({filter}) ORDER BY seq"
    );
    let mut statement = tx.prepare(&sql)?;
    let rows = statement
        .query_map([node], order_row)?
        .collect::<std::result::Result<Vec<_>, _>>()?;
    Ok(rows)
}

fn set_order(
    tx: &Transaction<'_>,
    node: &str,
    seq: i64,
    state: &str,
    reapply: bool,
    now: i64,
) -> Result<()> {
    tx.execute(
        "UPDATE arcade_orders SET state = ?3, reapply = ?4, updated_unix_ms = ?5 WHERE node = ?1 AND seq = ?2",
        params![node, seq, state, i64::from(reapply), now],
    )?;
    Ok(())
}

fn debt(tx: &Connection, steam: &str) -> Result<i64> {
    Ok(tx
        .query_row(
            "SELECT credits FROM arcade_debts WHERE steam = ?1",
            [steam],
            |row| row.get(0),
        )
        .optional()?
        .unwrap_or(0))
}

fn add_debt(tx: &Transaction<'_>, steam: &str, credits: i64) -> Result<()> {
    tx.execute(
        "INSERT INTO arcade_debts (steam, credits) VALUES (?1, ?2)
         ON CONFLICT (steam) DO UPDATE SET credits = credits + excluded.credits",
        params![steam, credits],
    )?;
    tx.execute(
        "DELETE FROM arcade_debts WHERE steam = ?1 AND credits <= 0",
        [steam],
    )?;
    Ok(())
}

/// Settle one applied order: its tokens become usable (buy) or leave
/// circulation (sell).
fn settle(tx: &Transaction<'_>, node: &str, order: &OrderRow, actor: &str, now: i64) -> Result<()> {
    let account = player(&order.steam);
    let (kind, entries): (&str, [Entry<'_>; 2]) = match order.kind {
        OrderKind::Buy => (
            "buy.settle",
            [
                (&account, "arriving", -order.tokens),
                (&account, "cashable", order.tokens),
            ],
        ),
        OrderKind::Sell => (
            "sell.settle",
            [
                (&account, "held", -order.tokens),
                (MINT, "cashable", order.tokens),
            ],
        ),
    };
    post(
        tx,
        &TxMeta {
            kind,
            steam: Some(&order.steam),
            node: Some(node),
            order_seq: Some(order.seq),
            request_id: None,
            actor,
            reason: "saved",
        },
        &entries,
        now,
    )?;
    set_order(tx, node, order.seq, "settled", false, now)
}

/// Undo an order the world never applied: a buy's arriving tokens go back to
/// the mint, a cash-out's held tokens go back to the player.
fn unwind(
    tx: &Transaction<'_>,
    node: &str,
    order: &OrderRow,
    actor: &str,
    reason: &str,
    now: i64,
) -> Result<()> {
    let account = player(&order.steam);
    match order.kind {
        OrderKind::Buy => {
            post(
                tx,
                &TxMeta {
                    kind: "buy.void",
                    steam: Some(&order.steam),
                    node: Some(node),
                    order_seq: Some(order.seq),
                    request_id: None,
                    actor,
                    reason,
                },
                &[
                    (&account, "arriving", -order.tokens),
                    (MINT, "cashable", order.tokens),
                ],
                now,
            )?;
            set_order(tx, node, order.seq, "void", false, now)?;
            if reason == "crash" {
                notice(
                    tx,
                    &order.steam,
                    &format!(
                        "Your purchase of {} tokens was cancelled by a server restart. No credits were taken.",
                        order.tokens
                    ),
                    now,
                )?;
            }
        }
        OrderKind::Sell => {
            post(
                tx,
                &TxMeta {
                    kind: "sell.release",
                    steam: Some(&order.steam),
                    node: Some(node),
                    order_seq: Some(order.seq),
                    request_id: None,
                    actor,
                    reason,
                },
                &[
                    (&account, "held", -order.tokens),
                    (&account, "cashable", order.tokens),
                ],
                now,
            )?;
            if order.debt_repaid > 0 {
                add_debt(tx, &order.steam, order.debt_repaid)?;
                post(
                    tx,
                    &TxMeta {
                        kind: "debt.open",
                        steam: Some(&order.steam),
                        node: Some(node),
                        order_seq: Some(order.seq),
                        request_id: None,
                        actor,
                        reason: "cash-out released",
                    },
                    &[],
                    now,
                )?;
            }
            set_order(tx, node, order.seq, "released", false, now)?;
        }
    }
    Ok(())
}

/// The node's banking state for the caller's session: open, or why not.
fn require_open(tx: &Connection, node: &str, session: &str) -> Result<NodeRow> {
    let row = node_row(tx, node)?.ok_or(ArcadeError::Refused("banking-reconnecting"))?;
    if row.retired {
        return Err(ArcadeError::Refused("node-retired"));
    }
    if row.session != session || row.state != "open" {
        return Err(ArcadeError::Refused("banking-reconnecting"));
    }
    Ok(row)
}

fn require_session(tx: &Connection, node: &str, session: &str) -> Result<NodeRow> {
    let row = node_row(tx, node)?.ok_or(ArcadeError::Conflict("not-reconciled"))?;
    if row.session != session {
        return Err(ArcadeError::Conflict("stale-session"));
    }
    if row.retired {
        return Err(ArcadeError::Refused("node-retired"));
    }
    Ok(row)
}

/// Tokens of `kind` orders the player (or, with `steam = None`, everyone)
/// started since `since`, excluding voided and released ones.
fn ordered_since(tx: &Connection, kind: OrderKind, steam: Option<&str>, since: i64) -> Result<i64> {
    Ok(tx.query_row(
        "SELECT coalesce(sum(tokens), 0) FROM arcade_orders
         WHERE kind = ?1 AND (?2 IS NULL OR steam = ?2) AND created_unix_ms >= ?3
           AND state NOT IN ('void', 'released')",
        params![kind.name(), steam, since],
        |row| row.get(0),
    )?)
}

/// The columns of `table` in `connection` (empty when there is no such table).
fn table_columns(connection: &Connection, table: &str) -> Result<Vec<String>> {
    let mut statement =
        connection.prepare("SELECT name FROM pragma_table_info(?1) ORDER BY cid")?;
    let names = statement
        .query_map([table], |row| row.get(0))?
        .collect::<std::result::Result<Vec<String>, _>>()?;
    Ok(names)
}

/// Every table and its columns as this build creates them, read once from a
/// scratch in-memory database.
fn expected_columns() -> &'static [(String, Vec<String>)] {
    static EXPECTED: std::sync::OnceLock<Vec<(String, Vec<String>)>> = std::sync::OnceLock::new();
    EXPECTED.get_or_init(|| {
        let build = || -> Result<Vec<(String, Vec<String>)>> {
            let scratch = Connection::open_in_memory()?;
            scratch.execute_batch(&format!(
                "{TABLES} {} {} {}",
                crate::arcade_games::GAME_TABLES,
                crate::arcade_boards::BOARD_TABLES,
                crate::arcade_tables::TABLE_TABLES
            ))?;
            let tables: Vec<String> = {
                let mut statement = scratch
                    .prepare("SELECT name FROM sqlite_master WHERE type = 'table' ORDER BY name")?;
                statement
                    .query_map([], |row| row.get(0))?
                    .collect::<std::result::Result<_, _>>()?
            };
            tables
                .into_iter()
                .map(|table| {
                    let columns = table_columns(&scratch, &table)?;
                    Ok((table, columns))
                })
                .collect()
        };
        build().unwrap_or_default()
    })
}

/// Schema 4 (L9-13 #4): an `arcade_weeks` made by an early A3 build (week,
/// closed_unix_ms, standings) gains `from_unix_ms`, `to_unix_ms` and `prizes`.
/// Its rows get their week's bounds and are marked `legacy` (paid by that
/// build, never again).
fn migrate_columns(connection: &Connection) -> Result<()> {
    let have = table_columns(connection, "arcade_weeks")?;
    if have.is_empty() || have.iter().any(|column| column == "prizes") {
        return Ok(());
    }
    let settings = load_settings(connection)?;
    let weeks: Vec<i64> = {
        let mut statement = connection.prepare("SELECT week FROM arcade_weeks")?;
        statement
            .query_map([], |row| row.get(0))?
            .collect::<std::result::Result<_, _>>()?
    };
    let tx = connection.unchecked_transaction()?;
    for (column, kind) in [
        ("from_unix_ms", "INTEGER NOT NULL DEFAULT 0"),
        ("to_unix_ms", "INTEGER NOT NULL DEFAULT 0"),
        ("prizes", "TEXT NOT NULL DEFAULT 'legacy'"),
    ] {
        if !have.iter().any(|known| known == column) {
            tx.execute_batch(&format!(
                "ALTER TABLE arcade_weeks ADD COLUMN {column} {kind};"
            ))?;
        }
    }
    for week in weeks {
        tx.execute(
            "UPDATE arcade_weeks SET from_unix_ms = ?2, to_unix_ms = ?3 WHERE week = ?1",
            params![
                week,
                crate::arcade_boards::week_start(&settings, week),
                crate::arcade_boards::week_start(&settings, week + 1)
            ],
        )?;
    }
    tx.commit()?;
    eprintln!(
        "event=arcade-schema-migrated table=arcade_weeks columns=from_unix_ms,to_unix_ms,prizes"
    );
    Ok(())
}

impl ArcadeStore {
    /// Open (creating and migrating) `arcade.db` and check the journal.
    pub fn open(path: &Path) -> Result<Self> {
        let connection = Connection::open(path)?;
        connection.busy_timeout(Duration::from_secs(10))?;
        connection.pragma_update(None, "trusted_schema", false)?;
        // `:memory:` reports `memory`; a file must really be in WAL mode.
        let journal_mode: String =
            connection.pragma_update_and_check(None, "journal_mode", "WAL", |row| row.get(0))?;
        if !journal_mode.eq_ignore_ascii_case("wal") && !journal_mode.eq_ignore_ascii_case("memory")
        {
            return Err(ArcadeError::Corrupt(format!("journal mode {journal_mode}")));
        }
        connection.pragma_update(None, "synchronous", "FULL")?;
        connection.pragma_update(None, "foreign_keys", true)?;
        let application_id: i32 =
            connection.pragma_query_value(None, "application_id", |row| row.get(0))?;
        let version: i32 = connection.pragma_query_value(None, "user_version", |row| row.get(0))?;
        let fresh = application_id == 0 && version == 0;
        if !fresh && (application_id != APPLICATION_ID || version > SCHEMA_VERSION) {
            return Err(ArcadeError::NotArcadeDatabase {
                application_id,
                version,
            });
        }
        if fresh {
            let tables: i64 = connection.query_row(
                "SELECT count(*) FROM sqlite_master WHERE type = 'table'",
                [],
                |row| row.get(0),
            )?;
            if tables != 0 {
                return Err(ArcadeError::NotArcadeDatabase {
                    application_id,
                    version,
                });
            }
        }
        // One transaction: every statement on its own would be fsynced alone.
        // Schema 2 (A2) and 3 (A3) add tables only: an older file gains them here.
        let game_tables = crate::arcade_games::GAME_TABLES;
        let board_tables = crate::arcade_boards::BOARD_TABLES;
        // Schema 5 (A4) adds the casino tables.
        let table_tables = crate::arcade_tables::TABLE_TABLES;
        connection.execute_batch(&format!(
            "BEGIN IMMEDIATE; {TABLES} {game_tables} {board_tables} {table_tables} PRAGMA application_id = {APPLICATION_ID}; PRAGMA user_version = {SCHEMA_VERSION}; COMMIT;"
        ))?;
        migrate_columns(&connection)?;
        let store = Self { connection };
        for problem in store.schema_problems()? {
            eprintln!("event=arcade-schema-mismatch problem={problem:?}");
        }
        store.verify()?;
        Ok(store)
    }

    /// Columns the tables of this build have that the open file lacks
    /// (L9-13 #4). Empty when the file matches.
    pub fn schema_problems(&self) -> Result<Vec<String>> {
        let mut problems = Vec::new();
        for (table, columns) in expected_columns() {
            let have = table_columns(&self.connection, table)?;
            if have.is_empty() {
                problems.push(format!("{table}: missing"));
                continue;
            }
            for column in columns {
                if !have.contains(column) {
                    problems.push(format!("{table}.{column}: missing"));
                }
            }
        }
        Ok(problems)
    }

    /// The journal check (design §2.2): every transaction sums to zero and the
    /// cached balances equal the journal's sums.
    pub fn verify(&self) -> Result<()> {
        let unbalanced: i64 = self.connection.query_row(
            "SELECT count(*) FROM (SELECT tx FROM arcade_entries GROUP BY tx HAVING sum(delta) != 0)",
            [],
            |row| row.get(0),
        )?;
        if unbalanced != 0 {
            return Err(ArcadeError::Corrupt(format!(
                "{unbalanced} unbalanced transaction(s)"
            )));
        }
        let drift: i64 = self.connection.query_row(
            "SELECT count(*) FROM (
                SELECT account, bucket, sum(delta) AS total FROM arcade_entries GROUP BY account, bucket
             ) AS journal
             FULL OUTER JOIN arcade_accounts AS cache USING (account, bucket)
             WHERE coalesce(journal.total, 0) != coalesce(cache.balance, 0)",
            [],
            |row| row.get(0),
        )?;
        if drift != 0 {
            return Err(ArcadeError::Corrupt(format!(
                "{drift} cached balance(s) differ from the journal"
            )));
        }
        Ok(())
    }

    pub fn settings(&self) -> Result<Settings> {
        load_settings(&self.connection)
    }

    pub fn balance(&self, account: &str, bucket: &str) -> Result<i64> {
        balance(&self.connection, account, bucket)
    }

    /// Change one setting (operator). Cross-key rules are checked against the
    /// result before it is stored.
    pub fn put_setting(
        &mut self,
        key: &str,
        value: &Value,
        by: &str,
        now: i64,
    ) -> Result<Settings> {
        self.put_setting_checked(key, value, by, now, false)
    }

    /// [`Self::put_setting`] for a caller that has already run the dice par
    /// table's simulation outside the store lock (`par_checked`).
    pub fn put_setting_checked(
        &mut self,
        key: &str,
        value: &Value,
        by: &str,
        now: i64,
        par_checked: bool,
    ) -> Result<Settings> {
        if key == "no_real_money_confirmed" {
            return Err(ArcadeError::Invalid("use-no-real-money-route"));
        }
        let tx = self
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let mut settings = load_settings(&tx)?;
        let before = settings.to_json()[key].clone();
        settings.apply(key, value).map_err(ArcadeError::Invalid)?;
        settings.check().map_err(ArcadeError::Refused)?;
        // A4: a 10,000 dice par table must return 80 % to 90 % to the house's
        // best strategy. The route simulates it before taking the store lock
        // (L9-14 #3) and says so with `par_checked`; other callers are checked here.
        if key == "dice_par_table" && !par_checked {
            crate::arcade_dice::check_par_table(value).map_err(ArcadeError::Invalid)?;
        }
        tx.execute(
            "INSERT INTO arcade_settings (key, value, updated_unix_ms, updated_by) VALUES (?1, ?2, ?3, ?4)
             ON CONFLICT (key) DO UPDATE SET value = excluded.value, updated_unix_ms = excluded.updated_unix_ms, updated_by = excluded.updated_by",
            params![key, value.to_string(), now, by],
        )?;
        audit(
            &tx,
            by,
            "setting",
            key,
            &json!({"before": before, "after": value}),
            now,
        )?;
        tx.commit()?;
        Ok(settings)
    }

    /// The owner's one-time statement that the cluster never sells Space
    /// Credits (or tokens) for real money. Buying stays off without it.
    pub fn confirm_no_real_money(&mut self, by: &str, now: i64) -> Result<Settings> {
        let tx = self
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let mut settings = load_settings(&tx)?;
        let value = json!({"by": by, "atUnixMs": now});
        settings
            .apply("no_real_money_confirmed", &value)
            .map_err(ArcadeError::Invalid)?;
        tx.execute(
            "INSERT INTO arcade_settings (key, value, updated_unix_ms, updated_by) VALUES ('no_real_money_confirmed', ?1, ?2, ?3)
             ON CONFLICT (key) DO UPDATE SET value = excluded.value, updated_unix_ms = excluded.updated_unix_ms, updated_by = excluded.updated_by",
            params![value.to_string(), now, by],
        )?;
        audit(&tx, by, "no-real-money-confirmed", "cluster", &value, now)?;
        tx.commit()?;
        Ok(settings)
    }

    /// Claim today's gift (design §2.5): once per Steam ID per cluster day,
    /// topping the free bucket up to the free cap and never past it.
    pub fn claim_gift(&mut self, steam: &str, request_id: &str, now: i64) -> Result<Value> {
        let body = digest(&["gift", steam]);
        let tx = self
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        if let Some(response) = replayed(&tx, request_id, "gift", &body)? {
            return Ok(response);
        }
        let settings = load_settings(&tx)?;
        if !settings.enabled {
            return Err(ArcadeError::Refused("arcade-disabled"));
        }
        let day = settings.day(now);
        let claimed: Option<i64> = tx
            .query_row(
                "SELECT tokens FROM arcade_gifts WHERE steam = ?1 AND day = ?2",
                params![steam, day],
                |row| row.get(0),
            )
            .optional()?;
        if claimed.is_some() {
            return Err(ArcadeError::Refused("already-claimed"));
        }
        let account = player(steam);
        let bonus = balance(&tx, &account, "bonus")?;
        let tokens = settings.daily_gift.min(settings.free_cap - bonus);
        if tokens <= 0 {
            return Err(ArcadeError::Refused("at-free-cap"));
        }
        let id = post(
            &tx,
            &TxMeta {
                kind: "grant.daily",
                steam: Some(steam),
                node: None,
                order_seq: None,
                request_id: Some(request_id),
                actor: "system",
                reason: "daily gift",
            },
            &[(MINT, "bonus", -tokens), (&account, "bonus", tokens)],
            now,
        )?;
        tx.execute(
            "INSERT INTO arcade_gifts (steam, day, tokens, tx) VALUES (?1, ?2, ?3, ?4)",
            params![steam, day, tokens, id],
        )?;
        let response = json!({
            "schema": SCHEMA,
            "receipt": {"receiptId": id, "kind": "grant.daily", "bonus": tokens, "cashable": 0, "atUnixMs": now},
            "wallet": wallet_json(&tx, steam, &settings, now)?,
            "replay": false,
        });
        remember(&tx, request_id, "gift", &body, &response, now)?;
        tx.commit()?;
        Ok(response)
    }

    /// A player's balances, debt, today's gift and unread notices.
    pub fn wallet(&self, steam: &str, now: i64) -> Result<Value> {
        let settings = load_settings(&self.connection)?;
        wallet_json(&self.connection, steam, &settings, now)
    }

    /// Mark notices up to `up_to` read.
    pub fn ack_notices(&mut self, steam: &str, up_to: i64) -> Result<usize> {
        Ok(self.connection.execute(
            "UPDATE arcade_notices SET delivered = 1 WHERE steam = ?1 AND seq <= ?2 AND delivered = 0",
            params![steam, up_to],
        )?)
    }

    /// The player's receipts, newest first.
    pub fn history(&self, steam: &str, limit: i64) -> Result<Vec<Value>> {
        let account = player(steam);
        let mut statement = self.connection.prepare(
            "SELECT t.tx, t.kind, t.node, t.order_seq, t.reason, t.at_unix_ms,
                    coalesce(sum(CASE WHEN e.account = ?1 AND e.bucket = 'bonus' THEN e.delta END), 0),
                    coalesce(sum(CASE WHEN e.account = ?1 AND e.bucket = 'cashable' THEN e.delta END), 0),
                    coalesce(sum(CASE WHEN e.account = ?1 AND e.bucket = 'arriving' THEN e.delta END), 0),
                    coalesce(sum(CASE WHEN e.account = ?1 AND e.bucket = 'held' THEN e.delta END), 0)
             FROM arcade_tx AS t LEFT JOIN arcade_entries AS e ON e.tx = t.tx
             WHERE t.steam = ?2
             GROUP BY t.tx ORDER BY t.tx DESC LIMIT ?3",
        )?;
        let rows = statement
            .query_map(
                params![account, steam, limit.clamp(1, MAX_HISTORY)],
                |row| {
                    Ok(json!({
                        "receiptId": row.get::<_, i64>(0)?,
                        "kind": row.get::<_, String>(1)?,
                        "node": row.get::<_, Option<String>>(2)?,
                        "orderSeq": row.get::<_, Option<i64>>(3)?,
                        "reason": row.get::<_, String>(4)?,
                        "atUnixMs": row.get::<_, i64>(5)?,
                        "bonus": row.get::<_, i64>(6)?,
                        "cashable": row.get::<_, i64>(7)?,
                        "arriving": row.get::<_, i64>(8)?,
                        "held": row.get::<_, i64>(9)?,
                    }))
                },
            )?
            .collect::<std::result::Result<Vec<_>, _>>()?;
        Ok(rows)
    }

    /// Start a buy or a cash-out on a home node (design §2.6, §2.7). The
    /// returned ticket is what the node applies on its game thread.
    #[allow(clippy::too_many_arguments)]
    pub fn begin_order(
        &mut self,
        node: &str,
        session: &str,
        request_id: &str,
        steam: &str,
        identity: i64,
        kind: OrderKind,
        tokens: i64,
        now: i64,
    ) -> Result<Value> {
        let identity_text = identity.to_string();
        let tokens_text = tokens.to_string();
        let body = digest(&[
            "order",
            node,
            session,
            steam,
            &identity_text,
            kind.name(),
            &tokens_text,
        ]);
        let tx = self
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        if let Some(response) = replayed(&tx, request_id, "order", &body)? {
            return Ok(response);
        }
        let settings = load_settings(&tx)?;
        if !settings.enabled {
            return Err(ArcadeError::Refused("arcade-disabled"));
        }
        if !settings.home_nodes.iter().any(|home| home == node) {
            return Err(ArcadeError::Refused("not-home-node"));
        }
        let row = require_open(&tx, node, session)?;
        if tokens <= 0 || tokens > settings.max_tokens_per_order {
            return Err(ArcadeError::Invalid("tokens-range"));
        }
        if identity == 0 {
            return Err(ArcadeError::Invalid("no-identity"));
        }
        // One banking order at a time per node (strict sequence) and per player.
        let in_flight: i64 = tx.query_row(
            "SELECT count(*) FROM arcade_orders WHERE (node = ?1 OR steam = ?2) AND (state = 'issued' OR reapply = 1)",
            params![node, steam],
            |row| row.get(0),
        )?;
        if in_flight != 0 {
            return Err(ArcadeError::Busy("banking-busy"));
        }
        let day_start = settings.day_start(settings.day(now));
        let account = player(steam);
        let rate = match kind {
            OrderKind::Buy => {
                if !settings.buying_enabled || settings.no_real_money_confirmed.is_none() {
                    return Err(ArcadeError::Refused("buying-disabled"));
                }
                if let Some(cap) = settings.buy_daily_cap_player
                    && ordered_since(&tx, kind, Some(steam), day_start)? + tokens > cap
                {
                    return Err(ArcadeError::Refused("buy-daily-cap"));
                }
                settings.buy_rate_sc
            }
            OrderKind::Sell => {
                let blocked: Option<i64> = tx
                    .query_row(
                        "SELECT cashout FROM arcade_blocks WHERE steam = ?1",
                        [steam],
                        |row| row.get(0),
                    )
                    .optional()?;
                if blocked.unwrap_or(0) != 0 {
                    return Err(ArcadeError::Refused("cashout-blocked"));
                }
                if balance(&tx, &account, "cashable")? < tokens {
                    return Err(ArcadeError::Refused("not-enough-cashable"));
                }
                if let Some(cap) = settings.cashout_daily_cap_player
                    && ordered_since(&tx, kind, Some(steam), day_start)? + tokens > cap
                {
                    return Err(ArcadeError::Refused("cashout-daily-cap"));
                }
                if let Some(cap) = settings.cashout_daily_cap_cluster
                    && ordered_since(&tx, kind, None, day_start)? + tokens > cap
                {
                    return Err(ArcadeError::Refused("cashout-cluster-cap"));
                }
                settings.sell_rate_sc
            }
        };
        let gross = tokens
            .checked_mul(rate)
            .filter(|credits| *credits <= i64::MAX / 4)
            .ok_or(ArcadeError::Invalid("credits-range"))?;
        let repaid = match kind {
            OrderKind::Buy => 0,
            OrderKind::Sell => debt(&tx, steam)?.min(gross),
        };
        let credits = gross - repaid;
        let seq = row.last_seq + 1;
        tx.execute(
            "UPDATE arcade_nodes SET last_seq = ?2, updated_unix_ms = ?3 WHERE node = ?1",
            params![node, seq, now],
        )?;
        tx.execute(
            "INSERT INTO arcade_orders (node, seq, kind, steam, identity, tokens, rate, credits, credits_due, debt_repaid, state, request_id, created_unix_ms, updated_unix_ms)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?8, ?9, 'issued', ?10, ?11, ?11)",
            params![node, seq, kind.name(), steam, identity, tokens, rate, credits, repaid, request_id, now],
        )?;
        let meta = |kind| TxMeta {
            kind,
            steam: Some(steam),
            node: Some(node),
            order_seq: Some(seq),
            request_id: Some(request_id),
            actor: "player",
            reason: "order",
        };
        let receipt = match kind {
            OrderKind::Buy => post(
                &tx,
                &meta("buy.pending"),
                &[(MINT, "cashable", -tokens), (&account, "arriving", tokens)],
                now,
            )?,
            OrderKind::Sell => {
                let id = post(
                    &tx,
                    &meta("sell.hold"),
                    &[(&account, "cashable", -tokens), (&account, "held", tokens)],
                    now,
                )?;
                if repaid > 0 {
                    add_debt(&tx, steam, -repaid)?;
                    post(&tx, &meta("debt.repay"), &[], now)?;
                }
                id
            }
        };
        let ticket = Ticket {
            seq,
            kind,
            steam: steam.to_string(),
            identity,
            tokens,
            credit_delta: match kind {
                OrderKind::Buy => -credits,
                OrderKind::Sell => credits,
            },
            reapply: false,
        };
        let response = json!({
            "schema": SCHEMA,
            "ticket": ticket.to_json(),
            "receiptId": receipt,
            "rate": rate,
            "debtRepaid": repaid,
            "replay": false,
        });
        remember(&tx, request_id, "order", &body, &response, now)?;
        tx.commit()?;
        Ok(response)
    }

    /// The node's report for one ticket.
    pub fn report_applied(
        &mut self,
        node: &str,
        session: &str,
        request_id: &str,
        seq: i64,
        applied: Applied,
        now: i64,
    ) -> Result<Value> {
        let detail = match applied {
            Applied::Done {
                world_bank_seq,
                credits_moved,
            } => format!("done:{world_bank_seq}:{credits_moved}"),
            Applied::Failed => "failed".into(),
        };
        let seq_text = seq.to_string();
        let body = digest(&["applied", node, session, &seq_text, &detail]);
        let tx = self
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        if let Some(response) = replayed(&tx, request_id, "applied", &body)? {
            return Ok(response);
        }
        require_session(&tx, node, session)?;
        let order = tx
            .query_row(
                &format!("SELECT {ORDER_COLUMNS} FROM arcade_orders WHERE node = ?1 AND seq = ?2"),
                params![node, seq],
                order_row,
            )
            .optional()?
            .ok_or(ArcadeError::NotFound("no-order"))?;
        let account = player(&order.steam);
        let meta = |kind, reason| TxMeta {
            kind,
            steam: Some(&order.steam),
            node: Some(node),
            order_seq: Some(seq),
            request_id: Some(request_id),
            actor: "node",
            reason,
        };
        let outcome = match (applied, order.reapply) {
            (Applied::Done { world_bank_seq, .. }, _) if world_bank_seq != seq => {
                return Err(ArcadeError::Invalid("world-bank-seq"));
            }
            (Applied::Done { credits_moved, .. }, false) => {
                if order.state != "issued" {
                    return Err(ArcadeError::Conflict("order-not-issued"));
                }
                if credits_moved != order.credits {
                    return Err(ArcadeError::Invalid("credits-moved"));
                }
                set_order(&tx, node, seq, "applied", false, now)?;
                "applied"
            }
            (Applied::Done { credits_moved, .. }, true) => {
                match order.kind {
                    OrderKind::Sell => {
                        if credits_moved != order.credits {
                            return Err(ArcadeError::Invalid("credits-moved"));
                        }
                        post(
                            &tx,
                            &meta("sell.reapply", "world lost the cash-out"),
                            &[],
                            now,
                        )?;
                        notice(
                            &tx,
                            &order.steam,
                            &format!(
                                "A server restart lost your cash-out of {} tokens. The {} credits were paid again.",
                                order.tokens, order.credits
                            ),
                            now,
                        )?;
                    }
                    OrderKind::Buy => {
                        if !(0..=order.credits_due).contains(&credits_moved) {
                            return Err(ArcadeError::Invalid("credits-moved"));
                        }
                        let shortfall = order.credits_due - credits_moved;
                        let mut clawed = 0;
                        let mut owed = 0;
                        if shortfall > 0 {
                            let wanted = (shortfall + order.rate - 1) / order.rate;
                            clawed = wanted.min(balance(&tx, &account, "cashable")?);
                            owed = (shortfall - clawed * order.rate).max(0);
                        }
                        post(
                            &tx,
                            &meta("buy.reapply", "world lost a settled purchase"),
                            &[(&account, "cashable", -clawed), (MINT, "cashable", clawed)],
                            now,
                        )?;
                        if owed > 0 {
                            add_debt(&tx, &order.steam, owed)?;
                            post(&tx, &meta("debt.open", "purchase re-applied"), &[], now)?;
                        }
                        tx.execute(
                            "UPDATE arcade_orders SET credits_due = ?3 WHERE node = ?1 AND seq = ?2",
                            params![node, seq, credits_moved],
                        )?;
                        notice(
                            &tx,
                            &order.steam,
                            &format!(
                                "An older world was restored, so your purchase of {} tokens was charged again: {} credits taken, {} tokens taken back, {} credits owed.",
                                order.tokens, credits_moved, clawed, owed
                            ),
                            now,
                        )?;
                    }
                }
                // A cash-out that was never reported is now in the world.
                tx.execute(
                    "UPDATE arcade_orders SET reapply = 0, state = CASE WHEN state = 'issued' THEN 'applied' ELSE state END, updated_unix_ms = ?3
                     WHERE node = ?1 AND seq = ?2",
                    params![node, seq, now],
                )?;
                "reapplied"
            }
            (Applied::Failed, false) => {
                if order.state != "issued" {
                    return Err(ArcadeError::Conflict("order-not-issued"));
                }
                unwind(&tx, node, &order, "node", "not applied", now)?;
                "unwound"
            }
            // A re-application that failed stays pending, and banking on the
            // node stays closed: a later order must not overtake it.
            (Applied::Failed, true) => "reapply-pending",
        };
        let pending: i64 = tx.query_row(
            "SELECT count(*) FROM arcade_orders WHERE node = ?1 AND reapply = 1",
            [node],
            |row| row.get(0),
        )?;
        if pending == 0 {
            tx.execute(
                "UPDATE arcade_nodes SET state = 'open', updated_unix_ms = ?2 WHERE node = ?1 AND state = 'reconciling'",
                params![node, now],
            )?;
        }
        if let Applied::Done { world_bank_seq, .. } = applied {
            tx.execute(
                "UPDATE arcade_nodes SET world_bank_seq = max(world_bank_seq, ?2) WHERE node = ?1",
                params![node, world_bank_seq],
            )?;
        }
        let response = json!({
            "schema": SCHEMA,
            "outcome": outcome,
            "open": pending == 0,
            "wallet": wallet_json(&tx, &order.steam, &load_settings(&tx)?, now)?,
            "replay": false,
        });
        if outcome != "reapply-pending" {
            remember(&tx, request_id, "applied", &body, &response, now)?;
        }
        tx.commit()?;
        Ok(response)
    }

    /// A save on disk holds the world's `bank_seq` = `saved`: every applied
    /// order at or below it settles.
    pub fn report_saved(
        &mut self,
        node: &str,
        session: &str,
        saved: i64,
        now: i64,
    ) -> Result<Vec<i64>> {
        let tx = self
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let row = require_session(&tx, node, session)?;
        if saved > row.last_seq {
            return Err(ArcadeError::Invalid("saved-ahead"));
        }
        let mut settled = Vec::new();
        for order in orders_where(&tx, node, "state = 'applied'")? {
            if order.seq <= saved {
                settle(&tx, node, &order, "node", now)?;
                settled.push(order.seq);
            }
        }
        tx.execute(
            "UPDATE arcade_nodes SET saved_bank_seq = max(saved_bank_seq, ?2), updated_unix_ms = ?3 WHERE node = ?1",
            params![node, saved, now],
        )?;
        tx.commit()?;
        Ok(settled)
    }

    /// Boot-time reconciliation (design §2.7a). Banking on the node opens only
    /// when the returned plan is empty, or after the node has reported every
    /// ticket in it. Safe to repeat.
    pub fn reconcile(
        &mut self,
        node: &str,
        session: &str,
        world: i64,
        now: i64,
    ) -> Result<ReconcilePlan> {
        if world < 0 {
            return Err(ArcadeError::Invalid("world-bank-seq"));
        }
        let tx = self
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let row = node_row(&tx, node)?;
        if row.as_ref().is_some_and(|row| row.retired) {
            return Err(ArcadeError::Refused("node-retired"));
        }
        let last_seq = row.as_ref().map_or(0, |row| row.last_seq);
        if world > last_seq {
            // The world claims orders the ledger never issued: another
            // cluster's world, or an older arcade.db. Banking stays closed.
            return Err(ArcadeError::Conflict("world-ahead-of-ledger"));
        }
        match row {
            None => {
                tx.execute(
                    "INSERT INTO arcade_nodes (node, session, state, last_seq, world_bank_seq, saved_bank_seq, updated_unix_ms)
                     VALUES (?1, ?2, 'reconciling', 0, ?3, ?3, ?4)",
                    params![node, session, world, now],
                )?;
            }
            Some(row) => {
                let state = if row.session == session {
                    row.state
                } else {
                    "reconciling".to_string()
                };
                tx.execute(
                    "UPDATE arcade_nodes SET session = ?2, state = ?3, world_bank_seq = ?4, saved_bank_seq = ?4, updated_unix_ms = ?5 WHERE node = ?1",
                    params![node, session, state, world, now],
                )?;
            }
        }
        let mut plan = ReconcilePlan {
            open: false,
            apply: Vec::new(),
            voided: Vec::new(),
            settled: Vec::new(),
        };
        for order in orders_where(&tx, node, "state NOT IN ('void', 'released')")? {
            if order.seq <= world {
                // The loaded world came from disk, so it holds this order durably.
                if order.state == "issued" || order.state == "applied" {
                    settle(&tx, node, &order, "reconcile", now)?;
                    plan.settled.push(order.seq);
                }
                if order.reapply {
                    tx.execute(
                        "UPDATE arcade_orders SET reapply = 0, updated_unix_ms = ?3 WHERE node = ?1 AND seq = ?2",
                        params![node, order.seq, now],
                    )?;
                }
                continue;
            }
            match (order.kind, order.state.as_str()) {
                (OrderKind::Buy, "issued" | "applied") => {
                    unwind(&tx, node, &order, "reconcile", "crash", now)?;
                    plan.voided.push(order.seq);
                }
                // A settled buy the world lost (a restored backup), or any
                // cash-out the world lost: apply it again, same number.
                _ => {
                    if !order.reapply {
                        tx.execute(
                            "UPDATE arcade_orders SET reapply = 1, updated_unix_ms = ?3 WHERE node = ?1 AND seq = ?2",
                            params![node, order.seq, now],
                        )?;
                    }
                    let mut ticket = order.ticket();
                    ticket.reapply = true;
                    plan.apply.push(ticket);
                }
            }
        }
        plan.open = plan.apply.is_empty();
        if plan.open {
            tx.execute(
                "UPDATE arcade_nodes SET state = 'open' WHERE node = ?1",
                [node],
            )?;
        } else {
            tx.execute(
                "UPDATE arcade_nodes SET state = 'reconciling' WHERE node = ?1",
                [node],
            )?;
        }
        audit(
            &tx,
            "node",
            "reconcile",
            node,
            &json!({
                "session": session,
                "worldBankSeq": world,
                "apply": plan.apply.iter().map(|ticket| ticket.seq).collect::<Vec<_>>(),
                "voided": plan.voided,
                "settled": plan.settled,
            }),
            now,
        )?;
        tx.commit()?;
        Ok(plan)
    }

    /// The owner retires a node whose world is gone (design §2.7a, "the node
    /// never comes back"): unsettled buys are voided, unsettled cash-outs are
    /// released back to the players.
    pub fn retire_node(&mut self, node: &str, by: &str, now: i64) -> Result<Value> {
        let tx = self
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        if node_row(&tx, node)?.is_none() {
            return Err(ArcadeError::NotFound("no-node"));
        }
        let mut voided = Vec::new();
        let mut released = Vec::new();
        for order in orders_where(&tx, node, "state IN ('issued', 'applied')")? {
            unwind(&tx, node, &order, "operator", "node retired", now)?;
            match order.kind {
                OrderKind::Buy => voided.push(order.seq),
                OrderKind::Sell => released.push(order.seq),
            }
        }
        tx.execute(
            "UPDATE arcade_orders SET reapply = 0 WHERE node = ?1",
            [node],
        )?;
        tx.execute(
            "UPDATE arcade_nodes SET retired = 1, state = 'retired', updated_unix_ms = ?2 WHERE node = ?1",
            params![node, now],
        )?;
        let detail = json!({"voided": voided, "released": released});
        audit(&tx, by, "retire-node", node, &detail, now)?;
        tx.commit()?;
        Ok(detail)
    }

    /// An operator adjustment, always with a reason (design §6, "insider").
    #[allow(clippy::too_many_arguments)]
    pub fn adjust(
        &mut self,
        steam: &str,
        bucket: &str,
        delta: i64,
        reason: &str,
        by: &str,
        request_id: &str,
        now: i64,
    ) -> Result<Value> {
        // L9-14 audit: an adjustment is at most 1e9 tokens either way, so no
        // balance can be pushed toward i64 overflow (SQLite would turn it into a float).
        if !matches!(bucket, "bonus" | "cashable")
            || delta == 0
            || delta.unsigned_abs() > 1_000_000_000
        {
            return Err(ArcadeError::Invalid("adjust"));
        }
        let reason = reason.trim();
        if reason.is_empty()
            || reason.chars().count() > MAX_REASON_CHARS
            || reason.chars().any(char::is_control)
        {
            return Err(ArcadeError::Invalid("reason"));
        }
        let delta_text = delta.to_string();
        let body = digest(&["adjust", steam, bucket, &delta_text, reason]);
        let tx = self
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        if let Some(response) = replayed(&tx, request_id, "adjust", &body)? {
            return Ok(response);
        }
        let account = player(steam);
        if balance(&tx, &account, bucket)?
            .checked_add(delta)
            .is_none_or(|after| after < 0)
        {
            return Err(ArcadeError::Refused("would-go-negative"));
        }
        let id = post(
            &tx,
            &TxMeta {
                kind: "admin.adjust",
                steam: Some(steam),
                node: None,
                order_seq: None,
                request_id: Some(request_id),
                actor: by,
                reason,
            },
            &[(MINT, bucket, -delta), (&account, bucket, delta)],
            now,
        )?;
        audit(
            &tx,
            by,
            "adjust",
            steam,
            &json!({"bucket": bucket, "delta": delta, "reason": reason, "receiptId": id}),
            now,
        )?;
        let settings = load_settings(&tx)?;
        let response = json!({"schema": SCHEMA, "receiptId": id, "wallet": wallet_json(&tx, steam, &settings, now)?, "replay": false});
        remember(&tx, request_id, "adjust", &body, &response, now)?;
        tx.commit()?;
        Ok(response)
    }

    /// Block or allow a player's cash-out (an owner-imposed limit, §5).
    pub fn set_block(
        &mut self,
        steam: &str,
        cashout: bool,
        reason: &str,
        by: &str,
        now: i64,
    ) -> Result<()> {
        let reason = reason.trim();
        if reason.chars().count() > MAX_REASON_CHARS || reason.chars().any(char::is_control) {
            return Err(ArcadeError::Invalid("reason"));
        }
        let tx = self
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        tx.execute(
            "INSERT INTO arcade_blocks (steam, cashout, reason, updated_unix_ms) VALUES (?1, ?2, ?3, ?4)
             ON CONFLICT (steam) DO UPDATE SET cashout = excluded.cashout, reason = excluded.reason, updated_unix_ms = excluded.updated_unix_ms",
            params![steam, i64::from(cashout), reason, now],
        )?;
        audit(
            &tx,
            by,
            "block",
            steam,
            &json!({"cashout": cashout, "reason": reason}),
            now,
        )?;
        tx.commit()?;
        Ok(())
    }

    /// Banking state per node, for the app.
    pub fn nodes(&self) -> Result<Vec<Value>> {
        let mut statement = self.connection.prepare(
            "SELECT node, session, state, last_seq, world_bank_seq, saved_bank_seq, retired, updated_unix_ms FROM arcade_nodes ORDER BY node",
        )?;
        let rows = statement
            .query_map([], |row| {
                Ok(json!({
                    "node": row.get::<_, String>(0)?,
                    "session": row.get::<_, String>(1)?,
                    "state": row.get::<_, String>(2)?,
                    "lastSeq": row.get::<_, i64>(3)?,
                    "worldBankSeq": row.get::<_, i64>(4)?,
                    "savedBankSeq": row.get::<_, i64>(5)?,
                    "retired": row.get::<_, i64>(6)? != 0,
                    "updatedUnixMs": row.get::<_, i64>(7)?,
                }))
            })?
            .collect::<std::result::Result<Vec<_>, _>>()?;
        Ok(rows)
    }

    /// One node's orders, for evidence and the app.
    pub fn orders(&self, node: &str) -> Result<Vec<Value>> {
        Ok(orders_where(&self.connection, node, "1")?
            .into_iter()
            .map(|order| {
                json!({
                    "seq": order.seq,
                    "kind": order.kind.name(),
                    "steam": order.steam,
                    "tokens": order.tokens,
                    "rate": order.rate,
                    "credits": order.credits,
                    "creditsDue": order.credits_due,
                    "debtRepaid": order.debt_repaid,
                    "state": order.state,
                    "reapply": order.reapply,
                })
            })
            .collect())
    }

    /// The journal after `after`, oldest first: the evidence export.
    pub fn journal(&self, after: i64, limit: i64) -> Result<Vec<Value>> {
        let mut statement = self.connection.prepare(
            "SELECT t.tx, t.kind, t.steam, t.node, t.order_seq, t.request_id, t.actor, t.reason, t.at_unix_ms,
                    coalesce((SELECT json_group_array(json_array(e.account, e.bucket, e.delta)) FROM arcade_entries AS e WHERE e.tx = t.tx), '[]')
             FROM arcade_tx AS t WHERE t.tx > ?1 ORDER BY t.tx LIMIT ?2",
        )?;
        let rows = statement
            .query_map(params![after, limit.clamp(1, MAX_JOURNAL_PAGE)], |row| {
                let entries: String = row.get(9)?;
                Ok(json!({
                    "tx": row.get::<_, i64>(0)?,
                    "kind": row.get::<_, String>(1)?,
                    "steam": row.get::<_, Option<String>>(2)?,
                    "node": row.get::<_, Option<String>>(3)?,
                    "orderSeq": row.get::<_, Option<i64>>(4)?,
                    "requestId": row.get::<_, Option<String>>(5)?,
                    "actor": row.get::<_, String>(6)?,
                    "reason": row.get::<_, String>(7)?,
                    "atUnixMs": row.get::<_, i64>(8)?,
                    "entries": serde_json::from_str::<Value>(&entries).unwrap_or(Value::Null),
                }))
            })?
            .collect::<std::result::Result<Vec<_>, _>>()?;
        Ok(rows)
    }

    /// The daily economy report (design §2.8) for cluster day `day`.
    pub fn report(&self, day: i64) -> Result<Value> {
        let settings = load_settings(&self.connection)?;
        let from = settings.day_start(day);
        let to = from + DAY_MS;
        let mut by_kind = serde_json::Map::new();
        let mut statement = self.connection.prepare(
            "SELECT t.kind, count(DISTINCT t.tx), coalesce(sum(CASE WHEN e.account = 'mint' THEN -e.delta END), 0)
             FROM arcade_tx AS t LEFT JOIN arcade_entries AS e ON e.tx = t.tx
             WHERE t.at_unix_ms >= ?1 AND t.at_unix_ms < ?2 GROUP BY t.kind ORDER BY t.kind",
        )?;
        let rows: Vec<(String, i64, i64)> = statement
            .query_map(params![from, to], |row| {
                Ok((row.get(0)?, row.get(1)?, row.get(2)?))
            })?
            .collect::<std::result::Result<_, _>>()?;
        let mut created = 0;
        let mut destroyed = 0;
        for (kind, count, minted) in rows {
            if minted > 0 {
                created += minted;
            } else {
                destroyed -= minted;
            }
            by_kind.insert(kind, json!({"count": count, "minted": minted}));
        }
        let credits = |kind: &str| -> Result<i64> {
            Ok(self.connection.query_row(
                "SELECT coalesce(sum(o.credits), 0) FROM arcade_orders AS o
                 WHERE o.kind = ?1 AND o.state = 'settled'
                   AND EXISTS (SELECT 1 FROM arcade_tx AS t WHERE t.node = o.node AND t.order_seq = o.seq
                               AND t.kind IN ('buy.settle', 'sell.settle') AND t.at_unix_ms >= ?2 AND t.at_unix_ms < ?3)",
                params![kind, from, to],
                |row| row.get(0),
            )?)
        };
        let mut held = serde_json::Map::new();
        for bucket in BUCKETS {
            let total: i64 = self.connection.query_row(
                "SELECT coalesce(sum(balance), 0) FROM arcade_accounts WHERE account LIKE 'p:%' AND bucket = ?1",
                [bucket],
                |row| row.get(0),
            )?;
            held.insert(bucket.to_string(), json!(total));
        }
        let mut top = self.connection.prepare(
            "SELECT o.steam, sum(o.tokens), sum(o.credits) FROM arcade_orders AS o
             WHERE o.kind = 'sell' AND o.state = 'settled' AND o.created_unix_ms >= ?1 AND o.created_unix_ms < ?2
             GROUP BY o.steam ORDER BY sum(o.tokens) DESC LIMIT 10",
        )?;
        let top: Vec<Value> = top
            .query_map(params![from, to], |row| {
                Ok(json!({"steam": row.get::<_, String>(0)?, "tokens": row.get::<_, i64>(1)?, "credits": row.get::<_, i64>(2)?}))
            })?
            .collect::<std::result::Result<_, _>>()?;
        let debts: i64 = self.connection.query_row(
            "SELECT coalesce(sum(credits), 0) FROM arcade_debts",
            [],
            |row| row.get(0),
        )?;
        Ok(json!({
            "schema": SCHEMA,
            "day": day,
            "fromUnixMs": from,
            "toUnixMs": to,
            "tokensCreated": created,
            "tokensDestroyed": destroyed,
            "byKind": by_kind,
            "creditsTakenIn": credits("buy")?,
            "creditsPaidOut": credits("sell")?,
            "playerTokens": held,
            "circulation": -self.balance_all(MINT)?,
            "debtsCredits": debts,
            "topCashOut": top,
        }))
    }

    fn balance_all(&self, account: &str) -> Result<i64> {
        Ok(self.connection.query_row(
            "SELECT coalesce(sum(balance), 0) FROM arcade_accounts WHERE account = ?1",
            [account],
            |row| row.get(0),
        )?)
    }
}

pub(crate) fn wallet_json(
    connection: &Connection,
    steam: &str,
    settings: &Settings,
    now: i64,
) -> Result<Value> {
    let account = player(steam);
    let mut buckets = serde_json::Map::new();
    for bucket in BUCKETS {
        buckets.insert(
            bucket.to_string(),
            json!(balance(connection, &account, bucket)?),
        );
    }
    let claimed: bool = connection
        .query_row(
            "SELECT 1 FROM arcade_gifts WHERE steam = ?1 AND day = ?2",
            params![steam, settings.day(now)],
            |_| Ok(()),
        )
        .optional()?
        .is_some();
    let mut statement = connection.prepare(
        "SELECT seq, text, at_unix_ms FROM arcade_notices WHERE steam = ?1 AND delivered = 0 ORDER BY seq LIMIT 20",
    )?;
    let notices: Vec<Value> = statement
        .query_map([steam], |row| {
            Ok(json!({"seq": row.get::<_, i64>(0)?, "text": row.get::<_, String>(1)?, "atUnixMs": row.get::<_, i64>(2)?}))
        })?
        .collect::<std::result::Result<_, _>>()?;
    Ok(json!({
        "steam": steam,
        "bonus": buckets["bonus"],
        "cashable": buckets["cashable"],
        "arriving": buckets["arriving"],
        "held": buckets["held"],
        "debtCredits": debt(connection, steam)?,
        "giftClaimedToday": claimed,
        "dailyGift": settings.daily_gift,
        "freeCap": settings.free_cap,
        "buyRateSc": settings.buy_rate_sc,
        "sellRateSc": settings.sell_rate_sc,
        "buyingEnabled": settings.enabled && settings.buying_enabled && settings.no_real_money_confirmed.is_some(),
        "enabled": settings.enabled,
        "notices": notices,
    }))
}

/// Days since 1970-01-01 for a civil date (proleptic Gregorian).
pub fn days_from_civil(year: i64, month: i64, day: i64) -> i64 {
    let year = if month <= 2 { year - 1 } else { year };
    let era = year.div_euclid(400);
    let year_of_era = year - era * 400;
    let month_index = (month + 9) % 12;
    let day_of_year = (153 * month_index + 2) / 5 + day - 1;
    let day_of_era = year_of_era * 365 + year_of_era / 4 - year_of_era / 100 + day_of_year;
    era * 146_097 + day_of_era - 719_468
}

/// `YYYY-MM-DD` to a day number.
pub fn parse_day(value: &str) -> Option<i64> {
    let mut parts = value.split('-');
    let year: i64 = parts.next()?.parse().ok()?;
    let month: i64 = parts.next()?.parse().ok()?;
    let day: i64 = parts.next()?.parse().ok()?;
    if parts.next().is_some()
        || !(1..=12).contains(&month)
        || !(1..=31).contains(&day)
        || !(1970..=9999).contains(&year)
    {
        return None;
    }
    Some(days_from_civil(year, month, day))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_file_database_opens_in_wal_and_reopens() {
        let dir = std::env::temp_dir().join(format!("heimdall-arcade-open-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("arcade.db");
        let _ = std::fs::remove_file(&path);
        {
            let mut store = ArcadeStore::open(&path).unwrap();
            store
                .put_setting("enabled", &json!(true), "test", 1)
                .unwrap();
        }
        let store = ArcadeStore::open(&path).unwrap();
        assert!(store.settings().unwrap().enabled);
        drop(store);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn time_zones_and_days() {
        assert_eq!(parse_timezone("UTC"), Some(0));
        assert_eq!(parse_timezone("+10:00"), Some(600));
        assert_eq!(parse_timezone("-05:30"), Some(-330));
        assert_eq!(parse_timezone("Europe/London"), None);
        assert_eq!(parse_timezone("+15:00"), None);
        assert_eq!(days_from_civil(1970, 1, 1), 0);
        assert_eq!(parse_day("2026-11-29"), Some(days_from_civil(2026, 11, 29)));
        assert_eq!(days_from_civil(2000, 3, 1), 11_017);
        let mut settings = Settings::default();
        settings.apply("day_timezone", &json!("+10:00")).unwrap();
        // 14:00 UTC is already the next day at +10:00.
        let day = days_from_civil(2026, 11, 29);
        let at = day * DAY_MS + 14 * 3_600_000;
        assert_eq!(settings.day(at), day + 1);
        assert_eq!(settings.day_start(day + 1), day * DAY_MS + 14 * 3_600_000);
    }

    #[test]
    fn settings_validate_each_key_and_across_keys() {
        let mut settings = Settings::default();
        assert_eq!(settings.apply("daily_gift", &json!(25)), Err("daily_gift"));
        assert_eq!(settings.apply("gift_gate", &json!(true)), Err("gift_gate"));
        assert_eq!(
            settings.apply("home_nodes", &json!(["a b"])),
            Err("home_nodes")
        );
        settings
            .apply("cashout_daily_cap_player", &json!(500))
            .unwrap();
        assert_eq!(settings.cashout_daily_cap_player, Some(500));
        settings
            .apply("cashout_daily_cap_player", &Value::Null)
            .unwrap();
        assert_eq!(settings.cashout_daily_cap_player, None);
        settings.apply("sell_rate_sc", &json!(2000)).unwrap();
        assert_eq!(settings.check(), Err("sell-above-buy"));
        settings.apply("sell_rate_sc", &json!(800)).unwrap();
        settings.apply("buying_enabled", &json!(true)).unwrap();
        assert_eq!(settings.check(), Err("no-real-money-unconfirmed"));
    }
}
