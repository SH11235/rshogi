//! 置換表エントリー
//!
//! TTEntry: 10バイトのコンパクトなエントリ構造
//! TTData: 読み取り用のデータ構造
//!
//! # 16bitキーの採用
//! 16bit キーを使用。
//! クラスターインデックスは64bitキーの上位ビットで決定し、
//! クラスター内マッチングに下位16bitを使用する。
//! 独立一様な短縮キーの偶然一致は最大3/65536程度。並行更新による混在の確率とは異なる。
//! 手の検証は不正な着手を防ぐが、短縮キーと探索値の対応は保証しない。

use super::{GENERATION_CYCLE, GENERATION_MASK};
use crate::types::{Bound, DEPTH_ENTRY_OFFSET, Move, Value};

/// 置換表エントリー
/// 10バイト構造
#[derive(Clone, Copy, Default)]
#[repr(C)]
pub struct TTEntry {
    /// ハッシュキー下位16bit（クラスター内マッチング用）
    key16: u16,
    /// 探索深さ（DEPTH_OFFSETを引いた値）
    depth8: u8,
    /// generation(5bit) | pv(1bit) | bound(2bit)
    gen_bound8: u8,
    /// 最善手（16bit形式）
    move16: u16,
    /// 探索値
    value16: i16,
    /// 評価値
    eval16: i16,
}

// エントリサイズが10バイトであることを保証
const _: () = assert!(std::mem::size_of::<TTEntry>() == 10);

impl TTEntry {
    /// 新しい空のエントリを作成
    #[inline]
    pub const fn new() -> Self {
        Self {
            key16: 0,
            depth8: 0,
            gen_bound8: 0,
            move16: 0,
            value16: 0,
            eval16: 0,
        }
    }

    // payloadを単一wordにまとめ、探索値とbound/depthを同時に読み書きする。
    #[inline]
    pub(super) fn payload(self) -> u64 {
        self.depth8 as u64
            | ((self.gen_bound8 as u64) << 8)
            | ((self.move16 as u64) << 16)
            | ((self.value16 as u16 as u64) << 32)
            | ((self.eval16 as u16 as u64) << 48)
    }

    #[inline]
    pub(super) fn from_payload(key16: u16, payload: u64) -> Self {
        Self {
            key16,
            depth8: payload as u8,
            gen_bound8: (payload >> 8) as u8,
            move16: (payload >> 16) as u16,
            value16: (payload >> 32) as i16,
            eval16: (payload >> 48) as i16,
        }
    }

    /// エントリが使用されているか
    #[inline]
    pub fn is_occupied(&self) -> bool {
        self.depth8 != 0
    }

    /// 16bitキーを取得（クラスター内マッチング用）
    #[inline]
    pub fn key16(&self) -> u16 {
        self.key16
    }

    /// 深さを取得（DEPTH_ENTRY_OFFSETを加算）
    #[inline]
    pub fn depth(&self) -> i32 {
        self.depth8 as i32 + DEPTH_ENTRY_OFFSET
    }

    /// 保存されている生のdepth8を取得
    #[inline]
    pub fn depth8(&self) -> u8 {
        self.depth8
    }

    /// エントリを読み取る
    pub fn read(&self) -> TTData {
        // move16 はここで潰さずに生値を保持し、probe() 側の pos.to_move() で整合性検証する。
        let mv = Move::from_u16(self.move16);
        TTData {
            mv,
            value: Value::new(self.value16 as i32),
            eval: Value::new(self.eval16 as i32),
            depth: self.depth8 as i32 + DEPTH_ENTRY_OFFSET,
            bound: Bound::from_u8(self.gen_bound8 & 0x3).unwrap_or(Bound::None),
            is_pv: (self.gen_bound8 & 0x4) != 0,
        }
    }

    /// エントリに保存
    ///
    /// # 引数が多い理由
    /// この関数は探索のホットパスで頻繁に呼ばれるため、
    /// 構造体にまとめるオーバーヘッドを避けて個別の引数として渡している。
    pub fn save(
        &mut self,
        key64: u64,
        value: Value,
        is_pv: bool,
        bound: Bound,
        depth: i32,
        mv: Move,
        eval: Value,
        generation8: u8,
    ) {
        let k16 = key64 as u16;

        let had_declaration = self.move16 == Move::WIN.to_u16();
        // 宣言勝ちの値は終局マーカーと組にして扱う。
        if mv != Move::NONE || k16 != self.key16 || had_declaration {
            self.move16 = mv.to_u16();
        }

        // 上書き条件：
        // - BOUND_EXACT（確定値）
        // - 異なるキー
        // - より深い探索 or PVノード優先
        // - 古いエントリ
        let d8 = depth - DEPTH_ENTRY_OFFSET;
        if bound == Bound::Exact
            || k16 != self.key16
            || had_declaration
            || d8 + 2 * (is_pv as i32) > self.depth8 as i32 - 4
            || self.relative_age(generation8) != 0
        {
            debug_assert!(d8 > 0 && d8 < 256);

            self.key16 = k16;
            self.depth8 = d8 as u8;
            self.gen_bound8 = generation8 | ((is_pv as u8) << 2) | bound as u8;
            self.value16 = value.raw() as i16;
            self.eval16 = eval.raw() as i16;
        }
    }

    /// 現在のentryに対するpayload採用条件。move更新の有無には依存しない。
    /// 診断専用。`save` の上書き条件との一致を境界テストで検証する。
    #[cfg(feature = "tt-write-stats")]
    #[inline]
    pub(super) fn accepts_payload(
        &self,
        key: u64,
        is_pv: bool,
        bound: Bound,
        depth: i32,
        generation: u8,
    ) -> bool {
        let d8 = depth - DEPTH_ENTRY_OFFSET;
        bound == Bound::Exact
            || key as u16 != self.key16
            || self.move16 == Move::WIN.to_u16()
            || d8 + 2 * (is_pv as i32) > self.depth8 as i32 - 4
            || self.relative_age(generation) != 0
    }

    /// 相対的な世代（0 = 最新）
    #[inline]
    pub fn relative_age(&self, generation8: u8) -> u8 {
        let age = GENERATION_CYCLE
            .wrapping_add(generation8 as u16)
            .wrapping_sub(self.gen_bound8 as u16);
        (age & GENERATION_MASK) as u8
    }
}

/// 置換表から読み取ったデータ
#[derive(Clone, Copy, Debug)]
pub struct TTData {
    /// 最善手
    pub mv: Move,
    /// 探索値
    pub value: Value,
    /// 評価値
    pub eval: Value,
    /// 探索深さ
    pub depth: i32,
    /// 境界タイプ
    pub bound: Bound,
    /// PVノードかどうか
    pub is_pv: bool,
}

impl TTData {
    /// 空のデータ
    pub const EMPTY: Self = Self {
        mv: Move::NONE,
        value: Value::NONE,
        eval: Value::NONE,
        depth: DEPTH_ENTRY_OFFSET,
        bound: Bound::None,
        is_pv: false,
    };
}

impl Default for TTData {
    fn default() -> Self {
        Self::EMPTY
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_payload_roundtrip() {
        for depth8 in [0, 1, 127, 255] {
            for gen_bound8 in 0..=255 {
                for bits in [0, 1, 0x7fff, 0x8000, 0xffff] {
                    let entry = TTEntry {
                        key16: 0xabcd,
                        depth8,
                        gen_bound8,
                        move16: bits,
                        value16: bits as i16,
                        eval16: !bits as i16,
                    };
                    let decoded = TTEntry::from_payload(entry.key16(), entry.payload());
                    assert_eq!(decoded.key16, entry.key16);
                    assert_eq!(decoded.depth8, entry.depth8);
                    assert_eq!(decoded.gen_bound8, entry.gen_bound8);
                    assert_eq!(decoded.move16, entry.move16);
                    assert_eq!(decoded.value16, entry.value16);
                    assert_eq!(decoded.eval16, entry.eval16);
                }
            }
        }
    }
}
