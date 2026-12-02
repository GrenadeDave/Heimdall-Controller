//! L8 arcade: a self-contained chess engine for the arcade chess table.
//!
//! Pure and deterministic: no I/O, no clocks except the AI's deadline. The
//! board is a plain 64-square mailbox (`a1 = 0`, `b1 = 1`, ..., `h8 = 63`);
//! move generation is pseudo-legal followed by a "does my king stand in
//! check after the move" filter, which covers pins, check evasion and the
//! en-passant discovered-check case without special code.
//!
//! - [`Position`]: one board state, FEN in and out, legal moves, `play`.
//! - [`Game`]: a start position plus the moves played, with the end-of-game
//!   rules (mate, stalemate, threefold repetition, 50-move rule,
//!   insufficient material) and a JSON form for storage.
//! - [`ai_move`]: three computer opponents ([`Level`]).
//! - [`perft`]: the move-generator self-check used by the tests.

use std::cmp::Reverse;
use std::time::{Duration, Instant};

use serde_json::{Value, json};

/// A side.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Color {
    /// White moves first.
    White,
    /// Black.
    Black,
}

impl Color {
    /// The other side.
    pub fn opposite(self) -> Color {
        match self {
            Color::White => Color::Black,
            Color::Black => Color::White,
        }
    }

    /// `"White"` or `"Black"`.
    pub fn name(self) -> &'static str {
        match self {
            Color::White => "White",
            Color::Black => "Black",
        }
    }
}

/// The kind of a chess piece.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum PieceKind {
    /// Pawn.
    Pawn,
    /// Knight.
    Knight,
    /// Bishop.
    Bishop,
    /// Rook.
    Rook,
    /// Queen.
    Queen,
    /// King.
    King,
}

impl PieceKind {
    fn from_char(c: char) -> Option<PieceKind> {
        Some(match c.to_ascii_lowercase() {
            'p' => PieceKind::Pawn,
            'n' => PieceKind::Knight,
            'b' => PieceKind::Bishop,
            'r' => PieceKind::Rook,
            'q' => PieceKind::Queen,
            'k' => PieceKind::King,
            _ => return None,
        })
    }

    /// Lower-case letter (`p n b r q k`).
    fn to_char(self) -> char {
        match self {
            PieceKind::Pawn => 'p',
            PieceKind::Knight => 'n',
            PieceKind::Bishop => 'b',
            PieceKind::Rook => 'r',
            PieceKind::Queen => 'q',
            PieceKind::King => 'k',
        }
    }

    /// Material value in centipawns, used by the Medium/Hard evaluation.
    fn value(self) -> i32 {
        match self {
            PieceKind::Pawn => 100,
            PieceKind::Knight => 320,
            PieceKind::Bishop => 330,
            PieceKind::Rook => 500,
            PieceKind::Queen => 900,
            PieceKind::King => 0,
        }
    }

    fn index(self) -> i32 {
        match self {
            PieceKind::Pawn => 0,
            PieceKind::Knight => 1,
            PieceKind::Bishop => 2,
            PieceKind::Rook => 3,
            PieceKind::Queen => 4,
            PieceKind::King => 5,
        }
    }
}

/// A piece: colour and kind.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Piece {
    /// Owner.
    pub color: Color,
    /// Kind.
    pub kind: PieceKind,
}

impl Piece {
    fn new(color: Color, kind: PieceKind) -> Piece {
        Piece { color, kind }
    }

    /// FEN letter: upper case for White, lower case for Black.
    pub fn to_char(self) -> char {
        let c = self.kind.to_char();
        match self.color {
            Color::White => c.to_ascii_uppercase(),
            Color::Black => c,
        }
    }

    fn from_char(c: char) -> Option<Piece> {
        let kind = PieceKind::from_char(c)?;
        let color = if c.is_ascii_uppercase() {
            Color::White
        } else {
            Color::Black
        };
        Some(Piece { color, kind })
    }
}

const CASTLE_WK: u8 = 1;
const CASTLE_WQ: u8 = 2;
const CASTLE_BK: u8 = 4;
const CASTLE_BQ: u8 = 8;

const KNIGHT_STEPS: [(i8, i8); 8] = [
    (1, 2),
    (2, 1),
    (2, -1),
    (1, -2),
    (-1, -2),
    (-2, -1),
    (-2, 1),
    (-1, 2),
];
const KING_STEPS: [(i8, i8); 8] = [
    (1, 0),
    (1, 1),
    (0, 1),
    (-1, 1),
    (-1, 0),
    (-1, -1),
    (0, -1),
    (1, -1),
];
const ROOK_DIRS: [(i8, i8); 4] = [(1, 0), (-1, 0), (0, 1), (0, -1)];
const BISHOP_DIRS: [(i8, i8); 4] = [(1, 1), (1, -1), (-1, 1), (-1, -1)];

const START_FEN: &str = "rnbqkbnr/pppppppp/8/8/8/8/PPPPPPPP/RNBQKBNR w KQkq - 0 1";

fn square(file: i8, rank: i8) -> Option<u8> {
    if (0..8).contains(&file) && (0..8).contains(&rank) {
        Some((rank * 8 + file) as u8)
    } else {
        None
    }
}

fn file_of(s: u8) -> i8 {
    (s % 8) as i8
}

fn rank_of(s: u8) -> i8 {
    (s / 8) as i8
}

/// The algebraic name of a square index (`0` -> `"a1"`, `63` -> `"h8"`).
pub fn square_name(s: u8) -> String {
    let mut out = String::with_capacity(2);
    out.push((b'a' + s % 8) as char);
    out.push((b'1' + s / 8) as char);
    out
}

/// Parses an algebraic square name (`"e4"`) into its index.
pub fn parse_square(text: &str) -> Option<u8> {
    let b = text.as_bytes();
    if b.len() != 2 {
        return None;
    }
    let file = b[0].wrapping_sub(b'a');
    let rank = b[1].wrapping_sub(b'1');
    if file < 8 && rank < 8 {
        Some(rank * 8 + file)
    } else {
        None
    }
}

/// A move: from square, to square, and the promotion piece if any.
///
/// Castling is the king's two-square move (`e1g1`); en passant is the pawn's
/// diagonal move to the en-passant square. Both are recognised by
/// [`Position::play`] from the position, so no flags are stored here.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Move {
    /// Origin square index (`a1 = 0`).
    pub from: u8,
    /// Destination square index.
    pub to: u8,
    /// Promotion piece (Queen, Rook, Bishop or Knight) for a pawn reaching
    /// the last rank.
    pub promotion: Option<PieceKind>,
}

impl Move {
    fn new(from: u8, to: u8) -> Move {
        Move {
            from,
            to,
            promotion: None,
        }
    }

    /// UCI long algebraic form: `e2e4`, `e1g1`, `e7e8q`.
    pub fn uci(&self) -> String {
        let mut out = square_name(self.from);
        out.push_str(&square_name(self.to));
        if let Some(p) = self.promotion {
            out.push(p.to_char());
        }
        out
    }
}

/// One board state: pieces, side to move, castling rights, en-passant
/// square, halfmove clock and fullmove number.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Position {
    board: [Option<Piece>; 64],
    side: Color,
    castling: u8,
    ep: Option<u8>,
    halfmove: u32,
    fullmove: u32,
}

impl Position {
    /// The standard starting position.
    pub fn start() -> Position {
        Position::from_fen(START_FEN).expect("start FEN is valid")
    }

    /// Parses a FEN string. The halfmove clock and fullmove number may be
    /// omitted (defaults 0 and 1). Refuses positions the engine cannot play
    /// safely: not exactly one king per side, pawns on the first or last
    /// rank, an impossible en-passant square, or the side that just moved
    /// standing in check. Castling rights whose king or rook is not on its
    /// home square are dropped.
    pub fn from_fen(fen: &str) -> Result<Position, String> {
        let parts: Vec<&str> = fen.split_whitespace().collect();
        if parts.len() < 4 || parts.len() > 6 {
            return Err("FEN needs 4 to 6 fields".into());
        }
        let mut board = [None; 64];
        let rows: Vec<&str> = parts[0].split('/').collect();
        if rows.len() != 8 {
            return Err("FEN board needs 8 ranks".into());
        }
        for (i, row) in rows.iter().enumerate() {
            let rank = 7 - i as i8;
            let mut file: i8 = 0;
            for c in row.chars() {
                if let Some(d) = c.to_digit(10) {
                    if !(1..=8).contains(&d) {
                        return Err(format!("bad digit '{c}' in FEN board"));
                    }
                    file += d as i8;
                } else {
                    let p = Piece::from_char(c).ok_or_else(|| format!("bad piece '{c}' in FEN"))?;
                    let s = square(file, rank).ok_or("FEN rank too long")?;
                    if p.kind == PieceKind::Pawn && (rank == 0 || rank == 7) {
                        return Err("pawn on the first or last rank".into());
                    }
                    board[s as usize] = Some(p);
                    file += 1;
                }
                if file > 8 {
                    return Err("FEN rank too long".into());
                }
            }
            if file != 8 {
                return Err("FEN rank too short".into());
            }
        }
        let side = match parts[1] {
            "w" => Color::White,
            "b" => Color::Black,
            other => return Err(format!("bad side to move '{other}'")),
        };
        let mut castling = 0u8;
        if parts[2] != "-" {
            for c in parts[2].chars() {
                let bit = match c {
                    'K' => CASTLE_WK,
                    'Q' => CASTLE_WQ,
                    'k' => CASTLE_BK,
                    'q' => CASTLE_BQ,
                    _ => return Err(format!("bad castling field '{}'", parts[2])),
                };
                if castling & bit != 0 {
                    return Err(format!("bad castling field '{}'", parts[2]));
                }
                castling |= bit;
            }
        }
        let ep = if parts[3] == "-" {
            None
        } else {
            let s = parse_square(parts[3])
                .ok_or_else(|| format!("bad en-passant square '{}'", parts[3]))?;
            // The pawn that just made its double step must stand in front
            // of the square, with the square and the one behind it empty.
            let (want_rank, pawn_sq, behind, mover) = match side {
                Color::White => (5, s.wrapping_sub(8), s.wrapping_add(8), Color::Black),
                Color::Black => (2, s.wrapping_add(8), s.wrapping_sub(8), Color::White),
            };
            if rank_of(s) != want_rank
                || board[pawn_sq as usize] != Some(Piece::new(mover, PieceKind::Pawn))
                || board[s as usize].is_some()
                || board[behind as usize].is_some()
            {
                return Err(format!("impossible en-passant square '{}'", parts[3]));
            }
            Some(s)
        };
        let halfmove = match parts.get(4) {
            Some(t) => t
                .parse::<u32>()
                .map_err(|_| format!("bad halfmove clock '{t}'"))?,
            None => 0,
        };
        let fullmove = match parts.get(5) {
            Some(t) => t
                .parse::<u32>()
                .map_err(|_| format!("bad fullmove number '{t}'"))?,
            None => 1,
        };
        if fullmove == 0 {
            return Err("fullmove number must be at least 1".into());
        }
        for color in [Color::White, Color::Black] {
            let kings = board
                .iter()
                .filter(|p| **p == Some(Piece::new(color, PieceKind::King)))
                .count();
            if kings != 1 {
                return Err(format!("{} must have exactly one king", color.name()));
            }
        }
        let mut pos = Position {
            board,
            side,
            castling,
            ep,
            halfmove,
            fullmove,
        };
        // Drop rights whose king or rook has left home.
        let home = [
            (CASTLE_WK, 4, 7, Color::White),
            (CASTLE_WQ, 4, 0, Color::White),
            (CASTLE_BK, 60, 63, Color::Black),
            (CASTLE_BQ, 60, 56, Color::Black),
        ];
        for (bit, k, r, c) in home {
            if pos.board[k] != Some(Piece::new(c, PieceKind::King))
                || pos.board[r] != Some(Piece::new(c, PieceKind::Rook))
            {
                pos.castling &= !bit;
            }
        }
        if pos.king_attacked(side.opposite()) {
            return Err("the side not to move is in check".into());
        }
        Ok(pos)
    }

    /// The position as a FEN string.
    pub fn to_fen(&self) -> String {
        let mut out = String::with_capacity(90);
        for rank in (0..8).rev() {
            let mut empty = 0;
            for file in 0..8 {
                match self.board[rank * 8 + file] {
                    Some(p) => {
                        if empty > 0 {
                            out.push_str(&empty.to_string());
                            empty = 0;
                        }
                        out.push(p.to_char());
                    }
                    None => empty += 1,
                }
            }
            if empty > 0 {
                out.push_str(&empty.to_string());
            }
            if rank > 0 {
                out.push('/');
            }
        }
        out.push(' ');
        out.push(if self.side == Color::White { 'w' } else { 'b' });
        out.push(' ');
        if self.castling == 0 {
            out.push('-');
        } else {
            for (bit, c) in [
                (CASTLE_WK, 'K'),
                (CASTLE_WQ, 'Q'),
                (CASTLE_BK, 'k'),
                (CASTLE_BQ, 'q'),
            ] {
                if self.castling & bit != 0 {
                    out.push(c);
                }
            }
        }
        out.push(' ');
        match self.ep {
            Some(s) => out.push_str(&square_name(s)),
            None => out.push('-'),
        }
        out.push_str(&format!(" {} {}", self.halfmove, self.fullmove));
        out
    }

    /// The piece on a square index, if any.
    pub fn piece_at(&self, s: u8) -> Option<Piece> {
        self.board.get(s as usize).copied().flatten()
    }

    /// The side to move.
    pub fn side_to_move(&self) -> Color {
        self.side
    }

    /// Halfmoves since the last capture or pawn move.
    pub fn halfmove_clock(&self) -> u32 {
        self.halfmove
    }

    /// The fullmove number (starts at 1, grows after Black's move).
    pub fn fullmove_number(&self) -> u32 {
        self.fullmove
    }

    /// Parses a UCI move (`e2e4`, `e7e8q`) and returns it only when it is
    /// legal in this position.
    pub fn parse_uci(&self, text: &str) -> Option<Move> {
        let t = text.trim().to_ascii_lowercase();
        if !t.is_ascii() || (t.len() != 4 && t.len() != 5) {
            return None;
        }
        let from = parse_square(&t[0..2])?;
        let to = parse_square(&t[2..4])?;
        let promotion = match t.as_bytes().get(4) {
            Some(&c) => Some(match c {
                b'q' => PieceKind::Queen,
                b'r' => PieceKind::Rook,
                b'b' => PieceKind::Bishop,
                b'n' => PieceKind::Knight,
                _ => return None,
            }),
            None => None,
        };
        let wanted = Move {
            from,
            to,
            promotion,
        };
        self.legal_moves().into_iter().find(|m| *m == wanted)
    }

    /// Whether the side to move is in check.
    pub fn in_check(&self) -> bool {
        self.king_attacked(self.side)
    }

    /// Every legal move in this position.
    pub fn legal_moves(&self) -> Vec<Move> {
        self.filtered_moves(false)
    }

    /// Legal captures and promotions only (quiescence search).
    fn legal_tactical_moves(&self) -> Vec<Move> {
        self.filtered_moves(true)
    }

    fn filtered_moves(&self, tactical_only: bool) -> Vec<Move> {
        let mut pseudo = Vec::with_capacity(48);
        self.pseudo_moves(&mut pseudo, tactical_only);
        let us = self.side;
        pseudo.retain(|&m| !self.play(m).king_attacked(us));
        pseudo
    }

    /// Plays a move and returns the new position. The move must come from
    /// [`Position::legal_moves`] or [`Position::parse_uci`]; anything else
    /// gives an unspecified (but memory-safe) result.
    pub fn play(&self, m: Move) -> Position {
        let mut p = *self;
        let Some(piece) = self.board[m.from as usize] else {
            return p;
        };
        let captured = self.board[m.to as usize];
        p.ep = None;
        if piece.kind == PieceKind::Pawn || captured.is_some() {
            p.halfmove = 0;
        } else {
            p.halfmove = self.halfmove.saturating_add(1);
        }
        if piece.kind == PieceKind::Pawn {
            if Some(m.to) == self.ep && captured.is_none() && file_of(m.from) != file_of(m.to) {
                // En passant: the captured pawn stands beside the mover.
                let victim = rank_of(m.from) as u8 * 8 + file_of(m.to) as u8;
                p.board[victim as usize] = None;
            }
            if m.from.abs_diff(m.to) == 16 {
                p.ep = Some((m.from + m.to) / 2);
            }
        }
        if piece.kind == PieceKind::King && file_of(m.from).abs_diff(file_of(m.to)) == 2 {
            let base = rank_of(m.from) as u8 * 8;
            let (rook_from, rook_to) = if file_of(m.to) == 6 {
                (base + 7, base + 5)
            } else {
                (base, base + 3)
            };
            p.board[rook_to as usize] = p.board[rook_from as usize].take();
        }
        p.board[m.to as usize] = Some(match m.promotion {
            Some(kind) => Piece::new(piece.color, kind),
            None => piece,
        });
        p.board[m.from as usize] = None;
        for s in [m.from, m.to] {
            p.castling &= match s {
                4 => !(CASTLE_WK | CASTLE_WQ),
                0 => !CASTLE_WQ,
                7 => !CASTLE_WK,
                60 => !(CASTLE_BK | CASTLE_BQ),
                56 => !CASTLE_BQ,
                63 => !CASTLE_BK,
                _ => 0xff,
            };
        }
        if self.side == Color::Black {
            p.fullmove = self.fullmove.saturating_add(1);
        }
        p.side = self.side.opposite();
        p
    }

    /// The kind of piece a move captures (an en-passant capture is a pawn).
    pub fn captured_kind(&self, m: Move) -> Option<PieceKind> {
        if let Some(p) = self.board[m.to as usize] {
            return Some(p.kind);
        }
        let mover = self.board[m.from as usize]?;
        (mover.kind == PieceKind::Pawn && Some(m.to) == self.ep && file_of(m.from) != file_of(m.to))
            .then_some(PieceKind::Pawn)
    }

    /// Whether neither side can ever mate: K vs K, K + one minor vs K, or
    /// only bishops left that all stand on squares of one colour (this
    /// includes K+B vs K+B with same-coloured bishops).
    pub fn insufficient_material(&self) -> bool {
        let mut others = Vec::new();
        for (s, p) in self.board.iter().enumerate() {
            if let Some(p) = p
                && p.kind != PieceKind::King
            {
                others.push((s as u8, p.kind));
            }
        }
        match others.as_slice() {
            [] => true,
            [(_, PieceKind::Knight | PieceKind::Bishop)] => true,
            list => {
                let colour = |s: u8| (file_of(s) + rank_of(s)) % 2;
                list.iter().all(|(_, k)| *k == PieceKind::Bishop)
                    && list.iter().all(|(s, _)| colour(*s) == colour(list[0].0))
            }
        }
    }

    fn king_square(&self, c: Color) -> Option<u8> {
        let king = Some(Piece::new(c, PieceKind::King));
        self.board.iter().position(|p| *p == king).map(|s| s as u8)
    }

    fn king_attacked(&self, c: Color) -> bool {
        self.king_square(c)
            .is_some_and(|k| self.attacked(k, c.opposite()))
    }

    /// Whether square `s` is attacked by any piece of colour `by`.
    fn attacked(&self, s: u8, by: Color) -> bool {
        let (f, r) = (file_of(s), rank_of(s));
        let pawn_dir = if by == Color::White { 1 } else { -1 };
        for df in [-1, 1] {
            if let Some(t) = square(f + df, r - pawn_dir)
                && self.board[t as usize] == Some(Piece::new(by, PieceKind::Pawn))
            {
                return true;
            }
        }
        for (steps, kind) in [
            (&KNIGHT_STEPS, PieceKind::Knight),
            (&KING_STEPS, PieceKind::King),
        ] {
            for &(df, dr) in steps {
                if let Some(t) = square(f + df, r + dr)
                    && self.board[t as usize] == Some(Piece::new(by, kind))
                {
                    return true;
                }
            }
        }
        for (dirs, slider) in [
            (&ROOK_DIRS, PieceKind::Rook),
            (&BISHOP_DIRS, PieceKind::Bishop),
        ] {
            for &(df, dr) in dirs {
                let (mut cf, mut cr) = (f + df, r + dr);
                while let Some(t) = square(cf, cr) {
                    if let Some(p) = self.board[t as usize] {
                        if p.color == by && (p.kind == slider || p.kind == PieceKind::Queen) {
                            return true;
                        }
                        break;
                    }
                    cf += df;
                    cr += dr;
                }
            }
        }
        false
    }

    /// Pseudo-legal moves (may leave the own king in check). With
    /// `tactical_only`, only captures and promotions.
    fn pseudo_moves(&self, out: &mut Vec<Move>, tactical_only: bool) {
        let us = self.side;
        for (from, p) in self.board.iter().enumerate() {
            let Some(p) = *p else { continue };
            if p.color != us {
                continue;
            }
            let from = from as u8;
            let (f, r) = (file_of(from), rank_of(from));
            match p.kind {
                PieceKind::Pawn => self.pawn_moves(out, from, tactical_only),
                PieceKind::Knight | PieceKind::King => {
                    let steps = if p.kind == PieceKind::Knight {
                        &KNIGHT_STEPS
                    } else {
                        &KING_STEPS
                    };
                    for &(df, dr) in steps {
                        if let Some(t) = square(f + df, r + dr) {
                            match self.board[t as usize] {
                                None if !tactical_only => out.push(Move::new(from, t)),
                                Some(q) if q.color != us => out.push(Move::new(from, t)),
                                _ => {}
                            }
                        }
                    }
                    if p.kind == PieceKind::King && !tactical_only {
                        self.castling_moves(out);
                    }
                }
                PieceKind::Bishop => self.slides(out, from, &BISHOP_DIRS, tactical_only),
                PieceKind::Rook => self.slides(out, from, &ROOK_DIRS, tactical_only),
                PieceKind::Queen => {
                    self.slides(out, from, &BISHOP_DIRS, tactical_only);
                    self.slides(out, from, &ROOK_DIRS, tactical_only);
                }
            }
        }
    }

    fn slides(&self, out: &mut Vec<Move>, from: u8, dirs: &[(i8, i8)], tactical_only: bool) {
        let (f, r) = (file_of(from), rank_of(from));
        for &(df, dr) in dirs {
            let (mut cf, mut cr) = (f + df, r + dr);
            while let Some(t) = square(cf, cr) {
                match self.board[t as usize] {
                    None => {
                        if !tactical_only {
                            out.push(Move::new(from, t));
                        }
                    }
                    Some(q) => {
                        if q.color != self.side {
                            out.push(Move::new(from, t));
                        }
                        break;
                    }
                }
                cf += df;
                cr += dr;
            }
        }
    }

    fn pawn_moves(&self, out: &mut Vec<Move>, from: u8, tactical_only: bool) {
        let (f, r) = (file_of(from), rank_of(from));
        let (dir, start_rank, last_rank) = match self.side {
            Color::White => (1, 1, 7),
            Color::Black => (-1, 6, 0),
        };
        let push = |out: &mut Vec<Move>, to: u8| {
            if rank_of(to) == last_rank {
                for kind in [
                    PieceKind::Queen,
                    PieceKind::Rook,
                    PieceKind::Bishop,
                    PieceKind::Knight,
                ] {
                    out.push(Move {
                        from,
                        to,
                        promotion: Some(kind),
                    });
                }
            } else {
                out.push(Move::new(from, to));
            }
        };
        if let Some(t) = square(f, r + dir)
            && self.board[t as usize].is_none()
        {
            if !tactical_only || rank_of(t) == last_rank {
                push(out, t);
            }
            if !tactical_only
                && r == start_rank
                && let Some(t2) = square(f, r + 2 * dir)
                && self.board[t2 as usize].is_none()
            {
                out.push(Move::new(from, t2));
            }
        }
        for df in [-1, 1] {
            if let Some(t) = square(f + df, r + dir) {
                match self.board[t as usize] {
                    Some(q) if q.color != self.side => push(out, t),
                    None if self.ep == Some(t) => out.push(Move::new(from, t)),
                    _ => {}
                }
            }
        }
    }

    fn castling_moves(&self, out: &mut Vec<Move>) {
        let us = self.side;
        let them = us.opposite();
        let (e, king_bit, queen_bit) = match us {
            Color::White => (4u8, CASTLE_WK, CASTLE_WQ),
            Color::Black => (60u8, CASTLE_BK, CASTLE_BQ),
        };
        if self.board[e as usize] != Some(Piece::new(us, PieceKind::King)) || self.attacked(e, them)
        {
            return;
        }
        let rook = Some(Piece::new(us, PieceKind::Rook));
        let empty = |s: u8| self.board[s as usize].is_none();
        if self.castling & king_bit != 0
            && empty(e + 1)
            && empty(e + 2)
            && self.board[(e + 3) as usize] == rook
            && !self.attacked(e + 1, them)
            && !self.attacked(e + 2, them)
        {
            out.push(Move::new(e, e + 2));
        }
        if self.castling & queen_bit != 0
            && empty(e - 1)
            && empty(e - 2)
            && empty(e - 3)
            && self.board[(e - 4) as usize] == rook
            && !self.attacked(e - 1, them)
            && !self.attacked(e - 2, them)
        {
            out.push(Move::new(e, e - 2));
        }
    }

    /// The en-passant square only when an en-passant capture is actually
    /// legal: two positions that differ only in a useless ep square are the
    /// same position for the repetition rule.
    fn effective_ep(&self) -> Option<u8> {
        let ep = self.ep?;
        self.legal_moves()
            .iter()
            .any(|m| {
                m.to == ep
                    && self.captured_kind(*m).is_some()
                    && self.board[m.to as usize].is_none()
            })
            .then_some(ep)
    }
}

/// Counts the leaf nodes of the legal-move tree to `depth` (move-generator
/// self-check).
pub fn perft(pos: &Position, depth: u32) -> u64 {
    if depth == 0 {
        return 1;
    }
    let moves = pos.legal_moves();
    if depth == 1 {
        return moves.len() as u64;
    }
    moves.iter().map(|&m| perft(&pos.play(m), depth - 1)).sum()
}

/// How a game ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Outcome {
    /// The side to move is mated.
    Checkmate {
        /// The side that gave mate.
        winner: Color,
    },
    /// The side to move has no legal move and is not in check.
    Stalemate,
    /// 100 halfmoves without a capture or pawn move.
    FiftyMove,
    /// The same position (pieces, side, castling, en passant) a third time.
    Repetition,
    /// Neither side can mate.
    InsufficientMaterial,
}

impl Outcome {
    /// A short human sentence (`"Checkmate: Black wins"`).
    pub fn describe(&self) -> String {
        match self {
            Outcome::Checkmate { winner } => format!("Checkmate: {} wins", winner.name()),
            Outcome::Stalemate => "Draw: stalemate".into(),
            Outcome::FiftyMove => "Draw: fifty-move rule".into(),
            Outcome::Repetition => "Draw: threefold repetition".into(),
            Outcome::InsufficientMaterial => "Draw: insufficient material".into(),
        }
    }
}

type RepetitionKey = ([Option<Piece>; 64], Color, u8, Option<u8>);

fn repetition_key(p: &Position) -> RepetitionKey {
    (p.board, p.side, p.castling, p.effective_ep())
}

/// Longest move list [`Game::from_json`] accepts (the 50-move rule ends any
/// real game well before this).
pub const MAX_STORED_MOVES: usize = 10_000;

/// A game: start position, the moves played, and the end-of-game rules.
///
/// Draws by repetition and the 50-move rule end the game automatically (no
/// claim needed), which suits the arcade.
#[derive(Clone, Debug)]
pub struct Game {
    start: Position,
    moves: Vec<Move>,
    current: Position,
    history: Vec<RepetitionKey>,
}

impl Default for Game {
    fn default() -> Self {
        Game::new()
    }
}

impl Game {
    /// A new game from the standard start position.
    pub fn new() -> Game {
        Game::from_position(Position::start())
    }

    /// A new game from any valid position.
    pub fn from_position(start: Position) -> Game {
        Game {
            start,
            moves: Vec::new(),
            current: start,
            history: vec![repetition_key(&start)],
        }
    }

    /// The start position.
    pub fn start(&self) -> &Position {
        &self.start
    }

    /// The moves played so far.
    pub fn moves(&self) -> &[Move] {
        &self.moves
    }

    /// The current position.
    pub fn position(&self) -> &Position {
        &self.current
    }

    /// Plays a UCI move. Refuses illegal moves and any move once the game
    /// is over.
    pub fn play_uci(&mut self, text: &str) -> Result<(), String> {
        if let Some(o) = self.outcome() {
            return Err(format!("the game is over ({})", o.describe()));
        }
        let m = self
            .current
            .parse_uci(text)
            .ok_or_else(|| format!("illegal move '{}'", text.trim()))?;
        self.push(m);
        Ok(())
    }

    /// Plays a move already known to be legal (e.g. from [`ai_move`]).
    pub fn play_move(&mut self, m: Move) -> Result<(), String> {
        self.play_uci(&m.uci())
    }

    fn push(&mut self, m: Move) {
        self.current = self.current.play(m);
        self.moves.push(m);
        self.history.push(repetition_key(&self.current));
    }

    /// The result, or `None` while the game goes on.
    pub fn outcome(&self) -> Option<Outcome> {
        let pos = &self.current;
        if pos.legal_moves().is_empty() {
            return Some(if pos.in_check() {
                Outcome::Checkmate {
                    winner: pos.side.opposite(),
                }
            } else {
                Outcome::Stalemate
            });
        }
        if pos.insufficient_material() {
            return Some(Outcome::InsufficientMaterial);
        }
        if let Some(last) = self.history.last()
            && self.history.iter().filter(|k| *k == last).count() >= 3
        {
            return Some(Outcome::Repetition);
        }
        if pos.halfmove >= 100 {
            return Some(Outcome::FiftyMove);
        }
        None
    }

    /// The board for game chat: 8 lines (rank 8 at the top, `rank a..h`
    /// pieces separated by spaces, `.` for empty, upper case White) and one
    /// status line.
    pub fn board_text(&self) -> String {
        let mut out = String::with_capacity(200);
        for rank in (0..8u8).rev() {
            out.push((b'1' + rank) as char);
            for file in 0..8u8 {
                out.push(' ');
                out.push(
                    self.current.board[(rank * 8 + file) as usize].map_or('.', |p| p.to_char()),
                );
            }
            out.push('\n');
        }
        let status = match self.outcome() {
            Some(o) => o.describe(),
            None => {
                let mut s = format!(
                    "{} to move (move {}",
                    self.current.side.name(),
                    self.current.fullmove
                );
                if let Some(m) = self.moves.last() {
                    s.push_str(&format!(", last {}", m.uci()));
                }
                s.push(')');
                if self.current.in_check() {
                    s.push_str(", check");
                }
                s
            }
        };
        out.push_str(&status);
        out
    }

    /// Storage form: `{"start": FEN, "moves": ["e2e4", ...]}`.
    pub fn to_json(&self) -> Value {
        json!({
            "start": self.start.to_fen(),
            "moves": self.moves.iter().map(Move::uci).collect::<Vec<_>>(),
        })
    }

    /// Rebuilds a game from [`Game::to_json`], replaying and re-checking
    /// every move.
    pub fn from_json(value: &Value) -> Result<Game, String> {
        let start = value
            .get("start")
            .and_then(Value::as_str)
            .ok_or("chess game JSON needs a 'start' FEN string")?;
        let moves = value
            .get("moves")
            .and_then(Value::as_array)
            .ok_or("chess game JSON needs a 'moves' array")?;
        if moves.len() > MAX_STORED_MOVES {
            return Err("chess game has too many moves".into());
        }
        let mut game = Game::from_position(Position::from_fen(start)?);
        for (i, m) in moves.iter().enumerate() {
            let text = m
                .as_str()
                .ok_or_else(|| format!("move {} is not a string", i + 1))?;
            game.play_uci(text)
                .map_err(|e| format!("move {}: {e}", i + 1))?;
        }
        Ok(game)
    }
}

// ---------------------------------------------------------------------------
// AI
// ---------------------------------------------------------------------------

/// Computer opponent strength.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Level {
    /// The owner's Klang Chess AI: greedy one-move capture, random among equals.
    Easy,
    /// Alpha-beta search to depth 3.
    Medium,
    /// Alpha-beta search to depth 5 with a capture search at the leaves.
    Hard,
}

impl Level {
    /// Parses `"easy"`, `"medium"` or `"hard"` (any case).
    pub fn from_name(name: &str) -> Option<Level> {
        match name.trim().to_ascii_lowercase().as_str() {
            "easy" => Some(Level::Easy),
            "medium" => Some(Level::Medium),
            "hard" => Some(Level::Hard),
            _ => None,
        }
    }

    /// Lower-case name.
    pub fn name(self) -> &'static str {
        match self {
            Level::Easy => "easy",
            Level::Medium => "medium",
            Level::Hard => "hard",
        }
    }
}

/// splitmix64: a tiny seeded generator, enough for shuffling moves.
struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    /// Fisher-Yates shuffle.
    fn shuffle<T>(&mut self, items: &mut [T]) {
        for i in (1..items.len()).rev() {
            let j = (self.next() % (i as u64 + 1)) as usize;
            items.swap(i, j);
        }
    }
}

/// Picks the computer's move. `None` only when there is no legal move.
///
/// Deterministic for a given `seed` as long as the search finishes inside
/// `budget` (Easy never looks at the clock). Medium and Hard stop at the
/// deadline and play the best move of the last completed depth; depth 1
/// always completes.
pub fn ai_move(pos: &Position, level: Level, seed: u64, budget: Duration) -> Option<Move> {
    match level {
        Level::Easy => klang_move(pos, seed),
        Level::Medium => search_move(pos, 3, false, seed, Instant::now() + budget),
        Level::Hard => search_move(pos, 5, true, seed, Instant::now() + budget),
    }
}

/// The owner's "Klang Chess AI" rules, ported faithfully: score every legal
/// move by the piece it captures (pawn 1, knight 3, bishop 3, rook 5,
/// queen 9, nothing 0; en passant counts as a pawn), shuffle the moves with
/// the seeded RNG (Fisher-Yates), stable-sort by score descending and play
/// the first. One move ahead, greedy on captures, random among equals.
fn klang_move(pos: &Position, seed: u64) -> Option<Move> {
    let mut moves = pos.legal_moves();
    if moves.is_empty() {
        return None;
    }
    Rng(seed).shuffle(&mut moves);
    moves.sort_by_key(|m| {
        Reverse(match pos.captured_kind(*m) {
            Some(PieceKind::Pawn) => 1,
            Some(PieceKind::Knight | PieceKind::Bishop) => 3,
            Some(PieceKind::Rook) => 5,
            Some(PieceKind::Queen) => 9,
            Some(PieceKind::King) | None => 0,
        })
    });
    moves.first().copied()
}

const MATE: i32 = 1_000_000;
const INF: i32 = 2_000_000;
/// Mate scores lie within this distance of `MATE`.
const MATE_ZONE: i32 = 1_000;
/// Capture-search depth cap (keeps debug builds inside the budget).
const MAX_QDEPTH: u32 = 8;

/// Static evaluation from the side to move's point of view: material plus
/// small placement bonuses (centralised minors, advanced pawns, rooks on
/// the seventh, a sheltered king in the middlegame and an active one in the
/// endgame).
fn evaluate(pos: &Position) -> i32 {
    let mut queens = 0;
    let mut heavy_and_minor = 0;
    for p in pos.board.iter().flatten() {
        match p.kind {
            PieceKind::Queen => queens += 1,
            PieceKind::Knight | PieceKind::Bishop | PieceKind::Rook => heavy_and_minor += 1,
            _ => {}
        }
    }
    let endgame = queens == 0 || heavy_and_minor <= 2;
    let mut score = 0;
    for (s, p) in pos.board.iter().enumerate() {
        let Some(p) = p else { continue };
        let s = s as u8;
        let file = i32::from(file_of(s));
        let rank = i32::from(rank_of(s));
        let rel_rank = if p.color == Color::White {
            rank
        } else {
            7 - rank
        };
        let v = p.kind.value() + placement(p.kind, file, rel_rank, endgame);
        if p.color == Color::White {
            score += v;
        } else {
            score -= v;
        }
    }
    if pos.side == Color::White {
        score
    } else {
        -score
    }
}

fn placement(kind: PieceKind, file: i32, rel_rank: i32, endgame: bool) -> i32 {
    // Ring distance from the centre: 0 (d4..e5) to 3 (edge).
    let ring = (2 * file - 7).abs().max((2 * rel_rank - 7).abs()) / 2;
    let centre = 3 - ring;
    match kind {
        PieceKind::Pawn => {
            let advance = (rel_rank - 1).max(0);
            if endgame {
                advance * 12
            } else {
                let central = if (file == 3 || file == 4) && (2..=4).contains(&rel_rank) {
                    12
                } else {
                    0
                };
                advance * 6 + central
            }
        }
        PieceKind::Knight => centre * 12 - 18,
        PieceKind::Bishop => centre * 6 - 9,
        PieceKind::Rook => {
            if rel_rank == 6 {
                15
            } else {
                0
            }
        }
        PieceKind::Queen => centre * 3 - 4,
        PieceKind::King => {
            if endgame {
                centre * 10 - 15
            } else if rel_rank == 0 {
                if file <= 2 || file >= 6 { 20 } else { 0 }
            } else {
                -15 * rel_rank.min(3)
            }
        }
    }
}

/// MVV-LVA ordering key: captures of big pieces by small pieces first,
/// then promotions, then quiet moves.
fn order_key(pos: &Position, m: &Move) -> i32 {
    let mut key = 0;
    if let Some(victim) = pos.captured_kind(*m) {
        let attacker = pos.board[m.from as usize].map_or(0, |p| p.kind.index());
        key += 10_000 + victim.value() * 8 - attacker;
    }
    if let Some(p) = m.promotion {
        key += 5_000 + p.value();
    }
    key
}

fn order_moves(pos: &Position, moves: &mut [Move]) {
    moves.sort_by_key(|m| Reverse(order_key(pos, m)));
}

struct Searcher {
    deadline: Instant,
    nodes: u64,
    stopped: bool,
    watch_clock: bool,
    quiesce: bool,
}

impl Searcher {
    /// Counts a node; returns true once the search must stop.
    fn tick(&mut self) -> bool {
        self.nodes += 1;
        if self.watch_clock && self.nodes.is_multiple_of(512) && Instant::now() >= self.deadline {
            self.stopped = true;
        }
        self.stopped
    }

    fn negamax(&mut self, pos: &Position, depth: u32, mut alpha: i32, beta: i32, ply: i32) -> i32 {
        if self.tick() {
            return 0;
        }
        if depth == 0 {
            return if self.quiesce {
                self.quiescence(pos, alpha, beta, ply, 0)
            } else {
                evaluate(pos)
            };
        }
        let mut moves = pos.legal_moves();
        if moves.is_empty() {
            return if pos.in_check() { -(MATE - ply) } else { 0 };
        }
        if pos.halfmove >= 100 || pos.insufficient_material() {
            return 0;
        }
        order_moves(pos, &mut moves);
        let mut best = -INF;
        for m in moves {
            let score = -self.negamax(&pos.play(m), depth - 1, -beta, -alpha, ply + 1);
            if self.stopped {
                return 0;
            }
            best = best.max(score);
            alpha = alpha.max(score);
            if alpha >= beta {
                break;
            }
        }
        best
    }

    fn quiescence(
        &mut self,
        pos: &Position,
        mut alpha: i32,
        beta: i32,
        ply: i32,
        qdepth: u32,
    ) -> i32 {
        if self.tick() {
            return 0;
        }
        let in_check = pos.in_check();
        let stand = evaluate(pos);
        if !in_check {
            if stand >= beta {
                return stand;
            }
            alpha = alpha.max(stand);
        }
        if qdepth >= MAX_QDEPTH {
            return stand;
        }
        let mut moves = if in_check {
            pos.legal_moves()
        } else {
            pos.legal_tactical_moves()
        };
        if in_check && moves.is_empty() {
            return -(MATE - ply);
        }
        order_moves(pos, &mut moves);
        let mut best = if in_check { -INF } else { stand };
        for m in moves {
            let score = -self.quiescence(&pos.play(m), -beta, -alpha, ply + 1, qdepth + 1);
            if self.stopped {
                return 0;
            }
            best = best.max(score);
            alpha = alpha.max(score);
            if alpha >= beta {
                break;
            }
        }
        best
    }
}

/// Iterative-deepening negamax alpha-beta (Medium and Hard).
fn search_move(
    pos: &Position,
    max_depth: u32,
    quiesce: bool,
    seed: u64,
    deadline: Instant,
) -> Option<Move> {
    let mut moves = pos.legal_moves();
    if moves.is_empty() {
        return None;
    }
    // The seed breaks ties: equal scores keep the first move searched.
    Rng(seed).shuffle(&mut moves);
    order_moves(pos, &mut moves);
    let mut best_move = moves[0];
    let mut searcher = Searcher {
        deadline,
        nodes: 0,
        stopped: false,
        watch_clock: false,
        quiesce,
    };
    for depth in 1..=max_depth {
        if depth > 1 {
            if Instant::now() >= deadline {
                break;
            }
            searcher.watch_clock = true;
        }
        let mut alpha = -INF;
        let mut best_index = 0;
        for (i, &m) in moves.iter().enumerate() {
            let score = -searcher.negamax(&pos.play(m), depth - 1, -INF, -alpha, 1);
            if searcher.stopped {
                break;
            }
            if score > alpha {
                alpha = score;
                best_index = i;
            }
        }
        if searcher.stopped {
            break;
        }
        best_move = moves[best_index];
        // Search this depth's best move first next time.
        let m = moves.remove(best_index);
        moves.insert(0, m);
        if alpha.abs() >= MATE - MATE_ZONE {
            break;
        }
    }
    Some(best_move)
}

#[cfg(test)]
mod tests {
    use super::*;

    const KIWIPETE: &str = "r3k2r/p1ppqpb1/bn2pnp1/3PN3/1p2P3/2N2Q1p/PPPBBPPP/R3K2R w KQkq - 0 1";
    const POS3: &str = "8/2p5/3p4/KP5r/1R3p1k/8/4P1P1/8 w - - 0 1";
    const POS4: &str = "r3k2r/Pppp1ppp/1b3nbN/nP6/BBP1P3/q4N2/Pp1P2PP/R2Q1RK1 w kq - 0 1";
    const POS5: &str = "rnbq1k1r/pp1Pbppp/2p5/8/2B5/8/PPP1NnPP/RNBQK2R w KQ - 1 8";

    fn fen(text: &str) -> Position {
        Position::from_fen(text).unwrap()
    }

    fn check_perft(text: &str, counts: &[u64]) {
        let pos = fen(text);
        for (i, &want) in counts.iter().enumerate() {
            let depth = i as u32 + 1;
            assert_eq!(perft(&pos, depth), want, "{text} depth {depth}");
        }
    }

    #[test]
    fn perft_start() {
        check_perft(START_FEN, &[20, 400, 8902, 197_281]);
    }

    #[test]
    fn perft_kiwipete() {
        check_perft(KIWIPETE, &[48, 2039, 97_862]);
    }

    #[test]
    fn perft_position3() {
        check_perft(POS3, &[14, 191, 2812, 43_238]);
    }

    #[test]
    fn perft_position4() {
        check_perft(POS4, &[6, 264, 9467]);
    }

    #[test]
    fn perft_position5() {
        check_perft(POS5, &[44, 1486, 62_379]);
    }

    #[test]
    fn fen_round_trip() {
        for text in [
            START_FEN,
            KIWIPETE,
            POS3,
            POS4,
            POS5,
            "rnbqkbnr/pp1ppppp/8/2p5/4P3/8/PPPP1PPP/RNBQKBNR w KQkq c6 0 2",
            "4k3/8/8/8/8/8/8/4K3 b - - 37 90",
        ] {
            assert_eq!(fen(text).to_fen(), text);
        }
        let after = Position::start().play(Position::start().parse_uci("e2e4").unwrap());
        assert_eq!(
            after.to_fen(),
            "rnbqkbnr/pppppppp/8/8/4P3/8/PPPP1PPP/RNBQKBNR b KQkq e3 0 1"
        );
        assert_eq!(
            fen("8/8/8/8/8/8/8/K6k w - -").to_fen(),
            "8/8/8/8/8/8/8/K6k w - - 0 1"
        );
    }

    #[test]
    fn fen_rejects_bad_input() {
        for text in [
            "",
            "8/8/8/8/8/8/8/8 w - - 0 1",
            "rnbqkbnr/pppppppp/8/8/8/8/PPPPPPPP/RNBQKBNR x KQkq - 0 1",
            "rnbqkbnr/pppppppp/9/8/8/8/PPPPPPPP/RNBQKBNR w KQkq - 0 1",
            "rnbqkbnr/pppppppp/8/8/8/8/PPPPPPPP w KQkq - 0 1",
            "rnbqkbnr/pppppppp/8/8/8/8/PPPPPPPP/RNBQKBNR w KQkq e3 0 1",
            "4k3/8/8/8/8/8/8/4K2R b - - 0 1x",
            "4k2R/8/8/8/8/8/8/4K3 w - - 0 1",
            "P3k3/8/8/8/8/8/8/4K3 w - - 0 1",
        ] {
            assert!(Position::from_fen(text).is_err(), "{text}");
        }
    }

    #[test]
    fn uci_round_trip_and_promotion() {
        let pos = fen("4k3/1P6/8/8/8/8/8/4K3 w - - 0 1");
        assert!(
            pos.parse_uci("b7b8").is_none(),
            "promotion piece is required"
        );
        for p in ["q", "r", "b", "n"] {
            let m = pos.parse_uci(&format!("b7b8{p}")).unwrap();
            assert_eq!(m.uci(), format!("b7b8{p}"));
        }
        assert!(pos.parse_uci("b7b8k").is_none());
        assert!(pos.parse_uci("b7b8p").is_none());
        let after = pos.play(pos.parse_uci("b7b8n").unwrap());
        assert_eq!(
            after.piece_at(parse_square("b8").unwrap()).unwrap().kind,
            PieceKind::Knight
        );
        for junk in ["", "e2", "e2e9", "i2i4", "e2e4e4", "zz", "e2-e4"] {
            assert!(Position::start().parse_uci(junk).is_none(), "{junk}");
        }
        assert!(Position::start().parse_uci(" E2E4 ").is_some());
    }

    #[test]
    fn parse_uci_refuses_illegal_moves() {
        // King may not step along the rook's rank, even away from it.
        let pos = fen("4k3/8/8/8/8/8/8/r3K3 w - - 0 1");
        assert!(pos.in_check());
        assert!(pos.parse_uci("e1d1").is_none());
        assert!(pos.parse_uci("e1f1").is_none());
        assert!(pos.parse_uci("e1e2").is_some());
        // Castling through, into and out of check.
        assert!(
            fen("4k3/8/8/8/8/8/5r2/4K2R w K - 0 1")
                .parse_uci("e1g1")
                .is_none()
        );
        assert!(
            fen("4k3/8/8/8/8/8/6r1/4K2R w K - 0 1")
                .parse_uci("e1g1")
                .is_none()
        );
        assert!(
            fen("4k3/4r3/8/8/8/8/8/4K2R w K - 0 1")
                .parse_uci("e1g1")
                .is_none()
        );
        assert!(
            fen("4k3/8/8/8/8/8/8/4K2R w K - 0 1")
                .parse_uci("e1g1")
                .is_some()
        );
        // Queen-side: b1 may be attacked, d1 may not.
        assert!(
            fen("1r2k3/8/8/8/8/8/8/R3K3 w Q - 0 1")
                .parse_uci("e1c1")
                .is_some()
        );
        assert!(
            fen("3rk3/8/8/8/8/8/8/R3K3 w Q - 0 1")
                .parse_uci("e1c1")
                .is_none()
        );
        // Pinned piece may not leave the pin line.
        let pinned = fen("4k3/4r3/8/8/8/8/4B3/4K3 w - - 0 1");
        assert!(pinned.parse_uci("e2d3").is_none());
        let pinned_rook = fen("4k3/4r3/8/8/8/8/4R3/4K3 w - - 0 1");
        assert!(pinned_rook.parse_uci("e2e5").is_some());
        assert!(pinned_rook.parse_uci("e2d2").is_none());
        // En passant that would expose the king along the rank.
        assert!(
            fen("8/8/8/K2pP2r/8/8/8/7k w - d6 0 1")
                .parse_uci("e5d6")
                .is_none()
        );
        assert!(
            fen("8/8/8/3pP3/8/8/8/K6k w - d6 0 1")
                .parse_uci("e5d6")
                .is_some()
        );
        // Moving the opponent's piece or an empty square.
        assert!(Position::start().parse_uci("e7e5").is_none());
        assert!(Position::start().parse_uci("e3e4").is_none());
    }

    #[test]
    fn castling_rights_are_lost() {
        let mut g = Game::from_position(fen("r3k2r/8/8/8/8/8/8/R3K2R w KQkq - 0 1"));
        g.play_uci("a1a8").unwrap(); // rook takes rook: White loses Q, Black loses q
        assert_eq!(g.position().to_fen(), "R3k2r/8/8/8/8/8/8/4K2R b Kk - 0 1");
        g.play_uci("e8e7").unwrap();
        assert_eq!(g.position().to_fen(), "R6r/4k3/8/8/8/8/8/4K2R w K - 1 2");
        g.play_uci("e1g1").unwrap();
        assert_eq!(g.position().to_fen(), "R6r/4k3/8/8/8/8/8/5RK1 b - - 2 2");
    }

    #[test]
    fn fools_mate() {
        let mut g = Game::new();
        for m in ["f2f3", "e7e5", "g2g4"] {
            g.play_uci(m).unwrap();
            assert_eq!(g.outcome(), None);
        }
        g.play_uci("d8h4").unwrap();
        assert_eq!(
            g.outcome(),
            Some(Outcome::Checkmate {
                winner: Color::Black
            })
        );
        assert!(g.play_uci("a2a3").is_err());
        assert!(g.board_text().ends_with("Checkmate: Black wins"));
    }

    #[test]
    fn stalemate() {
        let g = Game::from_position(fen("7k/5Q2/6K1/8/8/8/8/8 b - - 0 1"));
        assert_eq!(g.outcome(), Some(Outcome::Stalemate));
    }

    #[test]
    fn threefold_repetition() {
        let mut g = Game::new();
        let shuffle = ["g1f3", "g8f6", "f3g1", "f6g8"];
        for m in shuffle.iter().chain(shuffle[..3].iter()) {
            g.play_uci(m).unwrap();
            assert_eq!(g.outcome(), None, "after {m}");
        }
        g.play_uci("f6g8").unwrap();
        assert_eq!(g.outcome(), Some(Outcome::Repetition));
    }

    #[test]
    fn fifty_move_rule() {
        let mut g = Game::from_position(fen("4k3/8/8/8/8/8/R7/4K3 w - - 98 60"));
        g.play_uci("a2a3").unwrap();
        assert_eq!(g.outcome(), None);
        g.play_uci("e8d7").unwrap();
        assert_eq!(g.position().halfmove_clock(), 100);
        assert_eq!(g.outcome(), Some(Outcome::FiftyMove));
        // A pawn move resets the clock.
        let mut h = Game::from_position(fen("4k3/8/8/8/8/8/P7/4K3 w - - 99 60"));
        h.play_uci("a2a3").unwrap();
        assert_eq!(h.position().halfmove_clock(), 0);
        assert_eq!(h.outcome(), None);
    }

    #[test]
    fn insufficient_material() {
        for text in [
            "4k3/8/8/8/8/8/8/4K3 w - - 0 1",
            "4k3/8/8/8/8/8/8/4KN2 w - - 0 1",
            "4k3/8/8/8/8/8/8/4KB2 b - - 0 1",
            "4kb2/8/8/8/8/8/8/2B1K3 w - - 0 1",
        ] {
            assert_eq!(
                Game::from_position(fen(text)).outcome(),
                Some(Outcome::InsufficientMaterial),
                "{text}"
            );
        }
        for text in [
            "2b1k3/8/8/8/8/8/8/2B1K3 w - - 0 1",
            "4k3/8/8/8/8/8/8/4KR2 w - - 0 1",
            "4k3/8/8/8/8/8/P7/4K3 w - - 0 1",
            "4k3/8/8/8/8/8/8/3NKN2 w - - 0 1",
        ] {
            assert_eq!(Game::from_position(fen(text)).outcome(), None, "{text}");
        }
        // Capturing down to bare kings ends the game.
        let mut g = Game::from_position(fen("4k3/8/8/8/8/8/3r4/4K3 w - - 0 1"));
        g.play_uci("e1d2").unwrap();
        assert_eq!(g.outcome(), Some(Outcome::InsufficientMaterial));
    }

    #[test]
    fn json_round_trip() {
        let mut g = Game::new();
        for m in ["e2e4", "c7c5", "g1f3", "d7d6", "f1b5", "c8d7"] {
            g.play_uci(m).unwrap();
        }
        let value = g.to_json();
        let text = serde_json::to_string(&value).unwrap();
        let back = Game::from_json(&serde_json::from_str(&text).unwrap()).unwrap();
        assert_eq!(back.position(), g.position());
        assert_eq!(back.moves(), g.moves());
        assert_eq!(back.start(), g.start());
        assert_eq!(back.board_text(), g.board_text());
        let mut a = g.clone();
        let mut b = back;
        a.play_uci("b5d7").unwrap();
        b.play_uci("b5d7").unwrap();
        assert_eq!(a.position().to_fen(), b.position().to_fen());

        // Non-standard start survives too.
        let mut e = Game::from_position(fen(POS3));
        e.play_uci("b4b1").unwrap();
        assert_eq!(
            Game::from_json(&e.to_json()).unwrap().position(),
            e.position()
        );

        // Bad stored data is refused.
        assert!(Game::from_json(&json!({"start": START_FEN, "moves": ["e2e5"]})).is_err());
        assert!(Game::from_json(&json!({"start": "nonsense", "moves": []})).is_err());
        assert!(Game::from_json(&json!({"moves": []})).is_err());
        assert!(Game::from_json(&json!({"start": START_FEN, "moves": [1]})).is_err());
    }

    #[test]
    fn board_text_layout() {
        let mut g = Game::new();
        g.play_uci("e2e4").unwrap();
        let text = g.board_text();
        let lines: Vec<&str> = text.lines().collect();
        assert_eq!(lines.len(), 9);
        assert_eq!(lines[0], "8 r n b q k b n r");
        assert_eq!(lines[4], "4 . . . . P . . .");
        assert_eq!(lines[6], "2 P P P P . P P P");
        assert_eq!(lines[7], "1 R N B Q K B N R");
        assert_eq!(lines[8], "Black to move (move 1, last e2e4)");
    }

    #[test]
    fn easy_takes_hanging_queen() {
        let pos = fen("4k3/8/8/3q4/8/8/8/3QK3 w - - 0 1");
        for seed in 0..20 {
            let m = ai_move(&pos, Level::Easy, seed, Duration::from_millis(200)).unwrap();
            assert_eq!(m.uci(), "d1d5", "seed {seed}");
        }
        // Prefers the queen over a rook.
        let pos = fen("4k3/8/8/3q4/r7/8/8/3QK3 w - - 0 1");
        assert!(pos.parse_uci("d1a4").is_some());
        assert_eq!(
            ai_move(&pos, Level::Easy, 7, Duration::ZERO).unwrap().uci(),
            "d1d5"
        );
    }

    #[test]
    fn easy_is_deterministic_and_varies_with_seed() {
        let start = Position::start();
        let kiwi = fen(KIWIPETE);
        for seed in [0, 1, 42, u64::MAX] {
            for pos in [&start, &kiwi] {
                let a = ai_move(pos, Level::Easy, seed, Duration::from_millis(200));
                let b = ai_move(pos, Level::Easy, seed, Duration::from_millis(200));
                assert_eq!(a, b);
            }
        }
        let seen: std::collections::HashSet<Move> = (0..32)
            .map(|s| ai_move(&start, Level::Easy, s, Duration::ZERO).unwrap())
            .collect();
        assert!(seen.len() > 3, "quiet moves are random among equals");
    }

    #[test]
    fn search_finds_mate_in_one() {
        for (text, mate) in [
            ("6k1/5ppp/8/8/8/8/8/R5K1 w - - 0 1", "a1a8"),
            ("r5k1/8/8/8/8/8/5PPP/6K1 b - - 0 1", "a8a1"),
            ("k7/7Q/1K6/8/8/8/8/8 w - - 0 1", "h7b7"),
        ] {
            let pos = fen(text);
            for level in [Level::Medium, Level::Hard] {
                for seed in [1, 2, 3] {
                    let m = ai_move(&pos, level, seed, Duration::from_secs(5)).unwrap();
                    let mut g = Game::from_position(pos);
                    g.play_move(m).unwrap();
                    assert!(
                        matches!(g.outcome(), Some(Outcome::Checkmate { .. })),
                        "{level:?} seed {seed} played {} in {text} (expected e.g. {mate})",
                        m.uci()
                    );
                }
            }
        }
    }

    #[test]
    fn search_is_deterministic_with_time_to_spare() {
        let pos = fen("4k3/8/8/3q4/8/8/8/3QK3 w - - 0 1");
        for level in [Level::Medium, Level::Hard] {
            let a = ai_move(&pos, level, 9, Duration::from_secs(30));
            let b = ai_move(&pos, level, 9, Duration::from_secs(30));
            assert_eq!(a, b);
            assert_eq!(a.unwrap().uci(), "d1d5");
        }
    }

    #[test]
    fn ai_returns_legal_moves_within_budget() {
        let budget = Duration::from_millis(200);
        let positions = [
            Position::start(),
            fen(KIWIPETE),
            fen(POS3),
            fen("8/8/4k3/8/2K5/8/3P4/8 w - - 0 1"),
        ];
        for pos in &positions {
            for level in [Level::Easy, Level::Medium, Level::Hard] {
                let t = Instant::now();
                let m = ai_move(pos, level, 12345, budget).expect("a move");
                let took = t.elapsed();
                assert!(pos.legal_moves().contains(&m), "{level:?} {}", m.uci());
                assert!(
                    took <= budget + Duration::from_millis(100),
                    "{level:?} on {} took {took:?}",
                    pos.to_fen()
                );
                eprintln!("{:?} {} -> {} in {took:?}", level, pos.to_fen(), m.uci());
            }
        }
        // No move when the game is over.
        let mated = fen("7k/6Q1/6K1/8/8/8/8/8 b - - 0 1");
        for level in [Level::Easy, Level::Medium, Level::Hard] {
            assert_eq!(ai_move(&mated, level, 0, budget), None);
        }
    }

    #[test]
    fn level_names() {
        for level in [Level::Easy, Level::Medium, Level::Hard] {
            assert_eq!(Level::from_name(level.name()), Some(level));
        }
        assert_eq!(Level::from_name(" HARD "), Some(Level::Hard));
        assert_eq!(Level::from_name("impossible"), None);
    }
}
