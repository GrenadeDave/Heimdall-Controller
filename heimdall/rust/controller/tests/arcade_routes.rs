//! L8-A1.5: the 504 trap (found by L5-12) on every arcade wallet write.
//!
//! A route answers 504 when its store call passes the deadline, but the
//! blocking task keeps running and may still commit. The node then retries with
//! the same bytes. Each write here is forced down that path against the real
//! Controller binary: another connection holds `arcade.db`'s write lock, the
//! route answers 504 at its deadline (1 s through the test override), the lock
//! is released, the queued write commits, and the retry must replay it, not do
//! it again. Every write's effect is then counted once in the journal.

use rusqlite::Connection;
use serde_json::{Value, json};
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Child, Command as Process, Stdio};
use std::time::{Duration, SystemTime};

const OPERATOR: &str = "l8-operator-token-0123456789abcdef0123";
const CLUSTER: &str = "00000000000000000000000000000001";
const PLAYER: &str = "76561198000000042";
/// The forced deadline. Not the override's 1 s minimum: on the lab's shared
/// HDD under parallel gates an SQLite commit (synchronous=FULL) takes 150 to
/// 550 ms, so an ordinary write could pass 1 s and answer 504 where the test
/// wants 200. 3 s leaves room for a few commits; each trap waits it out once.
const STORE_LIMIT_MS: u64 = 3000;

struct Running(Child);

impl Drop for Running {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

struct Scratch(PathBuf);

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

struct Lab {
    _child: Running,
    address: SocketAddr,
    scratch: Scratch,
}

fn start() -> Lab {
    let stamp = SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let path = std::env::temp_dir().join(format!("heimdall-l8-504-{}-{stamp}", std::process::id()));
    std::fs::create_dir(&path).unwrap();
    let scratch = Scratch(path);
    std::fs::write(scratch.0.join("operator.token"), OPERATOR).unwrap();
    let mut child = Running(
        Process::new(env!("CARGO_BIN_EXE_heimdall-controller"))
            .env(
                heimdall_controller::arcade_http::STORE_LIMIT_ENV,
                STORE_LIMIT_MS.to_string(),
            )
            .args(["serve", "127.0.0.1:0"])
            .arg(scratch.0.join("authority.db"))
            .arg(CLUSTER)
            .arg("--operator-token-file")
            .arg(scratch.0.join("operator.token"))
            .stdout(Stdio::piped())
            .spawn()
            .unwrap(),
    );
    let mut line = String::new();
    BufReader::new(child.0.stdout.take().unwrap())
        .read_line(&mut line)
        .unwrap();
    let address = line
        .trim()
        .strip_prefix("listening=")
        .unwrap()
        .parse()
        .unwrap();
    Lab {
        _child: child,
        address,
        scratch,
    }
}

impl Lab {
    fn arcade_db(&self) -> PathBuf {
        heimdall_controller::arcade_http::database_path(&self.scratch.0.join("authority.db"))
    }

    /// One request, no retry.
    fn once(&self, method: &str, path: &str, token: &str, body: &Value) -> (u16, Value) {
        let auth = format!("Bearer {token}");
        let text = if body.is_null() {
            String::new()
        } else {
            body.to_string()
        };
        send(
            self.address,
            method,
            path,
            &[("Authorization", auth.as_str())],
            &text,
        )
    }

    /// A request that must succeed. A 503 (store busy, rolled back) is
    /// retried; nothing in this test holds the lock outside `trap`. So is a
    /// 504, as a node retries one: the same bytes replay a late commit (every
    /// write here carries a request id or sets a value), so on a slow, busy
    /// disk an ordinary write that passes the deadline still counts once.
    fn call(&self, method: &str, path: &str, token: &str, body: Value) -> Value {
        let mut reply = self.once(method, path, token, &body);
        for _ in 0..20 {
            if reply.0 != 503 && reply.0 != 504 {
                break;
            }
            std::thread::sleep(Duration::from_millis(250));
            reply = self.once(method, path, token, &body);
        }
        assert_eq!(reply.0, 200, "{method} {path}: {}", reply.1);
        reply.1
    }

    /// The 504 trap: the first attempt answers 504 while its write waits on
    /// a lock another connection holds; the lock is released and the write
    /// commits late; the retries (same bytes) then get the definite answer.
    /// The late write keeps the store's mutex while it waits, so every retry
    /// runs after it: the order is fixed, not a race.
    fn trap(&self, method: &str, path: &str, token: &str, body: Value) -> (u16, Value) {
        let blocker = Connection::open(self.arcade_db()).unwrap();
        blocker.busy_timeout(Duration::from_secs(10)).unwrap();
        blocker.execute_batch("BEGIN IMMEDIATE").unwrap();
        let first = self.once(method, path, token, &body);
        assert_eq!(
            first.0, 504,
            "{method} {path} should pass its deadline: {}",
            first.1
        );
        assert_eq!(first.1["error"], "store-timeout");
        blocker.execute_batch("COMMIT").unwrap();
        drop(blocker);
        // Retry as the node does: the same bytes until a definite answer. The
        // retry queues behind the late write, so on a slow disk it can pass
        // the 1 s deadline too; that is another 504, never a second commit.
        let mut reply = self.once(method, path, token, &body);
        for _ in 0..30 {
            if reply.0 != 503 && reply.0 != 504 {
                break;
            }
            std::thread::sleep(Duration::from_millis(500));
            reply = self.once(method, path, token, &body);
        }
        reply
    }

    fn enroll(&self, node: &str, session: u128) -> String {
        let body = self.call(
            "POST",
            "/v1/nodes/enroll",
            OPERATOR,
            json!({
                "node": node,
                "world": format!("{:032x}", 6),
                "session": format!("{session:032x}"),
            }),
        );
        body["credential"].as_str().unwrap().to_string()
    }
}

fn send(
    address: SocketAddr,
    method: &str,
    path: &str,
    headers: &[(&str, &str)],
    body: &str,
) -> (u16, Value) {
    let deadline = Duration::from_secs(60);
    let mut socket = TcpStream::connect_timeout(&address, deadline).unwrap();
    socket.set_read_timeout(Some(deadline)).unwrap();
    socket.set_write_timeout(Some(deadline)).unwrap();
    let mut head = format!("{method} {path} HTTP/1.1\r\nHost: {address}\r\n");
    for (name, value) in headers {
        head.push_str(&format!("{name}: {value}\r\n"));
    }
    head.push_str(&format!(
        "Content-Type: application/json\r\nConnection: close\r\nContent-Length: {}\r\n\r\n",
        body.len()
    ));
    socket.write_all(head.as_bytes()).unwrap();
    socket.write_all(body.as_bytes()).unwrap();
    let mut response = String::new();
    socket.read_to_string(&mut response).unwrap();
    let (header, body) = response.split_once("\r\n\r\n").unwrap();
    let status = header
        .split_ascii_whitespace()
        .nth(1)
        .unwrap()
        .parse()
        .unwrap();
    (status, serde_json::from_str(body).unwrap_or(Value::Null))
}

fn request(n: u128) -> String {
    format!("{:032x}", 0xa15_0000 + n)
}

/// Transactions of one kind in the journal.
fn count(journal: &[Value], kind: &str) -> usize {
    journal.iter().filter(|tx| tx["kind"] == kind).count()
}

fn assert_replayed(reply: &(u16, Value), what: &str) {
    assert_eq!(reply.0, 200, "{what} retry: {}", reply.1);
    assert_eq!(
        reply.1["replay"], true,
        "{what}: the retry must replay the late commit: {}",
        reply.1
    );
}

#[test]
fn every_wallet_write_committed_behind_a_504_replays_on_the_retry_and_counts_once() {
    let lab = start();
    assert!(Path::new(&lab.arcade_db()).exists());
    for (key, value) in [("enabled", json!(true)), ("home_nodes", json!(["alpha"]))] {
        lab.call(
            "PUT",
            &format!("/v1/arcade/settings/{key}"),
            OPERATOR,
            json!({"value": value, "by": "l8-504"}),
        );
    }
    lab.call(
        "POST",
        "/v1/arcade/no-real-money",
        OPERATOR,
        json!({"confirm": true, "by": "l8-504"}),
    );
    lab.call(
        "PUT",
        "/v1/arcade/settings/buying_enabled",
        OPERATOR,
        json!({"value": true, "by": "l8-504"}),
    );

    // Operator adjustment.
    let adjust = lab.trap(
        "POST",
        &format!("/v1/arcade/players/{PLAYER}/adjust"),
        OPERATOR,
        json!({"requestId": request(1), "bucket": "cashable", "delta": 50, "reason": "stake", "by": "l8-504"}),
    );
    assert_replayed(&adjust, "adjust");

    let node = lab.enroll("alpha", 0x81);
    let plan = lab.call(
        "POST",
        "/v1/arcade/node/reconcile",
        &node,
        json!({"worldBankSeq": 0}),
    );
    assert_eq!(plan["open"], true, "{plan}");

    // The daily gift: the retry replays; a fresh request the same day is refused.
    let gift = lab.trap(
        "POST",
        "/v1/arcade/node/gift",
        &node,
        json!({"requestId": request(2), "steam": PLAYER}),
    );
    assert_replayed(&gift, "gift");
    assert_eq!(gift.1["receipt"]["bonus"], 15, "{}", gift.1);
    let again = lab.once(
        "POST",
        "/v1/arcade/node/gift",
        &node,
        &json!({"requestId": request(3), "steam": PLAYER}),
    );
    assert_ne!(again.0, 200, "a second gift the same day: {}", again.1);

    // A buy: begin, then the applied report, each behind a 504.
    let buy = lab.trap(
        "POST",
        "/v1/arcade/node/orders",
        &node,
        json!({"requestId": request(4), "steam": PLAYER, "identity": "144115188075855897", "kind": "buy", "tokens": 5}),
    );
    assert_replayed(&buy, "buy");
    let ticket = &buy.1["ticket"];
    assert_eq!(ticket["seq"], 1, "{}", buy.1);
    let applied = lab.trap(
        "POST",
        "/v1/arcade/node/orders/1/applied",
        &node,
        json!({"requestId": request(5), "worldBankSeq": 1, "creditsMoved": ticket["creditDelta"].as_i64().unwrap().abs()}),
    );
    assert_replayed(&applied, "buy applied");

    // A cash-out: the same two steps.
    let sell = lab.trap(
        "POST",
        "/v1/arcade/node/orders",
        &node,
        json!({"requestId": request(6), "steam": PLAYER, "identity": "144115188075855897", "kind": "sell", "tokens": 10}),
    );
    assert_replayed(&sell, "sell");
    let ticket = &sell.1["ticket"];
    assert_eq!(ticket["seq"], 2, "{}", sell.1);
    let applied = lab.trap(
        "POST",
        "/v1/arcade/node/orders/2/applied",
        &node,
        json!({"requestId": request(7), "worldBankSeq": 2, "creditsMoved": ticket["creditDelta"].as_i64().unwrap().abs()}),
    );
    assert_replayed(&applied, "sell applied");

    // The writes without a request ID are idempotent by state: the save
    // watermark only rises and settles what is still applied; an ack only
    // marks notices read; a reconcile for the same boot repeats its plan.
    let saved = lab.trap(
        "POST",
        "/v1/arcade/node/saved",
        &node,
        json!({"savedBankSeq": 2}),
    );
    assert_eq!(saved.0, 200, "saved retry: {}", saved.1);
    let ack = lab.trap(
        "POST",
        &format!("/v1/arcade/node/players/{PLAYER}/notices/ack"),
        &node,
        json!({"upTo": 1000}),
    );
    assert_eq!(ack.0, 200, "ack retry: {}", ack.1);
    let plan = lab.trap(
        "POST",
        "/v1/arcade/node/reconcile",
        &node,
        json!({"worldBankSeq": 2}),
    );
    assert_eq!(plan.0, 200, "reconcile retry: {}", plan.1);
    assert_eq!(plan.1["open"], true, "{}", plan.1);
    assert_eq!(plan.1["apply"], json!([]), "{}", plan.1);

    // Each effect exactly once.
    let journal = lab.call(
        "GET",
        "/v1/arcade/journal?after=0&limit=1000",
        OPERATOR,
        Value::Null,
    );
    let journal = journal["journal"].as_array().unwrap().clone();
    for (kind, expected) in [
        ("admin.adjust", 1),
        ("grant.daily", 1),
        ("buy.pending", 1),
        ("buy.settle", 1),
        ("sell.hold", 1),
        ("sell.settle", 1),
    ] {
        assert_eq!(count(&journal, kind), expected, "{kind}: {journal:#?}");
    }
    assert_eq!(journal.len(), 6, "{journal:#?}");
    for tx in &journal {
        let sum: i64 = tx["entries"]
            .as_array()
            .unwrap()
            .iter()
            .map(|entry| entry[2].as_i64().unwrap())
            .sum();
        assert_eq!(sum, 0, "{tx}");
    }
    let orders = lab.call(
        "GET",
        "/v1/arcade/nodes/alpha/orders",
        OPERATOR,
        Value::Null,
    );
    let orders = orders["orders"].as_array().unwrap();
    assert_eq!(orders.len(), 2, "{orders:#?}");
    assert!(
        orders.iter().all(|order| order["state"] == "settled"),
        "{orders:#?}"
    );
    let wallet = lab.call(
        "GET",
        &format!("/v1/arcade/players/{PLAYER}"),
        OPERATOR,
        Value::Null,
    );
    let wallet = &wallet["wallet"];
    assert_eq!(wallet["bonus"], 15, "{wallet}");
    assert_eq!(wallet["cashable"], 45, "{wallet}");
    assert_eq!(wallet["arriving"], 0, "{wallet}");
    assert_eq!(wallet["held"], 0, "{wallet}");
}

/// L8 A2: the games list and a chess game against the AI through HTTP; the
/// AI's reply is made outside the store lock in the same request.
#[test]
fn games_are_listed_closed_then_open_and_the_ai_answers_through_http() {
    let lab = start();
    lab.call(
        "PUT",
        "/v1/arcade/settings/enabled",
        OPERATOR,
        json!({"value": true, "by": "l8-a2"}),
    );
    let node = lab.enroll("alpha", 0x91);
    let games = lab.call("GET", "/v1/arcade/node/games", &node, Value::Null);
    let states: Vec<_> = games["games"]
        .as_array()
        .unwrap()
        .iter()
        .map(|game| (game["id"].clone(), game["state"].clone()))
        .collect();
    assert_eq!(
        states,
        vec![
            (json!("blackjack"), json!("closed")),
            (json!("chess"), json!("closed")),
            (json!("snake"), json!("closed")),
            (json!("tower_drop"), json!("closed")),
            (json!("uranium_rush"), json!("closed")),
            (json!("hanoi"), json!("closed")),
            (json!("mines"), json!("closed")),
            (json!("roulette"), json!("closed")),
            (json!("ore_reels"), json!("closed")),
            (json!("hilo"), json!("closed")),
            (json!("holdem"), json!("closed")),
            (json!("dice_table"), json!("closed")),
            (json!("dice"), json!("closed")),
        ]
    );
    let closed = lab.once(
        "POST",
        "/v1/arcade/node/chess/ai",
        &node,
        &json!({"requestId": request(50), "steam": PLAYER, "level": "medium", "color": "black"}),
    );
    assert_eq!(closed.0, 403, "{}", closed.1);
    assert_eq!(closed.1["error"], "game-closed");
    lab.call(
        "PUT",
        "/v1/arcade/games/chess",
        OPERATOR,
        json!({"approved": true, "by": "owner"}),
    );
    let games = lab.call("GET", "/v1/arcade/games", OPERATOR, Value::Null);
    assert_eq!(games["games"][1]["approved"], true);
    let started = lab.call(
        "POST",
        "/v1/arcade/node/chess/ai",
        &node,
        json!({"requestId": request(51), "steam": PLAYER, "level": "medium", "color": "black"}),
    );
    let room = started["room"]["room"].as_str().unwrap().to_string();
    // White is the AI: it has already moved when the response comes back.
    assert_eq!(
        started["room"]["moves"].as_array().unwrap().len(),
        1,
        "{started}"
    );
    assert_eq!(started["room"]["yourTurn"], true);
    assert_eq!(started["aiToMove"], false);
    let moved = lab.call(
        "POST",
        &format!("/v1/arcade/node/chess/{room}/move"),
        &node,
        json!({"requestId": request(52), "steam": PLAYER, "uci": "e7e5"}),
    );
    // Black's reply and the AI's answer to it.
    assert_eq!(
        moved["room"]["moves"].as_array().unwrap().len(),
        3,
        "{moved}"
    );
    let view = lab.call(
        "GET",
        &format!("/v1/arcade/node/chess/{room}?steam={PLAYER}"),
        &node,
        Value::Null,
    );
    assert_eq!(view["room"]["yourColor"], "black");
    assert_eq!(view["room"]["yourTurn"], true);
    let mine = lab.call(
        "GET",
        &format!("/v1/arcade/node/players/{PLAYER}/chess"),
        &node,
        Value::Null,
    );
    assert_eq!(mine["rooms"][0]["room"], room.as_str());
    assert_eq!(mine["rating"]["elo"], 1200);
    let swept = lab.call("POST", "/v1/arcade/sweep", OPERATOR, Value::Null);
    assert_eq!(swept["swept"]["chessForfeited"], 0);
}

/// L8 A3 through HTTP: a replayed run with flags (kept off the board until the
/// owner clears it), Tower of Hanoi, the player's and the owner's boards, and
/// the test clock refused on a release build.
#[test]
fn a3_runs_puzzles_boards_and_flags_through_http() {
    let lab = start();
    lab.call(
        "PUT",
        "/v1/arcade/settings/enabled",
        OPERATOR,
        json!({"value": true, "by": "l8-a3"}),
    );
    for game in ["snake", "tower_drop", "hanoi"] {
        lab.call(
            "PUT",
            &format!("/v1/arcade/games/{game}"),
            OPERATOR,
            json!({"approved": true, "by": "owner"}),
        );
    }
    lab.call(
        "PUT",
        "/v1/arcade/settings/hanoi_disks",
        OPERATOR,
        json!({"value": 3, "by": "owner"}),
    );
    let node = lab.enroll("alpha", 0x93);
    let started = lab.call(
        "POST",
        "/v1/arcade/node/runs/start",
        &node,
        json!({"requestId": request(60), "steam": PLAYER, "game": "snake"}),
    );
    let run = started["run"].as_str().unwrap().to_string();
    assert_eq!(started["rulesVersion"], "snake/1");
    let bad = lab.once(
        "POST",
        "/v1/arcade/node/runs/start",
        &node,
        &json!({"requestId": request(61), "steam": PLAYER, "game": "chess"}),
    );
    assert_eq!(bad.0, 404, "{}", bad.1);
    let bad_flags = lab.once(
        "POST",
        &format!("/v1/arcade/node/runs/{run}/finish"),
        &node,
        &json!({"requestId": request(62), "steam": PLAYER, "verified": true, "score": 10, "ticks": 60, "flags": ["Not Kebab"]}),
    );
    assert_eq!(bad_flags.0, 400, "{}", bad_flags.1);
    std::thread::sleep(Duration::from_millis(1100));
    let finished = lab.call(
        "POST",
        &format!("/v1/arcade/node/runs/{run}/finish"),
        &node,
        json!({"requestId": request(63), "steam": PLAYER, "verified": true, "reason": "", "score": 60, "ticks": 60, "flags": ["perfect-play"]}),
    );
    assert_eq!(finished["state"], "verified");
    assert_eq!(finished["counted"], false);
    let flags = lab.call("GET", "/v1/arcade/flags", OPERATOR, Value::Null);
    assert_eq!(flags["flags"][0]["run"], run.as_str());
    let mine = lab.call(
        "GET",
        &format!("/v1/arcade/node/players/{PLAYER}/boards"),
        &node,
        Value::Null,
    );
    let tower = mine["boards"]
        .as_array()
        .unwrap()
        .iter()
        .find(|board| board["board"] == "snake")
        .unwrap()
        .clone();
    assert!(tower["you"].is_null(), "{tower}");
    lab.call(
        "POST",
        &format!("/v1/arcade/flags/{run}/clear"),
        OPERATOR,
        json!({"by": "owner", "reason": "fine"}),
    );
    let boards = lab.call("GET", "/v1/arcade/boards", OPERATOR, Value::Null);
    let tower = boards["boards"]
        .as_array()
        .unwrap()
        .iter()
        .find(|board| board["board"] == "snake")
        .unwrap()
        .clone();
    assert_eq!(tower["rows"][0]["steam"], PLAYER, "{tower}");
    assert_eq!(tower["prizes"][0]["tokens"], 50);
    // The prize switch: off, then on with the current revision; a stale revision gets 409.
    let switch = lab.call("GET", "/v1/arcade/prizes", OPERATOR, Value::Null);
    assert_eq!(switch["enabled"], false);
    assert_eq!(switch["revision"], 0);
    let node_view = lab.once("GET", "/v1/arcade/prizes", &node, &Value::Null);
    assert_eq!(node_view.0, 403, "{}", node_view.1);
    let on = lab.call(
        "PUT",
        "/v1/arcade/prizes",
        OPERATOR,
        json!({"enabled": true, "revision": 0, "by": "owner"}),
    );
    assert_eq!(on["enabled"], true);
    assert_eq!(on["revision"], 1);
    let stale = lab.once(
        "PUT",
        "/v1/arcade/prizes",
        OPERATOR,
        &json!({"enabled": false, "revision": 0, "by": "owner"}),
    );
    assert_eq!(stale.0, 409, "{}", stale.1);
    assert_eq!(stale.1["error"], "revision-mismatch");
    // A3c: a field the route doesn't know is refused, never ignored.
    let typo = lab.once(
        "PUT",
        "/v1/arcade/prizes",
        OPERATOR,
        &json!({"enabled": true, "revision": 1, "by": "owner", "boardOff": ["snake"]}),
    );
    assert_eq!(typo.0, 400, "{}", typo.1);
    assert_eq!(typo.1["error"], "unknown-field");
    let games = lab.call("GET", "/v1/arcade/node/games", &node, Value::Null);
    assert_eq!(games["prizesThisWeek"], true);
    // Tower of Hanoi, 3 disks, solved in 7.
    lab.call(
        "POST",
        "/v1/arcade/node/hanoi",
        &node,
        json!({"requestId": request(70), "steam": PLAYER, "action": "new"}),
    );
    let mut last = Value::Null;
    for (index, (from, to)) in [(1, 3), (1, 2), (3, 2), (1, 3), (2, 1), (2, 3), (1, 3)]
        .into_iter()
        .enumerate()
    {
        last = lab.call(
            "POST",
            "/v1/arcade/node/hanoi",
            &node,
            json!({"requestId": request(71 + index as u128), "steam": PLAYER, "action": "move", "from": from, "to": to}),
        );
    }
    assert_eq!(last["state"], "won", "{last}");
    assert_eq!(last["score"], 300);
    let current = lab.call(
        "GET",
        &format!("/v1/arcade/node/hanoi/{PLAYER}"),
        &node,
        Value::Null,
    );
    assert!(current["puzzle"].is_null());
    // The test clock exists only in lab builds (feature lab-clock).
    let clock = lab.once(
        "POST",
        "/v1/arcade/sweep",
        OPERATOR,
        &json!({"atUnixMs": 4_000_000_000_000_i64}),
    );
    if cfg!(feature = "lab-clock") {
        assert_eq!(clock.0, 200, "{}", clock.1);
    } else {
        assert_eq!(clock.0, 400, "{}", clock.1);
        assert_eq!(clock.1["error"], "lab-clock-not-built");
    }
}
