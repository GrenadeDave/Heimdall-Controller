//! L8 A4, part 3: Texas hold'em (heimdall/docs/ARCADE-DESIGN.md §8.1 #3), the
//! game itself, with no ledger (the store in `arcade_tables` moves tokens).
//! Play tokens only.
//!
//! **Rules.** No-limit, 2 to 8 seats, a 52-card deck shuffled from the hand's
//! seed.
//! - Blinds: small and big. Heads-up, the button posts the small blind and acts
//!   first before the flop, last after it.
//! - A raise must be at least the last raise (the big blind at first), unless
//!   it is all-in. A short all-in raise does not reopen the betting to players
//!   who have already acted: they may only call or fold.
//! - A bet no one calls is returned to its maker.
//! - Side pots: each all-in level makes a pot that only players who put in
//!   that much can win. A tied pot is split evenly; odd chips go one each to the
//!   winners nearest the button's left.
//! - Rake: the owner's percentage of each pot (default 5 %), capped per hand,
//!   and only once the flop has been dealt ("no flop, no drop").
//! - A seat that misses its turn clock checks if it can and folds if not; two
//!   missed turns in a row sit it out until it comes back.
//!
//! **Free and bought tokens** (§3.2). Each stack keeps its `(bonus,
//! cashable)` split, and chips put into the pot leave a stack in its own
//! ratio. The pot keeps the combined split; every award (and the rake) takes
//! its share of what is left in the pot's ratio, the cashable part rounded
//! down, and the last takes exactly what remains. So bought tokens are never
//! created, and a free-token player who loses moves free tokens, never bought
//! ones.

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

pub const HOLDEM_RULES: &str = "holdem/1";
pub const MAX_SEATS: usize = 8;
/// Missed turns in a row that sit a player out.
pub const MISSES_TO_SIT_OUT: u32 = 2;

// ---- cards and hand ranking ----------------------------------------------------------

/// 2 to 14 (ace high).
pub fn rank(card: u8) -> u8 {
    card % 13 + 2
}

pub fn suit(card: u8) -> u8 {
    card / 13
}

pub fn card_text(card: u8) -> String {
    let rank = match rank(card) {
        10 => "T".to_string(),
        11 => "J".to_string(),
        12 => "Q".to_string(),
        13 => "K".to_string(),
        14 => "A".to_string(),
        number => number.to_string(),
    };
    format!("{rank}{}", ["s", "h", "d", "c"][usize::from(suit(card))])
}

pub const CATEGORIES: [&str; 9] = [
    "high card",
    "a pair",
    "two pair",
    "three of a kind",
    "a straight",
    "a flush",
    "a full house",
    "four of a kind",
    "a straight flush",
];

/// A five-card hand's value: the category in the top bits, then the ranks
/// that break ties, most important first. A bigger number wins.
pub fn eval5(cards: &[u8; 5]) -> u32 {
    let mut ranks: Vec<u8> = cards.iter().map(|card| rank(*card)).collect();
    ranks.sort_unstable_by(|a, b| b.cmp(a));
    let flush = cards.iter().all(|card| suit(*card) == suit(cards[0]));
    let mut distinct = ranks.clone();
    distinct.dedup();
    let straight_high = if distinct.len() == 5 && ranks[0] - ranks[4] == 4 {
        Some(ranks[0])
    } else if distinct == [14, 5, 4, 3, 2] {
        Some(5)
    } else {
        None
    };
    // Groups by (count, rank), biggest first.
    let mut groups: Vec<(u8, u8)> = distinct
        .iter()
        .map(|r| (ranks.iter().filter(|x| *x == r).count() as u8, *r))
        .collect();
    groups.sort_unstable_by(|a, b| b.cmp(a));
    let order: Vec<u8> = groups.iter().map(|(_, r)| *r).collect();
    let (category, tie) = match (
        straight_high,
        flush,
        groups[0].0,
        groups.get(1).map(|g| g.0),
    ) {
        (Some(high), true, _, _) => (8, vec![high]),
        (_, _, 4, _) => (7, order),
        (_, _, 3, Some(2)) => (6, order),
        (_, true, _, _) => (5, ranks.clone()),
        (Some(high), false, _, _) => (4, vec![high]),
        (_, _, 3, _) => (3, order),
        (_, _, 2, Some(2)) => (2, order),
        (_, _, 2, _) => (1, order),
        _ => (0, ranks.clone()),
    };
    let mut value = category << 20;
    for (index, r) in tie.iter().enumerate().take(5) {
        value |= u32::from(*r) << (16 - 4 * index as u32);
    }
    value
}

/// The best five of up to seven cards.
pub fn best(cards: &[u8]) -> u32 {
    let n = cards.len();
    let mut top = 0;
    for a in 0..n {
        for b in a + 1..n {
            for c in b + 1..n {
                for d in c + 1..n {
                    for e in d + 1..n {
                        top = top.max(eval5(&[cards[a], cards[b], cards[c], cards[d], cards[e]]));
                    }
                }
            }
        }
    }
    top
}

pub fn category_name(value: u32) -> &'static str {
    CATEGORIES[(value >> 20) as usize]
}

// ---- free and bought tokens ----------------------------------------------------------

/// Tokens split into free (bonus) and bought (cashable).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Chips {
    pub bonus: i64,
    pub cashable: i64,
}

impl Chips {
    pub fn total(&self) -> i64 {
        self.bonus + self.cashable
    }

    /// `amount` out of these chips in their own ratio (the cashable part
    /// rounded down). The caller makes sure `amount <= total`.
    pub fn take(&mut self, amount: i64) -> Chips {
        let total = self.total();
        let cashable = if total == 0 {
            0
        } else {
            amount * self.cashable / total
        };
        let part = Chips {
            bonus: amount - cashable,
            cashable,
        };
        self.bonus -= part.bonus;
        self.cashable -= part.cashable;
        part
    }

    pub fn add(&mut self, other: Chips) {
        self.bonus += other.bonus;
        self.cashable += other.cashable;
    }
}

// ---- the table -----------------------------------------------------------------------

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Seat {
    pub steam: String,
    pub stack: Chips,
    /// Out of the coming hands (missed turns, or by choice) until back.
    pub sitting_out: bool,
    pub missed: u32,
    // This hand:
    pub in_hand: bool,
    pub folded: bool,
    pub all_in: bool,
    pub acted: bool,
    pub bet: i64,
    pub committed: i64,
    pub hole: Vec<u8>,
}

impl Seat {
    pub fn new(steam: &str, stack: Chips) -> Self {
        Seat {
            steam: steam.to_string(),
            stack,
            sitting_out: false,
            missed: 0,
            in_hand: false,
            folded: false,
            all_in: false,
            acted: false,
            bet: 0,
            committed: 0,
            hole: Vec::new(),
        }
    }

    fn live(&self) -> bool {
        self.in_hand && !self.folded
    }

    fn can_act(&self) -> bool {
        self.live() && !self.all_in
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Street {
    Preflop,
    Flop,
    Turn,
    River,
}

impl Street {
    /// The street's name on the wire (views and `stale-action` checks; L9-17 C).
    pub fn name(self) -> &'static str {
        match self {
            Street::Preflop => "preflop",
            Street::Flop => "flop",
            Street::Turn => "turn",
            Street::River => "river",
        }
    }
}

/// What a finished hand paid.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Award {
    pub seat: usize,
    pub steam: String,
    pub chips: Chips,
    /// `"pot"` (a pot won at showdown or uncontested), or `"returned"` (an uncalled bet).
    pub kind: String,
    /// The hand that won it, once shown.
    pub hand: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Finished {
    pub number: u64,
    pub board: Vec<u8>,
    pub awards: Vec<Award>,
    pub rake: Chips,
    /// Hole cards shown at showdown: (seat, steam, cards).
    pub shown: Vec<(usize, String, Vec<u8>)>,
    /// Chips each seat put in this hand.
    pub committed: Vec<(String, i64)>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Hand {
    pub number: u64,
    pub deck: Vec<u8>,
    pub next_card: usize,
    pub board: Vec<u8>,
    pub street: Street,
    pub to_act: Option<usize>,
    pub current_bet: i64,
    pub min_raise: i64,
    pub pot: Chips,
    pub actions: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Table {
    pub small_blind: i64,
    pub big_blind: i64,
    /// Rake in percent of each pot, and its cap per hand, in tokens.
    pub rake_percent: i64,
    pub rake_cap: i64,
    pub seats: Vec<Option<Seat>>,
    pub button: usize,
    pub hand: Option<Hand>,
    pub hands_played: u64,
    pub last: Option<Finished>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Action {
    Fold,
    Check,
    Call,
    /// Raise (or bet) to this total for the street.
    RaiseTo(i64),
    AllIn,
}

impl Action {
    /// `fold`, `check`, `call`, `allin`, `raise:<to>` (`bet:<to>` too).
    pub fn parse(text: &str) -> Option<Self> {
        match text {
            "fold" => Some(Self::Fold),
            "check" => Some(Self::Check),
            "call" => Some(Self::Call),
            "allin" => Some(Self::AllIn),
            _ => {
                let (verb, to) = text.split_once(':')?;
                if verb != "raise" && verb != "bet" {
                    return None;
                }
                let to: i64 = to.parse().ok().filter(|to| *to > 0)?;
                Some(Self::RaiseTo(to))
            }
        }
    }

    pub fn text(&self) -> String {
        match self {
            Self::Fold => "fold".into(),
            Self::Check => "check".into(),
            Self::Call => "call".into(),
            Self::AllIn => "allin".into(),
            Self::RaiseTo(to) => format!("raise:{to}"),
        }
    }
}

impl Table {
    pub fn new(
        small_blind: i64,
        big_blind: i64,
        rake_percent: i64,
        rake_cap: i64,
        seats: usize,
    ) -> Self {
        Table {
            small_blind,
            big_blind,
            rake_percent,
            rake_cap,
            seats: vec![None; seats.clamp(2, MAX_SEATS)],
            button: 0,
            hand: None,
            hands_played: 0,
            last: None,
        }
    }

    pub fn seat_of(&self, steam: &str) -> Option<usize> {
        self.seats
            .iter()
            .position(|seat| seat.as_ref().is_some_and(|seat| seat.steam == steam))
    }

    /// Seats that can play the next hand: present, not sitting out, with at
    /// least a big blind.
    pub fn ready(&self) -> Vec<usize> {
        (0..self.seats.len())
            .filter(|index| {
                self.seats[*index]
                    .as_ref()
                    .is_some_and(|seat| !seat.sitting_out && seat.stack.total() >= self.big_blind)
            })
            .collect()
    }

    fn seat(&self, index: usize) -> &Seat {
        self.seats[index]
            .as_ref()
            .expect("a seat in play is occupied")
    }

    fn seat_mut(&mut self, index: usize) -> &mut Seat {
        self.seats[index]
            .as_mut()
            .expect("a seat in play is occupied")
    }

    /// The next seat after `from` (going left) that satisfies `test`.
    fn next_seat(&self, from: usize, test: impl Fn(&Seat) -> bool) -> Option<usize> {
        let n = self.seats.len();
        (1..=n)
            .map(|step| (from + step) % n)
            .find(|index| self.seats[*index].as_ref().is_some_and(&test))
    }

    /// Start a hand with `deck` (52 cards, already shuffled from the hand's
    /// seed). `false` when fewer than two seats are ready.
    pub fn start_hand(&mut self, deck: Vec<u8>) -> bool {
        if self.hand.is_some() || self.ready().len() < 2 {
            return false;
        }
        let ready = self.ready();
        for index in 0..self.seats.len() {
            if let Some(seat) = self.seats[index].as_mut() {
                let playing = ready.contains(&index);
                seat.in_hand = playing;
                seat.folded = false;
                seat.all_in = false;
                seat.acted = false;
                seat.bet = 0;
                seat.committed = 0;
                seat.hole = Vec::new();
            }
        }
        self.hands_played += 1;
        // The button moves to the next seat in the hand.
        let button = if self.hands_played == 1 {
            ready[0]
        } else {
            self.next_seat(self.button, |seat| seat.in_hand)
                .unwrap_or(ready[0])
        };
        self.button = button;
        let heads_up = ready.len() == 2;
        let small = if heads_up {
            button
        } else {
            self.next_seat(button, |seat| seat.in_hand)
                .expect("two seats in hand")
        };
        let big = self
            .next_seat(small, |seat| seat.in_hand)
            .expect("two seats in hand");
        self.hand = Some(Hand {
            number: self.hands_played,
            deck,
            next_card: 0,
            board: Vec::new(),
            street: Street::Preflop,
            to_act: None,
            current_bet: 0,
            min_raise: self.big_blind,
            pot: Chips::default(),
            actions: Vec::new(),
        });
        // Two hole cards each, one at a time from the small blind.
        for _ in 0..2 {
            let mut index = small;
            loop {
                let card = self.draw();
                self.seat_mut(index).hole.push(card);
                index = self
                    .next_seat(index, |seat| seat.in_hand)
                    .expect("two seats");
                if index == small {
                    break;
                }
            }
        }
        self.put_in(small, self.small_blind);
        self.put_in(big, self.big_blind);
        let hand = self.hand.as_mut().expect("just started");
        hand.current_bet = self.big_blind;
        // First to act: left of the big blind (heads-up: the button, who is the small blind).
        let first = self.next_seat(big, |seat| seat.can_act());
        self.hand.as_mut().expect("just started").to_act = first;
        self.settle_if_done();
        true
    }

    fn draw(&mut self) -> u8 {
        let hand = self.hand.as_mut().expect("a hand is on");
        let card = hand.deck[hand.next_card];
        hand.next_card += 1;
        card
    }

    /// Move up to `amount` from a seat's stack into the pot (all-in when it
    /// runs out). Returns what went in.
    fn put_in(&mut self, index: usize, amount: i64) -> i64 {
        let seat = self.seat_mut(index);
        let amount = amount.min(seat.stack.total());
        let chips = seat.stack.take(amount);
        seat.bet += amount;
        seat.committed += amount;
        if seat.stack.total() == 0 {
            seat.all_in = true;
        }
        self.hand.as_mut().expect("a hand is on").pot.add(chips);
        amount
    }

    /// What `steam` may do now (empty when it is not their turn).
    pub fn legal(&self, steam: &str) -> Vec<&'static str> {
        let Some(hand) = &self.hand else {
            return Vec::new();
        };
        let Some(index) = hand.to_act else {
            return Vec::new();
        };
        let seat = self.seat(index);
        if seat.steam != steam {
            return Vec::new();
        }
        let mut legal = vec!["fold"];
        if seat.bet == hand.current_bet {
            legal.push("check");
        } else {
            legal.push("call");
        }
        let reach = seat.bet + seat.stack.total();
        if !seat.acted && reach > hand.current_bet {
            legal.push("raise");
        }
        // All-in: a raise when raising is open, or a call for what is left.
        if !seat.acted || reach <= hand.current_bet {
            legal.push("allin");
        }
        legal
    }

    /// The seat to act plays `action`.
    pub fn act(&mut self, steam: &str, action: Action) -> std::result::Result<(), &'static str> {
        let hand = self.hand.as_ref().ok_or("no-hand")?;
        let index = hand.to_act.ok_or("no-hand")?;
        if self.seat(index).steam != steam {
            return Err("not-your-turn");
        }
        let current = hand.current_bet;
        let min_raise = hand.min_raise;
        let seat = self.seat(index).clone();
        let to_call = current - seat.bet;
        let reach = seat.bet + seat.stack.total();
        // All-in is a raise when it goes past the bet, else a call for what is left.
        let raise_to = match action {
            Action::RaiseTo(to) => Some(to),
            Action::AllIn if reach > current => Some(reach),
            _ => None,
        };
        match action {
            _ if raise_to.is_some() => {
                let to = raise_to.unwrap_or(reach);
                if to > reach {
                    return Err("not-enough-chips");
                }
                if to <= current {
                    return Err("raise-too-small");
                }
                let all_in = to == reach;
                if seat.acted && seat.bet < current {
                    // A short all-in raise didn't reopen the betting for this seat.
                    return Err("cannot-raise");
                }
                if to - current < min_raise && !all_in {
                    return Err("raise-too-small");
                }
                self.put_in(index, to - seat.bet);
                let full = to - current >= min_raise;
                let hand = self.hand.as_mut().expect("a hand is on");
                hand.current_bet = to;
                if full {
                    hand.min_raise = to - current;
                    // A full raise reopens the betting for everyone else.
                    for other in 0..self.seats.len() {
                        if other != index
                            && let Some(seat) = self.seats[other].as_mut()
                        {
                            seat.acted = false;
                        }
                    }
                }
            }
            Action::Fold => {
                self.seat_mut(index).folded = true;
            }
            Action::Check => {
                if to_call != 0 {
                    return Err("cannot-check");
                }
            }
            Action::Call => {
                if to_call == 0 {
                    return Err("nothing-to-call");
                }
                self.put_in(index, to_call);
            }
            Action::AllIn => {
                // All-in for no more than a call.
                self.put_in(index, to_call.min(seat.stack.total()));
            }
            Action::RaiseTo(_) => unreachable!("a raise is handled first"),
        }
        let seat = self.seat_mut(index);
        seat.acted = true;
        seat.missed = 0;
        self.hand
            .as_mut()
            .expect("a hand is on")
            .actions
            .push(format!("{}:{}", index, action.text()));
        self.advance(index);
        Ok(())
    }

    /// The turn clock ran out for the seat to act: check if it can, else fold.
    pub fn time_out(&mut self) -> Option<String> {
        let hand = self.hand.as_ref()?;
        let index = hand.to_act?;
        let seat = self.seat(index).clone();
        let action = if seat.bet == hand.current_bet {
            Action::Check
        } else {
            Action::Fold
        };
        self.act(&seat.steam, action).ok()?;
        // `act` clears the count (a player's own move); a timed-out move adds
        // one to what it was before.
        let before = seat.missed;
        let seat = self.seat_mut(index);
        seat.missed = before + 1;
        if seat.missed >= MISSES_TO_SIT_OUT {
            seat.sitting_out = true;
        }
        Some(seat.steam.clone())
    }

    /// After an action: the next seat to act, or the next street, or the end.
    fn advance(&mut self, from: usize) {
        let live = (0..self.seats.len())
            .filter(|index| self.seats[*index].as_ref().is_some_and(Seat::live))
            .count();
        if live <= 1 {
            self.finish();
            return;
        }
        let current = self.hand.as_ref().expect("a hand is on").current_bet;
        let next = self.next_seat(from, |seat| {
            seat.can_act() && (!seat.acted || seat.bet < current)
        });
        match next {
            Some(index) => self.hand.as_mut().expect("a hand is on").to_act = Some(index),
            None => self.next_street(),
        }
    }

    fn next_street(&mut self) {
        for seat in self.seats.iter_mut().flatten() {
            seat.bet = 0;
            seat.acted = false;
        }
        let street = self.hand.as_ref().expect("a hand is on").street;
        let deal = match street {
            Street::Preflop => 3,
            Street::Flop | Street::Turn => 1,
            Street::River => {
                self.finish();
                return;
            }
        };
        for _ in 0..deal {
            let card = self.draw();
            self.hand.as_mut().expect("a hand is on").board.push(card);
        }
        let big_blind = self.big_blind;
        let hand = self.hand.as_mut().expect("a hand is on");
        hand.street = match street {
            Street::Preflop => Street::Flop,
            Street::Flop => Street::Turn,
            _ => Street::River,
        };
        hand.current_bet = 0;
        hand.min_raise = big_blind;
        // No more betting once at most one player can act: run the board out.
        let can_act = self
            .seats
            .iter()
            .flatten()
            .filter(|seat| seat.can_act())
            .count();
        if can_act <= 1 {
            self.next_street();
            return;
        }
        let first = self.next_seat(self.button, Seat::can_act);
        self.hand.as_mut().expect("a hand is on").to_act = first;
    }

    /// Before anyone acts (a hand where the blinds put everyone all-in).
    fn settle_if_done(&mut self) {
        let hand = self.hand.as_ref().expect("a hand is on");
        let current = hand.current_bet;
        let can_act: Vec<usize> = (0..self.seats.len())
            .filter(|index| self.seats[*index].as_ref().is_some_and(Seat::can_act))
            .collect();
        let waiting = can_act
            .iter()
            .any(|index| self.seat(*index).bet < current || can_act.len() > 1);
        if !waiting {
            self.next_street();
        }
    }

    /// Showdown (or the last player standing): uncalled bets back, pots by
    /// all-in level, the rake, ties split.
    fn finish(&mut self) {
        let mut hand = self.hand.take().expect("a hand is on");
        let n = self.seats.len();
        let mut awards: Vec<Award> = Vec::new();
        let mut committed: Vec<i64> = (0..n)
            .map(|index| self.seats[index].as_ref().map_or(0, |seat| seat.committed))
            .collect();
        let live: Vec<usize> = (0..n)
            .filter(|index| self.seats[*index].as_ref().is_some_and(Seat::live))
            .collect();
        // An uncalled bet goes back: the top committer gets back what no one matched.
        let top = (0..n)
            .max_by_key(|index| (committed[*index], *index))
            .expect("seats");
        let second = (0..n)
            .filter(|index| *index != top)
            .map(|index| committed[index])
            .max()
            .unwrap_or(0);
        if committed[top] > second {
            let back = committed[top] - second;
            committed[top] = second;
            let chips = share(&mut hand.pot, back, false);
            let seat = self.seat_mut(top);
            seat.stack.add(chips);
            awards.push(Award {
                seat: top,
                steam: seat.steam.clone(),
                chips,
                kind: "returned".into(),
                hand: None,
            });
        }
        let showdown = live.len() > 1;
        let values: Vec<u32> = (0..n)
            .map(|index| {
                if showdown && live.contains(&index) {
                    let mut cards = self.seat(index).hole.clone();
                    cards.extend_from_slice(&hand.board);
                    best(&cards)
                } else {
                    0
                }
            })
            .collect();
        // Pots by level: each live player's commitment is a level.
        let mut levels: Vec<i64> = live.iter().map(|index| committed[*index]).collect();
        levels.sort_unstable();
        levels.dedup();
        let mut pots: Vec<(i64, Vec<usize>)> = Vec::new();
        let mut below = 0;
        for level in levels {
            let amount: i64 = committed
                .iter()
                .map(|put| put.min(&level) - put.min(&below))
                .sum();
            let eligible: Vec<usize> = live
                .iter()
                .copied()
                .filter(|index| committed[*index] >= level)
                .collect();
            if amount > 0 {
                pots.push((amount, eligible));
            }
            below = level;
        }
        // Folded players' chips above the top level belong to the last pot.
        let counted: i64 = pots.iter().map(|(amount, _)| amount).sum();
        let total: i64 = committed.iter().sum();
        if let Some(last) = pots.last_mut() {
            last.0 += total - counted;
        }
        // The rake, once a flop is seen, from the first pots on.
        let mut rake_left = if hand.board.len() >= 3 {
            (total * self.rake_percent / 100).min(self.rake_cap).max(0)
        } else {
            0
        };
        let mut rake = Chips::default();
        for pot in &mut pots {
            let taken = rake_left.min(pot.0);
            pot.0 -= taken;
            rake_left -= taken;
        }
        let rake_total: i64 = if hand.board.len() >= 3 {
            (total * self.rake_percent / 100)
                .min(self.rake_cap)
                .max(0)
                .min(total)
        } else {
            0
        };
        if rake_total > 0 {
            rake = share(&mut hand.pot, rake_total, false);
        }
        let pot_count = pots.len();
        for (pot_index, (amount, eligible)) in pots.into_iter().enumerate() {
            if amount == 0 {
                continue;
            }
            let top_value = eligible
                .iter()
                .map(|index| values[*index])
                .max()
                .unwrap_or(0);
            let winners: Vec<usize> = eligible
                .into_iter()
                .filter(|index| values[*index] == top_value)
                .collect();
            // Odd chips: one each, from the button's left.
            let mut ordered = Vec::new();
            for step in 1..=n {
                let index = (self.button + step) % n;
                if winners.contains(&index) {
                    ordered.push(index);
                }
            }
            let each = amount / ordered.len() as i64;
            let odd = amount % ordered.len() as i64;
            for (position, index) in ordered.iter().enumerate() {
                let won = each + i64::from((position as i64) < odd);
                let last = pot_index + 1 == pot_count && position + 1 == ordered.len();
                let chips = share(&mut hand.pot, won, last);
                let seat = self.seat_mut(*index);
                seat.stack.add(chips);
                awards.push(Award {
                    seat: *index,
                    steam: seat.steam.clone(),
                    chips,
                    kind: "pot".into(),
                    hand: showdown.then(|| category_name(values[*index]).to_string()),
                });
            }
        }
        let shown = if showdown {
            live.iter()
                .map(|index| {
                    (
                        *index,
                        self.seat(*index).steam.clone(),
                        self.seat(*index).hole.clone(),
                    )
                })
                .collect()
        } else {
            Vec::new()
        };
        let committed_by: Vec<(String, i64)> = (0..n)
            .filter_map(|index| {
                self.seats[index]
                    .as_ref()
                    .filter(|seat| seat.in_hand)
                    .map(|seat| (seat.steam.clone(), seat.committed))
            })
            .collect();
        for seat in self.seats.iter_mut().flatten() {
            seat.in_hand = false;
            seat.bet = 0;
            seat.acted = false;
        }
        self.last = Some(Finished {
            number: hand.number,
            board: hand.board,
            awards,
            rake,
            shown,
            committed: committed_by,
        });
    }

    /// Chips on the table: every stack and the pot.
    pub fn chips(&self) -> Chips {
        let mut total = Chips::default();
        for seat in self.seats.iter().flatten() {
            total.add(seat.stack);
        }
        if let Some(hand) = &self.hand {
            total.add(hand.pot);
        }
        total
    }

    /// What `viewer` may see: the board, every seat's stack and bets, their
    /// own hole cards and nobody else's (until shown at a showdown).
    pub fn view(&self, viewer: Option<&str>) -> Value {
        let hand = self.hand.as_ref();
        let seats: Vec<Value> = self
            .seats
            .iter()
            .enumerate()
            .map(|(index, seat)| match seat {
                None => json!({"seat": index, "empty": true}),
                Some(seat) => {
                    let mine = viewer == Some(seat.steam.as_str());
                    json!({
                        "seat": index,
                        "steam": seat.steam,
                        "stack": seat.stack.total(),
                        "sittingOut": seat.sitting_out,
                        "inHand": seat.in_hand,
                        "folded": seat.folded,
                        "allIn": seat.all_in,
                        "bet": seat.bet,
                        "hole": if mine && seat.in_hand { seat.hole.iter().map(|card| card_text(*card)).collect::<Vec<_>>() } else { Vec::new() },
                        "button": index == self.button,
                        "toAct": hand.and_then(|hand| hand.to_act) == Some(index),
                    })
                }
            })
            .collect();
        json!({
            "rules": HOLDEM_RULES,
            "smallBlind": self.small_blind,
            "bigBlind": self.big_blind,
            "rakePercent": self.rake_percent,
            "rakeCap": self.rake_cap,
            "seats": seats,
            "hand": hand.map(|hand| json!({
                "number": hand.number,
                "street": hand.street.name(),
                "board": hand.board.iter().map(|card| card_text(*card)).collect::<Vec<_>>(),
                "pot": hand.pot.total(),
                "currentBet": hand.current_bet,
                "minRaise": hand.min_raise,
            })),
            "legal": viewer.map(|steam| self.legal(steam)).unwrap_or_default(),
            "last": self.last.as_ref().map(|last| json!({
                "number": last.number,
                "board": last.board.iter().map(|card| card_text(*card)).collect::<Vec<_>>(),
                "awards": last.awards.iter().map(|award| json!({"seat": award.seat, "steam": award.steam, "tokens": award.chips.total(), "kind": award.kind, "hand": award.hand})).collect::<Vec<_>>(),
                "rake": last.rake.total(),
                "shown": last.shown.iter().map(|(seat, steam, cards)| json!({"seat": seat, "steam": steam, "cards": cards.iter().map(|card| card_text(*card)).collect::<Vec<_>>()})).collect::<Vec<_>>(),
            })),
        })
    }
}

/// `amount` out of the pot in the pot's ratio; `last` takes exactly what is left.
fn share(pot: &mut Chips, amount: i64, last: bool) -> Chips {
    if last && amount == pot.total() {
        let all = *pot;
        *pot = Chips::default();
        return all;
    }
    pot.take(amount.min(pot.total()))
}
