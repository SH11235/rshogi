//! 将棋の指し手の KIF・KI2 表記と BOD 形式の局面図。
//!
//! 一般的な KIF では成駒を「成香・成桂・成銀」と綴ることも多い。
//! [`move_to_kif`] は「杏・圭・全」で出力し、[`parse_move`] は両方の綴りを受け付ける。

mod bod;
mod ki2;

use std::{error::Error, fmt};

use rshogi_core::movegen::{MoveList, generate_legal_allowing_missing_kings};
use rshogi_core::position::Position;
use rshogi_core::types::{Color, File, Move, PieceType, Rank, Square};

pub use bod::{bod_board, bod_hand, position_to_bod};
pub use ki2::{move_to_ki2, move_to_ki2_with_previous};

const FILE_NAMES: [char; 9] = ['１', '２', '３', '４', '５', '６', '７', '８', '９'];
const RANK_NAMES: [char; 9] = ['一', '二', '三', '四', '五', '六', '七', '八', '九'];

/// 駒名を返す。成香・成桂・成銀は綴り表記にする。
pub const fn piece_name(piece: PieceType) -> &'static str {
    match piece {
        PieceType::Pawn => "歩",
        PieceType::Lance => "香",
        PieceType::Knight => "桂",
        PieceType::Silver => "銀",
        PieceType::Gold => "金",
        PieceType::Bishop => "角",
        PieceType::Rook => "飛",
        PieceType::King => "玉",
        PieceType::ProPawn => "と",
        PieceType::ProLance => "成香",
        PieceType::ProKnight => "成桂",
        PieceType::ProSilver => "成銀",
        PieceType::Horse => "馬",
        PieceType::Dragon => "龍",
    }
}

fn piece_glyph(piece: PieceType) -> &'static str {
    match piece {
        PieceType::ProLance => "杏",
        PieceType::ProKnight => "圭",
        PieceType::ProSilver => "全",
        _ => piece_name(piece),
    }
}

fn turn_mark(color: Color) -> char {
    match color {
        Color::Black => '▲',
        Color::White => '△',
    }
}

fn previous_destination(pos: &Position) -> Option<Square> {
    let previous = Move::from_u16_checked(pos.state().last_move.raw())?;
    previous.is_normal().then(|| previous.to())
}

fn push_square(text: &mut String, square: Square) {
    text.push(FILE_NAMES[square.file().index()]);
    text.push(RANK_NAMES[square.rank().index()]);
}

fn moving_piece(pos: &Position, mv: Move) -> Result<PieceType, NotationError> {
    let mv = Move::from_u16_checked(mv.raw()).ok_or(NotationError::InvalidMove)?;
    if !mv.is_normal() || (mv.is_drop() && mv.is_promote()) {
        return Err(NotationError::InvalidMove);
    }
    if mv.is_drop() {
        let piece = mv.drop_piece_type();
        pos.hand(pos.side_to_move())
            .has(piece)
            .then_some(piece)
            .ok_or(NotationError::MissingHandPiece)
    } else {
        let piece = pos.piece_on(mv.from());
        piece.is_some().then(|| piece.piece_type()).ok_or(NotationError::EmptySource)
    }
}

fn has_missing_king(pos: &Position) -> Result<bool, NotationError> {
    let counts =
        [Color::Black, Color::White].map(|color| pos.pieces(color, PieceType::King).count());
    if counts.into_iter().any(|count| count > 1) {
        return Err(NotationError::MultipleKings);
    }
    Ok(counts.contains(&0))
}

fn kif_suffix(mv: Move) -> &'static str {
    if mv.is_drop() {
        "打"
    } else if mv.is_promote() {
        "成"
    } else {
        ""
    }
}

fn source_digits(square: Square) -> [char; 2] {
    [
        square.file().to_usi_char(),
        (b'1' + square.rank().index() as u8) as char,
    ]
}

/// 指し手を KIF の指し手欄に書く形式で返す。
///
/// `previous_dest` は直前の手の移動先。「同」の直後には全角空白を付ける。
/// 成香・成桂・成銀は「杏・圭・全」と書く。
/// 着手前の局面で合法な手を渡すこと。駒の動き方は検査しない。
/// 特殊手や不正な符号化、空の移動元、持駒にない駒打ちはエラーにする。
pub fn move_to_kif(
    pos: &Position,
    mv: Move,
    previous_dest: Option<Square>,
) -> Result<String, NotationError> {
    let piece = moving_piece(pos, mv)?;
    let mut text = String::new();
    if previous_dest == Some(mv.to()) {
        text.push_str("同　");
    } else {
        push_square(&mut text, mv.to());
    }
    text.push_str(piece_glyph(piece));
    text.push_str(kif_suffix(mv));
    if !mv.is_drop() {
        let [file, rank] = source_digits(mv.from());
        text.extend(['(', file, rank, ')']);
    }
    Ok(text)
}

/// 指し手の表記を処理できなかった理由。
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum NotationError {
    /// 特殊手か、不正な指し手の符号化。
    InvalidMove,
    /// 移動元に駒がない。
    EmptySource,
    /// 打つ駒が手番側の持駒にない。
    MissingHandPiece,
    /// 同じ側に玉が複数ある。
    MultipleKings,
}

impl fmt::Display for NotationError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::InvalidMove => "指し手の符号化が不正か、表記できない特殊手です",
            Self::EmptySource => "移動元に駒がありません",
            Self::MissingHandPiece => "打つ駒が手番側の持駒にありません",
            Self::MultipleKings => "同じ側に玉が複数あります",
        })
    }
}

impl Error for NotationError {}

/// 指し手の表記を読み戻せなかった理由。
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ParseMoveError {
    /// 先後の記号が無いか、局面の手番と一致しない。
    TurnMismatch,
    /// 表記に一致する合法手が無い。
    NoMatch,
    /// 表記に一致する合法手が複数ある。
    Ambiguous,
    /// 同じ側に玉が複数ある。
    MultipleKings,
}

impl fmt::Display for ParseMoveError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::TurnMismatch => "指し手の先後の記号が手番と一致しません",
            Self::NoMatch => "指し手の表記に一致する合法手がありません",
            Self::Ambiguous => "指し手の表記に一致する合法手が複数あります",
            Self::MultipleKings => "同じ側に玉が複数あります",
        })
    }
}

impl Error for ParseMoveError {}

/// 先後の記号付きの KIF または KI2 表記を合法手に読み戻す。
///
/// 移動元を省いた KIF 表記で一意に決まる手を優先する。「同」には局面の直前手を使う。
/// 移動元付きの KIF を受け取った場合は、その移動元も照合する。
/// 駒名は「成香・成桂・成銀」と「杏・圭・全」、「竜」と「龍」、「王」と「玉」を受け付ける。
/// 成る手も合法なら、KIF の移動元の直前に「不成」を書ける（例 `▲３三銀不成(34)`）。
/// 玉を省略した局面の合法手は [`generate_legal_allowing_missing_kings`] の規則に従う。
pub fn parse_move(pos: &Position, text: &str) -> Result<Move, ParseMoveError> {
    parse_move_with_previous(pos, text, previous_destination(pos))
}

/// 「同」の基準となる直前手の移動先を明示して指し手を読み戻す。
///
/// SFEN から読み込んだ局面など、局面に直前手が記録されていない場合に使う。
pub fn parse_move_with_previous(
    pos: &Position,
    text: &str,
    previous_dest: Option<Square>,
) -> Result<Move, ParseMoveError> {
    use ParseMoveError::{Ambiguous, NoMatch, TurnMismatch};

    let body = text.strip_prefix(turn_mark(pos.side_to_move())).ok_or(TurnMismatch)?;
    let (to, same, label) = parse_destination(body, previous_dest).ok_or(NoMatch)?;
    let label = label.strip_prefix('　').filter(|_| same).unwrap_or(label);
    let missing_king = has_missing_king(pos).map_err(|_| ParseMoveError::MultipleKings)?;
    let mut moves = MoveList::new();
    generate_legal_allowing_missing_kings(pos, &mut moves);
    let candidates = || {
        moves
            .iter()
            .copied()
            .filter(|mv| mv.is_normal() && mv.to() == to)
            .filter_map(|mv| moving_piece(pos, mv).ok().map(|piece| (mv, piece)))
    };
    let mut kif =
        candidates().filter_map(|(mv, piece)| matches_kif(mv, piece, label, &moves).then_some(mv));
    let first_kif = kif.next();
    let ambiguous_kif = kif.next().is_some();
    if let Some(mv) = first_kif.filter(|_| !ambiguous_kif) {
        return Ok(mv);
    }

    let mut ki2 = candidates().filter_map(|(mv, piece)| {
        let suffix = strip_piece_name(label, piece)?;
        (ki2::move_suffix(pos, mv, piece, missing_king.then_some(&moves)) == suffix).then_some(mv)
    });
    match (ki2.next(), ki2.next()) {
        (Some(mv), None) => Ok(mv),
        (Some(_), Some(_)) => Err(Ambiguous),
        _ if ambiguous_kif => Err(Ambiguous),
        _ => Err(NoMatch),
    }
}

fn parse_destination(body: &str, previous_dest: Option<Square>) -> Option<(Square, bool, &str)> {
    if let Some(label) = body.strip_prefix('同') {
        return Some((previous_dest?, true, label));
    }
    let mut chars = body.chars();
    let file = chars.next()?;
    let rank = chars.next()?;
    let file = File::ALL[FILE_NAMES.iter().position(|&name| name == file)?];
    let rank = Rank::ALL[RANK_NAMES.iter().position(|&name| name == rank)?];
    Some((Square::new(file, rank), false, chars.as_str()))
}

fn strip_piece_name(label: &str, piece: PieceType) -> Option<&str> {
    label.strip_prefix(piece_name(piece)).or_else(|| {
        label.strip_prefix(match piece {
            PieceType::Dragon => "竜",
            PieceType::King => "王",
            _ => piece_glyph(piece),
        })
    })
}

fn matches_kif(mv: Move, piece: PieceType, label: &str, legal_moves: &MoveList) -> bool {
    let Some(rest) =
        strip_piece_name(label, piece).and_then(|rest| rest.strip_prefix(kif_suffix(mv)))
    else {
        return false;
    };
    if rest.is_empty() {
        return true;
    }
    if mv.is_drop() {
        return false;
    }
    let rest = if let Some(source) = rest.strip_prefix("不成") {
        let promoted = Move::new_move(mv.from(), mv.to(), true);
        if mv.is_promote() || !legal_moves.iter().any(|candidate| candidate.raw() == promoted.raw())
        {
            return false;
        }
        source
    } else {
        rest
    };
    let [file, rank] = source_digits(mv.from());
    rest.bytes().eq([b'(', file as u8, rank as u8, b')'])
}
