//! L8 A3: the puzzles the Controller plays (heimdall/docs/ARCADE-DESIGN.md §8.1
//! #17-18). Free, no tokens; scores go on the weekly boards (`arcade_boards`).
//!
//! - **Tower of Hanoi** (the owner's HANOI): move every disk to the right-hand
//!   peg, one at a time, never a bigger disk on a smaller one. The owner picks
//!   3 to 15 disks (`hanoi_disks`, default 7; the script was fixed at 15). A
//!   game is saved per player, so it resumes on any server. Score:
//!   `disks x 100 x (2^disks - 1) / moves` (the best solution scores
//!   `disks x 100`). Fixed: the script's pick-up step is a move from a peg to a
//!   peg here (the panel can still draw a held disk).
//! - **Mine Sweep** (new): the board is hidden on the Controller and only
//!   opened cells are ever sent. Easy 9x9 with 10 mines, medium 16x16 with 40,
//!   hard 30x16 with 99. The first cell opened is always safe, with its
//!   neighbours (mines are placed after it, from the game's seed with
//!   ChaCha20). Opening a 0 opens its neighbours. The seed's SHA-256 is shown
//!   at the start and the seed at the end, so the layout can be checked. Score
//!   on a win: `mines x 100 - seconds` (at least 1).
//! - **Speed flag** (§4.3, L9-12 A5): a won puzzle is flagged `fast-actions`
//!   when its moves (Mine Sweep: only `open`s) came faster than 400 ms apart
//!   on average (from the start), or at least 20 of them with a median gap
//!   under 400 ms, or when Mine Sweep was cleared faster than its level's
//!   minimum (easy 5 s, medium 20 s, hard 45 s). Chat and the panel allow one
//!   move every 2 s. A win is also flagged `steady-pace` (L9-13 #3) when its
//!   moves came at an even pace (at least 6 gaps, the middle 80 % within
//!   250 ms of each other): a script sending a move every 2.0 s.
//! - **The week line** (L9-12 A1): a puzzle counts in the week it was played. A
//!   saved game from an earlier week can't be finished (`puzzle-expired`), and
//!   the sweeper removes it; on the boards a tie goes to the shorter game.
//! - **Rows** (L9-12 A7): at most 5,000 saved puzzles per node.

use crate::arcade::{ArcadeError, ArcadeStore, Result, digest, remember, replayed};
use crate::arcade_games::{random_id, require_available};
use crate::arcade_rng::{self, ChaCha};
use rusqlite::{OptionalExtension, Transaction, TransactionBehavior, params};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

/// Flag for a puzzle played faster than a person can.
pub const FAST_ACTIONS: &str = "fast-actions";
const FAST_MIN_ACTIONS: usize = 20;
const FAST_MEDIAN_MS: i64 = 400;
/// Flag for a puzzle played at a machine's even pace (L9-13 #3).
pub const STEADY_PACE: &str = "steady-pace";
const STEADY_MIN_GAPS: usize = 6;
const STEADY_SPREAD_MS: i64 = 250;
/// The most saved puzzles a node may hold (L9-12 A7).
pub const MAX_PUZZLES_PER_NODE: i64 = 5000;

/// The fastest a person clears each Mine Sweep level, in milliseconds.
pub fn mines_minimum_ms(level: &str) -> i64 {
    match level {
        "easy" => 5_000,
        "medium" => 20_000,
        _ => 45_000,
    }
}
/// Move times kept per game for the speed flag.
const KEPT_TIMES: usize = 400;

// ---- Tower of Hanoi -------------------------------------------------------------

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Hanoi {
    pub disks: u8,
    /// Bottom first; disk sizes 1 (smallest) to `disks`.
    pub pegs: [Vec<u8>; 3],
    pub moves: u32,
}

impl Hanoi {
    pub fn new(disks: u8) -> Self {
        let disks = disks.clamp(3, 15);
        Hanoi {
            disks,
            pegs: [(1..=disks).rev().collect(), Vec::new(), Vec::new()],
            moves: 0,
        }
    }

    /// Move the top disk of peg `from` to peg `to` (0, 1, 2).
    pub fn play(&mut self, from: usize, to: usize) -> std::result::Result<(), &'static str> {
        if from > 2 || to > 2 {
            return Err("peg");
        }
        if from == to {
            return Err("same-peg");
        }
        let disk = *self.pegs[from].last().ok_or("empty-peg")?;
        if self.pegs[to].last().is_some_and(|top| *top < disk) {
            return Err("bigger-on-smaller");
        }
        self.pegs[from].pop();
        self.pegs[to].push(disk);
        self.moves += 1;
        Ok(())
    }

    pub fn won(&self) -> bool {
        self.pegs[2].len() == usize::from(self.disks)
    }

    /// The fewest moves: `2^disks - 1`.
    pub fn best(&self) -> u64 {
        (1u64 << self.disks) - 1
    }

    /// `disks x 100 x best / moves` once won, else 0.
    pub fn score(&self) -> i64 {
        if !self.won() || self.moves == 0 {
            return 0;
        }
        let value = u64::from(self.disks) * 100 * self.best() / u64::from(self.moves);
        i64::try_from(value).unwrap_or(i64::MAX)
    }

    /// The pegs as text, one line each, bottom disk first.
    pub fn text(&self) -> String {
        let mut lines = Vec::new();
        for (index, peg) in self.pegs.iter().enumerate() {
            let disks = if peg.is_empty() {
                "-".to_string()
            } else {
                peg.iter().map(u8::to_string).collect::<Vec<_>>().join(" ")
            };
            lines.push(format!("Peg {}: {disks}", index + 1));
        }
        lines.join("\n")
    }
}

// ---- Mine Sweep -----------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Level {
    pub name: &'static str,
    pub width: usize,
    pub height: usize,
    pub mines: usize,
}

pub const LEVELS: [Level; 3] = [
    Level {
        name: "easy",
        width: 9,
        height: 9,
        mines: 10,
    },
    Level {
        name: "medium",
        width: 16,
        height: 16,
        mines: 40,
    },
    Level {
        name: "hard",
        width: 30,
        height: 16,
        mines: 99,
    },
];

pub fn level(name: &str) -> Option<Level> {
    LEVELS.iter().copied().find(|level| level.name == name)
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Mines {
    pub level: String,
    pub width: usize,
    pub height: usize,
    pub mines: usize,
    /// 64 hex characters; shown only once the game is over.
    pub seed: String,
    /// Mine cells, empty until the first cell is opened.
    pub layout: Vec<usize>,
    pub open: Vec<bool>,
    pub flagged: Vec<bool>,
    /// `playing`, `won` or `lost`.
    pub state: String,
    pub actions: u32,
    pub exploded: Option<usize>,
}

impl Mines {
    pub fn new(level: Level, seed: [u8; 32]) -> Self {
        let cells = level.width * level.height;
        Mines {
            level: level.name.to_string(),
            width: level.width,
            height: level.height,
            mines: level.mines,
            seed: arcade_rng::hex(&seed),
            layout: Vec::new(),
            open: vec![false; cells],
            flagged: vec![false; cells],
            state: "playing".into(),
            actions: 0,
            exploded: None,
        }
    }

    fn neighbours(&self, cell: usize) -> Vec<usize> {
        let (x, y) = (cell % self.width, cell / self.width);
        let mut around = Vec::with_capacity(8);
        for dy in -1i64..=1 {
            for dx in -1i64..=1 {
                if dx == 0 && dy == 0 {
                    continue;
                }
                let nx = x as i64 + dx;
                let ny = y as i64 + dy;
                if nx >= 0 && ny >= 0 && (nx as usize) < self.width && (ny as usize) < self.height {
                    around.push(ny as usize * self.width + nx as usize);
                }
            }
        }
        around
    }

    fn is_mine(&self, cell: usize) -> bool {
        self.layout.contains(&cell)
    }

    fn count(&self, cell: usize) -> usize {
        self.neighbours(cell)
            .into_iter()
            .filter(|near| self.is_mine(*near))
            .count()
    }

    /// Place the mines from the seed, never on `first` or next to it.
    fn place(&mut self, first: usize) {
        let seed = arcade_rng::unhex32(&self.seed).unwrap_or([0; 32]);
        let mut rng = ChaCha::from_seed(&seed);
        let mut safe = self.neighbours(first);
        safe.push(first);
        let mut cells: Vec<usize> = (0..self.width * self.height)
            .filter(|cell| !safe.contains(cell))
            .collect();
        // Partial Fisher-Yates: the first `mines` cells of a shuffle.
        for i in 0..self.mines.min(cells.len()) {
            let span = u32::try_from(cells.len() - i).unwrap_or(u32::MAX);
            let j = i + rng.below(span) as usize;
            cells.swap(i, j);
        }
        cells.truncate(self.mines);
        cells.sort_unstable();
        self.layout = cells;
    }

    /// Open a cell. A 0 opens its neighbours; a mine loses; the last safe cell wins.
    pub fn open_cell(&mut self, cell: usize) -> std::result::Result<(), &'static str> {
        if self.state != "playing" {
            return Err("game-over");
        }
        if cell >= self.open.len() {
            return Err("cell");
        }
        if self.flagged[cell] {
            return Err("flagged");
        }
        if self.open[cell] {
            return Err("already-open");
        }
        if self.layout.is_empty() {
            self.place(cell);
        }
        self.actions += 1;
        if self.is_mine(cell) {
            self.state = "lost".into();
            self.exploded = Some(cell);
            return Ok(());
        }
        let mut stack = vec![cell];
        while let Some(next) = stack.pop() {
            if self.open[next] || self.flagged[next] {
                continue;
            }
            self.open[next] = true;
            if self.count(next) == 0 {
                stack.extend(
                    self.neighbours(next)
                        .into_iter()
                        .filter(|near| !self.open[*near]),
                );
            }
        }
        let opened = self.open.iter().filter(|open| **open).count();
        if opened == self.width * self.height - self.mines {
            self.state = "won".into();
        }
        Ok(())
    }

    /// Put or take a flag on a closed cell.
    pub fn flag(&mut self, cell: usize) -> std::result::Result<(), &'static str> {
        if self.state != "playing" {
            return Err("game-over");
        }
        if cell >= self.open.len() {
            return Err("cell");
        }
        if self.open[cell] {
            return Err("already-open");
        }
        self.flagged[cell] = !self.flagged[cell];
        self.actions += 1;
        Ok(())
    }

    /// The column name of x: A..Z, then AA, AB, ...
    pub fn column(x: usize) -> String {
        if x < 26 {
            ((b'A' + x as u8) as char).to_string()
        } else {
            format!("A{}", (b'A' + (x - 26) as u8) as char)
        }
    }

    /// `B4` (column letters, row number from 1) to a cell index.
    pub fn parse_cell(&self, text: &str) -> Option<usize> {
        let text = text.trim().to_ascii_uppercase();
        let split = text.find(|c: char| c.is_ascii_digit())?;
        let (letters, digits) = text.split_at(split);
        let x = match letters.len() {
            1 => usize::from(letters.as_bytes()[0].checked_sub(b'A')?),
            2 if letters.as_bytes()[0] == b'A' => {
                26 + usize::from(letters.as_bytes()[1].checked_sub(b'A')?)
            }
            _ => return None,
        };
        if digits.starts_with('0') || !digits.bytes().all(|byte| byte.is_ascii_digit()) {
            return None;
        }
        let y: usize = digits.parse().ok()?;
        if x >= self.width || y == 0 || y > self.height {
            return None;
        }
        Some((y - 1) * self.width + x)
    }

    /// The board as text: `#` closed, `F` flag, `.` empty, a number, and, once
    /// over, `*` mines and `X` the one that went off.
    pub fn text(&self) -> String {
        let over = self.state != "playing";
        let mut lines = Vec::with_capacity(self.height + 1);
        let header: Vec<String> = (0..self.width).map(Self::column).collect();
        lines.push(format!("   {}", header.join(" ")));
        for y in 0..self.height {
            let mut row = Vec::with_capacity(self.width);
            for x in 0..self.width {
                let cell = y * self.width + x;
                let mark = if over && self.exploded == Some(cell) {
                    "X".to_string()
                } else if over && self.is_mine(cell) {
                    "*".to_string()
                } else if self.open[cell] {
                    match self.count(cell) {
                        0 => ".".to_string(),
                        n => n.to_string(),
                    }
                } else if self.flagged[cell] {
                    "F".to_string()
                } else {
                    "#".to_string()
                };
                // Two-letter columns are two wide.
                row.push(if x >= 26 { format!("{mark} ") } else { mark });
            }
            lines.push(format!("{:>2} {}", y + 1, row.join(" ")));
        }
        lines.join("\n")
    }

    pub fn score(&self, seconds: i64) -> i64 {
        if self.state != "won" {
            return 0;
        }
        (self.mines as i64 * 100 - seconds.max(0)).max(1)
    }
}

// ---- the store --------------------------------------------------------------------

/// A saved puzzle: the game's own state and the move times (for the speed flag).
#[derive(Serialize, Deserialize)]
struct Saved<T> {
    game: T,
    times: Vec<i64>,
}

/// `fast-actions` for a puzzle won at `now` that started at `started`, with the
/// times of its counted moves, and the least time a person needs (0 = none).
pub fn speed_flag(times: &[i64], started: i64, now: i64, minimum_ms: i64) -> Vec<String> {
    let elapsed = now - started;
    let average = !times.is_empty() && elapsed < FAST_MEDIAN_MS * times.len() as i64;
    let median = times.len() > FAST_MIN_ACTIONS && {
        let mut gaps: Vec<i64> = times.windows(2).map(|pair| pair[1] - pair[0]).collect();
        gaps.sort_unstable();
        gaps[(gaps.len() - 1) / 2] < FAST_MEDIAN_MS
    };
    let mut flags = Vec::new();
    if average || median || elapsed < minimum_ms {
        flags.push(FAST_ACTIONS.to_string());
    }
    if steady_pace(times) {
        flags.push(STEADY_PACE.to_string());
    }
    flags
}

/// L9-13 #3: at least 6 gaps between counted moves, and all but the fastest
/// and slowest tenth within 250 ms of each other. A script sending a move
/// every 2.0 s (chat's limit) does this; a person typing moves does not.
pub fn steady_pace(times: &[i64]) -> bool {
    let mut gaps: Vec<i64> = times.windows(2).map(|pair| pair[1] - pair[0]).collect();
    if gaps.len() < STEADY_MIN_GAPS {
        return false;
    }
    gaps.sort_unstable();
    let trim = gaps.len() / 10;
    gaps[gaps.len() - 1 - trim] - gaps[trim] < STEADY_SPREAD_MS
}

/// A saved puzzle from an earlier week can't be finished (L9-12 A1).
fn current_week(settings: &crate::arcade::Settings, started: i64, now: i64) -> Result<()> {
    use crate::arcade_boards::week_of;
    if week_of(settings, started) < week_of(settings, now) {
        return Err(ArcadeError::Refused("puzzle-expired"));
    }
    Ok(())
}

/// A new puzzle for a player with none is refused once the node holds the cap (L9-12 A7).
fn room_for(tx: &Transaction<'_>, game: &str, steam: &str, node: &str) -> Result<()> {
    let mine: bool = tx.query_row(
        "SELECT EXISTS (SELECT 1 FROM arcade_puzzles WHERE game = ?1 AND steam = ?2)",
        params![game, steam],
        |row| row.get(0),
    )?;
    let held: i64 = tx.query_row(
        "SELECT count(*) FROM arcade_puzzles WHERE node = ?1",
        [node],
        |row| row.get(0),
    )?;
    if !mine && held >= MAX_PUZZLES_PER_NODE {
        return Err(ArcadeError::Refused("too-many-puzzles"));
    }
    Ok(())
}
fn load<T: for<'de> Deserialize<'de>>(
    tx: &Transaction<'_>,
    game: &str,
    steam: &str,
) -> Result<Option<(String, i64, Saved<T>)>> {
    let row: Option<(String, i64, String)> = tx
        .query_row(
            "SELECT run, started_unix_ms, data FROM arcade_puzzles WHERE game = ?1 AND steam = ?2",
            params![game, steam],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .optional()?;
    match row {
        None => Ok(None),
        Some((run, started, data)) => {
            let saved = serde_json::from_str(&data)
                .map_err(|_| ArcadeError::Corrupt(format!("{game} puzzle")))?;
            Ok(Some((run, started, saved)))
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn save<T: Serialize>(
    tx: &Transaction<'_>,
    game: &str,
    steam: &str,
    run: &str,
    node: &str,
    started: i64,
    saved: &Saved<T>,
    now: i64,
) -> Result<()> {
    let data =
        serde_json::to_string(saved).map_err(|error| ArcadeError::Corrupt(error.to_string()))?;
    tx.execute(
        "INSERT INTO arcade_puzzles (game, steam, run, node, data, started_unix_ms, updated_unix_ms) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)
         ON CONFLICT (game, steam) DO UPDATE SET run = excluded.run, node = excluded.node, data = excluded.data,
           started_unix_ms = excluded.started_unix_ms, updated_unix_ms = excluded.updated_unix_ms",
        params![game, steam, run, node, data, started, now],
    )?;
    Ok(())
}

/// A finished puzzle becomes a run (verified on a win, `lost` otherwise), so
/// the weekly boards rank it with the replayed games.
#[allow(clippy::too_many_arguments)]
fn finish(
    tx: &Transaction<'_>,
    game: &str,
    steam: &str,
    run: &str,
    node: &str,
    seed: &str,
    started: i64,
    won: bool,
    score: i64,
    actions: i64,
    times: &[i64],
    minimum_ms: i64,
    now: i64,
) -> Result<Vec<String>> {
    tx.execute(
        "INSERT INTO arcade_runs (run, game, steam, node, seed, issued_unix_ms, state, score, ticks, reason, finished_unix_ms)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)",
        params![
            run,
            game,
            steam,
            node,
            seed,
            started,
            if won { "verified" } else { "lost" },
            score,
            actions,
            if won { "" } else { "lost" },
            now
        ],
    )?;
    tx.execute(
        "DELETE FROM arcade_puzzles WHERE game = ?1 AND steam = ?2",
        params![game, steam],
    )?;
    let flags = if won {
        speed_flag(times, started, now, minimum_ms)
    } else {
        Vec::new()
    };
    if !flags.is_empty() {
        crate::arcade_boards::flag_run(tx, run, game, steam, score, &flags, now)?;
    }
    Ok(flags)
}

fn best(tx: &Transaction<'_>, game: &str, steam: &str) -> Result<Option<i64>> {
    Ok(tx.query_row(
        "SELECT max(score) FROM arcade_runs WHERE game = ?1 AND steam = ?2 AND state = 'verified'",
        params![game, steam],
        |row| row.get(0),
    )?)
}

fn push_time(times: &mut Vec<i64>, now: i64) {
    times.push(now);
    if times.len() > KEPT_TIMES {
        times.remove(0);
    }
}

fn hanoi_json(run: &str, game: &Hanoi, state: &str, extra: Value) -> Value {
    let mut value = json!({
        "schema": crate::arcade::SCHEMA,
        "game": "hanoi",
        "run": run,
        "state": state,
        "disks": game.disks,
        "pegs": game.pegs,
        "moves": game.moves,
        "bestMoves": game.best(),
        "text": game.text(),
        "replay": false,
    });
    if let (Value::Object(map), Value::Object(more)) = (&mut value, extra) {
        map.extend(more);
    }
    value
}

fn mines_json(run: &str, game: &Mines, commit: &str, extra: Value) -> Value {
    let over = game.state != "playing";
    let mut value = json!({
        "schema": crate::arcade::SCHEMA,
        "game": "mines",
        "run": run,
        "state": game.state,
        "level": game.level,
        "width": game.width,
        "height": game.height,
        "mines": game.mines,
        "flagged": game.flagged.iter().filter(|flag| **flag).count(),
        "actions": game.actions,
        "commit": commit,
        "seed": if over { Some(game.seed.clone()) } else { None },
        "text": game.text(),
        "replay": false,
    });
    if let (Value::Object(map), Value::Object(more)) = (&mut value, extra) {
        map.extend(more);
    }
    value
}

fn commit_of(seed: &str) -> String {
    arcade_rng::unhex32(seed)
        .map(|bytes| arcade_rng::commit(&bytes))
        .unwrap_or_default()
}

impl ArcadeStore {
    /// Tower of Hanoi: `new` (a fresh game with the owner's disk count, the
    /// old one dropped) or `move` from one peg to another (1 to 3).
    #[allow(clippy::too_many_arguments)]
    pub fn hanoi(
        &mut self,
        node: &str,
        steam: &str,
        action: &str,
        from: i64,
        to: i64,
        request_id: &str,
        now: i64,
    ) -> Result<Value> {
        let body = digest(&[
            "hanoi",
            node,
            steam,
            action,
            &from.to_string(),
            &to.to_string(),
        ]);
        let tx = self
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        if let Some(response) = replayed(&tx, request_id, "hanoi", &body)? {
            return Ok(response);
        }
        let (settings, _) = require_available(&tx, "hanoi", node)?;
        let response = match action {
            "new" => {
                room_for(&tx, "hanoi", steam, node)?;
                let run = format!("ha-{}", random_id()?);
                let game = Hanoi::new(u8::try_from(settings.hanoi_disks).unwrap_or(7));
                save(
                    &tx,
                    "hanoi",
                    steam,
                    &run,
                    node,
                    now,
                    &Saved {
                        game: game.clone(),
                        times: Vec::new(),
                    },
                    now,
                )?;
                hanoi_json(&run, &game, "playing", json!({}))
            }
            "move" => {
                let (run, started, mut saved) =
                    load::<Hanoi>(&tx, "hanoi", steam)?.ok_or(ArcadeError::Refused("no-puzzle"))?;
                current_week(&settings, started, now)?;
                let from = usize::try_from(from - 1).map_err(|_| ArcadeError::Invalid("peg"))?;
                let to = usize::try_from(to - 1).map_err(|_| ArcadeError::Invalid("peg"))?;
                saved.game.play(from, to).map_err(ArcadeError::Refused)?;
                push_time(&mut saved.times, now);
                if saved.game.won() {
                    let score = saved.game.score();
                    let flags = finish(
                        &tx,
                        "hanoi",
                        steam,
                        &run,
                        node,
                        "",
                        started,
                        true,
                        score,
                        i64::from(saved.game.moves),
                        &saved.times,
                        0,
                        now,
                    )?;
                    let best = best(&tx, "hanoi", steam)?;
                    hanoi_json(
                        &run,
                        &saved.game,
                        "won",
                        json!({"score": score, "best": best, "flags": flags, "counted": flags.is_empty(), "seconds": (now - started) / 1000}),
                    )
                } else {
                    save(&tx, "hanoi", steam, &run, node, started, &saved, now)?;
                    hanoi_json(&run, &saved.game, "playing", json!({}))
                }
            }
            _ => return Err(ArcadeError::Invalid("action")),
        };
        remember(&tx, request_id, "hanoi", &body, &response, now)?;
        tx.commit()?;
        Ok(response)
    }

    /// The player's Tower of Hanoi game, if one is going.
    pub fn hanoi_current(&self, steam: &str) -> Result<Option<Value>> {
        let row: Option<(String, String)> = self
            .connection
            .query_row(
                "SELECT run, data FROM arcade_puzzles WHERE game = 'hanoi' AND steam = ?1",
                [steam],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()?;
        let Some((run, data)) = row else {
            return Ok(None);
        };
        let saved: Saved<Hanoi> =
            serde_json::from_str(&data).map_err(|_| ArcadeError::Corrupt("hanoi puzzle".into()))?;
        Ok(Some(hanoi_json(&run, &saved.game, "playing", json!({}))))
    }

    /// Mine Sweep: `new` (level easy, medium or hard; the old game dropped),
    /// `open` or `flag` a cell such as `B4`.
    #[allow(clippy::too_many_arguments)]
    pub fn mines(
        &mut self,
        node: &str,
        steam: &str,
        action: &str,
        level_name: &str,
        cell: &str,
        request_id: &str,
        now: i64,
    ) -> Result<Value> {
        let body = digest(&["mines", node, steam, action, level_name, cell]);
        let tx = self
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        if let Some(response) = replayed(&tx, request_id, "mines", &body)? {
            return Ok(response);
        }
        let (settings, _) = require_available(&tx, "mines", node)?;
        let response = match action {
            "new" => {
                let level = level(level_name).ok_or(ArcadeError::Invalid("level"))?;
                room_for(&tx, "mines", steam, node)?;
                let seed = arcade_rng::fresh_secret()
                    .map_err(|error| ArcadeError::Corrupt(error.to_string()))?;
                let run = format!("ms-{}", random_id()?);
                let game = Mines::new(level, seed);
                let commit = commit_of(&game.seed);
                save(
                    &tx,
                    "mines",
                    steam,
                    &run,
                    node,
                    now,
                    &Saved {
                        game: game.clone(),
                        times: Vec::new(),
                    },
                    now,
                )?;
                mines_json(&run, &game, &commit, json!({}))
            }
            "open" | "flag" => {
                let (run, started, mut saved) =
                    load::<Mines>(&tx, "mines", steam)?.ok_or(ArcadeError::Refused("no-puzzle"))?;
                current_week(&settings, started, now)?;
                let index = saved
                    .game
                    .parse_cell(cell)
                    .ok_or(ArcadeError::Invalid("cell"))?;
                if action == "open" {
                    saved.game.open_cell(index).map_err(ArcadeError::Refused)?;
                    // L9-12 A5: only opens are timed (flag toggles could pad the median).
                    push_time(&mut saved.times, now);
                } else {
                    saved.game.flag(index).map_err(ArcadeError::Refused)?;
                }
                let commit = commit_of(&saved.game.seed);
                if saved.game.state == "playing" {
                    save(&tx, "mines", steam, &run, node, started, &saved, now)?;
                    mines_json(&run, &saved.game, &commit, json!({}))
                } else {
                    let won = saved.game.state == "won";
                    let seconds = (now - started) / 1000;
                    let score = saved.game.score(seconds);
                    let seed = saved.game.seed.clone();
                    let flags = finish(
                        &tx,
                        "mines",
                        steam,
                        &run,
                        node,
                        &seed,
                        started,
                        won,
                        score,
                        i64::from(saved.game.actions),
                        &saved.times,
                        mines_minimum_ms(&saved.game.level),
                        now,
                    )?;
                    let best = best(&tx, "mines", steam)?;
                    mines_json(
                        &run,
                        &saved.game,
                        &commit,
                        json!({"score": score, "best": best, "seconds": seconds, "flags": flags, "counted": won && flags.is_empty()}),
                    )
                }
            }
            _ => return Err(ArcadeError::Invalid("action")),
        };
        remember(&tx, request_id, "mines", &body, &response, now)?;
        tx.commit()?;
        Ok(response)
    }

    /// The player's Mine Sweep game, if one is going.
    pub fn mines_current(&self, steam: &str) -> Result<Option<Value>> {
        let row: Option<(String, String)> = self
            .connection
            .query_row(
                "SELECT run, data FROM arcade_puzzles WHERE game = 'mines' AND steam = ?1",
                [steam],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()?;
        let Some((run, data)) = row else {
            return Ok(None);
        };
        let saved: Saved<Mines> =
            serde_json::from_str(&data).map_err(|_| ArcadeError::Corrupt("mines puzzle".into()))?;
        let commit = commit_of(&saved.game.seed);
        Ok(Some(mines_json(&run, &saved.game, &commit, json!({}))))
    }
}
