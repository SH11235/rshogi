//! 並んだ局面を順に受け取り、近さを求める。
//!
//! 前の局面と共通の先頭は計算を使い回す。途中で上限を越えたら、同じ先頭を持つ局面を続けて飛ばす。

use super::cost::{Cost, VALUES};
use crate::error::{Error, Result};
use crate::key::{BOX, KING, REST_SYMBOLS, SQUARE_SYMBOLS, WHITE, piece_from_letter};

/// どの先頭も飛ばさない印。
const NOTHING: usize = usize::MAX;

/// 鍵の並び順ごとの走査。
#[derive(Debug)]
pub(super) enum Scan {
    Packed(Box<PackedScan>),
    Sfen(Box<SfenScan>),
}

impl Scan {
    /// `sfen` は、鍵が SFEN の文字か。そうでなければ PackedSfen。
    pub(super) fn new(cost: &Cost, sfen: bool) -> Self {
        if sfen {
            Self::Sfen(Box::new(SfenScan::new(cost)))
        } else {
            Self::Packed(Box::new(PackedScan::new(cost)))
        }
    }

    /// 局面の近さ。`cutoff` 以上なら `None`。
    ///
    /// 同じ走査に渡す `cutoff` は、前より大きくしてはいけない。飛ばすと決めた先頭を覚えているため。
    #[inline]
    pub(super) fn distance(&mut self, key: &[u8], cutoff: u32) -> Result<Option<u32>> {
        match self {
            Self::Packed(scan) => scan.distance(packed(key)?, cutoff),
            Self::Sfen(scan) => scan.distance(key, cutoff),
        }
    }

    /// 鍵が `first` 以上 `next` 未満の局面の近さが、これより小さくならない値。
    /// `next` が無ければ、`first` より後ろの全部。
    pub(super) fn bound(&self, first: &[u8], next: Option<&[u8]>) -> Result<u32> {
        match self {
            Self::Packed(scan) => scan.bound(packed(first)?, next.map(packed).transpose()?),
            Self::Sfen(scan) => scan.bound(first, next.unwrap_or_default()),
        }
    }
}

fn packed(key: &[u8]) -> Result<&[u8; 32]> {
    key.try_into().map_err(|_| broken())
}

fn broken() -> Error {
    Error::Format("局面の鍵が壊れています".to_string())
}

/// 持ち駒の枚数ごとの費用の和。
fn hands_cost(costs: &[[[u16; 19]; 8]; 2], counts: &[[u8; 8]; 2]) -> u32 {
    let pairs = costs.as_flattened().iter().zip(counts.as_flattened());
    pairs.map(|(costs, &count)| u32::from(costs[usize::from(count).min(18)])).sum()
}

/// 盤の途中まで読んだところ。
#[derive(Clone, Copy, Debug, Default)]
struct State {
    /// 読み終えた長さ。PackedSfen ではビット、SFEN では文字。
    end: usize,
    /// 読み終えた升の数。
    square: usize,
    distance: u32,
}

/// PackedSfen の順に並んだ局面の走査。
///
/// 鍵の先頭に両方の玉があり、残りの 79 升の符号が続く。
#[derive(Debug)]
pub(super) struct PackedScan {
    /// 升 → 駒 → 費用。その升に玉以外の何があってもかかる `floors` を引いてある。
    squares: [[u16; 32]; 81],
    /// 玉以外の駒か空きがあるときの、升ごとの費用の最小値。先に足しておけば早く打ち切れる。
    floors: [u32; 81],
    /// 先後 → 玉の升 → 費用。
    kings: [[u32; 81]; 2],
    turn: [u16; 2],
    hands: [[[u16; 19]; 8]; 2],
    ignores_hands: bool,

    /// 最後に読んだ鍵。`states` はこの鍵の先頭のもの。
    words: [u64; 5],
    /// 玉を除いて並べた升の番号。
    order: [u8; 79],
    /// `order` の先頭からの升が全部空いているときの費用。
    empties: [u32; 80],
    /// 駒を 1 つ読むごとの途中経過。最初の 1 つは玉を読んだところ。
    states: Vec<State>,
    /// 先頭がこの長さまで同じ局面は、上限を越える。
    dead: usize,
}

/// 手番と両方の玉のビット数。
const KING_BITS: usize = 15;

impl PackedScan {
    fn new(cost: &Cost) -> Self {
        let mut squares = cost.squares;
        let floors = std::array::from_fn(|sq| {
            let costs = &mut squares[sq];
            let pieces = VALUES.iter().filter(|&&value| value & 15 != KING);
            let floor = pieces.map(|&value| costs[usize::from(value)]).min().unwrap_or(0);
            for cost in costs.iter_mut() {
                *cost = cost.saturating_sub(floor);
            }
            u32::from(floor)
        });
        let king = |value: u8| cost.squares.map(|costs| u32::from(costs[usize::from(value)]));
        Self {
            squares,
            floors,
            kings: [king(KING), king(KING | WHITE)],
            turn: cost.turn,
            hands: cost.hands,
            ignores_hands: cost.ignores_hands(),
            words: [0; 5],
            order: [0; 79],
            empties: [0; 80],
            states: Vec::with_capacity(64),
            dead: NOTHING,
        }
    }

    /// 手番と両方の玉だけで決まる費用。残りの升の `floors` を含む。
    fn base(&self, turn: usize, black: usize, white: usize) -> u32 {
        let floors: u32 = self.floors.iter().sum();
        let at_kings = self.floors[black] + self.floors[white];
        // 2 つの玉が同じ升にある鍵は無いが、範囲の下限を求めるときには組み合わせに出てくる。
        u32::from(self.turn[turn])
            + self.kings[0][black]
            + self.kings[1][white]
            + floors.saturating_sub(at_kings)
    }

    fn start(&mut self, head: u64) -> Result<State> {
        let (black, white) = ((head >> 1 & 127) as usize, (head >> 8 & 127) as usize);
        if black > 80 || white > 80 || black == white {
            return Err(broken());
        }
        let rest = (0..81u8).filter(|&sq| ![black, white].contains(&usize::from(sq)));
        let mut empties = 0;
        for (i, sq) in rest.enumerate() {
            self.order[i] = sq;
            self.empties[i] = empties;
            empties += u32::from(self.squares[usize::from(sq)][0]);
        }
        self.empties[79] = empties;
        Ok(State {
            end: KING_BITS,
            square: 0,
            distance: self.base((head & 1) as usize, black, white),
        })
    }

    #[inline]
    fn distance(&mut self, key: &[u8; 32], cutoff: u32) -> Result<Option<u32>> {
        let mut words = [0; 5];
        for (word, bytes) in words.iter_mut().zip(key.as_chunks().0) {
            *word = u64::from_le_bytes(*bytes);
        }
        let common = if self.states.is_empty() {
            0
        } else {
            common_bits(&self.words, &words)
        };
        if self.dead <= common {
            return Ok(None);
        }
        self.words = words;
        self.dead = NOTHING;
        while self.states.last().is_some_and(|state| state.end > common) {
            self.states.pop();
        }
        let mut state = match self.states.last() {
            Some(state) => *state,
            None => {
                let state = self.start(words[0])?;
                self.states.push(state);
                if state.distance >= cutoff {
                    self.dead = state.end;
                    return Ok(None);
                }
                state
            }
        };
        while state.square < 79 {
            if state.end >= 256 {
                return Err(broken());
            }
            let ahead = window(&words, state.end);
            // 1 升の符号は 8 ビットまでなので、空きが 56 続いても次の駒を読める。
            let run = (ahead.trailing_zeros() as usize).min(56).min(79 - state.square);
            let from = state.square;
            state.square += run;
            state.end += run;
            state.distance += self.empties[state.square] - self.empties[from];
            if state.square == 79 {
                break;
            }
            let symbol = SQUARE_SYMBOLS[(ahead >> run) as usize & 255];
            let costs = &self.squares[usize::from(self.order[state.square])];
            state.distance += u32::from(costs[usize::from(symbol.value & 31)]);
            state.square += 1;
            state.end += usize::from(symbol.len);
            if state.distance >= cutoff {
                self.dead = state.end;
                return Ok(None);
            }
            self.states.push(state);
        }
        if state.distance >= cutoff {
            self.dead = state.end;
            return Ok(None);
        }
        let mut distance = state.distance;
        if !self.ignores_hands {
            distance += hands_cost(&self.hands, &packed_hands(&words, state.end)?);
        }
        Ok((distance < cutoff).then_some(distance))
    }

    fn bound(&self, first: &[u8; 32], next: Option<&[u8; 32]>) -> Result<u32> {
        // 鍵はバイトの順に並ぶので、範囲の全部に共通するのは、両端で同じ先頭のバイトまで。
        let next = next.unwrap_or(&[0xff; 32]);
        let same = first.iter().zip(next).take_while(|(a, b)| a == b).count();
        if same == first.len() {
            return Err(Error::Unsorted);
        }
        let floors: u32 = self.floors.iter().sum();
        let kings_of = |byte: u8| (usize::from(byte & 1), usize::from(byte >> 1));
        // 2 バイト目の最上位のビットは、盤の最初の升のもの。
        let white_of = |byte: u8| usize::from(byte & 127);
        if same < 2 {
            // 玉の升が決まらないので、範囲にある組み合わせのうち一番近いものを採る。
            let blacks = (first[0]..=next[0]).map(kings_of).filter(|&(_, sq)| sq <= 80);
            let black = blacks.map(|(turn, sq)| {
                u32::from(self.turn[turn]) + self.kings[0][sq] + floors - self.floors[sq]
            });
            let whites = if same == 0 {
                0..=0xff
            } else {
                first[1]..=next[1]
            };
            let whites = whites.map(white_of).filter(|&sq| sq <= 80);
            let white = whites.map(|sq| self.kings[1][sq] + floors - self.floors[sq]);
            let least = black.min().zip(white.min());
            return Ok(least.map_or(0, |(black, white)| (black + white).saturating_sub(floors)));
        }
        let (turn, black) = kings_of(first[0]);
        let white = white_of(first[1]);
        if black > 80 || white > 80 {
            return Err(broken());
        }
        let mut words = [0; 5];
        for (word, bytes) in words.iter_mut().zip(first.as_chunks().0) {
            *word = u64::from_le_bytes(*bytes);
        }
        let mut distance = self.base(turn, black, white);
        let mut end = KING_BITS;
        for sq in (0..81).filter(|&sq| sq != black && sq != white) {
            let symbol = SQUARE_SYMBOLS[window(&words, end) as usize & 255];
            end += usize::from(symbol.len);
            if end > same * 8 {
                break;
            }
            distance += u32::from(self.squares[sq][usize::from(symbol.value & 31)]);
        }
        Ok(distance)
    }
}

fn common_bits(a: &[u64; 5], b: &[u64; 5]) -> usize {
    for i in 0..4 {
        let differs = a[i] ^ b[i];
        if differs != 0 {
            return i * 64 + differs.trailing_zeros() as usize;
        }
    }
    256
}

/// `at` ビット目からの 64 ビット。末尾より先は 0。`at` は 256 未満であること。
#[inline(always)]
fn window(words: &[u64; 5], at: usize) -> u64 {
    let (word, shift) = (at / 64, at % 64);
    words[word] >> shift | words[word + 1] << 1 << (63 - shift)
}

/// 盤の後ろの `at` ビット目から始まる持ち駒の枚数。
fn packed_hands(words: &[u64; 5], mut at: usize) -> Result<[[u8; 8]; 2]> {
    let mut counts = [[0; 8]; 2];
    while at < 256 {
        let symbol = REST_SYMBOLS[window(words, at) as usize & 255];
        if symbol.len == 0 {
            return Err(broken());
        }
        // 駒箱の駒は持ち駒の後ろに並ぶ。
        if symbol.value & BOX != 0 {
            break;
        }
        counts[usize::from(symbol.value >> 4)][usize::from(symbol.value & 7)] += 1;
        at += usize::from(symbol.len);
    }
    Ok(counts)
}

/// SFEN の文字から [`Piece`](rshogi_core::types::Piece) の値。駒でない文字は 0。
const LETTERS: [u8; 256] = {
    let mut letters = [0; 256];
    let mut c = 0;
    while c < 256 {
        if let Some(value) = piece_from_letter(c as u8) {
            letters[c] = value;
        }
        c += 1;
    }
    letters
};

/// これより長い SFEN (手数を除く) は無い。
pub(super) const MAX_SFEN: usize = 255;

/// SFEN の文字の順に並んだ局面の走査。
#[derive(Debug)]
pub(super) struct SfenScan {
    /// SFEN に出る順 (1 段目の 9 筋から) の升 → 駒 → 費用。
    squares: [[u16; 32]; 81],
    /// 先頭からの升が全部空いているときの費用。
    empties: [u32; 82],
    turn: [u16; 2],
    hands: [[[u16; 19]; 8]; 2],
    ignores_hands: bool,

    /// 最後に読んだ SFEN。
    text: Vec<u8>,
    /// `text` の 1 文字ごとの、その文字を読む前の途中経過。
    states: Vec<State>,
    dead: usize,
}

impl SfenScan {
    fn new(cost: &Cost) -> Self {
        let squares: [_; 81] = std::array::from_fn(|i| cost.squares[(8 - i % 9) * 9 + i / 9]);
        let mut empties = [0; 82];
        for (i, costs) in squares.iter().enumerate() {
            empties[i + 1] = empties[i] + u32::from(costs[0]);
        }
        Self {
            squares,
            empties,
            turn: cost.turn,
            hands: cost.hands,
            ignores_hands: cost.ignores_hands(),
            text: Vec::with_capacity(MAX_SFEN),
            states: vec![State::default()],
            dead: NOTHING,
        }
    }

    /// 盤の `at` 文字目を読む。盤が終わっていれば `None`。
    #[inline(always)]
    fn read(&self, text: &[u8], state: State) -> Result<Option<State>> {
        let at = state.end;
        let mut next = State {
            end: at + 1,
            ..state
        };
        match text.get(at) {
            Some(digit @ b'1'..=b'9') => {
                next.square += usize::from(digit - b'0');
                let empties = self.empties.get(next.square).ok_or_else(broken)?;
                next.distance += empties - self.empties[state.square];
            }
            Some(b'/' | b'+') => {}
            Some(b' ') if state.square == 81 => return Ok(None),
            Some(&letter) => {
                let mut value = LETTERS[usize::from(letter)];
                let costs = self.squares.get(state.square).filter(|_| value != 0);
                if at > 0 && text[at - 1] == b'+' {
                    value |= 8;
                }
                next.distance += u32::from(costs.ok_or_else(broken)?[usize::from(value)]);
                next.square += 1;
            }
            None => return Err(broken()),
        }
        Ok(Some(next))
    }

    #[inline]
    fn distance(&mut self, sfen: &[u8], cutoff: u32) -> Result<Option<u32>> {
        let common = common_bytes(&self.text, sfen);
        if self.dead <= common {
            return Ok(None);
        }
        if sfen.len() > MAX_SFEN {
            return Err(broken());
        }
        self.text.truncate(common);
        self.text.extend_from_slice(&sfen[common..]);
        self.dead = NOTHING;
        self.states.truncate(common + 1);
        let mut state = self.states[self.states.len() - 1];
        while state.distance < cutoff {
            let Some(next) = self.read(sfen, state)? else {
                return self.distance_after_board(sfen, state, cutoff);
            };
            self.states.push(next);
            state = next;
        }
        self.dead = state.end;
        Ok(None)
    }

    fn distance_after_board(&self, sfen: &[u8], state: State, cutoff: u32) -> Result<Option<u32>> {
        let (turn, hands) = match &sfen[state.end..] {
            [b' ', b'b', b' ', hands @ ..] => (0, hands),
            [b' ', b'w', b' ', hands @ ..] => (1, hands),
            _ => return Err(broken()),
        };
        let mut distance = state.distance + u32::from(self.turn[turn]);
        if !self.ignores_hands {
            let mut counts = [[0; 8]; 2];
            let mut number = 0u8;
            for &c in hands.iter().filter(|&&c| c != b'-') {
                if c.is_ascii_digit() {
                    number = number.saturating_mul(10).saturating_add(c - b'0');
                    continue;
                }
                let value = LETTERS[usize::from(c)];
                if value == 0 || value & KING != 0 {
                    return Err(broken());
                }
                counts[usize::from(value >> 4)][usize::from(value & 7)] = number.max(1);
                number = 0;
            }
            distance += hands_cost(&self.hands, &counts);
        }
        Ok((distance < cutoff).then_some(distance))
    }

    fn bound(&self, first: &[u8], next: &[u8]) -> Result<u32> {
        // 数字が違うときも、どちらか小さいほうの数までは空きと決まるが、数えていない。
        let same = &first[..common_bytes(first, next)];
        let mut state = State::default();
        while state.end < same.len() {
            match self.read(same, state)? {
                Some(next) => state = next,
                None => break,
            }
        }
        Ok(state.distance)
    }
}

fn common_bytes(a: &[u8], b: &[u8]) -> usize {
    let (left, right) = (a.as_chunks::<8>().0, b.as_chunks::<8>().0);
    for (i, (left, right)) in left.iter().zip(right).enumerate() {
        let differs = u64::from_le_bytes(*left) ^ u64::from_le_bytes(*right);
        if differs != 0 {
            return i * 8 + differs.trailing_zeros() as usize / 8;
        }
    }
    let whole = left.len().min(right.len()) * 8;
    whole + a[whole..].iter().zip(&b[whole..]).take_while(|(a, b)| a == b).count()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::key::Board;
    use crate::similar::{Measure, Metric, Query};

    /// 壊れた鍵でも止まらず、前の鍵の途中経過を使い回しても、最初から読んだときと同じになる。
    #[test]
    fn broken_keys_give_the_same_answer_with_and_without_a_shared_prefix() {
        let board = Board::from_sfen(
            "ln1g1k1nl/1r4g2/p1pppp1pp/6p2/1p5P1/2P1P1P2/PP1P1P2P/1BKS3R1/LN1G1G1NL w BSs",
        );
        let board = board.unwrap().0;
        let mut sfen = Vec::new();
        board.push_sfen(&mut sfen);
        let packed = board.key().unwrap().as_bytes().to_vec();
        let measure = Measure::new(&Query::of(&board), Metric::Weighted);
        let mut seed = 1u64;
        let mut random = |below: usize| {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            (seed >> 32) as usize % below
        };
        for (original, is_sfen) in [(packed, false), (sfen, true)] {
            for cutoff in [40, 400, u32::MAX] {
                let mut shared = Scan::new(&measure.costs[0], is_sfen);
                let mut outcomes = [0; 3];
                let mut recent = [original.clone(), original.clone()];
                for _ in 0..2_000 {
                    let mut key = original.clone();
                    for _ in 0..random(3) {
                        let at = random(key.len());
                        key[at] = if is_sfen {
                            b"19/+ PpKkRrw-"[random(13)]
                        } else {
                            random(256) as u8
                        };
                    }
                    if is_sfen {
                        key.truncate(key.len() - random(3));
                    }
                    let mut fresh = Scan::new(&measure.costs[0], is_sfen);
                    let expected = fresh.distance(&key, cutoff).ok();
                    assert_eq!(shared.distance(&key, cutoff).ok(), expected);
                    outcomes[expected.map_or(0, |found| 1 + usize::from(found.is_some()))] += 1;
                    // 塊の端が壊れていても止まらず、間にある局面は下限より近くならない。
                    let mut range = [&recent[0], &recent[1], &key];
                    range.sort();
                    let [first, middle, next] = range;
                    if middle < next
                        && let Ok(bound) = fresh.bound(first, Some(next))
                        && let Ok(Some(distance)) =
                            Scan::new(&measure.costs[0], is_sfen).distance(middle, u32::MAX)
                    {
                        assert!(bound <= distance);
                    }
                    recent = [std::mem::take(&mut recent[1]), key];
                }
                assert!(outcomes[0] > 0 && outcomes[2] > 0, "{outcomes:?}");
            }
        }
        // 盤の途中で鍵が終わる、同じ局面が続く塊。
        let mut endless = [0xff; 32];
        endless[..2].copy_from_slice(&[0x01, 0x24]);
        let bound = Scan::new(&measure.costs[0], false).bound(&endless, Some(&endless));
        assert!(matches!(bound, Err(Error::Unsorted)));
    }
}
