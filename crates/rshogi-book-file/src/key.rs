//! 局面の鍵・盤・定跡の手。
//!
//! 鍵は `.ybb` の PackedSfen で、手数を除いた局面と 1 対 1 に対応する。下位ビットから順に
//! 手番 1、先手玉と後手玉の升 各 7、玉を除く 79 升の駒、持ち駒、駒箱を並べ、両方の玉があって駒の総数が
//! 合っていればちょうど 256 ビットになる。升の番号は (筋 - 1) * 9 + (段 - 1)。

use rshogi_core::position::Position;
use rshogi_core::types::{Color, Hand, Move, Piece, PieceType, Square};

use crate::error::{Error, Result};

pub(crate) const KING: u8 = PieceType::King as u8;
const GOLD: u8 = PieceType::Gold as u8;
const PROMOTED: u8 = 8;
pub(crate) const WHITE: u8 = 16;

/// 駒種 (添字は [`PieceType`] の値) ごとの枚数。
const PIECE_COUNTS: [u8; 8] = [0, 18, 4, 4, 4, 2, 2, 4];

/// 駒種ごとの盤上の符号 (値, ビット数)。添字 0 は空の升。後ろに成り (金には無い) と先後が 1 ビットずつ付く。
/// 持ち駒の符号は、最下位の「駒がある」のビットを除き、成りを 0 にしたもの。
const BOARD_CODES: [(u16, u8); 8] = [
    (0x00, 1),
    (0x01, 2),
    (0x03, 4),
    (0x0b, 4),
    (0x07, 4),
    (0x1f, 6),
    (0x3f, 6),
    (0x0f, 5),
];
/// 駒種ごとの駒箱 (盤にも持ち駒にも無い駒) の符号。金以外は後ろに 0 が 1 ビット付く。
const BOX_CODES: [(u16, u8); 8] = [
    (0x00, 0),
    (0x02, 2),
    (0x09, 4),
    (0x0d, 4),
    (0x0b, 4),
    (0x2f, 6),
    (0x3f, 6),
    (0x1b, 5),
];

/// 書くビット列。
#[derive(Clone, Copy)]
struct Code {
    bits: u16,
    len: u8,
}

const NO_CODE: Code = Code { bits: 0, len: 0 };

/// 盤上の駒 (添字は [`Piece`] の値) の符号。玉は升の番号で書くので長さ 0。
/// 16 は色を反転させた空の升に当たるので、空の升と同じにする。
const PIECE_CODES: [Code; 32] = {
    let mut codes = [NO_CODE; 32];
    let mut raw = 0;
    while raw < 32 {
        let piece_type = (raw & 7) as u8;
        let promoted = raw & PROMOTED as usize != 0;
        let white = (raw >> 4) as u16;
        if raw & 15 == 0 {
            codes[raw] = Code { bits: 0, len: 1 };
        } else if raw & 15 != KING as usize && !(promoted && piece_type == GOLD) {
            let (bits, len) = BOARD_CODES[piece_type as usize];
            codes[raw] = if piece_type == GOLD {
                Code {
                    bits: bits | white << len,
                    len: len + 1,
                }
            } else {
                Code {
                    bits: bits | (promoted as u16) << len | white << (len + 1),
                    len: len + 2,
                }
            };
        }
        raw += 1;
    }
    codes
};

/// 先後 × 駒種ごとの持ち駒の符号。
const HAND_CODES: [[Code; 8]; 2] = {
    let mut codes = [[NO_CODE; 8]; 2];
    let mut color = 0;
    while color < 2 {
        let mut piece_type = 1;
        while piece_type < 8 {
            let board = PIECE_CODES[piece_type | color << 4];
            codes[color][piece_type] = Code {
                bits: board.bits >> 1,
                len: board.len - 1,
            };
            piece_type += 1;
        }
        color += 1;
    }
    codes
};

/// 先頭 8 ビットから読み取った符号。
#[derive(Clone, Copy)]
pub(crate) struct Symbol {
    pub(crate) value: u8,
    pub(crate) len: u8,
}

/// 長さ 0 は、どの符号でも始まらないビット列。
const NO_SYMBOL: Symbol = Symbol { value: 0, len: 0 };

const fn fill(mut table: [Symbol; 256], code: Code, value: u8) -> [Symbol; 256] {
    let mut next = code.bits as usize;
    while next < 256 {
        table[next] = Symbol {
            value,
            len: code.len,
        };
        next += 1 << code.len;
    }
    table
}

/// 盤上の 1 升。値は [`Piece`] の値。
pub(crate) const SQUARE_SYMBOLS: [Symbol; 256] = {
    let mut table = [NO_SYMBOL; 256];
    let mut raw = 0;
    while raw < 32 {
        if raw != 16 && PIECE_CODES[raw].len > 0 {
            table = fill(table, PIECE_CODES[raw], raw as u8);
        }
        raw += 1;
    }
    table
};

pub(crate) const BOX: u8 = 32;

/// 盤の後ろの 1 枚。値は 持ち主 (0 先手、16 後手、32 駒箱) | 駒種。
pub(crate) const REST_SYMBOLS: [Symbol; 256] = {
    let mut table = [NO_SYMBOL; 256];
    let mut piece_type = 1;
    while piece_type < 8 {
        table = fill(table, HAND_CODES[0][piece_type], piece_type as u8);
        table = fill(table, HAND_CODES[1][piece_type], WHITE | piece_type as u8);
        table = fill(table, box_code(piece_type), BOX | piece_type as u8);
        piece_type += 1;
    }
    table
};

const fn box_code(piece_type: usize) -> Code {
    let (bits, len) = BOX_CODES[piece_type];
    Code {
        bits,
        len: len + (piece_type != GOLD as usize) as u8,
    }
}

/// 持ち駒と駒箱を並べる順の位置 (添字は駒種)。
const HAND_RANK: [u8; 8] = {
    let mut rank = [0; 8];
    let mut i = 0;
    while i < 7 {
        rank[PieceType::HAND_PIECES[i] as usize] = i as u8;
        i += 1;
    }
    rank
};

/// [`Piece`] の値から駒。使われない値は空の升にする。
const PIECES: [Piece; 32] = {
    let mut pieces = [Piece::NONE; 32];
    let mut raw = 1;
    while raw < 15 {
        if let Some(piece_type) = PieceType::from_u8(raw) {
            pieces[raw as usize] = Piece::new(Color::Black, piece_type);
            pieces[(raw | WHITE) as usize] = Piece::new(Color::White, piece_type);
        }
        raw += 1;
    }
    pieces
};

/// 局面 (手数を除く) の鍵。並びは `.ybb` の index と同じバイト順。既定値はどの局面でもない。
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Debug, Default)]
pub struct Key([u8; 32]);

impl Key {
    /// 局面の鍵。両方の玉が揃っていない局面と、駒が多すぎる局面は `None`。
    pub fn of(position: &Position) -> Option<Self> {
        let hands = [position.hand(Color::Black), position.hand(Color::White)];
        let board = squares_of(position);
        pack(|sq| board[sq].raw(), hands, position.side_to_move())
    }

    /// PackedSfen をそのまま鍵にする。局面として読めるかは [`Key::board`] で分かる。
    pub const fn from_bytes(bytes: [u8; 32]) -> Self {
        Self(bytes)
    }

    /// PackedSfen のバイト列。
    pub const fn as_bytes(&self) -> &[u8; 32] {
        &self.0
    }

    /// 手番。
    pub const fn turn(&self) -> Color {
        if self.0[0] & 1 == 0 {
            Color::Black
        } else {
            Color::White
        }
    }

    /// 鍵の表す盤。PackedSfen として正しくないバイト列ならエラー。
    pub fn board(&self) -> Result<Board> {
        unpack(&self.0).ok_or_else(|| Error::Format("局面の鍵が壊れています".to_string()))
    }

    /// 盤を 180 度回して先後を入れ替えた局面の鍵。
    pub fn flipped(&self) -> Result<Self> {
        self.board()?.flipped().key()
    }

    /// 手数を除いた SFEN。
    pub fn sfen(&self) -> Result<String> {
        Ok(self.board()?.sfen())
    }
}

fn squares_of(position: &Position) -> [Piece; 81] {
    let mut squares = [Piece::NONE; 81];
    for (square, piece) in Square::all().zip(&mut squares) {
        *piece = position.piece_on(square);
    }
    squares
}

struct BitWriter {
    bytes: [u8; 32],
    /// 書き終えた 4 byte の数。
    words: usize,
    pending: u64,
    pending_len: u32,
}

impl BitWriter {
    #[inline(always)]
    fn put(&mut self, code: Code) {
        self.pending |= u64::from(code.bits) << self.pending_len;
        self.pending_len += u32::from(code.len);
        if self.pending_len >= 32 {
            self.flush();
        }
    }

    #[inline(always)]
    fn flush(&mut self) {
        if let Some(out) = self.bytes.get_mut(self.words * 4..self.words * 4 + 4) {
            out.copy_from_slice(&(self.pending as u32).to_le_bytes());
        }
        self.words += 1;
        self.pending >>= 32;
        self.pending_len -= 32;
    }
}

/// `piece_at` は升の番号から [`Piece`] の値 (空の升は 0 か 16) を返す。
#[inline(always)]
fn pack(piece_at: impl Fn(usize) -> u8, hands: [Hand; 2], turn: Color) -> Option<Key> {
    let mut writer = BitWriter {
        bytes: [0; 32],
        words: 0,
        pending: turn as u64,
        pending_len: 15,
    };
    let mut kings = [0u16; 2];
    let mut king_count = 0;
    // 駒種ごとの枚数を 8 ビットずつ並べて数える。
    let mut counts = 0u64;
    for sq in 0..81 {
        let raw = piece_at(sq) & 31;
        if raw & 15 == KING {
            kings[usize::from(raw >> 4)] = sq as u16 | 0x80;
            king_count += 1;
            continue;
        }
        writer.put(PIECE_CODES[usize::from(raw)]);
        counts += 1 << (u32::from(raw & 7) * 8);
    }
    if king_count != 2 || kings.contains(&0) {
        return None;
    }
    for (hand, codes) in hands.iter().zip(&HAND_CODES) {
        if hand.is_empty() {
            continue;
        }
        for piece_type in PieceType::HAND_PIECES {
            let count = hand.count(piece_type);
            for _ in 0..count {
                writer.put(codes[piece_type as usize]);
            }
            counts += u64::from(count) << (piece_type as u32 * 8);
        }
    }
    for piece_type in PieceType::HAND_PIECES {
        let index = piece_type as usize;
        let count = (counts >> (index * 8)) as u8;
        for _ in 0..PIECE_COUNTS[index].checked_sub(count)? {
            writer.put(box_code(index));
        }
    }
    debug_assert_eq!((writer.words, writer.pending_len), (8, 0));
    let kings = (kings[0] & 0x7f) << 1 | (kings[1] & 0x7f) << 8;
    let mut bytes = writer.bytes;
    bytes[0] |= kings as u8;
    bytes[1] |= (kings >> 8) as u8;
    Some(Key(bytes))
}

struct BitReader {
    /// 末尾を越えて先読みできるように 0 を足してある。
    words: [u64; 5],
    cursor: usize,
}

impl BitReader {
    fn new(bytes: &[u8; 32]) -> Self {
        let mut words = [0; 5];
        for (word, chunk) in words.iter_mut().zip(bytes.as_chunks::<8>().0) {
            *word = u64::from_le_bytes(*chunk);
        }
        Self { words, cursor: 0 }
    }

    /// 次の 8 ビット。末尾より先は 0。`cursor` は 256 以下であること。
    #[inline(always)]
    fn peek(&self) -> u8 {
        let (word, shift) = (self.cursor / 64, self.cursor % 64);
        let low = self.words[word] >> shift;
        if shift > 56 {
            (low | self.words[word + 1] << (64 - shift)) as u8
        } else {
            low as u8
        }
    }
}

fn unpack(bytes: &[u8; 32]) -> Option<Board> {
    let head = u16::from_le_bytes([bytes[0], bytes[1]]);
    let kings = [usize::from(head >> 1 & 0x7f), usize::from(head >> 8 & 0x7f)];
    if kings[0] > 80 || kings[1] > 80 || kings[0] == kings[1] {
        return None;
    }
    let mut board = Board::empty(if head & 1 == 0 {
        Color::Black
    } else {
        Color::White
    });
    board.squares[kings[0]] = Piece::B_KING;
    board.squares[kings[1]] = Piece::W_KING;
    let mut reader = BitReader::new(bytes);
    reader.cursor = 15;
    let mut counts = [0u8; 8];
    for (sq, square) in board.squares.iter_mut().enumerate() {
        if sq == kings[0] || sq == kings[1] {
            continue;
        }
        if reader.cursor >= 256 {
            return None;
        }
        let symbol = SQUARE_SYMBOLS[usize::from(reader.peek())];
        reader.cursor += usize::from(symbol.len);
        if symbol.value != 0 {
            *square = PIECES[usize::from(symbol.value)];
            counts[usize::from(symbol.value & 7)] += 1;
        }
    }
    let mut hands = [[0u8; 8]; 2];
    let mut last_rank = 0;
    while reader.cursor < 256 {
        let symbol = REST_SYMBOLS[usize::from(reader.peek())];
        let (owner, piece_type) = (usize::from(symbol.value >> 4), usize::from(symbol.value & 7));
        // 並びが決まった順でなければ、同じ局面に別の鍵ができてしまう。
        let rank = owner as u8 * 8 + HAND_RANK[piece_type];
        if symbol.len == 0 || rank < last_rank {
            return None;
        }
        last_rank = rank;
        reader.cursor += usize::from(symbol.len);
        counts[piece_type] += 1;
        if let Some(hand) = hands.get_mut(owner) {
            hand[piece_type] += 1;
        }
    }
    counts[0] = 0;
    if reader.cursor != 256 || counts != PIECE_COUNTS {
        return None;
    }
    for (hand, counts) in board.hands.iter_mut().zip(hands) {
        for piece_type in PieceType::HAND_PIECES {
            *hand = hand.set(piece_type, u32::from(counts[piece_type as usize]));
        }
    }
    Some(board)
}

/// 盤・持ち駒・手番だけの局面。
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub struct Board {
    /// 升ごとの駒。添字は (筋 - 1) * 9 + (段 - 1)。
    pub squares: [Piece; 81],
    /// 先手・後手の持ち駒。
    pub hands: [Hand; 2],
    /// 手番。
    pub turn: Color,
}

impl Board {
    /// 駒の無い盤。
    pub const fn empty(turn: Color) -> Self {
        Self {
            squares: [Piece::NONE; 81],
            hands: [Hand::EMPTY; 2],
            turn,
        }
    }

    /// 局面から作る。
    pub fn of(position: &Position) -> Self {
        Self {
            squares: squares_of(position),
            hands: [position.hand(Color::Black), position.hand(Color::White)],
            turn: position.side_to_move(),
        }
    }

    /// SFEN を読み、盤と手数を返す。手数が無ければ 0、[`u16`] を越えれば [`u16::MAX`]。
    pub fn from_sfen(sfen: &str) -> Result<(Self, u16)> {
        Self::parse(sfen.as_bytes())
            .ok_or_else(|| Error::Format(format!("SFEN を読めません: {sfen}")))
    }

    /// SFEN の盤の部分だけを読む。持ち駒は空にする。読み違えた盤でも扱えるように、駒の数は確かめない。
    pub fn from_placement(placement: &str, turn: Color) -> Result<Self> {
        let mut board = Self::empty(turn);
        board
            .parse_squares(placement.as_bytes(), &mut [0; 9])
            .ok_or_else(|| Error::Format(format!("盤を読めません: {placement}")))?;
        Ok(board)
    }

    pub(crate) fn parse(sfen: &[u8]) -> Option<(Self, u16)> {
        let mut fields = sfen.split(u8::is_ascii_whitespace).filter(|field| !field.is_empty());
        let squares = fields.next()?;
        let turn = match fields.next()? {
            b"b" => Color::Black,
            b"w" => Color::White,
            _ => return None,
        };
        let mut board = Self::empty(turn);
        let mut counts = [0u8; 9];
        board.parse_squares(squares, &mut counts)?;
        board.parse_hands(fields.next()?, &mut counts)?;
        let ply = match fields.next() {
            None => 0,
            Some(text) => text.iter().try_fold(0u16, |ply, &digit| {
                let digit = (digit as char).to_digit(10)? as u16;
                Some(ply.saturating_mul(10).saturating_add(digit))
            })?,
        };
        let within = counts[1..8].iter().zip(&PIECE_COUNTS[1..]).all(|(count, max)| count <= max);
        (within && fields.next().is_none()).then_some((board, ply))
    }

    fn parse_squares(&mut self, text: &[u8], counts: &mut [u8; 9]) -> Option<()> {
        // SFEN は 9 筋から 1 筋へ書くので、升の番号は段の中で 9 ずつ減る。
        let (mut rank, mut files_left) = (0usize, 9usize);
        let mut promoted = 0;
        for &c in text {
            match c {
                b'/' if files_left == 0 && promoted == 0 && rank < 8 => {
                    rank += 1;
                    files_left = 9;
                }
                b'1'..=b'9' if promoted == 0 => {
                    files_left = files_left.checked_sub(usize::from(c - b'0'))?;
                }
                b'+' if promoted == 0 => promoted = PROMOTED,
                _ => {
                    let piece = piece_from_letter(c)?;
                    if promoted != 0 && piece & 15 >= GOLD {
                        return None;
                    }
                    files_left = files_left.checked_sub(1)?;
                    self.squares[files_left * 9 + rank] = PIECES[usize::from(piece | promoted)];
                    counts[usize::from(piece & 15)] += 1;
                    promoted = 0;
                }
            }
        }
        (rank == 8 && files_left == 0 && promoted == 0).then_some(())
    }

    fn parse_hands(&mut self, text: &[u8], counts: &mut [u8; 9]) -> Option<()> {
        if text == b"-" {
            return Some(());
        }
        let mut number = None;
        for &c in text {
            if c.is_ascii_digit() {
                let value = number.unwrap_or(0u8).checked_mul(10)?.checked_add(c - b'0')?;
                number = Some(value);
                continue;
            }
            let piece = piece_from_letter(c)?;
            let piece_type = PIECES[usize::from(piece & 15)].piece_type();
            if piece_type == PieceType::King {
                return None;
            }
            let hand = &mut self.hands[usize::from(piece >> 4)];
            let count = u32::from(number.take().unwrap_or(1)) + hand.count(piece_type);
            if count == 0 || count > u32::from(PIECE_COUNTS[piece_type as usize]) {
                return None;
            }
            counts[piece_type as usize] += count as u8 - hand.count(piece_type) as u8;
            *hand = hand.set(piece_type, count);
        }
        (number.is_none() && !text.is_empty()).then_some(())
    }

    /// 手数を除いた SFEN。持ち駒の並びは `Position::to_sfen` と同じ。
    pub fn sfen(&self) -> String {
        let mut out = Vec::with_capacity(96);
        self.push_sfen(&mut out);
        out.into_iter().map(char::from).collect()
    }

    /// [`Board::sfen`] を `out` の後ろに足す。
    pub fn push_sfen(&self, out: &mut Vec<u8>) {
        const LETTERS: &[u8; 32] = b".PLNSBRGKPLNSBR..plnsbrgkplnsbr.";
        for rank in 0..9 {
            if rank > 0 {
                out.push(b'/');
            }
            let mut empty = b'0';
            for file in (0..9).rev() {
                let raw = self.squares[file * 9 + rank].raw();
                if raw == 0 {
                    empty += 1;
                    continue;
                }
                if empty > b'0' {
                    out.push(empty);
                    empty = b'0';
                }
                if raw & 15 > KING {
                    out.push(b'+');
                }
                out.push(LETTERS[usize::from(raw & 31)]);
            }
            if empty > b'0' {
                out.push(empty);
            }
        }
        out.extend_from_slice(if self.turn == Color::Black {
            b" b "
        } else {
            b" w "
        });
        let before = out.len();
        for (hand, letters) in self.hands.iter().zip(HAND_LETTERS) {
            const ORDER: [PieceType; 7] = [
                PieceType::Rook,
                PieceType::Bishop,
                PieceType::Gold,
                PieceType::Silver,
                PieceType::Knight,
                PieceType::Lance,
                PieceType::Pawn,
            ];
            for (piece_type, &letter) in ORDER.into_iter().zip(letters) {
                let count = hand.count(piece_type) as u8;
                if count >= 10 {
                    out.push(b'0' + count / 10);
                }
                if count >= 2 {
                    out.push(b'0' + count % 10);
                }
                if count >= 1 {
                    out.push(letter);
                }
            }
        }
        if out.len() == before {
            out.push(b'-');
        }
    }

    /// 局面の鍵。両方の玉が揃っていないか、駒が多すぎればエラー。
    pub fn key(&self) -> Result<Key> {
        pack(|sq| self.squares[sq].raw(), self.hands, self.turn)
            .ok_or_else(|| Error::Format(format!("定跡の局面にできません: {}", self.sfen())))
    }

    /// 鍵のうち、手番と盤を表すビットの数。持ち駒はその後ろにある。
    pub(crate) fn board_bits(&self) -> usize {
        let codes = self.squares.iter().map(|piece| PIECE_CODES[usize::from(piece.raw())].len);
        15 + codes.map(usize::from).sum::<usize>()
    }

    /// 盤を 180 度回して先後を入れ替えた局面。
    pub fn flipped(&self) -> Self {
        let mut squares = [Piece::NONE; 81];
        for (to, from) in squares.iter_mut().zip(self.squares.iter().rev()) {
            *to = PIECES[usize::from(from.raw() ^ WHITE)];
        }
        Self {
            squares,
            hands: [self.hands[1], self.hands[0]],
            turn: !self.turn,
        }
    }

    /// `mv` を指した局面。`Position` で進めるより軽い。
    ///
    /// 動かす駒か打つ駒が無いなど、駒の辻褄が合わなければ `None`。それ以外の反則は確かめないので、
    /// 先に [`BookMove::legal`] で確かめる。
    pub fn play(&self, mv: BookMove) -> Option<Self> {
        let mut next = *self;
        next.turn = !self.turn;
        let hand = &mut next.hands[self.turn as usize];
        match mv.parts()? {
            MoveParts::Walk { from, to, promote } => {
                let piece = self.squares[usize::from(from)];
                if piece.is_none() || piece.color() != self.turn {
                    return None;
                }
                let target = self.squares[usize::from(to)];
                if target.is_some() {
                    let taken = target.piece_type().unpromote();
                    if target.color() == self.turn || taken == PieceType::King {
                        return None;
                    }
                    *hand = hand.add(taken);
                }
                next.squares[usize::from(from)] = Piece::NONE;
                next.squares[usize::from(to)] = if promote { piece.promote()? } else { piece };
            }
            MoveParts::Drop { piece_type, to } => {
                let target = &mut next.squares[usize::from(to)];
                if target.is_some() || !hand.has(piece_type) {
                    return None;
                }
                *hand = hand.sub(piece_type);
                *target = Piece::new(self.turn, piece_type);
            }
        }
        Some(next)
    }

    /// 指し手を進められる局面にする。手数は 1 になる。
    pub fn position(&self) -> Result<Position> {
        let mut position = Position::new();
        self.set_position(&mut position)?;
        Ok(position)
    }

    /// `position` をこの局面に置き換える。たくさんの局面を続けて扱うときに領域を使い回せる。
    pub fn set_position(&self, position: &mut Position) -> Result<()> {
        position
            .set_from_parts(&self.squares, &self.hands, self.turn)
            .map_err(|e| Error::Format(format!("局面を作れません: {e}")))
    }
}

/// 持ち駒を書く順。
const HAND_LETTERS: [&[u8; 7]; 2] = [b"RBGSNLP", b"rbgsnlp"];

/// 手数を除いた SFEN `key` の書き方が、[`Board::push_sfen`] と同じか。駒の数など、局面として読めるかは
/// 確かめない。
pub(crate) fn is_canonical_sfen(key: &[u8]) -> bool {
    let mut fields = key.split(|&c| c == b' ');
    let (Some(squares), Some(b"b" | b"w"), Some(mut hands), None) =
        (fields.next(), fields.next(), fields.next(), fields.next())
    else {
        return false;
    };
    // 空白の代わりにタブを挟んでも、局面としては読める。
    if squares.iter().any(u8::is_ascii_whitespace) {
        return false;
    }
    // 続く空きは 1 つの数字で書く。
    if squares.windows(2).any(|pair| pair.iter().all(u8::is_ascii_digit)) {
        return false;
    }
    if hands == b"-" {
        return true;
    }
    let mut letters = HAND_LETTERS.into_iter().flatten();
    while !hands.is_empty() {
        let digits = hands.iter().take_while(|c| c.is_ascii_digit()).count();
        let (count, rest) = hands.split_at(digits);
        let Some((letter, rest)) = rest.split_first() else {
            return false;
        };
        if count.starts_with(b"0") || count == b"1" || !letters.any(|next| next == letter) {
            return false;
        }
        hands = rest;
    }
    true
}

pub(crate) const fn piece_from_letter(letter: u8) -> Option<u8> {
    let raw = match letter.to_ascii_uppercase() {
        b'P' => 1,
        b'L' => 2,
        b'N' => 3,
        b'S' => 4,
        b'B' => 5,
        b'R' => 6,
        b'G' => 7,
        b'K' => 8,
        _ => return None,
    };
    Some(if letter.is_ascii_lowercase() {
        raw | WHITE
    } else {
        raw
    })
}

const DROP: u16 = 1 << 14;
const PROMOTE: u16 = 1 << 15;

/// 定跡に書かれた手。`.ybb` の Move16 で、合法とは限らない。
///
/// ビットの並びは下位から 行き先 7、元の升 (打つ手では駒種) 7、打つ手 1、成り 1。
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Debug)]
pub struct BookMove(u16);

/// 手の中身。升の番号は [`Board::squares`] の添字。
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum MoveParts {
    /// 盤上の駒を動かす手。
    Walk {
        /// 元の升。
        from: u8,
        /// 行き先の升。
        to: u8,
        /// 成るか。
        promote: bool,
    },
    /// 持ち駒を打つ手。
    Drop {
        /// 打つ駒。
        piece_type: PieceType,
        /// 打つ升。
        to: u8,
    },
}

impl BookMove {
    /// 手が無い。
    pub const NONE: Self = Self(0);
    /// 何も指さない手。
    pub const NULL: Self = Self(1 << 7 | 1);
    /// 投了。
    pub const RESIGN: Self = Self(2 << 7 | 2);
    /// 宣言勝ち。
    pub const WIN: Self = Self(3 << 7 | 3);

    /// Move16 をそのまま包む。
    pub const fn from_raw(raw: u16) -> Self {
        Self(raw)
    }

    /// Move16 の値。
    pub const fn raw(self) -> u16 {
        self.0
    }

    /// 盤上の駒を動かす手か打つ手なら、その中身。投了や、手として読めない値は `None`。
    pub fn parts(self) -> Option<MoveParts> {
        let to = (self.0 & 0x7f) as u8;
        let from = (self.0 >> 7 & 0x7f) as u8;
        if to > 80 {
            None
        } else if self.0 & DROP != 0 {
            let piece_type = PieceType::from_u8(from).filter(|_| from <= GOLD)?;
            Some(MoveParts::Drop { piece_type, to })
        } else {
            (from <= 80 && from != to).then_some(MoveParts::Walk {
                from,
                to,
                promote: self.0 & PROMOTE != 0,
            })
        }
    }

    /// 中身から作る。
    pub fn from_parts(parts: MoveParts) -> Self {
        Self(match parts {
            MoveParts::Walk { from, to, promote } => {
                u16::from(to) | u16::from(from) << 7 | if promote { PROMOTE } else { 0 }
            }
            MoveParts::Drop { piece_type, to } => u16::from(to) | (piece_type as u16) << 7 | DROP,
        })
    }

    /// `rshogi_core` の手から作る。盤上の駒を動かす手と打つ手だけを渡す。
    pub fn from_move(mv: Move) -> Self {
        Self(mv.raw())
    }

    /// USI の手を読む。`none`・`resign`・`win`・`null` は対応する値、読めない文字列は [`BookMove::NONE`]。
    pub fn from_usi(usi: &str) -> Self {
        Self::parse(usi.as_bytes())
    }

    pub(crate) fn parse(usi: &[u8]) -> Self {
        fn square(file: u8, rank: u8) -> Option<u16> {
            let on_board = (b'1'..=b'9').contains(&file) && (b'a'..=b'i').contains(&rank);
            on_board.then(|| u16::from(file - b'1') * 9 + u16::from(rank - b'a'))
        }
        let parsed = match *usi {
            [piece @ b'A'..=b'Z', b'*', file, rank] => piece_from_letter(piece)
                .filter(|&piece| piece != KING)
                .zip(square(file, rank))
                .map(|(piece, to)| to | u16::from(piece) << 7 | DROP),
            [file, rank, to_file, to_rank, ref suffix @ ..]
                if suffix.is_empty() || suffix == b"+" =>
            {
                square(file, rank)
                    .zip(square(to_file, to_rank))
                    .filter(|(from, to)| from != to)
                    .map(|(from, to)| to | from << 7 | if suffix.is_empty() { 0 } else { PROMOTE })
            }
            _ => None,
        };
        match (parsed, usi) {
            (Some(raw), _) => Self(raw),
            (None, b"resign") => Self::RESIGN,
            (None, b"win") => Self::WIN,
            (None, b"null") => Self::NULL,
            _ => Self::NONE,
        }
    }

    /// USI の手。手として読めない値は `none`。
    pub fn usi(self) -> String {
        let mut out = Vec::with_capacity(8);
        self.push_usi(&mut out);
        out.into_iter().map(char::from).collect()
    }

    /// [`BookMove::usi`] を `out` の後ろに足す。
    pub fn push_usi(self, out: &mut Vec<u8>) {
        let square = |sq: u8| [b'1' + sq / 9, b'a' + sq % 9];
        match self.parts() {
            Some(MoveParts::Walk { from, to, promote }) => {
                out.extend_from_slice(&square(from));
                out.extend_from_slice(&square(to));
                if promote {
                    out.push(b'+');
                }
            }
            Some(MoveParts::Drop { piece_type, to }) => {
                out.push(b".PLNSBRG"[piece_type as usize]);
                out.push(b'*');
                out.extend_from_slice(&square(to));
            }
            None => out.extend_from_slice(match self {
                Self::RESIGN => b"resign",
                Self::WIN => b"win",
                Self::NULL => b"null",
                _ => b"none",
            }),
        }
    }

    /// 盤を 180 度回したときの手。投了などはそのまま。
    pub fn flipped(self) -> Self {
        match self.parts() {
            Some(MoveParts::Walk { from, to, promote }) => Self::from_parts(MoveParts::Walk {
                from: 80 - from,
                to: 80 - to,
                promote,
            }),
            Some(MoveParts::Drop { piece_type, to }) => Self::from_parts(MoveParts::Drop {
                piece_type,
                to: 80 - to,
            }),
            None => self,
        }
    }

    /// 同じ手か。`.ybb` では打つ手に成りの印が付いていることがあり、印は手の中身に関わらない。
    pub(crate) fn is_same(self, other: Self) -> bool {
        self == other || self.parts().is_some_and(|parts| other.parts() == Some(parts))
    }

    /// `position` で指せる手なら、進められる形にして返す。
    pub fn legal(self, position: &Position) -> Option<Move> {
        // 打つ手に成りの印が付いた値を、印の無い手に揃える。
        let raw = Self::from_parts(self.parts()?).0;
        let mv = position.to_move(Move::from_u16_checked(raw)?)?;
        (position.pseudo_legal(mv) && position.is_legal(mv)).then_some(mv)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn malformed_keys_are_errors() {
        let hirate = "lnsgkgsnl/1r5b1/ppppppppp/9/9/9/PPPPPPPPP/1B5R1/LNSGKGSNL b - 1";
        let key = Board::from_sfen(hirate).unwrap().0.key().unwrap();
        assert!(key.board().is_ok());
        assert!(Key::from_bytes([0; 32]).board().is_err());
        assert!(Key::from_bytes([0xff; 32]).board().is_err());
        // どのビットを反転させても panic せず、読めたものは鍵と 1 対 1 に戻る。
        for bit in 0..256 {
            let mut bytes = *key.as_bytes();
            bytes[bit / 8] ^= 1 << (bit % 8);
            let broken = Key::from_bytes(bytes);
            if let Ok(board) = broken.board() {
                assert_eq!(board.key().unwrap(), broken, "bit {bit}");
            }
        }
    }

    #[test]
    fn sfen_with_wrong_shape_is_rejected() {
        let good = "4k4/9/9/9/9/9/9/9/4K4 b 2Pp 7";
        assert_eq!(Board::from_sfen(good).unwrap().1, 7);
        assert_eq!(Board::from_sfen("4k4/9/9/9/9/9/9/9/4K4 b -").unwrap().1, 0);
        assert_eq!(Board::from_sfen("4k4/9/9/9/9/9/9/9/4K4 b - 99999").unwrap().1, u16::MAX);
        for bad in [
            "",
            "4k4/9/9/9/9/9/9/9/4K4 b",
            "4k4/9/9/9/9/9/9/9/4K4 x -",
            "4k4/9/9/9/9/9/9/9/4K4 b - x",
            "4k4/9/9/9/9/9/9/9/4K4 b - 1 2",
            "4k4/9/9/9/9/9/9/9/4K4 b K",
            "4k4/9/9/9/9/9/9/9/4K4 b 19P",
            "4k4/9/9/9/9/9/9/9/4K4 b 0P",
            "4k4/9/9/9/9/9/9/PPP6/4K4 b 16P",
            "4k4/9/9/9/9/9/9/4K4 b -",
            "4k5/9/9/9/9/9/9/9/4K4 b -",
            "4k4/9/9/9/9/9/9/9/4+K4 b -",
            "4k4/9/9/9/+9/9/9/9/4K4 b -",
            "4k4/9/9/9/9/9/9/9/4X4 b -",
        ] {
            assert!(Board::from_sfen(bad).is_err(), "{bad}");
        }
        // 玉が 1 枚ずつ無い盤は表せるが、定跡の鍵にはならない。
        for kings in ["9/9/9/9/9/9/9/9/4K4 b -", "4K4/9/9/9/9/9/9/9/4K4 b -"] {
            assert!(Board::from_sfen(kings).unwrap().0.key().is_err());
        }
        // 盤の部分だけなら、駒が多すぎても読める。
        let placement = "4k4/9/9/9/9/9/9/9/RRRRKBBBB";
        assert!(Board::from_sfen(&format!("{placement} b -")).is_err());
        let board = Board::from_placement(placement, Color::White).unwrap();
        assert_eq!(board.sfen(), format!("{placement} w -"));
        for bad in ["", "4k4", "4k4/9/9/9/9/9/9/9/4K4 b"] {
            assert!(Board::from_placement(bad, Color::Black).is_err(), "{bad}");
        }
    }
}
