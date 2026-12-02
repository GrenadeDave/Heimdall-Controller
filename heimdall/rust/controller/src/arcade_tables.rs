//! L8 A4, part 3: casino tables on the ledger (heimdall/docs/ARCADE-DESIGN.md
//! §3.2, §4.4, §6, §8.1 #3): Texas hold'em (`arcade_holdem` plays the hands).
//! Play tokens only; closed until the owner approves it.
//!
//! - **A table** lives on the Controller, so players sit down from any node
//!   where the game is open, and a node going away loses nothing. A player
//!   sits at one hold'em table at a time.
//! - **Tokens.** Sitting down moves the buy-in from the player (free tokens
//!   first) into the table's own account `table:<id>` (`table.buyin`); leaving
//!   moves the stack back (`table.cashout`); the rake goes to the house
//!   (`table.rake`). Chips change hands inside the table, so the table's
//!   account always holds exactly the stacks and the pot, free and bought
//!   tokens apart.
//! - **Each hand's seed** is `HMAC-SHA256(day secret, "<table>-<hand>:<table>")`:
//!   the commit is shown when the hand starts, the seed once it is over. A
//!   day's secret is not revealed while a hand seeded from it is still on.
//! - **The turn clock** (the game's `turn_seconds`, 30 s): the seat to act
//!   checks or folds; two missed turns sit it out. Leaving during a hand folds
//!   at the player's turn; the stack goes back when the hand ends.
//! - **Collusion** (§6): after every hand the chips each loser lost are
//!   credited to the winners pro rata, per pair of players and day; the owner
//!   lists pairs whose one-way flow over the last days passes a threshold.
//! - **Loss limit**: buy-ins less cash-outs today count toward a player's
//!   daily loss limit, as round stakes do.

use crate::arcade::{
    ArcadeError, ArcadeStore, MINT, Result, Settings, TxMeta, balance, digest, load_settings,
    player, post, remember, replayed, wallet_json,
};
use crate::arcade_games::{
    check_limits, draw_stake, random_id, require_available, revealed, seed_day, seed_of,
};
use crate::arcade_holdem::{Action, Chips, Seat, Table};
use crate::arcade_rng::{self, ChaCha};
use rusqlite::{Connection, OptionalExtension, Transaction, TransactionBehavior, params};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

pub const TABLE_TABLES: &str = "
CREATE TABLE IF NOT EXISTS arcade_tables (
    table_id TEXT PRIMARY KEY,
    game TEXT NOT NULL,
    node TEXT NOT NULL,
    state TEXT NOT NULL,
    data TEXT NOT NULL,
    hand_seed_day INTEGER,
    deadline_unix_ms INTEGER NOT NULL,
    created_unix_ms INTEGER NOT NULL,
    updated_unix_ms INTEGER NOT NULL
) WITHOUT ROWID;
CREATE INDEX IF NOT EXISTS arcade_tables_state ON arcade_tables (state, deadline_unix_ms);
CREATE TABLE IF NOT EXISTS arcade_table_seats (
    steam TEXT PRIMARY KEY,
    table_id TEXT NOT NULL
) WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS arcade_flows (
    from_steam TEXT NOT NULL,
    to_steam TEXT NOT NULL,
    day INTEGER NOT NULL,
    tokens INTEGER NOT NULL,
    hands INTEGER NOT NULL,
    PRIMARY KEY (from_steam, to_steam, day)
) WITHOUT ROWID;
";

/// Seats at a new table, by default.
pub const DEFAULT_SEATS: usize = 6;
/// Buy-in limits in big blinds (the game's min and max bet bound them too).
pub const MIN_BUY_IN_BB: i64 = 20;
pub const MAX_BUY_IN_BB: i64 = 200;

/// A table as stored.
#[derive(Clone, Debug, Serialize, Deserialize)]
struct Record {
    table: Table,
    /// Players who asked to leave during a hand: they go when it ends.
    leaving: Vec<String>,
    /// The hand in play: its round id, seed day and commit.
    hand_round: Option<String>,
    hand_day: Option<i64>,
    hand_commit: Option<String>,
    /// The last finished hand's round id, commit and seed (revealed).
    last_round: Option<String>,
    last_commit: Option<String>,
    last_seed: Option<String>,
    /// L9-15 #3: the node each player sat down from (steam, node); only that
    /// node may play, leave or see the seat's cards.
    #[serde(default)]
    nodes: Vec<(String, String)>,
    /// L9-15 #2: the decision the clock is running for (hand, actions so far)
    /// and its deadline. Only a move (or the clock) changes the decision, so
    /// a join or a leave can't hold a hand open.
    #[serde(default)]
    decision: Option<(u64, usize)>,
    #[serde(default)]
    decision_deadline: i64,
}

/// The node a seat was taken from, or `not-your-node`.
/// The seat's own node only. A seat with no node on record (a table saved
/// before L9-15) is refused too (L9-17 A): it can still leave, see `leave_node`.
fn check_node(nodes: &[(String, String)], steam: &str, node: &str) -> Result<()> {
    match nodes.iter().find(|(known, _)| known == steam) {
        Some((_, seated)) if seated == node => Ok(()),
        _ => Err(ArcadeError::Refused("not-your-node")),
    }
}

/// Leaving: the seat's own node, or any node for a seat with no node on
/// record, so stacks and entries from before L9-15 are never trapped.
fn leave_node(nodes: &[(String, String)], steam: &str, node: &str) -> Result<()> {
    if nodes.iter().any(|(known, _)| known == steam) {
        check_node(nodes, steam, node)
    } else {
        Ok(())
    }
}

fn escrow(table: &str) -> String {
    format!("table:{table}")
}

fn load(connection: &Connection, table: &str) -> Result<(Record, String, String)> {
    let found: Option<(String, String, String)> = connection
        .query_row(
            "SELECT data, state, node FROM arcade_tables WHERE table_id = ?1 AND game = 'holdem'",
            [table],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .optional()?;
    let (data, state, node) = found.ok_or(ArcadeError::NotFound("no-table"))?;
    let record: Record =
        serde_json::from_str(&data).map_err(|_| ArcadeError::Corrupt(format!("table {table}")))?;
    Ok((record, state, node))
}

/// Save a table; its deadline is the current decision's (L9-15 #2): set when
/// the decision changes, kept otherwise, none while no hand is on.
fn save(
    tx: &Transaction<'_>,
    table: &str,
    record: &mut Record,
    turn_seconds: i64,
    now: i64,
) -> Result<()> {
    let key = record
        .table
        .hand
        .as_ref()
        .map(|hand| (hand.number, hand.actions.len()));
    if key != record.decision {
        record.decision = key;
        record.decision_deadline = now + turn_seconds * 1000;
    }
    let deadline = if key.is_some() {
        record.decision_deadline
    } else {
        i64::MAX
    };
    let state = if record.table.seats.iter().any(Option::is_some) {
        "open"
    } else {
        "closed"
    };
    let data =
        serde_json::to_string(record).map_err(|error| ArcadeError::Corrupt(error.to_string()))?;
    tx.execute(
        "UPDATE arcade_tables SET data = ?2, state = ?3, hand_seed_day = ?4, deadline_unix_ms = ?5, updated_unix_ms = ?6 WHERE table_id = ?1",
        params![table, data, state, record.hand_day, deadline, now],
    )?;
    Ok(())
}

fn seated_at(connection: &Connection, steam: &str) -> Result<Option<String>> {
    Ok(connection
        .query_row(
            "SELECT table_id FROM arcade_table_seats WHERE steam = ?1",
            [steam],
            |row| row.get(0),
        )
        .optional()?)
}

/// Move `buy_in` (free first) from the player to the table.
fn buy_in(
    tx: &Transaction<'_>,
    table: &str,
    steam: &str,
    node: &str,
    amount: i64,
    request_id: &str,
    now: i64,
) -> Result<Chips> {
    let (bonus, cashable) = draw_stake(tx, steam, amount, false)?;
    let account = player(steam);
    let to = escrow(table);
    post(
        tx,
        &TxMeta {
            kind: "table.buyin",
            steam: Some(steam),
            node: Some(node),
            order_seq: None,
            request_id: Some(request_id),
            actor: "player",
            reason: &format!("hold'em table {table}"),
        },
        &[
            (&account, "bonus", -bonus),
            (&to, "bonus", bonus),
            (&account, "cashable", -cashable),
            (&to, "cashable", cashable),
        ],
        now,
    )?;
    tx.execute(
        "INSERT INTO arcade_table_seats (steam, table_id) VALUES (?1, ?2)",
        params![steam, table],
    )?;
    Ok(Chips { bonus, cashable })
}

/// A seat leaves: its stack goes back to the player.
fn cash_out(
    tx: &Transaction<'_>,
    table: &str,
    record: &mut Record,
    index: usize,
    now: i64,
) -> Result<i64> {
    let Some(seat) = record.table.seats[index].take() else {
        return Ok(0);
    };
    let account = player(&seat.steam);
    let from = escrow(table);
    post(
        tx,
        &TxMeta {
            kind: "table.cashout",
            steam: Some(&seat.steam),
            node: None,
            order_seq: None,
            request_id: None,
            actor: "system",
            reason: &format!("hold'em table {table}"),
        },
        &[
            (&from, "bonus", -seat.stack.bonus),
            (&account, "bonus", seat.stack.bonus),
            (&from, "cashable", -seat.stack.cashable),
            (&account, "cashable", seat.stack.cashable),
        ],
        now,
    )?;
    tx.execute(
        "DELETE FROM arcade_table_seats WHERE steam = ?1",
        [&seat.steam],
    )?;
    record.leaving.retain(|steam| *steam != seat.steam);
    record.nodes.retain(|(steam, _)| *steam != seat.steam);
    Ok(seat.stack.total())
}

/// L9-15 #4: a player who asked to leave folds as soon as it is their turn.
fn fold_leavers(record: &mut Record) {
    loop {
        let Some(index) = record.table.hand.as_ref().and_then(|hand| hand.to_act) else {
            return;
        };
        let Some(steam) = record.table.seats[index]
            .as_ref()
            .map(|seat| seat.steam.clone())
        else {
            return;
        };
        if !record.leaving.contains(&steam) || record.table.act(&steam, Action::Fold).is_err() {
            return;
        }
    }
}

/// After a hand: the rake to the house, the flows between players, the seed
/// revealed, leavers cashed out, broke seats cashed out, then the next hand.
fn after_hand(tx: &Transaction<'_>, table: &str, record: &mut Record, now: i64) -> Result<()> {
    fold_leavers(record);
    if record.table.hand.is_some() {
        return Ok(());
    }
    if let (Some(round), Some(day)) = (record.hand_round.take(), record.hand_day.take()) {
        let seed = seed_of(tx, day, &round, table)?;
        record.last_round = Some(round);
        record.last_commit = record.hand_commit.take();
        record.last_seed = Some(arcade_rng::hex(&seed));
        if let Some(last) = record.table.last.clone() {
            if last.rake.total() > 0 {
                post(
                    tx,
                    &TxMeta {
                        kind: "table.rake",
                        steam: None,
                        node: None,
                        order_seq: None,
                        request_id: None,
                        actor: "system",
                        reason: &format!("hold'em table {table} hand {}", last.number),
                    },
                    &[
                        (&escrow(table), "bonus", -last.rake.bonus),
                        (MINT, "bonus", last.rake.bonus),
                        (&escrow(table), "cashable", -last.rake.cashable),
                        (MINT, "cashable", last.rake.cashable),
                    ],
                    now,
                )?;
            }
            // Who lost to whom: each seat's net for the hand.
            let mut net: Vec<(String, i64)> = last
                .committed
                .iter()
                .map(|(steam, put)| (steam.clone(), -put))
                .collect();
            for award in &last.awards {
                if let Some(entry) = net.iter_mut().find(|(steam, _)| *steam == award.steam) {
                    entry.1 += award.chips.total();
                }
            }
            record_flows(tx, &net, now)?;
        }
    }
    let n = record.table.seats.len();
    for index in 0..n {
        let leave = record.table.seats[index]
            .as_ref()
            .is_some_and(|seat| record.leaving.contains(&seat.steam) || seat.stack.total() == 0);
        if leave {
            cash_out(tx, table, record, index, now)?;
        }
    }
    start_hand(tx, table, record, now)?;
    Ok(())
}

/// Who lost to whom in a finished hand or pot game (each player's net):
/// each loser's loss, shared among the winners by their gains (§6).
fn record_flows(tx: &Transaction<'_>, net: &[(String, i64)], now: i64) -> Result<()> {
    let gains: i64 = net.iter().filter(|(_, n)| *n > 0).map(|(_, n)| n).sum();
    if gains == 0 {
        return Ok(());
    }
    let day = seed_day(now);
    for (loser, lost) in net.iter().filter(|(_, n)| *n < 0) {
        for (winner, gained) in net.iter().filter(|(_, n)| *n > 0) {
            let tokens = -lost * gained / gains;
            tx.execute(
                "INSERT INTO arcade_flows (from_steam, to_steam, day, tokens, hands) VALUES (?1, ?2, ?3, ?4, 1)
                 ON CONFLICT (from_steam, to_steam, day) DO UPDATE SET tokens = tokens + excluded.tokens, hands = hands + 1",
                params![loser, winner, day, tokens],
            )?;
        }
    }
    Ok(())
}

/// Start the next hand when two seats are ready and today's secret is
/// unrevealed, and only while hold'em is open (L9-17 B: a running hand plays
/// out, but a closed game deals no more blinds).
fn start_hand(tx: &Transaction<'_>, table: &str, record: &mut Record, now: i64) -> Result<()> {
    if record.table.hand.is_some() || record.table.ready().len() < 2 {
        return Ok(());
    }
    if !load_settings(tx)?.enabled || !crate::arcade_games::game_row(tx, "holdem")?.approved {
        return Ok(());
    }
    let day = seed_day(now);
    if revealed(tx, day)? {
        return Ok(());
    }
    let round = format!("{table}-{}", record.table.hands_played + 1);
    let seed = seed_of(tx, day, &round, table)?;
    let mut deck: Vec<u8> = (0..52).collect();
    ChaCha::from_seed(&seed).shuffle(&mut deck);
    record.table.start_hand(deck);
    record.hand_round = Some(round);
    record.hand_day = Some(day);
    record.hand_commit = Some(arcade_rng::commit(&seed));
    // A hand can end at once (everyone all-in on the blinds).
    if record.table.hand.is_none() {
        after_hand(tx, table, record, now)?;
    }
    Ok(())
}

fn view(
    record: &Record,
    table: &str,
    viewer: Option<&str>,
    state: &str,
    settings: &Settings,
    connection: &Connection,
    now: i64,
) -> Result<Value> {
    let mut view = record.table.view(viewer);
    view["table"] = json!(table);
    view["state"] = json!(state);
    view["handCommit"] = json!(record.hand_commit);
    view["lastHand"] =
        json!({"round": record.last_round, "commit": record.last_commit, "seed": record.last_seed});
    view["leaving"] = json!(record.leaving);
    if let Some(steam) = viewer {
        view["wallet"] = wallet_json(connection, steam, settings, now)?;
    }
    Ok(view)
}

/// The turn clock on open tables (the sweeper). Returns the seats timed out.
pub(crate) fn sweep_tables(tx: &Transaction<'_>, now: i64) -> Result<usize> {
    let due: Vec<String> = {
        let mut statement = tx.prepare(
            "SELECT table_id FROM arcade_tables WHERE game = 'holdem' AND state = 'open' AND deadline_unix_ms < ?1",
        )?;
        statement
            .query_map([now], |row| row.get(0))?
            .collect::<std::result::Result<_, _>>()?
    };
    let mut timed_out = 0;
    for table in due {
        let done = crate::arcade_games::sweep_item(tx, &table, || -> Result<bool> {
            let (mut record, _, _) = load(tx, &table)?;
            let turn = crate::arcade_games::game_row(tx, "holdem")?.turn_seconds;
            let mut timed = false;
            if record.table.hand.is_some() {
                if let Some(steam) = record.table.time_out() {
                    timed = true;
                    crate::arcade::notice(
                        tx,
                        &steam,
                        &format!(
                            "Hold'em table {table}: your turn clock ran out (checked or folded)."
                        ),
                        now,
                    )?;
                }
                after_hand(tx, &table, &mut record, now)?;
            } else {
                start_hand(tx, &table, &mut record, now)?;
            }
            save(tx, &table, &mut record, turn, now)?;
            Ok(timed)
        })?;
        if done == Some(true) {
            timed_out += 1;
        }
    }
    Ok(timed_out)
}

/// The tokens a player has put on tables today, less what came back (the loss limit).
pub(crate) fn table_loss_today(connection: &Connection, steam: &str, since: i64) -> Result<i64> {
    let account = player(steam);
    let net: i64 = connection.query_row(
        "SELECT coalesce(sum(e.delta), 0) FROM arcade_entries AS e JOIN arcade_tx AS t ON t.tx = e.tx
         WHERE t.kind IN ('table.buyin', 'table.cashout') AND t.at_unix_ms >= ?1 AND e.account = ?2",
        params![since, account],
        |row| row.get(0),
    )?;
    // Tokens still on a table count as lost until they come back. L9-15 #6:
    // never below zero, so a buy-in yesterday cashed out today adds no headroom.
    Ok((-net).max(0))
}

/// Whether a hand seeded from `day` is still on (its secret stays hidden).
pub(crate) fn hand_on(connection: &Connection, day: i64) -> Result<bool> {
    Ok(connection.query_row(
        "SELECT EXISTS (SELECT 1 FROM arcade_tables WHERE hand_seed_day = ?1)",
        [day],
        |row| row.get(0),
    )?)
}

impl ArcadeStore {
    /// Open a hold'em table and sit down at it.
    #[allow(clippy::too_many_arguments)]
    pub fn holdem_open(
        &mut self,
        node: &str,
        steam: &str,
        small_blind: i64,
        buy_in_tokens: i64,
        seats: i64,
        request_id: &str,
        now: i64,
    ) -> Result<Value> {
        let body = digest(&[
            "holdem-open",
            node,
            steam,
            &small_blind.to_string(),
            &buy_in_tokens.to_string(),
            &seats.to_string(),
        ]);
        let tx = self
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        if let Some(response) = replayed(&tx, request_id, "holdem-open", &body)? {
            return Ok(response);
        }
        let (settings, row) = require_available(&tx, "holdem", node)?;
        if !(1..=1000).contains(&small_blind) {
            return Err(ArcadeError::Invalid("blinds"));
        }
        if !(2..=crate::arcade_holdem::MAX_SEATS as i64).contains(&seats) {
            return Err(ArcadeError::Invalid("seats"));
        }
        let big = small_blind * 2;
        if buy_in_tokens < (big * MIN_BUY_IN_BB).max(row.min_bet)
            || buy_in_tokens > (big * MAX_BUY_IN_BB).min(row.max_bet)
        {
            return Err(ArcadeError::Refused("buy-in-range"));
        }
        if seated_at(&tx, steam)?.is_some() {
            return Err(ArcadeError::Busy("already-seated"));
        }
        check_limits(&tx, &settings, steam, buy_in_tokens, now)?;
        let table = format!("ht-{}", random_id()?);
        let mut record = Record {
            table: Table::new(
                small_blind,
                big,
                settings.holdem_rake_percent,
                settings.holdem_rake_cap,
                seats as usize,
            ),
            leaving: Vec::new(),
            hand_round: None,
            hand_day: None,
            hand_commit: None,
            last_round: None,
            last_commit: None,
            last_seed: None,
            nodes: vec![(steam.to_string(), node.to_string())],
            decision: None,
            decision_deadline: 0,
        };
        tx.execute(
            "INSERT INTO arcade_tables (table_id, game, node, state, data, deadline_unix_ms, created_unix_ms, updated_unix_ms)
             VALUES (?1, 'holdem', ?2, 'open', '{}', ?3, ?3, ?3)",
            params![table, node, now],
        )?;
        let chips = buy_in(&tx, &table, steam, node, buy_in_tokens, request_id, now)?;
        record.table.seats[0] = Some(Seat::new(steam, chips));
        save(&tx, &table, &mut record, row.turn_seconds, now)?;
        let response = json!({"schema": crate::arcade::SCHEMA, "game": "holdem", "seat": 0, "view": view(&record, &table, Some(steam), "open", &settings, &tx, now)?, "replay": false});
        remember(&tx, request_id, "holdem-open", &body, &response, now)?;
        tx.commit()?;
        Ok(response)
    }

    /// Sit down at an open table (the first free seat).
    pub fn holdem_join(
        &mut self,
        node: &str,
        steam: &str,
        table: &str,
        buy_in_tokens: i64,
        request_id: &str,
        now: i64,
    ) -> Result<Value> {
        let body = digest(&[
            "holdem-join",
            node,
            steam,
            table,
            &buy_in_tokens.to_string(),
        ]);
        let tx = self
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        if let Some(response) = replayed(&tx, request_id, "holdem-join", &body)? {
            return Ok(response);
        }
        let (settings, row) = require_available(&tx, "holdem", node)?;
        let (mut record, state, _) = load(&tx, table)?;
        if state != "open" {
            return Err(ArcadeError::Refused("table-closed"));
        }
        let big = record.table.big_blind;
        if buy_in_tokens < (big * MIN_BUY_IN_BB).max(row.min_bet)
            || buy_in_tokens > (big * MAX_BUY_IN_BB).min(row.max_bet)
        {
            return Err(ArcadeError::Refused("buy-in-range"));
        }
        if seated_at(&tx, steam)?.is_some() {
            return Err(ArcadeError::Busy("already-seated"));
        }
        let index = record
            .table
            .seats
            .iter()
            .position(Option::is_none)
            .ok_or(ArcadeError::Refused("table-full"))?;
        check_limits(&tx, &settings, steam, buy_in_tokens, now)?;
        let chips = buy_in(&tx, table, steam, node, buy_in_tokens, request_id, now)?;
        record.table.seats[index] = Some(Seat::new(steam, chips));
        record.nodes.push((steam.to_string(), node.to_string()));
        start_hand(&tx, table, &mut record, now)?;
        save(&tx, table, &mut record, row.turn_seconds, now)?;
        let response = json!({"schema": crate::arcade::SCHEMA, "game": "holdem", "seat": index, "view": view(&record, table, Some(steam), "open", &settings, &tx, now)?, "replay": false});
        remember(&tx, request_id, "holdem-join", &body, &response, now)?;
        tx.commit()?;
        Ok(response)
    }

    /// Fold, check, call, raise to, or all-in, on the player's turn (or
    /// `back` to sit in again after being sat out).
    pub fn holdem_act(
        &mut self,
        node: &str,
        steam: &str,
        action: &str,
        request_id: &str,
        now: i64,
    ) -> Result<Value> {
        self.holdem_act_at(node, steam, action, None, request_id, now)
    }

    /// [`Self::holdem_act`] for the decision the player saw: `at` is the
    /// hand number and street (L9-15 #7). A move for another hand or street
    /// is refused (`stale-action`), so a late retry can't land on a later decision.
    pub fn holdem_act_at(
        &mut self,
        node: &str,
        steam: &str,
        action: &str,
        at: Option<(u64, String)>,
        request_id: &str,
        now: i64,
    ) -> Result<Value> {
        let at_text = at
            .as_ref()
            .map(|(hand, street)| format!("{hand}:{street}"))
            .unwrap_or_default();
        let body = digest(&["holdem-act", node, steam, action, &at_text]);
        let tx = self
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        if let Some(response) = replayed(&tx, request_id, "holdem-act", &body)? {
            return Ok(response);
        }
        // L9-15 #3: only while the game is open here, and from the seat's own node.
        let (settings, row) = require_available(&tx, "holdem", node)?;
        let table = seated_at(&tx, steam)?.ok_or(ArcadeError::NotFound("not-seated"))?;
        let (mut record, _, _) =
            load(&tx, &table).map_err(|_| ArcadeError::NotFound("not-seated"))?;
        check_node(&record.nodes, steam, node)?;
        if action == "back" {
            // L9-15 #5: sit back in after being sat out (from the next hand).
            let index = record
                .table
                .seat_of(steam)
                .ok_or(ArcadeError::NotFound("not-seated"))?;
            if record.leaving.iter().any(|known| known == steam) {
                return Err(ArcadeError::Refused("leaving"));
            }
            if let Some(seat) = record.table.seats[index].as_mut() {
                seat.sitting_out = false;
                seat.missed = 0;
            }
            start_hand(&tx, &table, &mut record, now)?;
        } else {
            let action = Action::parse(action).ok_or(ArcadeError::Invalid("action"))?;
            if let Some((hand, street)) = &at {
                let current = record
                    .table
                    .hand
                    .as_ref()
                    .map(|current| (current.number, current.street.name()));
                if current != Some((*hand, street.as_str())) {
                    return Err(ArcadeError::Refused("stale-action"));
                }
            }
            record
                .table
                .act(steam, action)
                .map_err(ArcadeError::Refused)?;
            after_hand(&tx, &table, &mut record, now)?;
        }
        save(&tx, &table, &mut record, row.turn_seconds, now)?;
        let state = if record.table.seats.iter().any(Option::is_some) {
            "open"
        } else {
            "closed"
        };
        let response = json!({"schema": crate::arcade::SCHEMA, "game": "holdem", "view": view(&record, &table, Some(steam), state, &settings, &tx, now)?, "replay": false});
        remember(&tx, request_id, "holdem-act", &body, &response, now)?;
        tx.commit()?;
        Ok(response)
    }

    /// Leave the table: at once between hands; during a hand, fold at the
    /// player's turn and go when it ends.
    pub fn holdem_leave(
        &mut self,
        node: &str,
        steam: &str,
        request_id: &str,
        now: i64,
    ) -> Result<Value> {
        let body = digest(&["holdem-leave", node, steam]);
        let tx = self
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        if let Some(response) = replayed(&tx, request_id, "holdem-leave", &body)? {
            return Ok(response);
        }
        // Leaving needs no open game (closing hold'em must not trap stacks),
        // but it must come from the seat's own node (L9-15 #3).
        let settings = load_settings(&tx)?;
        let row = crate::arcade_games::game_row(&tx, "holdem")?;
        let table = seated_at(&tx, steam)?.ok_or(ArcadeError::NotFound("not-seated"))?;
        let (mut record, _, _) =
            load(&tx, &table).map_err(|_| ArcadeError::NotFound("not-seated"))?;
        leave_node(&record.nodes, steam, node)?;
        let index = record
            .table
            .seat_of(steam)
            .ok_or_else(|| ArcadeError::Corrupt(format!("seat index {steam}")))?;
        // L9-15 #1: a seat dealt into the hand (folded or not) stays until the
        // hand ends, so its chips stay in the hand's pots; it goes in after_hand.
        let in_hand = record.table.hand.is_some()
            && record.table.seats[index]
                .as_ref()
                .is_some_and(|seat| seat.in_hand);
        let mut returned = None;
        if in_hand {
            if !record.leaving.iter().any(|known| known == steam) {
                record.leaving.push(steam.to_string());
            }
            if let Some(seat) = record.table.seats[index].as_mut() {
                seat.sitting_out = true;
            }
            // L9-15 #4: folds at once if it is their turn, else when it comes.
            after_hand(&tx, &table, &mut record, now)?;
        } else {
            returned = Some(cash_out(&tx, &table, &mut record, index, now)?);
        }
        save(&tx, &table, &mut record, row.turn_seconds, now)?;
        let response = json!({
            "schema": crate::arcade::SCHEMA,
            "game": "holdem",
            "table": table,
            "returned": returned,
            "leavingAfterHand": returned.is_none(),
            "wallet": wallet_json(&tx, steam, &settings, now)?,
            "replay": false,
        });
        remember(&tx, request_id, "holdem-leave", &body, &response, now)?;
        tx.commit()?;
        Ok(response)
    }

    /// The table the player sits at, as they may see it (or `table` as a spectator).
    pub fn holdem_view(&self, steam: &str, table: Option<&str>, now: i64) -> Result<Option<Value>> {
        self.holdem_view_from(None, steam, table, now)
    }

    /// [`Self::holdem_view`] asked by `node` (the route): a seat's own cards
    /// are shown only to the node it sat down from (L9-15 #3); any other node
    /// sees the table as a spectator does.
    pub fn holdem_view_from(
        &self,
        node: Option<&str>,
        steam: &str,
        table: Option<&str>,
        now: i64,
    ) -> Result<Option<Value>> {
        let settings = load_settings(&self.connection)?;
        let id = match table {
            Some(table) => table.to_string(),
            None => match seated_at(&self.connection, steam)? {
                Some(table) => table,
                None => return Ok(None),
            },
        };
        let (record, state, _) = load(&self.connection, &id)?;
        let seated = record.table.seat_of(steam).is_some()
            && node.is_none_or(|node| check_node(&record.nodes, steam, node).is_ok());
        Ok(Some(view(
            &record,
            &id,
            seated.then_some(steam),
            &state,
            &settings,
            &self.connection,
            now,
        )?))
    }

    /// Open hold'em tables, for a player looking for a seat.
    pub fn holdem_tables(&self) -> Result<Vec<Value>> {
        let mut statement = self.connection.prepare(
            "SELECT table_id, data FROM arcade_tables WHERE game = 'holdem' AND state = 'open' ORDER BY created_unix_ms DESC LIMIT 50",
        )?;
        let rows = statement
            .query_map([], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
            })?
            .collect::<std::result::Result<Vec<_>, _>>()?;
        let mut tables = Vec::new();
        for (id, data) in rows {
            let Ok(record) = serde_json::from_str::<Record>(&data) else {
                continue;
            };
            let taken = record
                .table
                .seats
                .iter()
                .filter(|seat| seat.is_some())
                .count();
            tables.push(json!({
                "table": id,
                "smallBlind": record.table.small_blind,
                "bigBlind": record.table.big_blind,
                "seats": record.table.seats.len(),
                "taken": taken,
                "minBuyIn": record.table.big_blind * MIN_BUY_IN_BB,
                "maxBuyIn": record.table.big_blind * MAX_BUY_IN_BB,
            }));
        }
        Ok(tables)
    }

    /// Pairs of players whose chips flowed one way over the last `days` days
    /// by at least `min_tokens` (the owner's collusion view, §6).
    pub fn holdem_flows(&self, days: i64, min_tokens: i64, now: i64) -> Result<Vec<Value>> {
        let since = seed_day(now) - days.clamp(1, 90) + 1;
        let mut statement = self.connection.prepare(
            "SELECT a.from_steam, a.to_steam, sum(a.tokens), sum(a.hands),
                    coalesce((SELECT sum(b.tokens) FROM arcade_flows AS b WHERE b.from_steam = a.to_steam AND b.to_steam = a.from_steam AND b.day >= ?1), 0)
             FROM arcade_flows AS a WHERE a.day >= ?1 GROUP BY a.from_steam, a.to_steam",
        )?;
        let rows = statement
            .query_map([since], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, i64>(2)?,
                    row.get::<_, i64>(3)?,
                    row.get::<_, i64>(4)?,
                ))
            })?
            .collect::<std::result::Result<Vec<_>, _>>()?;
        let mut flagged: Vec<Value> = rows
            .into_iter()
            .filter(|(_, _, out, _, back)| out - back >= min_tokens.max(1))
            .map(|(from, to, out, hands, back)| json!({"from": from, "to": to, "net": out - back, "tokens": out, "back": back, "hands": hands}))
            .collect();
        flagged.sort_by(|a, b| b["net"].as_i64().cmp(&a["net"].as_i64()));
        Ok(flagged)
    }

    /// The table's account against its stacks and pot (tests: the invariant).
    pub fn holdem_escrow(&self, table: &str) -> Result<(Chips, Chips)> {
        let (record, _, _) = load(&self.connection, table)?;
        let account = escrow(table);
        Ok((
            record.table.chips(),
            Chips {
                bonus: balance(&self.connection, &account, "bonus")?,
                cashable: balance(&self.connection, &account, "cashable")?,
            },
        ))
    }
}

// ---- 10,000 dice pot tables (A4) ------------------------------------------------------

/// A dice pot table as stored.
#[derive(Clone, Debug, Serialize, Deserialize)]
struct PotRecord {
    entry: i64,
    seats: usize,
    rake_percent: i64,
    rake_cap: i64,
    /// (steam, their entry split) in seat order.
    players: Vec<(String, Chips)>,
    /// Once full: the game's seed day and its actions.
    started: Option<PotGame>,
    result: Option<Value>,
    /// L9-15 #9: the node each player sat down from (steam, node).
    #[serde(default)]
    nodes: Vec<(String, String)>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct PotGame {
    day: i64,
    commit: String,
    actions: Vec<String>,
}

fn pot_load(connection: &Connection, table: &str) -> Result<(PotRecord, String)> {
    let found: Option<(String, String)> = connection
        .query_row(
            "SELECT data, state FROM arcade_tables WHERE table_id = ?1 AND game = 'dice_table'",
            [table],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()?;
    let (data, state) = found.ok_or(ArcadeError::NotFound("no-table"))?;
    let record =
        serde_json::from_str(&data).map_err(|_| ArcadeError::Corrupt(format!("table {table}")))?;
    Ok((record, state))
}

fn pot_save(
    tx: &Transaction<'_>,
    table: &str,
    record: &PotRecord,
    deadline: i64,
    now: i64,
) -> Result<()> {
    let open = record.result.is_none();
    let data =
        serde_json::to_string(record).map_err(|error| ArcadeError::Corrupt(error.to_string()))?;
    let day = if open {
        record.started.as_ref().map(|game| game.day)
    } else {
        None
    };
    // L9-15 #11: no clock (and no rewrite by the sweeper) until the game starts.
    let deadline = if record.started.is_some() {
        deadline
    } else {
        i64::MAX
    };
    tx.execute(
        "UPDATE arcade_tables SET data = ?2, state = ?3, hand_seed_day = ?4, deadline_unix_ms = ?5, updated_unix_ms = ?6 WHERE table_id = ?1",
        params![table, data, if open { "open" } else { "closed" }, day, deadline, now],
    )?;
    Ok(())
}

fn pot_game(
    tx: &Connection,
    table: &str,
    record: &PotRecord,
) -> Result<Option<(crate::arcade_dice::DicePot, [u8; 32])>> {
    let Some(started) = &record.started else {
        return Ok(None);
    };
    let seed = crate::arcade_games::seed_of_read(tx, started.day, &format!("{table}-game"), table)?;
    let steams: Vec<String> = record
        .players
        .iter()
        .map(|(steam, _)| steam.clone())
        .collect();
    let game = crate::arcade_dice::DicePot::replay(&seed, &steams, &started.actions)
        .ok_or_else(|| ArcadeError::Corrupt(format!("dice table {table}")))?;
    Ok(Some((game, seed)))
}

/// Move `chips` from the table to a player (`table.cashout`: it counts back
/// against their loss today).
fn pay_out(tx: &Transaction<'_>, table: &str, steam: &str, chips: Chips, now: i64) -> Result<()> {
    let account = player(steam);
    let from = escrow(table);
    post(
        tx,
        &TxMeta {
            kind: "table.cashout",
            steam: Some(steam),
            node: None,
            order_seq: None,
            request_id: None,
            actor: "system",
            reason: &format!("10,000 dice table {table}"),
        },
        &[
            (&from, "bonus", -chips.bonus),
            (&account, "bonus", chips.bonus),
            (&from, "cashable", -chips.cashable),
            (&account, "cashable", chips.cashable),
        ],
        now,
    )?;
    Ok(())
}

/// The game is over: the rake to the house, the rest to the winners (a tie
/// shares, odd tokens to the earliest seats), seats freed, table closed.
fn pot_settle(
    tx: &Transaction<'_>,
    table: &str,
    record: &mut PotRecord,
    game: &crate::arcade_dice::DicePot,
    seed: &[u8; 32],
    now: i64,
) -> Result<()> {
    let mut pot = Chips::default();
    for (_, chips) in &record.players {
        pot.add(*chips);
    }
    let total = pot.total();
    let rake_total = (total * record.rake_percent / 100)
        .min(record.rake_cap)
        .max(0);
    let rake = pot.take(rake_total);
    if rake.total() > 0 {
        post(
            tx,
            &TxMeta {
                kind: "table.rake",
                steam: None,
                node: None,
                order_seq: None,
                request_id: None,
                actor: "system",
                reason: &format!("10,000 dice table {table}"),
            },
            &[
                (&escrow(table), "bonus", -rake.bonus),
                (MINT, "bonus", rake.bonus),
                (&escrow(table), "cashable", -rake.cashable),
                (MINT, "cashable", rake.cashable),
            ],
            now,
        )?;
    }
    let winners = &game.winners;
    let share = pot.total() / winners.len().max(1) as i64;
    let odd = pot.total() % winners.len().max(1) as i64;
    let mut paid = Vec::new();
    for (position, seat) in winners.iter().enumerate() {
        let amount = share + i64::from((position as i64) < odd);
        let chips = if position + 1 == winners.len() {
            std::mem::take(&mut pot)
        } else {
            pot.take(amount)
        };
        let steam = record.players[*seat].0.clone();
        pay_out(tx, table, &steam, chips, now)?;
        crate::arcade::notice(
            tx,
            &steam,
            &format!(
                "10,000 dice table {table}: you won {} tokens.",
                chips.total()
            ),
            now,
        )?;
        paid.push(json!({"seat": seat, "steam": steam, "tokens": chips.total()}));
    }
    // L9-15 #8: who lost to whom (forfeits included), for the owner's flow view.
    let mut net: Vec<(String, i64)> = record
        .players
        .iter()
        .map(|(steam, chips)| (steam.clone(), -chips.total()))
        .collect();
    for payment in &paid {
        if let Some(entry) = net.iter_mut().find(|(steam, _)| *steam == payment["steam"]) {
            entry.1 += payment["tokens"].as_i64().unwrap_or(0);
        }
    }
    record_flows(tx, &net, now)?;
    for (steam, _) in &record.players {
        tx.execute(
            "DELETE FROM arcade_table_seats WHERE steam = ?1 AND table_id = ?2",
            params![steam, table],
        )?;
    }
    record.result =
        Some(json!({"paid": paid, "rake": rake.total(), "seed": arcade_rng::hex(seed)}));
    Ok(())
}

/// The turn clock on dice pot tables (the sweeper): the house plays the
/// current turn. Returns how many turns it played.
pub(crate) fn sweep_pots(tx: &Transaction<'_>, now: i64) -> Result<usize> {
    let due: Vec<String> = {
        let mut statement = tx.prepare(
            "SELECT table_id FROM arcade_tables WHERE game = 'dice_table' AND state = 'open' AND deadline_unix_ms < ?1",
        )?;
        statement
            .query_map([now], |row| row.get(0))?
            .collect::<std::result::Result<_, _>>()?
    };
    let mut played = 0;
    for table in due {
        let done = crate::arcade_games::sweep_item(tx, &table, || -> Result<bool> {
            let (mut record, _) = pot_load(tx, &table)?;
            let turn = crate::arcade_games::game_row(tx, "dice_table")?.turn_seconds;
            let Some((mut game, seed)) = pot_game(tx, &table, &record)? else {
                // Not full yet: nothing to time.
                pot_save(tx, &table, &record, now + turn * 1000, now)?;
                return Ok(false);
            };
            game.auto_turn().map_err(ArcadeError::Refused)?;
            if let Some(started) = record.started.as_mut() {
                started.actions = game.actions.clone();
            }
            if game.over {
                pot_settle(tx, &table, &mut record, &game, &seed, now)?;
            }
            pot_save(tx, &table, &record, now + turn * 1000, now)?;
            Ok(true)
        })?;
        if done == Some(true) {
            played += 1;
        }
    }
    Ok(played)
}

impl ArcadeStore {
    /// Open a 10,000 dice pot table for `seats` players and sit down.
    pub fn dice_table_open(
        &mut self,
        node: &str,
        steam: &str,
        entry: i64,
        seats: i64,
        request_id: &str,
        now: i64,
    ) -> Result<Value> {
        let body = digest(&[
            "dice-table-open",
            node,
            steam,
            &entry.to_string(),
            &seats.to_string(),
        ]);
        let tx = self
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        if let Some(response) = replayed(&tx, request_id, "dice-table-open", &body)? {
            return Ok(response);
        }
        let (settings, row) = require_available(&tx, "dice_table", node)?;
        if !(2..=6).contains(&seats) {
            return Err(ArcadeError::Invalid("seats"));
        }
        if !(row.min_bet..=row.max_bet).contains(&entry) {
            return Err(ArcadeError::Refused("bet-range"));
        }
        if seated_at(&tx, steam)?.is_some() {
            return Err(ArcadeError::Busy("already-seated"));
        }
        check_limits(&tx, &settings, steam, entry, now)?;
        let table = format!("dt-{}", random_id()?);
        tx.execute(
            "INSERT INTO arcade_tables (table_id, game, node, state, data, deadline_unix_ms, created_unix_ms, updated_unix_ms)
             VALUES (?1, 'dice_table', ?2, 'open', '{}', ?3, ?3, ?3)",
            params![table, node, now],
        )?;
        let chips = buy_in(&tx, &table, steam, node, entry, request_id, now)?;
        let record = PotRecord {
            entry,
            seats: seats as usize,
            rake_percent: settings.holdem_rake_percent,
            rake_cap: settings.holdem_rake_cap,
            players: vec![(steam.to_string(), chips)],
            started: None,
            result: None,
            nodes: vec![(steam.to_string(), node.to_string())],
        };
        pot_save(&tx, &table, &record, now + row.turn_seconds * 1000, now)?;
        let response = json!({"schema": crate::arcade::SCHEMA, "game": "dice_table", "view": pot_view(&record, &table, None)?, "replay": false});
        remember(&tx, request_id, "dice-table-open", &body, &response, now)?;
        tx.commit()?;
        Ok(response)
    }

    /// Sit down at a dice pot table; the game starts when it is full.
    pub fn dice_table_join(
        &mut self,
        node: &str,
        steam: &str,
        table: &str,
        request_id: &str,
        now: i64,
    ) -> Result<Value> {
        let body = digest(&["dice-table-join", node, steam, table]);
        let tx = self
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        if let Some(response) = replayed(&tx, request_id, "dice-table-join", &body)? {
            return Ok(response);
        }
        let (settings, row) = require_available(&tx, "dice_table", node)?;
        let (mut record, state) = pot_load(&tx, table)?;
        if state != "open" || record.started.is_some() {
            return Err(ArcadeError::Refused("table-closed"));
        }
        if record.players.len() >= record.seats {
            return Err(ArcadeError::Refused("table-full"));
        }
        if seated_at(&tx, steam)?.is_some() {
            return Err(ArcadeError::Busy("already-seated"));
        }
        check_limits(&tx, &settings, steam, record.entry, now)?;
        let chips = buy_in(&tx, table, steam, node, record.entry, request_id, now)?;
        record.players.push((steam.to_string(), chips));
        record.nodes.push((steam.to_string(), node.to_string()));
        if record.players.len() == record.seats {
            let day = seed_day(now);
            if revealed(&tx, day)? {
                return Err(ArcadeError::Refused("clock-behind"));
            }
            let seed = seed_of(&tx, day, &format!("{table}-game"), table)?;
            record.started = Some(PotGame {
                day,
                commit: arcade_rng::commit(&seed),
                actions: Vec::new(),
            });
        }
        pot_save(&tx, table, &record, now + row.turn_seconds * 1000, now)?;
        let game = pot_game(&tx, table, &record)?;
        let response = json!({"schema": crate::arcade::SCHEMA, "game": "dice_table", "view": pot_view(&record, table, game.as_ref().map(|(game, _)| game))?, "replay": false});
        remember(&tx, request_id, "dice-table-join", &body, &response, now)?;
        tx.commit()?;
        Ok(response)
    }

    /// Roll on (setting dice aside) or bank, on the player's turn.
    pub fn dice_table_act(
        &mut self,
        node: &str,
        steam: &str,
        action: &str,
        request_id: &str,
        now: i64,
    ) -> Result<Value> {
        let body = digest(&["dice-table-act", node, steam, action]);
        let tx = self
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        if let Some(response) = replayed(&tx, request_id, "dice-table-act", &body)? {
            return Ok(response);
        }
        let action =
            crate::arcade_dice::DiceAction::parse(action).ok_or(ArcadeError::Invalid("action"))?;
        let (_, row) = require_available(&tx, "dice_table", node)?;
        let table = seated_at(&tx, steam)?.ok_or(ArcadeError::NotFound("not-seated"))?;
        let (mut record, _) =
            pot_load(&tx, &table).map_err(|_| ArcadeError::NotFound("not-seated"))?;
        check_node(&record.nodes, steam, node)?;
        let (mut game, seed) =
            pot_game(&tx, &table, &record)?.ok_or(ArcadeError::Refused("not-started"))?;
        let seat = record
            .players
            .iter()
            .position(|(known, _)| known == steam)
            .ok_or(ArcadeError::NotFound("not-seated"))?;
        game.act(seat, action).map_err(ArcadeError::Refused)?;
        if let Some(started) = record.started.as_mut() {
            started.actions = game.actions.clone();
        }
        if game.over {
            pot_settle(&tx, &table, &mut record, &game, &seed, now)?;
        }
        pot_save(&tx, &table, &record, now + row.turn_seconds * 1000, now)?;
        let response = json!({"schema": crate::arcade::SCHEMA, "game": "dice_table", "view": pot_view(&record, &table, Some(&game))?, "replay": false});
        remember(&tx, request_id, "dice-table-act", &body, &response, now)?;
        tx.commit()?;
        Ok(response)
    }

    /// Leave: before the start the entry comes back; after it, it is forfeit.
    pub fn dice_table_leave(
        &mut self,
        node: &str,
        steam: &str,
        request_id: &str,
        now: i64,
    ) -> Result<Value> {
        let body = digest(&["dice-table-leave", node, steam]);
        let tx = self
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        if let Some(response) = replayed(&tx, request_id, "dice-table-leave", &body)? {
            return Ok(response);
        }
        let row = crate::arcade_games::game_row(&tx, "dice_table")?;
        let table = seated_at(&tx, steam)?.ok_or(ArcadeError::NotFound("not-seated"))?;
        let (mut record, _) =
            pot_load(&tx, &table).map_err(|_| ArcadeError::NotFound("not-seated"))?;
        // L9-15 #9: only the node the player sat down from.
        leave_node(&record.nodes, steam, node)?;
        let seat = record
            .players
            .iter()
            .position(|(known, _)| known == steam)
            .ok_or(ArcadeError::NotFound("not-seated"))?;
        let mut refunded = None;
        match pot_game(&tx, &table, &record)? {
            None => {
                let (_, chips) = record.players.remove(seat);
                record.nodes.retain(|(known, _)| known != steam);
                pay_out(&tx, &table, steam, chips, now)?;
                tx.execute("DELETE FROM arcade_table_seats WHERE steam = ?1", [steam])?;
                refunded = Some(chips.total());
                if record.players.is_empty() {
                    record.result = Some(json!({"paid": [], "rake": 0, "emptied": true}));
                }
            }
            Some((mut game, seed)) => {
                game.leave(seat).map_err(ArcadeError::Refused)?;
                tx.execute("DELETE FROM arcade_table_seats WHERE steam = ?1", [steam])?;
                if let Some(started) = record.started.as_mut() {
                    started.actions = game.actions.clone();
                }
                if game.over {
                    pot_settle(&tx, &table, &mut record, &game, &seed, now)?;
                }
            }
        }
        pot_save(&tx, &table, &record, now + row.turn_seconds * 1000, now)?;
        let response = json!({"schema": crate::arcade::SCHEMA, "game": "dice_table", "table": table, "refunded": refunded, "replay": false});
        remember(&tx, request_id, "dice-table-leave", &body, &response, now)?;
        tx.commit()?;
        Ok(response)
    }

    /// The dice pot table the player sits at (or `table`).
    pub fn dice_table_view(&self, steam: &str, table: Option<&str>) -> Result<Option<Value>> {
        let id = match table {
            Some(table) => table.to_string(),
            None => match seated_at(&self.connection, steam)? {
                Some(table) => table,
                None => return Ok(None),
            },
        };
        let (record, _) = pot_load(&self.connection, &id)?;
        let game = pot_game(&self.connection, &id, &record)?;
        Ok(Some(pot_view(
            &record,
            &id,
            game.as_ref().map(|(game, _)| game),
        )?))
    }

    /// Open dice pot tables with a free seat.
    pub fn dice_tables(&self) -> Result<Vec<Value>> {
        let mut statement = self.connection.prepare(
            "SELECT table_id, data FROM arcade_tables WHERE game = 'dice_table' AND state = 'open' ORDER BY created_unix_ms DESC LIMIT 50",
        )?;
        let rows = statement
            .query_map([], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
            })?
            .collect::<std::result::Result<Vec<_>, _>>()?;
        Ok(rows
            .into_iter()
            .filter_map(|(id, data)| serde_json::from_str::<PotRecord>(&data).ok().map(|record| (id, record)))
            .filter(|(_, record)| record.started.is_none())
            .map(|(id, record)| json!({"table": id, "entry": record.entry, "seats": record.seats, "taken": record.players.len()}))
            .collect())
    }

    /// The table's account against its entries (tests: the invariant).
    pub fn dice_table_escrow(&self, table: &str) -> Result<(Chips, Chips)> {
        let (record, _) = pot_load(&self.connection, table)?;
        let mut entries = Chips::default();
        if record.result.is_none() {
            for (_, chips) in &record.players {
                entries.add(*chips);
            }
        }
        let account = escrow(table);
        Ok((
            entries,
            Chips {
                bonus: balance(&self.connection, &account, "bonus")?,
                cashable: balance(&self.connection, &account, "cashable")?,
            },
        ))
    }
}

fn pot_view(
    record: &PotRecord,
    table: &str,
    game: Option<&crate::arcade_dice::DicePot>,
) -> Result<Value> {
    Ok(json!({
        "table": table,
        "entry": record.entry,
        "seats": record.seats,
        "pot": record.players.iter().map(|(_, chips)| chips.total()).sum::<i64>(),
        "players": record.players.iter().map(|(steam, _)| steam).collect::<Vec<_>>(),
        "commit": record.started.as_ref().map(|game| game.commit.clone()),
        "game": game.map(crate::arcade_dice::DicePot::view),
        "result": record.result,
    }))
}

// ---- Klang Roulette's shared wheel (A4) -----------------------------------------------

/// Players at one wheel at most.
pub const WHEEL_SEATS: usize = 8;

/// A shared roulette wheel as stored. Each player's bets on a spin are an
/// ordinary roulette round (`arcade_rounds`, game `roulette`): staked when
/// placed, settled together on the spin's one pocket.
#[derive(Clone, Debug, Serialize, Deserialize)]
struct WheelRecord {
    seats: Vec<String>,
    /// The spin being bet on (from 1).
    spin: u64,
    /// The betting window: open once the first bet of the spin is placed.
    window: Option<WheelWindow>,
    /// The last spin: its pocket, seed and what each player got back.
    last: Option<Value>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct WheelWindow {
    day: i64,
    commit: String,
    closes_unix_ms: i64,
    /// (steam, round) for each player who bet this spin.
    bets: Vec<(String, String)>,
    /// Bettors who asked to spin now.
    ready: Vec<String>,
}

fn wheel_load(connection: &Connection, wheel: &str) -> Result<(WheelRecord, String)> {
    let found: Option<(String, String)> = connection
        .query_row(
            "SELECT data, state FROM arcade_tables WHERE table_id = ?1 AND game = 'roulette_wheel'",
            [wheel],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()?;
    let (data, state) = found.ok_or(ArcadeError::NotFound("no-table"))?;
    let record =
        serde_json::from_str(&data).map_err(|_| ArcadeError::Corrupt(format!("wheel {wheel}")))?;
    Ok((record, state))
}

fn wheel_save(tx: &Transaction<'_>, wheel: &str, record: &WheelRecord, now: i64) -> Result<()> {
    let open = !record.seats.is_empty() || record.window.is_some();
    let data =
        serde_json::to_string(record).map_err(|error| ArcadeError::Corrupt(error.to_string()))?;
    let deadline = record
        .window
        .as_ref()
        .map_or(i64::MAX, |window| window.closes_unix_ms);
    tx.execute(
        "UPDATE arcade_tables SET data = ?2, state = ?3, hand_seed_day = ?4, deadline_unix_ms = ?5, updated_unix_ms = ?6 WHERE table_id = ?1",
        params![wheel, data, if open { "open" } else { "closed" }, record.window.as_ref().map(|window| window.day), deadline, now],
    )?;
    Ok(())
}

/// Spin the wheel: one pocket from the spin's seed, every bet settled on it.
fn wheel_spin(tx: &Transaction<'_>, wheel: &str, record: &mut WheelRecord, now: i64) -> Result<()> {
    let Some(window) = record.window.take() else {
        return Ok(());
    };
    let seed = seed_of(tx, window.day, &format!("{wheel}-{}", record.spin), wheel)?;
    let pocket = crate::arcade_casino::roulette_pocket(&seed);
    let mut paid = Vec::new();
    for (steam, round) in &window.bets {
        let (bonus, cashable, data): (i64, i64, String) = tx.query_row(
            "SELECT stake_bonus, stake_cashable, data FROM arcade_rounds WHERE round = ?1 AND state = 'open'",
            [round],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )?;
        let mut data: Value = serde_json::from_str(&data)
            .map_err(|_| ArcadeError::Corrupt(format!("round {round}")))?;
        let bets: Vec<(crate::arcade_casino::RouletteBet, i64)> = data["bets"]
            .as_array()
            .cloned()
            .unwrap_or_default()
            .iter()
            .filter_map(|bet| {
                Some((
                    crate::arcade_casino::RouletteBet::parse(bet["bet"].as_str()?)?,
                    bet["tokens"].as_i64()?,
                ))
            })
            .collect();
        let payout = crate::arcade_casino::roulette_payout_checked(&bets, pocket)
            .ok_or_else(|| ArcadeError::Corrupt(format!("round {round} payout")))?;
        data["pocket"] = json!(pocket);
        crate::arcade_casino::settle(
            tx,
            round,
            steam,
            (bonus, cashable),
            payout,
            &data,
            &seed,
            now,
        )?;
        crate::arcade::notice(
            tx,
            steam,
            &format!(
                "Klang Roulette wheel {wheel}: {pocket} {}. {payout} of {} tokens back.",
                crate::arcade_casino::pocket_colour(pocket),
                bonus + cashable
            ),
            now,
        )?;
        paid.push(
            json!({"steam": steam, "round": round, "stake": bonus + cashable, "payout": payout}),
        );
    }
    record.last = Some(json!({
        "spin": record.spin,
        "pocket": pocket,
        "colour": crate::arcade_casino::pocket_colour(pocket),
        "commit": window.commit,
        "seed": arcade_rng::hex(&seed),
        "paid": paid,
    }));
    record.spin += 1;
    Ok(())
}

fn wheel_view(record: &WheelRecord, wheel: &str, steam: Option<&str>) -> Value {
    let mine = steam.and_then(|steam| {
        record.window.as_ref().and_then(|window| {
            window
                .bets
                .iter()
                .find(|(known, _)| known == steam)
                .map(|(_, round)| round.clone())
        })
    });
    json!({
        "wheel": wheel,
        "seats": record.seats,
        "spin": record.spin,
        "window": record.window.as_ref().map(|window| json!({
            "commit": window.commit,
            "closesUnixMs": window.closes_unix_ms,
            "bettors": window.bets.iter().map(|(steam, _)| steam).collect::<Vec<_>>(),
            "ready": window.ready,
        })),
        "myRound": mine,
        "last": record.last,
    })
}

/// Wheels whose betting window has closed spin (the sweeper). Returns how many.
pub(crate) fn sweep_wheels(tx: &Transaction<'_>, now: i64) -> Result<usize> {
    let due: Vec<String> = {
        let mut statement = tx.prepare(
            "SELECT table_id FROM arcade_tables WHERE game = 'roulette_wheel' AND state = 'open' AND deadline_unix_ms < ?1",
        )?;
        statement
            .query_map([now], |row| row.get(0))?
            .collect::<std::result::Result<_, _>>()?
    };
    let mut spun = 0;
    for wheel in due {
        let done = crate::arcade_games::sweep_item(tx, &wheel, || -> Result<bool> {
            let (mut record, _) = wheel_load(tx, &wheel)?;
            wheel_spin(tx, &wheel, &mut record, now)?;
            wheel_save(tx, &wheel, &record, now)?;
            Ok(true)
        })?;
        if done == Some(true) {
            spun += 1;
        }
    }
    Ok(spun)
}

impl ArcadeStore {
    /// Open a shared Klang Roulette wheel and sit at it.
    pub fn wheel_open(
        &mut self,
        node: &str,
        steam: &str,
        request_id: &str,
        now: i64,
    ) -> Result<Value> {
        let body = digest(&["wheel-open", node, steam]);
        let tx = self
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        if let Some(response) = replayed(&tx, request_id, "wheel-open", &body)? {
            return Ok(response);
        }
        require_available(&tx, "roulette", node)?;
        if seated_at(&tx, steam)?.is_some() {
            return Err(ArcadeError::Busy("already-seated"));
        }
        let wheel = format!("rw-{}", random_id()?);
        tx.execute(
            "INSERT INTO arcade_tables (table_id, game, node, state, data, deadline_unix_ms, created_unix_ms, updated_unix_ms)
             VALUES (?1, 'roulette_wheel', ?2, 'open', '{}', ?3, ?4, ?4)",
            params![wheel, node, i64::MAX, now],
        )?;
        tx.execute(
            "INSERT INTO arcade_table_seats (steam, table_id) VALUES (?1, ?2)",
            params![steam, wheel],
        )?;
        let record = WheelRecord {
            seats: vec![steam.to_string()],
            spin: 1,
            window: None,
            last: None,
        };
        wheel_save(&tx, &wheel, &record, now)?;
        let response = json!({"schema": crate::arcade::SCHEMA, "game": "roulette_wheel", "view": wheel_view(&record, &wheel, Some(steam)), "replay": false});
        remember(&tx, request_id, "wheel-open", &body, &response, now)?;
        tx.commit()?;
        Ok(response)
    }

    /// Sit at an open wheel (up to 8 players).
    pub fn wheel_join(
        &mut self,
        node: &str,
        steam: &str,
        wheel: &str,
        request_id: &str,
        now: i64,
    ) -> Result<Value> {
        let body = digest(&["wheel-join", node, steam, wheel]);
        let tx = self
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        if let Some(response) = replayed(&tx, request_id, "wheel-join", &body)? {
            return Ok(response);
        }
        require_available(&tx, "roulette", node)?;
        let (mut record, state) = wheel_load(&tx, wheel)?;
        if state != "open" {
            return Err(ArcadeError::Refused("table-closed"));
        }
        if record.seats.len() >= WHEEL_SEATS {
            return Err(ArcadeError::Refused("table-full"));
        }
        if seated_at(&tx, steam)?.is_some() {
            return Err(ArcadeError::Busy("already-seated"));
        }
        tx.execute(
            "INSERT INTO arcade_table_seats (steam, table_id) VALUES (?1, ?2)",
            params![steam, wheel],
        )?;
        record.seats.push(steam.to_string());
        wheel_save(&tx, wheel, &record, now)?;
        let response = json!({"schema": crate::arcade::SCHEMA, "game": "roulette_wheel", "view": wheel_view(&record, wheel, Some(steam)), "replay": false});
        remember(&tx, request_id, "wheel-join", &body, &response, now)?;
        tx.commit()?;
        Ok(response)
    }

    /// Place this spin's bets (once a spin, up to 8, each within the table's
    /// maximum). The first bet of a spin opens the betting window.
    pub fn wheel_bet(
        &mut self,
        node: &str,
        steam: &str,
        bets: &[(String, i64)],
        request_id: &str,
        now: i64,
    ) -> Result<Value> {
        let text: Vec<String> = bets
            .iter()
            .map(|(bet, tokens)| format!("{bet}:{tokens}"))
            .collect();
        let body = digest(&["wheel-bet", node, steam, &text.join(",")]);
        let tx = self
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        if let Some(response) = replayed(&tx, request_id, "wheel-bet", &body)? {
            return Ok(response);
        }
        let (settings, row) = require_available(&tx, "roulette", node)?;
        let wheel = seated_at(&tx, steam)?.ok_or(ArcadeError::NotFound("not-seated"))?;
        let (mut record, _) =
            wheel_load(&tx, &wheel).map_err(|_| ArcadeError::NotFound("not-seated"))?;
        if bets.is_empty() || bets.len() > crate::arcade_casino::ROULETTE_MAX_BETS {
            return Err(ArcadeError::Invalid("bets"));
        }
        let mut placed = Vec::new();
        for (bet, tokens) in bets {
            let bet =
                crate::arcade_casino::RouletteBet::parse(bet).ok_or(ArcadeError::Invalid("bet"))?;
            if *tokens < 1 {
                return Err(ArcadeError::Invalid("tokens"));
            }
            // L9-14 #1, as for the single spin: each bet within the table's maximum, a checked sum.
            if *tokens > row.max_bet {
                return Err(ArcadeError::Refused("bet-range"));
            }
            placed.push((bet, *tokens));
        }
        let stake = placed
            .iter()
            .try_fold(0i64, |total, (_, tokens)| total.checked_add(*tokens))
            .filter(|stake| (row.min_bet..=row.max_bet).contains(stake))
            .ok_or(ArcadeError::Refused("bet-range"))?;
        if record.window.is_none() {
            let day = seed_day(now);
            if revealed(&tx, day)? {
                return Err(ArcadeError::Refused("clock-behind"));
            }
            let seed = seed_of(&tx, day, &format!("{wheel}-{}", record.spin), &wheel)?;
            record.window = Some(WheelWindow {
                day,
                commit: arcade_rng::commit(&seed),
                closes_unix_ms: now + row.turn_seconds * 1000,
                bets: Vec::new(),
                ready: Vec::new(),
            });
        }
        let window = record.window.as_mut().expect("just opened");
        // L9-15 #12: no bets once the window has closed (the sweeper spins it).
        if now >= window.closes_unix_ms {
            return Err(ArcadeError::Refused("betting-closed"));
        }
        if window.bets.iter().any(|(known, _)| known == steam) {
            return Err(ArcadeError::Busy("already-bet"));
        }
        if window.bets.len() >= WHEEL_SEATS {
            return Err(ArcadeError::Refused("wheel-full"));
        }
        check_limits(&tx, &settings, steam, stake, now)?;
        let (bonus, cashable) = draw_stake(&tx, steam, stake, false)?;
        let round = format!(
            "rw-{}",
            &arcade_rng::hex(&digest(&[
                "wheel-round",
                &wheel,
                &record.spin.to_string(),
                steam
            ]))[..24]
        );
        let data = json!({
            "rules": crate::arcade_casino::ROULETTE_RULES,
            "nonce": request_id,
            "wheel": wheel,
            "spin": record.spin,
            "bets": placed.iter().map(|(bet, tokens)| json!({"bet": bet.name(), "tokens": tokens})).collect::<Vec<_>>(),
        });
        tx.execute(
            "INSERT INTO arcade_rounds (round, game, steam, node, state, stake_bonus, stake_cashable, seed_day, commit_sha256, data, deadline_unix_ms, created_unix_ms, updated_unix_ms)
             VALUES (?1, 'roulette', ?2, ?3, 'open', ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?10)",
            params![round, steam, node, bonus, cashable, window.day, window.commit, data.to_string(), window.closes_unix_ms, now],
        )?;
        crate::arcade_games::stake_round(
            &tx,
            &crate::arcade_games::RoundStake {
                round: &round,
                game: "roulette",
                steam,
                node,
                request_id,
            },
            bonus,
            cashable,
            now,
        )?;
        window.bets.push((steam.to_string(), round));
        wheel_save(&tx, &wheel, &record, now)?;
        let response = json!({"schema": crate::arcade::SCHEMA, "game": "roulette_wheel", "stake": stake, "view": wheel_view(&record, &wheel, Some(steam)), "wallet": wallet_json(&tx, steam, &settings, now)?, "replay": false});
        remember(&tx, request_id, "wheel-bet", &body, &response, now)?;
        tx.commit()?;
        Ok(response)
    }

    /// A bettor is ready: once every bettor is, the wheel spins without
    /// waiting for the window to close.
    pub fn wheel_ready(
        &mut self,
        node: &str,
        steam: &str,
        request_id: &str,
        now: i64,
    ) -> Result<Value> {
        let body = digest(&["wheel-ready", node, steam]);
        let tx = self
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        if let Some(response) = replayed(&tx, request_id, "wheel-ready", &body)? {
            return Ok(response);
        }
        let settings = load_settings(&tx)?;
        let wheel = seated_at(&tx, steam)?.ok_or(ArcadeError::NotFound("not-seated"))?;
        let (mut record, _) =
            wheel_load(&tx, &wheel).map_err(|_| ArcadeError::NotFound("not-seated"))?;
        let window = record
            .window
            .as_mut()
            .ok_or(ArcadeError::Refused("no-bets"))?;
        if !window.bets.iter().any(|(known, _)| known == steam) {
            return Err(ArcadeError::Refused("no-bets"));
        }
        if !window.ready.iter().any(|known| known == steam) {
            window.ready.push(steam.to_string());
        }
        if window
            .bets
            .iter()
            .all(|(bettor, _)| window.ready.contains(bettor))
        {
            wheel_spin(&tx, &wheel, &mut record, now)?;
        }
        wheel_save(&tx, &wheel, &record, now)?;
        let response = json!({"schema": crate::arcade::SCHEMA, "game": "roulette_wheel", "view": wheel_view(&record, &wheel, Some(steam)), "wallet": wallet_json(&tx, steam, &settings, now)?, "replay": false});
        remember(&tx, request_id, "wheel-ready", &body, &response, now)?;
        tx.commit()?;
        Ok(response)
    }

    /// Leave the wheel (bets already placed still settle on the spin).
    pub fn wheel_leave(
        &mut self,
        node: &str,
        steam: &str,
        request_id: &str,
        now: i64,
    ) -> Result<Value> {
        let body = digest(&["wheel-leave", node, steam]);
        let tx = self
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        if let Some(response) = replayed(&tx, request_id, "wheel-leave", &body)? {
            return Ok(response);
        }
        let wheel = seated_at(&tx, steam)?.ok_or(ArcadeError::NotFound("not-seated"))?;
        let (mut record, _) =
            wheel_load(&tx, &wheel).map_err(|_| ArcadeError::NotFound("not-seated"))?;
        record.seats.retain(|known| known != steam);
        tx.execute("DELETE FROM arcade_table_seats WHERE steam = ?1", [steam])?;
        // L9-15 #13: a leaver who bet counts as ready, so the others need not wait the window out.
        if let Some(window) = record.window.as_mut() {
            if window.bets.iter().any(|(known, _)| known == steam)
                && !window.ready.iter().any(|known| known == steam)
            {
                window.ready.push(steam.to_string());
            }
            if window
                .bets
                .iter()
                .all(|(bettor, _)| window.ready.contains(bettor))
            {
                wheel_spin(&tx, &wheel, &mut record, now)?;
            }
        }
        wheel_save(&tx, &wheel, &record, now)?;
        let response = json!({"schema": crate::arcade::SCHEMA, "game": "roulette_wheel", "wheel": wheel, "replay": false});
        remember(&tx, request_id, "wheel-leave", &body, &response, now)?;
        tx.commit()?;
        Ok(response)
    }

    /// The wheel the player sits at (or `wheel`).
    pub fn wheel_view(&self, steam: &str, wheel: Option<&str>) -> Result<Option<Value>> {
        let id = match wheel {
            Some(wheel) => wheel.to_string(),
            None => match seated_at(&self.connection, steam)? {
                Some(table) if table.starts_with("rw-") => table,
                _ => return Ok(None),
            },
        };
        let (record, _) = wheel_load(&self.connection, &id)?;
        Ok(Some(wheel_view(&record, &id, Some(steam))))
    }

    /// Open wheels with a free seat.
    pub fn wheels(&self) -> Result<Vec<Value>> {
        let mut statement = self.connection.prepare(
            "SELECT table_id, data FROM arcade_tables WHERE game = 'roulette_wheel' AND state = 'open' ORDER BY created_unix_ms DESC LIMIT 50",
        )?;
        let rows = statement
            .query_map([], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
            })?
            .collect::<std::result::Result<Vec<_>, _>>()?;
        Ok(rows
            .into_iter()
            .filter_map(|(id, data)| serde_json::from_str::<WheelRecord>(&data).ok().map(|record| (id, record)))
            .filter(|(_, record)| record.seats.len() < WHEEL_SEATS)
            .map(|(id, record)| json!({"wheel": id, "seats": record.seats.len(), "betting": record.window.is_some()}))
            .collect())
    }
}

/// L9-15 #11: drop tables closed more than 30 days ago (their ledger entries,
/// rounds and flows stay).
pub(crate) fn sweep_closed(tx: &Transaction<'_>, now: i64) -> Result<usize> {
    Ok(tx.execute(
        "DELETE FROM arcade_tables WHERE state = 'closed' AND updated_unix_ms < ?1",
        [now - 30 * 24 * 3600 * 1000],
    )?)
}

#[cfg(test)]
mod tests {
    use super::{check_node, leave_node};

    #[test]
    fn l9_17_unbound_seats_may_only_leave() {
        let nodes = vec![("a".to_string(), "alpha".to_string())];
        assert!(check_node(&nodes, "a", "alpha").is_ok());
        assert!(check_node(&nodes, "a", "beta").is_err());
        assert!(leave_node(&nodes, "a", "beta").is_err());
        // A seat saved before L9-15 has no node: no moves or cards, but it can leave.
        assert!(check_node(&nodes, "b", "alpha").is_err());
        assert!(leave_node(&nodes, "b", "alpha").is_ok());
    }
}
