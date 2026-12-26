//! HalfKP 特徴量
//!
//! 自玉位置×駒配置（BonaPiece）の組み合わせで特徴量を表現する。
//! 自玉の位置と両軍の玉以外の駒を組み合わせる。

use super::Feature;
use super::TriggerEvent;
use crate::nnue::accumulator::{DirtyPiece, IndexList, MAX_ACTIVE_FEATURES, MAX_CHANGED_FEATURES};
use crate::nnue::bona_piece::{BonaPiece, FE_END, halfkp_index};
use crate::nnue::piece_list::PieceNumber;
use crate::position::Position;
use crate::types::{Color, Square};

/// `HalfKP<Friend>` 特徴量
///
/// 自玉位置×駒配置（BonaPiece）の組み合わせで特徴量を表現する。
/// 自玉が動いた場合にアキュムレータの全計算が必要になる。
pub struct HalfKP;

impl Feature for HalfKP {
    /// 特徴量の次元数: 81（玉の位置）× FE_END（BonaPiece数）
    const DIMENSIONS: usize = 81 * FE_END;

    /// 同時にアクティブになる最大数: 盤上38駒（玉除く）+ 手駒14 = 52
    const MAX_ACTIVE: usize = 52;

    /// 自玉が動いた場合に全計算
    const REFRESH_TRIGGER: TriggerEvent = TriggerEvent::FriendKingMoved;

    /// アクティブな特徴量インデックスを追記
    ///
    /// PieceList を1回走査して全特徴量を生成する（玉除外）。
    #[inline]
    fn append_active_indices(
        pos: &Position,
        perspective: Color,
        active: &mut IndexList<MAX_ACTIVE_FEATURES>,
    ) {
        let raw_king_sq = pos.king_square(perspective);
        let king_sq = if perspective == Color::Black {
            raw_king_sq
        } else {
            raw_king_sq.inverse()
        };

        // PieceList の 0..KING 番目を走査（玉除外）
        let pieces = if perspective == Color::Black {
            pos.piece_list().piece_list_fb()
        } else {
            pos.piece_list().piece_list_fw()
        };

        active.extend(
            pieces[..PieceNumber::KING as usize]
                .iter()
                .filter(|bp| **bp != BonaPiece::ZERO)
                .map(|bp| halfkp_index(king_sq, *bp)),
        );
    }

    /// 変化した特徴量インデックスを追記
    ///
    /// DirtyPiece の ExtBonaPiece を直接使用する。
    /// HalfKP では King の BonaPiece は FE_END 以上なので自動的にフィルタされる。
    #[inline]
    fn append_changed_indices(
        dirty_piece: &DirtyPiece,
        perspective: Color,
        king_sq: Square,
        removed: &mut IndexList<MAX_CHANGED_FEATURES>,
        added: &mut IndexList<MAX_CHANGED_FEATURES>,
    ) {
        let king_sq = if perspective == Color::Black {
            king_sq
        } else {
            king_sq.inverse()
        };

        removed.extend_pairs(
            added,
            (0..dirty_piece.dirty_num as usize).map(|i| {
                let cp = &dirty_piece.changed_piece[i];
                let (old_bp, new_bp) = if perspective == Color::Black {
                    (cp.old_piece.fb, cp.new_piece.fb)
                } else {
                    (cp.old_piece.fw, cp.new_piece.fw)
                };
                let index = |bp: BonaPiece| {
                    (bp != BonaPiece::ZERO && (bp.value() as usize) < FE_END)
                        .then(|| halfkp_index(king_sq, bp))
                };
                (index(old_bp), index(new_bp))
            }),
        );
    }
}
