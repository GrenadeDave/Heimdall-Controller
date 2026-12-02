//! L8 A2: the games on the ledger, against the store (no HTTP).
//!
//! Approval and placement, blackjack rounds (stake free-first, pro-rata
//! payout, commit and reveal, the turn clock), player limits, chess against
//! the AI and between players (pot, Elo, clocks), snake runs, and the journal
//! balancing after all of it.

use heimdall_controller::arcade::{ArcadeError, ArcadeStore, DAY_MS};
use heimdall_controller::arcade_chess::{self, Color, Level};
use heimdall_controller::arcade_games::split_payout;
use heimdall_controller::arcade_rng;
use serde_json::{Value, json};
use std::path::Path;
use std::time::Duration;

const T0: i64 = 1_800_000_000_000;
const ALICE: &str = "76561198000000101";
const BOB: &str = "76561198000000102";

fn rid(n: u64) -> String {
    format!("{:032x}", 0xa2_0000_0000_u64 + n)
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

fn refused(error: ArcadeError) -> &'static str {
    match error {
        ArcadeError::Refused(code)
        | ArcadeError::Busy(code)
        | ArcadeError::Invalid(code)
        | ArcadeError::NotFound(code) => code,
        other => panic!("not a refusal: {other:?}"),
    }
}

fn game_state(store: &ArcadeStore, node: &str, game: &str) -> String {
    store
        .games_for_node(node)
        .unwrap()
        .into_iter()
        .find(|row| row["id"] == game)
        .unwrap()["state"]
        .as_str()
        .unwrap()
        .to_string()
}

#[test]
fn every_game_ships_closed_and_opens_only_where_the_owner_says() {
    let mut store = store();
    // A3 adds Tower Drop, Uranium Rush, Tower of Hanoi and Mine Sweep, closed too.
    for game in [
        "blackjack",
        "chess",
        "snake",
        "tower_drop",
        "uranium_rush",
        "hanoi",
        "mines",
        "roulette",
        "ore_reels",
        "hilo",
        "holdem",
        "dice_table",
        "dice",
    ] {
        assert_eq!(game_state(&store, "alpha", game), "closed");
    }
    let list = store.games_for_node("alpha").unwrap();
    assert_eq!(list.len(), 13);
    assert_eq!(list[1]["title"], "Klang Chess");
    assert_eq!(list[1]["category"], "Board");
    assert_eq!(list[1]["players"], "1-2");
    // L7-14: every row says how to start the game.
    assert_eq!(list[0]["play"], "!arcade blackjack <stake>");
    assert!(list.iter().all(|row| {
        row["play"]
            .as_str()
            .is_some_and(|play| !play.is_empty() && play != "!arcade games")
    }));
    give(&mut store, ALICE, "bonus", 50, 1);
    assert_eq!(
        refused(
            store
                .blackjack_deal("alpha", ALICE, 5, &rid(2), T0)
                .unwrap_err()
        ),
        "game-closed"
    );

    approve(&mut store, "blackjack");
    assert_eq!(game_state(&store, "alpha", "blackjack"), "open");
    assert_eq!(game_state(&store, "lobby", "blackjack"), "open");
    store
        .put_game("blackjack", &json!({"where": "home"}), "owner", T0)
        .unwrap();
    assert_eq!(game_state(&store, "lobby", "blackjack"), "closed");
    assert_eq!(
        refused(
            store
                .blackjack_deal("lobby", ALICE, 5, &rid(3), T0)
                .unwrap_err()
        ),
        "game-not-here"
    );
    store
        .put_game("blackjack", &json!({"where": "lobby"}), "owner", T0)
        .unwrap();
    assert_eq!(game_state(&store, "alpha", "blackjack"), "closed");
    assert_eq!(game_state(&store, "lobby", "blackjack"), "open");

    // The master switch closes everything.
    store
        .put_setting("enabled", &json!(false), "owner", T0)
        .unwrap();
    assert_eq!(game_state(&store, "lobby", "blackjack"), "closed");

    // Bad owner settings are refused.
    for body in [
        json!({"where": "moon"}),
        json!({"minBet": 0}),
        json!({"maxBet": 0}),
        json!({"turnSeconds": 5}),
        json!({"colour": "red"}),
    ] {
        assert!(
            store.put_game("blackjack", &body, "owner", T0).is_err(),
            "{body}"
        );
    }
    assert!(
        store
            .put_game("snake", &json!({"maxBet": 5}), "owner", T0)
            .is_err()
    );
    assert!(
        store
            .put_game("poker", &json!({"approved": true}), "owner", T0)
            .is_err()
    );
    store.verify().unwrap();
}

#[test]
fn payouts_split_pro_rata_and_never_grow_bought_tokens_by_rounding() {
    assert_eq!(split_payout(20, 10, 0), (20, 0));
    assert_eq!(split_payout(20, 0, 10), (0, 20));
    assert_eq!(split_payout(25, 3, 7), (8, 17));
    assert_eq!(split_payout(3, 1, 1), (2, 1));
    assert_eq!(split_payout(0, 4, 6), (0, 0));
    for payout in 0..60 {
        for bonus in 0..12 {
            for cashable in 0..12 {
                if bonus + cashable == 0 {
                    continue;
                }
                let (b, c) = split_payout(payout, bonus, cashable);
                assert_eq!(b + c, payout);
                // Bought share never above its exact pro-rata value.
                assert!(c * (bonus + cashable) <= payout * cashable);
            }
        }
    }
}

/// Plays one hand to the end with the reference player; returns the final response.
fn play_hand(store: &mut ArcadeStore, steam: &str, stake: i64, base: u64) -> Value {
    let mut response = store
        .blackjack_deal("alpha", steam, stake, &rid(base), T0)
        .unwrap();
    let mut n = base;
    while response["settled"].is_null() {
        n += 1;
        let total = response["hand"]["playerTotal"].as_u64().unwrap();
        let action = if total < 17 { "hit" } else { "stand" };
        response = store
            .blackjack_act("alpha", steam, action, &rid(n), T0)
            .unwrap();
    }
    response
}

#[test]
fn blackjack_stakes_free_tokens_first_settles_through_escrow_and_reveals_its_seed() {
    let mut store = store();
    approve(&mut store, "blackjack");
    give(&mut store, ALICE, "bonus", 3, 1);
    give(&mut store, ALICE, "cashable", 7, 2);

    let deal = store
        .blackjack_deal("alpha", ALICE, 10, &rid(10), T0)
        .unwrap();
    let commit = deal["commit"].as_str().unwrap().to_string();
    assert_eq!(commit.len(), 64);
    if deal["settled"].is_null() {
        // While the hand is open the stake sits in the round's escrow.
        assert_eq!(wallet(&store, ALICE), (0, 0));
        assert_eq!(deal["hand"]["dealer"][1], "??");
        // One hand at a time.
        give(&mut store, ALICE, "bonus", 5, 3);
        assert_eq!(
            refused(
                store
                    .blackjack_deal("alpha", ALICE, 5, &rid(11), T0)
                    .unwrap_err()
            ),
            "hand-in-progress"
        );
        // A replayed deal answers the same, and a changed body conflicts.
        let again = store
            .blackjack_deal("alpha", ALICE, 10, &rid(10), T0)
            .unwrap();
        assert_eq!(again["round"], deal["round"]);
        assert_eq!(again["replay"], true);
        assert!(
            store
                .blackjack_deal("alpha", ALICE, 9, &rid(10), T0)
                .is_err()
        );
    }
    let mut response = deal.clone();
    let mut n = 20;
    while response["settled"].is_null() {
        n += 1;
        response = store
            .blackjack_act("alpha", ALICE, "stand", &rid(n), T0)
            .unwrap();
    }
    let settled = &response["settled"];
    let payout = settled["payout"].as_i64().unwrap();
    // The split follows the stake's 3 free : 7 bought.
    assert_eq!(
        (
            settled["payoutBonus"].as_i64().unwrap(),
            settled["payoutCashable"].as_i64().unwrap()
        ),
        split_payout(payout, 3, 7)
    );
    // The revealed seed matches the commit and replays to the same cards.
    let seed = arcade_rng::unhex32(settled["seed"].as_str().unwrap()).unwrap();
    assert_eq!(arcade_rng::commit(&seed), commit);
    let actions: Vec<_> = response["hand"]["actions"]
        .as_array()
        .unwrap()
        .iter()
        .map(|action| {
            heimdall_controller::arcade_blackjack::Action::parse(action.as_str().unwrap()).unwrap()
        })
        .collect();
    let hand = heimdall_controller::arcade_blackjack::Hand::replay(&seed, &actions).unwrap();
    assert_eq!(hand.view()["player"], response["hand"]["player"]);
    assert_eq!(hand.view()["dealer"], response["hand"]["dealer"]);
    // The day's secret is revealed the next day, and re-derives the seed.
    let today = store.epoch(T0 / DAY_MS, T0).unwrap();
    assert_eq!(today["secret"], Value::Null);
    let next_day = store.epoch(T0 / DAY_MS, T0 + DAY_MS).unwrap();
    let secret = hex_bytes(next_day["secret"].as_str().unwrap());
    assert_eq!(
        arcade_rng::commit(&secret.clone().try_into().unwrap()),
        next_day["commit"]
    );
    // The seed mixes in the deal's request ID (L9-06 #3), shown as the nonce.
    assert_eq!(response["nonce"], rid(10).as_str());
    let input = format!(
        "{}:{}",
        response["round"].as_str().unwrap(),
        response["nonce"].as_str().unwrap()
    );
    assert_eq!(arcade_rng::round_seed(&secret, &input), seed);
    store.verify().unwrap();
}

fn hex_bytes(text: &str) -> Vec<u8> {
    (0..text.len())
        .step_by(2)
        .map(|index| u8::from_str_radix(&text[index..index + 2], 16).unwrap())
        .collect()
}

#[test]
fn many_hands_keep_the_journal_balanced_and_the_house_is_the_mint() {
    let mut store = store();
    approve(&mut store, "blackjack");
    give(&mut store, ALICE, "bonus", 100, 1);
    give(&mut store, ALICE, "cashable", 1000, 2);
    let (mut staked, mut paid) = (0, 0);
    for hand in 0..200u64 {
        let response = play_hand(&mut store, ALICE, 4, 1_000 + hand * 20);
        staked += 4;
        paid += response["settled"]["payout"].as_i64().unwrap();
    }
    let (bonus, cashable) = wallet(&store, ALICE);
    assert_eq!(bonus + cashable, 1100 - staked + paid);
    // Every escrow is empty again; the mint holds the house's net.
    store.verify().unwrap();
    let mint = store.balance("mint", "bonus").unwrap() + store.balance("mint", "cashable").unwrap();
    assert_eq!(mint, -1100 + staked - paid);
}

#[test]
fn bets_stay_within_the_owners_range_and_need_the_tokens() {
    let mut store = store();
    approve(&mut store, "blackjack");
    store
        .put_game(
            "blackjack",
            &json!({"minBet": 2, "maxBet": 20}),
            "owner",
            T0,
        )
        .unwrap();
    give(&mut store, ALICE, "bonus", 10, 1);
    assert_eq!(
        refused(
            store
                .blackjack_deal("alpha", ALICE, 1, &rid(2), T0)
                .unwrap_err()
        ),
        "bet-range"
    );
    assert_eq!(
        refused(
            store
                .blackjack_deal("alpha", ALICE, 21, &rid(3), T0)
                .unwrap_err()
        ),
        "bet-range"
    );
    assert_eq!(
        refused(
            store
                .blackjack_deal("alpha", ALICE, 11, &rid(4), T0)
                .unwrap_err()
        ),
        "not-enough-tokens"
    );
    assert_eq!(
        refused(
            store
                .blackjack_act("alpha", ALICE, "hit", &rid(5), T0)
                .unwrap_err()
        ),
        "no-hand"
    );
    store.verify().unwrap();
}

#[test]
fn a_hand_left_alone_stands_at_the_turn_clock_and_settles() {
    let mut store = store();
    approve(&mut store, "blackjack");
    give(&mut store, ALICE, "bonus", 100, 1);
    let mut n = 0;
    let deal = loop {
        n += 1;
        let deal = store
            .blackjack_deal("alpha", ALICE, 5, &rid(100 + n), T0)
            .unwrap();
        if deal["settled"].is_null() {
            break deal;
        }
    };
    let swept = store.sweep_games(T0 + 30_000).unwrap();
    assert_eq!(swept["blackjackStood"], 0);
    let swept = store.sweep_games(T0 + 61_000).unwrap();
    assert_eq!(swept["blackjackStood"], 1);
    let current = store
        .blackjack_current(ALICE, T0 + 61_000)
        .unwrap()
        .unwrap();
    assert_eq!(current["round"], deal["round"]);
    assert_ne!(current["hand"]["result"], Value::Null);
    assert_eq!(current["hand"]["actions"], json!(["stand"]));
    let wallet = store.wallet(ALICE, T0).unwrap();
    assert!(
        wallet["notices"]
            .as_array()
            .unwrap()
            .iter()
            .any(|notice| notice["text"].as_str().unwrap().contains("turn clock"))
    );
    store.verify().unwrap();
}

#[test]
fn loss_limits_tighten_at_once_loosen_after_a_day_and_exclusion_blocks_stakes() {
    let mut store = store();
    approve(&mut store, "blackjack");
    give(&mut store, ALICE, "bonus", 100, 1);
    let limits = store.set_loss_limit(ALICE, Some(10), T0).unwrap();
    assert_eq!(limits["lossLimit"], 10);
    // Lose until the limit bites (a stake that could push past it is refused).
    let mut n = 1_000;
    loop {
        match store.blackjack_deal("alpha", ALICE, 5, &rid(n), T0) {
            Err(error) => {
                assert_eq!(refused(error), "loss-limit");
                break;
            }
            Ok(mut response) => {
                while response["settled"].is_null() {
                    n += 1;
                    response = store
                        .blackjack_act("alpha", ALICE, "stand", &rid(n), T0)
                        .unwrap();
                }
            }
        }
        n += 1;
        assert!(n < 2_000, "the limit never applied");
    }
    let lost = store.player_limits(ALICE, T0).unwrap()["lostToday"]
        .as_i64()
        .unwrap();
    assert!(lost + 5 > 10, "{lost}");
    // Raising waits 24 h.
    let raised = store.set_loss_limit(ALICE, Some(500), T0).unwrap();
    assert_eq!(raised["lossLimit"], 10);
    assert_eq!(raised["pendingLimit"], 500);
    assert_eq!(
        store.player_limits(ALICE, T0 + DAY_MS).unwrap()["lossLimit"],
        500
    );
    // Removing waits too; lowering is at once.
    let lowered = store.set_loss_limit(ALICE, Some(3), T0).unwrap();
    assert_eq!(lowered["lossLimit"], 3);
    assert_eq!(lowered["pendingLimit"], Value::Null);

    // Self-exclusion: no stakes; free games stay open; it can't be shortened.
    let excluded = store.self_exclude(BOB, Some(7), T0).unwrap();
    assert!(excluded["excludedUntilUnixMs"].as_i64().unwrap() >= T0 + 7 * DAY_MS);
    give(&mut store, BOB, "bonus", 20, 2);
    assert_eq!(
        refused(
            store
                .blackjack_deal("alpha", BOB, 5, &rid(3_000), T0)
                .unwrap_err()
        ),
        "self-excluded"
    );
    let shorter = store.self_exclude(BOB, Some(1), T0).unwrap();
    assert_eq!(
        shorter["excludedUntilUnixMs"],
        excluded["excludedUntilUnixMs"]
    );
    approve(&mut store, "snake");
    store.snake_start("alpha", BOB, &rid(3_001), T0).unwrap();
    assert!(store.self_exclude(BOB, Some(3), T0).is_err());
    assert_eq!(
        store.self_exclude(BOB, None, T0).unwrap()["excludedForever"],
        true
    );
    assert_eq!(
        refused(
            store
                .blackjack_deal("alpha", BOB, 5, &rid(3_002), T0 + 400 * DAY_MS)
                .unwrap_err()
        ),
        "self-excluded"
    );
    store.verify().unwrap();
}

/// Lets the AI answer the way the HTTP layer does.
fn ai_answers(store: &mut ArcadeStore, room: &str) {
    if let Some(turn) = store.chess_ai_turn(room).unwrap() {
        let chosen = arcade_chess::ai_move(
            &turn.position,
            turn.level,
            turn.seed,
            Duration::from_millis(50),
        )
        .unwrap();
        assert!(
            store
                .chess_ai_reply(room, turn.plies, &chosen.uci(), T0)
                .unwrap()
        );
        // A stale reply (the room moved on) is ignored.
        assert!(
            !store
                .chess_ai_reply(room, turn.plies, &chosen.uci(), T0)
                .unwrap()
        );
    }
}

#[test]
fn chess_against_the_ai_at_every_level_plays_legal_moves_and_ends() {
    let mut store = store();
    approve(&mut store, "chess");
    for (n, level) in ["easy", "medium", "hard"].into_iter().enumerate() {
        let start = store
            .chess_ai_start("alpha", ALICE, level, Color::Black, &rid(10 + n as u64), T0)
            .unwrap();
        let room = start["room"]["room"].as_str().unwrap().to_string();
        assert_eq!(start["aiToMove"], true);
        ai_answers(&mut store, &room);
        let view = store.chess_view(&room, Some(ALICE)).unwrap();
        assert_eq!(view["room"]["moves"].as_array().unwrap().len(), 1);
        assert_eq!(view["room"]["yourTurn"], true);
        // Alice plays the Easy AI's own rule; the game runs to its end or 60 moves.
        let mut ply = 0u64;
        loop {
            let view = store.chess_view(&room, Some(ALICE)).unwrap();
            if view["room"]["state"] != "playing" || ply > 120 {
                break;
            }
            let position =
                arcade_chess::Position::from_fen(view["room"]["fen"].as_str().unwrap()).unwrap();
            let chosen =
                arcade_chess::ai_move(&position, Level::Easy, ply, Duration::from_millis(10))
                    .unwrap();
            let moved = store
                .chess_move(
                    "alpha",
                    ALICE,
                    &room,
                    &chosen.uci(),
                    &rid(1_000 * (n as u64 + 1) + ply),
                    T0,
                )
                .unwrap();
            assert_eq!(moved["room"]["yourColor"], "black");
            ai_answers(&mut store, &room);
            ply += 1;
        }
        // Wrong turn and illegal moves are refused.
        let view = store.chess_view(&room, Some(ALICE)).unwrap();
        if view["room"]["state"] == "playing" {
            assert_eq!(
                refused(
                    store
                        .chess_move("alpha", ALICE, &room, "a1a1", &rid(99_000 + n as u64), T0)
                        .unwrap_err()
                ),
                "illegal-move"
            );
            store.chess_resign(ALICE, &room, T0).unwrap();
        }
        let over = store.chess_view(&room, Some(ALICE)).unwrap();
        assert_eq!(over["room"]["state"], "over");
        assert!(over["room"]["result"].as_str().unwrap().len() > 3);
    }
    // No rating changes against the computer.
    assert_eq!(store.chess_rating(ALICE).unwrap()["games"], 0);
    store.verify().unwrap();
}

#[test]
fn a_chess_wager_is_a_pot_of_bought_tokens_the_winner_takes_and_elo_moves() {
    let mut store = store();
    approve(&mut store, "chess");
    give(&mut store, ALICE, "cashable", 30, 1);
    give(&mut store, ALICE, "bonus", 50, 2);
    give(&mut store, BOB, "cashable", 30, 3);
    // Free tokens can't be wagered.
    give(&mut store, "76561198000000103", "bonus", 50, 4);
    assert_eq!(
        refused(
            store
                .chess_invite("alpha", "76561198000000103", ALICE, 10, &rid(5), T0)
                .unwrap_err()
        ),
        "not-enough-bought"
    );
    let invite = store
        .chess_invite("alpha", ALICE, BOB, 10, &rid(6), T0)
        .unwrap();
    let room = invite["room"]["room"].as_str().unwrap().to_string();
    assert_eq!(invite["room"]["state"], "waiting");
    // Only the invited player may join; nothing is staked before that.
    assert_eq!(
        refused(
            store
                .chess_join("alpha", "76561198000000103", &room, &rid(7), T0)
                .unwrap_err()
        ),
        "not-invited"
    );
    assert_eq!(wallet(&store, ALICE), (50, 30));
    store.chess_join("alpha", BOB, &room, &rid(8), T0).unwrap();
    assert_eq!(wallet(&store, ALICE), (50, 20));
    assert_eq!(wallet(&store, BOB), (0, 20));
    // Fool's mate: Black (Bob) wins the pot.
    for (n, (steam, uci)) in [
        (ALICE, "f2f3"),
        (BOB, "e7e5"),
        (ALICE, "g2g4"),
        (BOB, "d8h4"),
    ]
    .into_iter()
    .enumerate()
    {
        // Out of turn is refused.
        let other = if steam == ALICE { BOB } else { ALICE };
        assert_eq!(
            refused(
                store
                    .chess_move("alpha", other, &room, uci, &rid(100 + n as u64), T0)
                    .unwrap_err()
            ),
            "not-your-turn"
        );
        store
            .chess_move("alpha", steam, &room, uci, &rid(200 + n as u64), T0)
            .unwrap();
    }
    let over = store.chess_view(&room, None).unwrap();
    assert_eq!(over["room"]["state"], "over");
    assert!(
        over["room"]["result"]
            .as_str()
            .unwrap()
            .starts_with("Black wins (checkmate)")
    );
    assert_eq!(wallet(&store, ALICE), (50, 20));
    assert_eq!(wallet(&store, BOB), (0, 40));
    let (alice, bob) = (
        store.chess_rating(ALICE).unwrap(),
        store.chess_rating(BOB).unwrap(),
    );
    assert_eq!(alice["elo"], 1184);
    assert_eq!(bob["elo"], 1216);
    // The won pot isn't counted as a loss for Bob's limit.
    assert_eq!(store.player_limits(BOB, T0).unwrap()["lostToday"], -10);
    assert_eq!(store.player_limits(ALICE, T0).unwrap()["lostToday"], 10);
    store.verify().unwrap();
}

#[test]
fn chess_clocks_forfeit_after_two_misses_and_invitations_expire() {
    let mut store = store();
    approve(&mut store, "chess");
    give(&mut store, ALICE, "cashable", 10, 1);
    give(&mut store, BOB, "cashable", 10, 2);
    let room = store
        .chess_invite("alpha", ALICE, BOB, 5, &rid(3), T0)
        .unwrap()["room"]["room"]
        .as_str()
        .unwrap()
        .to_string();
    store.chess_join("alpha", BOB, &room, &rid(4), T0).unwrap();
    store
        .chess_move("alpha", ALICE, &room, "e2e4", &rid(5), T0)
        .unwrap();
    // Bob misses his clock once (a warning), then again (forfeit).
    assert_eq!(store.sweep_games(T0 + 61_000).unwrap()["chessForfeited"], 0);
    assert_eq!(
        store.chess_view(&room, None).unwrap()["room"]["missed"]["black"],
        1
    );
    assert_eq!(
        store.sweep_games(T0 + 122_000).unwrap()["chessForfeited"],
        1
    );
    let over = store.chess_view(&room, None).unwrap();
    assert!(
        over["room"]["result"]
            .as_str()
            .unwrap()
            .contains("missed the clock twice")
    );
    assert_eq!(wallet(&store, ALICE), (0, 15));
    assert_eq!(wallet(&store, BOB), (0, 5));

    // An invitation nobody accepts expires, and nothing was staked.
    let invite = store
        .chess_invite("alpha", ALICE, BOB, 0, &rid(6), T0)
        .unwrap();
    let late = invite["room"]["room"].as_str().unwrap().to_string();
    assert_eq!(
        store.sweep_games(T0 + 130_000).unwrap()["invitesExpired"],
        1
    );
    assert_eq!(
        refused(
            store
                .chess_join("alpha", BOB, &late, &rid(7), T0 + 130_000)
                .unwrap_err()
        ),
        "not-invited"
    );
    store.verify().unwrap();
}

#[test]
fn snake_runs_are_issued_finished_once_and_never_faster_than_the_clock() {
    let mut store = store();
    assert_eq!(
        refused(store.snake_start("alpha", ALICE, &rid(1), T0).unwrap_err()),
        "game-closed"
    );
    approve(&mut store, "snake");
    let run = store.snake_start("alpha", ALICE, &rid(2), T0).unwrap();
    assert_eq!(run["rulesVersion"], "snake/1");
    assert_eq!(run["maxTicks"], 72_000);
    assert_eq!(run["seed"].as_str().unwrap().len(), 64);
    let id = run["run"].as_str().unwrap().to_string();
    // Someone else's run.
    assert_eq!(
        refused(
            store
                .snake_finish("alpha", BOB, &id, true, "", 50, 600, &rid(3), T0 + 20_000)
                .unwrap_err()
        ),
        "not-your-run"
    );
    // 6,000 ticks (100 s) after 10 s is too fast.
    let fast = store
        .snake_finish(
            "alpha",
            ALICE,
            &id,
            true,
            "",
            500,
            6_000,
            &rid(4),
            T0 + 10_000,
        )
        .unwrap();
    assert_eq!(fast["state"], "refused");
    assert_eq!(fast["reason"], "too-fast");
    assert_eq!(
        refused(
            store
                .snake_finish(
                    "alpha",
                    ALICE,
                    &id,
                    true,
                    "",
                    500,
                    600,
                    &rid(5),
                    T0 + 20_000
                )
                .unwrap_err()
        ),
        "run-finished"
    );

    let run = store.snake_start("alpha", ALICE, &rid(6), T0).unwrap();
    let id = run["run"].as_str().unwrap().to_string();
    let done = store
        .snake_finish(
            "alpha",
            ALICE,
            &id,
            true,
            "",
            120,
            1_200,
            &rid(7),
            T0 + 21_000,
        )
        .unwrap();
    assert_eq!(done["state"], "verified");
    assert_eq!(done["best"], 120);
    // The node refused a forged log: recorded, not scored.
    let run = store.snake_start("alpha", ALICE, &rid(8), T0).unwrap();
    let id = run["run"].as_str().unwrap().to_string();
    let forged = store
        .snake_finish(
            "alpha",
            ALICE,
            &id,
            false,
            "illegal-input",
            0,
            0,
            &rid(9),
            T0 + 5_000,
        )
        .unwrap();
    assert_eq!(forged["state"], "refused");
    assert_eq!(forged["best"], 120);
    assert_eq!(store.snake_best(10).unwrap()[0]["best"], 120);
    // An unfinished run expires.
    store.snake_start("alpha", BOB, &rid(10), T0).unwrap();
    assert_eq!(
        store.sweep_games(T0 + 2 * 3_600_000).unwrap()["snakeExpired"],
        1
    );
    // Snake touches no tokens.
    store.verify().unwrap();
    assert_eq!(wallet(&store, ALICE), (0, 0));
}

/// L9-06 #1: a day's secret stays hidden while a hand seeded from it is open,
/// even after midnight, and the owner's day offset can't reveal it early.
#[test]
fn a_days_secret_stays_hidden_while_a_hand_from_it_is_open() {
    let mut store = store();
    approve(&mut store, "blackjack");
    give(&mut store, ALICE, "bonus", 100, 1);
    let midnight = (T0 / DAY_MS + 1) * DAY_MS;
    let day = midnight / DAY_MS - 1;
    // Deal 1 s before the UTC rollover until a hand stays open.
    let mut n = 0;
    let deal = loop {
        n += 1;
        let deal = store
            .blackjack_deal("alpha", ALICE, 5, &rid(500 + n), midnight - 1_000)
            .unwrap();
        if deal["settled"].is_null() {
            break deal;
        }
        assert!(n < 50);
    };
    assert_eq!(deal["seedDay"], day);
    let after = store.epoch(day, midnight + 1_000).unwrap();
    assert_eq!(after["secret"], Value::Null, "{after}");
    assert_eq!(after["roundsOpen"], true);
    // A day offset that moves the cluster day forward changes nothing.
    store
        .put_setting("day_timezone", &json!("+12:00"), "owner", midnight - 2_000)
        .unwrap();
    assert_eq!(
        store.epoch(day, midnight - 1_500).unwrap()["secret"],
        Value::Null
    );
    // Once the hand settles, the secret is shown and matches the commit.
    let mut response = store
        .blackjack_act("alpha", ALICE, "stand", &rid(600), midnight + 2_000)
        .unwrap();
    while response["settled"].is_null() {
        response = store
            .blackjack_act("alpha", ALICE, "stand", &rid(601), midnight + 3_000)
            .unwrap();
    }
    let revealed = store.epoch(day, midnight + 3_000).unwrap();
    assert_eq!(revealed["roundsOpen"], false);
    let secret = hex_bytes(revealed["secret"].as_str().unwrap());
    assert_eq!(
        arcade_rng::commit(&secret.clone().try_into().unwrap()),
        revealed["commit"]
    );
    let seed = arcade_rng::round_seed(
        &secret,
        &format!(
            "{}:{}",
            deal["round"].as_str().unwrap(),
            deal["nonce"].as_str().unwrap()
        ),
    );
    assert_eq!(arcade_rng::commit(&seed), deal["commit"]);
    // A clock that steps back into a revealed day can't seed from it.
    assert_eq!(
        refused(
            store
                .blackjack_deal("alpha", ALICE, 5, &rid(650), midnight - 10_000)
                .unwrap_err()
        ),
        "clock-behind"
    );
    // Looking at a hand from a revealed day still works (only new deals are refused).
    let current = store
        .blackjack_current(ALICE, midnight + 5_000)
        .unwrap()
        .unwrap();
    assert_eq!(current["round"], deal["round"]);
    assert_eq!(current["settled"]["seed"].as_str().unwrap().len(), 64);
    // The next day's commitment already exists before its first deal.
    assert_eq!(
        store.epoch(day + 1, midnight + 5_000).unwrap()["secret"],
        Value::Null
    );
    // A chess pot holds no seed, so an open wager never delays a reveal.
    approve(&mut store, "chess");
    give(&mut store, ALICE, "cashable", 10, 2);
    give(&mut store, BOB, "cashable", 10, 3);
    let room = store
        .chess_invite("alpha", ALICE, BOB, 5, &rid(700), midnight - 500)
        .unwrap()["room"]["room"]
        .as_str()
        .unwrap()
        .to_string();
    store
        .chess_join("alpha", BOB, &room, &rid(701), midnight - 400)
        .unwrap();
    assert_eq!(
        store.epoch(day, midnight + 4_000).unwrap()["roundsOpen"],
        false
    );
    store.verify().unwrap();
}

/// L9-06 #2: one open snake run per player; a new start ends the old one.
#[test]
fn a_new_snake_start_ends_the_players_previous_run() {
    let mut store = store();
    approve(&mut store, "snake");
    let first = store.snake_start("alpha", ALICE, &rid(1), T0).unwrap();
    let other = store.snake_start("alpha", BOB, &rid(2), T0).unwrap();
    let second = store.snake_start("alpha", ALICE, &rid(3), T0).unwrap();
    assert_ne!(first["run"], second["run"]);
    let old = first["run"].as_str().unwrap();
    assert_eq!(
        refused(
            store
                .snake_finish("alpha", ALICE, old, true, "", 10, 100, &rid(4), T0 + 20_000)
                .unwrap_err()
        ),
        "run-finished"
    );
    // Bob's run is untouched by Alice's starts.
    let bob = store
        .snake_finish(
            "alpha",
            BOB,
            other["run"].as_str().unwrap(),
            true,
            "",
            10,
            100,
            &rid(5),
            T0 + 20_000,
        )
        .unwrap();
    assert_eq!(bob["state"], "verified");
    let current = store
        .snake_finish(
            "alpha",
            ALICE,
            second["run"].as_str().unwrap(),
            true,
            "",
            20,
            100,
            &rid(6),
            T0 + 20_000,
        )
        .unwrap();
    assert_eq!(current["state"], "verified");
}
