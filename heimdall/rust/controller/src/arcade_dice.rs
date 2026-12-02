//! L8 A4, part 2: 10,000 dice (heimdall/docs/ARCADE-DESIGN.md §8.1 #6), the
//! owner's DICE script on the Controller. Play tokens only.
//!
//! **The owner's rules.** Six dice. After each roll the player sets aside one
//! or more scoring dice and either rolls the rest or banks the turn:
//! - a straight 1-2-3-4-5-6 is 1,500;
//! - three of a kind is the face x 100 (three 1s are 1,000), doubled for four,
//!   x4 for five and x8 for six of a kind;
//! - each other 1 is 100 and each other 5 is 50;
//! - a set aside must score with every die in it;
//! - setting all six aside ("hot dice") rolls all six again;
//! - a roll with nothing that scores ("farkle") loses the turn's points.
//!
//! The game is won on banking 10,000. Its result is the number of turns taken
//! (a farkle or a bank ends a turn), as in the owner's script.
//!
//! **Solo, for an entry fee** (§8.1 #6): the entry pays back by the turns the
//! game took, from the owner's par table (`ten_thousand_pays`): a fast game
//! pays several times the entry, a slow one nothing. The table's return is
//! checked by simulation against the house's reference strategies before it
//! can be saved (`par_rtp`). A game is lost after 40 turns. A game left alone
//! is played out by the reference strategy at its turn clock, so walking away
//! from a bad game never refunds the entry.

use crate::arcade::{
    ArcadeError, ArcadeStore, Result, digest, load_settings, notice, remember, replayed,
    wallet_json,
};
use crate::arcade_casino::{open_round, settle};
use crate::arcade_games::{require_available, seed_of};
use crate::arcade_rng::{self, ChaCha};
use rusqlite::{OptionalExtension, Transaction, TransactionBehavior, params};
use serde_json::{Value, json};

pub const DICE_RULES: &str = "ten-thousand/1";
pub const TARGET: u32 = 10_000;
/// A game not won by then is lost.
pub const MAX_TURNS: u32 = 40;

/// The owner's `CalculateScore`: the points of a set aside, or 0 when any
/// die in it doesn't score.
pub fn score(dice: &[u8]) -> u32 {
    if dice.is_empty() {
        return 0;
    }
    let mut counts = [0u32; 7];
    for die in dice {
        counts[usize::from(*die)] += 1;
    }
    if (1..=6).all(|face| counts[face] == 1) {
        return 1500;
    }
    let mut points = 0;
    for (face, count) in counts.iter_mut().enumerate().skip(1) {
        if *count >= 3 {
            let base = if face == 1 { 1000 } else { face as u32 * 100 };
            let times = match *count {
                3 => 1,
                4 => 2,
                5 => 4,
                _ => 8,
            };
            points += base * times;
            *count = 0;
        }
    }
    points += counts[1] * 100;
    points += counts[5] * 50;
    counts[1] = 0;
    counts[5] = 0;
    if counts.iter().any(|count| *count > 0) {
        return 0;
    }
    points
}

/// The owner's `IsFarkle`: no 1, no 5, no three of a kind, no straight.
pub fn farkle(dice: &[u8]) -> bool {
    let mut counts = [0u32; 7];
    for die in dice {
        counts[usize::from(*die)] += 1;
    }
    let straight = dice.len() == 6 && (1..=6).all(|face| counts[face] == 1);
    counts[1] == 0 && counts[5] == 0 && !counts.iter().any(|count| *count >= 3) && !straight
}

/// Every set aside a roll allows (distinct multisets of faces that score),
/// best first.
pub fn choices(roll: &[u8]) -> Vec<(Vec<u8>, u32)> {
    let mut sorted = roll.to_vec();
    sorted.sort_unstable();
    let mut found: Vec<(Vec<u8>, u32)> = Vec::new();
    for mask in 1u32..(1 << sorted.len()) {
        let kept: Vec<u8> = (0..sorted.len())
            .filter(|index| mask & (1 << index) != 0)
            .map(|index| sorted[index])
            .collect();
        let points = score(&kept);
        if points > 0 && !found.iter().any(|(known, _)| *known == kept) {
            found.push((kept, points));
        }
    }
    found.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.len().cmp(&b.0.len())));
    found
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DiceAction {
    /// Set these faces aside and roll the rest.
    Roll(Vec<u8>),
    /// Set these faces aside (possibly none) and bank the turn.
    Bank(Vec<u8>),
}

impl DiceAction {
    /// `roll:155`, `bank:1`, `bank:` (bank with nothing more set aside).
    pub fn parse(text: &str) -> Option<Self> {
        let (verb, faces) = text.split_once(':').unwrap_or((text, ""));
        if faces.len() > 6 {
            return None;
        }
        let dice: Vec<u8> = faces.bytes().map(|byte| byte.wrapping_sub(b'0')).collect();
        if dice.iter().any(|die| !(1..=6).contains(die)) {
            return None;
        }
        match verb {
            "roll" => Some(Self::Roll(dice)),
            "bank" => Some(Self::Bank(dice)),
            _ => None,
        }
    }

    pub fn text(&self) -> String {
        let (verb, dice) = match self {
            Self::Roll(dice) => ("roll", dice),
            Self::Bank(dice) => ("bank", dice),
        };
        let faces: String = dice.iter().map(|die| char::from(b'0' + die)).collect();
        format!("{verb}:{faces}")
    }
}

/// A game of 10,000, rebuilt from (seed, actions).
#[derive(Clone)]
pub struct Dice {
    rng: ChaCha,
    pub banked: u32,
    pub turn_points: u32,
    /// The turn being played (from 1), or the turns taken once it is over.
    pub turns: u32,
    /// The dice showing that may be set aside.
    pub roll: Vec<u8>,
    pub farkles: u32,
    pub won: bool,
    pub over: bool,
    pub actions: Vec<DiceAction>,
    /// The last farkled roll (shown once), if the latest roll farkled.
    pub last_farkle: Option<Vec<u8>>,
}

impl Dice {
    pub fn new(seed: &[u8; 32]) -> Self {
        let mut game = Self {
            rng: ChaCha::from_seed(seed),
            banked: 0,
            turn_points: 0,
            turns: 1,
            roll: Vec::new(),
            farkles: 0,
            won: false,
            over: false,
            actions: Vec::new(),
            last_farkle: None,
        };
        game.throw(6);
        game
    }

    pub fn replay(seed: &[u8; 32], actions: &[DiceAction]) -> Option<Self> {
        let mut game = Self::new(seed);
        for action in actions {
            game.act(action.clone()).ok()?;
        }
        Some(game)
    }

    /// Roll `count` dice; farkles end turns until a roll can score.
    fn throw(&mut self, count: usize) {
        self.last_farkle = None;
        let mut count = count;
        loop {
            self.roll = (0..count).map(|_| self.rng.below(6) as u8 + 1).collect();
            if !farkle(&self.roll) {
                return;
            }
            self.farkles += 1;
            self.turn_points = 0;
            self.last_farkle = Some(self.roll.clone());
            if !self.next_turn() {
                self.roll.clear();
                return;
            }
            count = 6;
        }
    }

    /// The next turn, or the end of the game (`false`) when the turns run out.
    fn next_turn(&mut self) -> bool {
        if self.turns >= MAX_TURNS {
            self.over = true;
            return false;
        }
        self.turns += 1;
        true
    }

    fn take(&mut self, kept: &[u8]) -> std::result::Result<u32, &'static str> {
        let mut left = self.roll.clone();
        for die in kept {
            let index = left
                .iter()
                .position(|face| face == die)
                .ok_or("not-rolled")?;
            left.remove(index);
        }
        let points = score(kept);
        if points == 0 {
            return Err("not-scoring");
        }
        self.roll = left;
        Ok(points)
    }

    pub fn act(&mut self, action: DiceAction) -> std::result::Result<(), &'static str> {
        if self.over {
            return Err("game-over");
        }
        match &action {
            DiceAction::Roll(kept) => {
                self.turn_points += self.take(kept)?;
                let rest = if self.roll.is_empty() {
                    6
                } else {
                    self.roll.len()
                };
                self.actions.push(action);
                self.throw(rest);
            }
            DiceAction::Bank(kept) => {
                if !kept.is_empty() {
                    self.turn_points += self.take(kept)?;
                } else if self.turn_points == 0 {
                    return Err("nothing-to-bank");
                }
                self.banked += self.turn_points;
                self.turn_points = 0;
                self.actions.push(action);
                if self.banked >= TARGET {
                    self.won = true;
                    self.over = true;
                    self.roll.clear();
                } else if self.next_turn() {
                    self.throw(6);
                } else {
                    self.roll.clear();
                }
            }
        }
        Ok(())
    }

    pub fn view(&self) -> Value {
        json!({
            "banked": self.banked,
            "turnPoints": self.turn_points,
            "turn": self.turns,
            "roll": self.roll,
            "farkles": self.farkles,
            "farkled": self.last_farkle,
            "won": self.won,
            "over": self.over,
            "choices": if self.over { Vec::new() } else { choices(&self.roll).into_iter().map(|(dice, points)| json!({"dice": dice, "points": points})).collect() },
        })
    }
}

// ---- the house's reference strategies --------------------------------------------

/// A reference strategy: bank once the turn holds at least `bank_at[n]` points
/// with `n` dice left to roll (index 1 to 6), and either set aside every
/// scoring die or only the best single die when that leaves more to roll.
#[derive(Clone, Copy, Debug)]
pub struct Strategy {
    pub bank_at: [u32; 7],
    pub lean: bool,
}

/// The strategies the par table is checked against: the house assumes the
/// best of them. The first is the best of 1,152 banking rules searched (22.4
/// turns on average); the last is a gambler's, which a steep table would
/// favour. Setting aside fewer dice (`lean`) did worse in every search.
pub const REFERENCE: [Strategy; 4] = [
    Strategy {
        bank_at: [0, 300, 250, 350, 1000, u32::MAX, u32::MAX],
        lean: false,
    },
    Strategy {
        bank_at: [0, 300, 300, 400, 1000, 2000, u32::MAX],
        lean: false,
    },
    Strategy {
        bank_at: [0, 300, 300, 400, 500, 2000, u32::MAX],
        lean: false,
    },
    Strategy {
        bank_at: [0, 1000, 1000, 1500, 2000, 3000, u32::MAX],
        lean: false,
    },
];

impl Strategy {
    /// The move this strategy makes on `game`.
    pub fn choose(&self, game: &Dice) -> DiceAction {
        let options = choices(&game.roll);
        let (best, best_points) = options[0].clone();
        let mut kept = best;
        let mut points = best_points;
        if self.lean {
            // A single 1 (or 5) instead of all the scoring dice, when nothing
            // bigger than singles is showing and it leaves 3 or more dice.
            let singles_only =
                kept.iter().all(|die| *die == 1 || *die == 5) && kept.len() < game.roll.len();
            if singles_only && game.roll.len() > 3 {
                let single = if kept.contains(&1) { 1 } else { 5 };
                kept = vec![single];
                points = score(&kept);
            }
        }
        let total = game.turn_points + points;
        let left = if kept.len() == game.roll.len() {
            6
        } else {
            game.roll.len() - kept.len()
        };
        if game.banked + total >= TARGET || total >= self.bank_at[left] {
            DiceAction::Bank(kept)
        } else {
            DiceAction::Roll(kept)
        }
    }

    /// Play `game` to its end.
    pub fn finish(&self, game: &mut Dice) {
        while !game.over {
            let action = self.choose(game);
            game.act(action)
                .expect("the reference strategy makes legal moves");
        }
    }
}

// ---- the par table ------------------------------------------------------------------

/// The owner's par table: the entry is paid back `times` (in hundredths) for a
/// game won in at most `turns` turns; the first row that fits pays.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ParTable {
    /// `(turns, times x 100)`, turns ascending.
    pub rows: Vec<(u32, u32)>,
}

impl Default for ParTable {
    fn default() -> Self {
        Self {
            // L9-14 #2: 85.5 % to the best house strategy, the adaptive one included.
            rows: vec![(12, 500), (15, 300), (18, 180), (21, 110), (24, 60)],
        }
    }
}

impl ParTable {
    /// What a game returns for `entry`.
    pub fn payout(&self, game: &Dice, entry: i64) -> i64 {
        if !game.won {
            return 0;
        }
        self.rows
            .iter()
            .find(|(turns, _)| game.turns <= *turns)
            .map(|(_, times)| entry * i64::from(*times) / 100)
            .unwrap_or(0)
    }

    pub fn to_json(&self) -> Value {
        json!(
            self.rows
                .iter()
                .map(|(turns, times)| json!({"turns": turns, "timesX100": times}))
                .collect::<Vec<_>>()
        )
    }

    /// `[{turns, timesX100}]`: 1 to 10 rows, turns ascending from 8 to 40, times
    /// 0 to 1,000 (10x) not rising as turns rise. L9-14 #2: the steepness is
    /// bounded, so no table puts most of its return on rare very fast games
    /// that a simulation samples badly.
    pub fn parse(value: &Value) -> Option<Self> {
        let items = value.as_array()?;
        if items.is_empty() || items.len() > 10 {
            return None;
        }
        let mut rows = Vec::new();
        for item in items {
            let object = item.as_object()?;
            if object
                .keys()
                .any(|key| key != "turns" && key != "timesX100")
            {
                return None;
            }
            let turns = object
                .get("turns")?
                .as_u64()
                .filter(|t| (u64::from(MIN_PAR_TURNS)..=u64::from(MAX_TURNS)).contains(t))?
                as u32;
            let times = object
                .get("timesX100")?
                .as_u64()
                .filter(|t| *t <= u64::from(MAX_PAR_TIMES_X100))? as u32;
            if let Some((last_turns, last_times)) = rows.last()
                && (turns <= *last_turns || times > *last_times)
            {
                return None;
            }
            rows.push((turns, times));
        }
        Some(Self { rows })
    }
}

/// The fewest turns a par row may name.
pub const MIN_PAR_TURNS: u32 = 8;
/// The most a par row may pay, in hundredths (10x).
pub const MAX_PAR_TIMES_X100: u32 = 1000;

/// The table's return for the best of the house's strategies (the fixed
/// references and the adaptive one that plays for the table's bands), over
/// `games` games from seeds drawn from `sim_seed` (the same every time, so a
/// save is repeatable).
pub fn par_rtp(table: &ParTable, games: usize, sim_seed: u8) -> f64 {
    REFERENCE
        .iter()
        .map(|strategy| strategy_rtp(table, strategy, games, sim_seed))
        .fold(adaptive_rtp(table, games, sim_seed), f64::max)
}

/// L9-14 #2: a player who knows the table. They play the best fixed rule,
/// except on the last turn of a band: there a bank that doesn't finish
/// gains nothing for that band, so when 10,000 is within `reach` points they
/// keep rolling for it. The house checks several reaches and takes the best.
pub fn adaptive_choose(table: &ParTable, game: &Dice, reach: u32) -> DiceAction {
    let base = REFERENCE[0];
    let options = choices(&game.roll);
    let (kept, points) = options[0].clone();
    let total = game.turn_points + points;
    let left = if kept.len() == game.roll.len() {
        6
    } else {
        game.roll.len() - kept.len()
    };
    if game.banked + total >= TARGET {
        return DiceAction::Bank(kept);
    }
    let last_turn_of_band = table.rows.iter().any(|(turns, _)| *turns == game.turns);
    if last_turn_of_band && TARGET - game.banked - total <= reach {
        return DiceAction::Roll(kept);
    }
    if total >= base.bank_at[left] {
        DiceAction::Bank(kept)
    } else {
        DiceAction::Roll(kept)
    }
}

/// How close to 10,000 the adaptive player pushes for a band.
pub const ADAPTIVE_REACHES: [u32; 3] = [1000, 2000, 4000];
pub fn adaptive_rtp(table: &ParTable, games: usize, sim_seed: u8) -> f64 {
    ADAPTIVE_REACHES
        .iter()
        .map(|reach| adaptive_rtp_at(table, *reach, games, sim_seed))
        .fold(0.0, f64::max)
}

pub fn adaptive_rtp_at(table: &ParTable, reach: u32, games: usize, sim_seed: u8) -> f64 {
    let mut seeds = ChaCha::from_seed(&[sim_seed; 32]);
    let mut back: i64 = 0;
    for _ in 0..games {
        let mut seed = [0u8; 32];
        for chunk in seed.chunks_mut(4) {
            chunk.copy_from_slice(&seeds.next_u32().to_le_bytes());
        }
        let mut game = Dice::new(&seed);
        while !game.over {
            let action = adaptive_choose(table, &game, reach);
            game.act(action)
                .expect("the adaptive strategy makes legal moves");
        }
        back += table.payout(&game, 100);
    }
    back as f64 / (100.0 * games as f64)
}

pub fn strategy_rtp(table: &ParTable, strategy: &Strategy, games: usize, sim_seed: u8) -> f64 {
    let mut seeds = ChaCha::from_seed(&[sim_seed; 32]);
    let mut back: i64 = 0;
    for _ in 0..games {
        let mut seed = [0u8; 32];
        for chunk in seed.chunks_mut(4) {
            chunk.copy_from_slice(&seeds.next_u32().to_le_bytes());
        }
        let mut game = Dice::new(&seed);
        strategy.finish(&mut game);
        back += table.payout(&game, 100);
    }
    back as f64 / (100.0 * games as f64)
}

/// The return the owner's par table may have against the house's best
/// strategy: 80 % to 90 %. L9-14 #2: the 5 points under 95 % are the margin
/// for sampling noise and for players better than the house's strategies.
pub const PAR_RTP_RANGE: (f64, f64) = (0.80, 0.90);
/// Games simulated per strategy when the owner saves a table.
pub const PAR_CHECK_GAMES: usize = 20_000;

/// The save check for an owner's table: its return to the house's best
/// strategy must be within [`PAR_RTP_RANGE`]. It takes a few seconds, so the
/// HTTP route runs it before taking the store lock (L9-14 #3).
pub fn check_par_table(value: &Value) -> std::result::Result<f64, &'static str> {
    let table = ParTable::parse(value).ok_or("dice_par_table")?;
    let rtp = par_rtp(&table, PAR_CHECK_GAMES, 7);
    let (low, high) = PAR_RTP_RANGE;
    if (low..=high).contains(&rtp) {
        Ok(rtp)
    } else {
        Err("dice-par-rtp")
    }
}

// ---- on the ledger ------------------------------------------------------------------

/// A game of 10,000 on the ledger.
struct DiceRound {
    round: String,
    steam: String,
    node: String,
    state: String,
    stake_bonus: i64,
    stake_cashable: i64,
    seed_day: i64,
    commit: String,
    nonce: String,
    actions: Vec<DiceAction>,
    /// The par table when the game began (a later change never applies).
    table: ParTable,
}

fn dice_round(
    connection: &rusqlite::Connection,
    filter: &str,
    value: &str,
) -> Result<Option<DiceRound>> {
    let found = connection
        .query_row(
            &format!(
                "SELECT round, steam, state, stake_bonus, stake_cashable, seed_day, commit_sha256, data, node
                 FROM arcade_rounds WHERE game = 'dice' AND {filter} ORDER BY created_unix_ms DESC LIMIT 1"
            ),
            [value],
            |row| {
                let data: String = row.get(7)?;
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                    row.get::<_, i64>(3)?,
                    row.get::<_, i64>(4)?,
                    row.get::<_, i64>(5)?,
                    row.get::<_, String>(6)?,
                    data,
                    row.get::<_, String>(8)?,
                ))
            },
        )
        .optional()?;
    let Some((round, steam, state, stake_bonus, stake_cashable, seed_day, commit, data, node)) =
        found
    else {
        return Ok(None);
    };
    let data: Value = serde_json::from_str(&data)
        .map_err(|_| ArcadeError::Corrupt(format!("dice round {round}")))?;
    let table = ParTable::parse(&data["table"])
        .ok_or_else(|| ArcadeError::Corrupt(format!("dice table {round}")))?;
    let actions = data["actions"]
        .as_array()
        .cloned()
        .unwrap_or_default()
        .iter()
        .filter_map(|action| action.as_str().and_then(DiceAction::parse))
        .collect();
    Ok(Some(DiceRound {
        round,
        steam,
        node,
        state,
        stake_bonus,
        stake_cashable,
        seed_day,
        commit,
        nonce: data["nonce"].as_str().unwrap_or_default().to_string(),
        actions,
        table,
    }))
}

fn table_data(table: &ParTable) -> Value {
    Value::Array(
        table
            .rows
            .iter()
            .map(|(turns, times)| json!({"turns": turns, "timesX100": times}))
            .collect(),
    )
}

fn dice_data(round: &DiceRound, game: &Dice) -> Value {
    json!({
        "rules": DICE_RULES,
        "nonce": round.nonce,
        "table": table_data(&round.table),
        "actions": game.actions.iter().map(DiceAction::text).collect::<Vec<_>>(),
    })
}

fn dice_response(round: &DiceRound, game: &Dice, settled: Option<Value>, wallet: Value) -> Value {
    json!({
        "schema": crate::arcade::SCHEMA,
        "game": "dice",
        "round": round.round,
        "nonce": round.nonce,
        "seedDay": round.seed_day,
        "commit": round.commit,
        "entry": round.stake_bonus + round.stake_cashable,
        "par": round.table.to_json(),
        "dice": game.view(),
        "settled": settled,
        "wallet": wallet,
        "replay": false,
    })
}

fn rebuild(tx: &Transaction<'_>, round: &DiceRound) -> Result<(Dice, [u8; 32])> {
    let seed = seed_of(tx, round.seed_day, &round.round, &round.nonce)?;
    let game = Dice::replay(&seed, &round.actions)
        .ok_or_else(|| ArcadeError::Corrupt(format!("dice round {}", round.round)))?;
    Ok((game, seed))
}

fn finish(
    tx: &Transaction<'_>,
    round: &DiceRound,
    game: &Dice,
    seed: &[u8; 32],
    now: i64,
) -> Result<Value> {
    let entry = round.stake_bonus + round.stake_cashable;
    let mut settled = settle(
        tx,
        &round.round,
        &round.steam,
        (round.stake_bonus, round.stake_cashable),
        round.table.payout(game, entry),
        &dice_data(round, game),
        seed,
        now,
    )?;
    settled["turns"] = json!(game.turns);
    settled["won"] = json!(game.won);
    Ok(settled)
}

/// Games past their turn clock are played out by the first reference
/// strategy and settled (the sweeper). Returns how many.
pub(crate) fn sweep_dice(tx: &Transaction<'_>, now: i64) -> Result<usize> {
    let stale: Vec<String> = {
        let mut statement = tx.prepare(
            "SELECT round FROM arcade_rounds WHERE game = 'dice' AND state = 'open' AND deadline_unix_ms < ?1",
        )?;
        statement
            .query_map([now], |row| row.get(0))?
            .collect::<std::result::Result<_, _>>()?
    };
    let mut played = 0;
    for round in stale {
        let done = crate::arcade_games::sweep_item(tx, &round, || -> Result<bool> {
            let Some(mut record) = dice_round(tx, "round = ?1", &round)? else {
                return Ok(false);
            };
            let (mut game, seed) = rebuild(tx, &record)?;
            REFERENCE[0].finish(&mut game);
            record.actions = game.actions.clone();
            let settled = finish(tx, &record, &game, &seed, now)?;
            notice(
                tx,
                &record.steam,
                &format!(
                    "10,000 dice: your game was played out on the turn clock ({} turns, {} tokens back).",
                    game.turns, settled["payout"]
                ),
                now,
            )?;
            Ok(true)
        })?;
        if done == Some(true) {
            played += 1;
        }
    }
    Ok(played)
}

impl ArcadeStore {
    /// 10,000 dice: start a solo game for an entry fee.
    pub fn dice_start(
        &mut self,
        node: &str,
        steam: &str,
        entry: i64,
        request_id: &str,
        now: i64,
    ) -> Result<Value> {
        let body = digest(&["dice-start", node, steam, &entry.to_string()]);
        let tx = self
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        if let Some(response) = replayed(&tx, request_id, "dice-start", &body)? {
            return Ok(response);
        }
        let (settings, row) = require_available(&tx, "dice", node)?;
        if !(row.min_bet..=row.max_bet).contains(&entry) {
            return Err(ArcadeError::Refused("bet-range"));
        }
        if dice_round(&tx, "steam = ?1 AND state = 'open'", steam)?.is_some() {
            return Err(ArcadeError::Busy("dice-in-progress"));
        }
        let table = settings.dice_par_table.clone();
        let data = json!({"rules": DICE_RULES, "nonce": request_id, "table": table_data(&table), "actions": []});
        let opened = open_round(
            &tx,
            &settings,
            "dice",
            "dc",
            node,
            steam,
            entry,
            request_id,
            &data,
            now + row.turn_seconds * 1000,
            now,
        )?;
        let game = Dice::new(&opened.seed);
        let record = DiceRound {
            round: opened.round,
            steam: steam.into(),
            node: node.into(),
            state: "open".into(),
            stake_bonus: opened.bonus,
            stake_cashable: opened.cashable,
            seed_day: opened.day,
            commit: opened.commit,
            nonce: request_id.into(),
            actions: Vec::new(),
            table,
        };
        // A game can't end on its first roll: farkles cost turns, but 40 of them in a row don't happen.
        let response = dice_response(
            &record,
            &game,
            None,
            wallet_json(&tx, steam, &settings, now)?,
        );
        remember(&tx, request_id, "dice-start", &body, &response, now)?;
        tx.commit()?;
        Ok(response)
    }

    /// 10,000 dice: set dice aside and roll on, or bank.
    pub fn dice_act(
        &mut self,
        node: &str,
        steam: &str,
        action: &str,
        request_id: &str,
        now: i64,
    ) -> Result<Value> {
        let body = digest(&["dice-act", node, steam, action]);
        let tx = self
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        if let Some(response) = replayed(&tx, request_id, "dice-act", &body)? {
            return Ok(response);
        }
        let action = DiceAction::parse(action).ok_or(ArcadeError::Invalid("action"))?;
        // L9-14 #4: only while the game is open here, and from the node that started it.
        let (settings, row) = require_available(&tx, "dice", node)?;
        let mut record = dice_round(&tx, "steam = ?1 AND state = 'open'", steam)?
            .ok_or(ArcadeError::NotFound("no-dice"))?;
        if record.node != node {
            return Err(ArcadeError::Refused("not-your-node"));
        }
        let (mut game, seed) = rebuild(&tx, &record)?;
        game.act(action).map_err(ArcadeError::Refused)?;
        record.actions = game.actions.clone();
        tx.execute(
            "UPDATE arcade_rounds SET data = ?2, deadline_unix_ms = ?3, updated_unix_ms = ?4 WHERE round = ?1",
            params![record.round, dice_data(&record, &game).to_string(), now + row.turn_seconds * 1000, now],
        )?;
        let settled = if game.over {
            Some(finish(&tx, &record, &game, &seed, now)?)
        } else {
            None
        };
        let response = dice_response(
            &record,
            &game,
            settled,
            wallet_json(&tx, steam, &settings, now)?,
        );
        remember(&tx, request_id, "dice-act", &body, &response, now)?;
        tx.commit()?;
        Ok(response)
    }

    /// The player's open game of 10,000, or the last one.
    pub fn dice_current(&mut self, steam: &str, now: i64) -> Result<Option<Value>> {
        let tx = self
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let settings = load_settings(&tx)?;
        let Some(record) = dice_round(&tx, "steam = ?1", steam)? else {
            return Ok(None);
        };
        let (game, seed) = rebuild(&tx, &record)?;
        let settled = (record.state != "open").then(|| json!({"seed": arcade_rng::hex(&seed)}));
        let response = dice_response(
            &record,
            &game,
            settled,
            wallet_json(&tx, steam, &settings, now)?,
        );
        tx.commit()?;
        Ok(Some(response))
    }
}

// ---- the pot table (2 to 6 players) ---------------------------------------------------

/// One seat at a 10,000 pot table.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct PotPlayer {
    pub steam: String,
    pub banked: u32,
    /// False once the player has left (forfeited) the game.
    pub active: bool,
}

/// A race to 10,000 between 2 to 6 players, rebuilt from (seed, actions).
/// Seats play turns in order with the owner's rules; when one banks 10,000,
/// every other active player gets one last turn, and the highest total wins
/// (a tie shares). After 40 rounds the highest total wins. A player who
/// leaves forfeits; the last active player wins.
#[derive(Clone)]
pub struct DicePot {
    rng: ChaCha,
    pub players: Vec<PotPlayer>,
    pub current: usize,
    pub turn_points: u32,
    pub roll: Vec<u8>,
    pub round: u32,
    /// The seat that first banked 10,000: play ends when the turn comes back to it.
    pub final_from: Option<usize>,
    pub over: bool,
    pub winners: Vec<usize>,
    pub last_farkle: Option<(usize, Vec<u8>)>,
    pub actions: Vec<String>,
}

/// Rounds a pot game may last.
pub const POT_MAX_ROUNDS: u32 = 40;

impl DicePot {
    pub fn new(seed: &[u8; 32], players: &[String]) -> Self {
        let mut game = Self {
            rng: ChaCha::from_seed(seed),
            players: players
                .iter()
                .map(|steam| PotPlayer {
                    steam: steam.clone(),
                    banked: 0,
                    active: true,
                })
                .collect(),
            current: 0,
            turn_points: 0,
            roll: Vec::new(),
            round: 1,
            final_from: None,
            over: false,
            winners: Vec::new(),
            last_farkle: None,
            actions: Vec::new(),
        };
        game.throw(6);
        game
    }

    pub fn replay(seed: &[u8; 32], players: &[String], actions: &[String]) -> Option<Self> {
        let mut game = Self::new(seed, players);
        for action in actions {
            let (seat, rest) = action.split_once(':')?;
            let seat: usize = seat.parse().ok()?;
            match rest {
                "leave" => game.leave(seat).ok()?,
                "auto" => game.auto_turn().ok()?,
                _ => game.act(seat, DiceAction::parse(rest)?).ok()?,
            }
        }
        Some(game)
    }

    /// The current player rolls `count` dice; a farkle passes the turn on.
    fn throw(&mut self, count: usize) {
        let mut count = count;
        loop {
            if self.over {
                return;
            }
            self.roll = (0..count).map(|_| self.rng.below(6) as u8 + 1).collect();
            if !farkle(&self.roll) {
                return;
            }
            self.last_farkle = Some((self.current, self.roll.clone()));
            self.turn_points = 0;
            if !self.pass_turn() {
                return;
            }
            count = 6;
        }
    }

    /// The next active seat's turn, or the end of the game (`false`).
    fn pass_turn(&mut self) -> bool {
        let n = self.players.len();
        let active = self.players.iter().filter(|player| player.active).count();
        if active <= 1 {
            self.finish();
            return false;
        }
        let mut next = self.current;
        loop {
            next = (next + 1) % n;
            if next == 0 {
                self.round += 1;
            }
            if self.final_from == Some(next) || (self.round > POT_MAX_ROUNDS) {
                self.finish();
                return false;
            }
            if self.players[next].active {
                break;
            }
        }
        self.current = next;
        self.turn_points = 0;
        true
    }

    fn finish(&mut self) {
        self.over = true;
        self.roll.clear();
        let top = self
            .players
            .iter()
            .filter(|player| player.active)
            .map(|player| player.banked)
            .max()
            .unwrap_or(0);
        self.winners = (0..self.players.len())
            .filter(|seat| self.players[*seat].active && self.players[*seat].banked == top)
            .collect();
    }

    pub fn act(
        &mut self,
        seat: usize,
        action: DiceAction,
    ) -> std::result::Result<(), &'static str> {
        if self.over {
            return Err("game-over");
        }
        if seat != self.current {
            return Err("not-your-turn");
        }
        let take = |roll: &mut Vec<u8>, kept: &[u8]| -> std::result::Result<u32, &'static str> {
            let mut left = roll.clone();
            for die in kept {
                let index = left
                    .iter()
                    .position(|face| face == die)
                    .ok_or("not-rolled")?;
                left.remove(index);
            }
            let points = score(kept);
            if points == 0 {
                return Err("not-scoring");
            }
            *roll = left;
            Ok(points)
        };
        self.last_farkle = None;
        let text = format!("{seat}:{}", action.text());
        match &action {
            DiceAction::Roll(kept) => {
                self.turn_points += take(&mut self.roll, kept)?;
                let rest = if self.roll.is_empty() {
                    6
                } else {
                    self.roll.len()
                };
                self.actions.push(text);
                self.throw(rest);
            }
            DiceAction::Bank(kept) => {
                if !kept.is_empty() {
                    self.turn_points += take(&mut self.roll, kept)?;
                } else if self.turn_points == 0 {
                    return Err("nothing-to-bank");
                }
                self.players[seat].banked += self.turn_points;
                self.turn_points = 0;
                if self.players[seat].banked >= TARGET && self.final_from.is_none() {
                    self.final_from = Some(seat);
                }
                self.actions.push(text);
                if self.pass_turn() {
                    self.throw(6);
                }
            }
        }
        Ok(())
    }

    /// The turn clock ran out: the house's first reference strategy plays the
    /// rest of the current player's turn (they keep what it banks).
    pub fn auto_turn(&mut self) -> std::result::Result<(), &'static str> {
        if self.over {
            return Err("game-over");
        }
        let seat = self.current;
        self.actions.push(format!("{seat}:auto"));
        let mark = self.actions.len();
        while !self.over && self.current == seat {
            let view = Dice {
                rng: ChaCha::from_seed(&[0; 32]),
                banked: self.players[seat].banked,
                turn_points: self.turn_points,
                turns: 1,
                roll: self.roll.clone(),
                farkles: 0,
                won: false,
                over: false,
                actions: Vec::new(),
                last_farkle: None,
            };
            let action = REFERENCE[0].choose(&view);
            self.act(seat, action)?;
        }
        // The automatic moves replay from "auto"; only that marker is kept.
        self.actions.truncate(mark);
        Ok(())
    }

    /// `seat` leaves: they forfeit their entry and their turns.
    pub fn leave(&mut self, seat: usize) -> std::result::Result<(), &'static str> {
        if self.over {
            return Err("game-over");
        }
        if !self.players.get(seat).is_some_and(|player| player.active) {
            return Err("not-seated");
        }
        self.players[seat].active = false;
        self.actions.push(format!("{seat}:leave"));
        if self.current == seat {
            self.turn_points = 0;
            if self.pass_turn() {
                self.throw(6);
            }
        } else if self.players.iter().filter(|player| player.active).count() <= 1 {
            self.finish();
        }
        Ok(())
    }

    pub fn view(&self) -> Value {
        json!({
            "players": self.players.iter().enumerate().map(|(seat, player)| json!({"seat": seat, "steam": player.steam, "banked": player.banked, "active": player.active})).collect::<Vec<_>>(),
            "current": if self.over { None } else { Some(self.current) },
            "turnPoints": self.turn_points,
            "roll": self.roll,
            "round": self.round,
            "finalRound": self.final_from.is_some(),
            "farkled": self.last_farkle.as_ref().map(|(seat, roll)| json!({"seat": seat, "roll": roll})),
            "over": self.over,
            "winners": self.winners,
            "choices": if self.over { Vec::new() } else { choices(&self.roll).into_iter().map(|(dice, points)| json!({"dice": dice, "points": points})).collect() },
        })
    }
}
