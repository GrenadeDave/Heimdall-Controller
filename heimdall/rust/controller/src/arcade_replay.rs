//! L8 A3, L9-12 A3: what the Controller re-derives about a replayed run
//! instead of trusting the node's numbers.
//!
//! - **Tower Drop**: the whole run. The node sends the input log (at most 1 KB)
//!   with its verdict, and the Controller replays it from the run's seed with
//!   this port of `TowerDropSim.cs`. The score, the end tick and the flags are
//!   the Controller's own; a node verdict that differs is refused.
//! - **Uranium Rush** and **Snake** (L9-13 #2): the whole run too, from their
//!   logs (at most 32 KB), with ports of `UraniumRushSim.cs` and `SnakeSim.cs`
//!   and of their flags (`perfect-play` against the instant chase bot;
//!   `every-tick` and `fast-reactions`). A run a node reports without a log is
//!   flagged `not-replayed`, so it counts only once the owner has looked at it.
//! - **Bounds** stay as a first check: a Uranium Rush score above every
//!   uranium and battery the seed spawns, or a snake score above one food a
//!   step, is refused before any replay.
//!
//! The ports must match the C# bit for bit; `tests/arcade_replay.rs` checks
//! them against vectors written by the C# suite.

/// splitmix64 with an unbiased bounded draw: `SnakeRng` in `SnakeSim.cs`.
#[derive(Clone, Debug)]
pub struct SnakeRng {
    state: u64,
}

impl SnakeRng {
    pub fn new(seed: u64) -> Self {
        SnakeRng {
            state: if seed == 0 {
                0x9E37_79B9_7F4A_7C15
            } else {
                seed
            },
        }
    }

    /// 64 hex characters; the first 8 bytes, little-endian, become the state.
    pub fn from_hex(seed: &str) -> Option<Self> {
        if seed.len() != 64 || !seed.bytes().all(|byte| byte.is_ascii_hexdigit()) {
            return None;
        }
        let mut state = 0u64;
        for i in 0..8 {
            let byte = u64::from_str_radix(&seed[2 * i..2 * i + 2], 16).ok()?;
            state |= byte << (8 * i);
        }
        Some(Self::new(state))
    }

    pub fn next_u64(&mut self) -> u64 {
        self.state = self.state.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.state;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    pub fn below(&mut self, bound: u32) -> u32 {
        let bound = u64::from(bound.max(1));
        let threshold = 0u64.wrapping_sub(bound) % bound;
        loop {
            let value = self.next_u64();
            if value >= threshold {
                return (value % bound) as u32;
            }
        }
    }
}

// ---- Tower Drop -----------------------------------------------------------------

pub const TOWER_WIDTH: i32 = 7;
pub const TOWER_HEIGHT: i32 = 15;
pub const TOWER_MAX_TICKS: i64 = 36_000;
const TOWER_TIMED_FROM_ROW: i32 = 2;
const TOWER_PERFECT_ROW: i32 = 12;
const TOWER_MIN_TIMED_DROPS: usize = 8;
const TOWER_FAST_PHASE: i64 = 1;

/// The Controller's replay of a run.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Replay {
    pub score: i64,
    pub ticks: i64,
    pub won: bool,
    pub flags: Vec<String>,
}

/// The name Tower Drop's replay had in A3.
pub type TowerReplay = Replay;

struct Tower {
    rng: SnakeRng,
    landed: [bool; (TOWER_WIDTH * TOWER_HEIGHT) as usize],
    /// (ticks after the move, the row's move interval) per timed drop.
    phases: Vec<(i64, i64)>,
    row: i32,
    x: i32,
    width: i32,
    direction: i32,
    speed: i32,
    counter: i32,
    tick: i64,
    last_move: i64,
    row_start: i64,
    pending: bool,
    dead: bool,
    won: bool,
    end_tick: i64,
}

impl Tower {
    fn new(mut rng: SnakeRng) -> Self {
        let x = rng.below((TOWER_WIDTH - 3 + 1) as u32) as i32;
        let direction = if rng.below(2) == 0 { 1 } else { -1 };
        let counter = rng.below(16) as i32;
        Tower {
            rng,
            landed: [false; (TOWER_WIDTH * TOWER_HEIGHT) as usize],
            phases: Vec::new(),
            row: 0,
            x,
            width: 3,
            direction,
            speed: 16,
            counter,
            tick: 0,
            last_move: 0,
            row_start: 0,
            pending: false,
            dead: false,
            won: false,
            end_tick: -1,
        }
    }

    fn ended(&self) -> bool {
        self.dead || self.won
    }

    fn drop_now(&mut self) -> bool {
        if self.ended() || self.pending {
            return false;
        }
        self.pending = true;
        true
    }

    fn tick(&mut self) {
        if self.ended() {
            return;
        }
        self.tick += 1;
        self.counter += 1;
        if self.counter >= self.speed {
            self.counter = 0;
            self.last_move = self.tick;
            self.x += self.direction;
            if self.x + self.width > TOWER_WIDTH || self.x < 0 {
                self.direction = -self.direction;
                self.x += self.direction * 2;
            }
        }
        if self.pending {
            self.pending = false;
            self.resolve();
        }
        if !self.ended() && self.tick >= TOWER_MAX_TICKS {
            self.end(false);
        }
    }

    fn resolve(&mut self) {
        let mut count = 0;
        for i in 0..self.width {
            let cx = self.x + i;
            if self.row == 0 || self.landed[((self.row - 1) * TOWER_WIDTH + cx) as usize] {
                self.landed[(self.row * TOWER_WIDTH + cx) as usize] = true;
                count += 1;
            }
        }
        if count == 0 {
            self.end(false);
            return;
        }
        if count == self.width && self.row >= TOWER_TIMED_FROM_ROW {
            self.phases.push((
                self.tick - self.last_move.max(self.row_start),
                i64::from(self.speed),
            ));
        }
        self.width = count;
        self.row += 1;
        if self.row == 5 && self.width > 2 {
            self.width = 2;
        }
        if self.row == 10 && self.width > 1 {
            self.width = 1;
        }
        self.speed = (16 - self.row * 4 / 5).max(4);
        if self.row >= TOWER_HEIGHT {
            self.end(true);
            return;
        }
        self.x = self.rng.below((TOWER_WIDTH - self.width + 1) as u32) as i32;
        self.direction = if self.rng.below(2) == 0 { 1 } else { -1 };
        self.counter = self.rng.below(self.speed as u32) as i32;
        self.row_start = self.tick;
    }

    fn end(&mut self, won: bool) {
        if won {
            self.won = true;
        } else {
            self.dead = true;
        }
        self.end_tick = self.tick;
    }

    fn score(&self) -> i64 {
        let mut score = i64::from(self.row) * 10;
        if self.row >= 6 {
            score += 50;
        }
        if self.won {
            score += 1000;
        }
        score
    }
}

/// `"<end>;<t>,<t>,..."`: strictly increasing ticks below the end, at most 64.
fn tower_log(text: &str) -> Option<(i64, Vec<i64>)> {
    if text.is_empty() || text.len() > 1024 {
        return None;
    }
    let number = |part: &str| -> Option<i64> {
        if part.is_empty()
            || part.len() > 9
            || !part.bytes().all(|byte| byte.is_ascii_digit())
            || (part.len() > 1 && part.starts_with('0'))
        {
            return None;
        }
        part.parse().ok()
    };
    let (end, rest) = text.split_once(';')?;
    let end = number(end)?;
    let mut ticks: Vec<i64> = Vec::new();
    if !rest.is_empty() {
        for part in rest.split(',') {
            let tick = number(part)?;
            if ticks.last().is_some_and(|last| tick <= *last) || tick >= end || ticks.len() >= 64 {
                return None;
            }
            ticks.push(tick);
        }
    }
    Some((end, ticks))
}

/// Replay a Tower Drop log from its seed (`TowerDropVerifier` without the
/// clock check, which the Controller makes against its own clock). `Err`
/// is the refusal code.
pub fn tower_replay(seed: &str, log: &str) -> Result<Replay, &'static str> {
    let rng = SnakeRng::from_hex(seed).ok_or("bad-seed")?;
    let (end, ticks) = tower_log(log).ok_or("bad-log")?;
    if end > TOWER_MAX_TICKS {
        return Err("too-long");
    }
    let mut tower = Tower::new(rng);
    let mut next = 0;
    let mut inputs = Vec::new();
    for t in 0..end {
        if tower.ended() {
            return Err("not-ended");
        }
        if next < ticks.len() && ticks[next] == t {
            if !tower.drop_now() {
                return Err("illegal-input");
            }
            inputs.push(t);
            next += 1;
        }
        tower.tick();
    }
    if !tower.ended() || tower.end_tick != end {
        return Err("not-ended");
    }
    let mut flags = Vec::new();
    if tower.row >= TOWER_PERFECT_ROW {
        flags.push("perfect-play".to_string());
    }
    if timed_like_a_bot(&tower.phases) {
        flags.push("fast-reactions".to_string());
    }
    if every_tick(&inputs) {
        flags.push("every-tick".to_string());
    }
    Ok(Replay {
        score: tower.score(),
        ticks: tower.end_tick,
        won: tower.won,
        flags,
    })
}

/// `TowerDropVerifier.TimedLikeABot` (L9-13 #1): at least 8 timed drops, and a
/// median at most 1 tick after the move, or 3 in 4 in the first quarter of the
/// rest, or 3 in 4 at the very same tick after the move (a fixed wait).
pub fn timed_like_a_bot(phases: &[(i64, i64)]) -> bool {
    let n = phases.len();
    if n < TOWER_MIN_TIMED_DROPS {
        return false;
    }
    let mut sorted: Vec<i64> = phases.iter().map(|(phase, _)| *phase).collect();
    sorted.sort_unstable();
    if sorted[(n - 1) / 2] <= TOWER_FAST_PHASE {
        return true;
    }
    let early = phases
        .iter()
        .filter(|(phase, speed)| 4 * phase < *speed)
        .count();
    if early * 4 >= n * 3 {
        return true;
    }
    // The most drops at one and the same tick after the move.
    let mut same = 1;
    let mut run = 1;
    for pair in sorted.windows(2) {
        run = if pair[0] == pair[1] { run + 1 } else { 1 };
        same = same.max(run);
    }
    same * 4 >= n * 3
}

/// `ReplayFlags.InputsOnEveryTick`: inputs on 95 % of some 18,000-tick window.
fn every_tick(ticks: &[i64]) -> bool {
    let mut distinct: Vec<i64> = ticks.to_vec();
    distinct.dedup();
    let needed = 18_000 * 95 / 100;
    let mut first = 0;
    for last in 0..distinct.len() {
        while distinct[last] - distinct[first] >= 18_000 {
            first += 1;
        }
        if last - first + 1 >= needed {
            return true;
        }
    }
    false
}

// ---- logs shared by Snake and Uranium Rush ----------------------------------------

/// The longest Snake or Uranium Rush log (`SnakeLog.MaxTextLength`).
pub const LONG_LOG_BYTES: usize = 32 * 1024;

/// `LogText.ReadNumber`: decimal, no sign, no leading zero, at most 9 digits.
fn read_number(bytes: &[u8], pos: &mut usize) -> Option<i64> {
    let begin = *pos;
    let mut value = 0i64;
    while *pos < bytes.len() && bytes[*pos].is_ascii_digit() {
        if *pos - begin >= 9 {
            return None;
        }
        value = value * 10 + i64::from(bytes[*pos] - b'0');
        *pos += 1;
    }
    let digits = *pos - begin;
    if digits == 0 || (digits > 1 && bytes[begin] == b'0') {
        return None;
    }
    Some(value)
}

/// `<end>;` and the position after it.
fn read_end(text: &str) -> Option<(i64, usize)> {
    if text.is_empty() || text.len() > LONG_LOG_BYTES {
        return None;
    }
    let bytes = text.as_bytes();
    let mut pos = 0;
    let end = read_number(bytes, &mut pos)?;
    if bytes.get(pos) != Some(&b';') {
        return None;
    }
    Some((end, pos + 1))
}

// ---- Uranium Rush -----------------------------------------------------------------

pub const RUSH_SHIFT_TICKS: i64 = 3600;
const RUSH_FIELD: i32 = 512;
const RUSH_SCALE: i32 = 16;
const RUSH_MAX_SPEED: i32 = 24;
const RUSH_BASE_WIDTH: i32 = 90;
const RUSH_WIDE_WIDTH: i32 = 162;
const RUSH_POWER_TICKS: i32 = 400;
const RUSH_MAX_ENTRIES: usize = 3200;
const RUSH_PERFECT_MIN_REFERENCE: i64 = 30;
const RUSH_PERFECT_PERCENT: i64 = 90;

#[derive(Clone, Copy, PartialEq, Eq)]
enum RushKind {
    Uranium,
    Stone,
    Battery,
}

struct RushItem {
    kind: RushKind,
    x16: i32,
    y16: i32,
    speed16: i32,
}

/// A port of `UraniumRushSim`.
struct Rush {
    rng: SnakeRng,
    items: Vec<RushItem>,
    tick: i64,
    velocity: i32,
    collector16: i32,
    width: i32,
    power: i32,
    score: i64,
    ended: bool,
    end_tick: i64,
    uranium_spawned: i64,
    batteries_spawned: i64,
    uranium_caught: i64,
}

impl Rush {
    fn new(rng: SnakeRng) -> Self {
        Rush {
            rng,
            items: Vec::new(),
            tick: 0,
            velocity: 0,
            collector16: RUSH_FIELD / 2 * RUSH_SCALE,
            width: RUSH_BASE_WIDTH,
            power: 0,
            score: 0,
            ended: false,
            end_tick: -1,
            uranium_spawned: 0,
            batteries_spawned: 0,
            uranium_caught: 0,
        }
    }

    fn set_velocity(&mut self, speed: i32) -> bool {
        if self.ended || !(-RUSH_MAX_SPEED..=RUSH_MAX_SPEED).contains(&speed) {
            return false;
        }
        self.velocity = speed;
        true
    }

    fn tick(&mut self) {
        if self.ended {
            return;
        }
        self.tick += 1;
        if self.tick >= RUSH_SHIFT_TICKS {
            self.ended = true;
            self.end_tick = self.tick;
            return;
        }
        self.collector16 += self.velocity * RUSH_SCALE;
        let half16 = self.width * RUSH_SCALE / 2;
        self.collector16 = self
            .collector16
            .max(half16)
            .min(RUSH_FIELD * RUSH_SCALE - half16);
        if self.power > 0 {
            self.power -= 1;
            self.width = RUSH_WIDE_WIDTH;
        } else {
            self.width = RUSH_BASE_WIDTH;
        }
        let chance = 25_000 + self.tick * 40_000 / RUSH_SHIFT_TICKS;
        if i64::from(self.rng.below(1_000_000)) < chance {
            let roll = self.rng.below(100);
            let kind = if roll < 35 {
                RushKind::Stone
            } else if roll > 94 {
                RushKind::Battery
            } else {
                RushKind::Uranium
            };
            let x16 = (30 + self.rng.below((RUSH_FIELD - 60) as u32) as i32) * RUSH_SCALE;
            self.items.push(RushItem {
                kind,
                x16,
                y16: -30 * RUSH_SCALE,
                speed16: 56 + (self.tick * 48 / RUSH_SHIFT_TICKS) as i32,
            });
            match kind {
                RushKind::Uranium => self.uranium_spawned += 1,
                RushKind::Battery => self.batteries_spawned += 1,
                RushKind::Stone => {}
            }
        }
        let mut i = self.items.len();
        while i > 0 {
            i -= 1;
            let item = &mut self.items[i];
            item.y16 += item.speed16;
            if item.y16 > (RUSH_FIELD - 55) * RUSH_SCALE
                && item.y16 < (RUSH_FIELD - 25) * RUSH_SCALE
            {
                let dx = (item.x16 - self.collector16).abs();
                if 2 * dx < (self.width + 30) * RUSH_SCALE {
                    let kind = item.kind;
                    self.items.remove(i);
                    self.catch(kind);
                    continue;
                }
            }
            if self.items[i].y16 > (RUSH_FIELD + 20) * RUSH_SCALE {
                self.items.remove(i);
            }
        }
    }

    fn catch(&mut self, kind: RushKind) {
        match kind {
            RushKind::Uranium => {
                self.score += 1;
                self.uranium_caught += 1;
            }
            RushKind::Stone => self.score = (self.score - 2).max(0),
            RushKind::Battery => {
                self.power = RUSH_POWER_TICKS;
                self.score += 2;
            }
        }
    }

    /// `UraniumRushVerifier.ChaseSpeed`: toward the lowest uranium or battery
    /// still above the catch zone's floor.
    fn chase_speed(&self) -> i32 {
        let floor = (RUSH_FIELD - 25) * RUSH_SCALE;
        let mut target: Option<&RushItem> = None;
        for item in &self.items {
            if item.kind == RushKind::Stone || item.y16 >= floor {
                continue;
            }
            if target.is_none_or(|known| item.y16 > known.y16) {
                target = Some(item);
            }
        }
        match target {
            None => 0,
            Some(item) => {
                ((item.x16 - self.collector16) / RUSH_SCALE).clamp(-RUSH_MAX_SPEED, RUSH_MAX_SPEED)
            }
        }
    }
}

/// The most a shift on this seed can score: every uranium (1) and battery (2)
/// it spawns. `None` for a bad seed.
pub fn rush_max_score(seed: &str) -> Option<i64> {
    let mut rush = Rush::new(SnakeRng::from_hex(seed)?);
    while !rush.ended {
        rush.tick();
    }
    Some(rush.uranium_spawned + 2 * rush.batteries_spawned)
}

/// `UraniumRushVerifier.ReferenceCatch`: the uranium the instant chase bot
/// catches on this seed. `None` for a bad seed.
pub fn rush_reference_catch(seed: &str) -> Option<i64> {
    let mut rush = Rush::new(SnakeRng::from_hex(seed)?);
    while !rush.ended {
        let speed = rush.chase_speed();
        rush.set_velocity(speed);
        rush.tick();
    }
    Some(rush.uranium_caught)
}

/// The input log of the instant chase bot's shift on this seed (what
/// `perfect-play` is measured against): the log the owner can replay to see
/// the reference, and the tests' bot. `None` for a bad seed.
pub fn rush_bot_log(seed: &str) -> Option<String> {
    let mut rush = Rush::new(SnakeRng::from_hex(seed)?);
    let mut text = String::new();
    while !rush.ended {
        let speed = rush.chase_speed();
        if speed != rush.velocity && rush.set_velocity(speed) {
            if !text.is_empty() {
                text.push(',');
            }
            text.push_str(&format!("{}={speed}", rush.tick));
        }
        rush.tick();
    }
    Some(format!("{};{text}", rush.end_tick))
}

/// `"<end>;<tick>=<speed>,..."`: ticks strictly increasing below the end,
/// speeds -24 to 24 (no `-0`), at most 3,200 entries.
fn rush_log(text: &str) -> Option<(i64, Vec<(i64, i32)>)> {
    let (end, mut pos) = read_end(text)?;
    let bytes = text.as_bytes();
    let mut entries: Vec<(i64, i32)> = Vec::new();
    while pos < bytes.len() {
        let tick = read_number(bytes, &mut pos)?;
        if bytes.get(pos) != Some(&b'=') {
            return None;
        }
        pos += 1;
        let negative = bytes.get(pos) == Some(&b'-');
        if negative {
            pos += 1;
        }
        let speed = read_number(bytes, &mut pos)?;
        if (negative && speed == 0) || speed > i64::from(RUSH_MAX_SPEED) {
            return None;
        }
        if entries.last().is_some_and(|(last, _)| tick <= *last)
            || tick >= end
            || entries.len() >= RUSH_MAX_ENTRIES
        {
            return None;
        }
        let speed = if negative { -speed } else { speed };
        entries.push((tick, speed as i32));
        if pos == bytes.len() {
            break;
        }
        if bytes[pos] != b',' {
            return None;
        }
        pos += 1;
        if pos == bytes.len() {
            return None;
        }
    }
    Some((end, entries))
}

/// Replay a Uranium Rush log from its seed (`UraniumRushVerifier` without the
/// clock check). Flags `perfect-play` at 90 % of the instant bot's catch.
pub fn rush_replay(seed: &str, log: &str) -> Result<Replay, &'static str> {
    let rng = SnakeRng::from_hex(seed).ok_or("bad-seed")?;
    let (end, entries) = rush_log(log).ok_or("bad-log")?;
    if end > RUSH_SHIFT_TICKS {
        return Err("too-long");
    }
    let mut rush = Rush::new(rng);
    let mut next = 0;
    for t in 0..end {
        if rush.ended {
            return Err("not-ended");
        }
        if next < entries.len() && entries[next].0 == t {
            if !rush.set_velocity(entries[next].1) {
                return Err("illegal-input");
            }
            next += 1;
        }
        rush.tick();
    }
    if !rush.ended || rush.end_tick != end {
        return Err("not-ended");
    }
    let mut flags = Vec::new();
    let reference = rush_reference_catch(seed).unwrap_or(0);
    if reference >= RUSH_PERFECT_MIN_REFERENCE
        && rush.uranium_caught * 100 >= reference * RUSH_PERFECT_PERCENT
    {
        flags.push("perfect-play".to_string());
    }
    Ok(Replay {
        score: rush.score,
        ticks: rush.end_tick,
        won: true,
        flags,
    })
}

// ---- Snake --------------------------------------------------------------------------

pub const SNAKE_MAX_TICKS: i64 = 72_000;
const SNAKE_SIZE: i32 = 20;
const SNAKE_CELLS: usize = (SNAKE_SIZE * SNAKE_SIZE) as usize;
const SNAKE_MAX_ENTRIES: usize = 4000;
const SNAKE_MIN_REACTIONS: usize = 20;
const SNAKE_MEDIAN_REACTION: i64 = 9;

/// A port of `SnakeSim`.
struct Snake {
    rng: SnakeRng,
    body: [usize; SNAKE_CELLS],
    occupied: [bool; SNAKE_CELLS],
    start: usize,
    length: usize,
    heading: (i32, i32),
    pending: (i32, i32),
    food: Option<usize>,
    tick: i64,
    score: i64,
    dead: bool,
    won: bool,
    end_tick: i64,
    spawns: i64,
}

impl Snake {
    fn new(rng: SnakeRng) -> Self {
        let mut snake = Snake {
            rng,
            body: [0; SNAKE_CELLS],
            occupied: [false; SNAKE_CELLS],
            start: 0,
            length: 0,
            heading: (1, 0),
            pending: (1, 0),
            food: None,
            tick: 0,
            score: 0,
            dead: false,
            won: false,
            end_tick: -1,
            spawns: 0,
        };
        for x in 3..=5 {
            snake.push((10 * SNAKE_SIZE + x) as usize);
        }
        snake.spawn_food();
        snake
    }

    fn ended(&self) -> bool {
        self.dead || self.won
    }

    fn input(&mut self, dir: u8) -> bool {
        if self.ended() {
            return false;
        }
        let delta = match dir {
            b'U' => (0, -1),
            b'D' => (0, 1),
            b'L' => (-1, 0),
            b'R' => (1, 0),
            _ => return false,
        };
        if delta == self.heading || delta == (-self.heading.0, -self.heading.1) {
            return false;
        }
        self.pending = delta;
        true
    }

    fn tick(&mut self) {
        if self.ended() {
            return;
        }
        self.tick += 1;
        if self.tick % 10 == 0 {
            self.step();
        }
    }

    fn step(&mut self) {
        self.heading = self.pending;
        let head = self.body[(self.start + self.length - 1) % SNAKE_CELLS] as i32;
        let nx = head % SNAKE_SIZE + self.heading.0;
        let ny = head / SNAKE_SIZE + self.heading.1;
        if !(0..SNAKE_SIZE).contains(&nx) || !(0..SNAKE_SIZE).contains(&ny) {
            self.end(false);
            return;
        }
        let next = (ny * SNAKE_SIZE + nx) as usize;
        if self.occupied[next] {
            self.end(false);
            return;
        }
        self.push(next);
        if Some(next) == self.food {
            self.score += 10;
            self.spawn_food();
        } else {
            self.occupied[self.body[self.start]] = false;
            self.start = (self.start + 1) % SNAKE_CELLS;
            self.length -= 1;
        }
    }

    fn spawn_food(&mut self) {
        let free = SNAKE_CELLS - self.length;
        if free == 0 {
            self.food = None;
            self.end(true);
            return;
        }
        let mut pick = self.rng.below(free as u32);
        for cell in 0..SNAKE_CELLS {
            if self.occupied[cell] {
                continue;
            }
            if pick == 0 {
                self.food = Some(cell);
                self.spawns += 1;
                return;
            }
            pick -= 1;
        }
        self.food = None;
        self.end(true);
    }

    fn end(&mut self, won: bool) {
        if won {
            self.won = true;
        } else {
            self.dead = true;
        }
        self.end_tick = self.tick;
    }

    fn push(&mut self, cell: usize) {
        self.body[(self.start + self.length) % SNAKE_CELLS] = cell;
        self.occupied[cell] = true;
        self.length += 1;
    }
}

/// `"<end>;<tick><dir>,..."`: ticks non-decreasing below the end, dir one of
/// U D L R, at most 4,000 entries.
fn snake_log(text: &str) -> Option<(i64, Vec<(i64, u8)>)> {
    let (end, mut pos) = read_end(text)?;
    let bytes = text.as_bytes();
    let mut entries: Vec<(i64, u8)> = Vec::new();
    if pos == bytes.len() {
        return Some((end, entries));
    }
    loop {
        let tick = read_number(bytes, &mut pos)?;
        let dir = *bytes.get(pos)?;
        if !matches!(dir, b'U' | b'D' | b'L' | b'R') {
            return None;
        }
        pos += 1;
        if entries.last().is_some_and(|(last, _)| tick < *last)
            || tick >= end
            || entries.len() >= SNAKE_MAX_ENTRIES
        {
            return None;
        }
        entries.push((tick, dir));
        if pos == bytes.len() {
            break;
        }
        if bytes[pos] != b',' {
            return None;
        }
        pos += 1;
    }
    Some((end, entries))
}

/// Replay a Snake log from its seed (`SnakeVerifier` without the clock
/// check), with its flags: `every-tick`, and `fast-reactions` (the first turn
/// after each new food, median under 9 ticks over at least 20 foods).
pub fn snake_replay(seed: &str, log: &str) -> Result<Replay, &'static str> {
    let rng = SnakeRng::from_hex(seed).ok_or("bad-seed")?;
    let (end, entries) = snake_log(log).ok_or("bad-log")?;
    if end > SNAKE_MAX_TICKS {
        return Err("too-long");
    }
    let mut snake = Snake::new(rng);
    let mut next = 0;
    let mut inputs = Vec::new();
    let mut reactions = Vec::new();
    let mut spawns = snake.spawns;
    let mut spawn_tick: Option<i64> = None;
    for t in 0..end {
        if snake.ended() {
            return Err("not-ended");
        }
        while next < entries.len() && entries[next].0 == t {
            if !snake.input(entries[next].1) {
                return Err("illegal-input");
            }
            inputs.push(t);
            if let Some(at) = spawn_tick.take() {
                reactions.push(t - at);
            }
            next += 1;
        }
        snake.tick();
        if snake.spawns != spawns {
            spawns = snake.spawns;
            spawn_tick = Some(snake.tick);
        }
    }
    if !snake.ended() || snake.end_tick != end {
        return Err("not-ended");
    }
    let mut flags = Vec::new();
    if every_tick(&inputs) {
        flags.push("every-tick".to_string());
    }
    if reactions.len() >= SNAKE_MIN_REACTIONS {
        reactions.sort_unstable();
        if reactions[(reactions.len() - 1) / 2] < SNAKE_MEDIAN_REACTION {
            flags.push("fast-reactions".to_string());
        }
    }
    Ok(Replay {
        score: snake.score,
        ticks: snake.end_tick,
        won: snake.won,
        flags,
    })
}

/// The most a snake run of `ticks` can score: one food (10 points) a step at
/// most, a step every 10 ticks, and 397 foods on a 20x20 board.
pub fn snake_max_score(ticks: i64) -> i64 {
    (ticks.max(0) / 10).min(397) * 10
}
