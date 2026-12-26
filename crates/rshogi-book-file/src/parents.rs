//! 局面の親 (1 手でその局面になる局面) を定跡から探す。
//!
//! 定跡には先へ進む手しか書かれていない。直前に指した側の駒を 1 手戻した局面を全部作り、その局面と手が
//! 定跡にあるかを引く。

use std::ops::ControlFlow;

use rshogi_core::bitboard::{
    Bitboard, bishop_effect, dragon_effect, horse_effect, knight_effect, lance_effect,
    piece_effect, rook_effect,
};
use rshogi_core::position::Position;
use rshogi_core::types::{Color, Hand, Piece, PieceType, Square};

use crate::book::probes::Probes;
use crate::book::{Entry, Found};
use crate::error::{Observer, Phase, Result, report};
use crate::key::{Board, BookMove, Key, MoveParts};
use crate::layer::Overlay;
use crate::source::ReadAt;

/// まとめて引く局面の鍵の量。多いほど、同じ塊を引く局面が続いて読む回数が減る。
const BATCH_KEY_BYTES: usize = 32 << 20;
/// 進み具合を伝える間隔 (引いた局面の数)。
const REPORT_INTERVAL: usize = 1024;

/// 定跡にある親。
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Parent {
    /// 親の局面と、その手の全部。`mv` を指すと、調べた局面そのものになる向き。
    pub entry: Entry,
    /// 調べた局面へ進む手。
    pub mv: BookMove,
    /// 定跡には反転した向きで載っているか。
    pub flipped: bool,
}

/// `key` へ進む手 (指せる手だけ) を持つ局面を全部返す。順番は局面の鍵の順。
///
/// 千日手の評価値が 0 でない `overlay` では、[`Overlay::is_inside`] と同じく反転では合流しないとみなし、
/// 反転した向きで載っている局面を返さない。
pub fn parents<S: ReadAt>(overlay: &Overlay<'_, S>, key: &Key) -> Result<Vec<Parent>> {
    let keys = std::slice::from_ref(key);
    let mut all = parents_of_all(overlay, keys, &mut |_| ControlFlow::Continue(()))?;
    Ok(all.pop().unwrap_or_default())
}

/// たくさんの局面の [`parents`] をまとめて調べる。ファイルの順に引くので、1 つずつ調べるより読む回数が
/// 少ない。結果は `keys` の順。
pub fn parents_of_all<S: ReadAt>(
    overlay: &Overlay<'_, S>,
    keys: &[Key],
    observer: &mut Observer<'_>,
) -> Result<Vec<Vec<Parent>>> {
    let mut search = Search {
        overlay,
        probes: Probes::new(overlay.book.format()),
        parents: vec![Vec::new(); keys.len()],
        position: Position::new(),
    };
    let mut first = 0;
    for (child, key) in keys.iter().enumerate() {
        if child % 64 == 0 {
            report(observer, Phase::Parents, first as u64, keys.len() as u64)?;
        }
        search.push(child as u32, &key.board()?)?;
        if search.probes.key_bytes() >= BATCH_KEY_BYTES || child + 1 == keys.len() {
            let count = child + 1 - first;
            search.look_up(&mut |probe, probes| {
                // 32 bit の usize では、件数どうしの積があふれる。
                let done = first as u64 + count as u64 * probe as u64 / probes as u64;
                report(observer, Phase::Parents, done, keys.len() as u64)
            })?;
            first = child + 1;
        }
    }
    for parents in &mut search.parents {
        parents.sort_unstable_by_key(|parent| (parent.entry.key, parent.mv));
    }
    Ok(search.parents)
}

/// 親の候補。
#[derive(Clone, Copy, Debug)]
struct Candidate {
    /// 調べる局面の番号。
    child: u32,
    mv: BookMove,
    /// 候補を反転した局面を引くか。
    flipped: bool,
}

struct Search<'a, S> {
    overlay: &'a Overlay<'a, S>,
    probes: Probes<Candidate>,
    parents: Vec<Vec<Parent>>,
    position: Position,
}

impl<S: ReadAt> Search<'_, S> {
    /// `board` の親の候補を、引く列に足す。足した分だけにある候補は、その場で調べ終える。
    fn push(&mut self, child: u32, board: &Board) -> Result<()> {
        let Overlay {
            book,
            layer,
            merge_flipped,
            ..
        } = *self.overlay;
        candidates(board, &mut |before, mv| {
            let flipped = before.flipped();
            if !layer.is_empty() {
                let keys = [before.key()?, flipped.key()?];
                if keys.iter().any(|key| layer.get(key).is_some())
                    && !book.contains(&keys[0])?
                    && !book.contains(&keys[1])?
                {
                    let found = self.overlay.find_either(&keys[0])?;
                    return found.map_or(Ok(()), |found| self.accept(child, mv, found));
                }
            }
            let candidate = |flipped| Candidate { child, mv, flipped };
            self.probes.push(before, candidate(false))?;
            if merge_flipped {
                self.probes.push(&flipped, candidate(true))?;
            }
            Ok(())
        })
    }

    /// 列の局面を引いて空にする。
    fn look_up(&mut self, on_progress: &mut dyn FnMut(usize, usize) -> Result<()>) -> Result<()> {
        self.probes.sort();
        let count = self.probes.len();
        for i in 0..count {
            if i % REPORT_INTERVAL == 0 {
                on_progress(i, count)?;
            }
            let (sort_key, candidate) = self.probes.get(i);
            let Some(mut entry) = self.overlay.book.find_sorted(sort_key)? else {
                continue;
            };
            self.overlay.add_rows(&mut entry)?;
            let flipped = candidate.flipped;
            let entry = if flipped { entry.flipped()? } else { entry };
            self.accept(candidate.child, candidate.mv, Found { entry, flipped })?;
        }
        self.probes.clear();
        Ok(())
    }

    /// 引いた局面に、指せる手として `mv` があれば親に加える。
    fn accept(&mut self, child: u32, mv: BookMove, found: Found) -> Result<()> {
        let Found { entry, flipped } = found;
        let usable = self.overlay.merge_flipped || !flipped;
        if usable && entry.rows.iter().any(|row| row.mv.parts() == mv.parts()) {
            entry.key.board()?.set_position(&mut self.position)?;
            if mv.legal(&self.position).is_some() {
                self.parents[child as usize].push(Parent { entry, mv, flipped });
            }
        }
        Ok(())
    }
}

/// `board` へ 1 手で進む局面と、その手を作る。
///
/// 二歩・行き所の無い駒・王手を放置した玉がある局面になるものは除く。打ち歩詰めなど、残りの反則は見ない。
fn candidates(board: &Board, visit: &mut dyn FnMut(&Board, BookMove) -> Result<()>) -> Result<()> {
    let (mover, defender) = (!board.turn, board.turn);
    let mut occupied = Bitboard::EMPTY;
    let mut kings = [Square::SQ_11; 2];
    for (square, piece) in Square::all().zip(&board.squares) {
        if piece.is_some() {
            occupied.set(square);
            if piece.piece_type() == PieceType::King {
                kings[piece.color() as usize] = square;
            }
        }
    }
    if attacked(board, occupied, kings[mover as usize], defender) {
        return Ok(());
    }
    let king = kings[defender as usize];
    let hand = board.hands[mover as usize];
    let mut before = *board;
    before.turn = mover;
    for to in Square::all() {
        let piece = board.squares[to.index()];
        if piece.is_none() || piece.color() != mover {
            continue;
        }
        let piece_type = piece.piece_type();
        let mut others = occupied;
        others.clear(to);
        before.squares[to.index()] = Piece::NONE;
        if !piece_type.is_promoted() && piece_type != PieceType::King {
            before.hands[mover as usize] = hand.add(piece_type);
            if !attacked(&before, others, king, mover) {
                let to = to.raw();
                visit(&before, BookMove::from_parts(MoveParts::Drop { piece_type, to }))?;
            }
        }
        let origins = [
            Some((piece_type, false)),
            piece_type.is_promoted().then(|| (piece_type.unpromote(), true)),
        ];
        for (origin, promote) in origins.into_iter().flatten() {
            // `to` へ動ける升は、`to` に置いた相手の同じ駒が利く升。
            for from in (effect(origin, defender, to, occupied) & !occupied).iter() {
                if promote {
                    let enters = depth(from, mover) < 3 || depth(to, mover) < 3;
                    if !enters || origin == PieceType::Pawn && has_pawn(&before, mover, from) {
                        continue;
                    }
                }
                let mv = BookMove::from_parts(MoveParts::Walk {
                    from: from.raw(),
                    to: to.raw(),
                    promote,
                });
                let mut occupied = others;
                occupied.set(from);
                before.squares[from.index()] = Piece::new(mover, origin);
                before.hands[mover as usize] = hand;
                if !attacked(&before, occupied, king, mover) {
                    visit(&before, mv)?;
                }
                occupied.set(to);
                let captures = captures(&before, to, defender, hand);
                // 相手の駒が `to` で利きを止めるかどうかは、駒の種類によらない。
                before.squares[to.index()] = Piece::new(defender, PieceType::Gold);
                if !attacked(&before, occupied, king, mover) {
                    for (captured, hand) in captures {
                        before.squares[to.index()] = captured;
                        before.hands[mover as usize] = hand;
                        visit(&before, mv)?;
                    }
                }
                before.squares[to.index()] = Piece::NONE;
                before.squares[from.index()] = Piece::NONE;
            }
        }
        before.squares[to.index()] = piece;
        before.hands[mover as usize] = hand;
    }
    Ok(())
}

/// `to` で取られた `owner` の駒と、取る前の相手の持ち駒。`board` の `to` は空にして渡し、`hand` は取った
/// 後の持ち駒。
fn captures(
    board: &Board,
    to: Square,
    owner: Color,
    hand: Hand,
) -> impl Iterator<Item = (Piece, Hand)> + use<> {
    let depth = depth(to, owner);
    let second_pawn = has_pawn(board, owner, to);
    let taken = PieceType::HAND_PIECES.into_iter().filter(move |&taken| hand.has(taken));
    taken.flat_map(move |taken| {
        let stuck = match taken {
            PieceType::Pawn => depth == 0 || second_pawn,
            PieceType::Lance => depth == 0,
            PieceType::Knight => depth < 2,
            _ => false,
        };
        let kinds = [(!stuck).then_some(taken), taken.promote()];
        kinds
            .into_iter()
            .flatten()
            .map(move |kind| (Piece::new(owner, kind), hand.sub(taken)))
    })
}

/// `color` から見て、一番奥の段から数えた段 (0 から)。
fn depth(square: Square, color: Color) -> usize {
    let rank = square.rank().index();
    match color {
        Color::Black => rank,
        Color::White => 8 - rank,
    }
}

/// `square` の筋に `color` の成っていない歩があるか。
fn has_pawn(board: &Board, color: Color, square: Square) -> bool {
    let file = square.index() / 9 * 9;
    board.squares[file..file + 9].contains(&Piece::new(color, PieceType::Pawn))
}

/// `square` に `by` の駒が利いているか。`occupied` は `board` の駒のある升。
fn attacked(board: &Board, occupied: Bitboard, square: Square, by: Color) -> bool {
    let near = rook_effect(square, occupied)
        | bishop_effect(square, occupied)
        | knight_effect(!by, square);
    (near & occupied).iter().any(|from| {
        let piece = board.squares[from.index()];
        piece.color() == by && effect(piece.piece_type(), by, from, occupied).contains(square)
    })
}

fn effect(piece_type: PieceType, color: Color, square: Square, occupied: Bitboard) -> Bitboard {
    match piece_type {
        PieceType::Lance => lance_effect(color, square, occupied),
        PieceType::Bishop => bishop_effect(square, occupied),
        PieceType::Rook => rook_effect(square, occupied),
        PieceType::Horse => horse_effect(square, occupied),
        PieceType::Dragon => dragon_effect(square, occupied),
        near => piece_effect(near, color, square),
    }
}
