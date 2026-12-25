//! HalfKaHmMerged^ 特徴量
//!
//! Half-Mirror King + All pieces (coalesced)
//!
//! 主な特徴:
//! - キングバケット: 45バケット（Half-Mirror: 9段 × 5筋）
//! - 入力次元: 73,305 (BASE: 45×1629)
//!
//! 注意: nnue-pytorchのcoalesce済みモデル専用。
//! Factorizationの重みはBase側に畳み込み済みのため、推論時はBaseのみで計算する。

use super::Feature;
use super::TriggerEvent;
use crate::nnue::accumulator::{DirtyPiece, IndexList, MAX_ACTIVE_FEATURES, MAX_CHANGED_FEATURES};
use crate::nnue::bona_piece::BonaPiece;
use crate::nnue::bona_piece_halfka_hm_merged::{
    halfka_index, is_hm_mirror, king_bucket, pack_bonapiece,
};
use crate::nnue::constants::HALFKA_HM_DIMENSIONS;
use crate::nnue::piece_list::PieceNumber;
use crate::position::Position;
use crate::types::{Color, Square};

/// HalfKaHmMerged^ 特徴量
///
/// キングバケット（Half-Mirror）とFactorizationを組み合わせた特徴量。
/// 自玉が動いた場合にアキュムレータの全計算が必要になる。
pub struct HalfKaHmMerged;

impl Feature for HalfKaHmMerged {
    /// 特徴量の次元数: BASE (45×1629) = 73,305
    const DIMENSIONS: usize = HALFKA_HM_DIMENSIONS;

    /// 同時にアクティブになる最大数（初期局面での値）
    ///
    /// 初期局面（手駒なし）: 盤上38駒 + 両王2 = 40
    /// 手駒がある場合: 40 + 手駒枚数（各手駒が1特徴量ずつ追加される）
    ///
    /// 例: 歩3枚を持っている場合 → 「歩1枚目」「歩2枚目」「歩3枚目」の3特徴量
    ///
    /// 実際のIndexListは`MAX_ACTIVE_FEATURES = 54`を使用し、安全マージンを持つ。
    const MAX_ACTIVE: usize = 40;

    /// 自玉が動いた場合に全計算
    const REFRESH_TRIGGER: TriggerEvent = TriggerEvent::FriendKingMoved;

    /// アクティブな特徴量インデックスを追記
    ///
    /// PieceList の全40エントリを走査（玉含む）。
    /// coalesce 済みモデル専用のため、Factor 特徴量は追加しない。
    #[inline]
    fn append_active_indices(
        pos: &Position,
        perspective: Color,
        active: &mut IndexList<MAX_ACTIVE_FEATURES>,
    ) {
        let king_sq = pos.king_square(perspective);
        let kb = king_bucket(king_sq, perspective);
        let hm_mirror = is_hm_mirror(king_sq, perspective);

        let pieces = if perspective == Color::Black {
            pos.piece_list().piece_list_fb()
        } else {
            pos.piece_list().piece_list_fw()
        };

        active.extend(
            pieces[..PieceNumber::NB]
                .iter()
                .filter(|bp| **bp != BonaPiece::ZERO)
                .map(|bp| halfka_index(kb, pack_bonapiece(*bp, hm_mirror))),
        );
    }

    /// 変化した特徴量インデックスを追記
    ///
    /// DirtyPiece の ExtBonaPiece を直接使用し pack_bonapiece を適用。
    #[inline]
    fn append_changed_indices(
        dirty_piece: &DirtyPiece,
        perspective: Color,
        king_sq: Square,
        removed: &mut IndexList<MAX_CHANGED_FEATURES>,
        added: &mut IndexList<MAX_CHANGED_FEATURES>,
    ) {
        let kb = king_bucket(king_sq, perspective);
        let hm_mirror = is_hm_mirror(king_sq, perspective);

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
                    (bp != BonaPiece::ZERO).then(|| halfka_index(kb, pack_bonapiece(bp, hm_mirror)))
                };
                (index(old_bp), index(new_bp))
            }),
        );
    }
}
