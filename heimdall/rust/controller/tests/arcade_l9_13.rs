//! L8-A3b, L9-13's arcade follow-ups, against the store (no HTTP):
//! - #2: the Controller replays Snake and Uranium Rush itself, takes its own
//!   score and flags, and holds a verdict without a log for the owner;
//! - #1, #3: players tied on score share the place and its prizes;
//! - #4: an arcade.db from an early A3 build gains its columns; any other
//!   missing column stops the sweep with `schema-mismatch`;
//! - #6: old finished runs are swept (each player's best is kept), and one
//!   node can't start more than 5,000 runs an hour.

use heimdall_controller::arcade::{ArcadeError, ArcadeStore};
use heimdall_controller::arcade_boards::{RUN_KEEP_MS, week_of, week_start};
use heimdall_controller::arcade_games::MAX_NODE_STARTS_PER_HOUR;
use heimdall_controller::arcade_replay::{
    rush_bot_log, rush_reference_catch, rush_replay, snake_replay,
};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};

const T0: i64 = 1_800_000_000_000;
const ALICE: &str = "76561198000000301";
const BOB: &str = "76561198000000302";
const CAROL: &str = "76561198000000303";
const DAVE: &str = "76561198000000304";

fn rid(n: u64) -> String {
    format!("{:032x}", 0xa3b_0000_0000_u64 + n)
}

fn store_at(path: &Path) -> ArcadeStore {
    let mut store = ArcadeStore::open(path).unwrap();
    store
        .put_setting("enabled", &json!(true), "test", T0)
        .unwrap();
    store
        .put_setting("home_nodes", &json!(["alpha"]), "test", T0)
        .unwrap();
    for game in ["snake", "uranium_rush", "tower_drop"] {
        store
            .put_game(game, &json!({"approved": true}), "owner", T0)
            .unwrap();
    }
    store
}

fn store() -> ArcadeStore {
    store_at(Path::new(":memory:"))
}

fn code(error: ArcadeError) -> String {
    match error {
        ArcadeError::Refused(code)
        | ArcadeError::Busy(code)
        | ArcadeError::Invalid(code)
        | ArcadeError::NotFound(code)
        | ArcadeError::Conflict(code) => code.to_string(),
        ArcadeError::Corrupt(text) => text,
        other => panic!("unexpected error {other:?}"),
    }
}

fn bonus(store: &ArcadeStore, steam: &str, now: i64) -> i64 {
    store.wallet(steam, now).unwrap()["bonus"].as_i64().unwrap()
}

/// Start a run and finish it with `log` and the node's `score` and flags.
#[allow(clippy::too_many_arguments)]
fn finish(
    store: &mut ArcadeStore,
    steam: &str,
    game: &str,
    n: u64,
    at: i64,
    log: impl Fn(&str) -> (String, i64, i64),
    flags: &[&str],
) -> Value {
    let start = store.run_start("alpha", steam, game, &rid(n), at).unwrap();
    let run = start["run"].as_str().unwrap().to_string();
    let (log, score, ticks) = log(start["seed"].as_str().unwrap());
    let flags: Vec<String> = flags.iter().map(|flag| flag.to_string()).collect();
    store
        .run_finish(
            "alpha",
            steam,
            &run,
            true,
            "",
            score,
            ticks,
            &flags,
            &log,
            &rid(n + 1),
            at + 1_200_000,
        )
        .unwrap()
}

// ---- #2: Snake and Uranium Rush replayed on the Controller ---------------------------

#[test]
fn snake_is_replayed_on_the_controller() {
    let mut store = store();
    // A snake going straight right from (5,10) hits the wall at step 15.
    let straight = |seed: &str| {
        let replay = snake_replay(seed, "150;").unwrap();
        ("150;".to_string(), replay.score, replay.ticks)
    };
    let honest = finish(&mut store, ALICE, "snake", 1, T0, straight, &[]);
    assert_eq!(honest["state"], "verified", "{honest}");
    assert_eq!(honest["counted"], true);
    // The node claims more than its log scores.
    let inflated = finish(
        &mut store,
        ALICE,
        "snake",
        3,
        T0 + 10,
        |seed| {
            let replay = snake_replay(seed, "150;").unwrap();
            ("150;".to_string(), replay.score + 10, 150)
        },
        &[],
    );
    assert_eq!(inflated["state"], "refused");
    assert_eq!(inflated["reason"], "score-mismatch");
    // A log this seed can't play (a reversal) is refused by the Controller's own replay.
    let illegal = finish(
        &mut store,
        ALICE,
        "snake",
        5,
        T0 + 20,
        |_| ("150;3L".to_string(), 0, 150),
        &[],
    );
    assert_eq!(illegal["reason"], "controller-illegal-input");
    store.verify().unwrap();
}

#[test]
fn a_uranium_rush_bot_is_flagged_by_the_controller_whatever_the_node_says() {
    let mut store = store();
    // A compromised node posts the instant bot's shift with no flags. (A seed
    // whose bot catches fewer than 30 is never judged; take one that is.)
    let mut n = 10;
    let (run, seed) = loop {
        let start = store
            .run_start("alpha", ALICE, "uranium_rush", &rid(n), T0)
            .unwrap();
        let seed = start["seed"].as_str().unwrap().to_string();
        if rush_reference_catch(&seed).unwrap() >= 30 {
            break (start["run"].as_str().unwrap().to_string(), seed);
        }
        n += 1;
        assert!(n < 30, "no seed with a judged reference");
    };
    let log = rush_bot_log(&seed).unwrap();
    let replay = rush_replay(&seed, &log).unwrap();
    let bot = store
        .run_finish(
            "alpha",
            ALICE,
            &run,
            true,
            "",
            replay.score,
            3600,
            &[],
            &log,
            &rid(100),
            T0 + 1_200_000,
        )
        .unwrap();
    assert_eq!(bot["state"], "verified", "{bot}");
    assert_eq!(bot["flags"], json!(["perfect-play"]));
    assert_eq!(bot["counted"], false);
    // A score just under the seed's maximum, with an idle log: refused.
    let forged = finish(
        &mut store,
        BOB,
        "uranium_rush",
        12,
        T0,
        |seed| {
            let max = heimdall_controller::arcade_replay::rush_max_score(seed).unwrap();
            ("3600;".to_string(), max - 1, 3600)
        },
        &[],
    );
    assert_eq!(forged["state"], "refused");
    assert_eq!(forged["reason"], "score-mismatch");
    // The board shows neither.
    let boards = store.boards(None, 10, T0 + 2_000_000).unwrap();
    let rush = boards["boards"]
        .as_array()
        .unwrap()
        .iter()
        .find(|board| board["board"] == "uranium_rush")
        .unwrap();
    assert_eq!(rush["rows"], json!([]));
    let open = store.flags("open", 10).unwrap();
    assert_eq!(open.len(), 1);
    assert_eq!(open[0]["flags"], json!(["perfect-play"]));
}

// ---- #1, #3: ties share ---------------------------------------------------------------

/// A run the node reports without a log, then reviewed by the owner.
fn reviewed(store: &mut ArcadeStore, steam: &str, score: i64, at: i64, n: u64) {
    let start = store
        .run_start("alpha", steam, "snake", &rid(n), at)
        .unwrap();
    let run = start["run"].as_str().unwrap().to_string();
    let done = store
        .run_finish(
            "alpha",
            steam,
            &run,
            true,
            "",
            score,
            1200,
            &[],
            "",
            &rid(n + 1),
            at + 60_000,
        )
        .unwrap();
    assert_eq!(done["flags"], json!(["not-replayed"]));
    store
        .clear_flag(&run, "owner", "watched it", at + 60_000)
        .unwrap();
}

#[test]
fn players_tied_on_score_share_the_place_and_its_prizes() {
    let mut store = store();
    store.set_prizes(true, None, 0, "owner", T0).unwrap();
    store.sweep_games(T0).unwrap();
    let settings = store.settings().unwrap();
    let week = week_of(&settings, T0);
    let from = week_start(&settings, week) + 3_600_000;
    let next = week_start(&settings, week + 1);
    // Alice and Bob tie on 300; Bob's game was shorter, which no longer wins.
    reviewed(&mut store, ALICE, 300, from, 20);
    reviewed(&mut store, BOB, 300, from + 1000, 22);
    reviewed(&mut store, CAROL, 100, from, 24);
    reviewed(&mut store, DAVE, 50, from, 26);
    let boards = store.boards(None, 10, from + 120_000).unwrap();
    let snake = boards["boards"]
        .as_array()
        .unwrap()
        .iter()
        .find(|board| board["board"] == "snake")
        .unwrap();
    let places: Vec<i64> = snake["rows"]
        .as_array()
        .unwrap()
        .iter()
        .map(|row| row["place"].as_i64().unwrap())
        .collect();
    assert_eq!(places, vec![1, 1, 3, 4]);
    let mine = store.player_boards(BOB, 10, from + 120_000).unwrap();
    assert_eq!(mine["boards"][0]["you"]["place"], 1);
    store.sweep_games(next + 1).unwrap();
    // 50 + 30 shared by the tie; Carol third alone.
    assert_eq!(bonus(&store, ALICE, next + 2), 40);
    assert_eq!(bonus(&store, BOB, next + 2), 40);
    assert_eq!(bonus(&store, CAROL, next + 2), 20);
    assert_eq!(bonus(&store, DAVE, next + 2), 0);
    let wallet = store.wallet(BOB, next + 2).unwrap();
    assert!(
        wallet["notices"].as_array().unwrap().iter().any(|notice| {
            notice["text"].as_str().unwrap().contains(
                "you tied for 1st with 1 other player(s) and won 40 free tokens (a shared prize)",
            )
        }),
        "{wallet}"
    );
    store.verify().unwrap();
}

// ---- #4: schema ----------------------------------------------------------------------

fn scratch(name: &str) -> PathBuf {
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    std::env::temp_dir().join(format!(
        "heimdall-l8-a3b-{name}-{}-{stamp}.db",
        std::process::id()
    ))
}

#[test]
fn an_early_a3_weeks_table_gains_its_columns() {
    let path = scratch("weeks");
    drop(store_at(&path));
    {
        // The table as 820b023 made it, one closed week, and schema 3.
        let raw = rusqlite::Connection::open(&path).unwrap();
        raw.execute_batch(
            "DROP TABLE arcade_weeks;
             CREATE TABLE arcade_weeks (week INTEGER PRIMARY KEY, closed_unix_ms INTEGER NOT NULL, standings TEXT NOT NULL) WITHOUT ROWID;
             INSERT INTO arcade_weeks (week, closed_unix_ms, standings) VALUES (2970, 1, '{}');
             PRAGMA user_version = 3;",
        )
        .unwrap();
    }
    let mut store = ArcadeStore::open(&path).unwrap();
    assert!(store.schema_problems().unwrap().is_empty());
    let settings = store.settings().unwrap();
    let boards = store.boards(Some(2970), 10, T0).unwrap();
    assert_eq!(boards["prizes"], "legacy");
    assert_eq!(boards["toUnixMs"], week_start(&settings, 2971));
    // The sweeper runs again.
    store.sweep_games(T0).unwrap();
    drop(store);
    let _ = std::fs::remove_file(&path);
}

#[test]
fn any_other_missing_column_stops_the_sweep_and_says_so() {
    let path = scratch("puzzles");
    drop(store_at(&path));
    {
        let raw = rusqlite::Connection::open(&path).unwrap();
        raw.execute_batch(
            "DROP TABLE arcade_puzzles;
             CREATE TABLE arcade_puzzles (game TEXT NOT NULL, steam TEXT NOT NULL, run TEXT NOT NULL, data TEXT NOT NULL,
               started_unix_ms INTEGER NOT NULL, updated_unix_ms INTEGER NOT NULL, PRIMARY KEY (game, steam)) WITHOUT ROWID;",
        )
        .unwrap();
    }
    let mut store = ArcadeStore::open(&path).unwrap();
    assert_eq!(
        store.schema_problems().unwrap(),
        vec!["arcade_puzzles.node: missing".to_string()]
    );
    let refused = store.sweep_games(T0).unwrap_err();
    assert_eq!(
        code(refused),
        "schema-mismatch: arcade_puzzles.node: missing"
    );
    drop(store);
    let _ = std::fs::remove_file(&path);
}

// ---- #6: runs ------------------------------------------------------------------------

#[test]
fn old_runs_are_swept_but_each_players_best_is_kept() {
    let mut store = store();
    store.sweep_games(T0).unwrap();
    // Alice: three verified runs and a refused one; Bob: one.
    reviewed(&mut store, ALICE, 300, T0, 40);
    reviewed(&mut store, ALICE, 100, T0 + 100_000, 42);
    reviewed(&mut store, ALICE, 200, T0 + 200_000, 44);
    reviewed(&mut store, BOB, 50, T0, 46);
    let refused = finish(
        &mut store,
        ALICE,
        "snake",
        48,
        T0 + 300_000,
        |_| ("150;3L".to_string(), 0, 150),
        &[],
    );
    assert_eq!(refused["state"], "refused");
    let runs = |store: &ArcadeStore| -> Vec<(String, i64)> {
        store
            .snake_best(10)
            .unwrap()
            .iter()
            .map(|row| {
                (
                    row["steam"].as_str().unwrap().to_string(),
                    row["runs"].as_i64().unwrap(),
                )
            })
            .collect()
    };
    assert_eq!(runs(&store), vec![(ALICE.into(), 3), (BOB.into(), 1)]);
    // Within 30 days (and the week still open): nothing goes.
    let swept = store.sweep_games(T0 + 86_400_000).unwrap();
    assert_eq!(swept["runsSwept"], 0);
    // After 30 days, with the weeks closed: all but each player's best (and its flag row).
    let later = T0 + RUN_KEEP_MS + 8 * 86_400_000;
    let swept = store.sweep_games(later).unwrap();
    assert_eq!(swept["runsSwept"], 3);
    assert_eq!(runs(&store), vec![(ALICE.into(), 1), (BOB.into(), 1)]);
    assert_eq!(store.snake_best(10).unwrap()[0]["best"], 300);
    assert_eq!(store.flags("all", 50).unwrap().len(), 2);
    assert_eq!(store.sweep_games(later + 1).unwrap()["runsSwept"], 0);
    store.verify().unwrap();
}

#[test]
fn one_node_starts_at_most_5000_runs_an_hour() {
    let mut store = store();
    for n in 0..MAX_NODE_STARTS_PER_HOUR {
        let steam = format!("7656119900{n:07}");
        store
            .run_start("alpha", &steam, "snake", &rid(1_000_000 + n as u64), T0)
            .unwrap();
    }
    let refused = store
        .run_start("alpha", "76561199100000000", "snake", &rid(9_000_000), T0)
        .unwrap_err();
    assert_eq!(code(refused), "node-too-many-starts");
    // An hour later it may start again.
    store
        .run_start(
            "alpha",
            "76561199100000000",
            "snake",
            &rid(9_000_001),
            T0 + 3_600_001,
        )
        .unwrap();
}

// ---- A3c: L9-13's notes -------------------------------------------------------------

#[test]
fn prizes_this_week_honours_the_boards_switched_off() {
    let mut store = store();
    // Off: nothing pays.
    assert!(!store.prizes_this_week().unwrap());
    let on = store.set_prizes(true, None, 0, "owner", T0).unwrap();
    assert_eq!(on["revision"], 1);
    assert!(store.prizes_this_week().unwrap());
    let mine = store.player_boards(ALICE, 5, T0).unwrap();
    assert_eq!(mine["prizesThisWeek"], true);
    // Every board with a prize switched off: the switch is on, but nothing pays.
    let all_off: Vec<String> = ["snake", "tower_drop", "uranium_rush", "hanoi", "mines"]
        .iter()
        .map(|board| board.to_string())
        .collect();
    store
        .set_prizes(true, Some(all_off), 1, "owner", T0)
        .unwrap();
    assert!(!store.prizes_this_week().unwrap());
    let mine = store.player_boards(ALICE, 5, T0).unwrap();
    assert_eq!(mine["prizesThisWeek"], false);
    // One board back on: prizes this week, and each board says whether it pays.
    store
        .set_prizes(true, Some(vec!["snake".into()]), 2, "owner", T0)
        .unwrap();
    assert!(store.prizes_this_week().unwrap());
    let mine = store.player_boards(ALICE, 5, T0).unwrap();
    assert_eq!(mine["prizesThisWeek"], true);
    let pays: Vec<(String, bool)> = mine["boards"]
        .as_array()
        .unwrap()
        .iter()
        .map(|board| {
            (
                board["board"].as_str().unwrap().to_string(),
                board["paysThisWeek"].as_bool().unwrap(),
            )
        })
        .collect();
    assert_eq!(
        pays,
        vec![
            ("snake".to_string(), false),
            ("tower_drop".to_string(), true),
            ("uranium_rush".to_string(), true),
            ("hanoi".to_string(), true),
            ("mines".to_string(), true),
            // The casino board has no prize unless the owner adds one.
            ("casino".to_string(), false),
        ]
    );
}

#[test]
fn a_run_finishes_only_on_its_own_node_while_the_game_is_open() {
    let mut store = store();
    store
        .put_setting("home_nodes", &json!(["alpha", "beta"]), "test", T0)
        .unwrap();
    let start = store
        .run_start("alpha", ALICE, "snake", &rid(70), T0)
        .unwrap();
    let run = start["run"].as_str().unwrap().to_string();
    let seed = start["seed"].as_str().unwrap().to_string();
    let replay = snake_replay(&seed, "150;").unwrap();
    let finish = |store: &mut ArcadeStore, node: &str, n: u64| {
        store.run_finish(
            node,
            ALICE,
            &run,
            true,
            "",
            replay.score,
            150,
            &[],
            "150;",
            &rid(n),
            T0 + 60_000,
        )
    };
    // Another node (even a home node) can't finish it.
    assert_eq!(
        code(finish(&mut store, "beta", 71).unwrap_err()),
        "not-your-node"
    );
    // The owner closes snake mid-run: the run can't be finished.
    store
        .put_game("snake", &json!({"approved": false}), "owner", T0 + 1000)
        .unwrap();
    assert_eq!(
        code(finish(&mut store, "alpha", 72).unwrap_err()),
        "game-closed"
    );
    // Open again: the issuing node finishes it.
    store
        .put_game("snake", &json!({"approved": true}), "owner", T0 + 2000)
        .unwrap();
    let done = finish(&mut store, "alpha", 73).unwrap();
    assert_eq!(done["state"], "verified", "{done}");
    store.verify().unwrap();
}
