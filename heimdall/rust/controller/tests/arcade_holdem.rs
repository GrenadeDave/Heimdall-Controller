//! L8 A4, part 3: the Texas hold'em engine (no ledger). Hand ranking, blinds
//! and the order of play, raises (minimums, short all-ins), uncalled bets,
//! side pots for every all-in combination, ties and odd chips, the rake, the
//! turn clock, and free and bought tokens conserved through every pot.

use heimdall_controller::arcade_holdem::{Action, Chips, Seat, Table, best, category_name, eval5};
use heimdall_controller::arcade_rng::ChaCha;

/// A card from text: rank (2-9, T, J, Q, K, A) and suit (s, h, d, c).
fn c(text: &str) -> u8 {
    let bytes = text.as_bytes();
    let rank = match bytes[0] {
        b'T' => 10,
        b'J' => 11,
        b'Q' => 12,
        b'K' => 13,
        b'A' => 14,
        digit => digit - b'0',
    };
    let suit = match bytes[1] {
        b's' => 0,
        b'h' => 1,
        b'd' => 2,
        _ => 3,
    };
    suit * 13 + (rank - 2)
}

fn cards(text: &str) -> Vec<u8> {
    text.split_whitespace().map(c).collect()
}

/// A deck that deals these hole cards (seat order from the small blind, one
/// card each per round) and this board; the rest follows in order.
fn deck(holes: &[&str], board: &str) -> Vec<u8> {
    let holes: Vec<Vec<u8>> = holes.iter().map(|hole| cards(hole)).collect();
    let mut order = Vec::new();
    for round in 0..2 {
        for hole in &holes {
            order.push(hole[round]);
        }
    }
    order.extend(cards(board));
    for card in 0..52u8 {
        if !order.contains(&card) {
            order.push(card);
        }
    }
    order
}

fn table(stacks: &[(i64, i64)]) -> Table {
    let mut table = Table::new(1, 2, 5, 3, stacks.len());
    for (index, (bonus, cashable)) in stacks.iter().enumerate() {
        table.seats[index] = Some(Seat::new(
            &format!("p{index}"),
            Chips {
                bonus: *bonus,
                cashable: *cashable,
            },
        ));
    }
    table
}

fn stack(table: &Table, index: usize) -> i64 {
    table.seats[index].as_ref().unwrap().stack.total()
}

fn act(table: &mut Table, who: &str, action: &str) {
    table
        .act(who, Action::parse(action).unwrap())
        .unwrap_or_else(|code| panic!("{who} {action}: {code}"));
}

#[test]
fn hands_rank_in_the_usual_order() {
    let value = |text: &str| eval5(&cards(text).try_into().unwrap());
    let order = [
        "2s 4h 6d 8c Ts",
        "2s 2h 6d 8c Ts",
        "2s 2h 6d 6c Ts",
        "2s 2h 2d 8c Ts",
        "As 2h 3d 4c 5s",
        "6s 7h 8d 9c Ts",
        "2s 4s 6s 8s Ts",
        "2s 2h 2d 8c 8s",
        "2s 2h 2d 2c Ts",
        "As 2s 3s 4s 5s",
        "Ts Js Qs Ks As",
    ];
    for pair in order.windows(2) {
        assert!(value(pair[0]) < value(pair[1]), "{} < {}", pair[0], pair[1]);
    }
    assert_eq!(category_name(value("As 2h 3d 4c 5s")), "a straight");
    // Kickers decide within a category; suits never do.
    assert!(value("As Ah 9d 8c 3s") > value("Ad Ac 9h 8s 2d"));
    assert_eq!(value("As Ah 9d 8c 3s"), value("Ad Ac 9h 8s 3d"));
    // The best five of seven.
    assert_eq!(
        category_name(best(&cards("2s 3h 9s Ts Js Qs Ks"))),
        "a straight flush"
    );
}

#[test]
fn heads_up_the_button_posts_the_small_blind_and_acts_first() {
    let mut table = table(&[(100, 0), (100, 0)]);
    assert!(table.start_hand(deck(&["As Ah", "Ks Kh"], "2c 7d 9h Jc 3s")));
    assert_eq!(table.button, 0);
    assert_eq!(stack(&table, 0), 99);
    assert_eq!(stack(&table, 1), 98);
    assert_eq!(table.legal("p0"), vec!["fold", "call", "raise", "allin"]);
    assert!(table.legal("p1").is_empty());
    act(&mut table, "p0", "call");
    // The big blind has the option.
    assert_eq!(table.legal("p1"), vec!["fold", "check", "raise", "allin"]);
    act(&mut table, "p1", "check");
    // After the flop the big blind (not the button) acts first.
    assert_eq!(table.hand.as_ref().unwrap().board.len(), 3);
    assert!(!table.legal("p1").is_empty());
    for _ in 0..3 {
        act(&mut table, "p1", "check");
        act(&mut table, "p0", "check");
    }
    // Aces win 4, less the rake (5 % of 4 is 0).
    assert!(table.hand.is_none());
    assert_eq!(stack(&table, 0), 102);
    assert_eq!(stack(&table, 1), 98);
}

#[test]
fn raises_have_a_minimum_and_a_short_all_in_does_not_reopen_the_betting() {
    // Three seats: p0 button, p1 small blind, p2 big blind; p1 is short.
    let mut table = table(&[(100, 0), (9, 0), (100, 0)]);
    assert!(table.start_hand(deck(&["Ts 9s", "2c 3d", "Qh Jh"], "4c 7d 8h Kc 5s")));
    // p0 acts first: a raise to 3 is below the minimum (2 + 2).
    assert_eq!(table.act("p0", Action::RaiseTo(3)), Err("raise-too-small"));
    act(&mut table, "p0", "raise:6");
    // p1 has 8 behind: all-in to 9, short of a full raise (6 + 4).
    act(&mut table, "p1", "allin");
    act(&mut table, "p2", "call");
    // p0 already acted and faces only a short raise: call or fold, not raise.
    assert_eq!(table.act("p0", Action::RaiseTo(20)), Err("cannot-raise"));
    assert_eq!(table.legal("p0"), vec!["fold", "call"]);
    act(&mut table, "p0", "call");
    assert_eq!(table.hand.as_ref().unwrap().board.len(), 3);
}

#[test]
fn an_uncalled_bet_is_returned_and_no_flop_means_no_rake() {
    let mut table = table(&[(100, 0), (100, 0), (100, 0)]);
    assert!(table.start_hand(deck(&["Ts 9s", "2c 3d", "Qh Jh"], "4c 7d 8h Kc 5s")));
    act(&mut table, "p0", "raise:30");
    act(&mut table, "p1", "fold");
    act(&mut table, "p2", "fold");
    let last = table.last.clone().unwrap();
    assert_eq!(last.rake.total(), 0);
    assert!(
        last.awards
            .iter()
            .any(|award| award.kind == "returned" && award.chips.total() == 28)
    );
    // p0 wins the blinds: 100 + 1 + 2.
    assert_eq!(stack(&table, 0), 103);
    assert_eq!(stack(&table, 1), 99);
    assert_eq!(stack(&table, 2), 98);
}

#[test]
fn side_pots_cover_every_all_in_combination() {
    // Stacks 10, 30, 60 and 100 all-in preflop; the board decides each pot.
    // p1 (small blind) has the best hand, then p3, then p0, then p2.
    let stacks = [(10, 0), (30, 0), (60, 0), (100, 0)];
    let mut table = table(&stacks);
    table.rake_cap = 0;
    // Holes from the small blind: p1 eights, p2 kings, p3 rags, p0 aces.
    assert!(table.start_hand(deck(
        &["8s 8h", "Kd Kh", "2c 7d", "Ad Ac"],
        "As 8d 3h 9c 4s"
    )));
    // Seat order from the small blind: p1 (SB), p2 (BB), p3, p0 (button).
    assert_eq!(table.button, 0);
    act(&mut table, "p3", "allin");
    act(&mut table, "p0", "allin");
    act(&mut table, "p1", "allin");
    act(&mut table, "p2", "allin");
    assert!(table.hand.is_none());
    let last = table.last.clone().unwrap();
    let total: i64 = last.awards.iter().map(|award| award.chips.total()).sum();
    assert_eq!(total, 200, "every chip comes back out");
    // p0 has trip aces (the best hand) but only 10 in: the main pot of 40.
    assert_eq!(stack(&table, 0), 40);
    // p1 trip eights: the next pot (30 - 10) x 3 = 60.
    assert_eq!(stack(&table, 1), 60);
    // p2 kings and p3 high card share no pot except their own levels:
    // pot 3 is (60 - 30) x 2 = 60 to p2 (kings beat 7-high), and p3's 40 above 60 comes back.
    assert_eq!(stack(&table, 2), 60);
    assert_eq!(stack(&table, 3), 40);
}

#[test]
fn a_split_pot_shares_and_the_odd_chip_goes_left_of_the_button() {
    let mut table = table(&[(50, 0), (50, 0), (50, 0)]);
    table.rake_cap = 0;
    // p1 and p2 play the board (a straight); p0 folds.
    assert!(table.start_hand(deck(&["2c 3d", "4h 2d", "Qh 4c"], "5s 6h 7d 8c 9s")));
    act(&mut table, "p0", "raise:5");
    act(&mut table, "p1", "call");
    act(&mut table, "p2", "call");
    // 15 in the pot; p0 folds on the flop.
    act(&mut table, "p1", "check");
    act(&mut table, "p2", "check");
    act(&mut table, "p0", "fold");
    for _ in 0..2 {
        act(&mut table, "p1", "check");
        act(&mut table, "p2", "check");
    }
    // 15 split two ways: p1 (left of the button) gets the odd chip.
    assert_eq!(stack(&table, 1), 50 - 5 + 8);
    assert_eq!(stack(&table, 2), 50 - 5 + 7);
}

#[test]
fn the_rake_takes_its_percentage_up_to_the_cap_once_a_flop_is_dealt() {
    let mut table = table(&[(100, 0), (100, 0)]);
    assert!(table.start_hand(deck(&["As Ah", "Ks Kh"], "2c 7d 9h Jc 3s")));
    act(&mut table, "p0", "raise:20");
    act(&mut table, "p1", "call");
    for _ in 0..3 {
        act(&mut table, "p1", "check");
        act(&mut table, "p0", "check");
    }
    // A pot of 40: 5 % is 2, under the cap of 3.
    let last = table.last.clone().unwrap();
    assert_eq!(last.rake.total(), 2);
    assert_eq!(stack(&table, 0), 100 + 20 - 2);
}

#[test]
fn the_turn_clock_checks_or_folds_and_two_misses_sit_out() {
    let mut table = table(&[(100, 0), (100, 0)]);
    assert!(table.start_hand(deck(&["As Ah", "Ks Kh"], "2c 7d 9h Jc 3s")));
    // p0 faces the big blind: the clock folds it.
    assert_eq!(table.time_out().as_deref(), Some("p0"));
    assert!(table.hand.is_none());
    assert!(!table.seats[0].as_ref().unwrap().sitting_out);
    assert!(table.start_hand(deck(&["As Ah", "Ks Kh"], "2c 7d 9h Jc 3s")));
    // Now p1 has the button; p0 is the big blind and gets the option after p1 calls.
    act(&mut table, "p1", "call");
    assert_eq!(table.time_out().as_deref(), Some("p0"));
    // A check counts as a miss too: two in a row sit p0 out.
    assert!(table.seats[0].as_ref().unwrap().sitting_out);
}

#[test]
fn free_and_bought_tokens_are_conserved_through_random_hands() {
    let mut rng = ChaCha::from_seed(&[44; 32]);
    for game in 0..300 {
        let seats = 2 + (game % 7);
        let stacks: Vec<(i64, i64)> = (0..seats)
            .map(|_| (i64::from(rng.below(80)) + 2, i64::from(rng.below(80))))
            .collect();
        let mut table = table(&stacks);
        let before = table.chips();
        let mut raked = Chips::default();
        for _ in 0..20 {
            let mut deck: Vec<u8> = (0..52).collect();
            rng.shuffle(&mut deck);
            if !table.start_hand(deck) {
                break;
            }
            let mut steps = 0;
            while table.hand.is_some() {
                let seat = table.hand.as_ref().unwrap().to_act.unwrap();
                let steam = table.seats[seat].as_ref().unwrap().steam.clone();
                let legal = table.legal(&steam);
                let pick = legal[rng.below(legal.len() as u32) as usize];
                let action = match pick {
                    "raise" => {
                        let hand = table.hand.as_ref().unwrap();
                        Action::RaiseTo(
                            hand.current_bet + hand.min_raise + i64::from(rng.below(10)),
                        )
                    }
                    other => Action::parse(other).unwrap(),
                };
                if table.act(&steam, action).is_err() {
                    table.act(&steam, Action::Fold).unwrap();
                }
                steps += 1;
                assert!(steps < 500);
            }
            let last = table.last.as_ref().unwrap();
            raked.add(last.rake);
            // Every hand: stacks plus the rake equal what sat down, bucket by bucket.
            let now = table.chips();
            assert_eq!(
                now.bonus + raked.bonus,
                before.bonus,
                "free tokens, game {game}"
            );
            assert_eq!(
                now.cashable + raked.cashable,
                before.cashable,
                "bought tokens, game {game}"
            );
            for seat in table.seats.iter().flatten() {
                assert!(seat.stack.bonus >= 0 && seat.stack.cashable >= 0);
            }
        }
    }
}
