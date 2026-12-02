//! L8 A2: blackjack, the owner's rules (heimdall/docs/ARCADE-DESIGN.md §8.1 #1).
//!
//! - A fresh 4-deck shoe for every hand, shuffled from the round's seed
//!   (`arcade_rng`), so a hand is reproducible from (seed, actions) and no
//!   shoe carries over between hands.
//! - Deal: player, dealer up card, player, dealer hole card. No peek.
//! - Player: hit or stand. Over 21 loses at once.
//! - Dealer draws to 17 and stands on every 17, soft 17 included.
//! - Higher total wins even money; equal totals push.
//! - Fixes to the owner's script (design §8.2): a natural pays 3:2, and a
//!   natural against a dealer natural is a push.
//!
//! Payouts are whole tokens: a natural returns `stake + floor(3 × stake / 2)`.
//! The time-out action is stand.

use crate::arcade_rng::ChaCha;
use serde_json::{Value, json};

pub const DECKS: usize = 4;
pub const RULES_VERSION: &str = "blackjack/1";

/// A card is `0..52`: rank `card % 13` (0 = ace … 12 = king), suit `card / 13`.
pub type Card = u8;

pub fn points(card: Card) -> u32 {
    match card % 13 {
        0 => 1,
        rank @ 1..=9 => u32::from(rank) + 1,
        _ => 10,
    }
}

/// `(total, soft)`: an ace counts 11 when that does not bust the hand.
pub fn total(cards: &[Card]) -> (u32, bool) {
    let hard: u32 = cards.iter().map(|card| points(*card)).sum();
    let has_ace = cards.iter().any(|card| card % 13 == 0);
    if has_ace && hard + 10 <= 21 {
        (hard + 10, true)
    } else {
        (hard, false)
    }
}

pub fn natural(cards: &[Card]) -> bool {
    cards.len() == 2 && total(cards).0 == 21
}

pub fn card_text(card: Card) -> String {
    const RANKS: [&str; 13] = [
        "A", "2", "3", "4", "5", "6", "7", "8", "9", "10", "J", "Q", "K",
    ];
    const SUITS: [&str; 4] = ["h", "d", "c", "s"];
    format!(
        "{}{}",
        RANKS[usize::from(card % 13)],
        SUITS[usize::from(card / 13)]
    )
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Action {
    Hit,
    Stand,
}

impl Action {
    pub fn parse(text: &str) -> Option<Self> {
        match text {
            "hit" => Some(Self::Hit),
            "stand" => Some(Self::Stand),
            _ => None,
        }
    }
    pub fn name(self) -> &'static str {
        match self {
            Self::Hit => "hit",
            Self::Stand => "stand",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Result {
    PlayerNatural,
    BothNatural,
    PlayerBust,
    DealerBust,
    PlayerHigher,
    DealerHigher,
    Push,
}

impl Result {
    pub fn name(self) -> &'static str {
        match self {
            Self::PlayerNatural => "blackjack",
            Self::BothNatural => "push-blackjacks",
            Self::PlayerBust => "bust",
            Self::DealerBust => "dealer-bust",
            Self::PlayerHigher => "win",
            Self::DealerHigher => "lose",
            Self::Push => "push",
        }
    }

    /// What the stake returns: 0 = lost, `stake` = pushed.
    pub fn payout(self, stake: i64) -> i64 {
        match self {
            Self::PlayerNatural => stake + stake * 3 / 2,
            Self::DealerBust | Self::PlayerHigher => stake * 2,
            Self::BothNatural | Self::Push => stake,
            Self::PlayerBust | Self::DealerHigher => 0,
        }
    }
}

/// One hand, rebuilt from its seed and the player's actions.
#[derive(Clone, Debug)]
pub struct Hand {
    shoe: Vec<Card>,
    next: usize,
    pub player: Vec<Card>,
    pub dealer: Vec<Card>,
    pub actions: Vec<Action>,
    pub result: Option<Result>,
}

impl Hand {
    pub fn deal(seed: &[u8; 32]) -> Hand {
        let mut shoe: Vec<Card> = (0..DECKS * 52).map(|index| (index % 52) as Card).collect();
        ChaCha::from_seed(seed).shuffle(&mut shoe);
        let mut hand = Hand {
            shoe,
            next: 0,
            player: Vec::new(),
            dealer: Vec::new(),
            actions: Vec::new(),
            result: None,
        };
        let a = hand.draw();
        let up = hand.draw();
        let b = hand.draw();
        let hole = hand.draw();
        hand.player = vec![a, b];
        hand.dealer = vec![up, hole];
        // A player natural is settled at once (fixed): the hole card decides 3:2 or push.
        if natural(&hand.player) {
            hand.result = Some(if natural(&hand.dealer) {
                Result::BothNatural
            } else {
                Result::PlayerNatural
            });
        }
        hand
    }

    /// Replays `actions` on a fresh deal; `None` if one is not legal.
    pub fn replay(seed: &[u8; 32], actions: &[Action]) -> Option<Hand> {
        let mut hand = Hand::deal(seed);
        for action in actions {
            hand.act(*action).ok()?;
        }
        Some(hand)
    }

    fn draw(&mut self) -> Card {
        let card = self.shoe[self.next];
        self.next += 1;
        card
    }

    pub fn settled(&self) -> bool {
        self.result.is_some()
    }

    pub fn act(&mut self, action: Action) -> std::result::Result<(), &'static str> {
        if self.settled() {
            return Err("hand-settled");
        }
        self.actions.push(action);
        match action {
            Action::Hit => {
                let card = self.draw();
                self.player.push(card);
                if total(&self.player).0 > 21 {
                    self.result = Some(Result::PlayerBust);
                }
            }
            Action::Stand => self.dealer_plays(),
        }
        Ok(())
    }

    fn dealer_plays(&mut self) {
        while total(&self.dealer).0 < 17 {
            let card = self.draw();
            self.dealer.push(card);
        }
        let dealer = total(&self.dealer).0;
        let player = total(&self.player).0;
        self.result = Some(if dealer > 21 {
            Result::DealerBust
        } else if player > dealer {
            Result::PlayerHigher
        } else if dealer > player {
            Result::DealerHigher
        } else {
            Result::Push
        });
    }

    /// What the player may see: the hole card stays hidden until the hand is settled.
    pub fn view(&self) -> Value {
        let cards = |hand: &[Card]| hand.iter().map(|card| card_text(*card)).collect::<Vec<_>>();
        let dealer: Vec<String> = if self.settled() {
            cards(&self.dealer)
        } else {
            vec![card_text(self.dealer[0]), "??".into()]
        };
        let dealer_total = if self.settled() {
            total(&self.dealer).0
        } else {
            total(&self.dealer[..1]).0
        };
        json!({
            "player": cards(&self.player),
            "playerTotal": total(&self.player).0,
            "dealer": dealer,
            "dealerTotal": dealer_total,
            "actions": self.actions.iter().map(|action| action.name()).collect::<Vec<_>>(),
            "result": self.result.map(Result::name),
            "legal": if self.settled() { vec![] } else { vec!["hit", "stand"] },
        })
    }
}

/// The reference player for the RTP figure: hit/stand basic strategy for
/// these rules (no double, no split). Not shown to players; only the tests
/// and the published house edge use it.
pub fn reference_hits(player: &[Card], dealer_up: Card) -> bool {
    let (sum, soft) = total(player);
    let up = points(dealer_up);
    let up = if up == 1 { 11 } else { up };
    if soft {
        return sum <= 17 || (sum == 18 && up >= 9);
    }
    match sum {
        0..=11 => true,
        12 => !(4..=6).contains(&up),
        13..=16 => up >= 7,
        _ => false,
    }
}

/// The exact expected return (payout ÷ stake) of one hand under these rules
/// with the reference player, from a fresh 4-deck shoe. Exact over every card
/// sequence, using the shoe's composition (draws without replacement); the
/// order of the deal doesn't matter, so the hole card is drawn when the
/// dealer plays. Computed once (a few seconds in a debug build).
pub fn exact_return(stake: i64) -> f64 {
    let mut shoe = [0u32; 10];
    for (index, count) in shoe.iter_mut().enumerate() {
        *count = if index == 9 {
            16 * DECKS as u32
        } else {
            4 * DECKS as u32
        };
    }
    let mut dealer_memo = std::collections::HashMap::new();
    let mut expected = 0.0;
    // Player card 1, dealer up card, player card 2 (ranks 1..=10 as indexes 0..=9).
    for a in 0..10 {
        let Some(pa) = take(&mut shoe, a) else {
            continue;
        };
        for up in 0..10 {
            let Some(pu) = take(&mut shoe, up) else {
                continue;
            };
            for b in 0..10 {
                let Some(pb) = take(&mut shoe, b) else {
                    continue;
                };
                expected +=
                    pa * pu * pb * play_out(&mut shoe, &[a, b], up, stake, &mut dealer_memo);
                put(&mut shoe, b);
            }
            put(&mut shoe, up);
        }
        put(&mut shoe, a);
    }
    expected / stake as f64
}

fn left(shoe: &[u32; 10]) -> u32 {
    shoe.iter().sum()
}

/// Probability of drawing rank `index`, and removes it; `None` (nothing
/// removed) when none of that rank is left.
fn take(shoe: &mut [u32; 10], index: usize) -> Option<f64> {
    if shoe[index] == 0 {
        return None;
    }
    let p = f64::from(shoe[index]) / f64::from(left(shoe));
    shoe[index] -= 1;
    Some(p)
}

fn put(shoe: &mut [u32; 10], index: usize) {
    shoe[index] += 1;
}

/// A card of rank index `index` (0 = ace … 9 = ten-value) as a `Card`.
fn as_card(index: usize) -> Card {
    index as Card
}

fn sum_of(ranks: &[usize]) -> (u32, bool) {
    let cards: Vec<Card> = ranks.iter().map(|rank| as_card(*rank)).collect();
    total(&cards)
}

/// Expected payout of the player's hand from here, with the reference player.
fn play_out(
    shoe: &mut [u32; 10],
    player: &[usize],
    up: usize,
    stake: i64,
    memo: &mut DealerMemo,
) -> f64 {
    let cards: Vec<Card> = player.iter().map(|rank| as_card(*rank)).collect();
    if player.len() == 2 && natural(&cards) {
        // Settled at once: the hole card decides between 3:2 and a push.
        let all = f64::from(left(shoe));
        let p_dealer_natural = if up == 0 {
            f64::from(shoe[9]) / all
        } else if up == 9 {
            f64::from(shoe[0]) / all
        } else {
            0.0
        };
        return p_dealer_natural * Result::BothNatural.payout(stake) as f64
            + (1.0 - p_dealer_natural) * Result::PlayerNatural.payout(stake) as f64;
    }
    let (sum, _) = total(&cards);
    if sum > 21 {
        return 0.0;
    }
    if reference_hits(&cards, as_card(up)) {
        let mut expected = 0.0;
        for rank in 0..10 {
            let Some(p) = take(shoe, rank) else { continue };
            let mut next = player.to_vec();
            next.push(rank);
            expected += p * play_out(shoe, &next, up, stake, memo);
            put(shoe, rank);
        }
        return expected;
    }
    // Stand: the dealer turns the hole card and draws to 17.
    let finals = dealer_finals(shoe, &[up], memo);
    let mut expected = 0.0;
    for (index, p) in finals.iter().enumerate() {
        // index 0..=4 = 17..=21, index 5 = bust.
        let result = if index == 5 {
            Result::DealerBust
        } else {
            let dealer = 17 + index as u32;
            if sum > dealer {
                Result::PlayerHigher
            } else if dealer > sum {
                Result::DealerHigher
            } else {
                Result::Push
            }
        };
        expected += p * result.payout(stake) as f64;
    }
    expected
}

type DealerMemo = std::collections::HashMap<([u32; 10], u32, bool, u8), [f64; 6]>;

/// Probabilities of the dealer finishing on 17..=21 or busting.
fn dealer_finals(shoe: &mut [u32; 10], dealer: &[usize], memo: &mut DealerMemo) -> [f64; 6] {
    let (sum, soft) = sum_of(dealer);
    if sum > 21 {
        let mut out = [0.0; 6];
        out[5] = 1.0;
        return out;
    }
    // A one-card dealer must still turn the hole card, even when it stands later.
    if dealer.len() >= 2 && sum >= 17 {
        let mut out = [0.0; 6];
        out[(sum - 17) as usize] = 1.0;
        return out;
    }
    let key = (*shoe, sum, soft, dealer.len().min(2) as u8);
    if let Some(found) = memo.get(&key) {
        return *found;
    }
    let mut out = [0.0; 6];
    for rank in 0..10 {
        let Some(p) = take(shoe, rank) else { continue };
        let mut next = dealer.to_vec();
        next.push(rank);
        let below = dealer_finals(shoe, &next, memo);
        for (slot, value) in out.iter_mut().zip(below) {
            *slot += p * value;
        }
        put(shoe, rank);
    }
    memo.insert(key, out);
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::arcade_rng::round_seed;

    fn seed(n: u64) -> [u8; 32] {
        round_seed(b"test", &n.to_string())
    }

    #[test]
    fn totals_soft_aces_and_naturals() {
        // Ace + king, ace + ace + 9, 10 + 6 + ace.
        assert_eq!(total(&[0, 12]), (21, true));
        assert!(natural(&[0, 12]));
        assert_eq!(total(&[0, 13, 8]), (21, true));
        assert_eq!(total(&[9, 5, 0]), (17, false));
        assert!(!natural(&[9, 5, 0]));
        assert_eq!(card_text(0), "Ah");
        assert_eq!(card_text(51), "Ks");
    }

    #[test]
    fn payouts_are_the_fixed_rules() {
        assert_eq!(Result::PlayerNatural.payout(10), 25);
        assert_eq!(Result::PlayerNatural.payout(5), 12);
        assert_eq!(Result::BothNatural.payout(10), 10);
        assert_eq!(Result::PlayerHigher.payout(10), 20);
        assert_eq!(Result::DealerBust.payout(10), 20);
        assert_eq!(Result::Push.payout(10), 10);
        assert_eq!(Result::PlayerBust.payout(10), 0);
        assert_eq!(Result::DealerHigher.payout(10), 0);
    }

    #[test]
    fn a_hand_replays_from_its_seed_and_actions() {
        for n in 0..500 {
            let mut hand = Hand::deal(&seed(n));
            while !hand.settled() {
                let action = if reference_hits(&hand.player, hand.dealer[0]) {
                    Action::Hit
                } else {
                    Action::Stand
                };
                hand.act(action).unwrap();
            }
            let again = Hand::replay(&seed(n), &hand.actions).unwrap();
            assert_eq!(again.player, hand.player);
            assert_eq!(again.dealer, hand.dealer);
            assert_eq!(again.result, hand.result);
            // The dealer finished on 17 or more, or bust, whenever it played.
            if hand.actions.last() == Some(&Action::Stand) {
                assert!(total(&hand.dealer).0 >= 17);
            }
            assert_eq!(hand.act(Action::Hit), Err("hand-settled"));
        }
    }

    #[test]
    fn the_hole_card_stays_hidden_until_settled() {
        let mut n = 0;
        loop {
            let hand = Hand::deal(&seed(n));
            if !hand.settled() {
                let view = hand.view();
                assert_eq!(view["dealer"][1], "??");
                assert_eq!(view["dealer"].as_array().unwrap().len(), 2);
                assert_eq!(view["result"], Value::Null);
                assert_eq!(view["legal"], json!(["hit", "stand"]));
                let mut done = hand.clone();
                done.act(Action::Stand).unwrap();
                assert_ne!(done.view()["dealer"][1], "??");
                break;
            }
            n += 1;
        }
    }

    /// Design A2: the long-run return over 10^6 hands is within ±0.3 % of the
    /// exact figure for the configured rules (reference player, even stakes so
    /// 3:2 rounds nothing away).
    fn simulated_return(hands: u64) -> f64 {
        let stake = 2;
        let mut returned: i64 = 0;
        for n in 0..hands {
            let mut hand = Hand::deal(&seed(1_000_000 + n));
            while !hand.settled() {
                let action = if reference_hits(&hand.player, hand.dealer[0]) {
                    Action::Hit
                } else {
                    Action::Stand
                };
                hand.act(action).unwrap();
            }
            returned += hand.result.unwrap().payout(stake);
        }
        returned as f64 / (stake as f64 * hands as f64)
    }

    #[test]
    fn the_exact_return_matches_the_published_figure() {
        let exact = exact_return(2);
        // The design's figure for Hit/Stand-only with these rules: about 97.5–98 %.
        assert!((0.97..0.985).contains(&exact), "exact return {exact}");
        // A quick sample in the default gate; the full 10^6 run is below.
        let sampled = simulated_return(50_000);
        assert!(
            (sampled - exact).abs() < 0.015,
            "sampled {sampled} exact {exact}"
        );
    }

    #[test]
    #[ignore = "10^6 hands: run with --release -- --ignored"]
    fn a_million_hands_return_within_0_3_percent_of_the_exact_figure() {
        let exact = exact_return(2);
        let sampled = simulated_return(1_000_000);
        eprintln!("blackjack: exact {exact:.5}, 10^6 hands {sampled:.5}");
        assert!(
            (sampled - exact).abs() <= 0.003,
            "sampled {sampled} exact {exact}"
        );
    }
}
