use rshogi_core::position::Position;
use rshogi_core::types::{Color, File, PieceType, Rank, Square};

use crate::{RANK_NAMES, piece_glyph};

const BORDER: &str = "+---------------------------+";

/// 後手・先手の持駒、盤、後手番の表示を BOD 形式で返す。末尾に改行は付けない。
pub fn position_to_bod(pos: &Position) -> String {
    let white = bod_hand(pos, Color::White);
    let board = bod_board(pos);
    let black = bod_hand(pos, Color::Black);
    let turn = if pos.side_to_move() == Color::White {
        "\n後手番"
    } else {
        ""
    };
    format!("後手の持駒：{white}\n{board}\n先手の持駒：{black}{turn}")
}

/// BOD の筋見出しと盤の罫線・マスを返す。末尾に改行は付けない。
pub fn bod_board(pos: &Position) -> String {
    let mut text = format!("  ９ ８ ７ ６ ５ ４ ３ ２ １\n{BORDER}\n");
    for (rank, name) in Rank::ALL.into_iter().zip(RANK_NAMES) {
        text.push('|');
        for file in File::ALL.into_iter().rev() {
            let piece = pos.piece_on(Square::new(file, rank));
            if piece.is_none() {
                text.push_str(" ・");
            } else {
                text.push(if piece.color() == Color::White {
                    'v'
                } else {
                    ' '
                });
                text.push_str(piece_glyph(piece.piece_type()));
            }
        }
        text.extend(['|', name, '\n']);
    }
    text.push_str(BORDER);
    text
}

/// BOD の持駒欄の値を返す。駒種間は全角空白で区切る。持駒が無ければ「なし」を返す。
pub fn bod_hand(pos: &Position, color: Color) -> String {
    const ORDER: [PieceType; 7] = [
        PieceType::Rook,
        PieceType::Bishop,
        PieceType::Gold,
        PieceType::Silver,
        PieceType::Knight,
        PieceType::Lance,
        PieceType::Pawn,
    ];
    let hand = pos.hand(color);
    let mut text = String::new();
    for piece in ORDER {
        let count = hand.count(piece);
        if count == 0 {
            continue;
        }
        if !text.is_empty() {
            text.push('　');
        }
        text.push_str(piece_glyph(piece));
        if count > 1 {
            push_count(&mut text, count);
        }
    }
    if text.is_empty() {
        text.push_str("なし");
    }
    text
}

fn push_count(text: &mut String, count: u32) {
    if count >= 10 {
        text.push('十');
    }
    let units = (count % 10) as usize;
    if units != 0 {
        text.push(RANK_NAMES[units - 1]);
    }
}
