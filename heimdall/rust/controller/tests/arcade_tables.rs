//! L8 A4, part 3: hold'em tables on the store (no HTTP). Buy-ins, cash-outs
//! and the rake on the ledger; the table's account always equal to its stacks
//! and pot; one table per player; the turn clock; leaving during a hand; the
//! loss limit; a day's secret kept while a hand from it is on; the flow flag.

use heimdall_controller::arcade::{ArcadeError, ArcadeStore};
use heimdall_controller::arcade_games::seed_day;
use serde_json::{Value, json};
use std::path::Path;

const T0: i64 = 1_800_000_000_000;
const P: [&str; 4] = [
    "76561198000000501",
    "76561198000000502",
    "76561198000000503",
    "76561198000000504",
];

fn rid(n: u64) -> String {
    format!("{:032x}", 0xa43_0000_0000_u64 + n)
}

fn store() -> ArcadeStore {
    let mut store = ArcadeStore::open(Path::new(":memory:")).unwrap();
    store
        .put_setting("enabled", &json!(true), "test", T0)
        .unwrap();
    store
        .put_setting("home_nodes", &json!(["alpha", "beta"]), "test", T0)
        .unwrap();
    store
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

fn tokens(store: &ArcadeStore, steam: &str) -> (i64, i64) {
    let wallet = store.wallet(steam, T0).unwrap();
    (
        wallet["bonus"].as_i64().unwrap(),
        wallet["cashable"].as_i64().unwrap(),
    )
}

fn invariant(store: &ArcadeStore, table: &str) {
    let (chips, account) = store.holdem_escrow(table).unwrap();
    assert_eq!(
        chips, account,
        "the table's account holds its stacks and pot"
    );
}

/// The node each test player sits down from (P[1] on beta, the rest on alpha).
fn node_of(steam: &str) -> &'static str {
    if steam == P[1] { "beta" } else { "alpha" }
}

/// The seat whose turn it is, by its Steam ID.
fn to_act(view: &Value) -> Option<String> {
    view["seats"]
        .as_array()
        .unwrap()
        .iter()
        .find(|seat| seat["toAct"] == true)
        .map(|seat| seat["steam"].as_str().unwrap().to_string())
}

fn setup(players: usize) -> (ArcadeStore, String) {
    let mut store = store();
    store
        .put_game("holdem", &json!({"approved": true}), "owner", T0)
        .unwrap();
    for (index, steam) in P.iter().enumerate().take(players) {
        store
            .adjust(steam, "bonus", 100, "test", "test", &rid(index as u64), T0)
            .unwrap();
        store
            .adjust(
                steam,
                "cashable",
                200,
                "test",
                "test",
                &rid(10 + index as u64),
                T0,
            )
            .unwrap();
    }
    let open = store
        .holdem_open("alpha", P[0], 1, 100, 6, &rid(20), T0)
        .unwrap();
    let table = open["view"]["table"].as_str().unwrap().to_string();
    (store, table)
}

#[test]
fn holdem_ships_closed() {
    let mut store = store();
    store
        .adjust(P[0], "bonus", 100, "test", "test", &rid(1), T0)
        .unwrap();
    assert_eq!(
        code(
            store
                .holdem_open("alpha", P[0], 1, 100, 6, &rid(2), T0)
                .unwrap_err()
        ),
        "game-closed"
    );
}

#[test]
fn players_sit_from_any_node_and_play_hands_on_the_ledger() {
    let (mut store, table) = setup(3);
    // Free tokens first: the buy-in of 100 took all 100 free tokens.
    assert_eq!(tokens(&store, P[0]), (0, 200));
    invariant(&store, &table);
    // One table at a time, and the buy-in range (20 to 200 big blinds, within the game's limits).
    assert_eq!(
        code(
            store
                .holdem_open("alpha", P[0], 1, 100, 6, &rid(21), T0)
                .unwrap_err()
        ),
        "already-seated"
    );
    assert_eq!(
        code(
            store
                .holdem_join("beta", P[1], &table, 10, &rid(22), T0)
                .unwrap_err()
        ),
        "buy-in-range"
    );
    // A second player from another node: the first hand starts.
    let joined = store
        .holdem_join("beta", P[1], &table, 150, &rid(23), T0)
        .unwrap();
    assert!(joined["view"]["hand"].is_object());
    assert!(joined["handCommit"].is_null() || joined["view"]["handCommit"].is_string());
    // Each player sees their own hole cards and nobody else's.
    let seen = store.holdem_view(P[1], None, T0).unwrap().unwrap();
    let holes: Vec<usize> = seen["seats"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|seat| seat["empty"].is_null())
        .map(|seat| seat["hole"].as_array().unwrap().len())
        .collect();
    assert_eq!(holes.iter().filter(|cards| **cards == 2).count(), 1);
    // A spectator sees no hole cards.
    let spectator = store.holdem_view(P[2], Some(&table), T0).unwrap().unwrap();
    assert!(
        spectator["seats"]
            .as_array()
            .unwrap()
            .iter()
            .all(|seat| seat["hole"].as_array().is_none_or(Vec::is_empty))
    );
    store
        .holdem_join("alpha", P[2], &table, 100, &rid(24), T0)
        .unwrap();
    invariant(&store, &table);
    // Play up to 60 actions: whoever is to act calls when they can, else checks.
    let mut hands = 0;
    for n in 100u64..160 {
        let view = store.holdem_view(P[0], Some(&table), T0).unwrap().unwrap();
        let Some(steam) = to_act(&view) else { break };
        let mine = store.holdem_view(&steam, None, T0).unwrap().unwrap();
        let legal: Vec<&str> = mine["legal"]
            .as_array()
            .unwrap()
            .iter()
            .map(|l| l.as_str().unwrap())
            .collect();
        let action = if legal.contains(&"check") {
            "check"
        } else {
            "call"
        };
        let after = store
            .holdem_act(node_of(&steam), &steam, action, &rid(n), T0 + n as i64)
            .unwrap();
        if after["view"]["lastHand"]["seed"].is_string() && hands == 0 {
            hands = 1;
            // The finished hand's seed matches the commit shown when it started.
            let seed = heimdall_controller::arcade_rng::unhex32(
                after["view"]["lastHand"]["seed"].as_str().unwrap(),
            )
            .unwrap();
            assert_eq!(
                heimdall_controller::arcade_rng::commit(&seed),
                after["view"]["lastHand"]["commit"]
            );
        }
        invariant(&store, &table);
    }
    assert_eq!(hands, 1, "at least one hand played to the end");
    // Not your turn, and not seated.
    let view = store.holdem_view(P[0], Some(&table), T0).unwrap().unwrap();
    let waiting = P[..3]
        .iter()
        .find(|steam| Some(steam.to_string()) != to_act(&view))
        .unwrap();
    assert_eq!(
        code(
            store
                .holdem_act("alpha", waiting, "check", &rid(900), T0)
                .unwrap_err()
        ),
        "not-your-turn"
    );
    assert_eq!(
        code(
            store
                .holdem_act("alpha", P[3], "check", &rid(901), T0)
                .unwrap_err()
        ),
        "not-seated"
    );
    store.verify().unwrap();
}

#[test]
fn leaving_between_hands_cashes_out_and_during_a_hand_folds_first() {
    let (mut store, table) = setup(2);
    // Alone at the table (no hand): leaving returns the buy-in at once.
    let left = store.holdem_leave("alpha", P[0], &rid(30), T0).unwrap();
    assert_eq!(left["returned"], 100);
    assert_eq!(tokens(&store, P[0]), (100, 200));
    // Two players: a hand starts; leaving during it folds and goes when it ends.
    store
        .holdem_join("alpha", P[0], &table, 100, &rid(31), T0)
        .unwrap_err();
    let open = store
        .holdem_open("alpha", P[0], 1, 100, 6, &rid(32), T0)
        .unwrap();
    let table = open["view"]["table"].as_str().unwrap().to_string();
    store
        .holdem_join("beta", P[1], &table, 100, &rid(33), T0)
        .unwrap();
    let view = store.holdem_view(P[0], None, T0).unwrap().unwrap();
    let first = to_act(&view).unwrap();
    let other = if first == P[0] { P[1] } else { P[0] };
    let leaving = store
        .holdem_leave(node_of(&first), &first, &rid(34), T0)
        .unwrap();
    // It was their turn: they folded, the hand is over, so they are gone already.
    assert_eq!(leaving["leavingAfterHand"], true);
    let after = store.holdem_view(other, None, T0).unwrap().unwrap();
    assert!(
        after["seats"]
            .as_array()
            .unwrap()
            .iter()
            .all(|seat| seat["steam"] != first.as_str())
    );
    let (bonus, cashable) = tokens(&store, &first);
    assert_eq!(
        bonus + cashable,
        300 - 1,
        "the folding small blind lost one token"
    );
    invariant(&store, &table);
    store.verify().unwrap();
}

#[test]
fn the_turn_clock_checks_or_folds_and_the_rake_goes_to_the_house() {
    let (mut store, table) = setup(2);
    store
        .holdem_join("beta", P[1], &table, 100, &rid(40), T0)
        .unwrap();
    // Nobody acts: the sweeper folds the seat facing the big blind.
    let swept = store.sweep_games(T0 + 31_000).unwrap();
    assert_eq!(swept["holdemTimedOut"], 1);
    invariant(&store, &table);
    // A hand to the river with a raise: the rake (5 %, cap 10) goes to the mint.
    let mut n = 50;
    loop {
        let view = store.holdem_view(P[0], Some(&table), T0).unwrap().unwrap();
        let Some(steam) = to_act(&view) else { break };
        let street = view["hand"]["street"].as_str().unwrap().to_string();
        let mine = store.holdem_view(&steam, None, T0).unwrap().unwrap();
        let legal: Vec<&str> = mine["legal"]
            .as_array()
            .unwrap()
            .iter()
            .map(|l| l.as_str().unwrap())
            .collect();
        let action =
            if street == "preflop" && legal.contains(&"raise") && view["hand"]["currentBet"] == 2 {
                "raise:40".to_string()
            } else if legal.contains(&"check") {
                "check".to_string()
            } else {
                "call".to_string()
            };
        let after = store
            .holdem_act(
                node_of(&steam),
                &steam,
                &action,
                &rid(n),
                T0 + 32_000 + n as i64,
            )
            .unwrap();
        n += 1;
        if after["view"]["last"]["number"] == 2 {
            assert_eq!(after["view"]["last"]["rake"], 4, "5 % of a pot of 80");
            break;
        }
        assert!(n < 100);
    }
    invariant(&store, &table);
    store.verify().unwrap();
}

#[test]
fn buy_ins_count_toward_the_loss_limit() {
    let (mut store, _) = setup(2);
    store.set_loss_limit(P[1], Some(120), T0).unwrap();
    let tables = store.holdem_tables().unwrap();
    let table = tables[0]["table"].as_str().unwrap().to_string();
    assert_eq!(
        code(
            store
                .holdem_join("beta", P[1], &table, 150, &rid(60), T0)
                .unwrap_err()
        ),
        "loss-limit"
    );
    store
        .holdem_join("beta", P[1], &table, 100, &rid(61), T0)
        .unwrap();
}

#[test]
fn a_days_secret_waits_for_the_hand_seeded_from_it() {
    let (mut store, table) = setup(2);
    store
        .holdem_join("beta", P[1], &table, 100, &rid(70), T0)
        .unwrap();
    let day = seed_day(T0);
    // The next day: the hand from today is still on, so today's secret stays hidden.
    let next = (day + 1) * 86_400_000 + 1000;
    let epoch = store.epoch(day, next).unwrap();
    assert!(epoch["secret"].is_null());
    assert_eq!(epoch["roundsOpen"], true);
}

#[test]
fn one_way_chip_flow_between_two_players_is_listed_for_the_owner() {
    let (mut store, table) = setup(2);
    store
        .holdem_join("beta", P[1], &table, 100, &rid(80), T0)
        .unwrap();
    // P[1] folds whenever it is their turn: their blinds flow to P[0].
    for n in 81u64..121 {
        let view = store.holdem_view(P[0], Some(&table), T0).unwrap().unwrap();
        let Some(steam) = to_act(&view) else { break };
        let action = if steam == P[1] {
            "fold"
        } else {
            let mine = store.holdem_view(&steam, None, T0).unwrap().unwrap();
            if mine["legal"]
                .as_array()
                .unwrap()
                .iter()
                .any(|l| l == "check")
            {
                "check"
            } else {
                "call"
            }
        };
        store
            .holdem_act(node_of(&steam), &steam, action, &rid(n), T0 + n as i64)
            .unwrap();
    }
    let flows = store.holdem_flows(7, 5, T0 + 1000).unwrap();
    assert_eq!(flows[0]["from"], P[1]);
    assert_eq!(flows[0]["to"], P[0]);
    assert!(flows[0]["net"].as_i64().unwrap() >= 5);
    // A threshold above it lists nothing.
    assert!(
        store
            .holdem_flows(7, 100_000, T0 + 1000)
            .unwrap()
            .is_empty()
    );
    invariant(&store, &table);
}

// ---- 10,000 dice pot tables ------------------------------------------------------------

use heimdall_controller::arcade_dice::{DicePot, REFERENCE as DICE_REFERENCE, TARGET};

/// The reference strategy's move for the current player of a pot game.
fn pot_move(game: &DicePot) -> String {
    let view = heimdall_controller::arcade_dice::Dice::new(&[0; 32]);
    let mut view = view;
    view.banked = game.players[game.current].banked;
    view.turn_points = game.turn_points;
    view.roll = game.roll.clone();
    DICE_REFERENCE[0].choose(&view).text()
}

#[test]
fn pot_games_end_with_a_last_round_and_replay() {
    let mut rng = heimdall_controller::arcade_rng::ChaCha::from_seed(&[51; 32]);
    for game_number in 0..200 {
        let players: Vec<String> = (0..2 + game_number % 5).map(|n| format!("p{n}")).collect();
        let mut seed = [0u8; 32];
        for chunk in seed.chunks_mut(4) {
            chunk.copy_from_slice(&rng.next_u32().to_le_bytes());
        }
        let mut game = DicePot::new(&seed, &players);
        let mut steps = 0;
        while !game.over {
            let seat = game.current;
            let action =
                heimdall_controller::arcade_dice::DiceAction::parse(&pot_move(&game)).unwrap();
            game.act(seat, action).unwrap();
            steps += 1;
            assert!(steps < 20_000);
        }
        assert!(!game.winners.is_empty());
        let top = game
            .players
            .iter()
            .map(|player| player.banked)
            .max()
            .unwrap();
        // Either someone reached 10,000 and everyone else had their last turn, or the rounds ran out.
        assert!(top >= TARGET || game.round > heimdall_controller::arcade_dice::POT_MAX_ROUNDS);
        let again = DicePot::replay(&seed, &players, &game.actions).unwrap();
        assert_eq!(again.winners, game.winners);
        assert_eq!(
            again.players.iter().map(|p| p.banked).collect::<Vec<_>>(),
            game.players.iter().map(|p| p.banked).collect::<Vec<_>>()
        );
    }
    // Only the player whose turn it is may play; one who leaves forfeits.
    let players = vec!["a".to_string(), "b".to_string(), "c".to_string()];
    let mut game = DicePot::new(&[9; 32], &players);
    let other = (game.current + 1) % 3;
    assert_eq!(
        game.act(
            other,
            heimdall_controller::arcade_dice::DiceAction::Bank(Vec::new())
        ),
        Err("not-your-turn")
    );
    game.auto_turn().unwrap();
    let first = game.current;
    game.leave(first).unwrap();
    let second = game.current;
    game.leave(second).unwrap();
    assert!(game.over);
    assert_eq!(game.winners.len(), 1);
    assert!(game.players[game.winners[0]].active);
    let again = DicePot::replay(&[9; 32], &players, &game.actions).unwrap();
    assert_eq!(again.winners, game.winners);
}

#[test]
fn a_dice_pot_table_pays_its_winner_the_pot_less_the_rake() {
    let mut store = store();
    for (index, steam) in P.iter().enumerate().take(3) {
        store
            .adjust(
                steam,
                "bonus",
                30,
                "test",
                "test",
                &rid(800 + index as u64),
                T0,
            )
            .unwrap();
        store
            .adjust(
                steam,
                "cashable",
                30,
                "test",
                "test",
                &rid(810 + index as u64),
                T0,
            )
            .unwrap();
    }
    assert_eq!(
        code(
            store
                .dice_table_open("alpha", P[0], 20, 3, &rid(820), T0)
                .unwrap_err()
        ),
        "game-closed"
    );
    store
        .put_game("dice_table", &json!({"approved": true}), "owner", T0)
        .unwrap();
    let open = store
        .dice_table_open("alpha", P[0], 20, 3, &rid(821), T0)
        .unwrap();
    let table = open["view"]["table"].as_str().unwrap().to_string();
    assert_eq!(store.dice_tables().unwrap().len(), 1);
    // Leaving before the start refunds the entry.
    store
        .dice_table_join("beta", P[1], &table, &rid(822), T0)
        .unwrap();
    let left = store.dice_table_leave("beta", P[1], &rid(823), T0).unwrap();
    assert_eq!(left["refunded"], 20);
    assert_eq!(tokens(&store, P[1]).0 + tokens(&store, P[1]).1, 60);
    store
        .dice_table_join("beta", P[1], &table, &rid(824), T0)
        .unwrap();
    let full = store
        .dice_table_join("alpha", P[2], &table, &rid(825), T0)
        .unwrap();
    assert!(full["view"]["game"].is_object(), "full: the game starts");
    assert!(full["view"]["commit"].is_string());
    let (entries, account) = store.dice_table_escrow(&table).unwrap();
    assert_eq!(entries, account);
    // The house's clock plays one turn; then everyone plays the reference strategy to the end.
    let swept = store.sweep_games(T0 + 61_000).unwrap();
    assert_eq!(swept["diceTableTurns"], 1);
    let mut n = 900;
    loop {
        let view = store.dice_table_view(P[0], Some(&table)).unwrap().unwrap();
        if view["result"].is_object() {
            break;
        }
        let game = &view["game"];
        let seat = game["current"].as_u64().unwrap() as usize;
        let steam = view["players"][seat].as_str().unwrap().to_string();
        let mut mirror = heimdall_controller::arcade_dice::Dice::new(&[0; 32]);
        mirror.banked = game["players"][seat]["banked"].as_u64().unwrap() as u32;
        mirror.turn_points = game["turnPoints"].as_u64().unwrap() as u32;
        mirror.roll = game["roll"]
            .as_array()
            .unwrap()
            .iter()
            .map(|d| d.as_u64().unwrap() as u8)
            .collect();
        let action = DICE_REFERENCE[0].choose(&mirror).text();
        store
            .dice_table_act(
                node_of(&steam),
                &steam,
                &action,
                &rid(n),
                T0 + 70_000 + n as i64,
            )
            .unwrap();
        n += 1;
        assert!(n < 5000);
    }
    let view = store.dice_table_view(P[0], Some(&table)).unwrap().unwrap();
    let result = &view["result"];
    // A pot of 60: 5 % is 3 (under the cap of 10); 57 to the winner(s).
    assert_eq!(result["rake"], 3);
    let paid: i64 = result["paid"]
        .as_array()
        .unwrap()
        .iter()
        .map(|p| p["tokens"].as_i64().unwrap())
        .sum();
    assert_eq!(paid, 57);
    assert!(result["seed"].is_string());
    let (_, account) = store.dice_table_escrow(&table).unwrap();
    assert_eq!(account.total(), 0, "the table's account is empty once paid");
    // Seats are free again.
    assert!(store.dice_table_view(P[0], None).unwrap().is_none());
    // L9-15 #8: the pot's result is in the owner's flow view.
    assert!(!store.holdem_flows(7, 1, T0 + 80_000).unwrap().is_empty());
    store.verify().unwrap();
}

// ---- Klang Roulette's shared wheel -------------------------------------------------------

fn wheel_store() -> ArcadeStore {
    let mut store = store();
    for (index, steam) in P.iter().enumerate().take(3) {
        store
            .adjust(
                steam,
                "bonus",
                50,
                "test",
                "test",
                &rid(1000 + index as u64),
                T0,
            )
            .unwrap();
        store
            .adjust(
                steam,
                "cashable",
                50,
                "test",
                "test",
                &rid(1010 + index as u64),
                T0,
            )
            .unwrap();
    }
    store
}

#[test]
fn a_shared_wheel_spins_once_for_everyone_who_bet() {
    let mut store = wheel_store();
    assert_eq!(
        code(store.wheel_open("alpha", P[0], &rid(1100), T0).unwrap_err()),
        "game-closed"
    );
    store
        .put_game("roulette", &json!({"approved": true}), "owner", T0)
        .unwrap();
    let open = store.wheel_open("alpha", P[0], &rid(1101), T0).unwrap();
    let wheel = open["view"]["wheel"].as_str().unwrap().to_string();
    store
        .wheel_join("beta", P[1], &wheel, &rid(1102), T0)
        .unwrap();
    assert_eq!(store.wheels().unwrap()[0]["seats"], 2);
    // The first bet opens the betting window, with the spin's commit.
    let first = store
        .wheel_bet(
            "alpha",
            P[0],
            &[("red".into(), 10), ("17".into(), 2)],
            &rid(1103),
            T0,
        )
        .unwrap();
    let commit = first["view"]["window"]["commit"]
        .as_str()
        .unwrap()
        .to_string();
    assert_eq!(first["view"]["window"]["closesUnixMs"], T0 + 30_000);
    // One set of bets a player a spin, each within the table maximum (L9-14 #1).
    assert_eq!(
        code(
            store
                .wheel_bet("alpha", P[0], &[("black".into(), 1)], &rid(1104), T0)
                .unwrap_err()
        ),
        "already-bet"
    );
    assert_eq!(
        code(
            store
                .wheel_bet("beta", P[1], &[("black".into(), 101)], &rid(1105), T0)
                .unwrap_err()
        ),
        "bet-range"
    );
    store
        .wheel_bet(
            "beta",
            P[1],
            &[("black".into(), 10), ("dozen1".into(), 5)],
            &rid(1106),
            T0 + 1000,
        )
        .unwrap();
    // Not everyone is ready: no spin yet.
    let waiting = store
        .wheel_ready("alpha", P[0], &rid(1107), T0 + 2000)
        .unwrap();
    assert!(waiting["view"]["last"].is_null());
    // Everyone who bet is ready: the wheel spins once for both.
    let spun = store
        .wheel_ready("beta", P[1], &rid(1108), T0 + 3000)
        .unwrap();
    let last = &spun["view"]["last"];
    let pocket = last["pocket"].as_u64().unwrap() as u8;
    assert_eq!(last["commit"], commit.as_str());
    let seed = heimdall_controller::arcade_rng::unhex32(last["seed"].as_str().unwrap()).unwrap();
    assert_eq!(heimdall_controller::arcade_rng::commit(&seed), commit);
    assert_eq!(
        heimdall_controller::arcade_casino::roulette_pocket(&seed),
        pocket
    );
    use heimdall_controller::arcade_casino::{RouletteBet, roulette_payout};
    let want = [
        roulette_payout(
            &[(RouletteBet::Red, 10), (RouletteBet::Number(17), 2)],
            pocket,
        ),
        roulette_payout(
            &[(RouletteBet::Black, 10), (RouletteBet::Dozen(1), 5)],
            pocket,
        ),
    ];
    let paid: Vec<i64> = last["paid"]
        .as_array()
        .unwrap()
        .iter()
        .map(|p| p["payout"].as_i64().unwrap())
        .collect();
    assert_eq!(paid, want);
    let (b0, c0) = tokens(&store, P[0]);
    assert_eq!(b0 + c0, 100 - 12 + want[0]);
    assert_eq!(spun["view"]["spin"], 2);
    assert!(spun["view"]["window"].is_null());
    store.verify().unwrap();
}

#[test]
fn a_wheel_spins_when_its_window_closes_even_for_a_player_who_left() {
    let mut store = wheel_store();
    store
        .put_game("roulette", &json!({"approved": true}), "owner", T0)
        .unwrap();
    let open = store.wheel_open("alpha", P[0], &rid(1200), T0).unwrap();
    let wheel = open["view"]["wheel"].as_str().unwrap().to_string();
    store
        .wheel_join("alpha", P[1], &wheel, &rid(1201), T0)
        .unwrap();
    store
        .wheel_bet("alpha", P[0], &[("odd".into(), 5)], &rid(1202), T0)
        .unwrap();
    store
        .wheel_bet("alpha", P[1], &[("even".into(), 5)], &rid(1203), T0)
        .unwrap();
    // P[1] leaves: their bets still settle on the spin.
    store.wheel_leave("alpha", P[1], &rid(1204), T0).unwrap();
    assert_eq!(store.sweep_games(T0 + 29_000).unwrap()["wheelsSpun"], 0);
    assert_eq!(store.sweep_games(T0 + 31_000).unwrap()["wheelsSpun"], 1);
    let view = store.wheel_view(P[0], None).unwrap().unwrap();
    let paid = view["last"]["paid"].as_array().unwrap();
    assert_eq!(paid.len(), 2);
    let pocket = view["last"]["pocket"].as_u64().unwrap();
    let (b1, c1) = tokens(&store, P[1]);
    let back = if pocket != 0 && pocket.is_multiple_of(2) {
        10
    } else {
        0
    };
    assert_eq!(b1 + c1, 100 - 5 + back);
    store.verify().unwrap();
}

// ---- L9-15 fixes ---------------------------------------------------------------------------

/// Every legal-enough move to end a hand: check when it can, else call.
fn check_or_call(store: &ArcadeStore, steam: &str) -> &'static str {
    let mine = store.holdem_view(steam, None, T0).unwrap().unwrap();
    if mine["legal"]
        .as_array()
        .unwrap()
        .iter()
        .any(|l| l == "check")
    {
        "check"
    } else {
        "call"
    }
}

#[test]
fn l9_15_a_folded_leaver_keeps_their_seat_until_the_hand_ends() {
    let (mut store, table) = setup(3);
    store
        .holdem_join("beta", P[1], &table, 100, &rid(1300), T0)
        .unwrap();
    store
        .holdem_join("alpha", P[2], &table, 100, &rid(1301), T0)
        .unwrap();
    invariant(&store, &table);
    // The first hand started heads-up when P[1] sat down: play it out.
    for n in 1320u64..1340 {
        let view = store.holdem_view(P[0], Some(&table), T0).unwrap().unwrap();
        if view["hand"]["number"] != 1 {
            break;
        }
        let steam = to_act(&view).unwrap();
        let action = check_or_call(&store, &steam);
        store
            .holdem_act(node_of(&steam), &steam, action, &rid(n), T0 + n as i64)
            .unwrap();
        invariant(&store, &table);
    }
    // Three-handed preflop: the button calls, the small blind folds, then leaves.
    let view = store.holdem_view(P[0], Some(&table), T0).unwrap().unwrap();
    assert_eq!(
        view["seats"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|seat| seat["inHand"] == true)
            .count(),
        3
    );
    let button = to_act(&view).unwrap();
    store
        .holdem_act(node_of(&button), &button, "call", &rid(1302), T0 + 1)
        .unwrap();
    invariant(&store, &table);
    let view = store.holdem_view(P[0], Some(&table), T0).unwrap().unwrap();
    let small = to_act(&view).unwrap();
    let folded = store
        .holdem_act(node_of(&small), &small, "fold", &rid(1303), T0 + 2)
        .unwrap();
    invariant(&store, &table);
    let kept = folded["view"]["seats"]
        .as_array()
        .unwrap()
        .iter()
        .find(|seat| seat["steam"] == small.as_str())
        .unwrap()["stack"]
        .as_i64()
        .unwrap();
    let left = store
        .holdem_leave(node_of(&small), &small, &rid(1304), T0 + 3)
        .unwrap();
    assert_eq!(
        left["leavingAfterHand"], true,
        "a folded seat stays until the hand ends"
    );
    invariant(&store, &table);
    // Play the hand out: the folder's blind stays in the pot for the winner.
    let hand = view["hand"]["number"].clone();
    for n in 1340u64..1390 {
        let view = store.holdem_view(P[0], Some(&table), T0).unwrap().unwrap();
        if view["hand"]["number"] != hand {
            break;
        }
        let Some(steam) = to_act(&view) else { break };
        let action = check_or_call(&store, &steam);
        store
            .holdem_act(node_of(&steam), &steam, action, &rid(n), T0 + n as i64)
            .unwrap();
        invariant(&store, &table);
    }
    let (bonus, cashable) = tokens(&store, &small);
    assert_eq!(
        bonus + cashable,
        200 + kept,
        "the leaver gets their stack, not their blind"
    );
    let view = store.holdem_view(P[0], Some(&table), T0).unwrap().unwrap();
    assert!(
        view["seats"]
            .as_array()
            .unwrap()
            .iter()
            .all(|seat| seat["steam"] != small.as_str())
    );
    invariant(&store, &table);
    store.verify().unwrap();
}

#[test]
fn l9_15_the_turn_clock_runs_per_decision_and_joins_do_not_reset_it() {
    let (mut store, table) = setup(3);
    store
        .holdem_join("beta", P[1], &table, 100, &rid(1400), T0)
        .unwrap();
    // A third player sits down 20 s into the decision: the clock is not reset.
    store
        .holdem_join("alpha", P[2], &table, 100, &rid(1401), T0 + 20_000)
        .unwrap();
    assert_eq!(store.sweep_games(T0 + 31_000).unwrap()["holdemTimedOut"], 1);
    invariant(&store, &table);
}

#[test]
fn l9_15_seats_answer_only_their_own_node_and_stale_moves_are_refused() {
    let (mut store, table) = setup(2);
    store
        .holdem_join("beta", P[1], &table, 100, &rid(1500), T0)
        .unwrap();
    let view = store.holdem_view(P[0], Some(&table), T0).unwrap().unwrap();
    let first = to_act(&view).unwrap();
    let other_node = if node_of(&first) == "alpha" {
        "beta"
    } else {
        "alpha"
    };
    assert_eq!(
        code(
            store
                .holdem_act(other_node, &first, "call", &rid(1501), T0)
                .unwrap_err()
        ),
        "not-your-node"
    );
    assert_eq!(
        code(
            store
                .holdem_leave(other_node, &first, &rid(1502), T0)
                .unwrap_err()
        ),
        "not-your-node"
    );
    // Another node sees the seat as a spectator would: no hole cards.
    let seen = store
        .holdem_view_from(Some(other_node), &first, None, T0)
        .unwrap()
        .unwrap();
    assert!(
        seen["seats"]
            .as_array()
            .unwrap()
            .iter()
            .all(|seat| seat["hole"].as_array().is_none_or(Vec::is_empty))
    );
    let own = store
        .holdem_view_from(Some(node_of(&first)), &first, None, T0)
        .unwrap()
        .unwrap();
    assert!(
        own["seats"]
            .as_array()
            .unwrap()
            .iter()
            .any(|seat| seat["hole"].as_array().is_some_and(|h| h.len() == 2))
    );
    // A move for another street or hand is refused; the right one lands.
    let number = view["hand"]["number"].as_u64().unwrap();
    assert_eq!(
        code(
            store
                .holdem_act_at(
                    node_of(&first),
                    &first,
                    "call",
                    Some((number, "flop".into())),
                    &rid(1503),
                    T0
                )
                .unwrap_err()
        ),
        "stale-action"
    );
    assert_eq!(
        code(
            store
                .holdem_act_at(
                    node_of(&first),
                    &first,
                    "call",
                    Some((number + 1, "preflop".into())),
                    &rid(1504),
                    T0
                )
                .unwrap_err()
        ),
        "stale-action"
    );
    store
        .holdem_act_at(
            node_of(&first),
            &first,
            "call",
            Some((number, "preflop".into())),
            &rid(1505),
            T0,
        )
        .unwrap();
    // Closing the game stops moves but not leaving (stacks are never trapped).
    store
        .put_game("holdem", &json!({"approved": false}), "owner", T0)
        .unwrap();
    let view = store.holdem_view(P[0], Some(&table), T0).unwrap().unwrap();
    let next = to_act(&view).unwrap();
    assert_eq!(
        code(
            store
                .holdem_act(node_of(&next), &next, "check", &rid(1506), T0)
                .unwrap_err()
        ),
        "game-closed"
    );
    store
        .holdem_leave(node_of(&next), &next, &rid(1507), T0)
        .unwrap();
    invariant(&store, &table);
    store.verify().unwrap();
}

#[test]
fn l9_15_a_sat_out_player_sits_back_in() {
    let (mut store, table) = setup(2);
    store
        .holdem_join("beta", P[1], &table, 100, &rid(1600), T0)
        .unwrap();
    // Nobody acts: the clock folds each in turn until both have missed twice.
    let mut at = T0;
    for _ in 0..8 {
        at += 31_000;
        store.sweep_games(at).unwrap();
        let view = store.holdem_view(P[0], Some(&table), at).unwrap().unwrap();
        if view["hand"].is_null() {
            break;
        }
    }
    let view = store.holdem_view(P[0], Some(&table), at).unwrap().unwrap();
    assert!(view["hand"].is_null(), "both sat out: no hand");
    invariant(&store, &table);
    store
        .holdem_act("alpha", P[0], "back", &rid(1601), at)
        .unwrap();
    let back = store
        .holdem_act("beta", P[1], "back", &rid(1602), at)
        .unwrap();
    assert!(back["view"]["hand"].is_object(), "both back: a hand starts");
    invariant(&store, &table);
    store.verify().unwrap();
}

#[test]
fn l9_15_dice_pot_seats_answer_only_their_own_node() {
    let mut store = store();
    for (index, steam) in P.iter().enumerate().take(2) {
        store
            .adjust(
                steam,
                "bonus",
                50,
                "test",
                "test",
                &rid(1700 + index as u64),
                T0,
            )
            .unwrap();
    }
    store
        .put_game("dice_table", &json!({"approved": true}), "owner", T0)
        .unwrap();
    let open = store
        .dice_table_open("alpha", P[0], 20, 2, &rid(1702), T0)
        .unwrap();
    let table = open["view"]["table"].as_str().unwrap().to_string();
    store
        .dice_table_join("beta", P[1], &table, &rid(1703), T0)
        .unwrap();
    assert_eq!(
        code(
            store
                .dice_table_act("alpha", P[1], "roll", &rid(1704), T0)
                .unwrap_err()
        ),
        "not-your-node"
    );
    assert_eq!(
        code(
            store
                .dice_table_leave("alpha", P[1], &rid(1705), T0)
                .unwrap_err()
        ),
        "not-your-node"
    );
    // A forfeit after the start: the game is played out and the result is in the flow view.
    store
        .dice_table_leave("beta", P[1], &rid(1706), T0)
        .unwrap();
    let mut at = T0;
    for _ in 0..400 {
        at += 61_000;
        store.sweep_games(at).unwrap();
        let view = store.dice_table_view(P[0], Some(&table)).unwrap().unwrap();
        if view["result"].is_object() {
            break;
        }
    }
    let view = store.dice_table_view(P[0], Some(&table)).unwrap().unwrap();
    assert!(view["result"].is_object());
    assert!(!store.holdem_flows(30, 1, at).unwrap().is_empty());
    store.verify().unwrap();
}

#[test]
fn l9_15_no_bets_after_the_window_closes_and_a_leaver_who_bet_is_ready() {
    let mut store = wheel_store();
    store
        .put_game("roulette", &json!({"approved": true}), "owner", T0)
        .unwrap();
    let open = store.wheel_open("alpha", P[0], &rid(1800), T0).unwrap();
    let wheel = open["view"]["wheel"].as_str().unwrap().to_string();
    store
        .wheel_join("beta", P[1], &wheel, &rid(1801), T0)
        .unwrap();
    store
        .wheel_bet("alpha", P[0], &[("red".into(), 5)], &rid(1802), T0)
        .unwrap();
    assert_eq!(
        code(
            store
                .wheel_bet(
                    "beta",
                    P[1],
                    &[("black".into(), 5)],
                    &rid(1803),
                    T0 + 30_000
                )
                .unwrap_err()
        ),
        "betting-closed"
    );
    store
        .wheel_bet(
            "beta",
            P[1],
            &[("black".into(), 5)],
            &rid(1804),
            T0 + 29_000,
        )
        .unwrap();
    store
        .wheel_ready("alpha", P[0], &rid(1805), T0 + 29_100)
        .unwrap();
    // The other bettor leaves: they count as ready, so the wheel spins now.
    store
        .wheel_leave("beta", P[1], &rid(1806), T0 + 29_200)
        .unwrap();
    let view = store.wheel_view(P[0], None).unwrap().unwrap();
    assert_eq!(view["last"]["paid"].as_array().unwrap().len(), 2);
    assert_eq!(view["spin"], 2);
    store.verify().unwrap();
}

#[test]
fn l9_17_a_closed_game_plays_out_its_hand_but_deals_no_more() {
    let (mut store, table) = setup(2);
    store
        .holdem_join("beta", P[1], &table, 100, &rid(1900), T0)
        .unwrap();
    store
        .put_game("holdem", &json!({"approved": false}), "owner", T0)
        .unwrap();
    // The running hand plays out on the clock: the seat facing the big blind folds.
    assert_eq!(store.sweep_games(T0 + 31_000).unwrap()["holdemTimedOut"], 1);
    let view = store
        .holdem_view(P[0], Some(&table), T0 + 31_000)
        .unwrap()
        .unwrap();
    assert!(
        view["hand"].is_null(),
        "no new hand while hold'em is closed"
    );
    // Nothing more to time out, and no more blinds.
    assert_eq!(
        store.sweep_games(T0 + 120_000).unwrap()["holdemTimedOut"],
        0
    );
    let total: i64 = [P[0], P[1]]
        .iter()
        .map(|steam| {
            let (b, c) = tokens(&store, steam);
            b + c
        })
        .sum::<i64>()
        + store.holdem_escrow(&table).unwrap().1.total();
    assert_eq!(
        total, 600,
        "only the one hand's blinds moved, between the players"
    );
    invariant(&store, &table);
    // Both can still leave; reopening deals again.
    store
        .put_game("holdem", &json!({"approved": true}), "owner", T0)
        .unwrap();
    let back = store
        .holdem_act("alpha", P[0], "back", &rid(1901), T0 + 121_000)
        .unwrap();
    assert!(back["view"]["hand"].is_object());
    store.verify().unwrap();
}
