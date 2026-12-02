//! L8 A3: arcade batch 1 against the store (no HTTP): the new games ship
//! closed; replayed runs for every game, with bot flags kept off the boards
//! until the owner clears them; Tower of Hanoi and Mine Sweep; the weekly
//! boards; prizes paid once a week as free tokens, however often the sweeper
//! runs, never past the ceiling, never while the arcade is off.

use heimdall_controller::arcade::{ArcadeError, ArcadeStore};
use heimdall_controller::arcade_boards::{self, monday, week_of, week_start};
use heimdall_controller::arcade_puzzles::{
    Hanoi, Mines, level, mines_minimum_ms, speed_flag, steady_pace,
};
use heimdall_controller::arcade_replay::{rush_replay, tower_replay};
use heimdall_controller::arcade_rng;
use serde_json::{Value, json};
use std::path::Path;

const T0: i64 = 1_800_000_000_000;
const ALICE: &str = "76561198000000201";
const BOB: &str = "76561198000000202";
const CAROL: &str = "76561198000000203";
const DAVE: &str = "76561198000000204";

fn rid(n: u64) -> String {
    format!("{:032x}", 0xa3_0000_0000_u64 + n)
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

fn bonus(store: &ArcadeStore, steam: &str, now: i64) -> i64 {
    store.wallet(steam, now).unwrap()["bonus"].as_i64().unwrap()
}

/// A finished run of a replayed game, `seconds` after it was issued, as an
/// A2 node reports it: a score and no log. L9-13 #2 flags such a run
/// `not-replayed`; with no node flags, the owner then clears it (as after
/// watching it), so these board tests rank node scores. The response is the
/// finish's, with `counted` as it stands after that review.
#[allow(clippy::too_many_arguments)]
fn play(
    store: &mut ArcadeStore,
    steam: &str,
    game: &str,
    score: i64,
    flags: &[&str],
    at: i64,
    seconds: i64,
    n: u64,
) -> Value {
    let start = store.run_start("alpha", steam, game, &rid(n), at).unwrap();
    let run = start["run"].as_str().unwrap().to_string();
    let flags: Vec<String> = flags.iter().map(|flag| flag.to_string()).collect();
    let mut done = store
        .run_finish(
            "alpha",
            steam,
            &run,
            true,
            "",
            score,
            seconds * 60,
            &flags,
            "",
            &rid(n + 1),
            at + seconds * 1000,
        )
        .unwrap();
    if done["flags"] == json!(["not-replayed"]) {
        store
            .clear_flag(&run, "owner", "reviewed", at + seconds * 1000)
            .unwrap();
        done["flags"] = json!([]);
        done["counted"] = json!(true);
    }
    done
}

fn board<'a>(boards: &'a Value, id: &str) -> &'a Value {
    boards["boards"]
        .as_array()
        .unwrap()
        .iter()
        .find(|board| board["board"] == id)
        .unwrap()
}

fn steams(board: &Value) -> Vec<String> {
    board["rows"]
        .as_array()
        .unwrap()
        .iter()
        .map(|row| row["steam"].as_str().unwrap().to_string())
        .collect()
}

// ---- catalogue and runs ---------------------------------------------------------

#[test]
fn the_new_games_ship_closed() {
    let mut store = store();
    for game in ["tower_drop", "uranium_rush", "hanoi", "mines"] {
        let row = store
            .games()
            .unwrap()
            .into_iter()
            .find(|row| row["game"] == game)
            .unwrap();
        assert_eq!(row["approved"], false, "{game}");
    }
    assert_eq!(
        code(
            store
                .run_start("alpha", ALICE, "tower_drop", &rid(1), T0)
                .unwrap_err()
        ),
        "game-closed"
    );
    assert_eq!(
        code(
            store
                .hanoi("alpha", ALICE, "new", 0, 0, &rid(2), T0)
                .unwrap_err()
        ),
        "game-closed"
    );
    assert_eq!(
        code(
            store
                .mines("alpha", ALICE, "new", "easy", "", &rid(3), T0)
                .unwrap_err()
        ),
        "game-closed"
    );
    assert_eq!(
        code(
            store
                .run_start("alpha", ALICE, "chess", &rid(4), T0)
                .unwrap_err()
        ),
        "no-game"
    );
}

#[test]
fn replayed_runs_for_each_game_check_owner_rules_and_time() {
    let mut store = store();
    for game in ["tower_drop", "uranium_rush"] {
        approve(&mut store, game);
    }
    let start = store
        .run_start("alpha", ALICE, "tower_drop", &rid(10), T0)
        .unwrap();
    let run = start["run"].as_str().unwrap().to_string();
    assert!(run.starts_with("td-") && run.len() == 27, "{run}");
    assert_eq!(start["rulesVersion"], "tower-drop/1");
    assert_eq!(start["maxTicks"], 36_000);
    // A retry of the start answers the same run.
    let again = store
        .run_start("alpha", ALICE, "tower_drop", &rid(10), T0 + 5)
        .unwrap();
    assert_eq!(again["run"], start["run"]);
    assert_eq!(again["replay"], true);
    // Someone else's run, and a run of more ticks than the time allows.
    assert_eq!(
        code(
            store
                .run_finish(
                    "alpha",
                    BOB,
                    &run,
                    true,
                    "",
                    10,
                    60,
                    &[],
                    "",
                    &rid(11),
                    T0 + 2000
                )
                .unwrap_err()
        ),
        "not-your-run"
    );
    let fast = store
        .run_finish(
            "alpha",
            ALICE,
            &run,
            true,
            "",
            1200,
            6000,
            &[],
            "",
            &rid(12),
            T0 + 10_000,
        )
        .unwrap();
    assert_eq!(fast["state"], "refused");
    assert_eq!(fast["reason"], "too-fast");
    // Uranium Rush: a 3,600-tick shift needs about a minute.
    let rush = store
        .run_start("alpha", ALICE, "uranium_rush", &rid(13), T0)
        .unwrap();
    let rush_run = rush["run"].as_str().unwrap().to_string();
    assert!(rush_run.starts_with("ur-"));
    assert_eq!(rush["maxTicks"], 3600);
    let over = store
        .run_finish(
            "alpha",
            ALICE,
            &rush_run,
            true,
            "",
            40,
            3601,
            &[],
            "",
            &rid(14),
            T0 + 600_000,
        )
        .unwrap();
    assert_eq!(over["reason"], "out-of-range");
    // L9-13 #2: the Controller replays the shift from its log (here: the
    // collector never moves) and takes nothing else on trust.
    let rush = store
        .run_start("alpha", ALICE, "uranium_rush", &rid(15), T0)
        .unwrap();
    let seed = rush["seed"].as_str().unwrap();
    let idle = rush_replay(seed, "3600;").unwrap();
    let done = store
        .run_finish(
            "alpha",
            ALICE,
            rush["run"].as_str().unwrap(),
            true,
            "",
            idle.score,
            3600,
            &[],
            "3600;",
            &rid(16),
            T0 + 61_000,
        )
        .unwrap();
    assert_eq!(done["state"], "verified");
    assert_eq!(done["counted"], true);
    assert_eq!(done["best"], idle.score);
    // A node score the replay doesn't give is refused.
    let rush = store
        .run_start("alpha", ALICE, "uranium_rush", &rid(17), T0 + 70_000)
        .unwrap();
    let seed = rush["seed"].as_str().unwrap();
    let idle = rush_replay(seed, "3600;").unwrap();
    let wrong = store
        .run_finish(
            "alpha",
            ALICE,
            rush["run"].as_str().unwrap(),
            true,
            "",
            idle.score + 1,
            3600,
            &[],
            "3600;",
            &rid(18),
            T0 + 131_000,
        )
        .unwrap();
    assert_eq!(wrong["reason"], "score-mismatch");
    // A verdict with no log (an A2 node) is kept but held for the owner.
    let rush = store
        .run_start("alpha", ALICE, "uranium_rush", &rid(19), T0 + 140_000)
        .unwrap();
    let unreplayed = store
        .run_finish(
            "alpha",
            ALICE,
            rush["run"].as_str().unwrap(),
            true,
            "",
            0,
            3600,
            &[],
            "",
            &rid(20),
            T0 + 201_000,
        )
        .unwrap();
    assert_eq!(unreplayed["state"], "verified");
    assert_eq!(unreplayed["counted"], false);
    assert_eq!(unreplayed["flags"], json!(["not-replayed"]));
    store.verify().unwrap();
}

#[test]
fn one_open_run_per_player_across_games() {
    let mut store = store();
    approve(&mut store, "snake");
    approve(&mut store, "tower_drop");
    let snake = store
        .run_start("alpha", ALICE, "snake", &rid(20), T0)
        .unwrap();
    store
        .run_start("alpha", ALICE, "tower_drop", &rid(21), T0 + 1)
        .unwrap();
    assert_eq!(
        code(
            store
                .run_finish(
                    "alpha",
                    ALICE,
                    snake["run"].as_str().unwrap(),
                    true,
                    "",
                    10,
                    60,
                    &[],
                    "",
                    &rid(22),
                    T0 + 60_000
                )
                .unwrap_err()
        ),
        "run-finished"
    );
}

#[test]
fn flagged_runs_stay_off_the_board_until_the_owner_clears_them() {
    let mut store = store();
    approve(&mut store, "snake");
    let honest = play(&mut store, ALICE, "snake", 300, &[], T0, 120, 30);
    assert_eq!(honest["counted"], true);
    let bot = play(
        &mut store,
        BOB,
        "snake",
        900,
        &["fast-reactions", "made-up-flag", "fast-reactions"],
        T0,
        120,
        32,
    );
    assert_eq!(bot["state"], "verified");
    assert_eq!(bot["counted"], false);
    // Unknown codes are dropped, duplicates merged; with no log the Controller adds its own.
    assert_eq!(bot["flags"], json!(["fast-reactions", "not-replayed"]));
    let now = T0 + 200_000;
    let boards = store.boards(None, 10, now).unwrap();
    assert_eq!(steams(board(&boards, "snake")), vec![ALICE.to_string()]);
    let open = store.flags("open", 50).unwrap();
    assert_eq!(open.len(), 1);
    assert_eq!(open[0]["steam"], BOB);
    assert_eq!(open[0]["flags"], json!(["fast-reactions", "not-replayed"]));
    let run = open[0]["run"].as_str().unwrap().to_string();
    store
        .clear_flag(&run, "owner", "watched the replay: a good player", now)
        .unwrap();
    assert_eq!(
        code(store.clear_flag(&run, "owner", "again", now).unwrap_err()),
        "already-cleared"
    );
    assert_eq!(
        code(
            store
                .clear_flag("sn-nothing", "owner", "", now)
                .unwrap_err()
        ),
        "no-flag"
    );
    assert!(store.flags("open", 50).unwrap().is_empty());
    // Bob's, and Alice's run the owner reviewed in `play`.
    assert_eq!(store.flags("cleared", 50).unwrap().len(), 2);
    let boards = store.boards(None, 10, now).unwrap();
    assert_eq!(
        steams(board(&boards, "snake")),
        vec![BOB.to_string(), ALICE.to_string()]
    );
    assert_eq!(code(store.flags("nonsense", 5).unwrap_err()), "state");
}

// ---- weeks --------------------------------------------------------------------------

#[test]
fn weeks_start_on_monday_in_the_cluster_time_zone() {
    let mut store = store();
    // 2026-11-30 was a Monday.
    let monday_utc = 1_795_996_800_000;
    let settings = store.settings().unwrap();
    let week = week_of(&settings, monday_utc);
    assert_eq!(monday(week), "2026-11-30");
    assert_eq!(week_start(&settings, week), monday_utc);
    assert_eq!(week_of(&settings, monday_utc - 1), week - 1);
    assert_eq!(monday(week - 1), "2026-11-23");
    store
        .put_setting("day_timezone", &json!("+10:00"), "test", T0)
        .unwrap();
    let settings = store.settings().unwrap();
    // Monday 00:00 at +10:00 is Sunday 14:00 UTC.
    let start = week_start(&settings, week);
    assert_eq!(start, monday_utc - 10 * 3_600_000);
    assert_eq!(week_of(&settings, start), week);
    assert_eq!(week_of(&settings, start - 1), week - 1);
}

// ---- prizes ----------------------------------------------------------------------------

/// The owner turns the prize switch on (it ships off).
fn prizes_on(store: &mut ArcadeStore) {
    let revision = store.prizes_state(T0).unwrap()["revision"]
        .as_i64()
        .unwrap();
    store.set_prizes(true, None, revision, "owner", T0).unwrap();
}
/// Three players on the snake board in one week; Dave's better run is flagged.
fn tower_week(store: &mut ArcadeStore) -> (i64, i64) {
    approve(store, "snake");
    prizes_on(store);
    let settings = store.settings().unwrap();
    let week = week_of(&settings, T0);
    let from = week_start(&settings, week);
    let at = from + 3_600_000;
    play(store, ALICE, "snake", 1200, &[], at, 120, 40);
    play(store, ALICE, "snake", 150, &[], at + 200_000, 120, 42);
    play(store, BOB, "snake", 200, &[], at, 120, 44);
    play(store, CAROL, "snake", 200, &[], at + 50_000, 120, 46);
    play(store, DAVE, "snake", 1300, &["perfect-play"], at, 120, 48);
    (week, week_start(&settings, week + 1))
}

#[test]
fn a_week_is_paid_once_however_often_the_sweeper_runs() {
    let mut store = store();
    let settings = store.settings().unwrap();
    // The first sweep ever marks the week before as closed, without prizes.
    let first = store.sweep_games(T0).unwrap();
    assert_eq!(first["weeksClosed"], 0);
    let (week, next) = tower_week(&mut store);
    assert_eq!(week, week_of(&settings, T0));
    let before = (
        bonus(&store, ALICE, next),
        bonus(&store, BOB, next),
        bonus(&store, CAROL, next),
    );
    assert_eq!(before, (0, 0, 0));
    // Still inside the week: nothing closes.
    assert_eq!(store.sweep_games(next - 1).unwrap()["weeksClosed"], 0);
    let swept = store.sweep_games(next + 10).unwrap();
    assert_eq!(swept["weeksClosed"], 1);
    // 50 / 30 / 20: Alice's best is 1200; Bob and Carol tie on 200 and share 2nd and
    // 3rd (L9-13: 25 each); Dave's flagged run counts on no board and wins nothing.
    assert_eq!(bonus(&store, ALICE, next), 50);
    assert_eq!(bonus(&store, BOB, next), 25);
    assert_eq!(bonus(&store, CAROL, next), 25);
    assert_eq!(bonus(&store, DAVE, next), 0);
    // The sweeper again, and again later in the week: nothing more.
    for at in [next + 20, next + 5_000, next + 86_400_000] {
        assert_eq!(store.sweep_games(at).unwrap()["weeksClosed"], 0);
    }
    assert_eq!(bonus(&store, ALICE, next), 50);
    assert_eq!(bonus(&store, BOB, next), 25);
    let closed = store.boards(Some(week), 10, next + 100).unwrap();
    assert_eq!(closed["closed"], true);
    assert_eq!(closed["weekOf"], monday(week));
    let paid = closed["paid"].as_array().unwrap();
    assert_eq!(paid.len(), 3);
    assert!(
        paid.iter()
            .all(|row| row["board"] == "snake" && row["note"] == "paid")
    );
    // Prizes are free tokens only, through grant.prize from the mint.
    let history = store.history(ALICE, 10).unwrap();
    assert_eq!(history[0]["kind"], "grant.prize");
    assert_eq!(history[0]["bonus"], 50);
    assert_eq!(history[0]["cashable"], 0);
    let wallet = store.wallet(ALICE, next).unwrap();
    assert!(wallet["notices"].as_array().unwrap().iter().any(|notice| {
        notice["text"]
            .as_str()
            .unwrap()
            .contains("placed 1st and won 50 free tokens")
    }));
    store.verify().unwrap();
}

#[test]
fn a_cleared_flag_before_the_week_closes_counts_for_the_prize() {
    let mut store = store();
    store.sweep_games(T0).unwrap();
    let (_, next) = tower_week(&mut store);
    let flag = store.flags("open", 10).unwrap()[0]["run"]
        .as_str()
        .unwrap()
        .to_string();
    store
        .clear_flag(&flag, "owner", "fine", next - 1000)
        .unwrap();
    store.sweep_games(next).unwrap();
    assert_eq!(bonus(&store, DAVE, next), 50);
    assert_eq!(bonus(&store, ALICE, next), 30);
    // Bob and Carol tie for 3rd and share its 20.
    assert_eq!(bonus(&store, BOB, next), 10);
    assert_eq!(bonus(&store, CAROL, next), 10);
}

#[test]
fn prizes_stop_at_the_ceiling_and_pay_nothing_while_the_arcade_is_off() {
    let mut store = store();
    store.sweep_games(T0).unwrap();
    // Alice already holds 280 free tokens; the ceiling is 3 x 100.
    store
        .adjust(ALICE, "bonus", 280, "test", "test", &rid(60), T0)
        .unwrap();
    let (week, next) = tower_week(&mut store);
    store.sweep_games(next).unwrap();
    assert_eq!(bonus(&store, ALICE, next), 300);
    let paid = store.prizes(week).unwrap();
    let alice = paid.iter().find(|row| row["steam"] == ALICE).unwrap();
    assert_eq!(alice["tokensDue"], 50);
    assert_eq!(alice["tokensPaid"], 20);
    assert_eq!(alice["note"], "ceiling");
    // The next week, with the arcade off: closed and recorded, nothing paid.
    let settings = store.settings().unwrap();
    let after = week_start(&settings, week + 2);
    play(
        &mut store,
        BOB,
        "snake",
        500,
        &[],
        next + 3_600_000,
        120,
        70,
    );
    store
        .put_setting("enabled", &json!(false), "test", next)
        .unwrap();
    let bob = bonus(&store, BOB, after);
    store.sweep_games(after).unwrap();
    assert_eq!(bonus(&store, BOB, after), bob);
    let skipped = store.prizes(week + 1).unwrap();
    assert_eq!(skipped[0]["note"], "arcade-disabled");
    assert_eq!(skipped[0]["tokensPaid"], 0);
    store.verify().unwrap();
}

#[test]
fn the_prize_table_is_the_owners_but_never_cashable_and_never_on_elo() {
    let mut store = store();
    let settings = store.settings().unwrap();
    assert_eq!(settings.weekly_prizes.len(), 15);
    assert!(!settings.prizes_cashable);
    let invalid = |store: &mut ArcadeStore, key: &str, value: Value| {
        code(store.put_setting(key, &value, "owner", T0).unwrap_err())
    };
    assert_eq!(
        invalid(&mut store, "prizes_cashable", json!(true)),
        "prizes_cashable"
    );
    assert_eq!(
        invalid(
            &mut store,
            "weekly_prizes",
            json!([{"board": "chess", "place": 1, "tokens": 10}])
        ),
        "weekly_prizes"
    );
    assert_eq!(
        invalid(
            &mut store,
            "weekly_prizes",
            json!([{"board": "snake", "place": 1, "tokens": 10}, {"board": "snake", "place": 1, "tokens": 5}])
        ),
        "weekly_prizes"
    );
    assert_eq!(
        invalid(
            &mut store,
            "weekly_prizes",
            json!([{"board": "snake", "place": 11, "tokens": 10}])
        ),
        "weekly_prizes"
    );
    assert_eq!(
        invalid(&mut store, "prize_ceiling_multiplier", json!(0)),
        "prize_ceiling_multiplier"
    );
    assert_eq!(invalid(&mut store, "hanoi_disks", json!(16)), "hanoi_disks");
    store
        .put_setting(
            "weekly_prizes",
            &json!([{"board": "casino", "place": 1, "tokens": 5}, {"board": "mines", "place": 2, "tokens": 7}]),
            "owner",
            T0,
        )
        .unwrap();
    let settings = store.settings().unwrap();
    assert_eq!(settings.weekly_prizes.len(), 2);
    let boards = store.boards(None, 10, T0).unwrap();
    assert_eq!(
        board(&boards, "mines")["prizes"],
        json!([{"place": 2, "tokens": 7}])
    );
    assert_eq!(board(&boards, "snake")["prizes"], json!([]));
    assert_eq!(board(&boards, "chess")["prizes"], json!([]));
}

#[test]
fn the_casino_board_ranks_net_winnings_and_can_be_switched_off() {
    let mut store = store();
    approve(&mut store, "blackjack");
    for (n, steam) in [ALICE, BOB].into_iter().enumerate() {
        store
            .adjust(steam, "bonus", 100, "test", "test", &rid(80 + n as u64), T0)
            .unwrap();
    }
    for hand in 0..30u64 {
        for (n, steam) in [ALICE, BOB].into_iter().enumerate() {
            let at = T0 + hand as i64 * 1000;
            let dealt = store
                .blackjack_deal("alpha", steam, 1, &rid(100 + hand * 4 + n as u64 * 2), at)
                .unwrap();
            if dealt.get("settled").is_none_or(Value::is_null) {
                store
                    .blackjack_act(
                        "alpha",
                        steam,
                        "stand",
                        &rid(101 + hand * 4 + n as u64 * 2),
                        at,
                    )
                    .unwrap();
            }
        }
    }
    let now = T0 + 40_000;
    let boards = store.boards(None, 10, now).unwrap();
    let casino = board(&boards, "casino");
    for steam in [ALICE, BOB] {
        let net = bonus(&store, steam, now) - 100;
        let row = casino["rows"]
            .as_array()
            .unwrap()
            .iter()
            .find(|row| row["steam"] == steam);
        if net > 0 {
            assert_eq!(row.unwrap()["score"], net, "{steam}");
        } else {
            assert!(row.is_none(), "{steam} is not a winner");
        }
    }
    store
        .put_setting("casino_winners_board", &json!(false), "owner", now)
        .unwrap();
    let boards = store.boards(None, 10, now).unwrap();
    assert!(
        boards["boards"]
            .as_array()
            .unwrap()
            .iter()
            .all(|board| board["board"] != "casino")
    );
}

// ---- Tower of Hanoi --------------------------------------------------------------------

#[test]
fn hanoi_rules_and_score() {
    let mut game = Hanoi::new(3);
    assert_eq!(game.play(1, 2), Err("empty-peg"));
    assert_eq!(game.play(0, 0), Err("same-peg"));
    assert_eq!(game.play(0, 3), Err("peg"));
    game.play(0, 2).unwrap();
    assert_eq!(game.play(0, 2), Err("bigger-on-smaller"));
    for (from, to) in [(0, 1), (2, 1), (0, 2), (1, 0), (1, 2), (0, 2)] {
        game.play(from, to).unwrap();
    }
    assert!(game.won());
    assert_eq!(game.moves, 7);
    assert_eq!(game.score(), 300);
    assert_eq!(Hanoi::new(15).best(), 32_767);
    assert_eq!(Hanoi::new(2).disks, 3);
}

#[test]
fn hanoi_is_saved_per_player_and_finishes_on_the_board() {
    let mut store = store();
    approve(&mut store, "hanoi");
    store
        .put_setting("hanoi_disks", &json!(3), "owner", T0)
        .unwrap();
    assert_eq!(
        code(
            store
                .hanoi("alpha", ALICE, "move", 1, 3, &rid(200), T0)
                .unwrap_err()
        ),
        "no-puzzle"
    );
    let new = store
        .hanoi("alpha", ALICE, "new", 0, 0, &rid(201), T0)
        .unwrap();
    assert_eq!(new["disks"], 3);
    assert_eq!(new["state"], "playing");
    let run = new["run"].as_str().unwrap().to_string();
    assert!(run.starts_with("ha-"));
    let moves = [(1, 3), (1, 2), (3, 2), (1, 3), (2, 1), (2, 3), (1, 3)];
    for (index, (from, to)) in moves.iter().enumerate() {
        let at = person_at(T0, 3000, index);
        // Halfway, the game resumes from the Controller (any server).
        if index == 3 {
            let current = store.hanoi_current(ALICE).unwrap().unwrap();
            assert_eq!(current["moves"], 3);
            assert_eq!(current["run"], run.as_str());
        }
        let answer = store
            .hanoi(
                "beta",
                ALICE,
                "move",
                *from,
                *to,
                &rid(210 + index as u64),
                at,
            )
            .unwrap();
        if index + 1 < moves.len() {
            assert_eq!(answer["state"], "playing");
        } else {
            assert_eq!(answer["state"], "won");
            assert_eq!(answer["score"], 300);
            assert_eq!(answer["counted"], true);
        }
    }
    assert!(store.hanoi_current(ALICE).unwrap().is_none());
    // A bad move and a retried move.
    store
        .hanoi("alpha", BOB, "new", 0, 0, &rid(230), T0)
        .unwrap();
    assert_eq!(
        code(
            store
                .hanoi("alpha", BOB, "move", 3, 1, &rid(231), T0)
                .unwrap_err()
        ),
        "empty-peg"
    );
    let first = store
        .hanoi("alpha", BOB, "move", 1, 3, &rid(232), T0 + 1)
        .unwrap();
    let retry = store
        .hanoi("alpha", BOB, "move", 1, 3, &rid(232), T0 + 2)
        .unwrap();
    assert_eq!(retry["moves"], first["moves"]);
    assert_eq!(retry["replay"], true);
    let boards = store.boards(None, 10, T0 + 60_000).unwrap();
    assert_eq!(steams(board(&boards, "hanoi")), vec![ALICE.to_string()]);
}

#[test]
fn a_puzzle_played_faster_than_a_person_is_flagged() {
    let mut store = store();
    approve(&mut store, "hanoi");
    store
        .put_setting("hanoi_disks", &json!(5), "owner", T0)
        .unwrap();
    // 31 moves, one every 100 ms (a script), then a person's about 2.5 s.
    for (steam, gap, n) in [(ALICE, 100, 300u64), (BOB, 2500, 400u64)] {
        store
            .hanoi("alpha", steam, "new", 0, 0, &rid(n), T0)
            .unwrap();
        let mut moves = Vec::new();
        solve(5, 1, 3, 2, &mut moves);
        let mut last = Value::Null;
        for (index, (from, to)) in moves.iter().enumerate() {
            last = store
                .hanoi(
                    "alpha",
                    steam,
                    "move",
                    *from,
                    *to,
                    &rid(n + 1 + index as u64),
                    if gap < 400 {
                        T0 + (index as i64 + 1) * gap
                    } else {
                        person_at(T0, gap, index)
                    },
                )
                .unwrap();
        }
        assert_eq!(last["state"], "won");
        assert_eq!(last["score"], 500);
        if gap < 400 {
            assert_eq!(last["flags"], json!(["fast-actions", "steady-pace"]));
            assert_eq!(last["counted"], false);
        } else {
            assert_eq!(last["flags"], json!([]));
            assert_eq!(last["counted"], true);
        }
    }
    let boards = store.boards(None, 10, T0 + 200_000).unwrap();
    assert_eq!(steams(board(&boards, "hanoi")), vec![BOB.to_string()]);
}

/// When a person makes move `index` (from 0): about `gap` apart, never evenly.
fn person_at(start: i64, gap: i64, index: usize) -> i64 {
    start
        + (0..=index as i64)
            .map(|i| gap + (i * 7919) % 1700)
            .sum::<i64>()
}

#[test]
fn l9_13_a_scripted_even_pace_is_flagged() {
    // L9-13 #3: chat allows a move every 2 s; a script sending one every 2.0 s
    // (give or take 100 ms) is never under the 400 ms fast-actions line.
    let script: Vec<i64> = (1..=7).map(|i| T0 + i * 2000 + (i % 3) * 50).collect();
    assert_eq!(speed_flag(&script, T0, T0 + 14_200, 0), vec!["steady-pace"]);
    assert!(steady_pace(&script));
    // A person's moves, about as fast: not flagged.
    let person: Vec<i64> = (0..7).map(|i| person_at(T0, 2000, i)).collect();
    assert!(speed_flag(&person, T0, person[6], 0).is_empty());
    // Fewer than 6 gaps say nothing; one slow move among even ones still flags.
    assert!(!steady_pace(&script[..6]));
    let mut one_slow: Vec<i64> = (1..=21).map(|i| T0 + i * 2000).collect();
    one_slow[20] += 9000;
    assert!(steady_pace(&one_slow));

    // On the store: a 3-disk Hanoi solved by a script at 2.0 s is kept off the board.
    let mut store = store();
    approve(&mut store, "hanoi");
    store
        .put_setting("hanoi_disks", &json!(3), "owner", T0)
        .unwrap();
    store
        .hanoi("alpha", ALICE, "new", 0, 0, &rid(1600), T0)
        .unwrap();
    let mut last = Value::Null;
    for (index, (from, to)) in [(1, 3), (1, 2), (3, 2), (1, 3), (2, 1), (2, 3), (1, 3)]
        .iter()
        .enumerate()
    {
        last = store
            .hanoi(
                "alpha",
                ALICE,
                "move",
                *from,
                *to,
                &rid(1601 + index as u64),
                T0 + (index as i64 + 1) * 2000,
            )
            .unwrap();
    }
    assert_eq!(last["score"], 300);
    assert_eq!(last["flags"], json!(["steady-pace"]));
    assert_eq!(last["counted"], false);
}

fn solve(disks: u8, from: i64, to: i64, via: i64, moves: &mut Vec<(i64, i64)>) {
    if disks == 0 {
        return;
    }
    solve(disks - 1, from, via, to, moves);
    moves.push((from, to));
    solve(disks - 1, via, to, from, moves);
}

// ---- Mine Sweep ------------------------------------------------------------------------

#[test]
fn mines_first_cell_is_always_safe_and_zeros_open_their_neighbours() {
    for n in 0..300u64 {
        let mut seed = [0u8; 32];
        seed[..8].copy_from_slice(&n.to_le_bytes());
        let mut game = Mines::new(level("easy").unwrap(), seed);
        let centre = game.parse_cell("E5").unwrap();
        game.open_cell(centre).unwrap();
        assert_ne!(game.state, "lost", "seed {n}");
        assert_eq!(game.layout.len(), 10);
        for near in [
            centre - 10,
            centre - 9,
            centre - 8,
            centre - 1,
            centre + 1,
            centre + 8,
            centre + 9,
            centre + 10,
        ] {
            assert!(
                !game.layout.contains(&near),
                "seed {n}: a mine next to the first cell"
            );
        }
        // The first cell has no mine around it, so its neighbours opened too.
        assert!(game.open.iter().filter(|open| **open).count() >= 9);
    }
}

#[test]
fn mines_win_lose_cells_and_text() {
    let mut game = Mines::new(level("easy").unwrap(), [7; 32]);
    assert_eq!(game.parse_cell("A1"), Some(0));
    assert_eq!(game.parse_cell("i9"), Some(80));
    for bad in ["J1", "A0", "A10", "1A", "", "A01", "AA1"] {
        assert_eq!(game.parse_cell(bad), None, "{bad}");
    }
    let wide = Mines::new(level("hard").unwrap(), [7; 32]);
    assert_eq!(wide.parse_cell("AD16"), Some(15 * 30 + 29));
    assert_eq!(Mines::column(27), "AB");
    game.open_cell(40).unwrap();
    let flag_at = game.layout[0];
    game.flag(flag_at).unwrap();
    assert_eq!(game.open_cell(flag_at), Err("flagged"));
    assert!(game.text().contains('F'));
    assert!(!game.text().contains('*'));
    let mut lose = game.clone();
    lose.flag(flag_at).unwrap();
    lose.open_cell(flag_at).unwrap();
    assert_eq!(lose.state, "lost");
    assert!(lose.text().contains('X'));
    assert_eq!(lose.score(10), 0);
    for cell in 0..81 {
        if !game.layout.contains(&cell) && !game.open[cell] {
            game.open_cell(cell).unwrap();
        }
    }
    assert_eq!(game.state, "won");
    assert_eq!(game.score(30), 970);
    assert_eq!(game.score(5000), 1);
    assert_eq!(game.open_cell(0), Err("game-over"));
}

#[test]
fn mines_layout_follows_the_seed() {
    let mut a = Mines::new(level("medium").unwrap(), [9; 32]);
    let mut b = Mines::new(level("medium").unwrap(), [9; 32]);
    a.open_cell(100).unwrap();
    b.open_cell(100).unwrap();
    assert_eq!(a.layout, b.layout);
    assert_eq!(a.layout.len(), 40);
    let mut c = Mines::new(level("medium").unwrap(), [10; 32]);
    c.open_cell(100).unwrap();
    assert_ne!(a.layout, c.layout);
}

#[test]
fn mines_on_the_store_hide_the_board_until_it_is_over() {
    let mut store = store();
    approve(&mut store, "mines");
    assert_eq!(
        code(
            store
                .mines("alpha", ALICE, "new", "huge", "", &rid(500), T0)
                .unwrap_err()
        ),
        "level"
    );
    let new = store
        .mines("alpha", ALICE, "new", "easy", "", &rid(501), T0)
        .unwrap();
    assert_eq!(new["seed"], Value::Null);
    let commit = new["commit"].as_str().unwrap().to_string();
    assert_eq!(commit.len(), 64);
    assert_eq!(
        code(
            store
                .mines("alpha", ALICE, "open", "", "Z9", &rid(502), T0)
                .unwrap_err()
        ),
        "cell"
    );
    let mut answer = Value::Null;
    let mut n = 510;
    'board: for row in 1..=9 {
        for column in ["A", "B", "C", "D", "E", "F", "G", "H", "I"] {
            n += 1;
            match store.mines(
                "alpha",
                ALICE,
                "open",
                "",
                &format!("{column}{row}"),
                &rid(n),
                T0 + n as i64,
            ) {
                Ok(value) => {
                    answer = value;
                    if answer["state"] != "playing" {
                        break 'board;
                    }
                }
                Err(error) => assert_eq!(code(error), "already-open"),
            }
        }
    }
    // Opening every cell in order hits a mine before the end.
    assert_eq!(answer["state"], "lost");
    let seed = answer["seed"].as_str().unwrap();
    assert_eq!(
        arcade_rng::commit(&arcade_rng::unhex32(seed).unwrap()),
        commit
    );
    assert_eq!(answer["score"], 0);
    assert!(store.mines_current(ALICE).unwrap().is_none());
    let boards = store.boards(None, 10, T0 + 100_000).unwrap();
    assert!(steams(board(&boards, "mines")).is_empty());
}

// ---- player boards ----------------------------------------------------------------------

#[test]
fn a_player_sees_this_weeks_boards_and_their_place() {
    let mut store = store();
    approve(&mut store, "uranium_rush");
    play(&mut store, ALICE, "uranium_rush", 30, &[], T0, 60, 600);
    play(&mut store, BOB, "uranium_rush", 45, &[], T0, 60, 602);
    let view = store.player_boards(ALICE, 5, T0 + 70_000).unwrap();
    let rush = board(&view, "uranium_rush");
    assert_eq!(rush["you"], json!({"place": 2, "score": 30}));
    assert_eq!(rush["rows"][0]["steam"], BOB);
    assert_eq!(rush["prizes"][0], json!({"place": 1, "tokens": 50}));
    assert!(board(&view, "snake")["you"].is_null());
    assert!(view["endsInHours"].as_i64().unwrap() > 0);
    assert_eq!(arcade_boards::SCORE_BOARDS.len(), 5);
}

// ---- L9-12 fixes ----------------------------------------------------------------------

/// A Tower Drop log for `seed` that lands one row and misses with the next (10 points).
fn tower_miss(seed: &str) -> String {
    for first in 0..40 {
        for second in first + 1..first + 300 {
            let log = format!("{};{first},{second}", second + 1);
            if let Ok(replay) = tower_replay(seed, &log)
                && replay.score == 10
                && replay.ticks == second + 1
            {
                return log;
            }
        }
    }
    panic!("no one-row log for {seed}");
}

#[test]
fn a1_a_saved_puzzle_expires_at_the_week_line() {
    let mut store = store();
    approve(&mut store, "hanoi");
    store
        .put_setting("hanoi_disks", &json!(3), "owner", T0)
        .unwrap();
    let settings = store.settings().unwrap();
    let next = week_start(&settings, week_of(&settings, T0) + 1);
    // Sunday evening: six of the seven moves.
    let sunday = next - 3_600_000;
    store
        .hanoi("alpha", ALICE, "new", 0, 0, &rid(1000), sunday)
        .unwrap();
    let moves = [(1, 3), (1, 2), (3, 2), (1, 3), (2, 1), (2, 3), (1, 3)];
    for (index, (from, to)) in moves[..6].iter().enumerate() {
        store
            .hanoi(
                "alpha",
                ALICE,
                "move",
                *from,
                *to,
                &rid(1001 + index as u64),
                sunday + (index as i64 + 1) * 3000,
            )
            .unwrap();
    }
    // Monday 00:00:01: the last move is refused, and the sweeper removes the game.
    assert_eq!(
        code(
            store
                .hanoi("alpha", ALICE, "move", 1, 3, &rid(1010), next + 1000)
                .unwrap_err()
        ),
        "puzzle-expired"
    );
    let swept = store.sweep_games(next + 2000).unwrap();
    assert_eq!(swept["puzzlesExpired"], 1);
    assert!(store.hanoi_current(ALICE).unwrap().is_none());
    let boards = store.boards(None, 10, next + 3000).unwrap();
    assert!(steams(board(&boards, "hanoi")).is_empty());
}

#[test]
fn a1_a_tie_goes_to_the_shorter_game() {
    let mut store = store();
    approve(&mut store, "snake");
    // Same score: Alice took 300 s and finished first, Bob 60 s and finished later.
    play(&mut store, ALICE, "snake", 200, &[], T0, 300, 1100);
    play(&mut store, BOB, "snake", 200, &[], T0 + 250_000, 60, 1102);
    let boards = store.boards(None, 10, T0 + 400_000).unwrap();
    assert_eq!(
        steams(board(&boards, "snake")),
        vec![BOB.to_string(), ALICE.to_string()]
    );
}

#[test]
fn a2_a3_the_controller_replays_tower_drop_itself() {
    let mut store = store();
    approve(&mut store, "tower_drop");
    let finish = |store: &mut ArcadeStore, n: u64, score: i64, log: Option<&str>| {
        let start = store
            .run_start("alpha", ALICE, "tower_drop", &rid(n), T0)
            .unwrap();
        let run = start["run"].as_str().unwrap().to_string();
        let seed = start["seed"].as_str().unwrap().to_string();
        let log = log.map(str::to_string).unwrap_or_else(|| tower_miss(&seed));
        let ticks = log.split(';').next().unwrap().parse::<i64>().unwrap_or(10);
        store
            .run_finish(
                "alpha",
                ALICE,
                &run,
                true,
                "",
                score,
                ticks,
                &[],
                &log,
                &rid(n + 1),
                T0 + 60_000,
            )
            .unwrap()
    };
    // The honest log: the Controller's replay agrees.
    let honest = finish(&mut store, 1200, 10, None);
    assert_eq!(honest["state"], "verified", "{honest}");
    // A node claiming 1200 for a 10-point log.
    let inflated = finish(&mut store, 1202, 1200, None);
    assert_eq!(inflated["state"], "refused");
    assert_eq!(inflated["reason"], "score-mismatch");
    // No log (L9-13 #2: kept, but held for the owner as not-replayed), or a
    // log that isn't a run of this seed.
    let none = finish(&mut store, 1204, 10, Some(""));
    assert_eq!(none["state"], "verified");
    assert_eq!(none["flags"], json!(["not-replayed"]));
    assert_eq!(none["counted"], false);
    let other = finish(&mut store, 1206, 0, Some("100;"));
    assert_eq!(other["reason"], "controller-not-ended");
    store.verify().unwrap();
}

#[test]
fn a3_scores_over_what_the_rules_allow_are_refused() {
    let mut store = store();
    approve(&mut store, "snake");
    approve(&mut store, "uranium_rush");
    let finish = |store: &mut ArcadeStore, game: &str, n: u64, score: i64, ticks: i64| {
        let start = store.run_start("alpha", ALICE, game, &rid(n), T0).unwrap();
        store
            .run_finish(
                "alpha",
                ALICE,
                start["run"].as_str().unwrap(),
                true,
                "",
                score,
                ticks,
                &[],
                "",
                &rid(n + 1),
                T0 + 600_000,
            )
            .unwrap()
    };
    // Snake: 10 a food, at most one a step (10 ticks).
    let odd = finish(&mut store, "snake", 1300, 15, 600);
    assert_eq!(odd["reason"], "out-of-range", "{odd}");
    assert_eq!(
        finish(&mut store, "snake", 1302, 610, 600)["reason"],
        "out-of-range"
    );
    assert_eq!(
        finish(&mut store, "snake", 1304, 600, 6000)["state"],
        "verified"
    );
    assert_eq!(
        finish(&mut store, "snake", 1306, 999_990, 72_000)["reason"],
        "out-of-range"
    );
    // Uranium Rush: exactly the shift, and no more than the seed's uranium and batteries.
    assert_eq!(
        finish(&mut store, "uranium_rush", 1310, 10, 3599)["reason"],
        "out-of-range"
    );
    assert_eq!(
        finish(&mut store, "uranium_rush", 1312, 100_000, 3600)["reason"],
        "out-of-range"
    );
    assert_eq!(
        finish(&mut store, "uranium_rush", 1314, 20, 3600)["state"],
        "verified"
    );
}

#[test]
fn a4_run_starts_are_limited_per_player() {
    let mut store = store();
    approve(&mut store, "uranium_rush");
    for n in 0..30u64 {
        store
            .run_start(
                "alpha",
                ALICE,
                "uranium_rush",
                &rid(1400 + n),
                T0 + n as i64 * 1000,
            )
            .unwrap();
    }
    assert_eq!(
        code(
            store
                .run_start("alpha", ALICE, "uranium_rush", &rid(1450), T0 + 40_000)
                .unwrap_err()
        ),
        "too-many-starts"
    );
    // Another player, and the same player an hour later.
    store
        .run_start("alpha", BOB, "uranium_rush", &rid(1451), T0 + 40_000)
        .unwrap();
    store
        .run_start(
            "alpha",
            ALICE,
            "uranium_rush",
            &rid(1452),
            T0 + 3_600_000 + 1000,
        )
        .unwrap();
}

#[test]
fn a5_short_and_padded_puzzles_are_timed() {
    // Easy Mine Sweep cleared with 5 opens in 4 s: under the level's 5 s.
    let opens: Vec<i64> = (1..=5).map(|i| T0 + i * 800).collect();
    assert_eq!(
        speed_flag(&opens, T0, T0 + 4000, mines_minimum_ms("easy")),
        vec!["fast-actions"]
    );
    // The same 5 opens over 20 s: a person.
    let slow: Vec<i64> = (1..=5).map(|i| T0 + i * 4000).collect();
    assert!(speed_flag(&slow, T0, T0 + 20_000, mines_minimum_ms("easy")).is_empty());
    // A 7-move Hanoi in 1.4 s (200 ms a move): fewer than 20 moves, still flagged.
    let quick: Vec<i64> = (1..=7).map(|i| T0 + i * 200).collect();
    assert_eq!(
        speed_flag(&quick, T0, T0 + 1400, 0),
        vec!["fast-actions", "steady-pace"]
    );
    assert_eq!(mines_minimum_ms("medium"), 20_000);
    assert_eq!(mines_minimum_ms("hard"), 45_000);
}

#[test]
fn a5_a_quick_hanoi_on_the_store_is_flagged() {
    let mut store = store();
    approve(&mut store, "hanoi");
    store
        .put_setting("hanoi_disks", &json!(3), "owner", T0)
        .unwrap();
    store
        .hanoi("alpha", ALICE, "new", 0, 0, &rid(1500), T0)
        .unwrap();
    let mut last = Value::Null;
    for (index, (from, to)) in [(1, 3), (1, 2), (3, 2), (1, 3), (2, 1), (2, 3), (1, 3)]
        .iter()
        .enumerate()
    {
        last = store
            .hanoi(
                "alpha",
                ALICE,
                "move",
                *from,
                *to,
                &rid(1501 + index as u64),
                T0 + (index as i64 + 1) * 150,
            )
            .unwrap();
    }
    assert_eq!(last["flags"], json!(["fast-actions", "steady-pace"]));
    assert_eq!(last["counted"], false);
}

#[test]
fn a6_a_time_zone_change_never_pays_a_run_twice() {
    let mut store = store();
    approve(&mut store, "snake");
    prizes_on(&mut store);
    store.sweep_games(T0).unwrap();
    let settings = store.settings().unwrap();
    let week = week_of(&settings, T0);
    let end = week_start(&settings, week + 1);
    // Alice's run finishes an hour before the week ends (UTC).
    play(
        &mut store,
        ALICE,
        "snake",
        300,
        &[],
        end - 3_600_000 - 120_000,
        120,
        1600,
    );
    store.sweep_games(end + 1000).unwrap();
    assert_eq!(bonus(&store, ALICE, end + 1000), 50);
    // The owner moves the arcade to +14:00: the next week now starts 14 h earlier,
    // before Alice's run, but its board starts where the closed week ended.
    store
        .put_setting("day_timezone", &json!("+14:00"), "owner", end + 2000)
        .unwrap();
    let settings = store.settings().unwrap();
    let following = week_of(&settings, end + 2000);
    let (from, _) = heimdall_controller::arcade_boards::week_bounds_for(&store, following).unwrap();
    assert_eq!(from, end);
    let close = week_start(&settings, following + 1) + 1000;
    store.sweep_games(close).unwrap();
    assert_eq!(bonus(&store, ALICE, close), 50, "paid once");
}

#[test]
fn a7_old_game_requests_are_swept_and_banking_ones_kept() {
    let mut store = store();
    approve(&mut store, "hanoi");
    store
        .hanoi("alpha", ALICE, "new", 0, 0, &rid(1700), T0)
        .unwrap();
    store.claim_gift(BOB, &rid(1701), T0).unwrap();
    let later = T0 + 31 * 86_400_000;
    let swept = store.sweep_games(later).unwrap();
    assert_eq!(swept["requestsSwept"], 1);
    // The gift's request still replays its receipt.
    assert_eq!(
        store.claim_gift(BOB, &rid(1701), later).unwrap()["replay"],
        true
    );
    // The old Hanoi game expired with its week.
    assert!(store.hanoi_current(ALICE).unwrap().is_none());
}

#[test]
fn a7_saved_puzzles_per_node_are_capped() {
    let mut store = store();
    approve(&mut store, "mines");
    let cap = heimdall_controller::arcade_puzzles::MAX_PUZZLES_PER_NODE;
    for n in 0..cap {
        let steam = format!("7656119900{:07}", n);
        store
            .mines(
                "alpha",
                &steam,
                "new",
                "easy",
                "",
                &rid(20_000 + n as u64),
                T0,
            )
            .unwrap();
    }
    assert_eq!(
        code(
            store
                .mines("alpha", ALICE, "new", "easy", "", &rid(90_000), T0)
                .unwrap_err()
        ),
        "too-many-puzzles"
    );
    // A player who already has a game may start a new one; another node is not affected.
    store
        .mines(
            "alpha",
            "76561199000000000",
            "new",
            "easy",
            "",
            &rid(90_001),
            T0,
        )
        .unwrap();
    store
        .mines("beta", ALICE, "new", "easy", "", &rid(90_002), T0)
        .unwrap();
}

#[test]
fn the_prize_switch_ships_off_and_an_off_week_is_never_paid() {
    let mut store = store();
    approve(&mut store, "snake");
    store.sweep_games(T0).unwrap();
    let state = store.prizes_state(T0).unwrap();
    assert_eq!(state["enabled"], false);
    assert_eq!(state["revision"], 0);
    assert_eq!(state["cashable"], false);
    play(&mut store, ALICE, "snake", 300, &[], T0, 120, 1800);
    let settings = store.settings().unwrap();
    let week = week_of(&settings, T0);
    let next = week_start(&settings, week + 1);
    assert_eq!(store.sweep_games(next).unwrap()["weeksClosed"], 1);
    assert_eq!(bonus(&store, ALICE, next), 0);
    let closed = store.boards(Some(week), 10, next).unwrap();
    assert_eq!(closed["prizes"], "off");
    assert!(closed["paid"].as_array().unwrap().is_empty());
    // Turning prizes on afterwards never pays the week that closed off.
    store
        .set_prizes(true, None, 0, "owner", next + 1000)
        .unwrap();
    store.sweep_games(next + 2000).unwrap();
    assert_eq!(bonus(&store, ALICE, next + 2000), 0);
    assert!(store.prizes(week).unwrap().is_empty());
}

#[test]
fn the_switch_is_read_when_the_week_closes() {
    let mut store = store();
    approve(&mut store, "snake");
    store.sweep_games(T0).unwrap();
    let settings = store.settings().unwrap();
    let week = week_of(&settings, T0);
    let next = week_start(&settings, week + 1);
    // On mid-week: that week pays at close.
    play(&mut store, ALICE, "snake", 300, &[], T0, 120, 1900);
    store
        .set_prizes(true, None, 0, "owner", T0 + 200_000)
        .unwrap();
    store.sweep_games(next).unwrap();
    assert_eq!(bonus(&store, ALICE, next), 50);
    assert_eq!(store.boards(Some(week), 10, next).unwrap()["prizes"], "on");
    // On, then off before the next close: nothing.
    play(
        &mut store,
        BOB,
        "snake",
        400,
        &[],
        next + 3_600_000,
        120,
        1902,
    );
    store
        .set_prizes(false, None, 1, "owner", next + 7_200_000)
        .unwrap();
    let after = week_start(&settings, week + 2);
    store.sweep_games(after).unwrap();
    assert_eq!(bonus(&store, BOB, after), 0);
    assert_eq!(
        store.boards(Some(week + 1), 10, after).unwrap()["prizes"],
        "off"
    );
}

#[test]
fn the_switch_has_a_revision_boards_and_an_audit() {
    let mut store = store();
    approve(&mut store, "snake");
    approve(&mut store, "hanoi");
    assert_eq!(
        code(store.set_prizes(true, None, 5, "owner", T0).unwrap_err()),
        "revision-mismatch"
    );
    let on = store
        .set_prizes(true, Some(vec!["snake".into()]), 0, "owner", T0)
        .unwrap();
    assert_eq!(on["revision"], 1);
    assert_eq!(on["boardsOff"], json!(["snake"]));
    assert_eq!(on["updatedBy"], "owner");
    // A second writer with the old revision loses.
    assert_eq!(
        code(store.set_prizes(false, None, 0, "someone", T0).unwrap_err()),
        "revision-mismatch"
    );
    assert_eq!(
        code(
            store
                .set_prizes(true, Some(vec!["chess".into()]), 1, "owner", T0)
                .unwrap_err()
        ),
        "boards"
    );
    // Snake is switched off on its own: Alice's snake run pays nothing, Bob's Hanoi does.
    store.sweep_games(T0).unwrap();
    play(&mut store, ALICE, "snake", 300, &[], T0, 120, 2000);
    store
        .put_setting("hanoi_disks", &json!(3), "owner", T0)
        .unwrap();
    store
        .hanoi("alpha", BOB, "new", 0, 0, &rid(2010), T0)
        .unwrap();
    for (index, (from, to)) in [(1, 3), (1, 2), (3, 2), (1, 3), (2, 1), (2, 3), (1, 3)]
        .iter()
        .enumerate()
    {
        store
            .hanoi(
                "alpha",
                BOB,
                "move",
                *from,
                *to,
                &rid(2011 + index as u64),
                person_at(T0, 3000, index),
            )
            .unwrap();
    }
    let settings = store.settings().unwrap();
    let next = week_start(&settings, week_of(&settings, T0) + 1);
    store.sweep_games(next).unwrap();
    assert_eq!(bonus(&store, ALICE, next), 0);
    assert_eq!(bonus(&store, BOB, next), 50);
    // Each flip is in the audit, with who.
    let audit = store.audit_rows("prizes-switch", 10).unwrap();
    assert_eq!(audit.len(), 1);
    assert_eq!(audit[0]["actor"], "owner");
}
