//! L8 A4, part 1: the single-player casino games (heimdall/docs/ARCADE-DESIGN.md
//! §8.1 #2, #4, #5). Play tokens only, never real money; every game ships
//! closed until the owner approves it.
//!
//! - **Klang Roulette** (the owner's table): European single zero. Up to 8 bets
//!   on one spin: a number (35 to 1), red or black, odd or even, low (1-18) or
//!   high (19-36) (even money), a dozen or a column (2 to 1). Fix to the
//!   owner's script (§8.2): a number pays 35 to 1, not 34. Every bet returns
//!   36/37 = 97.30 %. The spin is fixed when the bets are placed, so a spin is
//!   one transaction: staked, spun and settled together.
//! - **Ore Reels** (slots, Heimdall-original symbols from SE ores): three reels
//!   of 29 stops, one centre line. The pay table is the owner's setting
//!   (`ore_reels_pays`), and its return is computed exactly over all 24,389
//!   lines before it can be saved (80 % to 97 %). The shipped table returns
//!   95.38 %.
//! - **Hi-Lo**: a shuffled 52-card deck, ace high. The player says whether the
//!   next card is higher or lower than the one showing; a tie loses. A right
//!   call multiplies the stake by the fair odds less 3 % (`0.97 x remaining /
//!   favourable`, rounded down), and the player may cash out after any right
//!   call. At most 20 calls, or 100 times the stake, then it cashes out by
//!   itself. A hand left alone cashes out at its turn clock.
//!
//! Each round's seed is `HMAC-SHA256(day secret, "<round>:<nonce>")` as for
//! blackjack (§4.1): the commit is in every answer, and the seed once the round
//! is settled.

use crate::arcade::{
    ArcadeError, ArcadeStore, Result, Settings, digest, load_settings, remember, replayed,
    wallet_json,
};
use crate::arcade_games::{
    RoundStake, check_limits, draw_stake, require_available, revealed, seed_day, seed_of,
    settle_house_round, stake_round,
};
use crate::arcade_rng::{self, ChaCha};
use rusqlite::{OptionalExtension, Transaction, TransactionBehavior, params};
use serde_json::{Value, json};

// ---- Klang Roulette ----------------------------------------------------------------

pub const ROULETTE_RULES: &str = "roulette/1";
/// Bets on one spin at most.
pub const ROULETTE_MAX_BETS: usize = 8;
/// The red pockets of a European wheel (the owner's `_pocketColors`).
pub const RED: [u8; 18] = [
    1, 3, 5, 7, 9, 12, 14, 16, 18, 19, 21, 23, 25, 27, 30, 32, 34, 36,
];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RouletteBet {
    Number(u8),
    Red,
    Black,
    Odd,
    Even,
    Low,
    High,
    Dozen(u8),
    Column(u8),
}

impl RouletteBet {
    /// `0`..`36`, `red`, `black`, `odd`, `even`, `low`, `high`, `dozen1`..`dozen3`,
    /// `column1`..`column3`.
    pub fn parse(text: &str) -> Option<Self> {
        let text = text.trim().to_ascii_lowercase();
        if let Ok(number) = text.parse::<u8>() {
            return (number <= 36 && (text == "0" || !text.starts_with('0')))
                .then_some(Self::Number(number));
        }
        let pick = |rest: &str| rest.parse::<u8>().ok().filter(|n| (1..=3).contains(n));
        Some(match text.as_str() {
            "red" => Self::Red,
            "black" => Self::Black,
            "odd" => Self::Odd,
            "even" => Self::Even,
            "low" => Self::Low,
            "high" => Self::High,
            _ => match text.strip_prefix("dozen") {
                Some(rest) => Self::Dozen(pick(rest)?),
                None => Self::Column(pick(text.strip_prefix("column")?)?),
            },
        })
    }

    pub fn name(&self) -> String {
        match self {
            Self::Number(number) => number.to_string(),
            Self::Red => "red".into(),
            Self::Black => "black".into(),
            Self::Odd => "odd".into(),
            Self::Even => "even".into(),
            Self::Low => "low".into(),
            Self::High => "high".into(),
            Self::Dozen(dozen) => format!("dozen{dozen}"),
            Self::Column(column) => format!("column{column}"),
        }
    }

    /// The winnings per token staked (the stake comes back too).
    pub fn odds(&self) -> i64 {
        match self {
            Self::Number(_) => 35,
            Self::Dozen(_) | Self::Column(_) => 2,
            _ => 1,
        }
    }

    pub fn wins(&self, pocket: u8) -> bool {
        let red = RED.contains(&pocket);
        let real = pocket != 0;
        match *self {
            Self::Number(number) => pocket == number,
            Self::Red => real && red,
            Self::Black => real && !red,
            Self::Odd => real && pocket % 2 == 1,
            Self::Even => real && pocket.is_multiple_of(2),
            Self::Low => (1..=18).contains(&pocket),
            Self::High => (19..=36).contains(&pocket),
            Self::Dozen(dozen) => real && (pocket - 1) / 12 + 1 == dozen,
            Self::Column(column) => real && (pocket - 1) % 3 + 1 == column,
        }
    }
}

/// The pocket the ball lands in, from the round's seed.
pub fn roulette_pocket(seed: &[u8; 32]) -> u8 {
    ChaCha::from_seed(seed).below(37) as u8
}

/// What a spin returns: each winning bet's stake times (odds + 1).
/// What a spin returns: each winning bet's stake times (odds + 1). `None` if
/// it would overflow (L9-14 #1: bets are capped first, so it never should).
pub fn roulette_payout_checked(bets: &[(RouletteBet, i64)], pocket: u8) -> Option<i64> {
    bets.iter()
        .filter(|(bet, _)| bet.wins(pocket))
        .try_fold(0i64, |total, (bet, tokens)| {
            total.checked_add(tokens.checked_mul(bet.odds() + 1)?)
        })
}

/// [`roulette_payout_checked`] for bets known to be in range (tests, views).
pub fn roulette_payout(bets: &[(RouletteBet, i64)], pocket: u8) -> i64 {
    roulette_payout_checked(bets, pocket).unwrap_or(0)
}

pub fn pocket_colour(pocket: u8) -> &'static str {
    if pocket == 0 {
        "green"
    } else if RED.contains(&pocket) {
        "red"
    } else {
        "black"
    }
}

// ---- Ore Reels ----------------------------------------------------------------------

pub const REELS_RULES: &str = "ore-reels/1";
/// The ores, commonest first.
pub const ORES: [&str; 8] = [
    "iron", "nickel", "silicon", "cobalt", "silver", "gold", "platinum", "uranium",
];
/// Stops per ore on each reel (29 stops).
pub const ORE_WEIGHTS: [u32; 8] = [6, 5, 5, 4, 3, 3, 2, 1];
const URANIUM: usize = 7;
/// Silver, gold and platinum: a line of these, mixed, pays `mixed_precious`.
const PRECIOUS: [usize; 3] = [4, 5, 6];
/// The return the owner's pay table must give: 80 % to 97 %.
pub const REELS_RTP_RANGE: (f64, f64) = (0.80, 0.97);

/// The owner's pay table, in times the stake (the stake included).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OreReelsPays {
    /// Three of a kind, per ore (in `ORES` order).
    pub three: [i64; 8],
    /// Exactly two uranium.
    pub two_uranium: i64,
    /// Exactly one uranium.
    pub one_uranium: i64,
    /// Three of silver, gold and platinum, not all the same.
    pub mixed_precious: i64,
}

impl Default for OreReelsPays {
    fn default() -> Self {
        Self {
            three: [10, 12, 15, 25, 40, 60, 125, 600],
            two_uranium: 30,
            one_uranium: 3,
            mixed_precious: 5,
        }
    }
}

impl OreReelsPays {
    /// What a line pays, in times the stake.
    pub fn pays(&self, line: [usize; 3]) -> i64 {
        if line[0] == line[1] && line[1] == line[2] {
            return self.three[line[0]];
        }
        match line.iter().filter(|ore| **ore == URANIUM).count() {
            2 => self.two_uranium,
            1 => self.one_uranium,
            _ if line.iter().all(|ore| PRECIOUS.contains(ore)) => self.mixed_precious,
            _ => 0,
        }
    }

    /// The exact return to player over every line (29^3 of them).
    pub fn rtp(&self) -> f64 {
        let stops: u32 = ORE_WEIGHTS.iter().sum();
        let mut total: u64 = 0;
        for (a, wa) in ORE_WEIGHTS.iter().enumerate() {
            for (b, wb) in ORE_WEIGHTS.iter().enumerate() {
                for (c, wc) in ORE_WEIGHTS.iter().enumerate() {
                    let ways = u64::from(wa * wb * wc);
                    total += ways * self.pays([a, b, c]) as u64;
                }
            }
        }
        total as f64 / f64::from(stops).powi(3)
    }

    pub fn to_json(&self) -> Value {
        let three: serde_json::Map<String, Value> = ORES
            .iter()
            .zip(self.three)
            .map(|(ore, pays)| (ore.to_string(), json!(pays)))
            .collect();
        json!({
            "three": three,
            "twoUranium": self.two_uranium,
            "oneUranium": self.one_uranium,
            "mixedPrecious": self.mixed_precious,
        })
    }

    /// `{three: {iron: n, ..}, twoUranium, oneUranium, mixedPrecious}`: every
    /// ore, whole numbers 0 to 1,000, and a return of 80 % to 97 %.
    pub fn parse(value: &Value) -> Option<Self> {
        let object = value.as_object()?;
        if object.keys().any(|key| {
            !["three", "twoUranium", "oneUranium", "mixedPrecious"].contains(&key.as_str())
        }) {
            return None;
        }
        let number = |value: Option<&Value>| value?.as_i64().filter(|n| (0..=1000).contains(n));
        let three_map = object.get("three")?.as_object()?;
        if three_map.len() != ORES.len() {
            return None;
        }
        let mut three = [0; 8];
        for (index, ore) in ORES.iter().enumerate() {
            three[index] = number(three_map.get(*ore))?;
        }
        let pays = Self {
            three,
            two_uranium: number(object.get("twoUranium"))?,
            one_uranium: number(object.get("oneUranium"))?,
            mixed_precious: number(object.get("mixedPrecious"))?,
        };
        let rtp = pays.rtp();
        (REELS_RTP_RANGE.0..=REELS_RTP_RANGE.1)
            .contains(&rtp)
            .then_some(pays)
    }
}

/// The three ores on the line, from the round's seed.
pub fn reels_line(seed: &[u8; 32]) -> [usize; 3] {
    let stops: u32 = ORE_WEIGHTS.iter().sum();
    let mut rng = ChaCha::from_seed(seed);
    let mut line = [0; 3];
    for slot in &mut line {
        let mut stop = rng.below(stops);
        let mut ore = 0;
        while stop >= ORE_WEIGHTS[ore] {
            stop -= ORE_WEIGHTS[ore];
            ore += 1;
        }
        *slot = ore;
    }
    line
}

// ---- Hi-Lo --------------------------------------------------------------------------

pub const HILO_RULES: &str = "hi-lo/1";
/// Right calls at most; the hand then cashes out by itself.
pub const HILO_MAX_CALLS: u32 = 20;
/// The most a hand pays, in times the stake.
pub const HILO_CAP: i64 = 100;
/// The multiplier's fixed point: 1.0 is a million.
pub const HILO_ONE: u64 = 1_000_000;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HiLoAction {
    Higher,
    Lower,
    Cash,
    /// The turn clock cashed the hand out (recorded so it replays; never a player's move).
    TimeOut,
}

impl HiLoAction {
    pub fn parse(text: &str) -> Option<Self> {
        match text {
            "higher" | "hi" => Some(Self::Higher),
            "lower" | "lo" => Some(Self::Lower),
            "cash" | "cashout" => Some(Self::Cash),
            "timeout" => Some(Self::TimeOut),
            _ => None,
        }
    }

    pub fn name(&self) -> &'static str {
        match self {
            Self::Higher => "higher",
            Self::Lower => "lower",
            Self::Cash => "cash",
            Self::TimeOut => "timeout",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HiLoEnd {
    Lost,
    Cashed,
}

/// A Hi-Lo hand, rebuilt from (seed, actions).
#[derive(Clone, Debug)]
pub struct HiLo {
    deck: [u8; 52],
    /// The index of the card showing.
    pub position: usize,
    /// The multiplier, `HILO_ONE` = 1x.
    pub multiplier: u64,
    pub calls: u32,
    pub end: Option<HiLoEnd>,
    pub actions: Vec<HiLoAction>,
}

/// 2 to 14 (ace high).
pub fn hilo_rank(card: u8) -> u8 {
    card % 13 + 2
}

pub fn hilo_card_text(card: u8) -> String {
    let rank = match hilo_rank(card) {
        11 => "J".to_string(),
        12 => "Q".to_string(),
        13 => "K".to_string(),
        14 => "A".to_string(),
        number => number.to_string(),
    };
    let suit = ["S", "H", "D", "C"][usize::from(card / 13)];
    format!("{rank}{suit}")
}

impl HiLo {
    pub fn deal(seed: &[u8; 32]) -> Self {
        let mut deck = [0u8; 52];
        for (index, card) in deck.iter_mut().enumerate() {
            *card = index as u8;
        }
        ChaCha::from_seed(seed).shuffle(&mut deck);
        Self {
            deck,
            position: 0,
            multiplier: HILO_ONE,
            calls: 0,
            end: None,
            actions: Vec::new(),
        }
    }

    pub fn replay(seed: &[u8; 32], actions: &[HiLoAction]) -> Option<Self> {
        let mut hand = Self::deal(seed);
        for action in actions {
            hand.act(*action).ok()?;
        }
        Some(hand)
    }

    pub fn showing(&self) -> u8 {
        self.deck[self.position]
    }

    /// Cards still to come, and how many of them are higher and lower than
    /// the one showing (what a player who counts cards knows).
    pub fn odds(&self) -> (u64, u64, u64) {
        let current = hilo_rank(self.showing());
        let rest = &self.deck[self.position + 1..];
        let higher = rest
            .iter()
            .filter(|card| hilo_rank(**card) > current)
            .count() as u64;
        let lower = rest
            .iter()
            .filter(|card| hilo_rank(**card) < current)
            .count() as u64;
        (rest.len() as u64, higher, lower)
    }

    /// What a right call would multiply by (0.97 x the fair odds), fixed point.
    pub fn step(remaining: u64, favourable: u64) -> u64 {
        HILO_ONE * 97 * remaining / (100 * favourable)
    }

    pub fn act(&mut self, action: HiLoAction) -> std::result::Result<(), &'static str> {
        if self.end.is_some() {
            return Err("hand-settled");
        }
        let (remaining, higher, lower) = self.odds();
        match action {
            HiLoAction::TimeOut => {
                self.end = Some(HiLoEnd::Cashed);
            }
            HiLoAction::Cash => {
                // L9-14 #5: a hand with no call yet has nothing at risk to cash.
                if self.calls == 0 {
                    return Err("no-call-yet");
                }
                self.end = Some(HiLoEnd::Cashed);
            }
            HiLoAction::Higher | HiLoAction::Lower => {
                let favourable = if action == HiLoAction::Higher {
                    higher
                } else {
                    lower
                };
                if favourable == 0 {
                    return Err(if action == HiLoAction::Higher {
                        "no-higher"
                    } else {
                        "no-lower"
                    });
                }
                let current = hilo_rank(self.showing());
                self.position += 1;
                let next = hilo_rank(self.showing());
                let right = if action == HiLoAction::Higher {
                    next > current
                } else {
                    next < current
                };
                if right {
                    self.multiplier =
                        self.multiplier * Self::step(remaining, favourable) / HILO_ONE;
                    self.calls += 1;
                    if self.calls >= HILO_MAX_CALLS
                        || self.multiplier >= HILO_ONE * HILO_CAP as u64
                        || self.position + 1 >= self.deck.len()
                    {
                        self.end = Some(HiLoEnd::Cashed);
                    }
                } else {
                    self.end = Some(HiLoEnd::Lost);
                }
            }
        }
        self.actions.push(action);
        Ok(())
    }

    /// The turn clock ran out: the hand cashes out where it stands (with no
    /// call yet, that is the stake back).
    pub fn time_out(&mut self) {
        if self.end.is_none() {
            let _ = self.act(HiLoAction::TimeOut);
        }
    }

    /// What the hand returns for `stake` once it has ended.
    pub fn payout(&self, stake: i64) -> i64 {
        match self.end {
            Some(HiLoEnd::Cashed) => {
                let won =
                    (stake as u128 * u128::from(self.multiplier) / u128::from(HILO_ONE)) as i64;
                won.min(stake * HILO_CAP)
            }
            _ => 0,
        }
    }

    pub fn view(&self) -> Value {
        let (remaining, higher, lower) = self.odds();
        let shown: Vec<String> = self.deck[..=self.position]
            .iter()
            .map(|card| hilo_card_text(*card))
            .collect();
        json!({
            "cards": shown,
            "showing": hilo_card_text(self.showing()),
            "calls": self.calls,
            "multiplier": self.multiplier as f64 / HILO_ONE as f64,
            "multiplierPpm": self.multiplier,
            "remaining": remaining,
            "higher": higher,
            "lower": lower,
            "nextIfHigher": if higher > 0 { Some(self.multiplier * Self::step(remaining, higher) / HILO_ONE) } else { None },
            "nextIfLower": if lower > 0 { Some(self.multiplier * Self::step(remaining, lower) / HILO_ONE) } else { None },
            "ended": self.end.map(|end| match end { HiLoEnd::Lost => "lost", HiLoEnd::Cashed => "cashed" }),
        })
    }
}

// ---- rounds on the ledger -----------------------------------------------------------

/// A round staked and recorded, ready to play.
pub(crate) struct Opened {
    pub(crate) round: String,
    pub(crate) day: i64,
    pub(crate) seed: [u8; 32],
    pub(crate) commit: String,
    pub(crate) bonus: i64,
    pub(crate) cashable: i64,
}

/// Check the game and the player's limits, take the stake (free first) into
/// the round's escrow and record the round `open`.
#[allow(clippy::too_many_arguments)]
pub(crate) fn open_round(
    tx: &Transaction<'_>,
    settings: &Settings,
    game: &str,
    prefix: &str,
    node: &str,
    steam: &str,
    stake: i64,
    request_id: &str,
    data: &Value,
    deadline: i64,
    now: i64,
) -> Result<Opened> {
    check_limits(tx, settings, steam, stake, now)?;
    let (bonus, cashable) = draw_stake(tx, steam, stake, false)?;
    // As for blackjack: the round id follows from the player and the nonce.
    let round = format!(
        "{prefix}-{}",
        &arcade_rng::hex(&digest(&[&format!("{game}-round"), steam, request_id]))[..24]
    );
    let day = seed_day(now);
    if revealed(tx, day)? {
        return Err(ArcadeError::Refused("clock-behind"));
    }
    let seed = seed_of(tx, day, &round, request_id)?;
    let commit = arcade_rng::commit(&seed);
    tx.execute(
        "INSERT INTO arcade_rounds (round, game, steam, node, state, stake_bonus, stake_cashable, seed_day, commit_sha256, data, deadline_unix_ms, created_unix_ms, updated_unix_ms)
         VALUES (?1, ?2, ?3, ?4, 'open', ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?11)",
        params![round, game, steam, node, bonus, cashable, day, commit, data.to_string(), deadline, now],
    )?;
    stake_round(
        tx,
        &RoundStake {
            round: &round,
            game,
            steam,
            node,
            request_id,
        },
        bonus,
        cashable,
        now,
    )?;
    Ok(Opened {
        round,
        day,
        seed,
        commit,
        bonus,
        cashable,
    })
}

/// Pay a round out (the house is the mint) and mark it settled.
#[allow(clippy::too_many_arguments)]
pub(crate) fn settle(
    tx: &Transaction<'_>,
    round: &str,
    steam: &str,
    stake: (i64, i64),
    payout: i64,
    data: &Value,
    seed: &[u8; 32],
    now: i64,
) -> Result<Value> {
    let (pay_bonus, pay_cashable) =
        settle_house_round(tx, round, steam, stake, payout, "bet.settle", now)?;
    tx.execute(
        "UPDATE arcade_rounds SET state = 'settled', data = ?2, updated_unix_ms = ?3 WHERE round = ?1",
        params![round, data.to_string(), now],
    )?;
    Ok(json!({
        "stake": stake.0 + stake.1,
        "payout": payout,
        "payoutBonus": pay_bonus,
        "payoutCashable": pay_cashable,
        "seed": arcade_rng::hex(seed),
    }))
}

/// An open Hi-Lo round.
struct HiLoRound {
    round: String,
    steam: String,
    node: String,
    state: String,
    stake_bonus: i64,
    stake_cashable: i64,
    seed_day: i64,
    commit: String,
    nonce: String,
    actions: Vec<HiLoAction>,
}

fn hilo_round(
    connection: &rusqlite::Connection,
    filter: &str,
    value: &str,
) -> Result<Option<HiLoRound>> {
    connection
        .query_row(
            &format!(
                "SELECT round, steam, state, stake_bonus, stake_cashable, seed_day, commit_sha256, data, node
                 FROM arcade_rounds WHERE game = 'hilo' AND {filter} ORDER BY created_unix_ms DESC LIMIT 1"
            ),
            [value],
            |row| {
                let data: String = row.get(7)?;
                let data: Value = serde_json::from_str(&data).unwrap_or(Value::Null);
                Ok(HiLoRound {
                    round: row.get(0)?,
                    steam: row.get(1)?,
                    node: row.get(8)?,
                    state: row.get(2)?,
                    stake_bonus: row.get(3)?,
                    stake_cashable: row.get(4)?,
                    seed_day: row.get(5)?,
                    commit: row.get(6)?,
                    nonce: data["nonce"].as_str().unwrap_or_default().to_string(),
                    actions: data["actions"]
                        .as_array()
                        .cloned()
                        .unwrap_or_default()
                        .iter()
                        .filter_map(|action| action.as_str().and_then(HiLoAction::parse))
                        .collect(),
                })
            },
        )
        .optional()
        .map_err(Into::into)
}

fn hilo_data(hand: &HiLo, nonce: &str) -> Value {
    json!({"rules": HILO_RULES, "nonce": nonce, "actions": hand.actions.iter().map(|action| action.name()).collect::<Vec<_>>()})
}

fn hilo_response(round: &HiLoRound, hand: &HiLo, settled: Option<Value>, wallet: Value) -> Value {
    json!({
        "schema": crate::arcade::SCHEMA,
        "game": "hilo",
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

/// Settle a Hi-Lo hand that has ended.
fn hilo_finish(
    tx: &Transaction<'_>,
    round: &HiLoRound,
    hand: &HiLo,
    seed: &[u8; 32],
    now: i64,
) -> Result<Value> {
    let stake = round.stake_bonus + round.stake_cashable;
    settle(
        tx,
        &round.round,
        &round.steam,
        (round.stake_bonus, round.stake_cashable),
        hand.payout(stake),
        &hilo_data(hand, &round.nonce),
        seed,
        now,
    )
}

/// Hi-Lo hands past their turn clock cash out (the sweeper). Returns how many.
pub(crate) fn sweep_hilo(tx: &Transaction<'_>, now: i64) -> Result<usize> {
    let stale: Vec<String> = {
        let mut statement = tx.prepare(
            "SELECT round FROM arcade_rounds WHERE game = 'hilo' AND state = 'open' AND deadline_unix_ms < ?1",
        )?;
        statement
            .query_map([now], |row| row.get(0))?
            .collect::<std::result::Result<_, _>>()?
    };
    let mut cashed = 0;
    for round in stale {
        let done = crate::arcade_games::sweep_item(tx, &round, || -> Result<bool> {
            let Some(record) = hilo_round(tx, "round = ?1", &round)? else {
                return Ok(false);
            };
            let seed = seed_of(tx, record.seed_day, &record.round, &record.nonce)?;
            let mut hand = HiLo::replay(&seed, &record.actions)
                .ok_or_else(|| ArcadeError::Corrupt(format!("hi-lo round {round}")))?;
            hand.time_out();
            hilo_finish(tx, &record, &hand, &seed, now)?;
            crate::arcade::notice(
                tx,
                &record.steam,
                "Hi-Lo: your hand cashed out on the turn clock.",
                now,
            )?;
            Ok(true)
        })?;
        if done == Some(true) {
            cashed += 1;
        }
    }
    Ok(cashed)
}

impl ArcadeStore {
    /// Klang Roulette: place up to 8 bets and spin, in one step.
    pub fn roulette_spin(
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
        let body = digest(&["roulette-spin", node, steam, &text.join(",")]);
        let tx = self
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        if let Some(response) = replayed(&tx, request_id, "roulette-spin", &body)? {
            return Ok(response);
        }
        let (settings, row) = require_available(&tx, "roulette", node)?;
        if bets.is_empty() || bets.len() > ROULETTE_MAX_BETS {
            return Err(ArcadeError::Invalid("bets"));
        }
        let mut placed = Vec::new();
        for (bet, tokens) in bets {
            let bet = RouletteBet::parse(bet).ok_or(ArcadeError::Invalid("bet"))?;
            if *tokens < 1 {
                return Err(ArcadeError::Invalid("tokens"));
            }
            // L9-14 #1: every bet within the table's maximum, before any sum.
            if *tokens > row.max_bet {
                return Err(ArcadeError::Refused("bet-range"));
            }
            placed.push((bet, *tokens));
        }
        let stake = placed
            .iter()
            .try_fold(0i64, |total, (_, tokens)| total.checked_add(*tokens))
            .ok_or(ArcadeError::Refused("bet-range"))?;
        if !(row.min_bet..=row.max_bet).contains(&stake) {
            return Err(ArcadeError::Refused("bet-range"));
        }
        let data = json!({
            "rules": ROULETTE_RULES,
            "nonce": request_id,
            "bets": placed.iter().map(|(bet, tokens)| json!({"bet": bet.name(), "tokens": tokens})).collect::<Vec<_>>(),
        });
        let opened = open_round(
            &tx, &settings, "roulette", "rl", node, steam, stake, request_id, &data, now, now,
        )?;
        let pocket = roulette_pocket(&opened.seed);
        let payout =
            roulette_payout_checked(&placed, pocket).ok_or(ArcadeError::Refused("bet-range"))?;
        let mut data = data;
        data["pocket"] = json!(pocket);
        let settled = settle(
            &tx,
            &opened.round,
            steam,
            (opened.bonus, opened.cashable),
            payout,
            &data,
            &opened.seed,
            now,
        )?;
        let response = json!({
            "schema": crate::arcade::SCHEMA,
            "game": "roulette",
            "round": opened.round,
            "nonce": request_id,
            "seedDay": opened.day,
            "commit": opened.commit,
            "bets": data["bets"],
            "pocket": pocket,
            "colour": pocket_colour(pocket),
            "winning": placed.iter().filter(|(bet, _)| bet.wins(pocket)).map(|(bet, _)| bet.name()).collect::<Vec<_>>(),
            "settled": settled,
            "wallet": wallet_json(&tx, steam, &settings, now)?,
            "replay": false,
        });
        remember(&tx, request_id, "roulette-spin", &body, &response, now)?;
        tx.commit()?;
        Ok(response)
    }

    /// Ore Reels: one spin for `stake`.
    pub fn reels_spin(
        &mut self,
        node: &str,
        steam: &str,
        stake: i64,
        request_id: &str,
        now: i64,
    ) -> Result<Value> {
        let body = digest(&["reels-spin", node, steam, &stake.to_string()]);
        let tx = self
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        if let Some(response) = replayed(&tx, request_id, "reels-spin", &body)? {
            return Ok(response);
        }
        let (settings, row) = require_available(&tx, "ore_reels", node)?;
        if !(row.min_bet..=row.max_bet).contains(&stake) {
            return Err(ArcadeError::Refused("bet-range"));
        }
        let pays = settings.ore_reels_pays.clone();
        let data = json!({"rules": REELS_RULES, "nonce": request_id, "pays": pays.to_json()});
        let opened = open_round(
            &tx,
            &settings,
            "ore_reels",
            "or",
            node,
            steam,
            stake,
            request_id,
            &data,
            now,
            now,
        )?;
        let line = reels_line(&opened.seed);
        let times = pays.pays(line);
        let mut data = data;
        data["line"] = json!(line.map(|ore| ORES[ore]));
        let settled = settle(
            &tx,
            &opened.round,
            steam,
            (opened.bonus, opened.cashable),
            stake * times,
            &data,
            &opened.seed,
            now,
        )?;
        let response = json!({
            "schema": crate::arcade::SCHEMA,
            "game": "ore_reels",
            "round": opened.round,
            "nonce": request_id,
            "seedDay": opened.day,
            "commit": opened.commit,
            "line": data["line"],
            "times": times,
            "rtp": pays.rtp(),
            "settled": settled,
            "wallet": wallet_json(&tx, steam, &settings, now)?,
            "replay": false,
        });
        remember(&tx, request_id, "reels-spin", &body, &response, now)?;
        tx.commit()?;
        Ok(response)
    }

    /// Hi-Lo: deal a hand for `stake`.
    pub fn hilo_deal(
        &mut self,
        node: &str,
        steam: &str,
        stake: i64,
        request_id: &str,
        now: i64,
    ) -> Result<Value> {
        let body = digest(&["hilo-deal", node, steam, &stake.to_string()]);
        let tx = self
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        if let Some(response) = replayed(&tx, request_id, "hilo-deal", &body)? {
            return Ok(response);
        }
        let (settings, row) = require_available(&tx, "hilo", node)?;
        if !(row.min_bet..=row.max_bet).contains(&stake) {
            return Err(ArcadeError::Refused("bet-range"));
        }
        if hilo_round(&tx, "steam = ?1 AND state = 'open'", steam)?.is_some() {
            return Err(ArcadeError::Busy("hilo-in-progress"));
        }
        let data = json!({"rules": HILO_RULES, "nonce": request_id, "actions": []});
        let opened = open_round(
            &tx,
            &settings,
            "hilo",
            "hl",
            node,
            steam,
            stake,
            request_id,
            &data,
            now + row.turn_seconds * 1000,
            now,
        )?;
        let hand = HiLo::deal(&opened.seed);
        let record = HiLoRound {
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
        };
        let response = hilo_response(
            &record,
            &hand,
            None,
            wallet_json(&tx, steam, &settings, now)?,
        );
        remember(&tx, request_id, "hilo-deal", &body, &response, now)?;
        tx.commit()?;
        Ok(response)
    }

    /// Hi-Lo: call higher or lower, or cash out.
    pub fn hilo_act(
        &mut self,
        node: &str,
        steam: &str,
        action: &str,
        request_id: &str,
        now: i64,
    ) -> Result<Value> {
        let body = digest(&["hilo-act", node, steam, action]);
        let tx = self
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        if let Some(response) = replayed(&tx, request_id, "hilo-act", &body)? {
            return Ok(response);
        }
        let action = HiLoAction::parse(action)
            .filter(|action| *action != HiLoAction::TimeOut)
            .ok_or(ArcadeError::Invalid("action"))?;
        // L9-14 #4: only while the game is open here, and from the node that dealt.
        let (settings, row) = require_available(&tx, "hilo", node)?;
        let mut record = hilo_round(&tx, "steam = ?1 AND state = 'open'", steam)?
            .ok_or(ArcadeError::NotFound("no-hilo"))?;
        if record.node != node {
            return Err(ArcadeError::Refused("not-your-node"));
        }
        let seed = seed_of(&tx, record.seed_day, &record.round, &record.nonce)?;
        let mut hand = HiLo::replay(&seed, &record.actions)
            .ok_or_else(|| ArcadeError::Corrupt(format!("hi-lo round {}", record.round)))?;
        hand.act(action).map_err(ArcadeError::Refused)?;
        record.actions = hand.actions.clone();
        tx.execute(
            "UPDATE arcade_rounds SET data = ?2, deadline_unix_ms = ?3, updated_unix_ms = ?4 WHERE round = ?1",
            params![record.round, hilo_data(&hand, &record.nonce).to_string(), now + row.turn_seconds * 1000, now],
        )?;
        let settled = if hand.end.is_some() {
            Some(hilo_finish(&tx, &record, &hand, &seed, now)?)
        } else {
            None
        };
        let response = hilo_response(
            &record,
            &hand,
            settled,
            wallet_json(&tx, steam, &settings, now)?,
        );
        remember(&tx, request_id, "hilo-act", &body, &response, now)?;
        tx.commit()?;
        Ok(response)
    }

    /// The player's open Hi-Lo hand, or the last one.
    pub fn hilo_current(&mut self, steam: &str, now: i64) -> Result<Option<Value>> {
        let tx = self
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let settings = load_settings(&tx)?;
        let Some(record) = hilo_round(&tx, "steam = ?1", steam)? else {
            return Ok(None);
        };
        let seed = seed_of(&tx, record.seed_day, &record.round, &record.nonce)?;
        let hand = HiLo::replay(&seed, &record.actions)
            .ok_or_else(|| ArcadeError::Corrupt(format!("hi-lo round {}", record.round)))?;
        let settled = (record.state != "open").then(|| json!({"seed": arcade_rng::hex(&seed)}));
        let response = hilo_response(
            &record,
            &hand,
            settled,
            wallet_json(&tx, steam, &settings, now)?,
        );
        tx.commit()?;
        Ok(Some(response))
    }
}
