//! L9-12 A3: the Controller's own Tower Drop replay and Uranium Rush bound
//! agree with the shared C# simulations, on vectors written by the C# suite
//! (`verification/HeimdallArcadeReplayTests.cs`, `controller-vectors`). L9-13 #2:
//! whole Uranium Rush and Snake runs too, with their flags.

use heimdall_controller::arcade_replay::{
    rush_max_score, rush_reference_catch, rush_replay, snake_max_score, snake_replay,
    timed_like_a_bot, tower_replay,
};

const VECTORS: &str = include_str!("fixtures/arcade-replay-vectors.txt");

#[test]
fn tower_drop_replays_like_the_csharp_sim() {
    let mut checked = 0;
    for line in VECTORS.lines().filter(|line| line.starts_with("tower ")) {
        let parts: Vec<&str> = line.split(' ').collect();
        let (seed, log, score, ticks, flags) = (parts[1], parts[2], parts[3], parts[4], parts[5]);
        let replay = tower_replay(seed, log).unwrap_or_else(|code| panic!("{line}: {code}"));
        assert_eq!(replay.score.to_string(), score, "{line}");
        assert_eq!(replay.ticks.to_string(), ticks, "{line}");
        let joined = if replay.flags.is_empty() {
            "-".to_string()
        } else {
            replay.flags.join("|")
        };
        assert_eq!(joined, flags, "{line}");
        checked += 1;
    }
    assert_eq!(checked, 80);
}

#[test]
fn uranium_rush_bound_matches_the_csharp_sim() {
    let mut checked = 0;
    for line in VECTORS.lines().filter(|line| line.starts_with("rush ")) {
        let parts: Vec<&str> = line.split(' ').collect();
        assert_eq!(
            rush_max_score(parts[1]).unwrap().to_string(),
            parts[2],
            "{line}"
        );
        checked += 1;
    }
    assert_eq!(checked, 30);
    assert_eq!(rush_max_score("xyz"), None);
}

#[test]
fn tower_drop_refuses_what_the_node_would() {
    let line = VECTORS
        .lines()
        .find(|line| line.starts_with("tower "))
        .unwrap();
    let parts: Vec<&str> = line.split(' ').collect();
    let (seed, log) = (parts[1], parts[2]);
    // Another seed: the same log is a different run (or none).
    let other = format!("{}{}", "1", &seed[1..]);
    assert_ne!(
        tower_replay(&other, log)
            .ok()
            .map(|r| r.score)
            .unwrap_or(-1),
        1200
    );
    assert_eq!(tower_replay("xyz", log), Err("bad-seed"));
    assert_eq!(tower_replay(seed, "10;5,5"), Err("bad-log"));
    assert_eq!(tower_replay(seed, "36001;"), Err("too-long"));
    assert_eq!(tower_replay(seed, "100;"), Err("not-ended"));
    let timeout = tower_replay(seed, "36000;").unwrap();
    assert_eq!(
        (timeout.score, timeout.ticks, timeout.won),
        (0, 36_000, false)
    );
}

#[test]
fn snake_bound_follows_the_steps() {
    assert_eq!(snake_max_score(0), 0);
    assert_eq!(snake_max_score(9), 0);
    assert_eq!(snake_max_score(10), 10);
    assert_eq!(snake_max_score(1234), 1230);
    assert_eq!(snake_max_score(72_000), 3970);
}

fn joined(flags: &[String]) -> String {
    if flags.is_empty() {
        "-".to_string()
    } else {
        flags.join("|")
    }
}

#[test]
fn uranium_rush_replays_like_the_csharp_sim() {
    let (mut checked, mut flagged) = (0, 0);
    for line in VECTORS.lines().filter(|line| line.starts_with("rushrun ")) {
        let parts: Vec<&str> = line.split(' ').collect();
        let (seed, log) = (parts[1], parts[2]);
        let replay = rush_replay(seed, log).unwrap_or_else(|code| panic!("{seed}: {code}"));
        assert_eq!(replay.score.to_string(), parts[3], "{seed} score");
        assert_eq!(replay.ticks.to_string(), parts[4], "{seed} ticks");
        assert_eq!(joined(&replay.flags), parts[5], "{seed} flags");
        assert_eq!(
            rush_reference_catch(seed).unwrap().to_string(),
            parts[6],
            "{seed} reference"
        );
        if !replay.flags.is_empty() {
            flagged += 1;
        }
        checked += 1;
    }
    assert_eq!(checked, 24);
    // Every third vector is the instant bot.
    assert_eq!(flagged, 8);
}

#[test]
fn snake_replays_like_the_csharp_sim() {
    let (mut checked, mut flagged) = (0, 0);
    for line in VECTORS.lines().filter(|line| line.starts_with("snake ")) {
        let parts: Vec<&str> = line.split(' ').collect();
        let (seed, log) = (parts[1], parts[2]);
        let replay = snake_replay(seed, log).unwrap_or_else(|code| panic!("{seed}: {code}"));
        assert_eq!(replay.score.to_string(), parts[3], "{seed} score");
        assert_eq!(replay.ticks.to_string(), parts[4], "{seed} ticks");
        assert_eq!(joined(&replay.flags), parts[5], "{seed} flags");
        if !replay.flags.is_empty() {
            flagged += 1;
        }
        checked += 1;
    }
    assert_eq!(checked, 12);
    assert!(
        flagged >= 4,
        "the instant snake bots are flagged ({flagged})"
    );
}

#[test]
fn rush_and_snake_refuse_what_the_node_would() {
    let rush = VECTORS
        .lines()
        .find(|line| line.starts_with("rushrun "))
        .unwrap();
    let parts: Vec<&str> = rush.split(' ').collect();
    let (seed, log) = (parts[1], parts[2]);
    // The log of one seed on another seed: a different shift, or refused.
    let other = format!("{}{}", "1", &seed[1..]);
    assert_ne!(
        rush_replay(&other, log).map(|r| r.score).unwrap_or(-1),
        parts[3].parse::<i64>().unwrap()
    );
    assert_eq!(rush_replay("xyz", log), Err("bad-seed"));
    for bad in [
        "",
        ";",
        "3600",
        "3600;5=25",
        "3600;5=-0",
        "3600;5=1,5=2",
        "3600;5=1,",
        "3600;3600=1",
        "3600;05=1",
    ] {
        assert_eq!(rush_replay(seed, bad), Err("bad-log"), "{bad:?}");
    }
    assert_eq!(rush_replay(seed, "3601;"), Err("too-long"));
    assert_eq!(rush_replay(seed, "100;"), Err("not-ended"));
    let idle = rush_replay(seed, "3600;").unwrap();
    assert_eq!(idle.ticks, 3600);

    let snake = VECTORS
        .lines()
        .find(|line| line.starts_with("snake "))
        .unwrap();
    let parts: Vec<&str> = snake.split(' ').collect();
    let (seed, log) = (parts[1], parts[2]);
    assert_eq!(snake_replay("xyz", log), Err("bad-seed"));
    for bad in [
        "", ";", "10", "10;5X", "10;5U,4D", "10;10U", "10;5U,", "010;",
    ] {
        assert_eq!(snake_replay(seed, bad), Err("bad-log"), "{bad:?}");
    }
    assert_eq!(snake_replay(seed, "72001;"), Err("too-long"));
    assert_eq!(snake_replay(seed, "5;"), Err("not-ended"));
    // Straight on from (5,10) heading right: the wall at x = 20, step 15.
    let straight = snake_replay(seed, "150;").unwrap();
    assert_eq!((straight.ticks, straight.won), (150, false));
    // A reversal is never accepted.
    assert_eq!(snake_replay(seed, "150;3L"), Err("illegal-input"));
}

#[test]
fn tower_timing_judged_as_a_distribution() {
    // (ticks after the move, the rest) per drop, rows 2 to 11.
    let rests = [15, 14, 13, 12, 12, 11, 10, 9, 8, 8];
    let at = |phase: i64| rests.iter().map(|rest| (phase, *rest)).collect::<Vec<_>>();
    // A3's rule: the median at most 1 tick.
    assert!(timed_like_a_bot(&at(1)));
    // L9-13 #1: a bot 2 ticks after every move (the first quarter of the rest).
    assert!(timed_like_a_bot(&at(2)));
    // ... or any fixed wait.
    assert!(timed_like_a_bot(&at(5)));
    // Too few drops say nothing.
    assert!(!timed_like_a_bot(&at(2)[..7]));
    // A person: spread over the rest.
    let person: Vec<(i64, i64)> = [8, 11, 3, 7, 6, 2, 7, 6, 6, 4]
        .iter()
        .zip(rests)
        .map(|(phase, rest)| (*phase, rest))
        .collect();
    assert!(!timed_like_a_bot(&person));
}
