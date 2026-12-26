//! 盤の形で局面を探す。
//!
//! 一致する局面・似た局面・部分の形・画像から読み取った盤を、同じ [`Query`] で表し、同じ走査で探す。
//! 局面との近さは、升ごと・持ち駒ごと・手番の費用の和 ([`Measure`]) で、0 なら探した形そのもの。
//! 盤を 180 度回して先後を入れ替えた局面も、いつも同時に探す。
//!
//! 局面は鍵の順に並んでいるので、隣の局面と共通の先頭は計算を使い回し、遠いと分かった先頭が続く間は飛ばす。
//! 塊の最初の局面 ([`Blocks`]) だけからも「これより近くはならない」値が分かるので、近いはずの塊から読む。
//!
//! - 近い順に欲しいときは [`Nearest`]。もう変わらないと分かった順位から返す。
//! - 当てはまる局面が全部欲しいときは [`Matches`]。ファイルの順に渡し、件数も分かる。
//! - 盤の駒がそのまま同じ局面だけなら [`find_board`]。下ごしらえが要らない。

mod blocks;
mod compact;
mod cost;
mod difference;
mod scan;
mod search;

use std::collections::HashSet;

use rshogi_core::types::{Color, Hand, Piece};

pub use self::blocks::{Blocks, Outline};
pub use self::compact::{CompactBuilder, CompactIndex};
pub use self::cost::Measure;
pub use self::difference::{Difference, Groups, Placed, SAME_SHAPE, gap};
pub use self::search::{Hit, Match, Matches, Nearest};

use crate::book::{BookFile, Format};
use crate::error::Result;
use crate::key::{Board, Key};
use crate::source::ReadAt;

/// 近さの 1 点。[`Metric::Squares`] では、違う升 1 つがこの値になる。
///
/// 候補の確率 ([`Cell::Maybe`]) を 1 点より細かく数えるために、整数で何倍かしてある。
pub const SCALE: u32 = 8;

/// 1 つの升に何を求めるか。
#[derive(Clone, PartialEq, Debug, Default)]
pub enum Cell {
    /// 見ない。
    #[default]
    Any,
    /// この駒。[`Piece::NONE`] なら空き。
    Is(Piece),
    /// 候補の駒 ([`Piece::NONE`] なら空き) と確率。
    ///
    /// 一番確率の高い候補の費用が 0 で、確率が半分になるごとに 1/4 点ずつ増え、1 点で頭打ちになる。
    /// 載っていない駒は 1 点。どれでもよいときは、同じ確率で並べる。正の確率が無ければ
    /// [`Cell::Any`] と同じ。
    Maybe(Vec<(Piece, f32)>),
}

impl Cell {
    /// 一番ありそうな駒と、その確率。見ない升では `None`。
    fn guess(&self) -> Option<(Piece, f32)> {
        match self {
            Self::Any => None,
            Self::Is(piece) => Some((*piece, 1.0)),
            Self::Maybe(candidates) => candidates
                .iter()
                .copied()
                .filter(|&(_, p)| p > 0.0)
                .reduce(|best, next| if next.1 > best.1 { next } else { best }),
        }
    }

    /// `piece` ([`Piece`] の値) があることの、[`SCALE`] を 1 点とする外れ具合。
    fn doubt(&self, piece: u8) -> u32 {
        /// 確率がこの回数だけ半分になると、候補でないのと同じ。
        const HALVINGS: f32 = 4.0;
        let Some((best, most)) = self.guess() else {
            return 0;
        };
        if best.raw() == piece {
            return 0;
        }
        let Self::Maybe(candidates) = self else {
            return SCALE;
        };
        let listed = candidates.iter().filter(|(candidate, _)| candidate.raw() == piece);
        let chance = listed.map(|&(_, p)| p).fold(0.0, f32::max);
        if chance > 0.0 {
            // 小数から整数への変換は範囲の端で止まる。
            ((most / chance).log2() * SCALE as f32 / HALVINGS).round().min(SCALE as f32) as u32
        } else {
            SCALE
        }
    }
}

/// 探す形。既定値は、どの局面にも当てはまる。
#[derive(Clone, PartialEq, Debug)]
pub struct Query {
    /// 升ごとの条件。添字は [`Board::squares`] と同じ (筋 - 1) * 9 + (段 - 1)。
    pub squares: [Cell; 81],
    /// 先手・後手の持ち駒。分からないか、問わなければ `None`。
    pub hands: Option<[Hand; 2]>,
    /// 手番。分からないか、問わなければ `None`。
    pub turn: Option<Color>,
}

impl Default for Query {
    fn default() -> Self {
        Self {
            squares: [const { Cell::Any }; 81],
            hands: None,
            turn: None,
        }
    }
}

impl Query {
    /// 盤の全部・持ち駒・手番が分かっている局面。
    pub fn of(board: &Board) -> Self {
        Self {
            squares: board.squares.map(Cell::Is),
            hands: Some(board.hands),
            turn: Some(board.turn),
        }
    }

    /// 盤に置いた駒だけを見る形。空いている升・持ち駒・手番は問わない。
    pub fn pieces_of(board: &Board) -> Self {
        Self {
            squares: board.squares.map(|piece| {
                if piece.is_some() {
                    Cell::Is(piece)
                } else {
                    Cell::Any
                }
            }),
            ..Self::default()
        }
    }

    /// 盤を 180 度回して先後を入れ替えた形。
    pub fn flipped(&self) -> Self {
        let mut squares = self.squares.clone();
        squares.reverse();
        for cell in &mut squares {
            match cell {
                Cell::Any => {}
                Cell::Is(piece) => *piece = flipped_piece(*piece),
                Cell::Maybe(candidates) => {
                    for (piece, _) in candidates {
                        *piece = flipped_piece(*piece);
                    }
                }
            }
        }
        Self {
            squares,
            hands: self.hands.map(|[black, white]| [white, black]),
            turn: self.turn.map(|turn| !turn),
        }
    }
}

fn flipped_piece(piece: Piece) -> Piece {
    if piece.is_none() {
        return piece;
    }
    Piece::new(!piece.color(), piece.piece_type())
}

/// 何を「近い」とみなすか。
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Metric {
    /// 違う升の数、持ち駒の枚数の差、手番の違いを、同じ重さで数える。
    ///
    /// 部分の形と、画像から読み取った盤の一致を探すときに使う。
    Squares,
    /// 玉・飛・角と、玉の近くの金銀の違いを重く、歩の違いを軽く数える。
    ///
    /// 同じ駒が隣の升にあるときは軽くなる。人が見て似ていると感じる順に近い。玉の升が決まっている形では、
    /// 玉が見ない升 ([`Cell::Any`]) にいるときも、決まった升からの遠さを数える。
    Weighted,
}

/// 盤の駒が `board` とそのまま同じ局面を全部返す。持ち駒と手番は問わない。反転した局面も引く。
///
/// 1 つの局面は 1 度だけ返す。定跡に両方の向きで載っていれば、そのままの向きとする。
///
/// 盤が同じ局面はファイルの中で隣り合うので、索引が無くても数十回の読み取りで済む。駒が多すぎるか、
/// 両方の玉が揃っていない盤なら空。
pub fn find_board<S: ReadAt>(book: &BookFile<S>, board: &Board) -> Result<Vec<Hit>> {
    let mut hits: Vec<Hit> = Vec::new();
    let mut seen: HashSet<Key> = HashSet::new();
    for flipped in [false, true] {
        let mut wanted = if flipped { board.flipped() } else { *board };
        // 鍵を作れるように、盤に無い駒は駒箱に入れる。
        wanted.hands = [Hand::EMPTY; 2];
        for prefix in board_prefixes(book.format(), &mut wanted) {
            let mut place = book.lower_bound(&prefix)?.0;
            while let Some((key, next)) = book.key_at(place)? {
                if !book.format().sort_key(&key)?.starts_with(&prefix) {
                    break;
                }
                // 鍵の先頭をバイトで比べているので、端数のビットだけが違う盤も混ざる。
                let same = key.board()?.squares == wanted.squares;
                let turned = key.flipped()?;
                if same && seen.insert(key.min(turned)) {
                    hits.push(Hit {
                        key: if flipped { turned } else { key },
                        flipped,
                        distance: 0,
                        place,
                    });
                }
                place = next;
            }
        }
    }
    Ok(hits)
}

/// 盤が `board` と同じ局面の、並び順の鍵の先頭。`.ybb` は手番が鍵の最初にあるので、手番ごとに 1 つずつ。
fn board_prefixes(format: Format, board: &mut Board) -> Vec<Vec<u8>> {
    let mut prefixes = Vec::new();
    for turn in [Color::Black, Color::White] {
        board.turn = turn;
        let Ok(key) = board.key() else {
            break;
        };
        match format {
            Format::Ybb { .. } => {
                prefixes.push(key.as_bytes()[..board.board_bits() / 8].to_vec());
            }
            Format::Db(_) => {
                let mut sfen = Vec::with_capacity(96);
                board.push_sfen(&mut sfen);
                let end = sfen.iter().position(|&c| c == b' ').unwrap_or(sfen.len());
                sfen.truncate(end + 1);
                prefixes.push(sfen);
                break;
            }
        }
    }
    prefixes
}
