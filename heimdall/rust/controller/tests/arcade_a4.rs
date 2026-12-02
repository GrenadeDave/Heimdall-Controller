//! L8 A4, part 1: Klang Roulette, Ore Reels and Hi-Lo, against the engines and
//! the store (no HTTP). Each game's return is checked exactly where it can be
//! and by simulation over 10^6 rounds; rounds stake free tokens first, settle
//! through the ledger, replay by request id, and every game ships closed.

use heimdall_controller::arcade::{ArcadeError, ArcadeStore};
use heimdall_controller::arcade_casino::{
    HILO_CAP, HILO_ONE, HiLo, HiLoAction, HiLoEnd, ORE_WEIGHTS, OreReelsPays, RED, RouletteBet,
    hilo_rank, reels_line, roulette_payout, roulette_pocket,
};
use heimdall_controller::arcade_rng::ChaCha;
use serde_json::{Value, json};
use std::path::Path;

const T0: i64 = 1_800_000_000_000;
const ALICE: &str = "76561198000000401";
const BOB: &str = "76561198000000402";

fn rid(n: u64) -> String {
    format!("{:032x}", 0xa4_0000_0000_u64 + n)
}

fn store() -> ArcadeStore {
    let mut store = ArcadeStore::open(Path::new(":memory:")).unwrap();
    store
        .put_setting("enabled", &json!(true), "test", T0)
        .unwrap();
    store
        .put_setting("home_nodes", &json!(["alpha"]), "test", T0)
        .unwrap();
    store
}

fn approve(store: &mut ArcadeStore, game: &str) {
    store
        .put_game(game, &json!({"approved": true}), "owner", T0)
        .unwrap();
}

fn give(store: &mut ArcadeStore, steam: &str, bucket: &str, tokens: i64, n: u64) {
    store
        .adjust(steam, bucket, tokens, "test", "test", &rid(n), T0)
        .unwrap();
}

fn wallet(store: &ArcadeStore, steam: &str) -> (i64, i64) {
    let wallet = store.wallet(steam, T0).unwrap();
    (
        wallet["bonus"].as_i64().unwrap(),
        wallet["cashable"].as_i64().unwrap(),
    )
}

fn code(error: ArcadeError) -> &'static str {
    match error {
        ArcadeError::Refused(code)
        | ArcadeError::Busy(code)
        | ArcadeError::Invalid(code)
        | ArcadeError::NotFound(code)
        | ArcadeError::Conflict(code) => code,
        other => panic!("unexpected error {other:?}"),
    }
}

/// A stream of round seeds for the simulations.
struct Seeds(ChaCha);

impl Seeds {
    fn new(tag: u8) -> Self {
        Seeds(ChaCha::from_seed(&[tag; 32]))
    }

    fn next(&mut self) -> [u8; 32] {
        let mut seed = [0u8; 32];
        for chunk in seed.chunks_mut(4) {
            chunk.copy_from_slice(&self.0.next_u32().to_le_bytes());
        }
        seed
    }
}

const ROUNDS: usize = 1_000_000;

// ---- Klang Roulette ----------------------------------------------------------------

#[test]
fn roulette_bets_pay_standard_odds_and_return_36_in_37() {
    // The owner's wheel colours are the standard European ones.
    assert_eq!(RED.len(), 18);
    assert!(!RED.contains(&0));
    // Fix to the owner's script: a number pays 35 to 1 (36 back for 1).
    assert_eq!(roulette_payout(&[(RouletteBet::Number(17), 1)], 17), 36);
    assert_eq!(roulette_payout(&[(RouletteBet::Number(17), 1)], 18), 0);
    // Zero loses every outside bet.
    for bet in [
        "red", "black", "odd", "even", "low", "high", "dozen1", "column3",
    ] {
        let bet = RouletteBet::parse(bet).unwrap();
        assert!(!bet.wins(0), "{bet:?}");
    }
    // Every bet returns exactly 36/37 over the 37 pockets.
    let mut every = vec![
        "red", "black", "odd", "even", "low", "high", "dozen1", "dozen2", "dozen3", "column1",
        "column2", "column3",
    ]
    .into_iter()
    .map(|bet| RouletteBet::parse(bet).unwrap())
    .collect::<Vec<_>>();
    every.extend((0..=36).map(RouletteBet::Number));
    for bet in every {
        let back: i64 = (0..=36)
            .map(|pocket| roulette_payout(&[(bet, 1)], pocket))
            .sum();
        assert_eq!(back, 36, "{bet:?}");
    }
    // Spelling: no leading zeros, no numbers past 36, no unknown bets.
    for bad in ["37", "017", "dozen4", "column0", "green", ""] {
        assert_eq!(RouletteBet::parse(bad), None, "{bad:?}");
    }
    assert_eq!(RouletteBet::parse(" Red "), Some(RouletteBet::Red));
}

#[test]
fn roulette_pockets_are_uniform_and_the_return_holds_over_a_million_spins() {
    let mut seeds = Seeds::new(1);
    let mut counts = [0u64; 37];
    let mut back: i64 = 0;
    let bets = [
        (RouletteBet::Red, 1),
        (RouletteBet::Dozen(2), 1),
        (RouletteBet::Number(7), 1),
    ];
    for _ in 0..ROUNDS {
        let pocket = roulette_pocket(&seeds.next());
        counts[usize::from(pocket)] += 1;
        back += roulette_payout(&bets, pocket);
    }
    // Chi-square, 36 degrees of freedom: below 70 is far inside p = 0.001.
    let expected = ROUNDS as f64 / 37.0;
    let chi: f64 = counts
        .iter()
        .map(|count| (*count as f64 - expected).powi(2) / expected)
        .sum();
    assert!(chi < 70.0, "chi-square {chi}");
    let rtp = back as f64 / (3 * ROUNDS) as f64;
    assert!((rtp - 36.0 / 37.0).abs() < 0.01, "roulette RTP {rtp}");
}

// ---- Ore Reels ----------------------------------------------------------------------

#[test]
fn ore_reels_default_table_returns_95_percent_exactly() {
    let pays = OreReelsPays::default();
    let rtp = pays.rtp();
    assert!((rtp - 0.953_75).abs() < 0.000_05, "exact RTP {rtp}");
    assert_eq!(ORE_WEIGHTS.iter().sum::<u32>(), 29);
    // A few lines.
    assert_eq!(pays.pays([7, 7, 7]), 600);
    assert_eq!(pays.pays([7, 0, 7]), 30);
    assert_eq!(pays.pays([1, 7, 2]), 3);
    assert_eq!(pays.pays([4, 5, 6]), 5);
    assert_eq!(pays.pays([5, 5, 5]), 60);
    assert_eq!(pays.pays([0, 0, 1]), 0);
}

#[test]
fn ore_reels_simulated_return_matches_the_exact_one() {
    let pays = OreReelsPays::default();
    let mut seeds = Seeds::new(2);
    let mut back: i64 = 0;
    let mut stops = [0u64; 8];
    for _ in 0..ROUNDS {
        let line = reels_line(&seeds.next());
        stops[line[0]] += 1;
        back += pays.pays(line);
    }
    let rtp = back as f64 / ROUNDS as f64;
    assert!(
        (rtp - pays.rtp()).abs() < 0.02,
        "simulated {rtp} vs {}",
        pays.rtp()
    );
    // Each ore lands on reel 1 as often as its stops say (within 1 %).
    for (ore, count) in stops.iter().enumerate() {
        let share = *count as f64 / ROUNDS as f64;
        let want = f64::from(ORE_WEIGHTS[ore]) / 29.0;
        assert!((share - want).abs() < 0.01, "ore {ore}: {share} vs {want}");
    }
}

#[test]
fn the_owner_edits_the_pay_table_only_within_80_to_97_percent() {
    let mut store = store();
    let settings = store.settings().unwrap();
    assert!((settings.ore_reels_pays.rtp() - 0.953_75).abs() < 0.000_05);
    // A leaner table (about 90 %) is fine.
    let mut lean = OreReelsPays::default().to_json();
    lean["oneUranium"] = json!(2);
    store
        .put_setting("ore_reels_pays", &lean, "owner", T0)
        .unwrap();
    let rtp = store.settings().unwrap().ore_reels_pays.rtp();
    assert!((0.80..0.95).contains(&rtp), "{rtp}");
    // Over 97 %, under 80 %, unknown keys, missing ores, negative pays: refused.
    let mut rich = OreReelsPays::default().to_json();
    rich["three"]["uranium"] = json!(1000);
    rich["twoUranium"] = json!(200);
    let mut stingy = OreReelsPays::default().to_json();
    stingy["oneUranium"] = json!(0);
    stingy["three"]["iron"] = json!(0);
    let mut extra = OreReelsPays::default().to_json();
    extra["bonusRound"] = json!(1);
    let mut missing = OreReelsPays::default().to_json();
    missing["three"].as_object_mut().unwrap().remove("gold");
    let mut negative = OreReelsPays::default().to_json();
    negative["mixedPrecious"] = json!(-1);
    for bad in [rich, stingy, extra, missing, negative] {
        assert!(
            store
                .put_setting("ore_reels_pays", &bad, "owner", T0)
                .is_err(),
            "{bad}"
        );
    }
}

// ---- Hi-Lo --------------------------------------------------------------------------

/// Plays a hand: the side with more cards for it, `calls` times, then cash.
fn hilo_play(seed: &[u8; 32], calls: u32) -> HiLo {
    let mut hand = HiLo::deal(seed);
    while hand.end.is_none() {
        if hand.calls >= calls {
            hand.act(HiLoAction::Cash).unwrap();
            break;
        }
        let (_, higher, lower) = hand.odds();
        let call = if higher >= lower {
            HiLoAction::Higher
        } else {
            HiLoAction::Lower
        };
        hand.act(call).unwrap();
    }
    hand
}

#[test]
fn hi_lo_pays_the_fair_odds_less_3_percent_a_call() {
    // One step: 0.97 x remaining / favourable.
    assert_eq!(HiLo::step(51, 51), 970_000);
    assert_eq!(HiLo::step(51, 3), HILO_ONE * 97 * 51 / 300);
    let stake = 1000;
    for calls in 1..=3u32 {
        let mut seeds = Seeds::new(10 + calls as u8);
        let mut back: i64 = 0;
        for _ in 0..ROUNDS / 4 {
            back += hilo_play(&seeds.next(), calls).payout(stake);
        }
        let rtp = back as f64 / (stake as f64 * (ROUNDS / 4) as f64);
        let want = 0.97f64.powi(calls as i32);
        assert!(
            (rtp - want).abs() < 0.015,
            "{calls} call(s): {rtp} vs {want}"
        );
        assert!(rtp < 1.0);
    }
}

#[test]
fn hi_lo_rules_ties_lose_and_the_cap_holds() {
    let mut seeds = Seeds::new(20);
    let (mut ties, mut capped) = (0, 0);
    for _ in 0..20_000 {
        let seed = seeds.next();
        let hand = hilo_play(&seed, 100);
        let replayed = HiLo::replay(&seed, &hand.actions).unwrap();
        assert_eq!(replayed.payout(10), hand.payout(10));
        assert!(hand.payout(10) <= 10 * HILO_CAP);
        if hand.end == Some(HiLoEnd::Lost) {
            // The card that ended it: the same rank as the one before counts as a loss.
            let before = HiLo::replay(&seed, &hand.actions[..hand.actions.len() - 1]).unwrap();
            if hilo_rank(before.showing()) == hilo_rank(hand.showing()) {
                ties += 1;
            }
        } else if hand.payout(10) == 10 * HILO_CAP {
            capped += 1;
        }
    }
    assert!(ties > 0, "a tie loses");
    assert!(capped > 0, "some hands reach the cap");
    // No call that has no card for it.
    let mut seeds = Seeds::new(21);
    loop {
        let mut hand = HiLo::deal(&seeds.next());
        let (_, higher, lower) = hand.odds();
        if higher == 0 {
            assert_eq!(hand.act(HiLoAction::Higher), Err("no-higher"));
            break;
        }
        if lower == 0 {
            assert_eq!(hand.act(HiLoAction::Lower), Err("no-lower"));
            break;
        }
    }
}

// ---- on the store -------------------------------------------------------------------

#[test]
fn the_casino_games_ship_closed() {
    let mut store = store();
    give(&mut store, ALICE, "bonus", 50, 1);
    assert_eq!(
        code(
            store
                .roulette_spin("alpha", ALICE, &[("red".into(), 5)], &rid(2), T0)
                .unwrap_err()
        ),
        "game-closed"
    );
    assert_eq!(
        code(
            store
                .reels_spin("alpha", ALICE, 5, &rid(3), T0)
                .unwrap_err()
        ),
        "game-closed"
    );
    assert_eq!(
        code(store.hilo_deal("alpha", ALICE, 5, &rid(4), T0).unwrap_err()),
        "game-closed"
    );
    for game in ["roulette", "ore_reels", "hilo"] {
        let row = store
            .games()
            .unwrap()
            .into_iter()
            .find(|row| row["game"] == game)
            .unwrap();
        assert_eq!(row["approved"], false, "{game}");
        assert_eq!(row["category"], "Casino");
    }
}

#[test]
fn a_roulette_spin_stakes_spins_and_settles_in_one_step() {
    let mut store = store();
    approve(&mut store, "roulette");
    give(&mut store, ALICE, "bonus", 20, 10);
    give(&mut store, ALICE, "cashable", 30, 11);
    let bets = vec![
        ("red".to_string(), 10),
        ("17".to_string(), 5),
        ("dozen2".to_string(), 10),
    ];
    let spin = store
        .roulette_spin("alpha", ALICE, &bets, &rid(12), T0)
        .unwrap();
    let pocket = spin["pocket"].as_u64().unwrap() as u8;
    let placed = [
        (RouletteBet::Red, 10),
        (RouletteBet::Number(17), 5),
        (RouletteBet::Dozen(2), 10),
    ];
    let payout = roulette_payout(&placed, pocket);
    assert_eq!(spin["settled"]["payout"], payout);
    assert_eq!(spin["settled"]["stake"], 25);
    // Free tokens first: 20 free and 5 bought were staked.
    let (bonus, cashable) = wallet(&store, ALICE);
    assert_eq!(bonus + cashable, 50 - 25 + payout);
    assert!(
        cashable >= 25,
        "bought tokens never shrink from a free-first stake"
    );
    // The seed is revealed and matches the commit, and the pocket follows from it.
    let seed = heimdall_controller::arcade_rng::unhex32(spin["settled"]["seed"].as_str().unwrap())
        .unwrap();
    assert_eq!(
        heimdall_controller::arcade_rng::commit(&seed),
        spin["commit"]
    );
    assert_eq!(roulette_pocket(&seed), pocket);
    // A retry answers the same spin; another body with the same id is refused.
    let again = store
        .roulette_spin("alpha", ALICE, &bets, &rid(12), T0 + 5)
        .unwrap();
    assert_eq!(again["round"], spin["round"]);
    assert_eq!(again["replay"], true);
    assert_eq!(
        code(
            store
                .roulette_spin("alpha", ALICE, &[("black".into(), 1)], &rid(12), T0)
                .unwrap_err()
        ),
        "request-conflict"
    );
    // Limits: up to 8 bets, the game's range, and the tokens held.
    let nine: Vec<(String, i64)> = (1..=9).map(|n| (n.to_string(), 1)).collect();
    assert_eq!(
        code(
            store
                .roulette_spin("alpha", ALICE, &nine, &rid(13), T0)
                .unwrap_err()
        ),
        "bets"
    );
    assert_eq!(
        code(
            store
                .roulette_spin("alpha", ALICE, &[("red".into(), 101)], &rid(14), T0)
                .unwrap_err()
        ),
        "bet-range"
    );
    assert_eq!(
        code(
            store
                .roulette_spin("alpha", BOB, &[("red".into(), 5)], &rid(15), T0)
                .unwrap_err()
        ),
        "not-enough-tokens"
    );
    assert_eq!(
        code(
            store
                .roulette_spin("alpha", ALICE, &[("green".into(), 5)], &rid(16), T0)
                .unwrap_err()
        ),
        "bet"
    );
    store.verify().unwrap();
}

#[test]
fn ore_reels_and_the_loss_limit() {
    let mut store = store();
    approve(&mut store, "ore_reels");
    give(&mut store, ALICE, "bonus", 100, 20);
    store.set_loss_limit(ALICE, Some(12), T0).unwrap();
    let mut spent = 0;
    let mut n = 21;
    loop {
        match store.reels_spin("alpha", ALICE, 4, &rid(n), T0 + n as i64) {
            Ok(spin) => {
                let times = spin["times"].as_i64().unwrap();
                assert_eq!(spin["settled"]["payout"], 4 * times);
                assert_eq!(spin["line"].as_array().unwrap().len(), 3);
                spent += 4 - 4 * times;
            }
            Err(error) => {
                assert_eq!(code(error), "loss-limit");
                break;
            }
        }
        n += 1;
        assert!(n < 500, "the loss limit stops play");
    }
    assert!(
        spent + 4 > 12,
        "stopped only when the next spin could pass the limit"
    );
    store.verify().unwrap();
}

#[test]
fn a_hi_lo_hand_is_called_cashed_and_swept() {
    let mut store = store();
    approve(&mut store, "hilo");
    give(&mut store, ALICE, "cashable", 500, 30);
    // Deal until a right call, then cash out.
    let mut n = 31;
    let won = loop {
        let deal = store.hilo_deal("alpha", ALICE, 10, &rid(n), T0).unwrap();
        assert_eq!(deal["hand"]["calls"], 0);
        assert!(deal["settled"].is_null());
        assert_eq!(
            code(
                store
                    .hilo_deal("alpha", ALICE, 10, &rid(n + 1), T0)
                    .unwrap_err()
            ),
            "hilo-in-progress"
        );
        let call = if deal["hand"]["higher"].as_u64() >= deal["hand"]["lower"].as_u64() {
            "higher"
        } else {
            "lower"
        };
        let after = store
            .hilo_act("alpha", ALICE, call, &rid(n + 2), T0 + 1000)
            .unwrap();
        if after["hand"]["ended"] == "lost" {
            assert_eq!(after["settled"]["payout"], 0);
            n += 3;
            continue;
        }
        break after;
    };
    let multiplier = won["hand"]["multiplierPpm"].as_u64().unwrap();
    let cashed = store
        .hilo_act("alpha", ALICE, "cash", &rid(n + 3), T0 + 2000)
        .unwrap();
    assert_eq!(cashed["hand"]["ended"], "cashed");
    assert_eq!(
        cashed["settled"]["payout"],
        (10 * multiplier / HILO_ONE) as i64
    );
    assert_eq!(
        code(
            store
                .hilo_act("alpha", ALICE, "higher", &rid(n + 4), T0 + 3000)
                .unwrap_err()
        ),
        "no-hilo"
    );
    // A hand left alone cashes out on its turn clock (here at 1x: the stake back).
    let before = wallet(&store, ALICE);
    store
        .hilo_deal("alpha", ALICE, 10, &rid(n + 5), T0 + 4000)
        .unwrap();
    let swept = store.sweep_games(T0 + 4000 + 61_000).unwrap();
    assert_eq!(swept["hiloCashed"], 1);
    assert_eq!(wallet(&store, ALICE), before);
    let current: Value = store.hilo_current(ALICE, T0 + 70_000).unwrap().unwrap();
    assert_eq!(current["hand"]["ended"], "cashed");
    assert!(current["settled"]["seed"].is_string());
    store.verify().unwrap();
}

// ---- 10,000 dice (part 2) -----------------------------------------------------------

use heimdall_controller::arcade_dice::{
    self, Dice, DiceAction, MAX_TURNS, ParTable, REFERENCE, TARGET, choices, farkle, score,
};

#[test]
fn ten_thousand_scores_by_the_owners_rules() {
    assert_eq!(score(&[1, 2, 3, 4, 5, 6]), 1500);
    assert_eq!(score(&[1, 1, 1]), 1000);
    assert_eq!(score(&[2, 2, 2]), 200);
    assert_eq!(score(&[6, 6, 6, 6]), 1200);
    assert_eq!(score(&[4, 4, 4, 4, 4]), 1600);
    assert_eq!(score(&[1, 1, 1, 1, 1, 1]), 8000);
    assert_eq!(score(&[1, 5]), 150);
    assert_eq!(score(&[5, 5, 5, 1]), 600);
    // Every die set aside must score.
    assert_eq!(score(&[1, 2]), 0);
    assert_eq!(score(&[]), 0);
    assert!(farkle(&[2, 3, 4, 6, 6, 2]));
    assert!(!farkle(&[2, 3, 4, 6, 6, 5]));
    assert!(!farkle(&[2, 2, 2, 3, 4, 6]));
    assert!(!farkle(&[1, 2, 3, 4, 5, 6]));
    let options = choices(&[1, 5, 5, 2, 3, 4]);
    // Best first: the 1 and both 5s (200), down to a single 5 (50).
    assert_eq!(options[0], (vec![1, 5, 5], 200));
    assert_eq!(options.last().unwrap(), &(vec![5], 50));
    assert!(
        options
            .iter()
            .all(|(dice, points)| score(dice) == *points && *points > 0)
    );
    assert_eq!(
        DiceAction::parse("roll:15"),
        Some(DiceAction::Roll(vec![1, 5]))
    );
    assert_eq!(
        DiceAction::parse("bank:"),
        Some(DiceAction::Bank(Vec::new()))
    );
    for bad in ["roll:17", "roll:1234567", "keep:1", "bank:a"] {
        assert_eq!(DiceAction::parse(bad), None, "{bad}");
    }
}

#[test]
fn ten_thousand_games_replay_and_end_by_the_rules() {
    let mut seeds = Seeds::new(30);
    let mut wins = 0;
    for _ in 0..2000 {
        let seed = seeds.next();
        let mut game = Dice::new(&seed);
        REFERENCE[0].finish(&mut game);
        assert!(game.over);
        if game.won {
            wins += 1;
            assert!(game.banked >= TARGET);
            assert!(game.turns <= MAX_TURNS);
        } else {
            assert_eq!(game.turns, MAX_TURNS);
        }
        let again = Dice::replay(&seed, &game.actions).unwrap();
        assert_eq!(
            (again.turns, again.banked, again.won),
            (game.turns, game.banked, game.won)
        );
    }
    assert!(
        wins > 1900,
        "the reference strategy reaches 10,000 almost always ({wins})"
    );
    // Illegal moves: dice not rolled, dice that don't score, banking nothing.
    let mut game = Dice::new(&Seeds::new(31).next());
    let missing = (1..=6u8).find(|face| !game.roll.contains(face));
    if let Some(face) = missing {
        assert_eq!(game.act(DiceAction::Roll(vec![face])), Err("not-rolled"));
    }
    assert_eq!(
        game.act(DiceAction::Bank(Vec::new())),
        Err("nothing-to-bank")
    );
    if let Some(bad) = game.roll.iter().find(|die| **die != 1 && **die != 5)
        && game.roll.iter().filter(|die| *die == bad).count() < 3
    {
        assert_eq!(game.act(DiceAction::Roll(vec![*bad])), Err("not-scoring"));
    }
}

#[test]
fn the_par_table_pays_fast_games_and_its_return_is_checked() {
    let table = ParTable::default();
    let mut seeds = Seeds::new(32);
    let mut game = Dice::new(&seeds.next());
    REFERENCE[0].finish(&mut game);
    let fits = table.rows.iter().find(|(turns, _)| game.turns <= *turns);
    let want = if game.won {
        fits.map(|(_, times)| 100 * i64::from(*times) / 100)
            .unwrap_or(0)
    } else {
        0
    };
    assert_eq!(table.payout(&game, 100), want);
    // The shipped table returns 80 % to 90 % to the house's best strategy, the
    // adaptive one included (a smaller sample here than the save check's 20,000).
    let rtp = arcade_dice::par_rtp(&table, 5000, 7);
    assert!((0.78..=0.92).contains(&rtp), "par RTP {rtp}");
    // L9-14 #2: a player who plays for the table's bands, on seeds the check never
    // saw, still gets less than 95 % back.
    for reach in arcade_dice::ADAPTIVE_REACHES {
        let adaptive = arcade_dice::adaptive_rtp_at(&table, reach, 10_000, 99);
        assert!(adaptive < 0.95, "adaptive (reach {reach}) RTP {adaptive}");
    }
    // The steepest table the shape rules allow is far over the line: the save check refuses it.
    let steep = ParTable::parse(&json!([
        {"turns": 8, "timesX100": 1000}, {"turns": 10, "timesX100": 1000}, {"turns": 12, "timesX100": 1000},
        {"turns": 14, "timesX100": 800}, {"turns": 16, "timesX100": 500}, {"turns": 20, "timesX100": 200}, {"turns": 24, "timesX100": 100}
    ]))
    .unwrap();
    assert!(arcade_dice::par_rtp(&steep, 3000, 7) > arcade_dice::PAR_RTP_RANGE.1);
    // Parsing: rows ascending in turns from 8, pays at most 10x and not rising,
    // 1 to 10 rows, known keys.
    assert!(ParTable::parse(&table.to_json()).is_some());
    for bad in [
        json!([]),
        json!([{"turns": 15, "timesX100": 100}, {"turns": 12, "timesX100": 200}]),
        json!([{"turns": 12, "timesX100": 100}, {"turns": 15, "timesX100": 200}]),
        json!([{"turns": 41, "timesX100": 100}]),
        json!([{"turns": 7, "timesX100": 100}]),
        json!([{"turns": 12, "timesX100": 1001}]),
        json!([{"turns": 12, "times": 1.5}]),
    ] {
        assert_eq!(ParTable::parse(&bad), None, "{bad}");
    }
}

#[test]
fn a_game_of_ten_thousand_on_the_store() {
    let mut store = store();
    give(&mut store, ALICE, "cashable", 500, 60);
    assert_eq!(
        code(
            store
                .dice_start("alpha", ALICE, 10, &rid(61), T0)
                .unwrap_err()
        ),
        "game-closed"
    );
    approve(&mut store, "dice");
    // A table outside the shape rules is refused when the owner saves it (one
    // over the return line is refused by the same check, simulated: see above).
    assert_eq!(
        code(
            store
                .put_setting(
                    "dice_par_table",
                    &json!([{"turns": 6, "timesX100": 300}]),
                    "owner",
                    T0
                )
                .unwrap_err()
        ),
        "dice_par_table"
    );
    let start = store.dice_start("alpha", ALICE, 10, &rid(62), T0).unwrap();
    assert_eq!(start["entry"], 10);
    assert_eq!(
        code(
            store
                .dice_start("alpha", ALICE, 10, &rid(63), T0)
                .unwrap_err()
        ),
        "dice-in-progress"
    );
    // Play it out with the reference strategy, through the store.
    let mut n = 64;
    let mut last = start;
    while last["settled"].is_null() {
        let roll: Vec<u8> = last["dice"]["roll"]
            .as_array()
            .unwrap()
            .iter()
            .map(|die| die.as_u64().unwrap() as u8)
            .collect();
        let seedless = mirror(&last, &roll);
        let action = REFERENCE[0].choose(&seedless).text();
        last = store
            .dice_act("alpha", ALICE, &action, &rid(n), T0 + n as i64)
            .unwrap();
        n += 1;
        assert!(n < 2000);
    }
    let turns = last["settled"]["turns"].as_u64().unwrap() as u32;
    let won = last["settled"]["won"].as_bool().unwrap();
    let table = ParTable::default();
    let want = if won {
        table
            .rows
            .iter()
            .find(|(t, _)| turns <= *t)
            .map(|(_, times)| 10 * i64::from(*times) / 100)
            .unwrap_or(0)
    } else {
        0
    };
    assert_eq!(last["settled"]["payout"], want);
    assert_eq!(
        code(
            store
                .dice_act("alpha", ALICE, "bank:", &rid(n), T0 + 5000)
                .unwrap_err()
        ),
        "no-dice"
    );
    // A game left alone is played out on its turn clock: never refunded.
    store
        .dice_start("alpha", ALICE, 10, &rid(3000), T0 + 10_000)
        .unwrap();
    let swept = store.sweep_games(T0 + 10_000 + 121_000).unwrap();
    assert_eq!(swept["dicePlayedOut"], 1);
    let current = store.dice_current(ALICE, T0 + 200_000).unwrap().unwrap();
    assert_eq!(current["dice"]["over"], true);
    store.verify().unwrap();
}

/// A game state with the same banked points, turn points and roll as the
/// store's answer, for the reference strategy to choose from.
fn mirror(answer: &Value, roll: &[u8]) -> Dice {
    let mut game = Dice::new(&[0; 32]);
    game.banked = answer["dice"]["banked"].as_u64().unwrap() as u32;
    game.turn_points = answer["dice"]["turnPoints"].as_u64().unwrap() as u32;
    game.roll = roll.to_vec();
    game
}

// ---- L9-14 ----------------------------------------------------------------------------

#[test]
fn l9_14_wrapping_roulette_stakes_are_refused_and_mint_nothing() {
    let mut store = store();
    approve(&mut store, "roulette");
    give(&mut store, ALICE, "cashable", 5, 700);
    // The reviewer's exact stakes: their sum wraps to 1 in i64.
    let wrapping = vec![
        ("17".to_string(), 4_611_686_018_427_388_904),
        ("red".to_string(), 9_223_372_036_854_775_807),
        ("red".to_string(), 4_611_686_018_427_386_906),
    ];
    assert_eq!(
        4_611_686_018_427_388_904i64
            .wrapping_add(9_223_372_036_854_775_807)
            .wrapping_add(4_611_686_018_427_386_906),
        1
    );
    assert_eq!(
        code(
            store
                .roulette_spin("alpha", ALICE, &wrapping, &rid(701), T0)
                .unwrap_err()
        ),
        "bet-range"
    );
    // Any single bet over the table maximum, even when the total would fit.
    assert_eq!(
        code(
            store
                .roulette_spin("alpha", ALICE, &[("red".into(), 101)], &rid(702), T0)
                .unwrap_err()
        ),
        "bet-range"
    );
    assert_eq!(
        wallet(&store, ALICE),
        (0, 5),
        "nothing staked, nothing paid"
    );
    store.verify().unwrap();
    // The payout sum is checked as well.
    let huge = [
        (RouletteBet::Red, i64::MAX / 2),
        (RouletteBet::Odd, i64::MAX / 2),
    ];
    assert_eq!(
        heimdall_controller::arcade_casino::roulette_payout_checked(&huge, 1),
        None
    );
    // The biggest legal spin (8 bets at the largest table maximum) fits easily.
    let biggest: Vec<(RouletteBet, i64)> = (1..=8)
        .map(|n| (RouletteBet::Number(n), 1_000_000))
        .collect();
    assert_eq!(
        heimdall_controller::arcade_casino::roulette_payout_checked(&biggest, 3),
        Some(36_000_000)
    );
}

#[test]
fn l9_14_hi_lo_and_dice_play_only_where_dealt_while_open_and_cash_after_a_call() {
    let mut store = store();
    store
        .put_setting("home_nodes", &json!(["alpha", "beta"]), "test", T0)
        .unwrap();
    approve(&mut store, "hilo");
    approve(&mut store, "dice");
    give(&mut store, ALICE, "cashable", 500, 710);
    store.hilo_deal("alpha", ALICE, 10, &rid(711), T0).unwrap();
    // #5: no cash-out before the first call.
    assert_eq!(
        code(
            store
                .hilo_act("alpha", ALICE, "cash", &rid(712), T0)
                .unwrap_err()
        ),
        "no-call-yet"
    );
    // #4: another node can't play it.
    assert_eq!(
        code(
            store
                .hilo_act("beta", ALICE, "higher", &rid(713), T0)
                .unwrap_err()
        ),
        "not-your-node"
    );
    // #4: closed mid-hand: no moves (the turn clock still settles it).
    store
        .put_game("hilo", &json!({"approved": false}), "owner", T0)
        .unwrap();
    assert_eq!(
        code(
            store
                .hilo_act("alpha", ALICE, "higher", &rid(714), T0)
                .unwrap_err()
        ),
        "game-closed"
    );
    let before = wallet(&store, ALICE);
    let swept = store.sweep_games(T0 + 61_000).unwrap();
    assert_eq!(swept["hiloCashed"], 1);
    assert_eq!(
        wallet(&store, ALICE).1,
        before.1 + 10,
        "no call: the stake back"
    );
    // The same for 10,000 dice.
    store
        .dice_start("alpha", ALICE, 10, &rid(720), T0 + 70_000)
        .unwrap();
    assert_eq!(
        code(
            store
                .dice_act("beta", ALICE, "bank:", &rid(721), T0 + 70_000)
                .unwrap_err()
        ),
        "not-your-node"
    );
    store
        .put_game("dice", &json!({"approved": false}), "owner", T0 + 70_000)
        .unwrap();
    assert_eq!(
        code(
            store
                .dice_act("alpha", ALICE, "bank:", &rid(722), T0 + 70_000)
                .unwrap_err()
        ),
        "game-closed"
    );
    store.verify().unwrap();
}

#[test]
fn l9_14_a_hi_lo_hand_cashes_only_after_a_call() {
    let mut hand = HiLo::deal(&Seeds::new(40).next());
    assert_eq!(hand.act(HiLoAction::Cash), Err("no-call-yet"));
    hand.time_out();
    assert_eq!(hand.end, Some(HiLoEnd::Cashed));
    assert_eq!(hand.payout(10), 10);
}
