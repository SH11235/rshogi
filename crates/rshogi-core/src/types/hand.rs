//! 手駒（Hand）
//!
//! 先後の区別は `Color` 側で管理し、この型では「ある一方の手番が持っている手駒枚数」のみを表現する。

use super::PieceType;

/// 手駒（32bit packed）
///
/// ビット配置:
/// - bit 0-4:   歩 (5bit, 最大18枚)
/// - bit 5-7:   香 (3bit, 最大4枚)
/// - bit 8-10:  桂 (3bit, 最大4枚)
/// - bit 11-13: 銀 (3bit, 最大4枚)
/// - bit 14-16: 金 (3bit, 最大4枚)
/// - bit 17-18: 角 (2bit, 最大2枚)
/// - bit 19-20: 飛 (2bit, 最大2枚)
///
/// 玉および成駒は手駒にならない前提であり、この型では管理しない。
/// `count` / `add` / `sub` / `set` に渡す駒種は、手駒になりうるもの（歩〜飛）のみとする。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
#[repr(transparent)]
pub struct Hand(u32);

/// 駒種ごとのビット位置とマスク。手駒にならない駒種は (0, 0)。
static SHIFT_MASK: [(u8, u8); 16] = {
    let mut table = [(0, 0); 16];
    table[PieceType::Pawn as usize] = (Hand::PAWN_SHIFT, Hand::PAWN_MASK);
    table[PieceType::Lance as usize] = (Hand::LANCE_SHIFT, Hand::LANCE_MASK);
    table[PieceType::Knight as usize] = (Hand::KNIGHT_SHIFT, Hand::KNIGHT_MASK);
    table[PieceType::Silver as usize] = (Hand::SILVER_SHIFT, Hand::SILVER_MASK);
    table[PieceType::Gold as usize] = (Hand::GOLD_SHIFT, Hand::GOLD_MASK);
    table[PieceType::Bishop as usize] = (Hand::BISHOP_SHIFT, Hand::BISHOP_MASK);
    table[PieceType::Rook as usize] = (Hand::ROOK_SHIFT, Hand::ROOK_MASK);
    table
};

impl Hand {
    /// 空の手駒
    pub const EMPTY: Hand = Hand(0);

    // ビットシフト・マスク定数
    const PAWN_SHIFT: u8 = 0;
    const PAWN_MASK: u8 = 0x1F; // 5bit (最大18枚)
    const LANCE_SHIFT: u8 = 5;
    const LANCE_MASK: u8 = 0x07; // 3bit (最大4枚)
    const KNIGHT_SHIFT: u8 = 8;
    const KNIGHT_MASK: u8 = 0x07;
    const SILVER_SHIFT: u8 = 11;
    const SILVER_MASK: u8 = 0x07;
    const GOLD_SHIFT: u8 = 14;
    const GOLD_MASK: u8 = 0x07;
    const BISHOP_SHIFT: u8 = 17;
    const BISHOP_MASK: u8 = 0x03; // 2bit (最大2枚)
    const ROOK_SHIFT: u8 = 19;
    const ROOK_MASK: u8 = 0x03;

    /// 指定駒種の枚数を取得
    #[inline]
    pub const fn count(self, pt: PieceType) -> u32 {
        let (shift, mask) = Self::shift_mask(pt);
        (self.0 >> shift) & mask
    }

    /// 指定駒種を持っているか
    #[inline]
    pub const fn has(self, pt: PieceType) -> bool {
        self.count(pt) > 0
    }

    /// 1枚追加
    #[inline]
    pub const fn add(self, pt: PieceType) -> Hand {
        let (shift, _) = Self::shift_mask(pt);
        Hand(self.0 + (1 << shift))
    }

    /// 1枚減らす
    #[inline]
    pub const fn sub(self, pt: PieceType) -> Hand {
        let (shift, _) = Self::shift_mask(pt);
        debug_assert!(self.has(pt));
        Hand(self.0 - (1 << shift))
    }

    /// 指定枚数をセット
    #[inline]
    pub const fn set(self, pt: PieceType, count: u32) -> Hand {
        let (shift, mask) = Self::shift_mask(pt);
        Hand((self.0 & !(mask << shift)) | ((count & mask) << shift))
    }

    /// 優等局面判定: self >= other（全ての駒種で自分以上）
    #[inline]
    pub const fn is_superior_or_equal(self, other: Hand) -> bool {
        self.count(PieceType::Pawn) >= other.count(PieceType::Pawn)
            && self.count(PieceType::Lance) >= other.count(PieceType::Lance)
            && self.count(PieceType::Knight) >= other.count(PieceType::Knight)
            && self.count(PieceType::Silver) >= other.count(PieceType::Silver)
            && self.count(PieceType::Gold) >= other.count(PieceType::Gold)
            && self.count(PieceType::Bishop) >= other.count(PieceType::Bishop)
            && self.count(PieceType::Rook) >= other.count(PieceType::Rook)
    }

    /// 空かどうか
    #[inline]
    pub const fn is_empty(self) -> bool {
        self.0 == 0
    }

    /// 内部値を取得
    #[inline]
    pub const fn raw(self) -> u32 {
        self.0
    }

    /// 内部値から生成
    #[inline]
    pub const fn from_raw(raw: u32) -> Hand {
        Hand(raw)
    }

    /// 駒種ごとのビット位置とマスクを返す（内部用）。
    ///
    /// 玉および成駒に対しては (0, 0) を返す（手駒としては扱わない）ため、
    /// 公開メソッドからそれらを渡さないことが前提となる。
    // 駒種は局面ごとにばらつくので、分岐表の飛び先が当たらない。表引きにして分岐をなくす。
    #[inline(always)]
    const fn shift_mask(pt: PieceType) -> (u32, u32) {
        let (shift, mask) = SHIFT_MASK[pt as usize & 15];
        (shift as u32, mask as u32)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_hand_is_superior_or_equal() {
        let hand1 = Hand::EMPTY.add(PieceType::Pawn).add(PieceType::Pawn);
        let hand2 = Hand::EMPTY.add(PieceType::Pawn);

        assert!(hand1.is_superior_or_equal(hand2));
        assert!(!hand2.is_superior_or_equal(hand1));

        // 等しい場合
        assert!(hand1.is_superior_or_equal(hand1));

        // 異なる駒種を比較
        let hand3 = Hand::EMPTY.add(PieceType::Rook);
        assert!(!hand1.is_superior_or_equal(hand3));
        assert!(!hand3.is_superior_or_equal(hand1));
    }
    #[test]
    fn hand_fields_are_independent_for_every_piece_and_count() {
        let layout = [
            (PieceType::Pawn, 0, 18),
            (PieceType::Lance, 5, 4),
            (PieceType::Knight, 8, 4),
            (PieceType::Silver, 11, 4),
            (PieceType::Gold, 14, 4),
            (PieceType::Bishop, 17, 2),
            (PieceType::Rook, 19, 2),
        ];
        for (pt, shift, max) in layout {
            let mut hand = Hand::EMPTY;
            for count in 0..=max {
                assert_eq!(hand.raw(), count << shift, "{pt:?}");
                for (other, _, _) in layout {
                    assert_eq!(hand.count(other), if other == pt { count } else { 0 });
                }
                assert_eq!(Hand::EMPTY.set(pt, count), hand);
                if count > 0 {
                    assert_eq!(hand.sub(pt).add(pt), hand);
                }
                hand = hand.add(pt);
            }
        }
        for pt in [PieceType::King, PieceType::ProPawn, PieceType::Dragon] {
            assert_eq!(Hand::from_raw(u32::MAX).count(pt), 0);
        }
    }
}
