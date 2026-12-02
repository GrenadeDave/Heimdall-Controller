//! L8 A3: weekly leaderboards, bot flags and prizes (heimdall/docs/ARCADE-DESIGN.md
//! §3.4, §4.3, §9). Play tokens only, never real money.
//!
//! - **Weeks** run from Monday 00:00 cluster time (the owner's `day_timezone`).
//! - **Score boards**, one per arcade and puzzle game (snake, Tower Drop,
//!   Uranium Rush, Tower of Hanoi, Mine Sweep): each player's best verified
//!   score finished in the week. Players tied on score share a place and
//!   split the prizes of the places they cover equally (L9-13 #1, #3), so a
//!   bot can't win a tie by playing the shorter game.
//!   Flagged runs are left out until the owner clears them.
//! - **Biggest winner** (casino): net tokens won from the house in the week,
//!   shown while `casino_winners_board` is on. It carries no prize unless the
//!   owner adds one.
//! - **Elo** (Klang Chess): the standing ratings. It can't carry a prize: two
//!   accounts can trade rated wins (L9-06 #4), and the safeguards against that
//!   come before any Elo prize.
//! - **The prize switch** (owner decision, replacing L9-12 A8): weekly prizes
//!   are an event the owner turns on and off (`GET`/`PUT /v1/arcade/prizes`,
//!   with a revision; operator only; every flip audited). Off by default,
//!   including after an upgrade. The boards always run; the switch decides only
//!   whether a closing week pays. A week that closes while it is off is marked
//!   `off` and is never paid later. Boards can be switched off one by one.
//! - **Prizes** follow `weekly_prizes` and are always free (bonus) tokens,
//!   never cashable. The sweeper closes each week once: its standings and
//!   prizes are written in one transaction with `arcade_weeks` as the guard and
//!   `(week, board, place)` as the prize key, so a week is paid once however
//!   often the sweeper runs. A prize may take a player's free tokens past the
//!   free cap, up to `prize_ceiling_multiplier` times it; anything over is not
//!   paid (the notice says so).
//! - **Flags** (§4.3): a verified run a node flagged (or a puzzle played faster
//!   than a person can) is kept and audited; the owner lists the flags and
//!   clears the ones that are fine, and a cleared run counts from then on.

use crate::arcade::{
    ArcadeError, ArcadeStore, DAY_MS, MINT, Result, Settings, TxMeta, audit, balance,
    load_settings, notice, player, post,
};
use rusqlite::{Connection, OptionalExtension, Transaction, TransactionBehavior, params};
use serde_json::{Value, json};

pub const BOARD_TABLES: &str = "
CREATE TABLE IF NOT EXISTS arcade_run_flags (
    run TEXT PRIMARY KEY,
    game TEXT NOT NULL,
    steam TEXT NOT NULL,
    score INTEGER NOT NULL,
    flags TEXT NOT NULL,
    flagged_unix_ms INTEGER NOT NULL,
    cleared_by TEXT,
    cleared_reason TEXT,
    cleared_unix_ms INTEGER
) WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS arcade_weeks (
    week INTEGER PRIMARY KEY,
    from_unix_ms INTEGER NOT NULL,
    to_unix_ms INTEGER NOT NULL,
    closed_unix_ms INTEGER NOT NULL,
    prizes TEXT NOT NULL,
    standings TEXT NOT NULL
) WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS arcade_prize_switch (
    id INTEGER PRIMARY KEY CHECK (id = 1),
    enabled INTEGER NOT NULL,
    boards TEXT NOT NULL,
    revision INTEGER NOT NULL,
    updated_by TEXT NOT NULL,
    updated_unix_ms INTEGER NOT NULL
);
CREATE TABLE IF NOT EXISTS arcade_prizes (
    week INTEGER NOT NULL,
    board TEXT NOT NULL,
    place INTEGER NOT NULL,
    steam TEXT NOT NULL,
    score INTEGER NOT NULL,
    tokens_due INTEGER NOT NULL,
    tokens_paid INTEGER NOT NULL,
    tx INTEGER,
    note TEXT NOT NULL,
    paid_unix_ms INTEGER NOT NULL,
    PRIMARY KEY (week, board, place)
) WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS arcade_puzzles (
    game TEXT NOT NULL,
    steam TEXT NOT NULL,
    run TEXT NOT NULL,
    node TEXT NOT NULL,
    data TEXT NOT NULL,
    started_unix_ms INTEGER NOT NULL,
    updated_unix_ms INTEGER NOT NULL,
    PRIMARY KEY (game, steam)
) WITHOUT ROWID;
CREATE INDEX IF NOT EXISTS arcade_runs_week ON arcade_runs (game, state, finished_unix_ms);
CREATE INDEX IF NOT EXISTS arcade_runs_node ON arcade_runs (node, issued_unix_ms);
";

/// The owner's prize switch. `boards` lists boards switched off while the
/// switch is on (an absent board is on).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PrizeSwitch {
    pub enabled: bool,
    pub boards_off: Vec<String>,
    pub revision: i64,
    pub updated_by: Option<String>,
    pub updated_unix_ms: Option<i64>,
}

impl PrizeSwitch {
    /// Whether a closing week pays prizes on `board`.
    pub fn pays(&self, board: &str) -> bool {
        self.enabled && !self.boards_off.iter().any(|off| off == board)
    }
}

pub(crate) fn prize_switch(connection: &Connection) -> Result<PrizeSwitch> {
    let row: Option<(bool, String, i64, String, i64)> = connection
        .query_row(
            "SELECT enabled, boards, revision, updated_by, updated_unix_ms FROM arcade_prize_switch WHERE id = 1",
            [],
            |row| Ok((row.get::<_, i64>(0)? != 0, row.get(1)?, row.get(2)?, row.get(3)?, row.get(4)?)),
        )
        .optional()?;
    Ok(match row {
        None => PrizeSwitch {
            enabled: false,
            boards_off: Vec::new(),
            revision: 0,
            updated_by: None,
            updated_unix_ms: None,
        },
        Some((enabled, boards, revision, by, at)) => PrizeSwitch {
            enabled,
            boards_off: serde_json::from_str(&boards)
                .map_err(|_| ArcadeError::Corrupt("prize switch".into()))?,
            revision,
            updated_by: Some(by),
            updated_unix_ms: Some(at),
        },
    })
}

/// The boards ranked by a game's score, in display order.
pub const SCORE_BOARDS: [&str; 5] = ["snake", "tower_drop", "uranium_rush", "hanoi", "mines"];
/// The net-winnings board over the casino games.
pub const CASINO_BOARD: &str = "casino";
/// The boards a prize may be set on (the Elo board may not, see the module notes).
pub const PRIZE_BOARDS: [&str; 6] = [
    "snake",
    "tower_drop",
    "uranium_rush",
    "hanoi",
    "mines",
    CASINO_BOARD,
];
/// The Elo board's id.
pub const ELO_BOARD: &str = "chess";
/// Rows kept per board in a week's standings.
pub const BOARD_ROWS: usize = 10;
/// Games whose net winnings count on the casino board.
const CASINO_GAMES: [&str; 1] = ["blackjack"];
/// Cluster day 4 (1970-01-05) was a Monday.
const FIRST_MONDAY: i64 = 4;

/// The week (Monday 00:00 cluster time onward) that `now` falls in.
pub fn week_of(settings: &Settings, now: i64) -> i64 {
    (settings.day(now) - FIRST_MONDAY).div_euclid(7)
}

/// The first Unix millisecond of `week`.
pub fn week_start(settings: &Settings, week: i64) -> i64 {
    settings.day_start(FIRST_MONDAY + 7 * week)
}

/// The Monday a week starts on, `YYYY-MM-DD`.
pub fn monday(week: i64) -> String {
    civil(FIRST_MONDAY + 7 * week)
}

/// Days since 1970-01-01 as `YYYY-MM-DD` (proleptic Gregorian).
fn civil(days: i64) -> String {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    format!("{year:04}-{month:02}-{day:02}")
}

pub fn board_title(board: &str) -> &'static str {
    match board {
        CASINO_BOARD => "Biggest winner (casino)",
        ELO_BOARD => "Klang Chess rating",
        _ => crate::arcade_games::catalog(board)
            .map(|entry| entry.title)
            .unwrap_or("Unknown"),
    }
}

/// One ranked row.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Standing {
    pub steam: String,
    pub score: i64,
    pub at_unix_ms: i64,
}

/// A score board for `[from, to)`: each player's best counted run; a tie goes
/// to the shorter game (from its start: L9-12 A1), then the earlier finish.
fn score_board(
    connection: &Connection,
    game: &str,
    from: i64,
    to: i64,
    rows: usize,
) -> Result<Vec<Standing>> {
    let mut statement = connection.prepare(
        "SELECT r.steam, r.score, r.finished_unix_ms FROM arcade_runs AS r
         LEFT JOIN arcade_run_flags AS f ON f.run = r.run
         WHERE r.game = ?1 AND r.state = 'verified' AND r.score > 0
           AND r.finished_unix_ms >= ?2 AND r.finished_unix_ms < ?3
           AND (f.run IS NULL OR f.cleared_unix_ms IS NOT NULL)
         ORDER BY r.score DESC, r.finished_unix_ms - r.issued_unix_ms ASC, r.finished_unix_ms ASC, r.run ASC",
    )?;
    let all = statement
        .query_map(params![game, from, to], |row| {
            Ok(Standing {
                steam: row.get(0)?,
                score: row.get(1)?,
                at_unix_ms: row.get(2)?,
            })
        })?
        .collect::<std::result::Result<Vec<_>, _>>()?;
    let mut best: Vec<Standing> = Vec::new();
    for standing in all {
        if best.len() >= rows {
            break;
        }
        if !best.iter().any(|known| known.steam == standing.steam) {
            best.push(standing);
        }
    }
    Ok(best)
}

/// Net tokens won from the house in `[from, to)`: settled casino rounds,
/// payout minus stake, winners only.
fn casino_board(connection: &Connection, from: i64, to: i64, rows: usize) -> Result<Vec<Standing>> {
    let games = CASINO_GAMES
        .iter()
        .map(|game| format!("'{game}'"))
        .collect::<Vec<_>>()
        .join(", ");
    let mut statement = connection.prepare(&format!(
        "SELECT steam, sum(payout_bonus + payout_cashable - stake_bonus - stake_cashable) AS net, max(updated_unix_ms)
         FROM arcade_rounds
         WHERE game IN ({games}) AND state = 'settled' AND updated_unix_ms >= ?1 AND updated_unix_ms < ?2
         GROUP BY steam HAVING net > 0
         ORDER BY net DESC, max(updated_unix_ms) ASC, steam ASC LIMIT ?3"
    ))?;
    let found = statement
        .query_map(params![from, to, rows as i64], |row| {
            Ok(Standing {
                steam: row.get(0)?,
                score: row.get(1)?,
                at_unix_ms: row.get(2)?,
            })
        })?
        .collect::<std::result::Result<Vec<_>, _>>()?;
    Ok(found)
}

fn elo_board(connection: &Connection, rows: usize) -> Result<Vec<Standing>> {
    let mut statement = connection.prepare(
        "SELECT steam, elo FROM arcade_ratings WHERE game = 'chess' AND games > 0
         ORDER BY elo DESC, games DESC, steam ASC LIMIT ?1",
    )?;
    let found = statement
        .query_map([rows as i64], |row| {
            Ok(Standing {
                steam: row.get(0)?,
                score: row.get(1)?,
                at_unix_ms: 0,
            })
        })?
        .collect::<std::result::Result<Vec<_>, _>>()?;
    Ok(found)
}

/// The boards shown for a week, in order: the score boards, then the casino
/// board while it is on.
fn week_boards(
    connection: &Connection,
    settings: &Settings,
    week: i64,
    rows: usize,
) -> Result<Vec<(&'static str, Vec<Standing>)>> {
    let (from, to) = week_bounds(connection, settings, week)?;
    let mut boards = Vec::new();
    for board in SCORE_BOARDS {
        boards.push((board, score_board(connection, board, from, to, rows)?));
    }
    if settings.casino_winners_board {
        boards.push((CASINO_BOARD, casino_board(connection, from, to, rows)?));
    }
    Ok(boards)
}

/// The time a week covers: from its Monday, or from where the last closed week
/// before it ended if that is later (L9-12 A6: a time-zone change can't put a
/// ranked run into a second week), to the next Monday.
pub fn week_bounds(connection: &Connection, settings: &Settings, week: i64) -> Result<(i64, i64)> {
    let to = week_start(settings, week + 1);
    let before: Option<i64> = connection.query_row(
        "SELECT max(to_unix_ms) FROM arcade_weeks WHERE week < ?1",
        [week],
        |row| row.get(0),
    )?;
    let from = week_start(settings, week).max(before.unwrap_or(i64::MIN));
    Ok((from.min(to), to))
}

/// [`week_bounds`] for a store (tests, the operator's view).
pub fn week_bounds_for(store: &ArcadeStore, week: i64) -> Result<(i64, i64)> {
    let settings = load_settings(&store.connection)?;
    week_bounds(&store.connection, &settings, week)
}

/// How long a finished run is kept (L9-13 #6), unless it is the player's best.
pub const RUN_KEEP_MS: i64 = 30 * DAY_MS;
/// Runs deleted per sweep at most, so one sweep stays short.
const RUNS_PER_SWEEP: i64 = 5000;

/// Finished runs older than 30 days, from weeks already closed, except each
/// player's best verified run of each game (it is still shown as their
/// best), and the flags of runs that are gone (L9-13 #6).
pub(crate) fn sweep_runs(tx: &Transaction<'_>, now: i64) -> Result<usize> {
    let closed: Option<i64> =
        tx.query_row("SELECT max(to_unix_ms) FROM arcade_weeks", [], |row| {
            row.get(0)
        })?;
    let Some(closed) = closed else {
        return Ok(0);
    };
    let cutoff = (now - RUN_KEEP_MS).min(closed);
    let runs = tx.execute(
        "DELETE FROM arcade_runs WHERE run IN (
            SELECT r.run FROM arcade_runs AS r
            WHERE r.state != 'issued' AND r.finished_unix_ms IS NOT NULL AND r.finished_unix_ms < ?1
              AND NOT (r.state = 'verified' AND r.score = (
                SELECT max(b.score) FROM arcade_runs AS b
                WHERE b.game = r.game AND b.steam = r.steam AND b.state = 'verified'))
            LIMIT ?2)",
        params![cutoff, RUNS_PER_SWEEP],
    )?;
    if runs > 0 {
        tx.execute(
            "DELETE FROM arcade_run_flags WHERE run NOT IN (SELECT run FROM arcade_runs)",
            [],
        )?;
    }
    Ok(runs)
}

/// Saved puzzles from an earlier week (they can't be finished) and game
/// requests older than 30 days (L9-12 A7). Banking, blackjack and chess
/// requests are kept.
pub(crate) fn sweep_rows(tx: &Transaction<'_>, now: i64) -> Result<(usize, usize)> {
    let settings = load_settings(tx)?;
    let start = week_start(&settings, week_of(&settings, now));
    let puzzles = tx.execute(
        "DELETE FROM arcade_puzzles WHERE started_unix_ms < ?1",
        [start],
    )?;
    let requests = tx.execute(
        "DELETE FROM arcade_requests WHERE at_unix_ms < ?1
           AND scope IN ('hanoi', 'mines', 'run-start', 'run-finish', 'snake-start', 'snake-finish')",
        [now - 30 * DAY_MS],
    )?;
    Ok((puzzles, requests))
}

/// The place shown for each row: a tie on score shares the first place of
/// its group (L9-13: ties share prizes, so they share the place too).
pub fn places(rows: &[Standing]) -> Vec<usize> {
    let mut places = Vec::with_capacity(rows.len());
    for (index, row) in rows.iter().enumerate() {
        let place = match index {
            0 => 1,
            _ if rows[index - 1].score == row.score => places[index - 1],
            _ => index + 1,
        };
        places.push(place);
    }
    places
}

fn standings_json(rows: &[Standing]) -> Value {
    let places = places(rows);
    Value::Array(
        rows.iter()
            .zip(places)
            .map(|(row, place)| {
                json!({"place": place, "steam": row.steam, "score": row.score, "atUnixMs": row.at_unix_ms})
            })
            .collect(),
    )
}

fn prizes_for(settings: &Settings, board: &str) -> Value {
    let mut prizes: Vec<_> = settings
        .weekly_prizes
        .iter()
        .filter(|prize| prize.board == board)
        .collect();
    prizes.sort_by_key(|prize| prize.place);
    Value::Array(
        prizes
            .iter()
            .map(|prize| json!({"place": prize.place, "tokens": prize.tokens}))
            .collect(),
    )
}

fn ordinal(place: i64) -> String {
    let suffix = match (place % 10, place % 100) {
        (1, 11) | (2, 12) | (3, 13) => "th",
        (1, _) => "st",
        (2, _) => "nd",
        (3, _) => "rd",
        _ => "th",
    };
    format!("{place}{suffix}")
}

fn switch_json(switch: &PrizeSwitch, settings: &Settings, now: i64) -> Value {
    let week = week_of(settings, now);
    json!({
        "schema": crate::arcade::SCHEMA,
        "enabled": switch.enabled,
        "boardsOff": switch.boards_off,
        "revision": switch.revision,
        "updatedBy": switch.updated_by,
        "updatedUnixMs": switch.updated_unix_ms,
        "week": week,
        "weekOf": monday(week),
        "closesUnixMs": week_start(settings, week + 1),
        "cashable": false,
    })
}

/// Whether `board` pays prizes when this week closes: the switch is on for
/// it, and it has a prize of at least one token.
fn board_pays(settings: &Settings, switch: &PrizeSwitch, board: &str) -> bool {
    switch.pays(board)
        && settings
            .weekly_prizes
            .iter()
            .any(|prize| prize.board == board && prize.tokens > 0)
}

/// Record the flags on a verified run (from `run_finish` or a puzzle) and audit them.
pub(crate) fn flag_run(
    tx: &Transaction<'_>,
    run: &str,
    game: &str,
    steam: &str,
    score: i64,
    flags: &[String],
    now: i64,
) -> Result<()> {
    tx.execute(
        "INSERT INTO arcade_run_flags (run, game, steam, score, flags, flagged_unix_ms) VALUES (?1, ?2, ?3, ?4, ?5, ?6)
         ON CONFLICT (run) DO NOTHING",
        params![run, game, steam, score, flags.join(","), now],
    )?;
    audit(
        tx,
        "system",
        "run-flagged",
        run,
        &json!({"game": game, "steam": steam, "score": score, "flags": flags}),
        now,
    )?;
    Ok(())
}

/// Close every week that has ended and is not closed yet (at most the last
/// eight), paying its prizes. The first time ever, the week before is marked
/// closed without prizes: weeks played before A3 pay nothing.
pub(crate) fn close_weeks(tx: &Transaction<'_>, now: i64) -> Result<i64> {
    let settings = load_settings(tx)?;
    let current = week_of(&settings, now);
    let last: Option<i64> =
        tx.query_row("SELECT max(week) FROM arcade_weeks", [], |row| row.get(0))?;
    let Some(last) = last else {
        tx.execute(
            "INSERT INTO arcade_weeks (week, from_unix_ms, to_unix_ms, closed_unix_ms, prizes, standings) VALUES (?1, ?2, ?3, ?4, 'baseline', ?5)",
            params![
                current - 1,
                week_start(&settings, current - 1),
                week_start(&settings, current),
                now,
                json!({"baseline": true}).to_string()
            ],
        )?;
        return Ok(0);
    };
    let mut closed = 0;
    for week in (last + 1).max(current - 8)..current {
        close_week(tx, &settings, week, now)?;
        closed += 1;
    }
    Ok(closed)
}

fn close_week(tx: &Transaction<'_>, settings: &Settings, week: i64, now: i64) -> Result<()> {
    let (from, to) = week_bounds(tx, settings, week)?;
    // Every ranked row, so a tie running past the stored rows still shares.
    let boards = week_boards(tx, settings, week, 1000)?;
    let mut standings = serde_json::Map::new();
    let ceiling = settings
        .free_cap
        .saturating_mul(settings.prize_ceiling_multiplier);
    let date = monday(week);
    let switch = prize_switch(tx)?;
    for (board, rows) in &boards {
        standings.insert(
            board.to_string(),
            standings_json(&rows[..rows.len().min(BOARD_ROWS)]),
        );
        // The switch is read when the week closes: off (or this board off) pays nothing, ever.
        if !switch.pays(board) {
            continue;
        }
        let prize_at = |index: usize| -> i64 {
            settings
                .weekly_prizes
                .iter()
                .filter(|prize| prize.board == *board && prize.place == index as i64 + 1)
                .map(|prize| prize.tokens)
                .sum()
        };
        let last_paid = settings
            .weekly_prizes
            .iter()
            .filter(|prize| prize.board == *board)
            .map(|prize| prize.place)
            .max()
            .unwrap_or(0)
            .max(0) as usize;
        // L9-13 #1 and #3: players tied on score share the prizes of the
        // places they cover, equally (rounded down), whoever finished first.
        let mut first = 0;
        while first < rows.len() && first < last_paid {
            let mut last = first;
            while last + 1 < rows.len() && rows[last + 1].score == rows[first].score {
                last += 1;
            }
            let pool: i64 = (first..=last).map(prize_at).sum();
            let tied = (last - first + 1) as i64;
            let share = pool / tied;
            if share > 0 {
                for (index, winner) in rows.iter().enumerate().take(last + 1).skip(first) {
                    pay_prize(
                        tx,
                        settings,
                        &Payout {
                            week,
                            board,
                            date: &date,
                            place: index as i64 + 1,
                            shown: first as i64 + 1,
                            tied,
                            winner,
                            tokens: share,
                            ceiling,
                        },
                        now,
                    )?;
                }
            }
            first = last + 1;
        }
    }
    tx.execute(
        "INSERT INTO arcade_weeks (week, from_unix_ms, to_unix_ms, closed_unix_ms, prizes, standings) VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
        params![week, from, to, now, if switch.enabled { "on" } else { "off" }, Value::Object(standings).to_string()],
    )?;
    audit(
        tx,
        "system",
        "week-closed",
        &date,
        &json!({"week": week, "prizes": if switch.enabled { "on" } else { "off" }}),
        now,
    )?;
    Ok(())
}

/// One prize row of a closing week.
struct Payout<'a> {
    week: i64,
    board: &'a str,
    date: &'a str,
    /// The row's own place (the prize key).
    place: i64,
    /// The place shown: the first place of its tie.
    shown: i64,
    /// Players sharing the tie (1 = no tie).
    tied: i64,
    winner: &'a Standing,
    tokens: i64,
    ceiling: i64,
}

fn pay_prize(
    tx: &Transaction<'_>,
    settings: &Settings,
    payout: &Payout<'_>,
    now: i64,
) -> Result<()> {
    let Payout {
        week,
        board,
        date,
        place,
        shown,
        tied,
        winner,
        tokens,
        ceiling,
    } = *payout;
    let account = player(&winner.steam);
    let held = balance(tx, &account, "bonus")?;
    let room = (ceiling - held).max(0);
    let (paid, note) = if !settings.enabled {
        (0, "arcade-disabled")
    } else if tokens > room {
        (room, "ceiling")
    } else {
        (tokens, "paid")
    };
    let request = format!("prize:{board}:{date}:{place}");
    let placed = if tied > 1 {
        format!(
            "tied for {} with {} other player(s)",
            ordinal(shown),
            tied - 1
        )
    } else {
        format!("placed {}", ordinal(shown))
    };
    let receipt = if paid > 0 {
        Some(post(
            tx,
            &TxMeta {
                kind: "grant.prize",
                steam: Some(&winner.steam),
                node: None,
                order_seq: None,
                request_id: Some(&request),
                actor: "system",
                reason: &format!("weekly prize: {} {date}, {placed}", board_title(board)),
            },
            &[(MINT, "bonus", -paid), (&account, "bonus", paid)],
            now,
        )?)
    } else {
        None
    };
    tx.execute(
        "INSERT INTO arcade_prizes (week, board, place, steam, score, tokens_due, tokens_paid, tx, note, paid_unix_ms)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
        params![week, board, place, winner.steam, winner.score, tokens, paid, receipt, note, now],
    )?;
    let shared = if tied > 1 { " (a shared prize)" } else { "" };
    let text = match note {
        "paid" => format!(
            "Weekly board {}, week of {date}: you {placed} and won {paid} free tokens{shared}.",
            board_title(board)
        ),
        "ceiling" => format!(
            "Weekly board {}, week of {date}: you {placed}. Your free tokens are at the prize ceiling, so {paid} of the {tokens} prize tokens were paid.",
            board_title(board)
        ),
        _ => format!(
            "Weekly board {}, week of {date}: you {placed}. The arcade is switched off, so no prize was paid.",
            board_title(board)
        ),
    };
    notice(tx, &winner.steam, &text, now)?;
    Ok(())
}
impl ArcadeStore {
    /// The newest audit rows of one action (tests and the owner's audit view).
    pub fn audit_rows(&self, action: &str, limit: i64) -> Result<Vec<Value>> {
        let mut statement = self.connection.prepare(
            "SELECT actor, subject, detail, at_unix_ms FROM arcade_audit WHERE action = ?1 ORDER BY rowid DESC LIMIT ?2",
        )?;
        let rows = statement
            .query_map(params![action, limit.clamp(1, 500)], |row| {
                let detail: String = row.get(2)?;
                Ok(json!({
                    "actor": row.get::<_, String>(0)?,
                    "subject": row.get::<_, String>(1)?,
                    "detail": serde_json::from_str::<Value>(&detail).unwrap_or(Value::Null),
                    "atUnixMs": row.get::<_, i64>(3)?,
                }))
            })?
            .collect::<std::result::Result<Vec<_>, _>>()?;
        Ok(rows)
    }
    /// Whether any board pays prizes when this week closes (L9-13 note): the
    /// switch is on, and at least one board that is not switched off has a
    /// prize. What players see as "Prizes this week".
    pub fn prizes_this_week(&self) -> Result<bool> {
        let settings = load_settings(&self.connection)?;
        let switch = prize_switch(&self.connection)?;
        Ok(PRIZE_BOARDS
            .iter()
            .any(|board| board_pays(&settings, &switch, board)))
    }

    /// The prize switch and the week it applies to (`GET /v1/arcade/prizes`).
    pub fn prizes_state(&self, now: i64) -> Result<Value> {
        let settings = load_settings(&self.connection)?;
        let switch = prize_switch(&self.connection)?;
        Ok(switch_json(&switch, &settings, now))
    }

    /// Flip the prize switch (operator). `revision` must be the current one;
    /// `boards_off` (optional) replaces the list of boards switched off.
    pub fn set_prizes(
        &mut self,
        enabled: bool,
        boards_off: Option<Vec<String>>,
        revision: i64,
        by: &str,
        now: i64,
    ) -> Result<Value> {
        let tx = self
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let before = prize_switch(&tx)?;
        if revision != before.revision {
            return Err(ArcadeError::Conflict("revision-mismatch"));
        }
        let mut boards = boards_off.unwrap_or_else(|| before.boards_off.clone());
        if boards
            .iter()
            .any(|board| !PRIZE_BOARDS.contains(&board.as_str()))
        {
            return Err(ArcadeError::Invalid("boards"));
        }
        boards.sort();
        boards.dedup();
        let after = PrizeSwitch {
            enabled,
            boards_off: boards,
            revision: before.revision + 1,
            updated_by: Some(by.to_string()),
            updated_unix_ms: Some(now),
        };
        tx.execute(
            "INSERT INTO arcade_prize_switch (id, enabled, boards, revision, updated_by, updated_unix_ms) VALUES (1, ?1, ?2, ?3, ?4, ?5)
             ON CONFLICT (id) DO UPDATE SET enabled = excluded.enabled, boards = excluded.boards, revision = excluded.revision,
               updated_by = excluded.updated_by, updated_unix_ms = excluded.updated_unix_ms",
            params![
                i64::from(after.enabled),
                serde_json::to_string(&after.boards_off).unwrap_or_else(|_| "[]".into()),
                after.revision,
                by,
                now
            ],
        )?;
        audit(
            &tx,
            by,
            "prizes-switch",
            "cluster",
            &json!({"before": {"enabled": before.enabled, "boardsOff": before.boards_off}, "after": {"enabled": after.enabled, "boardsOff": after.boards_off}, "revision": after.revision}),
            now,
        )?;
        let settings = load_settings(&tx)?;
        tx.commit()?;
        Ok(switch_json(&after, &settings, now))
    }

    /// The boards for `week` (default: the current one), with each board's
    /// prizes, and, once the week is closed, what was paid.
    pub fn boards(&self, week: Option<i64>, rows: usize, now: i64) -> Result<Value> {
        let settings = load_settings(&self.connection)?;
        let week = week.unwrap_or_else(|| week_of(&settings, now));
        let rows = rows.clamp(1, 50);
        let closed: Option<i64> = self
            .connection
            .query_row(
                "SELECT closed_unix_ms FROM arcade_weeks WHERE week = ?1",
                [week],
                |row| row.get(0),
            )
            .optional()?;
        let mut boards = Vec::new();
        for (board, standings) in week_boards(&self.connection, &settings, week, rows)? {
            boards.push(json!({
                "board": board,
                "title": board_title(board),
                "rows": standings_json(&standings),
                "prizes": prizes_for(&settings, board),
            }));
        }
        let elo = elo_board(&self.connection, rows)?;
        boards.push(json!({
            "board": ELO_BOARD,
            "title": board_title(ELO_BOARD),
            "rows": standings_json(&elo),
            "prizes": [],
            "standing": true,
        }));
        let paid = self.prizes(week)?;
        let marked: Option<String> = self
            .connection
            .query_row(
                "SELECT prizes FROM arcade_weeks WHERE week = ?1",
                [week],
                |row| row.get(0),
            )
            .optional()?;
        let switch = prize_switch(&self.connection)?;
        Ok(json!({
            "prizes": marked.unwrap_or_else(|| if switch.enabled { "on".into() } else { "off".into() }),
            "schema": crate::arcade::SCHEMA,
            "week": week,
            "weekOf": monday(week),
            "fromUnixMs": week_bounds(&self.connection, &settings, week)?.0,
            "toUnixMs": week_bounds(&self.connection, &settings, week)?.1,
            "closed": closed.is_some(),
            "closedUnixMs": closed,
            "boards": boards,
            "paid": paid,
        }))
    }

    /// The prizes paid (or capped, or skipped) for a closed week.
    pub fn prizes(&self, week: i64) -> Result<Vec<Value>> {
        let mut statement = self.connection.prepare(
            "SELECT board, place, steam, score, tokens_due, tokens_paid, tx, note, paid_unix_ms FROM arcade_prizes
             WHERE week = ?1 ORDER BY board, place",
        )?;
        let rows = statement
            .query_map([week], |row| {
                Ok(json!({
                    "board": row.get::<_, String>(0)?,
                    "place": row.get::<_, i64>(1)?,
                    "steam": row.get::<_, String>(2)?,
                    "score": row.get::<_, i64>(3)?,
                    "tokensDue": row.get::<_, i64>(4)?,
                    "tokensPaid": row.get::<_, i64>(5)?,
                    "receiptId": row.get::<_, Option<i64>>(6)?,
                    "note": row.get::<_, String>(7)?,
                    "atUnixMs": row.get::<_, i64>(8)?,
                }))
            })?
            .collect::<std::result::Result<Vec<_>, _>>()?;
        Ok(rows)
    }

    /// The flagged runs: `open` (not cleared), `cleared`, or all.
    pub fn flags(&self, which: &str, limit: i64) -> Result<Vec<Value>> {
        let filter = match which {
            "open" => "WHERE cleared_unix_ms IS NULL",
            "cleared" => "WHERE cleared_unix_ms IS NOT NULL",
            "all" => "",
            _ => return Err(ArcadeError::Invalid("state")),
        };
        let mut statement = self.connection.prepare(&format!(
            "SELECT run, game, steam, score, flags, flagged_unix_ms, cleared_by, cleared_reason, cleared_unix_ms
             FROM arcade_run_flags {filter} ORDER BY flagged_unix_ms DESC, run LIMIT ?1"
        ))?;
        let rows = statement
            .query_map([limit.clamp(1, 500)], |row| {
                let flags: String = row.get(4)?;
                let cleared: Option<i64> = row.get(8)?;
                Ok(json!({
                    "run": row.get::<_, String>(0)?,
                    "game": row.get::<_, String>(1)?,
                    "steam": row.get::<_, String>(2)?,
                    "score": row.get::<_, i64>(3)?,
                    "flags": flags.split(',').filter(|flag| !flag.is_empty()).collect::<Vec<_>>(),
                    "flaggedUnixMs": row.get::<_, i64>(5)?,
                    "cleared": cleared.map(|at| json!({"by": row.get::<_, Option<String>>(6).ok().flatten(), "reason": row.get::<_, Option<String>>(7).ok().flatten(), "atUnixMs": at})),
                }))
            })?
            .collect::<std::result::Result<Vec<_>, _>>()?;
        Ok(rows)
    }

    /// The owner clears a flagged run: it counts on its week's board from now
    /// on (a week already closed is not paid again).
    pub fn clear_flag(&mut self, run: &str, by: &str, reason: &str, now: i64) -> Result<Value> {
        let tx = self
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let found: Option<Option<i64>> = tx
            .query_row(
                "SELECT cleared_unix_ms FROM arcade_run_flags WHERE run = ?1",
                [run],
                |row| row.get(0),
            )
            .optional()?;
        match found {
            None => return Err(ArcadeError::NotFound("no-flag")),
            Some(Some(_)) => return Err(ArcadeError::Refused("already-cleared")),
            Some(None) => {}
        }
        tx.execute(
            "UPDATE arcade_run_flags SET cleared_by = ?2, cleared_reason = ?3, cleared_unix_ms = ?4 WHERE run = ?1",
            params![run, by, reason, now],
        )?;
        audit(
            &tx,
            by,
            "flag-cleared",
            run,
            &json!({"reason": reason}),
            now,
        )?;
        tx.commit()?;
        Ok(
            json!({"schema": crate::arcade::SCHEMA, "run": run, "cleared": {"by": by, "reason": reason, "atUnixMs": now}}),
        )
    }

    /// What a player sees: this week's boards (top `rows`), with the player's
    /// own place and best score on each, and the prizes.
    pub fn player_boards(&self, steam: &str, rows: usize, now: i64) -> Result<Value> {
        let settings = load_settings(&self.connection)?;
        let switch = prize_switch(&self.connection)?;
        let week = week_of(&settings, now);
        let mut boards = Vec::new();
        for (board, all) in week_boards(&self.connection, &settings, week, 1000)? {
            let mine = all.iter().position(|row| row.steam == steam);
            let shown = places(&all);
            boards.push(json!({
                "board": board,
                "title": board_title(board),
                "rows": standings_json(&all[..all.len().min(rows.clamp(1, 20))]),
                "prizes": prizes_for(&settings, board),
                // L9-13 note: false for a board switched off (or with no prize).
                "paysThisWeek": board_pays(&settings, &switch, board),
                "you": mine.map(|index| json!({"place": shown[index], "score": all[index].score})),
            }));
        }
        let ends = week_start(&settings, week + 1);
        Ok(json!({
            "schema": crate::arcade::SCHEMA,
            "week": week,
            "weekOf": monday(week),
            "endsUnixMs": ends,
            "endsInHours": ((ends - now).max(0) + 3_599_999) / 3_600_000,
            "prizesThisWeek": PRIZE_BOARDS
                .iter()
                .any(|board| board_pays(&settings, &switch, board)),
            "boards": boards,
        }))
    }
}

/// A week's length in milliseconds.
pub const WEEK_MS: i64 = 7 * DAY_MS;
