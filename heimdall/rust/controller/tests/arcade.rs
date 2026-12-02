//! L8 A1: the arcade wallet's ledger and crash reconciliation, offline
//! (`heimdall/docs/ARCADE-DESIGN.md` §2.7a "Tests").
//!
//! A fake node holds a fake world (credits per identity plus `bank_seq`, and
//! the list of orders it applied) and a list of saves. A crash reloads the last
//! save; a backup restore loads an older one. After every boot's reconcile the
//! world and the ledger must agree exactly:
//! - every order the ledger counts (not voided or released) is in the world
//!   once, and no other order is;
//! - each identity's credits equal its start plus the counted cash-outs minus
//!   the counted purchases (what each actually took);
//! - the journal balances and its cache matches.

use heimdall_controller::arcade::{Applied, ArcadeError, ArcadeStore, OrderKind, Ticket, player};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::path::Path;

const NODE: &str = "alpha";
const DAY: i64 = 86_400_000;
const T0: i64 = 20_000 * DAY + 3_600_000;
const START_CREDITS: i64 = 50_000;

fn rid(n: u64) -> String {
    format!("{n:032x}")
}

fn store() -> ArcadeStore {
    let mut store = ArcadeStore::open(Path::new(":memory:")).unwrap();
    store
        .put_setting("enabled", &json!(true), "test", T0)
        .unwrap();
    store
        .put_setting("home_nodes", &json!([NODE]), "test", T0)
        .unwrap();
    store.confirm_no_real_money("owner", T0).unwrap();
    store
        .put_setting("buying_enabled", &json!(true), "test", T0)
        .unwrap();
    store
}

#[derive(Clone, Debug, Default)]
struct World {
    credits: BTreeMap<i64, i64>,
    bank_seq: i64,
    applied: Vec<i64>,
}

/// Steam ID `7656119800000000{n}` has identity `n` on the node.
fn steam(identity: i64) -> String {
    format!("765611980000000{identity:02}")
}

struct Node {
    store: ArcadeStore,
    boot: u64,
    world: World,
    saves: Vec<World>,
    requests: u64,
    now: i64,
}

impl Node {
    fn new(players: i64) -> Self {
        let mut world = World::default();
        for identity in 1..=players {
            world.credits.insert(identity, START_CREDITS);
        }
        let mut node = Node {
            store: store(),
            boot: 0,
            world: world.clone(),
            saves: vec![world],
            requests: 0,
            now: T0,
        };
        for identity in 1..=players {
            node.grant(identity, 40);
        }
        node.boot_and_reconcile();
        node
    }

    fn session(&self) -> String {
        format!("{:032x}", 0x1000 + self.boot)
    }

    fn next_request(&mut self) -> String {
        self.requests += 1;
        self.now += 1000;
        rid(self.requests)
    }

    fn grant(&mut self, identity: i64, tokens: i64) {
        let request = self.next_request();
        self.store
            .adjust(
                &steam(identity),
                "cashable",
                tokens,
                "test stake",
                "test",
                &request,
                self.now,
            )
            .unwrap();
    }

    /// Apply one ticket to the live world in one "tick".
    fn apply(&mut self, ticket: &Ticket) -> Applied {
        let balance = self
            .world
            .credits
            .get(&ticket.identity)
            .copied()
            .unwrap_or(0);
        let moved = if ticket.credit_delta < 0 {
            let due = -ticket.credit_delta;
            if ticket.reapply {
                due.min(balance)
            } else if balance < due {
                return Applied::Failed;
            } else {
                due
            }
        } else {
            ticket.credit_delta
        };
        let sign = if ticket.credit_delta < 0 { -1 } else { 1 };
        *self.world.credits.entry(ticket.identity).or_insert(0) += sign * moved;
        assert!(ticket.seq > self.world.bank_seq, "applied out of order");
        self.world.bank_seq = ticket.seq;
        self.world.applied.push(ticket.seq);
        Applied::Done {
            world_bank_seq: ticket.seq,
            credits_moved: moved,
        }
    }

    fn report(&mut self, seq: i64, applied: Applied) -> Value {
        let request = self.next_request();
        let session = self.session();
        self.store
            .report_applied(NODE, &session, &request, seq, applied, self.now)
            .unwrap()
    }

    /// A new boot on the current world: reconcile and apply its plan.
    /// `crash_after` stops after that many re-applications (a second crash).
    fn boot_with(&mut self, crash_after: Option<usize>) -> bool {
        self.boot += 1;
        self.now += 1000;
        let session = self.session();
        let plan = self
            .store
            .reconcile(NODE, &session, self.world.bank_seq, self.now)
            .unwrap();
        for (index, ticket) in plan.apply.iter().enumerate() {
            if crash_after == Some(index) {
                return false;
            }
            let applied = self.apply(ticket);
            self.report(ticket.seq, applied);
        }
        true
    }

    fn boot_and_reconcile(&mut self) {
        assert!(self.boot_with(None));
        self.check();
    }

    fn save(&mut self) {
        self.saves.push(self.world.clone());
        let session = self.session();
        self.now += 1000;
        self.store
            .report_saved(NODE, &session, self.world.bank_seq, self.now)
            .unwrap();
    }

    /// The process dies: the world reloads from the last save.
    fn crash(&mut self) {
        self.world = self.saves.last().unwrap().clone();
        self.boot_and_reconcile();
    }

    /// The operator restores the save `back` saves before the newest.
    fn restore(&mut self, back: usize) {
        let index = self.saves.len().saturating_sub(1 + back);
        self.world = self.saves[index].clone();
        self.saves.truncate(index + 1);
        self.boot_and_reconcile();
    }

    fn begin(
        &mut self,
        identity: i64,
        kind: OrderKind,
        tokens: i64,
    ) -> Result<Ticket, ArcadeError> {
        let request = self.next_request();
        let session = self.session();
        let response = self.store.begin_order(
            NODE,
            &session,
            &request,
            &steam(identity),
            identity,
            kind,
            tokens,
            self.now,
        )?;
        let ticket = &response["ticket"];
        Ok(Ticket {
            seq: ticket["seq"].as_i64().unwrap(),
            kind,
            steam: steam(identity),
            identity,
            tokens,
            credit_delta: ticket["creditDelta"].as_i64().unwrap(),
            reapply: false,
        })
    }

    /// A complete order, no crash.
    fn order(&mut self, identity: i64, kind: OrderKind, tokens: i64) -> Option<i64> {
        let ticket = self.begin(identity, kind, tokens).ok()?;
        let applied = self.apply(&ticket);
        self.report(ticket.seq, applied);
        Some(ticket.seq)
    }

    fn tokens(&self, identity: i64, bucket: &str) -> i64 {
        self.store
            .balance(&player(&steam(identity)), bucket)
            .unwrap()
    }

    /// The world and the ledger agree (see the file comment).
    fn check(&self) {
        self.store.verify().unwrap();
        let orders = self.store.orders(NODE).unwrap();
        let mut expected_applied: Vec<i64> = Vec::new();
        let mut expected: BTreeMap<i64, i64> = self
            .world
            .credits
            .keys()
            .map(|identity| (*identity, START_CREDITS))
            .collect();
        for order in &orders {
            let state = order["state"].as_str().unwrap();
            assert!(
                !order["reapply"].as_bool().unwrap(),
                "a re-application is still pending: {order}"
            );
            if state == "void" || state == "released" {
                continue;
            }
            assert_ne!(state, "issued", "an order is still in flight: {order}");
            let seq = order["seq"].as_i64().unwrap();
            expected_applied.push(seq);
            let identity: i64 = order["steam"].as_str().unwrap()[15..].parse().unwrap();
            let delta = if order["kind"] == "buy" {
                -order["creditsDue"].as_i64().unwrap()
            } else {
                order["credits"].as_i64().unwrap()
            };
            *expected.entry(identity).or_insert(START_CREDITS) += delta;
        }
        let mut applied = self.world.applied.clone();
        applied.sort_unstable();
        assert_eq!(
            applied, expected_applied,
            "orders in the world vs the ledger"
        );
        assert_eq!(
            self.world.credits, expected,
            "credits in the world vs the ledger"
        );
    }
}

#[test]
fn a_fault_free_buy_and_cash_out_settle_at_the_save() {
    let mut node = Node::new(1);
    let seq = node.order(1, OrderKind::Buy, 5).unwrap();
    assert_eq!(node.tokens(1, "arriving"), 5);
    assert_eq!(node.tokens(1, "cashable"), 40);
    assert_eq!(node.world.credits[&1], START_CREDITS - 5000);
    node.save();
    assert_eq!(node.tokens(1, "arriving"), 0);
    assert_eq!(node.tokens(1, "cashable"), 45);
    node.order(1, OrderKind::Sell, 10).unwrap();
    assert_eq!(node.tokens(1, "held"), 10);
    assert_eq!(node.world.credits[&1], START_CREDITS - 5000 + 8000);
    node.save();
    assert_eq!(node.tokens(1, "held"), 0);
    assert_eq!(node.tokens(1, "cashable"), 35);
    assert!(seq > 0);
    node.check();
}

#[test]
fn a_buy_killed_before_the_save_is_voided_with_a_notice() {
    let mut node = Node::new(1);
    node.order(1, OrderKind::Buy, 5).unwrap();
    node.crash();
    assert_eq!(node.tokens(1, "arriving"), 0);
    assert_eq!(node.tokens(1, "cashable"), 40);
    assert_eq!(node.world.credits[&1], START_CREDITS);
    let wallet = node.store.wallet(&steam(1), node.now).unwrap();
    let notice = wallet["notices"][0]["text"].as_str().unwrap();
    assert!(notice.contains("cancelled"), "{notice}");
}

#[test]
fn a_cash_out_killed_before_the_save_is_paid_again_once() {
    let mut node = Node::new(1);
    node.order(1, OrderKind::Sell, 10).unwrap();
    node.crash();
    assert_eq!(node.world.credits[&1], START_CREDITS + 8000);
    assert_eq!(node.world.applied.len(), 1);
    node.save();
    assert_eq!(node.tokens(1, "held"), 0);
    assert_eq!(node.tokens(1, "cashable"), 30);
    // A second crash after the save: nothing more is paid.
    node.crash();
    assert_eq!(node.world.credits[&1], START_CREDITS + 8000);
}

/// Every step boundary of a buy and of a cash-out (design §2.7a kill points).
#[test]
fn every_kill_point_reconciles() {
    for kind in [OrderKind::Buy, OrderKind::Sell] {
        for point in 0..6 {
            let mut node = Node::new(1);
            node.order(1, OrderKind::Buy, 3).unwrap();
            node.save();
            // 0: before the order is recorded.
            if point == 0 {
                node.crash();
                continue;
            }
            let ticket = node.begin(1, kind, 4).unwrap();
            if point == 1 {
                // 1: recorded, world untouched.
                node.crash();
                continue;
            }
            let applied = node.apply(&ticket);
            if point == 2 {
                // 2: credits changed in the world, no report.
                node.crash();
                continue;
            }
            node.report(ticket.seq, applied);
            if point == 3 {
                // 3: reported, no save.
                node.crash();
                continue;
            }
            node.saves.push(node.world.clone());
            if point == 4 {
                // 4: saved on disk, settlement not reported.
                node.crash();
                assert_eq!(node.tokens(1, "arriving") + node.tokens(1, "held"), 0);
                continue;
            }
            let session = node.session();
            node.store
                .report_saved(NODE, &session, node.world.bank_seq, node.now)
                .unwrap();
            // 5: settled.
            node.crash();
        }
    }
}

#[test]
fn a_crash_during_the_reconcile_is_safe() {
    let mut node = Node::new(2);
    node.order(1, OrderKind::Sell, 5).unwrap();
    node.order(2, OrderKind::Sell, 6).unwrap();
    node.world = node.saves.last().unwrap().clone();
    // Boot 1 re-pays the first cash-out, then dies before the second.
    assert!(!node.boot_with(Some(1)));
    node.world = node.saves.last().unwrap().clone();
    // Boot 2 dies before re-paying anything.
    assert!(!node.boot_with(Some(0)));
    node.world = node.saves.last().unwrap().clone();
    node.boot_and_reconcile();
    assert_eq!(node.world.credits[&1], START_CREDITS + 4000);
    assert_eq!(node.world.credits[&2], START_CREDITS + 4800);
}

#[test]
fn a_reconcile_replayed_for_the_same_boot_changes_nothing() {
    let mut node = Node::new(1);
    node.order(1, OrderKind::Buy, 2).unwrap();
    node.world = node.saves.last().unwrap().clone();
    node.boot_and_reconcile();
    let session = node.session();
    let journal = node.store.journal(0, 1000).unwrap().len();
    let plan = node
        .store
        .reconcile(NODE, &session, node.world.bank_seq, node.now)
        .unwrap();
    assert!(plan.open && plan.apply.is_empty() && plan.voided.is_empty());
    assert_eq!(node.store.journal(0, 1000).unwrap().len(), journal);
    node.check();
}

#[test]
fn backup_restores_one_two_and_ten_saves_old_reapply_settled_orders() {
    for back in [1, 2, 10] {
        let mut node = Node::new(2);
        for round in 0..12 {
            let identity = 1 + (round % 2);
            if round % 3 == 2 {
                node.order(identity, OrderKind::Sell, 2);
            } else {
                node.order(identity, OrderKind::Buy, 1);
            }
            node.save();
        }
        let tokens_before = node.tokens(1, "cashable") + node.tokens(2, "cashable");
        node.restore(back);
        // Settled purchases are charged again, so nobody keeps tokens for free;
        // the players had the credits, so nothing was clawed back.
        assert_eq!(
            node.tokens(1, "cashable") + node.tokens(2, "cashable"),
            tokens_before,
            "back {back}"
        );
        node.save();
        node.crash();
    }
}

#[test]
fn a_restored_purchase_the_player_cannot_cover_claws_back_then_records_a_debt() {
    let mut node = Node::new(1);
    node.order(1, OrderKind::Buy, 5).unwrap();
    node.save();
    assert_eq!(node.tokens(1, "cashable"), 45);
    // An older backup comes back, and in it the player has only 2,500 credits.
    node.world = node.saves[0].clone();
    node.world.credits.insert(1, 2500);
    node.saves.truncate(1);
    // Re-pin the start so the world check accounts for the spending.
    let world_before = node.world.clone();
    node.boot += 1;
    let session = node.session();
    let plan = node
        .store
        .reconcile(NODE, &session, node.world.bank_seq, node.now)
        .unwrap();
    assert_eq!(plan.apply.len(), 1);
    let applied = node.apply(&plan.apply[0]);
    assert_eq!(
        applied,
        Applied::Done {
            world_bank_seq: plan.apply[0].seq,
            credits_moved: 2500
        }
    );
    node.report(plan.apply[0].seq, applied);
    // Shortfall 2,500 credits: 3 tokens clawed back (rounded up), no debt.
    assert_eq!(node.tokens(1, "cashable"), 42);
    assert_eq!(node.world.credits[&1], 0);
    assert_eq!(
        node.store.wallet(&steam(1), node.now).unwrap()["debtCredits"],
        0
    );
    assert_ne!(world_before.credits[&1], node.world.credits[&1]);

    // Now one where the tokens are gone too: a debt, repaid from the next cash-out.
    let mut node = Node::new(1);
    node.order(1, OrderKind::Buy, 5).unwrap();
    node.save();
    let request = node.next_request();
    node.store
        .adjust(
            &steam(1),
            "cashable",
            -44,
            "spent in games",
            "test",
            &request,
            node.now,
        )
        .unwrap();
    node.world = node.saves[0].clone();
    node.world.credits.insert(1, 1000);
    node.saves.truncate(1);
    node.boot += 1;
    let session = node.session();
    let plan = node
        .store
        .reconcile(NODE, &session, node.world.bank_seq, node.now)
        .unwrap();
    let applied = node.apply(&plan.apply[0]);
    node.report(plan.apply[0].seq, applied);
    // 4,000 short: 1 token clawed (1,000), 3,000 owed.
    assert_eq!(node.tokens(1, "cashable"), 0);
    assert_eq!(
        node.store.wallet(&steam(1), node.now).unwrap()["debtCredits"],
        3000
    );
    node.grant(1, 5);
    let ticket = node.begin(1, OrderKind::Sell, 5).unwrap();
    // 5 x 800 = 4,000, of which 3,000 repays the debt.
    assert_eq!(ticket.credit_delta, 1000);
    assert_eq!(
        node.store.wallet(&steam(1), node.now).unwrap()["debtCredits"],
        0
    );
}

#[test]
fn a_failed_application_unwinds_the_order() {
    let mut node = Node::new(1);
    node.world.credits.insert(1, 100);
    node.saves = vec![node.world.clone()];
    let ticket = node.begin(1, OrderKind::Buy, 1).unwrap();
    assert_eq!(node.apply(&ticket), Applied::Failed);
    let response = node.report(ticket.seq, Applied::Failed);
    assert_eq!(response["outcome"], "unwound");
    assert_eq!(node.tokens(1, "arriving"), 0);
    // The next order is not blocked, and its number skips the void one.
    let next = node.begin(1, OrderKind::Sell, 1).unwrap();
    assert_eq!(next.seq, ticket.seq + 1);
}

#[test]
fn one_order_at_a_time_and_banking_closed_until_reconciled() {
    let mut node = Node::new(2);
    let ticket = node.begin(1, OrderKind::Buy, 1).unwrap();
    assert!(matches!(
        node.begin(2, OrderKind::Buy, 1),
        Err(ArcadeError::Busy("banking-busy"))
    ));
    let applied = node.apply(&ticket);
    node.report(ticket.seq, applied);
    // A new boot that has not reconciled yet refuses orders.
    node.boot += 1;
    assert!(matches!(
        node.begin(1, OrderKind::Buy, 1),
        Err(ArcadeError::Refused("banking-reconnecting"))
    ));
    // A report from the old boot is refused as stale once the new boot reconciles.
    node.world = node.saves.last().unwrap().clone();
    let session = node.session();
    node.store
        .reconcile(NODE, &session, node.world.bank_seq, node.now)
        .unwrap();
    let old = format!("{:032x}", 0x1000 + node.boot - 1);
    assert!(matches!(
        node.store
            .report_applied(NODE, &old, &rid(9_999_999), ticket.seq, applied, node.now),
        Err(ArcadeError::Conflict("stale-session"))
    ));
    node.check();
}

#[test]
fn lobby_and_unlisted_nodes_refuse_banking() {
    let mut store = store();
    store.reconcile("lobby", &rid(1), 0, T0).unwrap();
    let refused = store.begin_order(
        "lobby",
        &rid(1),
        &rid(2),
        &steam(1),
        1,
        OrderKind::Buy,
        1,
        T0,
    );
    assert!(matches!(
        refused,
        Err(ArcadeError::Refused("not-home-node"))
    ));
}

#[test]
fn buying_needs_the_no_real_money_confirmation() {
    let mut store = ArcadeStore::open(Path::new(":memory:")).unwrap();
    assert!(matches!(
        store.put_setting("buying_enabled", &json!(true), "test", T0),
        Err(ArcadeError::Refused("no-real-money-unconfirmed"))
    ));
    assert!(matches!(
        store.put_setting("no_real_money_confirmed", &json!({"by": "x"}), "test", T0),
        Err(ArcadeError::Invalid(_))
    ));
    store.confirm_no_real_money("owner", T0).unwrap();
    store
        .put_setting("buying_enabled", &json!(true), "test", T0)
        .unwrap();
    assert!(matches!(
        store.put_setting("sell_rate_sc", &json!(1001), "test", T0),
        Err(ArcadeError::Refused("sell-above-buy"))
    ));
}

#[test]
fn a_retired_node_voids_buys_and_releases_cash_outs() {
    let mut node = Node::new(2);
    node.order(1, OrderKind::Buy, 2).unwrap();
    node.order(2, OrderKind::Sell, 3).unwrap();
    let detail = node.store.retire_node(NODE, "owner", node.now).unwrap();
    assert_eq!(detail["voided"].as_array().unwrap().len(), 1);
    assert_eq!(detail["released"].as_array().unwrap().len(), 1);
    assert_eq!(node.tokens(1, "arriving"), 0);
    assert_eq!(node.tokens(2, "cashable"), 40);
    node.store.verify().unwrap();
}

#[test]
fn the_gift_pays_once_a_day_up_to_the_cap() {
    let mut store = store();
    let who = steam(1);
    let first = store.claim_gift(&who, &rid(1), T0).unwrap();
    assert_eq!(first["receipt"]["bonus"], 15);
    // The same request again: the same receipt, nothing paid.
    let again = store.claim_gift(&who, &rid(1), T0 + 5).unwrap();
    assert_eq!(again["receipt"], first["receipt"]);
    assert_eq!(again["replay"], true);
    assert!(matches!(
        store.claim_gift(&who, &rid(2), T0 + 10),
        Err(ArcadeError::Refused("already-claimed"))
    ));
    // Another player's body under the same request id is a conflict.
    assert!(matches!(
        store.claim_gift(&steam(2), &rid(1), T0),
        Err(ArcadeError::Conflict("request-conflict"))
    ));
    // Days later the free bucket stops at the cap.
    let mut paid = 15;
    for day in 1..10 {
        if let Ok(gift) = store.claim_gift(&who, &rid(100 + day), T0 + day as i64 * DAY) {
            paid += gift["receipt"]["bonus"].as_i64().unwrap();
        }
    }
    assert_eq!(paid, 100);
    assert_eq!(store.balance(&player(&who), "bonus").unwrap(), 100);
    assert!(matches!(
        store.claim_gift(&who, &rid(500), T0 + 20 * DAY),
        Err(ArcadeError::Refused("at-free-cap"))
    ));
}

#[test]
fn the_gift_day_follows_the_owner_time_zone() {
    let mut store = store();
    store
        .put_setting("day_timezone", &json!("+10:00"), "test", T0)
        .unwrap();
    let who = steam(1);
    let midnight_utc = 20_001 * DAY;
    // 13:59 UTC and 14:01 UTC are different days at +10:00.
    store
        .claim_gift(&who, &rid(1), midnight_utc + 13 * 3_600_000 + 59 * 60_000)
        .unwrap();
    store
        .claim_gift(&who, &rid(2), midnight_utc + 14 * 3_600_000 + 60_000)
        .unwrap();
    assert!(
        store
            .claim_gift(&who, &rid(3), midnight_utc + 20 * 3_600_000)
            .is_err()
    );
}

#[test]
fn a_replayed_order_returns_the_same_ticket_and_a_changed_one_conflicts() {
    let mut node = Node::new(1);
    let session = node.session();
    let first = node
        .store
        .begin_order(
            NODE,
            &session,
            &rid(77),
            &steam(1),
            1,
            OrderKind::Sell,
            2,
            node.now,
        )
        .unwrap();
    let again = node
        .store
        .begin_order(
            NODE,
            &session,
            &rid(77),
            &steam(1),
            1,
            OrderKind::Sell,
            2,
            node.now,
        )
        .unwrap();
    assert_eq!(first["ticket"], again["ticket"]);
    assert!(matches!(
        node.store.begin_order(
            NODE,
            &session,
            &rid(77),
            &steam(1),
            1,
            OrderKind::Sell,
            3,
            node.now
        ),
        Err(ArcadeError::Conflict("request-conflict"))
    ));
    assert_eq!(node.tokens(1, "held"), 2);
}

/// A small deterministic generator for the random suites.
struct Lcg(u64);

impl Lcg {
    fn next(&mut self, bound: u64) -> u64 {
        self.0 = self
            .0
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        (self.0 >> 33) % bound
    }
}

/// Design §2.7a: random sequences of buy, sell, save, crash and restore. The
/// default gate runs 500; the full 10^4 is `--ignored` (run it in release).
#[test]
fn random_sequences_keep_world_and_ledger_in_step() {
    random_sequences(500);
}

#[test]
#[ignore = "full count, about 15 minutes in debug: cargo test --release -- --ignored"]
fn ten_thousand_random_sequences_keep_world_and_ledger_in_step() {
    random_sequences(10_000);
}

fn random_sequences(count: u32) {
    let mut random = Lcg(0x4c38_4131);
    for sequence in 0..count {
        let mut node = Node::new(2);
        for _ in 0..10 {
            let identity = 1 + random.next(2) as i64;
            match random.next(8) {
                0 | 1 => {
                    node.order(identity, OrderKind::Buy, 1 + random.next(8) as i64);
                }
                2 | 3 => {
                    node.order(identity, OrderKind::Sell, 1 + random.next(8) as i64);
                }
                4 => node.save(),
                5 => node.crash(),
                6 => {
                    // A crash in the middle of an order.
                    if let Ok(ticket) = node.begin(identity, OrderKind::Sell, 1)
                        && random.next(2) == 0
                    {
                        let applied = node.apply(&ticket);
                        if random.next(2) == 0 {
                            node.report(ticket.seq, applied);
                        }
                    }
                    node.crash();
                }
                _ => {
                    let back = random.next(3) as usize;
                    node.restore(back);
                }
            }
        }
        node.crash();
        assert!(
            node.world.applied.windows(2).all(|pair| pair[0] < pair[1]),
            "sequence {sequence}"
        );
    }
}

/// Design A1 test: the journal sums to zero after random operations. The
/// default gate runs 10^4; the full 10^5 is `--ignored`.
#[test]
fn the_journal_balances_after_random_operations() {
    journal_operations(10_000);
}

#[test]
#[ignore = "full count: cargo test --release -- --ignored"]
fn the_journal_balances_after_a_hundred_thousand_operations() {
    journal_operations(100_000);
}

fn journal_operations(count: i64) {
    let mut random = Lcg(7);
    let mut node = Node::new(4);
    let mut operations = 0;
    while operations < count {
        let identity = 1 + random.next(4) as i64;
        match random.next(10) {
            0 => {
                let request = node.next_request();
                let _ = node.store.claim_gift(
                    &steam(identity),
                    &request,
                    node.now + operations * DAY / 50,
                );
            }
            1 | 2 => {
                node.order(identity, OrderKind::Buy, 1 + random.next(3) as i64);
            }
            3 | 4 => {
                node.order(identity, OrderKind::Sell, 1 + random.next(3) as i64);
            }
            5 => node.grant(identity, 1 + random.next(5) as i64),
            6 => node.save(),
            7 if random.next(50) == 0 => node.crash(),
            _ => {
                // A replay of an old request is harmless.
                let request = rid(1 + random.next(node.requests));
                let _ = node.store.claim_gift(&steam(identity), &request, node.now);
            }
        }
        operations += 1;
        // Keep the players funded so orders keep happening.
        if node.world.credits[&identity] < 10_000 {
            node.order(identity, OrderKind::Sell, 1);
        }
    }
    node.store.verify().unwrap();
    node.save();
    node.crash();
}
