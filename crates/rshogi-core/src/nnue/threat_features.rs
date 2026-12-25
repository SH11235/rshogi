//! Threat 特徴量
//!
//! 盤上の駒の攻撃関係（threat pair）を NNUE 特徴量として列挙する。
//! 各 pair は `(attacker_side, attacker_class, attacked_side, attacked_class, from_sq, to_sq)`
//! の 6 要素で一意に決まる。
//!
//! # クロスリポジトリ契約
//!
//! 本モジュールが定義する定数・構造・正規化方式は、学習側 (bullet-shogi) と
//! 推論側 (rshogi) で**完全に一致させる必要がある**。両者の不一致は学習済み
//! quantised.bin の互換性を破壊するため、変更時は両リポジトリの実装と
//! Golden Forward cross-validation テスト ([`verify-nnue` skill]) で必ず
//! 確認すること。
//!
//! - [`ThreatClass`] enum の順序: `id 0..=8` に依存した weight 配置
//! - [`ATTACKS_PER_COLOR`] の値: `THREAT_DIMENSIONS` の計算根拠
//! - [`super::threat_exclusion::is_excluded`] の判定: profile 別 weight 配置の決定
//! - [`Square::raw`] 値の座標対応: `raw = file * 9 + rank`
//!   (file: 0=1筋..8=9筋, rank: 0=1段..8=9段)
//!
//! [`verify-nnue` skill]: https://github.com/SH11235/rshogi/tree/main/.claude/skills/verify-nnue
//!
//! # ThreatClass (King 除外、9 family)
//!
//! | id | name | 含まれる PieceType |
//! |----|------|--------------------|
//! | 0  | Pawn      | Pawn |
//! | 1  | Lance     | Lance |
//! | 2  | Knight    | Knight |
//! | 3  | Silver    | Silver |
//! | 4  | GoldLike  | Gold, ProPawn, ProLance, ProKnight, ProSilver |
//! | 5  | Bishop    | Bishop |
//! | 6  | Rook      | Rook |
//! | 7  | Horse     | Horse |
//! | 8  | Dragon    | Dragon |
//!
//! 除外: attacker = King, attacked = King (King は ThreatClass を持たない)
//!
//! # attacks_per_color
//!
//! 各 class の駒が空盤面上の全 81 マスに置かれた場合の攻撃先マス数の合計
//! (先手基準。後手は視点変換で対称)。[`ATTACKS_PER_COLOR`] 定数として保持。
//!
//! | id | class | attacks_per_color |
//! |----|-------|------------------:|
//! | 0  | Pawn      |    72 |
//! | 1  | Lance     |   324 |
//! | 2  | Knight    |   112 |
//! | 3  | Silver    |   328 |
//! | 4  | GoldLike  |   416 |
//! | 5  | Bishop    |   816 |
//! | 6  | Rook      | 1,296 |
//! | 7  | Horse     | 1,104 |
//! | 8  | Dragon    | 1,552 |
//! | **合計** | | **6,020** |
//!
//! # THREAT_DIMENSIONS (profile 0, default)
//!
//! ```text
//! 2 (attacker_side) × 9 (attacker_class) × 2 (attacked_side) × 9 (attacked_class) × ATTACKS_PER_COLOR[ac]
//!     = 36 × 6,020
//!     = 216,720
//! ```
//!
//! Profile 1 (same-class) は 192,640、profile 2 (same-class-major-pawn) は 173,568、
//! profile 3 (step-attacker) は 33,408 (= 36 × (72+112+328+416)、attacker が
//! 歩桂銀金のみ)、profile 10 (cross-side) は 96,320。詳細は [`super::threat_exclusion`] を参照。
//!
//! # index 構造
//!
//! ```text
//! oriented_color = attacker_color ^ perspective         // perspective swap
//! attack_pattern = attack_pattern_id(attacker_class, oriented_color)
//!
//! threat_index =
//!     pair_base[attacker_side][attacker_class][attacked_side][attacked_class]
//!   + attack_offset[attack_pattern][from_sq_n][to_sq_n]
//! ```
//!
//! ## 用語
//!
//! - `attacker_side`: 0 = perspective side (friend), 1 = opposite side (enemy)
//!   - 「現在手番基準の stm/nstm」ではなく、accumulator の perspective から見た
//!     friend/enemy。差分更新は perspective ごとに行うため、手番反転で side
//!     ラベルが全反転しない
//! - `attacked_side`: 同上
//! - `from_sq_n` / `to_sq_n`: 視点変換後の Square。compact-direct 以外はさらに Half-Mirror を適用
//! - `attack_pattern`: 方向性駒では色別、非方向性駒では色不問
//!
//! ## attack_pattern (14 エントリ)
//!
//! - **非方向性駒** (Bishop, Rook, Horse, Dragon): 色不問で同一 LUT (4 エントリ)
//! - **方向性駒** (Pawn, Lance, Knight, Silver, GoldLike): 色別 LUT
//!   (5 種 × 2 色 = 10 エントリ)
//!
//! 方向性駒は攻撃方向が駒色に依存する。perspective 基準正規化後の駒色
//! (`oriented_color`) を attack LUT のキーに含める
//! 設計を採用している。THREAT_DIMENSIONS は影響を受けず、index 空間は同一。
//!
//! ## 正規化
//!
//! HalfKaHmMerged と同じ perspective 基準で正規化する:
//!
//! ```text
//! 1. Perspective 基準正規化:
//!    sq_n = if perspective == White { sq.inverse() } else { sq }
//!
//! 2. Half-Mirror (perspective の王の筋で判定):
//!    hm = threat_mirror(king_sq, perspective)
//!    sq_final = if hm { sq_n.mirror() } else { sq_n }
//! ```
//!
//! - from_sq と to_sq の両方に同じ perspective 変換を適用 (相対位置が保存される)
//! - 駒色は perspective で swap: `oriented_color = attacker_color ^ perspective`
//! - orient 後のマスと oriented_color を使って色別 attack LUT を引く
//! - compact-direct は上記の第 2 段階を省く。ベース FT の種類には依存しない。
//!
//! ## pair_base テーブル
//!
//! 展開順序: `attacker_side → attacker_class → attacked_side → attacked_class`
//!
//! - 各 pair の要素数 = `ATTACKS_PER_COLOR[attacker_class]`
//! - flat index: `as * 162 + ac * 18 + ds * 9 + dc` (162 = 9*18, 18 = 2*9)
//! - `pair_base[i]` = 前の pair までの累積和
//! - profile による除外 pair は sentinel `EXCLUDED_PAIR_BASE` を持ち、
//!   累積和計算時にスキップされる ([`super::threat_exclusion`] 参照)
//!
//! ## attack_offset テーブル
//!
//! 各 attack pattern について、空盤面上の利きを攻撃元・攻撃先の Square raw 値の昇順で
//! 並べたときの 0-indexed 番号を格納する。攻撃元より前のマスの攻撃数と、その攻撃元での
//! 攻撃先の順位を加えた値になる。空盤面で利きがない組は `u16::MAX` で表す。
//!
//! **重要 — 静的テーブルと実盤面の使い分け**:
//!
//! - **index テーブル生成 (`attack_offset`) は空盤面上の利き** を使う。
//!   実盤面の occupied は無視し、静的テーブルとして事前計算可能にする
//! - **active な threat pair の列挙** には実盤面の occupied を使う。
//!   `attackers_to_occ(sq, occupied)` で実際に発生している threat を取り出す
//!
//! スライダー駒 (Lance, Bishop, Rook, Horse, Dragon) では index と active 列挙で
//! 異なる利きを参照する点に注意。

#[cfg(all(feature = "nnue-threat", any(test, feature = "layerstack-arch")))]
use crate::bitboard::{BISHOP_STEP, ROOK_STEP, king_effect, lance_step_effect};
use crate::bitboard::{
    Bitboard, bishop_effect, dragon_effect, gold_effect, horse_effect, knight_effect, lance_effect,
    pawn_effect, rook_effect, silver_effect,
};
#[cfg(feature = "nnue-threat")]
use crate::position::Position;
#[cfg(feature = "nnue-threat")]
use crate::types::Piece;
use crate::types::{Color, PieceType, Square};

use super::accumulator::DirtyPiece;
#[cfg(feature = "nnue-threat")]
use super::accumulator::IndexList;
#[cfg(feature = "nnue-threat")]
use super::bona_piece::BonaPiece;
use super::bona_piece_halfka_hm_merged::{E_KING, F_KING};
#[cfg(feature = "nnue-threat")]
use super::stats::{count_threat_diff, count_threat_full};
#[cfg(feature = "nnue-threat")]
use super::threat_exclusion;

use std::sync::LazyLock;

#[cfg(feature = "nnue-threat")]
const THREAT_HALF_MIRROR: bool = !cfg!(feature = "threat-profile-compact-direct");

/// ベース FT の左右反転とは独立に、Threat の座標系を決める。
#[cfg(feature = "nnue-threat")]
#[inline]
fn threat_mirror(king: Square, perspective: Color) -> bool {
    THREAT_HALF_MIRROR && super::bona_piece_halfka_hm_merged::is_hm_mirror(king, perspective)
}

// =============================================================================
// 定数
// =============================================================================

/// Threat の総特徴量次元数 (profile 依存)
///
/// Profile 0 (full): 216,720
/// Profile 1 (same-class): 192,640
/// Profile 2 (same-class-major-pawn): 173,568
/// Profile 10 (cross-side): 96,320
#[cfg(feature = "nnue-threat")]
pub const THREAT_DIMENSIONS: usize = PAIR_DATA.1;

/// ThreatClass の数（King 除外）
pub const NUM_THREAT_CLASSES: usize = 9;

/// changed threat features の最大数（差分更新用）
#[cfg(feature = "nnue-threat")]
pub const MAX_CHANGED_THREAT_FEATURES: usize = 192;

// =============================================================================
// Refresh 判定 (threat_mirror ベース)
// =============================================================================

/// Threat 差分更新を諦めて full rebuild すべきかを判定する
///
/// 判定式:
/// ```text
/// needs_threat_refresh(perspective) =
///     threat_mirror(prev_king_sq[perspective], perspective)
///  != threat_mirror(curr_king_sq[perspective], perspective)
/// ```
///
/// `append_changed_threat_indices` は king_sq を `threat_mirror` 判定にしか使わない
/// ため、HM mirror 境界を跨がない限り king 移動があっても差分更新で正しく計算できる。
///
/// compact-direct では玉の位置にかかわらず左右反転がなく、この理由での再構築は不要。
///
/// # 引数
/// - `dirty_piece`: 直前の do_move で発生した DirtyPiece
/// - `curr_king_sq`: 現在 (after) の perspective 側の玉位置
/// - `perspective`: 視点
///
/// # 戻り値
/// - true: refresh (full rebuild) が必要
/// - false: append_changed_threat_indices で差分更新可能
#[cfg(feature = "nnue-threat")]
pub fn needs_threat_refresh(
    dirty_piece: &DirtyPiece,
    curr_king_sq: Square,
    perspective: Color,
) -> bool {
    // 玉が動いていなければ HM mirror は不変 → refresh 不要
    if !THREAT_HALF_MIRROR || !dirty_piece.king_moved[perspective as usize] {
        return false;
    }
    // 玉が動いた場合、dirty_piece から prev king sq を取り出す
    let prev_king_sq = match extract_prev_king_sq(dirty_piece, perspective) {
        Some(sq) => sq,
        // 予期しないケース: king_moved=true だが dirty_piece から prev king sq を
        // 取り出せなかった。安全側で refresh する (correctness 優先)。
        None => return true,
    };
    // HM mirror 境界を跨いだかどうかを判定
    threat_mirror(prev_king_sq, perspective) != threat_mirror(curr_king_sq, perspective)
}

/// `DirtyPiece` から perspective 側の玉の移動前 sq を抽出する
///
/// `changed_piece` の `old_piece.fb` を走査し、F_KING (perspective=Black) または
/// E_KING (perspective=White) 範囲にある駒を探す。
///
/// # 補足
/// `fb` は Black 視点の BonaPiece encoding で、king は絶対 sq で格納される
/// (`F_KING + sq.index()` または `E_KING + sq.index()`)。
/// - perspective=Black → 自玉 = 先手玉 = F_KING 範囲
/// - perspective=White → 自玉 = 後手玉 = E_KING 範囲 (Black 視点で enemy)
pub(crate) fn extract_prev_king_sq(dirty_piece: &DirtyPiece, perspective: Color) -> Option<Square> {
    let king_base = match perspective {
        Color::Black => F_KING,
        Color::White => E_KING,
    };
    for i in 0..dirty_piece.dirty_num as usize {
        let v = dirty_piece.changed_piece[i].old_piece.fb.value() as usize;
        if (king_base..king_base + 81).contains(&v) {
            return Square::from_u8((v - king_base) as u8);
        }
    }
    None
}

// =============================================================================
// ThreatClass
// =============================================================================

/// Threat 駒種分類（King 除外、9 family）
///
/// 順序はクロスリポジトリ契約で固定 (bullet-shogi と一致必須、module doc 参照)。
/// 変更すると学習済みモデルの weight 配置と互換性が破壊される。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum ThreatClass {
    Pawn = 0,
    Lance = 1,
    Knight = 2,
    Silver = 3,
    GoldLike = 4,
    Bishop = 5,
    Rook = 6,
    Horse = 7,
    Dragon = 8,
}

/// 全 ThreatClass を index 順に列挙した配列
const ALL_THREAT_CLASSES: [ThreatClass; NUM_THREAT_CLASSES] = [
    ThreatClass::Pawn,
    ThreatClass::Lance,
    ThreatClass::Knight,
    ThreatClass::Silver,
    ThreatClass::GoldLike,
    ThreatClass::Bishop,
    ThreatClass::Rook,
    ThreatClass::Horse,
    ThreatClass::Dragon,
];

impl ThreatClass {
    /// PieceType から ThreatClass への変換。King は None。
    #[inline]
    pub fn from_piece_type(pt: PieceType) -> Option<Self> {
        // Threat の列挙の内側で呼ぶので、駒種ごとの分岐を作らないように表で引く。
        // 表は 16 要素なので、& 15 で添字が必ず範囲内に収まる。
        const TABLE: [Option<ThreatClass>; 16] = {
            let mut table = [None; 16];
            table[PieceType::Pawn as usize] = Some(ThreatClass::Pawn);
            table[PieceType::Lance as usize] = Some(ThreatClass::Lance);
            table[PieceType::Knight as usize] = Some(ThreatClass::Knight);
            table[PieceType::Silver as usize] = Some(ThreatClass::Silver);
            table[PieceType::Gold as usize] = Some(ThreatClass::GoldLike);
            table[PieceType::ProPawn as usize] = Some(ThreatClass::GoldLike);
            table[PieceType::ProLance as usize] = Some(ThreatClass::GoldLike);
            table[PieceType::ProKnight as usize] = Some(ThreatClass::GoldLike);
            table[PieceType::ProSilver as usize] = Some(ThreatClass::GoldLike);
            table[PieceType::Bishop as usize] = Some(ThreatClass::Bishop);
            table[PieceType::Rook as usize] = Some(ThreatClass::Rook);
            table[PieceType::Horse as usize] = Some(ThreatClass::Horse);
            table[PieceType::Dragon as usize] = Some(ThreatClass::Dragon);
            table
        };
        TABLE[pt as usize & 15]
    }
}

// =============================================================================
// 各クラスの空盤面利き数 (per color)
// =============================================================================

/// 各 ThreatClass の attacks_per_color
pub(crate) const ATTACKS_PER_COLOR: [usize; NUM_THREAT_CLASSES] = [
    72,   // Pawn
    324,  // Lance
    112,  // Knight
    328,  // Silver
    416,  // GoldLike
    816,  // Bishop
    1296, // Rook
    1104, // Horse
    1552, // Dragon
];

// =============================================================================
// pair_base テーブル (board Threat 専用)
// =============================================================================

/// pair_base[attacker_side][attacker_class][attacked_side][attacked_class]
/// flat index: as * 162 + ac * 18 + ds * 9 + dc
#[cfg(feature = "nnue-threat")]
const NUM_PAIRS: usize = 2 * NUM_THREAT_CLASSES * 2 * NUM_THREAT_CLASSES; // 324

/// 除外された pair の sentinel 値
#[cfg(feature = "nnue-threat")]
const EXCLUDED_PAIR_BASE: usize = usize::MAX;

/// pair_base テーブルと THREAT_DIMENSIONS を構築
///
/// 除外された pair は `EXCLUDED_PAIR_BASE` (sentinel) が格納され、
/// 累積和からスキップされる。戻り値の .1 が THREAT_DIMENSIONS。
#[cfg(feature = "nnue-threat")]
const fn build_pair_base() -> ([usize; NUM_PAIRS], usize) {
    let mut table = [0usize; NUM_PAIRS];
    let mut cumulative = 0usize;
    let mut attacker_side = 0usize;
    while attacker_side < 2 {
        let mut ac = 0usize;
        while ac < NUM_THREAT_CLASSES {
            let mut ds = 0usize;
            while ds < 2 {
                let mut dc = 0usize;
                while dc < NUM_THREAT_CLASSES {
                    let idx = attacker_side * 162 + ac * 18 + ds * 9 + dc;
                    if threat_exclusion::is_excluded(attacker_side, ac, ds, dc) {
                        table[idx] = EXCLUDED_PAIR_BASE;
                    } else {
                        table[idx] = cumulative;
                        cumulative += ATTACKS_PER_COLOR[ac];
                    }
                    dc += 1;
                }
                ds += 1;
            }
            ac += 1;
        }
        attacker_side += 1;
    }
    (table, cumulative)
}

/// pair_base テーブルと THREAT_DIMENSIONS (compile-time 計算)
#[cfg(feature = "nnue-threat")]
const PAIR_DATA: ([usize; NUM_PAIRS], usize) = build_pair_base();

#[cfg(feature = "nnue-threat")]
static PAIR_BASE: [usize; NUM_PAIRS] = PAIR_DATA.0;

// 除外のない profile ではホットパスの sentinel 判定をコンパイル時に除く。
#[cfg(feature = "nnue-threat")]
const HAS_EXCLUDED_PAIRS: bool = {
    let mut i = 0;
    let mut has_excluded = false;
    while i < NUM_PAIRS {
        if PAIR_DATA.0[i] == EXCLUDED_PAIR_BASE {
            has_excluded = true;
            break;
        }
        i += 1;
    }
    has_excluded
};

/// 照合用の pair_base 計算。除外された pair は None を返す。
#[cfg(all(test, feature = "nnue-threat"))]
#[inline]
fn pair_base(
    attacker_side: usize,
    ac: ThreatClass,
    attacked_side: usize,
    dc: ThreatClass,
) -> Option<usize> {
    let idx = attacker_side * 162 + (ac as usize) * 18 + attacked_side * 9 + dc as usize;
    let base = PAIR_BASE[idx];
    if cfg!(any(
        feature = "threat-profile-same-class",
        feature = "threat-profile-same-class-major-pawn",
        feature = "threat-profile-step-attacker",
        feature = "threat-profile-compact-symdedup",
        feature = "threat-profile-compact-direct",
        feature = "threat-profile-cross-side",
    )) && base == EXCLUDED_PAIR_BASE
    {
        None
    } else {
        Some(base)
    }
}

// =============================================================================
// attack_offset テーブル（色別 LUT）
// =============================================================================

/// 方向性駒かどうか
fn is_directional(class: ThreatClass) -> bool {
    matches!(
        class,
        ThreatClass::Pawn
            | ThreatClass::Lance
            | ThreatClass::Knight
            | ThreatClass::Silver
            | ThreatClass::GoldLike
    )
}

/// 空盤面上の攻撃先 Bitboard を取得（色指定版）
///
/// 方向性駒は `color` で攻撃方向が変わる。
/// 非方向性駒は `color` に関係なく同じ結果を返す。
fn attacks_bb_colored(class: ThreatClass, color: Color, sq: Square) -> Bitboard {
    let empty = Bitboard::EMPTY;
    match class {
        ThreatClass::Pawn => pawn_effect(color, sq),
        ThreatClass::Lance => lance_effect(color, sq, empty),
        ThreatClass::Knight => knight_effect(color, sq),
        ThreatClass::Silver => silver_effect(color, sq),
        ThreatClass::GoldLike => gold_effect(color, sq),
        ThreatClass::Bishop => bishop_effect(sq, empty),
        ThreatClass::Rook => rook_effect(sq, empty),
        ThreatClass::Horse => horse_effect(sq, empty),
        ThreatClass::Dragon => dragon_effect(sq, empty),
    }
}

/// 空盤面上の攻撃先 Bitboard を取得（先手基準、テスト用）
#[cfg(test)]
fn attacks_bb(class: ThreatClass, sq: Square) -> Bitboard {
    attacks_bb_colored(class, Color::Black, sq)
}

/// 各クラスの各マスの空盤面攻撃数（テスト用）
#[cfg(test)]
fn attacks_count(class: ThreatClass, sq: Square) -> usize {
    attacks_bb(class, sq).count() as usize
}

/// from_offset[class][sq] = sq=0..sq-1 の攻撃数累積和
#[cfg(test)]
fn compute_from_offset_colored(class: ThreatClass, color: Color) -> [usize; 81] {
    let mut offsets = [0usize; 81];
    let mut cumulative = 0usize;
    for sq_raw in 0..81u8 {
        offsets[sq_raw as usize] = cumulative;
        let sq = Square::from_u8(sq_raw).expect("sq_raw is in 0..81");
        cumulative += attacks_bb_colored(class, color, sq).count() as usize;
    }
    offsets
}

/// Attack pattern ID: 方向性駒は色別、非方向性駒は色不問
///
/// 0..8: Black (先手) の各 ThreatClass
/// 9..13: White (後手) の方向性駒 (Pawn=9, Lance=10, Knight=11, Silver=12, GoldLike=13)
const NUM_ATTACK_PATTERNS: usize = 14;

/// FromOffsetTable の LazyLock キャッシュ
#[cfg(all(test, feature = "nnue-threat"))]
static FROM_OFFSET_TABLE: LazyLock<FromOffsetTable> = LazyLock::new(FromOffsetTable::new);

fn attack_pattern_id(class: ThreatClass, oriented_color: Color) -> usize {
    if oriented_color == Color::White && is_directional(class) {
        NUM_THREAT_CLASSES + class as usize // 9..13
    } else {
        class as usize // 0..8
    }
}

/// 全 attack pattern の from_offset テーブル
#[cfg(all(test, feature = "nnue-threat"))]
struct FromOffsetTable {
    data: [[usize; 81]; NUM_ATTACK_PATTERNS],
}

#[cfg(all(test, feature = "nnue-threat"))]
impl FromOffsetTable {
    fn new() -> Self {
        let mut data = [[0usize; 81]; NUM_ATTACK_PATTERNS];
        for (class_id, &class) in ALL_THREAT_CLASSES.iter().enumerate() {
            // Black (先手) の from_offset
            data[class_id] = compute_from_offset_colored(class, Color::Black);
            // White (後手) の方向性駒は別エントリ
            if is_directional(class) {
                data[NUM_THREAT_CLASSES + class_id] =
                    compute_from_offset_colored(class, Color::White);
            }
        }
        Self { data }
    }

    #[inline]
    fn get(&self, pattern: usize, sq_n: Square) -> usize {
        self.data[pattern][sq_n.raw() as usize]
    }
}

/// attack_order: from_sq の攻撃先を raw 昇順で列挙したときの to_sq の順位（色別）
///
/// テスト用。
#[cfg(test)]
fn compute_attack_order_colored(
    class: ThreatClass,
    color: Color,
    from_sq: Square,
    to_sq: Square,
) -> usize {
    let bb = attacks_bb_colored(class, color, from_sq);
    let to_raw = to_sq.raw();
    let mut order = 0;
    let mut iter = bb;
    while !iter.is_empty() {
        let target = iter.pop();
        if target.raw() == to_raw {
            return order;
        }
        order += 1;
    }
    panic!(
        "attack_order: to_sq {} is not attacked by {:?} ({:?}) at {}",
        to_sq.raw(),
        class,
        color,
        from_sq.raw()
    );
}

/// 空盤面の利きに対する pattern 内のオフセット。利きがない組は `INVALID`。
///
/// サイズ: 14 × 81 × 81 × 2 = 183,708 bytes ≈ 179 KiB
struct AttackOffsetTable {
    data: [[[u16; 81]; 81]; NUM_ATTACK_PATTERNS],
}

impl AttackOffsetTable {
    const INVALID: u16 = u16::MAX;

    fn new() -> Self {
        let mut data = [[[Self::INVALID; 81]; 81]; NUM_ATTACK_PATTERNS];
        for (class_id, &class) in ALL_THREAT_CLASSES.iter().enumerate() {
            // Black (先手) pattern
            Self::fill_pattern(&mut data[class_id], class, Color::Black);
            // White (後手) 方向性駒は別エントリ
            if is_directional(class) {
                Self::fill_pattern(&mut data[NUM_THREAT_CLASSES + class_id], class, Color::White);
            }
        }
        Self { data }
    }

    fn fill_pattern(table: &mut [[u16; 81]; 81], class: ThreatClass, color: Color) {
        // 1 pattern は最大でも 81 × 81 組なので u16::MAX には届かない。
        let mut offset = 0u16;
        for (from_raw, row) in table.iter_mut().enumerate() {
            let from_sq = Square::from_u8(from_raw as u8).unwrap();
            let mut attacks = attacks_bb_colored(class, color, from_sq);
            while !attacks.is_empty() {
                row[attacks.pop().index()] = offset;
                offset += 1;
            }
        }
    }

    #[inline]
    fn get(&self, pattern: usize, from_sq: Square, to_sq: Square) -> u16 {
        self.data[pattern][from_sq.index()][to_sq.index()]
    }
}

static ATTACK_OFFSET_TABLE: LazyLock<AttackOffsetTable> = LazyLock::new(AttackOffsetTable::new);

// =============================================================================
// Threat index 計算
// =============================================================================

/// 盤の中央からの距離を筋・段の辞書順に並べた順位。同順位の両向きは残す。
#[cfg(feature = "nnue-threat")]
const CENTER_RANK: [u8; 81] = {
    let mut ranks = [0; 81];
    let mut sq = 0usize;
    while sq < 81 {
        ranks[sq] = ((sq / 9).abs_diff(4) * 5 + (sq % 9).abs_diff(4)) as u8;
        sq += 1;
    }
    ranks
};

/// 相互に含意する辺の片側を列挙時に落とす profile か。
#[cfg(feature = "nnue-threat")]
const HAS_CANONICAL_DEAD: bool = cfg!(any(
    feature = "threat-profile-full-symdedup",
    feature = "threat-profile-center-symdedup",
    feature = "threat-profile-compact-symdedup",
    feature = "threat-profile-compact-direct"
));

/// 対称重複除去: この edge が canonical-dead か（emit 時に落とす対象）。
///
/// 逆向き edge (`attacked_class @ to_sq, target_color` が `from_sq` を攻撃) がこの
/// edge の active な全局面で必ず active な「相互含意」edge のうち、視点非依存の
/// canonical 規則で落とす側だけを true とする。判定は raw 座標・実色で行い、両
/// perspective で同一 edge を落とすので STM/NSTM 対称性は保たれる。
///
/// necessarily-mutual は「逆向き駒が空盤面で `from_sq` に届くか」= index 算出用
/// `ATTACK_OFFSET_TABLE` の逆引き（O(1)、active edge は from→to 区間が空なので実盤面
/// 到達と一致）。
///
/// 異種なら小さい class を落とす。中央距離を使う profile では同種の場合も、筋、段の順に
/// 中央からの距離が小さい側を落とす。左右反転・180度回転でも順位は変わらない。
/// 同順位では対称性を保つため両方向を残す。
#[cfg(feature = "nnue-threat")]
#[inline]
fn is_canonical_dead(
    attacker_class: ThreatClass,
    from_sq: Square,
    attacked_class: ThreatClass,
    target_color: Color,
    to_sq: Square,
) -> bool {
    if !HAS_CANONICAL_DEAD {
        return false;
    }
    let drop_direction = (attacker_class as u8) < (attacked_class as u8)
        || (cfg!(any(
            feature = "threat-profile-center-symdedup",
            feature = "threat-profile-compact-symdedup",
            feature = "threat-profile-compact-direct"
        )) && attacker_class == attacked_class
            && CENTER_RANK[from_sq.index()] < CENTER_RANK[to_sq.index()]);
    if !drop_direction {
        return false;
    }
    let rev_pattern = attack_pattern_id(attacked_class, target_color);
    ATTACK_OFFSET_TABLE.get(rev_pattern, to_sq, from_sq) != AttackOffsetTable::INVALID
}

/// 照合用の Threat index 計算（perspective 基準 + 色別 LUT）
///
/// 除外された pair の場合は `None` を返す。
///
/// # 引数
/// - `attacker_side`: 0 = perspective side (friend), 1 = opposite side (enemy)
/// - `attacker_class`: 攻撃駒の ThreatClass
/// - `oriented_color`: perspective swap 後の attacker 色
/// - `attacked_side`: 0 = perspective side (friend), 1 = opposite side (enemy)
/// - `attacked_class`: 被攻撃駒の ThreatClass
/// - `from_sq_n`: 正規化後の攻撃駒のマス
/// - `to_sq_n`: 正規化後の被攻撃駒のマス
/// - `from_offset_table`: 事前計算された from_offset テーブル
#[cfg(all(test, feature = "nnue-threat"))]
#[inline]
fn threat_index_reference(
    attacker_side: usize,
    attacker_class: ThreatClass,
    oriented_color: Color,
    attacked_side: usize,
    attacked_class: ThreatClass,
    from_sq_n: Square,
    to_sq_n: Square,
    from_offset_table: &FromOffsetTable,
) -> Option<usize> {
    let base = pair_base(attacker_side, attacker_class, attacked_side, attacked_class)?;
    let pattern = attack_pattern_id(attacker_class, oriented_color);
    let from_off = from_offset_table.get(pattern, from_sq_n);
    let attack_ord =
        compute_attack_order_colored(attacker_class, oriented_color, from_sq_n, to_sq_n);
    Some(base + from_off + attack_ord)
}

// =============================================================================
// マス正規化
// =============================================================================

/// マスを perspective 基準 + HM mirror で正規化
///
/// HalfKaHmMerged と同じ perspective 基準。
/// 方向性駒の利き方向の整合は、色別 attack LUT で解決する。
#[cfg(all(test, feature = "nnue-threat"))]
#[inline]
fn normalize_sq_reference(sq: Square, perspective: Color, hm_mirror: bool) -> Square {
    let sq_n = if perspective == Color::Black {
        sq
    } else {
        sq.inverse()
    };
    if hm_mirror { sq_n.mirror() } else { sq_n }
}

#[cfg(feature = "nnue-threat")]
static NORMALIZED_SQUARES: [[[Square; 81]; 2]; 2] = {
    let mut table = [[[Square::SQ_11; 81]; 2]; 2];
    let mut raw = 0;
    while raw < 81 {
        let sq = Square::from_u8(raw as u8).unwrap();
        table[Color::Black.index()][0][raw] = sq;
        table[Color::Black.index()][1][raw] = sq.mirror();
        table[Color::White.index()][0][raw] = sq.inverse();
        table[Color::White.index()][1][raw] = sq.inverse().mirror();
        raw += 1;
    }
    table
};

#[cfg(feature = "nnue-threat")]
struct ThreatIndexContext {
    perspective: Color,
    normalized: &'static [Square; 81],
    attack_offsets: &'static AttackOffsetTable,
}

#[cfg(feature = "nnue-threat")]
impl ThreatIndexContext {
    #[inline]
    fn new(perspective: Color, hm: bool) -> Self {
        Self {
            perspective,
            normalized: &NORMALIZED_SQUARES[perspective.index()][usize::from(hm)],
            attack_offsets: &ATTACK_OFFSET_TABLE,
        }
    }

    #[inline]
    fn source(&self, color: Color, class: ThreatClass, from: Square) -> ThreatSource {
        let attacker_side = usize::from(color != self.perspective);
        let oriented_color = if color == self.perspective {
            Color::Black
        } else {
            Color::White
        };
        let pattern = attack_pattern_id(class, oriented_color);
        let from = self.normalized[from.index()];
        let pair_row = attacker_side * NUM_THREAT_CLASSES + class as usize;
        ThreatSource {
            perspective: self.perspective,
            normalized: self.normalized,
            pair_bases: &PAIR_BASE.as_chunks::<{ 2 * NUM_THREAT_CLASSES }>().0[pair_row],
            attack_offsets: &self.attack_offsets.data[pattern][from.index()],
        }
    }
}

#[cfg(feature = "nnue-threat")]
#[derive(Clone, Copy)]
struct ThreatSource {
    perspective: Color,
    normalized: &'static [Square; 81],
    pair_bases: &'static [usize; 2 * NUM_THREAT_CLASSES],
    attack_offsets: &'static [u16; 81],
}

#[cfg(feature = "nnue-threat")]
impl ThreatSource {
    #[inline]
    fn index(&self, target_color: Color, target_class: ThreatClass, to: Square) -> Option<usize> {
        let attacked_side = usize::from(target_color != self.perspective);
        let base = self.pair_bases[attacked_side * NUM_THREAT_CLASSES + target_class as usize];
        if HAS_EXCLUDED_PAIRS && base == EXCLUDED_PAIR_BASE {
            return None;
        }

        let offset = self.attack_offsets[self.normalized[to.index()].index()];
        debug_assert_ne!(offset, AttackOffsetTable::INVALID);
        Some(base + usize::from(offset))
    }
}

// =============================================================================
// append_active_indices
// =============================================================================

/// 現局面の全 threat pair を列挙し、indices に追加する（テスト用）。
///
/// ホットパスでは `for_each_active_threat_index` を使用する。
#[cfg(all(test, feature = "nnue-threat"))]
pub fn append_active_threat_indices(
    pos: &Position,
    perspective: Color,
    king_sq: Square,
    indices: &mut Vec<usize>,
) {
    let hm = threat_mirror(king_sq, perspective);
    let occupied = pos.occupied();
    let from_offset_table = &*FROM_OFFSET_TABLE;

    // perspective から見た friend/enemy
    let friend_color = perspective;
    let enemy_color = !perspective;

    // 全盤上駒を列挙
    for &attacker_color in &[friend_color, enemy_color] {
        let attacker_side = if attacker_color == friend_color { 0 } else { 1 };

        let mut attacker_bb = pos.pieces_c(attacker_color);
        while !attacker_bb.is_empty() {
            let from_sq = attacker_bb.pop();
            let pc = pos.piece_on(from_sq);
            let pt = pc.piece_type();

            let Some(attacker_class) = ThreatClass::from_piece_type(pt) else {
                continue; // King は除外
            };

            // 実盤面上の攻撃先
            let attack_bb = attacks_from_piece(pt, attacker_color, from_sq, occupied);

            let mut targets = attack_bb & occupied;
            while !targets.is_empty() {
                let to_sq = targets.pop();
                let target_pc = pos.piece_on(to_sq);
                let target_pt = target_pc.piece_type();
                let target_color = target_pc.color();

                let Some(attacked_class) = ThreatClass::from_piece_type(target_pt) else {
                    continue; // King は除外
                };

                let attacked_side = if target_color == friend_color { 0 } else { 1 };

                if is_canonical_dead(attacker_class, from_sq, attacked_class, target_color, to_sq) {
                    continue;
                }

                // Perspective 基準で正規化
                let from_sq_n = normalize_sq_reference(from_sq, perspective, hm);
                let to_sq_n = normalize_sq_reference(to_sq, perspective, hm);

                // oriented_color: perspective swap 後の attacker 色
                // perspective=Black なら attacker_color そのまま
                // perspective=White なら Black↔White 反転
                let oriented_color = if perspective == Color::Black {
                    attacker_color
                } else {
                    !attacker_color
                };

                let Some(idx) = threat_index_reference(
                    attacker_side,
                    attacker_class,
                    oriented_color,
                    attacked_side,
                    attacked_class,
                    from_sq_n,
                    to_sq_n,
                    from_offset_table,
                ) else {
                    continue; // excluded pair
                };

                debug_assert!(
                    idx < THREAT_DIMENSIONS,
                    "threat index out of range: {idx} >= {THREAT_DIMENSIONS}"
                );

                indices.push(idx);
            }
        }
    }
}

/// 駒種・色・マス・occupied から実盤面上の攻撃先 Bitboard を取得
#[cfg(feature = "nnue-threat")]
fn attacks_from_piece(pt: PieceType, color: Color, sq: Square, occupied: Bitboard) -> Bitboard {
    match pt {
        PieceType::Pawn => pawn_effect(color, sq),
        PieceType::Lance => lance_effect(color, sq, occupied),
        PieceType::Knight => knight_effect(color, sq),
        PieceType::Silver => silver_effect(color, sq),
        PieceType::Gold
        | PieceType::ProPawn
        | PieceType::ProLance
        | PieceType::ProKnight
        | PieceType::ProSilver => gold_effect(color, sq),
        PieceType::Bishop => bishop_effect(sq, occupied),
        PieceType::Rook => rook_effect(sq, occupied),
        PieceType::Horse => horse_effect(sq, occupied),
        PieceType::Dragon => dragon_effect(sq, occupied),
        PieceType::King => Bitboard::EMPTY,
    }
}

/// Threat 列挙可能かつ occupied 非依存な駒種（leaper + step mover）
///
/// このグループの attack_bb は `occupied` 引数を無視するため、
/// before/after で盤面が変わっても同一結果を返せる。
#[cfg(feature = "nnue-threat")]
#[inline]
fn is_occupied_independent_threat(pt: PieceType) -> bool {
    matches!(
        pt,
        PieceType::Pawn
            | PieceType::Knight
            | PieceType::Silver
            | PieceType::Gold
            | PieceType::ProPawn
            | PieceType::ProLance
            | PieceType::ProKnight
            | PieceType::ProSilver
    )
}

// =============================================================================
// for_each_active_threat_index（ヒープ不要のコールバック版）
// =============================================================================

/// 現局面の全 threat pair を列挙し、コールバック `f` に index を渡す。
///
/// `append_active_threat_indices` と同一ロジックだが、Vec 不要でホットパスで使用可能。
#[cfg(feature = "nnue-threat")]
#[inline]
pub fn for_each_active_threat_index<F: FnMut(usize)>(
    pos: &Position,
    perspective: Color,
    king_sq: Square,
    mut f: F,
) {
    count_threat_full!();
    let hm = threat_mirror(king_sq, perspective);
    let occupied = pos.occupied();
    let context = ThreatIndexContext::new(perspective, hm);
    let friend_color = perspective;

    for &attacker_color in &[friend_color, !friend_color] {
        let mut attacker_bb = pos.pieces_c(attacker_color);
        while !attacker_bb.is_empty() {
            let from_sq = attacker_bb.pop();
            let pc = pos.piece_on(from_sq);
            let pt = pc.piece_type();

            let Some(attacker_class) = ThreatClass::from_piece_type(pt) else {
                continue;
            };

            let attack_bb = attacks_from_piece(pt, attacker_color, from_sq, occupied);
            let mut targets = attack_bb & occupied;
            if targets.is_empty() {
                continue;
            }
            let source = context.source(attacker_color, attacker_class, from_sq);
            while !targets.is_empty() {
                let to_sq = targets.pop();
                let target_pc = pos.piece_on(to_sq);
                let target_pt = target_pc.piece_type();

                let Some(attacked_class) = ThreatClass::from_piece_type(target_pt) else {
                    continue;
                };

                let target_color = target_pc.color();

                if is_canonical_dead(attacker_class, from_sq, attacked_class, target_color, to_sq) {
                    continue;
                }

                let Some(idx) = source.index(target_color, attacked_class, to_sq) else {
                    continue;
                };
                debug_assert!(idx < THREAT_DIMENSIONS);
                f(idx);
            }
        }
    }
}

/// 利き先の升に駒がある歩を含む集合。
///
/// 利き先は同じ筋にあるので、利き先に駒がある歩が落ちることは無い。筋をまたいだ桁と重なって
/// 余分に残りうるのは行き所の無い段の歩だけで、その歩は利きが空なので呼び出し側で何も出さない。
#[cfg(feature = "nnue-threat")]
#[inline]
fn pawns_attacking_occupied(color: Color, pawns: Bitboard, occupied: Bitboard) -> Bitboard {
    let behind = match color {
        Color::Black => Bitboard::new(occupied.p0() << 1, occupied.p1() << 1),
        Color::White => Bitboard::new(occupied.p0() >> 1, occupied.p1() >> 1),
    };
    pawns & behind
}

/// 物理的な threat pair を一度列挙し、両視点の index を渡す。
#[cfg(feature = "nnue-threat")]
#[inline]
pub fn for_each_active_threat_index_both<F: FnMut(Color, usize)>(pos: &Position, mut f: F) {
    count_threat_full!();
    count_threat_full!();
    let edges = ThreatEdges::new(pos);
    let occupied = pos.occupied();
    let kings = pos.pieces_pt(PieceType::King);

    for attacker_color in [Color::Black, Color::White] {
        // 歩は枚数が多く、利き先が空のことが多い。利き先に駒がある歩だけを先に絞る。
        let pawns = pos.pieces(attacker_color, PieceType::Pawn);
        let mut attacker_bb = (pos.pieces_c(attacker_color) & !pawns & !kings)
            | pawns_attacking_occupied(attacker_color, pawns, occupied);
        while !attacker_bb.is_empty() {
            let from_sq = attacker_bb.pop();
            let pc = pos.piece_on(from_sq);
            let mut targets =
                attacks_from_piece(pc.piece_type(), attacker_color, from_sq, occupied)
                    & occupied
                    & !kings;
            if targets.is_empty() {
                continue;
            }
            let source = edges.source(from_sq, pc);
            while !targets.is_empty() {
                let to_sq = targets.pop();
                let target = pos.piece_on(to_sq);
                if source.is_skipped(target, to_sq) {
                    continue;
                }
                let [black, white] = source.indices(target, source.order(to_sq));
                debug_assert!(black.max(white) < THREAT_DIMENSIONS as u32);
                f(Color::Black, black as usize);
                f(Color::White, white as usize);
            }
        }
    }
}

/// 敵味方にまたがる異種の利きについて、各視点の index を一組ずつ渡す。
#[cfg(feature = "threat-refresh")]
pub(super) fn for_each_cross_threat(
    pos: &Position,
    defended: bool,
    mut visit: impl FnMut([usize; 2]),
) {
    count_threat_full!();
    count_threat_full!();
    let contexts = [Color::Black, Color::White]
        .map(|p| ThreatIndexContext::new(p, threat_mirror(pos.king_square(p), p)));
    let occupied = pos.occupied();
    for color in [Color::Black, Color::White] {
        let enemy = !color;
        let enemy_pieces = pos.pieces_c(enemy) & !pos.pieces(enemy, PieceType::King);
        let mut checked = Bitboard::EMPTY;
        let mut guarded = Bitboard::EMPTY;
        for (pt, class) in [
            (PieceType::Pawn, ThreatClass::Pawn),
            (PieceType::Lance, ThreatClass::Lance),
            (PieceType::Knight, ThreatClass::Knight),
            (PieceType::Silver, ThreatClass::Silver),
            (PieceType::Gold, ThreatClass::GoldLike),
            (PieceType::Bishop, ThreatClass::Bishop),
            (PieceType::Rook, ThreatClass::Rook),
            (PieceType::Horse, ThreatClass::Horse),
            (PieceType::Dragon, ThreatClass::Dragon),
        ] {
            let (mut attackers, same_class) = if pt == PieceType::Gold {
                (pos.golds_c(color), pos.golds_c(enemy))
            } else {
                (pos.pieces(color, pt), pos.pieces(enemy, pt))
            };
            let candidates = enemy_pieces & !same_class;
            if pt == PieceType::Pawn {
                attackers = pawns_attacking_occupied(color, attackers, candidates);
            }
            while attackers.is_not_empty() {
                let from = attackers.pop();
                let mut targets = attacks_from_piece(pt, color, from, occupied) & candidates;
                if targets.is_empty() {
                    continue;
                }
                let sources = contexts.each_ref().map(|ctx| ctx.source(color, class, from));
                while targets.is_not_empty() {
                    let to = targets.pop();
                    let to_bb = Bitboard::from_square(to);
                    if defended && (checked & to_bb).is_empty() {
                        checked |= to_bb;
                        if pos.has_attacker(enemy, to, occupied) {
                            guarded |= to_bb;
                        }
                    }
                    let offset = if (guarded & to_bb).is_not_empty() {
                        THREAT_DIMENSIONS
                    } else {
                        0
                    };
                    let target_class = ThreatClass::from_piece_type(pos.piece_on(to).piece_type())
                        .expect("non-king target");
                    visit(sources.map(|source| {
                        source.index(enemy, target_class, to).expect("cross-side distinct classes")
                            + offset
                    }));
                }
            }
        }
    }
}

// =============================================================================
// BonaPiece デコード（差分更新用）
// =============================================================================

/// BonaPiece (fb perspective) から盤上駒のマスを抽出する。
/// 手駒・ZERO は None。King も含む（占有ビット再構成用）。
#[cfg(feature = "nnue-threat")]
pub(crate) fn decode_board_square_fb(bp: BonaPiece) -> Option<Square> {
    use super::bona_piece::{FE_END, FE_HAND_END};
    use super::bona_piece_halfka_hm_merged::{E_KING, F_KING};

    let v = bp.value() as usize;
    if v == 0 {
        return None; // ZERO
    }
    // 通常盤上駒: FE_HAND_END (90) .. FE_END (1548)
    if (FE_HAND_END..FE_END).contains(&v) {
        let sq_raw = ((v - FE_HAND_END) % 81) as u8;
        return Square::from_u8(sq_raw);
    }
    // King: F_KING (1548) .. F_KING+81, E_KING (1629) .. E_KING+81
    if (F_KING..F_KING + 81).contains(&v) {
        return Square::from_u8((v - F_KING) as u8);
    }
    if (E_KING..E_KING + 81).contains(&v) {
        return Square::from_u8((v - E_KING) as u8);
    }
    // 手駒 (1..89)
    None
}

/// BonaPiece (fb perspective) から Threat 駒情報をデコードする。
/// King・手駒・ZERO は None。
#[cfg(feature = "nnue-threat")]
pub(crate) fn decode_board_threat_info_fb(
    bp: BonaPiece,
) -> Option<(Color, ThreatClass, PieceType, Square)> {
    use super::bona_piece::{FE_END, FE_HAND_END};

    let v = bp.value() as usize;
    if !(FE_HAND_END..FE_END).contains(&v) {
        return None; // 手駒・ZERO・King
    }

    let offset = v - FE_HAND_END;
    let pair_index = offset / 81;
    let sq_raw = (offset % 81) as u8;
    let piece_type_idx = pair_index / 2;
    let is_enemy = pair_index % 2 == 1;

    /// BonaPiece pair index → ThreatClass のマッピング
    /// 順序: Pawn, Lance, Knight, Silver, Gold(Like), Bishop, Horse, Rook, Dragon
    ///
    /// **注意**: BonaPiece の格納順序 (Pawn, Lance, ..., Bishop, **Horse**, **Rook**,
    /// Dragon) と `ThreatClass` の discriminant 値 (..., Bishop=5, **Rook=6**,
    /// **Horse=7**, Dragon=8) は Rook / Horse の位置が逆転している。
    ///
    /// この配列は **BonaPiece 順** に並べて正しい `ThreatClass` を返すための
    /// 変換テーブル。`ThreatClass` 側の discriminant 値は `PAIR_BASE` インデックス
    /// としてそのまま使う。単体テスト `test_decode_board_threat_info_fb` で
    /// `F_HORSE` / `F_ROOK` を用いて両者の整合を検証済み。
    const BP_TO_CLASS: [ThreatClass; 9] = [
        ThreatClass::Pawn,
        ThreatClass::Lance,
        ThreatClass::Knight,
        ThreatClass::Silver,
        ThreatClass::GoldLike,
        ThreatClass::Bishop,
        ThreatClass::Horse,
        ThreatClass::Rook,
        ThreatClass::Dragon,
    ];

    /// BonaPiece pair index → PieceType のマッピング（attack 計算用）
    /// Gold は ProPawn/ProLance 等と同じ gold_effect を使うので PieceType::Gold で統一
    const BP_TO_PT: [PieceType; 9] = [
        PieceType::Pawn,
        PieceType::Lance,
        PieceType::Knight,
        PieceType::Silver,
        PieceType::Gold,
        PieceType::Bishop,
        PieceType::Horse,
        PieceType::Rook,
        PieceType::Dragon,
    ];

    let class = BP_TO_CLASS[piece_type_idx];
    let pt = BP_TO_PT[piece_type_idx];
    // fb perspective: even pair = Black, odd pair = White
    let color = if is_enemy { Color::White } else { Color::Black };
    let sq = Square::from_u8(sq_raw)?;
    Some((color, class, pt, sq))
}

/// 現局面から未評価の手を逆順に戻し、触れた升の駒だけを上書きする。
#[cfg(all(feature = "nnue-threat", any(test, feature = "layerstack-arch")))]
pub(crate) struct ThreatAncestor<'a> {
    pos: &'a Position,
    pieces: [Piece; 81],
    touched: Bitboard,
    occupied: Bitboard,
    #[cfg(any(
        not(feature = "threat-profile-compact-direct"),
        feature = "king-features"
    ))]
    kings: [Square; 2],
}

#[cfg(all(feature = "nnue-threat", any(test, feature = "layerstack-arch")))]
impl<'a> ThreatAncestor<'a> {
    pub(crate) fn new(pos: &'a Position) -> Self {
        Self {
            pos,
            pieces: [Piece::NONE; 81],
            touched: Bitboard::EMPTY,
            occupied: pos.occupied(),
            #[cfg(any(
                not(feature = "threat-profile-compact-direct"),
                feature = "king-features"
            ))]
            kings: [pos.king_square(Color::Black), pos.king_square(Color::White)],
        }
    }

    pub(crate) fn undo(&mut self, dirty: &DirtyPiece) {
        for cp in &dirty.changed_piece[..dirty.dirty_num as usize] {
            if let Some(sq) = decode_board_square_fb(cp.new_piece.fb) {
                self.pieces[sq.index()] = Piece::NONE;
                self.touched.set(sq);
                self.occupied.clear(sq);
            }
        }
        // 捕獲先は old/new で重複するため、消去と復元を分離する。
        for cp in &dirty.changed_piece[..dirty.dirty_num as usize] {
            if let Some(sq) = decode_board_square_fb(cp.old_piece.fb) {
                let pc =
                    if let Some((color, _, pt, _)) = decode_board_threat_info_fb(cp.old_piece.fb) {
                        Piece::new(color, pt)
                    } else {
                        let color = if cp.old_piece.fb.value() as usize >= E_KING {
                            Color::White
                        } else {
                            Color::Black
                        };
                        #[cfg(any(
                            not(feature = "threat-profile-compact-direct"),
                            feature = "king-features"
                        ))]
                        {
                            self.kings[color.index()] = sq;
                        }
                        Piece::new(color, PieceType::King)
                    };
                self.pieces[sq.index()] = pc;
                self.touched.set(sq);
                self.occupied.set(sq);
            }
        }
    }

    // 玉は遮蔽駒として復元するが、左右反転なしでは祖先の玉位置の比較は不要。
    #[cfg(feature = "threat-profile-compact-direct")]
    #[inline]
    pub(crate) fn same_mirror(&self, _: Color) -> bool {
        true
    }

    #[cfg(not(feature = "threat-profile-compact-direct"))]
    #[inline]
    pub(crate) fn same_mirror(&self, perspective: Color) -> bool {
        threat_mirror(self.kings[perspective.index()], perspective)
            == threat_mirror(self.pos.king_square(perspective), perspective)
    }

    fn changed_squares(&self) -> Bitboard {
        let mut touched = self.touched;
        let mut changed = Bitboard::EMPTY;
        while !touched.is_empty() {
            let sq = touched.pop();
            if self.pieces[sq.index()] != canonical_piece(self.pos.piece_on(sq)) {
                changed.set(sq);
            }
        }
        changed
    }
}

#[cfg(all(feature = "nnue-threat", any(test, feature = "layerstack-arch")))]
fn canonical_piece(pc: Piece) -> Piece {
    if pc.is_none() {
        return pc;
    }
    match pc.piece_type() {
        PieceType::ProPawn | PieceType::ProLance | PieceType::ProKnight | PieceType::ProSilver => {
            Piece::new(pc.color(), PieceType::Gold)
        }
        _ => pc,
    }
}

/// `sq` に短い利きが届く駒 (玉を除く)。
#[cfg(all(feature = "nnue-threat", any(test, feature = "layerstack-arch")))]
fn threat_short_attackers(pos: &Position, sq: Square) -> Bitboard {
    let pawns = pos.pieces_pt(PieceType::Pawn);
    let knights = pos.pieces_pt(PieceType::Knight);
    let silvers = pos.pieces_pt(PieceType::Silver);
    let golds = pos.golds();
    let majors = (ROOK_STEP[sq.index()] & pos.pieces_pt(PieceType::Horse))
        | (BISHOP_STEP[sq.index()] & pos.pieces_pt(PieceType::Dragon));
    let steps = |color: Color| {
        ((pawn_effect(!color, sq) & pawns)
            | (knight_effect(!color, sq) & knights)
            | (silver_effect(!color, sq) & silvers)
            | (gold_effect(!color, sq) & golds))
            & pos.pieces_c(color)
    };
    steps(Color::Black) | steps(Color::White) | (king_effect(sq) & majors)
}

/// 利きを数える駒か (空き升と玉を除く)。
#[cfg(all(feature = "nnue-threat", any(test, feature = "layerstack-arch")))]
#[inline]
fn is_threat_piece(pc: Piece) -> bool {
    !pc.is_none() && pc.piece_type() != PieceType::King
}

/// 1 本の辺から両視点の index を求める表。
///
/// 後手視点の升は先手視点を 180 度回したものなので、駒種の中での利きの順位は逆順になる。
/// 先手視点の順位を、先手側では先頭の番号に足し、後手側では末尾の番号から引く。
#[cfg(feature = "nnue-threat")]
struct ThreatEdgeTable {
    /// `[利きの形][from][to]`: 下位 16 bit は順位、上位 16 bit は左右反転した升での順位。
    orders: [[[u32; 81]; 81]; NUM_ATTACK_PATTERNS],
    /// `[攻め駒][届く先の駒]`: 先手視点の先頭の番号と、後手視点の末尾の番号。
    pairs: [[[u32; 2]; Piece::NUM]; Piece::NUM],
    /// 駒から利きの形への変換。
    patterns: [u8; Piece::NUM],
}

#[cfg(feature = "nnue-threat")]
const EXCLUDED_EDGE: u32 = u32::MAX;

// 両視点の辺の数を 1 つの長さで管理できるよう、除外が視点によらないことを保証する。
#[cfg(feature = "nnue-threat")]
const _: () = {
    let mut i = 0;
    while i < NUM_PAIRS / 2 {
        let attacked_side = i % 18 / 9;
        let opposite = i - attacked_side * 9 + (1 - attacked_side) * 9 + NUM_PAIRS / 2;
        assert!(
            (PAIR_DATA.0[i] == EXCLUDED_PAIR_BASE) == (PAIR_DATA.0[opposite] == EXCLUDED_PAIR_BASE)
        );
        i += 1;
    }
};

#[cfg(feature = "nnue-threat")]
static THREAT_EDGE_TABLE: LazyLock<Box<ThreatEdgeTable>> = LazyLock::new(|| {
    let mut table = Box::new(ThreatEdgeTable {
        orders: [[[0; 81]; 81]; NUM_ATTACK_PATTERNS],
        pairs: [[[EXCLUDED_EDGE; 2]; Piece::NUM]; Piece::NUM],
        patterns: [0; Piece::NUM],
    });
    for (pattern, orders) in table.orders.iter_mut().enumerate() {
        for (from, row) in orders.iter_mut().enumerate() {
            let from = Square::from_u8(from as u8).unwrap();
            for (to, order) in row.iter_mut().enumerate() {
                let to = Square::from_u8(to as u8).unwrap();
                let plain = ATTACK_OFFSET_TABLE.get(pattern, from, to);
                let mirrored = ATTACK_OFFSET_TABLE.get(pattern, from.mirror(), to.mirror());
                *order = u32::from(plain) | u32::from(mirrored) << 16;
            }
        }
    }
    let pieces = || {
        [Color::Black, Color::White].into_iter().flat_map(|color| {
            (1..=PieceType::NUM as u8).filter_map(move |pt| {
                let pt = PieceType::from_u8(pt)?;
                Some((Piece::new(color, pt), color, ThreatClass::from_piece_type(pt)?))
            })
        })
    };
    for (attacker, attacker_color, class) in pieces() {
        table.patterns[attacker.index()] = attack_pattern_id(class, attacker_color) as u8;
        for (target, target_color, target_class) in pieces() {
            let base = |perspective: Color| {
                PAIR_BASE[usize::from(attacker_color != perspective) * 162
                    + class as usize * 18
                    + usize::from(target_color != perspective) * 9
                    + target_class as usize]
            };
            if base(Color::Black) != EXCLUDED_PAIR_BASE {
                table.pairs[attacker.index()][target.index()] = [
                    base(Color::Black) as u32,
                    (base(Color::White) + ATTACKS_PER_COLOR[class as usize] - 1) as u32,
                ];
            }
        }
    }
    table
});

/// 現局面の左右反転を当てた `ThreatEdgeTable`。
#[cfg(feature = "nnue-threat")]
struct ThreatEdges {
    table: &'static ThreatEdgeTable,
    shifts: [u32; 2],
}

#[cfg(feature = "nnue-threat")]
impl ThreatEdges {
    #[inline]
    fn new(pos: &Position) -> Self {
        Self {
            table: &THREAT_EDGE_TABLE,
            shifts: [Color::Black, Color::White]
                .map(|p| u32::from(threat_mirror(pos.king_square(p), p)) * 16),
        }
    }

    /// `piece` は玉以外の駒。
    #[inline]
    fn source(&self, from: Square, piece: Piece) -> ThreatEdgeSource {
        let pattern = usize::from(self.table.patterns[piece.index()]);
        ThreatEdgeSource {
            piece,
            from,
            shifts: self.shifts,
            orders: &self.table.orders[pattern][from.index()],
            pairs: &self.table.pairs[piece.index()],
        }
    }
}

/// 差分の辺を両視点の index にして書き込む。
#[cfg(all(feature = "nnue-threat", any(test, feature = "layerstack-arch")))]
struct ThreatEdgeWriter<'a> {
    rows: &'a mut [IndexList<MAX_CHANGED_THREAT_FEATURES>; 2],
    len: usize,
}

#[cfg(all(feature = "nnue-threat", any(test, feature = "layerstack-arch")))]
impl ThreatEdgeWriter<'_> {
    fn new(rows: &mut [IndexList<MAX_CHANGED_THREAT_FEATURES>; 2]) -> ThreatEdgeWriter<'_> {
        // 1 つの長さで両視点を伸ばすので、違っていると未初期化の要素を公開してしまう。
        assert_eq!(rows[0].len(), rows[1].len());
        let len = rows[0].len();
        ThreatEdgeWriter { rows, len }
    }

    /// `reserve` 1 回につき書いてよい辺の数。
    ///
    /// 1 枚の駒から出る辺は 8 本以下、1 つの升に届く短い利きは隣の 8 升と桂の 4 升の 12 本以下。
    const RESERVED: usize = 20;

    #[inline]
    fn reserve(&self) -> bool {
        self.len + Self::RESERVED <= MAX_CHANGED_THREAT_FEATURES
    }

    /// `keep` が偽の辺は、次の書き込みで上書きされる。
    ///
    /// # Safety
    /// 直前に `reserve` が真を返してから、`RESERVED` 本を超えて書いてはならない。
    #[inline]
    unsafe fn write(&mut self, indices: [u32; 2], keep: bool) {
        debug_assert!(self.len < MAX_CHANGED_THREAT_FEATURES);
        for (row, index) in self.rows.iter_mut().zip(indices) {
            debug_assert!(!keep || (index as usize) < THREAT_DIMENSIONS);
            // SAFETY: caller が reserve で len < MAX_CHANGED_THREAT_FEATURES を確かめている。
            unsafe { row.as_mut_ptr().add(self.len).write(index) };
        }
        self.len += usize::from(keep);
    }

    fn finish(self) {
        for row in self.rows {
            // SAFETY: 両視点の開始時の長さは new で等しく、それ以降の要素は write が両方に書いている。
            //         reserve により len は容量を超えない。
            unsafe { row.set_len(self.len) };
        }
    }
}

/// 攻め駒 1 枚ぶんの index の計算。
#[cfg(feature = "nnue-threat")]
#[derive(Clone, Copy)]
struct ThreatEdgeSource {
    piece: Piece,
    from: Square,
    shifts: [u32; 2],
    orders: &'static [u32; 81],
    pairs: &'static [[u32; 2]; Piece::NUM],
}

#[cfg(feature = "nnue-threat")]
impl ThreatEdgeSource {
    #[inline]
    fn order(&self, to: Square) -> [u32; 2] {
        let packed = self.orders[to.index()];
        let order = self.shifts.map(|shift| packed >> shift & 0xffff);
        debug_assert!(!order.contains(&u32::from(AttackOffsetTable::INVALID)));
        order
    }

    #[inline]
    fn indices(&self, target: Piece, order: [u32; 2]) -> [u32; 2] {
        let [first, last] = self.pairs[target.index()];
        [first.wrapping_add(order[0]), last.wrapping_sub(order[1])]
    }

    /// この profile が落とす辺か。
    #[inline]
    fn is_skipped(&self, target: Piece, to: Square) -> bool {
        if HAS_EXCLUDED_PAIRS && self.pairs[target.index()][0] == EXCLUDED_EDGE {
            return true;
        }
        HAS_CANONICAL_DEAD
            && is_canonical_dead(
                ThreatClass::from_piece_type(self.piece.piece_type()).unwrap(),
                self.from,
                ThreatClass::from_piece_type(target.piece_type()).unwrap(),
                target.color(),
                to,
            )
    }

    /// # Safety
    /// `ThreatEdgeWriter::write` と同じ。
    #[cfg(any(test, feature = "layerstack-arch"))]
    #[inline]
    unsafe fn write(&self, to: Square, target: Piece, output: &mut ThreatEdgeWriter<'_>) {
        let indices = self.indices(target, self.order(to));
        // SAFETY: caller が保証する。
        unsafe { output.write(indices, !self.is_skipped(target, to)) };
    }
}

/// 変化した升を通りうる、動いていない長い利きの駒。
#[cfg(all(feature = "nnue-threat", any(test, feature = "layerstack-arch")))]
#[inline]
fn threat_sliders_through(pos: &Position, changed: Bitboard, unchanged: Bitboard) -> Bitboard {
    let black_lances = pos.pieces(Color::Black, PieceType::Lance);
    let white_lances = pos.pieces(Color::White, PieceType::Lance);
    let mut diagonals = Bitboard::EMPTY;
    let mut straights = Bitboard::EMPTY;
    let mut lances = Bitboard::EMPTY;
    let mut squares = changed;
    while !squares.is_empty() {
        let sq = squares.pop();
        diagonals |= BISHOP_STEP[sq.index()];
        straights |= ROOK_STEP[sq.index()];
        lances |= (lance_step_effect(Color::White, sq) & black_lances)
            | (lance_step_effect(Color::Black, sq) & white_lances);
    }
    unchanged & ((diagonals & pos.bishop_horse()) | (straights & pos.rook_dragon()) | lances)
}

/// 祖先と現局面の物理差分を一度列挙し、両視点の index に変換する。
///
/// 差分の辺は次の 3 組に分かれ、互いに重ならない。
/// - 変化した升の駒から出る辺
/// - 動いていない駒の短い利きが、変化した升に届く辺
/// - 動いていない駒の長い利きのうち、遮蔽か届く先の駒が変わった辺
#[cfg(all(feature = "nnue-threat", any(test, feature = "layerstack-arch")))]
pub(crate) fn append_threat_endpoint_diff(
    before: &ThreatAncestor<'_>,
    removed: &mut [IndexList<MAX_CHANGED_THREAT_FEATURES>; 2],
    added: &mut [IndexList<MAX_CHANGED_THREAT_FEATURES>; 2],
) -> bool {
    let changed = before.changed_squares();
    if changed.is_empty() {
        return true;
    }
    count_threat_diff!();
    let pos = before.pos;
    let old_occ = before.occupied;
    let new_occ = pos.occupied();
    let unchanged = new_occ & !changed;
    let edges = ThreatEdges::new(pos);
    let old_piece = |sq: Square| {
        if changed.contains(sq) {
            before.pieces[sq.index()]
        } else {
            pos.piece_on(sq)
        }
    };
    // 玉は遮蔽駒としてだけ数え、届く先からは外す。
    // 玉は取られないので、変化した升に元の玉がいたなら、今の玉も変化した升にいる。
    let new_kings = pos.pieces_pt(PieceType::King);
    let mut old_kings = new_kings & !changed;
    if (new_kings & changed).is_not_empty() {
        let mut squares = changed;
        while !squares.is_empty() {
            let sq = squares.pop();
            let pc = before.pieces[sq.index()];
            if !pc.is_none() && pc.piece_type() == PieceType::King {
                old_kings.set(sq);
            }
        }
    }
    let old_targets = old_occ & !old_kings;
    let new_targets = new_occ & !new_kings;
    let mut removed = ThreatEdgeWriter::new(removed);
    let mut added = ThreatEdgeWriter::new(added);

    let mut squares = changed;
    while !squares.is_empty() {
        let sq = squares.pop();
        let old_pc = before.pieces[sq.index()];
        let new_pc = pos.piece_on(sq);
        let has_old = is_threat_piece(old_pc);
        let has_new = is_threat_piece(new_pc);
        if !(has_old || has_new) {
            continue;
        }
        if !(removed.reserve() && added.reserve()) {
            return false;
        }
        if has_old {
            let source = edges.source(sq, old_pc);
            let mut targets =
                attacks_from_piece(old_pc.piece_type(), old_pc.color(), sq, old_occ) & old_targets;
            while !targets.is_empty() {
                let to = targets.pop();
                // SAFETY: この升で書く辺は RESERVED 本以下。
                unsafe { source.write(to, old_piece(to), &mut removed) };
            }
        }
        if has_new {
            let source = edges.source(sq, new_pc);
            let mut targets =
                attacks_from_piece(new_pc.piece_type(), new_pc.color(), sq, new_occ) & new_targets;
            while !targets.is_empty() {
                let to = targets.pop();
                // SAFETY: この升で書く辺は RESERVED 本以下。
                unsafe { source.write(to, pos.piece_on(to), &mut added) };
            }
        }
        // 駒が無い側には有る側の番号を仮に書き、長さを増やさないことで分岐を避ける。
        let old_target = if has_old { old_pc } else { new_pc };
        let new_target = if has_new { new_pc } else { old_pc };
        let mut attackers = threat_short_attackers(pos, sq) & unchanged;
        while !attackers.is_empty() {
            let from = attackers.pop();
            let source = edges.source(from, pos.piece_on(from));
            let order = source.order(sq);
            // SAFETY: この升で書く辺は RESERVED 本以下。
            unsafe {
                removed.write(
                    source.indices(old_target, order),
                    has_old && !source.is_skipped(old_target, sq),
                );
                added.write(
                    source.indices(new_target, order),
                    has_new && !source.is_skipped(new_target, sq),
                );
            }
        }
    }

    let mut sliders = threat_sliders_through(pos, changed, unchanged);
    while !sliders.is_empty() {
        let from = sliders.pop();
        let piece = pos.piece_on(from);
        let view = |occupied: Bitboard| match piece.piece_type() {
            PieceType::Lance => lance_effect(piece.color(), from, occupied),
            PieceType::Bishop | PieceType::Horse => bishop_effect(from, occupied),
            _ => rook_effect(from, occupied),
        };
        let old_view = view(old_occ) & old_targets;
        let new_view = view(new_occ) & new_targets;
        let mut lost = old_view & (changed | !new_view);
        let mut gained = new_view & (changed | !old_view);
        if !(removed.reserve() && added.reserve()) {
            return false;
        }
        let source = edges.source(from, piece);
        while !lost.is_empty() {
            let to = lost.pop();
            // SAFETY: 1 枚の駒から出る辺は RESERVED 本以下。
            unsafe { source.write(to, old_piece(to), &mut removed) };
        }
        while !gained.is_empty() {
            let to = gained.pop();
            // SAFETY: 1 枚の駒から出る辺は RESERVED 本以下。
            unsafe { source.write(to, pos.piece_on(to), &mut added) };
        }
    }
    removed.finish();
    added.finish();
    true
}

// =============================================================================
// append_changed_indices（Threat 差分生成）
// =============================================================================

/// 差分更新の dirty piece エントリ（before 状態の駒情報）
#[cfg(feature = "nnue-threat")]
struct ThreatEntry {
    sq: Square,
    color: Color,
    class: ThreatClass,
    pt: PieceType,
}

/// Threat 差分の中間バッファサイズ
///
/// source squares (典型 10-30) × targets per source (典型 2-8) の上限。
/// debug build で実測し、オーバーフローが無いことを確認する。
#[cfg(feature = "nnue-threat")]
const MAX_INTERMEDIATE_THREATS: usize = 512;

/// DirtyPiece から Threat 特徴量の差分（removed / added）を計算する。
///
/// ## 戻り値
///
/// - `true`: 差分計算成功
/// - `false`: 中間バッファまたは出力リストがオーバーフロー → 呼び出し元で full refresh が必要
///
/// ## アルゴリズム概要
///
/// 1. DirtyPiece から changed squares を抽出し、before_occ を再構成
/// 2. changed squares の attackers_to_occ で source squares を収集
///    （開き利きで変化した遠方駒も捕捉。
///    注意: `pos.attackers_to_occ` は after-state の piece bitboards を参照するが、
///    moved/captured 駒は changed_bb に含まれるため実害なし。）
/// 3. 各 source square の before/after threat pair を列挙
/// 4. ソート + マージで set difference → removed / added
#[cfg(feature = "nnue-threat")]
pub fn append_changed_threat_indices(
    pos: &Position,
    dirty_piece: &DirtyPiece,
    perspective: Color,
    king_sq: Square,
    removed: &mut IndexList<MAX_CHANGED_THREAT_FEATURES>,
    added: &mut IndexList<MAX_CHANGED_THREAT_FEATURES>,
) -> bool {
    if dirty_piece.dirty_num == 0 {
        return true;
    }
    count_threat_diff!();

    let hm = threat_mirror(king_sq, perspective);
    let context = ThreatIndexContext::new(perspective, hm);
    let after_occ = pos.occupied();

    // ---------------------------------------------------------------
    // Step 1: DirtyPiece デコード → changed_bb, before_occ, 駒情報
    // ---------------------------------------------------------------

    // old/new の threat 駒情報（最大 dirty_num=2 なので固定長配列）
    let mut old_entries: [Option<ThreatEntry>; 2] = [None, None];
    let mut new_entries: [Option<ThreatEntry>; 2] = [None, None];
    let mut old_count = 0usize;
    let mut new_count = 0usize;

    // before_occ 再構成:
    // 捕獲手では to マスが old と new の両方に現れるため、
    // ループ内の |= / &= の順序で結果が変わる。
    // → old/new を Bitboard で一括収集し、順序非依存に再構成する。
    //
    //   before_occ = (after_occ | old_bb) & !(new_bb & !old_bb)
    //
    // new_bb & !old_bb = 「new にあるが old にない」マス = move 前は空だった。
    let mut old_bb = Bitboard::EMPTY;
    let mut new_bb = Bitboard::EMPTY;

    for i in 0..dirty_piece.dirty_num as usize {
        let cp = &dirty_piece.changed_piece[i];

        // old square: King を含めて占有復元、Threat 情報は非 King のみ
        if let Some(old_sq) = decode_board_square_fb(cp.old_piece.fb) {
            old_bb |= Bitboard::from_square(old_sq);
        }
        if let Some((color, class, pt, sq)) = decode_board_threat_info_fb(cp.old_piece.fb) {
            old_entries[old_count] = Some(ThreatEntry {
                sq,
                color,
                class,
                pt,
            });
            old_count += 1;
        }

        // new square: King を含めて占有復元、Threat 情報は非 King のみ
        if let Some(new_sq) = decode_board_square_fb(cp.new_piece.fb) {
            new_bb |= Bitboard::from_square(new_sq);
        }
        if let Some((color, class, pt, sq)) = decode_board_threat_info_fb(cp.new_piece.fb) {
            new_entries[new_count] = Some(ThreatEntry {
                sq,
                color,
                class,
                pt,
            });
            new_count += 1;
        }
    }

    let changed_bb = old_bb | new_bb;
    // new_only = new にあるが old にないマス（move 前は空だった）
    let new_only = new_bb & !old_bb;
    let before_occ = (after_occ | old_bb) & !new_only;

    // ---------------------------------------------------------------
    // Step 2: Source squares 収集
    // ---------------------------------------------------------------

    let mut source_bb = changed_bb;
    let mut ch_iter = changed_bb;
    while !ch_iter.is_empty() {
        let sq = ch_iter.pop();
        source_bb |= pos.attackers_to_occ(sq, before_occ);
        source_bb |= pos.attackers_to_occ(sq, after_occ);
    }

    // ---------------------------------------------------------------
    // Step 3: Before / After の threat index 列挙
    // ---------------------------------------------------------------

    let mut before_buf = [0u32; MAX_INTERMEDIATE_THREATS];
    let mut after_buf = [0u32; MAX_INTERMEDIATE_THREATS];
    let mut before_len = 0usize;
    let mut after_len = 0usize;
    let mut overflow = false;

    let mut src_iter = source_bb;
    while !src_iter.is_empty() {
        let sq_s = src_iter.pop();

        // --- Fast path: source が changed_bb 外かつ occupied 非依存な駒種 ---
        //
        // 前提:
        // - `attackers_to_occ` は after-state の piece bitboards を参照するため、
        //   source_bb に含まれかつ changed_bb 外の sq は必ず after-state で駒あり、
        //   かつ before でも同じ駒 (駒自体は動いていない)。
        // - Pawn/Knight/Silver/Gold 系は attack_bb が occupied 非依存なので、
        //   before/after で attack_bb が完全に同一。
        // - よって source 駒情報と attack_bb は before/after で共通。
        //   changed_bb 外の target は before/after で駒情報も不変
        //   → pair index も同一 → 最終 set diff で相殺される。
        // - Fast path ではこれを予め認識し、target loop を
        //   `attacks & changed_bb` に絞る (changed_bb 外 target は push スキップ)。
        if !changed_bb.contains(sq_s) {
            let pc = pos.piece_on(sq_s);
            // source_bb は attackers_to_occ の結果と changed_bb の union。
            // changed_bb 外の source は attackers_to_occ 経由で必ず after-state の
            // 盤上駒 (pc.is_some()) が保証されるはずだが、defensive に is_none を確認する。
            if pc.is_none() {
                continue;
            }
            let pt = pc.piece_type();
            if is_occupied_independent_threat(pt) {
                // King は is_occupied_independent_threat で弾かれるので
                // from_piece_type は必ず Some。
                let class = ThreatClass::from_piece_type(pt).expect("leaper class");
                let color = pc.color();
                let source = context.source(color, class, sq_s);
                // occupied 非依存なので EMPTY を渡す
                let attack_bb = attacks_from_piece(pt, color, sq_s, Bitboard::EMPTY);
                let candidate_targets = attack_bb & changed_bb;

                // --- Before 側: candidate ∩ before_occ ---
                let mut bt = candidate_targets & before_occ;
                while !bt.is_empty() {
                    let to_sq = bt.pop();
                    if let Some(t) = lookup_piece_before(
                        to_sq,
                        &old_entries,
                        old_count,
                        &new_entries,
                        new_count,
                        pos,
                    ) {
                        if is_canonical_dead(class, sq_s, t.class, t.color, to_sq) {
                            continue;
                        }
                        if let Some(idx) = source.index(t.color, t.class, to_sq) {
                            if before_len >= MAX_INTERMEDIATE_THREATS {
                                overflow = true;
                                break;
                            }
                            before_buf[before_len] = idx as u32;
                            before_len += 1;
                        }
                    }
                }
                if overflow {
                    break;
                }

                // --- After 側: candidate ∩ after_occ ---
                let mut at = candidate_targets & after_occ;
                while !at.is_empty() {
                    let to_sq = at.pop();
                    let target_pc = pos.piece_on(to_sq);
                    if target_pc.is_none() {
                        continue;
                    }
                    let target_pt = target_pc.piece_type();
                    if let Some(target_class) = ThreatClass::from_piece_type(target_pt) {
                        let target_color = target_pc.color();
                        if is_canonical_dead(class, sq_s, target_class, target_color, to_sq) {
                            continue;
                        }
                        if let Some(idx) = source.index(target_color, target_class, to_sq) {
                            if after_len >= MAX_INTERMEDIATE_THREATS {
                                overflow = true;
                                break;
                            }
                            after_buf[after_len] = idx as u32;
                            after_len += 1;
                        }
                    }
                }
                if overflow {
                    break;
                }
                continue;
            }
        }

        // --- Slow path: slider or changed source ---

        // --- Before 状態の threat 列挙 ---
        if let Some(info) =
            lookup_piece_before(sq_s, &old_entries, old_count, &new_entries, new_count, pos)
        {
            let source = context.source(info.color, info.class, sq_s);
            let attacks = attacks_from_piece(info.pt, info.color, sq_s, before_occ);
            let mut targets = attacks & before_occ;
            while !targets.is_empty() {
                let to_sq = targets.pop();
                if let Some(t) = lookup_piece_before(
                    to_sq,
                    &old_entries,
                    old_count,
                    &new_entries,
                    new_count,
                    pos,
                ) {
                    if is_canonical_dead(info.class, sq_s, t.class, t.color, to_sq) {
                        continue;
                    }
                    if let Some(idx) = source.index(t.color, t.class, to_sq) {
                        if before_len >= MAX_INTERMEDIATE_THREATS {
                            overflow = true;
                            break;
                        }
                        before_buf[before_len] = idx as u32;
                        before_len += 1;
                    }
                }
            }
        }
        if overflow {
            break;
        }

        // --- After 状態の threat 列挙 ---
        let pc = pos.piece_on(sq_s);
        if !pc.is_none() {
            let pt = pc.piece_type();
            if let Some(class) = ThreatClass::from_piece_type(pt) {
                let color = pc.color();
                let source = context.source(color, class, sq_s);
                let attacks = attacks_from_piece(pt, color, sq_s, after_occ);
                let mut targets = attacks & after_occ;
                while !targets.is_empty() {
                    let to_sq = targets.pop();
                    let target_pc = pos.piece_on(to_sq);
                    if target_pc.is_none() {
                        continue;
                    }
                    let target_pt = target_pc.piece_type();
                    if let Some(target_class) = ThreatClass::from_piece_type(target_pt) {
                        let target_color = target_pc.color();
                        if is_canonical_dead(class, sq_s, target_class, target_color, to_sq) {
                            continue;
                        }
                        if let Some(idx) = source.index(target_color, target_class, to_sq) {
                            if after_len >= MAX_INTERMEDIATE_THREATS {
                                overflow = true;
                                break;
                            }
                            after_buf[after_len] = idx as u32;
                            after_len += 1;
                        }
                    }
                }
            }
        }
        if overflow {
            break;
        }
    }

    if overflow {
        return false; // 呼び出し元で full refresh が必要
    }

    // ---------------------------------------------------------------
    // Step 4: ソート + マージで set difference → removed / added
    // ---------------------------------------------------------------

    before_buf[..before_len].sort_unstable();
    after_buf[..after_len].sort_unstable();

    let mut bi = 0;
    let mut ai = 0;
    while bi < before_len && ai < after_len {
        let bv = before_buf[bi];
        let av = after_buf[ai];
        if bv < av {
            if !removed.push(bv as usize) {
                return false;
            }
            bi += 1;
        } else if bv > av {
            if !added.push(av as usize) {
                return false;
            }
            ai += 1;
        } else {
            // 同一 index: 変化なし
            bi += 1;
            ai += 1;
        }
    }
    while bi < before_len {
        if !removed.push(before_buf[bi] as usize) {
            return false;
        }
        bi += 1;
    }
    while ai < after_len {
        if !added.push(after_buf[ai] as usize) {
            return false;
        }
        ai += 1;
    }
    true
}

/// before 状態でのマス sq の駒情報を返す。
///
/// King は Threat 対象外のため、King のマスでは常に None を返す。
///
/// 優先順位:
/// 1. old_entries に sq がある → before 状態の駒情報（捕獲された駒等）
/// 2. new_entries に sq がある → before 状態では空（駒が移動してきた場所）
/// 3. いずれでもない → current Position から取得（変化していない駒）
#[cfg(feature = "nnue-threat")]
struct PieceInfoBefore {
    color: Color,
    class: ThreatClass,
    pt: PieceType,
}

#[cfg(feature = "nnue-threat")]
#[inline]
fn lookup_piece_before(
    sq: Square,
    old_entries: &[Option<ThreatEntry>; 2],
    old_count: usize,
    new_entries: &[Option<ThreatEntry>; 2],
    new_count: usize,
    pos: &Position,
) -> Option<PieceInfoBefore> {
    // old_entries に sq がある → before 状態の駒
    for entry in old_entries.iter().take(old_count) {
        if let Some(e) = entry
            && e.sq == sq
        {
            return Some(PieceInfoBefore {
                color: e.color,
                class: e.class,
                pt: e.pt,
            });
        }
    }
    // new_entries に sq がある → before 状態では空
    for entry in new_entries.iter().take(new_count) {
        if let Some(e) = entry
            && e.sq == sq
        {
            return None;
        }
    }
    // 変化なし → current Position から取得
    let pc = pos.piece_on(sq);
    if pc.is_none() {
        return None;
    }
    let pt = pc.piece_type();
    ThreatClass::from_piece_type(pt).map(|class| PieceInfoBefore {
        color: pc.color(),
        class,
        pt,
    })
}

// =============================================================================
// テスト
// =============================================================================

#[cfg(all(test, feature = "nnue-threat"))]
pub(super) fn for_each_full_refresh_test_position(mut f: impl FnMut(&Position)) {
    use crate::movegen::{MoveList, generate_legal};
    let mut sfens = vec![
        "lnsgkgsnl/1r5b1/ppppppppp/9/9/9/PPPPPPPPP/1B5R1/LNSGKGSNL b - 1".to_owned(),
        "+Bn1g2s1l/2skg2r1/ppppp1n1p/5bpp1/5p1P1/2P6/PP1PP1P1P/1SK2S1R1/LN1G1G1NL w Lp 24"
            .to_owned(),
        "l4S2l/4g1gs1/5p1p1/pr2N1pkp/4Gn3/PP3PPPP/2GPP4/1K7/L3r+s2L w BS2N5Pb 1".to_owned(),
        "4k4/9/9/9/9/9/9/4K4/9 b RBGSNLP 1".to_owned(),
    ];
    for black in ["K8", "8K"] {
        for white in ["k8", "8k"] {
            for turn in ["b", "w"] {
                sfens.push(format!(
                    "{white}/9/2+s1+p4/3G1P3/4p4/3+n1+N3/9/9/{black} {turn} RBSNLPg 1"
                ));
            }
        }
    }
    for sfen in sfens {
        let mut pos = Position::new();
        pos.set_sfen(&sfen).unwrap();
        f(&pos);
        let mut moves = MoveList::new();
        generate_legal(&pos, &mut moves);
        for &mv in &moves {
            pos.do_move(mv, pos.gives_check(mv));
            f(&pos);
            pos.undo_move(mv);
        }
    }
}

#[cfg(feature = "king-features")]
pub(super) const PIN_DIMENSIONS: usize = 2 * 81;

#[cfg(feature = "king-features")]
#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct PinRows {
    squares: [Bitboard; 2],
}

#[cfg(feature = "king-features")]
impl PinRows {
    pub(super) fn collect(pos: &Position) -> Self {
        Self::from_state(
            pos.state(),
            [Color::Black, Color::White].map(|side| pos.king_square(side)),
            pos.occupied(),
        )
    }

    #[cfg(any(test, feature = "layerstack-arch"))]
    pub(super) fn parent(ancestor: &ThreatAncestor<'_>) -> Self {
        Self::from_state(
            ancestor.pos.previous_state().expect("backfill has a parent position"),
            ancestor.kings,
            ancestor.occupied,
        )
    }

    fn from_state(
        state: &crate::position::StateInfo,
        kings: [Square; 2],
        occupied: Bitboard,
    ) -> Self {
        let squares = [Color::Black, Color::White].map(|side| {
            let p = side.index();
            let mut pins = Bitboard::EMPTY;
            for pinner in state.pinners[p].iter() {
                // 合法手生成用の pinners は、奥の駒を調べる際に手前の射線駒を除外する。
                let between = crate::bitboard::between_bb_aligned(kings[p], pinner) & occupied;
                if between.count() == 1 {
                    pins |= between & state.blockers_for_king[p];
                }
            }
            pins
        });
        Self { squares }
    }

    pub(super) fn changes(
        &self,
        old: &Self,
        pos: &Position,
        perspective: Color,
        reset: bool,
        add: &mut IndexList<MAX_CHANGED_THREAT_FEATURES>,
        sub: &mut IndexList<MAX_CHANGED_THREAT_FEATURES>,
    ) {
        let hm = threat_mirror(pos.king_square(perspective), perspective);
        let normalized = &NORMALIZED_SQUARES[perspective.index()][usize::from(hm)];
        for side in [Color::Black, Color::White] {
            let next = self.squares[side.index()];
            let previous = if reset {
                Bitboard::EMPTY
            } else {
                old.squares[side.index()]
            };
            let base = THREAT_DIMENSIONS + usize::from(side != perspective) * 81;
            for square in (previous & !next).iter() {
                assert!(sub.push(base + normalized[square.index()].index()));
            }
            for square in (next & !previous).iter() {
                assert!(add.push(base + normalized[square.index()].index()));
            }
        }
    }
}

#[cfg(all(test, feature = "nnue-threat"))]
mod tests {
    use super::*;

    /// tatara の対称重複除去が出力する両視点の index と照合する。
    #[cfg(any(
        feature = "threat-profile-center-symdedup",
        feature = "threat-profile-compact-symdedup",
        feature = "threat-profile-compact-direct"
    ))]
    #[test]
    fn symdedup_matches_tatara() {
        #[cfg(feature = "threat-profile-center-symdedup")]
        let cases: &[(&str, &[usize], &[usize])] = &[
            // 同種の金とその左右反転。外側からの利きだけが残る。
            ("4k4/5GG2/9/9/9/9/9/9/4K4 b - 1", &[16803], &[129140]),
            ("4k4/2GG5/9/9/9/9/9/9/4K4 b - 1", &[16999], &[128944]),
            // 5筋を挟んで対称な飛車は同順位なので、両向きを残す。
            ("4k4/9/9/9/3r1R3/9/9/9/4K4 b - 1", &[57172, 154147], &[57172, 154147]),
            // 同じ筋で向き合う歩は段の距離で決まる。
            ("4k4/7p1/7P1/9/9/9/9/9/4K4 b - 1", &[108369], &[710]),
        ];
        #[cfg(any(
            feature = "threat-profile-compact-symdedup",
            feature = "threat-profile-compact-direct"
        ))]
        let cases: &[(&str, &[usize], &[usize])] = &[
            // 先後とも HM なら反転する玉位置で両視点を照合する。
            #[cfg(feature = "threat-profile-compact-direct")]
            ("8k/5GG2/9/9/9/9/9/9/3K5 b - 1", &[13475], &[115764]),
            #[cfg(feature = "threat-profile-compact-symdedup")]
            ("8k/5GG2/9/9/9/9/9/9/3K5 b - 1", &[13671], &[115568]),
            ("4k4/5GG2/9/9/9/9/9/9/4K4 b - 1", &[13475], &[115764]),
            ("4k4/2GG5/9/9/9/9/9/9/4K4 b - 1", &[13671], &[115568]),
            ("4k4/9/9/9/3r1R3/9/9/9/4K4 b - 1", &[49252, 138307], &[49252, 138307]),
            ("4k4/7p1/7P1/9/9/9/9/9/4K4 b - 1", &[99153], &[422]),
        ];
        for &(sfen, black, white) in cases {
            let mut pos = Position::new();
            pos.set_sfen(sfen).unwrap();
            let mut both = [Vec::new(), Vec::new()];
            for_each_active_threat_index_both(&pos, |side, i| both[side.index()].push(i));
            for (side, expected) in [(Color::Black, black), (Color::White, white)] {
                let mut single = Vec::new();
                for_each_active_threat_index(&pos, side, pos.king_square(side), |i| single.push(i));
                single.sort_unstable();
                both[side.index()].sort_unstable();
                assert_eq!(single, expected, "{sfen} {side:?}");
                assert_eq!(both[side.index()], expected, "{sfen} {side:?}");
            }
        }
    }

    #[cfg(any(
        feature = "threat-profile-compact-symdedup",
        feature = "threat-profile-compact-direct"
    ))]
    #[test]
    fn compact_excludes_exactly_the_empty_blocks() {
        for a in [Color::Black, Color::White] {
            for d in [Color::Black, Color::White] {
                for ac in ALL_THREAT_CLASSES {
                    for dc in ALL_THREAT_CLASSES {
                        let mut empty = true;
                        for raw in 0..81 {
                            let from = Square::from_u8(raw).unwrap();
                            for to in attacks_bb_colored(ac, a, from).iter() {
                                empty &= is_canonical_dead(ac, from, dc, d, to);
                            }
                        }
                        assert_eq!(
                            threat_exclusion::is_excluded(
                                a.index(),
                                ac as usize,
                                d.index(),
                                dc as usize
                            ),
                            empty,
                            "{a:?}:{ac:?} -> {d:?}:{dc:?}"
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn center_rank_preserves_distance_order_and_ties() {
        let key = |sq: Square| (sq.file().index().abs_diff(4), sq.rank().index().abs_diff(4));
        for a in 0..81 {
            let from = Square::from_u8(a).unwrap();
            for b in 0..81 {
                let to = Square::from_u8(b).unwrap();
                assert_eq!(
                    CENTER_RANK[from.index()].cmp(&CENTER_RANK[to.index()]),
                    key(from).cmp(&key(to))
                );
            }
        }
    }

    #[cfg(feature = "threat-profile-compact-direct")]
    #[test]
    fn direct_king_crossing_updates_discovered_rook_attack() {
        // 玉が5筋を離れると、5九飛から5六歩への利きが通る。
        let mut pos = Position::new();
        pos.set_sfen("8k/9/9/9/9/4P4/9/4K4/4R4 b - 1").unwrap();
        verify_incremental(&mut pos, Move::from_usi("5h6h").unwrap());
    }

    #[test]
    fn shared_full_refresh_indices_match_per_perspective() {
        for_each_full_refresh_test_position(|pos| {
            let mut actual: [Vec<usize>; 2] = std::array::from_fn(|_| Vec::new());
            for_each_active_threat_index_both(pos, |p, index| actual[p.index()].push(index));
            for perspective in [Color::Black, Color::White] {
                let mut expected = Vec::new();
                for_each_active_threat_index(
                    pos,
                    perspective,
                    pos.king_square(perspective),
                    |index| expected.push(index),
                );
                expected.sort_unstable();
                actual[perspective.index()].sort_unstable();
                assert_eq!(actual[perspective.index()], expected, "{perspective:?}");
            }
        });
    }

    #[cfg(feature = "threat-refresh")]
    #[test]
    fn cross_refresh_matches_incremental_feature_space() {
        for_each_full_refresh_test_position(|pos| {
            let mut actual: [Vec<_>; 2] = std::array::from_fn(|_| Vec::new());
            let mut expected: [Vec<_>; 2] = std::array::from_fn(|_| Vec::new());
            for_each_cross_threat(pos, false, |pair| {
                for p in 0..2 {
                    actual[p].push(pair[p]);
                }
            });
            for_each_active_threat_index_both(pos, |p, index| expected[p.index()].push(index));
            for p in 0..2 {
                actual[p].sort_unstable();
                expected[p].sort_unstable();
            }
            assert_eq!(actual, expected);
        });
    }

    #[cfg(feature = "threat-refresh")]
    #[test]
    fn defended_cross_threat_matches_fixture() {
        let positions = include_str!("../../tests/fixtures/threat_defended.sfen");
        let indices = include_str!("../../tests/fixtures/threat_defended.indices");
        assert_eq!(positions.lines().count(), indices.lines().count());
        for (sfen, expected) in positions.lines().zip(indices.lines()) {
            let mut pos = Position::new();
            pos.set_sfen(sfen).unwrap();
            let mut actual = [Vec::new(), Vec::new()];
            for_each_cross_threat(&pos, true, |pair| {
                for (indices, index) in actual.iter_mut().zip(pair) {
                    indices.push(index);
                }
            });
            let (black, white) = expected.split_once(" | ").unwrap();
            for (actual, expected) in actual.iter_mut().zip([black, white]) {
                actual.sort_unstable();
                let expected: Vec<usize> = expected
                    .split_whitespace()
                    .skip(1)
                    .map(|index| index.parse().unwrap())
                    .collect();
                assert_eq!(*actual, expected, "{sfen}");
            }
        }
    }

    #[test]
    fn test_pair_base_dimensions() {
        // 最後の non-excluded pair の base + attacks_per_color == THREAT_DIMENSIONS
        let mut last_base = 0usize;
        let mut last_ac = 0usize;
        for (i, &base) in PAIR_BASE.iter().enumerate() {
            if base != EXCLUDED_PAIR_BASE && base >= last_base {
                last_base = base;
                // ac は flat index の中間桁: idx = as*162 + ac*18 + ds*9 + dc
                last_ac = (i % 162) / 18;
            }
        }
        assert_eq!(
            last_base + ATTACKS_PER_COLOR[last_ac],
            THREAT_DIMENSIONS,
            "last pair base({last_base}) + attacks({}) != THREAT_DIMENSIONS({THREAT_DIMENSIONS})",
            ATTACKS_PER_COLOR[last_ac]
        );
    }

    #[test]
    fn test_threat_dimensions_profile() {
        // Profile ごとの THREAT_DIMENSIONS が仕様と一致することを確認
        #[cfg(not(any(
            feature = "threat-profile-same-class",
            feature = "threat-profile-same-class-major-pawn",
            feature = "threat-profile-step-attacker",
            feature = "threat-profile-compact-symdedup",
            feature = "threat-profile-compact-direct",
            feature = "threat-profile-cross-side",
        )))]
        assert_eq!(THREAT_DIMENSIONS, 216_720, "full index space");

        #[cfg(any(
            feature = "threat-profile-compact-symdedup",
            feature = "threat-profile-compact-direct"
        ))]
        assert_eq!(THREAT_DIMENSIONS, 198_288, "compact-symdedup");

        #[cfg(feature = "threat-profile-same-class")]
        assert_eq!(THREAT_DIMENSIONS, 192_640, "profile 1 (same-class)");

        #[cfg(feature = "threat-profile-same-class-major-pawn")]
        assert_eq!(THREAT_DIMENSIONS, 173_568, "profile 2 (same-class-major-pawn)");

        #[cfg(feature = "threat-profile-step-attacker")]
        assert_eq!(THREAT_DIMENSIONS, 33_408, "profile 3 (step-attacker)");

        #[cfg(feature = "threat-profile-cross-side")]
        assert_eq!(THREAT_DIMENSIONS, 96_320, "profile 10 (cross-side)");
    }

    #[test]
    fn test_excluded_pairs_sentinel() {
        // 除外された pair は EXCLUDED_PAIR_BASE sentinel を持つ
        for (i, &base) in PAIR_BASE.iter().enumerate() {
            let as_ = i / 162;
            let ac = (i % 162) / 18;
            let ds = (i % 18) / 9;
            let dc = i % 9;
            if threat_exclusion::is_excluded(as_, ac, ds, dc) {
                assert_eq!(
                    base, EXCLUDED_PAIR_BASE,
                    "pair ({as_},{ac},{ds},{dc}) should be excluded"
                );
            } else {
                assert_ne!(
                    base, EXCLUDED_PAIR_BASE,
                    "pair ({as_},{ac},{ds},{dc}) should not be excluded"
                );
            }
        }
    }

    #[test]
    fn test_from_offset_pawn() {
        let offsets = compute_from_offset_colored(ThreatClass::Pawn, Color::Black);
        // Pawn: rank=0 → 0 attacks, rank>0 → 1 attack
        // sq=0 (file=0, rank=0): offset=0, attacks=0
        // sq=1 (file=0, rank=1): offset=0, attacks=1
        assert_eq!(offsets[0], 0);
        assert_eq!(offsets[1], 0); // sq=0 has 0 attacks
        assert_eq!(offsets[2], 1); // sq=1 has 1 attack, cumulative=1
        // Total: 72
        let total: usize = (0..81u8)
            .map(|sq| attacks_count(ThreatClass::Pawn, Square::from_u8(sq).unwrap()))
            .sum();
        assert_eq!(total, 72);
    }

    #[test]
    fn test_from_offset_rook() {
        let offsets = compute_from_offset_colored(ThreatClass::Rook, Color::Black);
        // Rook: 全マスで attacks=16
        for (sq, &ofs) in offsets.iter().enumerate() {
            assert_eq!(ofs, 16 * sq);
        }
        let total: usize = (0..81u8)
            .map(|sq| attacks_count(ThreatClass::Rook, Square::from_u8(sq).unwrap()))
            .sum();
        assert_eq!(total, 1296);
    }

    #[test]
    fn test_attacks_per_color_totals() {
        for (class_id, &expected) in ATTACKS_PER_COLOR.iter().enumerate() {
            let class = ALL_THREAT_CLASSES[class_id];
            let total: usize =
                (0..81u8).map(|sq| attacks_count(class, Square::from_u8(sq).unwrap())).sum();
            assert_eq!(
                total, expected,
                "ThreatClass {:?}: expected {expected}, got {total}",
                class
            );
        }
    }

    /// White 方向性駒の from_offset が Black と異なることを検証
    #[test]
    fn test_white_directional_lut_differs_from_black() {
        for class in &ALL_THREAT_CLASSES {
            if !is_directional(*class) {
                // 非方向性駒は色不問で同一
                let b = compute_from_offset_colored(*class, Color::Black);
                let w = compute_from_offset_colored(*class, Color::White);
                assert_eq!(b, w, "{class:?} is non-directional but offsets differ");
                continue;
            }
            let b = compute_from_offset_colored(*class, Color::Black);
            let w = compute_from_offset_colored(*class, Color::White);
            assert_ne!(b, w, "{class:?} is directional but Black == White offsets");

            // 合計攻撃数は同じ（対称性）
            let total_b: usize = (0..81u8)
                .map(|sq| {
                    attacks_bb_colored(*class, Color::Black, Square::from_u8(sq).unwrap()).count()
                        as usize
                })
                .sum();
            let total_w: usize = (0..81u8)
                .map(|sq| {
                    attacks_bb_colored(*class, Color::White, Square::from_u8(sq).unwrap()).count()
                        as usize
                })
                .sum();
            assert_eq!(
                total_b, total_w,
                "{class:?}: Black total {total_b} != White total {total_w}"
            );
        }
    }

    /// White Pawn の from_offset 固定値テスト
    #[test]
    fn test_from_offset_white_pawn() {
        let offsets = compute_from_offset_colored(ThreatClass::Pawn, Color::White);
        // White Pawn: rank=8 → 0 attacks, rank<8 → 1 attack（後手歩は rank 増加方向）
        // sq=0 (file=0, rank=0): attacks=1 (rank 0→1 に攻撃)
        // sq=8 (file=0, rank=8): attacks=0 (最奥段)
        assert_eq!(offsets[0], 0);
        assert_eq!(offsets[1], 1); // sq=0 has 1 attack
        assert_eq!(offsets[8], 8); // sq=0..7 で 8 attacks 累積 (各 rank 0..7 が 1 attack)
        // sq=8 (rank=8) has 0 attacks
        assert_eq!(offsets[9], 8); // sq=8 は 0 attack なので累積変わらず
    }

    #[test]
    fn test_attack_order_rook_center() {
        // Rook at sq=40 (5五): 攻撃先を raw 昇順で列挙
        let sq = Square::from_u8(40).unwrap();
        let bb = attacks_bb(ThreatClass::Rook, sq);
        assert_eq!(bb.count(), 16);

        // attack_order は 0-indexed
        // 最初の攻撃先（raw 最小）は order=0
        let mut iter = bb;
        let first = iter.pop();
        assert_eq!(compute_attack_order_colored(ThreatClass::Rook, Color::Black, sq, first), 0);
    }

    #[test]
    fn test_threat_index_matches_reference_exhaustively() {
        let mut non_excluded_count = 0;
        let mut excluded_count = 0;
        let squares = (0..81).map(|raw| Square::from_u8(raw).unwrap());
        for perspective in [Color::Black, Color::White] {
            for hm in [false, true] {
                let ctx = ThreatIndexContext::new(perspective, hm);
                for sq in squares.clone() {
                    assert_eq!(
                        ctx.normalized[sq.index()],
                        normalize_sq_reference(sq, perspective, hm)
                    );
                }
                for color in [Color::Black, Color::White] {
                    let attacker_side = usize::from(color != perspective);
                    let oriented_color = if perspective == Color::Black {
                        color
                    } else {
                        !color
                    };
                    for class in ALL_THREAT_CLASSES {
                        for from in squares.clone() {
                            let source = ctx.source(color, class, from);
                            let from_n = normalize_sq_reference(from, perspective, hm);
                            let attacks = attacks_bb_colored(class, oriented_color, from_n);
                            let pattern = attack_pattern_id(class, oriented_color);
                            let from_offset = FROM_OFFSET_TABLE.get(pattern, from_n);
                            for to in squares.clone() {
                                let to_n = normalize_sq_reference(to, perspective, hm);
                                let offset = source.attack_offsets[to_n.index()];
                                if !attacks.contains(to_n) {
                                    assert_eq!(offset, AttackOffsetTable::INVALID);
                                    continue;
                                }
                                let order = compute_attack_order_colored(
                                    class,
                                    oriented_color,
                                    from_n,
                                    to_n,
                                );
                                assert_eq!(usize::from(offset), from_offset + order);
                                for target_color in [Color::Black, Color::White] {
                                    let target_side = usize::from(target_color != perspective);
                                    for target_class in ALL_THREAT_CLASSES {
                                        let expected = threat_index_reference(
                                            attacker_side,
                                            class,
                                            oriented_color,
                                            target_side,
                                            target_class,
                                            from_n,
                                            to_n,
                                            &FROM_OFFSET_TABLE,
                                        );
                                        let actual = source.index(target_color, target_class, to);
                                        assert_eq!(
                                            actual, expected,
                                            "{perspective:?} {hm} {color:?} {class:?} {from:?} -> {target_color:?} {target_class:?} {to:?}"
                                        );
                                        if let Some(index) = actual {
                                            assert!(index < THREAT_DIMENSIONS);
                                            non_excluded_count += 1;
                                        } else {
                                            excluded_count += 1;
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
        assert!(non_excluded_count > 0, "should have some non-excluded pairs");
        // id 4 と 5 は列挙時にだけ間引く。id 6 は空の組も表から除く。
        if matches!(threat_exclusion::THREAT_PROFILE_ID, 0 | 4 | 5) {
            assert_eq!(excluded_count, 0);
        } else {
            assert!(
                excluded_count > 0,
                "profile {} should have excluded pairs",
                threat_exclusion::THREAT_PROFILE_ID
            );
        }
    }

    #[test]
    fn edge_table_matches_index_context_exhaustively() {
        let pieces: Vec<_> = [Color::Black, Color::White]
            .into_iter()
            .flat_map(|color| {
                (1..=PieceType::NUM as u8)
                    .map(move |pt| Piece::new(color, PieceType::from_u8(pt).unwrap()))
            })
            .filter(|pc| pc.piece_type() != PieceType::King)
            .collect();
        for mirrors in [[false, false], [false, true], [true, false], [true, true]] {
            let edges = ThreatEdges {
                table: &THREAT_EDGE_TABLE,
                shifts: mirrors.map(|mirror| u32::from(mirror) * 16),
            };
            let contexts = [Color::Black, Color::White]
                .map(|p| ThreatIndexContext::new(p, mirrors[p.index()]));
            for &piece in &pieces {
                let class = ThreatClass::from_piece_type(piece.piece_type()).unwrap();
                for from in (0..81).map(|raw| Square::from_u8(raw).unwrap()) {
                    let edge = edges.source(from, piece);
                    let sources =
                        contexts.each_ref().map(|ctx| ctx.source(piece.color(), class, from));
                    let mut targets = attacks_bb_colored(class, piece.color(), from);
                    while !targets.is_empty() {
                        let to = targets.pop();
                        for &target in &pieces {
                            let target_class =
                                ThreatClass::from_piece_type(target.piece_type()).unwrap();
                            let expected = sources
                                .map(|source| source.index(target.color(), target_class, to));
                            let dead =
                                is_canonical_dead(class, from, target_class, target.color(), to);
                            assert_eq!(
                                edge.is_skipped(target, to),
                                dead || expected.contains(&None)
                            );
                            if expected != [None; 2] {
                                assert_eq!(
                                    edge.indices(target, edge.order(to))
                                        .map(|index| Some(index as usize)),
                                    expected,
                                    "{mirrors:?} {piece:?} {from:?} -> {target:?} {to:?}"
                                );
                            }
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn test_startpos_active_threats() {
        // 初期局面での threat 列挙が正常に動作することを確認
        let mut pos = Position::new();
        pos.set_sfen("lnsgkgsnl/1r5b1/ppppppppp/9/9/9/PPPPPPPPP/1B5R1/LNSGKGSNL b - 1")
            .expect("Failed to parse startpos");
        let king_sq_b = pos.king_square(Color::Black);
        let king_sq_w = pos.king_square(Color::White);

        let mut indices_b = Vec::new();
        append_active_threat_indices(&pos, Color::Black, king_sq_b, &mut indices_b);

        let mut indices_w = Vec::new();
        append_active_threat_indices(&pos, Color::White, king_sq_w, &mut indices_w);

        // 初期局面は両軍が接触しておらず敵駒への利きが無い。cross-side (敵味方跨ぎの
        // 異種のみ) では同 side の利きが全除外され threat が 0 になる。それ以外の profile は
        // 同 side の利きが残るため最低限含まれる。
        #[cfg(feature = "threat-profile-cross-side")]
        {
            assert!(indices_b.is_empty(), "cross-side startpos should have no threats");
            assert!(indices_w.is_empty(), "cross-side startpos should have no threats");
        }
        #[cfg(not(feature = "threat-profile-cross-side"))]
        {
            assert!(!indices_b.is_empty(), "Black perspective should have threats");
            assert!(!indices_w.is_empty(), "White perspective should have threats");
        }

        // 全 index が範囲内
        for &idx in &indices_b {
            assert!(idx < THREAT_DIMENSIONS);
        }
        for &idx in &indices_w {
            assert!(idx < THREAT_DIMENSIONS);
        }
    }

    /// Canonical test vector: 初期局面の sorted threat index を固定値と比較
    /// bullet-shogi 側のテストと一致することを確認するためのテスト。
    /// Profile 0 (full) のみ有効（他の profile では index が変わる）。
    #[test]
    #[cfg(not(any(
        feature = "threat-profile-same-class",
        feature = "threat-profile-same-class-major-pawn",
        feature = "threat-profile-step-attacker",
        feature = "threat-profile-full-symdedup",
        feature = "threat-profile-center-symdedup",
        feature = "threat-profile-compact-symdedup",
        feature = "threat-profile-compact-direct",
        feature = "threat-profile-cross-side",
    )))]
    fn test_canonical_startpos_threat_indices() {
        let mut pos = Position::new();
        pos.set_sfen("lnsgkgsnl/1r5b1/ppppppppp/9/9/9/PPPPPPPPP/1B5R1/LNSGKGSNL b - 1")
            .expect("Failed to parse startpos");

        let king_sq_b = pos.king_square(Color::Black);
        let mut indices_b = Vec::new();
        append_active_threat_indices(&pos, Color::Black, king_sq_b, &mut indices_b);
        indices_b.sort();

        let king_sq_w = pos.king_square(Color::White);
        let mut indices_w = Vec::new();
        append_active_threat_indices(&pos, Color::White, king_sq_w, &mut indices_w);
        indices_w.sort();

        // Canonical test vector: この値は bullet-shogi と一致すること
        // 変更がある場合は両方のリポジトリで同時に更新すること
        #[rustfmt::skip]
        let expected: &[usize] = &[
            1330, 1618, 7147, 7148, 7231, 7232, 11047, 11213,
            16475, 16578, 23268, 23270, 24087, 25717, 37487, 40080,
            43974, 112573, 112861, 116503, 116504, 116587, 116588,
            122160, 122650, 128533, 128636, 138321, 138323, 139136,
            140770, 158280, 160871, 164753,
        ];

        assert_eq!(indices_b, expected, "Black perspective canonical mismatch");
        assert_eq!(indices_w, expected, "White perspective canonical mismatch (symmetric pos)");
    }

    /// full-symdedup (profile 4) の startpos canonical。tatara
    /// (`shogi-features` `ThreatIndexer::new(ThreatProfile::FullSymDedup)`) で生成した
    /// 同 startpos の sorted index と一致することを固定し、tatara ↔ rshogi の index
    /// layout 一致を機械的に保証する。full の 34 値から canonical-dead な対称 edge 2 個
    /// (11047 / 122160) を落とした 32 値。
    #[test]
    #[cfg(feature = "threat-profile-full-symdedup")]
    fn test_canonical_startpos_threat_indices_symdedup() {
        let mut pos = Position::new();
        pos.set_sfen("lnsgkgsnl/1r5b1/ppppppppp/9/9/9/PPPPPPPPP/1B5R1/LNSGKGSNL b - 1")
            .expect("Failed to parse startpos");

        let king_sq_b = pos.king_square(Color::Black);
        let mut indices_b = Vec::new();
        append_active_threat_indices(&pos, Color::Black, king_sq_b, &mut indices_b);
        indices_b.sort();

        let king_sq_w = pos.king_square(Color::White);
        let mut indices_w = Vec::new();
        append_active_threat_indices(&pos, Color::White, king_sq_w, &mut indices_w);
        indices_w.sort();

        // tatara `ThreatProfile::FullSymDedup` で生成。両 repo 同時更新のこと。
        #[rustfmt::skip]
        let expected: &[usize] = &[
            1330, 1618, 7147, 7148, 7231, 7232, 11213, 16475, 16578, 23268,
            23270, 24087, 25717, 37487, 40080, 43974, 112573, 112861, 116503,
            116504, 116587, 116588, 122650, 128533, 128636, 138321, 138323,
            139136, 140770, 158280, 160871, 164753,
        ];

        assert_eq!(indices_b, expected, "Black perspective symdedup canonical mismatch");
        assert_eq!(
            indices_w, expected,
            "White perspective symdedup canonical mismatch (symmetric pos)"
        );
    }

    /// step-attacker (profile 3) の startpos canonical。tatara
    /// (`shogi-features` `ThreatIndexer::new(ThreatProfile::StepAttacker)`) で生成した
    /// 同 startpos の sorted index と一致することを固定し、tatara ↔ rshogi の index
    /// layout 一致を機械的に保証する (bullet-shogi に step-attacker が無く bullet golden が
    /// 取れないため)。slider attacker を除外するので full の 34 値から step 駒由来の 16 値に減る。
    #[test]
    #[cfg(feature = "threat-profile-step-attacker")]
    fn test_canonical_startpos_threat_indices_step_attacker() {
        let mut pos = Position::new();
        pos.set_sfen("lnsgkgsnl/1r5b1/ppppppppp/9/9/9/PPPPPPPPP/1B5R1/LNSGKGSNL b - 1")
            .expect("Failed to parse startpos");

        let king_sq_b = pos.king_square(Color::Black);
        let mut indices_b = Vec::new();
        append_active_threat_indices(&pos, Color::Black, king_sq_b, &mut indices_b);
        indices_b.sort();

        let king_sq_w = pos.king_square(Color::White);
        let mut indices_w = Vec::new();
        append_active_threat_indices(&pos, Color::White, king_sq_w, &mut indices_w);
        indices_w.sort();

        // tatara `ThreatProfile::StepAttacker` で生成。両 repo 同時更新のこと。
        #[rustfmt::skip]
        let expected: &[usize] = &[
            1315, 1316, 1399, 1400, 5215, 5381, 10643, 10746,
            19015, 19016, 19099, 19100, 24672, 25162, 31045, 31148,
        ];

        assert_eq!(indices_b, expected, "Black perspective step-attacker canonical mismatch");
        assert_eq!(
            indices_w, expected,
            "White perspective step-attacker canonical mismatch (symmetric pos)"
        );
    }

    // =========================================================================
    // 差分更新テスト
    // =========================================================================

    use super::super::accumulator::IndexList;
    use crate::movegen::{MoveList, generate_legal};
    use crate::types::Move;

    /// 差分更新の結果が full refresh と一致することを検証するヘルパー。
    ///
    /// 1. before の局面で active indices を取得
    /// 2. 指し手を実行し、DirtyPiece を取得
    /// 3. append_changed_threat_indices で removed/added を取得
    /// 4. before_set - removed + added = after_set であることを検証
    fn verify_incremental(pos: &mut Position, m: Move) {
        for &perspective in &[Color::Black, Color::White] {
            let king_sq_before = pos.king_square(perspective);

            // HM mirror 境界を跨ぐ場合は full refresh が必要なのでスキップ
            let hm_before = threat_mirror(king_sq_before, perspective);

            let mut before_indices = Vec::new();
            append_active_threat_indices(pos, perspective, king_sq_before, &mut before_indices);
            before_indices.sort();

            let gc = pos.gives_check(m);
            let dirty = pos.do_move(m, gc);

            let king_sq_after = pos.king_square(perspective);
            let hm_after = threat_mirror(king_sq_after, perspective);

            if hm_before != hm_after {
                // HM boundary crossed → full refresh needed, skip incremental test
                pos.undo_move(m);
                return;
            }

            let mut after_indices = Vec::new();
            append_active_threat_indices(pos, perspective, king_sq_after, &mut after_indices);
            after_indices.sort();

            let mut removed = IndexList::<MAX_CHANGED_THREAT_FEATURES>::new();
            let mut added = IndexList::<MAX_CHANGED_THREAT_FEATURES>::new();
            let ok = append_changed_threat_indices(
                pos,
                &dirty,
                perspective,
                king_sq_after,
                &mut removed,
                &mut added,
            );
            assert!(
                ok,
                "append_changed_threat_indices overflow (perspective={perspective:?}, move={m:?})"
            );

            // before_set - removed + added = after_set
            let removed_set: Vec<usize> = removed.iter().collect();
            let added_set: Vec<usize> = added.iter().collect();

            let mut computed = before_indices.clone();
            for &r in &removed_set {
                let pos_found = computed.iter().position(|&x| x == r);
                assert!(
                    pos_found.is_some(),
                    "removed index {r} not found in before_set (perspective={perspective:?}, move={m:?})"
                );
                computed.remove(pos_found.unwrap());
            }
            for &a in &added_set {
                computed.push(a);
            }
            computed.sort();

            assert_eq!(
                computed, after_indices,
                "Incremental mismatch for perspective={perspective:?}, move={m:?}\n\
                 before={before_indices:?}\n\
                 removed={removed_set:?}\n\
                 added={added_set:?}\n\
                 computed={computed:?}\n\
                 expected={after_indices:?}"
            );

            pos.undo_move(m);
        }
    }

    #[test]
    fn endpoint_diff_matches_active_features() {
        let sfens = [
            "lnsgkgsnl/1r5b1/ppppppppp/9/9/9/PPPPPPPPP/1B5R1/LNSGKGSNL b - 1",
            "l4S2l/4g1gs1/5p1p1/pr2N1pkp/4Gn3/PP3PPPP/2GPP4/1K7/L3r+s2L w BS2N5Pb 1",
            "l6nl/5+P1gk/2np1S3/p1p4Pp/3P2Sp1/1PPb2P1P/P5GS1/R8/LN4bKL w RGgsn5p 1",
            "4k4/9/9/9/9/9/9/4K4/9 b RBGSNLP 1",
        ];
        for sfen in sfens {
            let mut pos = Position::new();
            pos.set_sfen(sfen).unwrap();
            let before = std::array::from_fn::<_, 81, _>(|i| {
                canonical_piece(pos.piece_on(Square::from_u8(i as u8).unwrap()))
            });
            let before_occ = pos.occupied();
            #[cfg(any(
                not(feature = "threat-profile-compact-direct"),
                feature = "king-features"
            ))]
            let before_kings = [pos.king_square(Color::Black), pos.king_square(Color::White)];
            let active: [Vec<usize>; 2] = std::array::from_fn(|p| {
                let perspective = if p == 0 { Color::Black } else { Color::White };
                let mut indices = Vec::new();
                append_active_threat_indices(
                    &pos,
                    perspective,
                    pos.king_square(perspective),
                    &mut indices,
                );
                indices
            });
            let mut list = MoveList::new();
            generate_legal(&pos, &mut list);
            for &mv in &list {
                let dirty = pos.do_move(mv, pos.gives_check(mv));
                let mut restored = ThreatAncestor::new(&pos);
                restored.undo(&dirty);
                let changed = restored.changed_squares();
                for (i, &pc) in before.iter().enumerate() {
                    let sq = Square::from_u8(i as u8).unwrap();
                    assert_eq!(changed.contains(sq), pc != canonical_piece(pos.piece_on(sq)));
                    if changed.contains(sq) {
                        assert_eq!(restored.pieces[i], pc);
                    }
                }
                assert_eq!(restored.occupied, before_occ);
                #[cfg(any(
                    not(feature = "threat-profile-compact-direct"),
                    feature = "king-features"
                ))]
                assert_eq!(restored.kings, before_kings);
                let mut removed = std::array::from_fn(|_| IndexList::new());
                let mut added = std::array::from_fn(|_| IndexList::new());
                assert!(append_threat_endpoint_diff(&restored, &mut removed, &mut added));
                for perspective in [Color::Black, Color::White] {
                    if !restored.same_mirror(perspective) {
                        continue;
                    }
                    let p = perspective.index();
                    let mut actual = active[p].clone();
                    for index in removed[p].iter() {
                        let at = actual.iter().position(|&x| x == index).unwrap();
                        actual.remove(at);
                    }
                    actual.extend(added[p].iter());
                    actual.sort_unstable();
                    let mut expected = Vec::new();
                    append_active_threat_indices(
                        &pos,
                        perspective,
                        pos.king_square(perspective),
                        &mut expected,
                    );
                    expected.sort_unstable();
                    assert_eq!(actual, expected, "{sfen} {mv:?} {perspective:?}");
                }
                if !removed[0].is_empty() || !added[0].is_empty() {
                    let mut full_removed = std::array::from_fn(|_| IndexList::new());
                    let mut full_added = std::array::from_fn(|_| IndexList::new());
                    for output in full_removed.iter_mut().chain(full_added.iter_mut()) {
                        for _ in 0..MAX_CHANGED_THREAT_FEATURES {
                            assert!(output.push(0));
                        }
                    }
                    assert!(!append_threat_endpoint_diff(
                        &restored,
                        &mut full_removed,
                        &mut full_added
                    ));
                }
                pos.undo_move(mv);
            }
        }
    }

    #[test]
    fn threat_class_of_every_piece_type() {
        use PieceType::*;
        let expected = [
            (Pawn, Some(ThreatClass::Pawn)),
            (Lance, Some(ThreatClass::Lance)),
            (Knight, Some(ThreatClass::Knight)),
            (Silver, Some(ThreatClass::Silver)),
            (Bishop, Some(ThreatClass::Bishop)),
            (Rook, Some(ThreatClass::Rook)),
            (Gold, Some(ThreatClass::GoldLike)),
            (King, None),
            (ProPawn, Some(ThreatClass::GoldLike)),
            (ProLance, Some(ThreatClass::GoldLike)),
            (ProKnight, Some(ThreatClass::GoldLike)),
            (ProSilver, Some(ThreatClass::GoldLike)),
            (Horse, Some(ThreatClass::Horse)),
            (Dragon, Some(ThreatClass::Dragon)),
        ];
        for (pt, class) in expected {
            assert_eq!(ThreatClass::from_piece_type(pt), class, "{pt:?}");
        }
    }

    #[test]
    fn pawns_attacking_occupied_matches_per_square_effect() {
        for_each_full_refresh_test_position(|pos| {
            let occupied = pos.occupied();
            for color in [Color::Black, Color::White] {
                let pawns = pos.pieces(color, PieceType::Pawn);
                let filtered = pawns_attacking_occupied(color, pawns, occupied);
                let mut rest = pawns;
                while !rest.is_empty() {
                    let sq = rest.pop();
                    if (pawn_effect(color, sq) & occupied).is_not_empty() {
                        assert!(filtered.contains(sq), "{} {sq:?}", pos.to_sfen());
                    }
                }
                assert!((filtered & !pawns).is_empty());
            }
        });
        // 筋をまたぐ桁: 1 筋 9 段の駒と 2 筋 1 段の先手の歩 (行き所の無い段) は利きでつながらない。
        let mut pos = Position::new();
        pos.set_sfen("4k2P1/9/9/9/9/9/9/9/4K3L b - 1").unwrap();
        let pawns = pos.pieces(Color::Black, PieceType::Pawn);
        let filtered = pawns_attacking_occupied(Color::Black, pawns, pos.occupied());
        let mut rest = filtered;
        while !rest.is_empty() {
            let sq = rest.pop();
            assert!(pawns.contains(sq));
        }
    }

    fn assert_endpoint_diff_matches_full(old: &Position, ancestor: &ThreatAncestor<'_>) {
        use std::collections::BTreeMap;

        let current = ancestor.pos;
        let mut removed = std::array::from_fn(|_| IndexList::new());
        let mut added = std::array::from_fn(|_| IndexList::new());
        assert!(append_threat_endpoint_diff(ancestor, &mut removed, &mut added));
        for perspective in [Color::Black, Color::White] {
            // 端点差分と同じ座標で比較するため、両端に現局面の HM を使う。
            let king = current.king_square(perspective);
            let mut counts = BTreeMap::<usize, i32>::new();
            for (pos, sign) in [(old, -1), (current, 1)] {
                let mut active = Vec::new();
                append_active_threat_indices(pos, perspective, king, &mut active);
                for index in active {
                    *counts.entry(index).or_default() += sign;
                }
            }
            for (output, sign) in [(&removed, -1), (&added, 1)] {
                let expected: Vec<_> = counts
                    .iter()
                    .flat_map(|(&index, &count)| {
                        std::iter::repeat_n(index, (count * sign).max(0) as usize)
                    })
                    .collect();
                let mut actual: Vec<_> = output[perspective.index()].iter().collect();
                actual.sort_unstable();
                assert_eq!(
                    actual,
                    expected,
                    "{perspective:?}, sign={sign}, {} -> {}",
                    old.to_sfen(),
                    current.to_sfen()
                );
            }
        }
    }

    #[test]
    fn endpoint_diff_matches_feature_multisets_on_random_paths() {
        use crate::movegen::generate_legal_all;
        use rand::{Rng, SeedableRng};
        use rand_xoshiro::Xoshiro256PlusPlus;

        let mut rng = Xoshiro256PlusPlus::seed_from_u64(0x6258_a15d);
        let (mut capture, mut promotion, mut drop, mut king_move, mut restored) =
            (false, false, false, false, false);
        for sfen in [
            crate::position::SFEN_HIRATE,
            "+Bn1g2s1l/2skg2r1/ppppp1n1p/5bpp1/5p1P1/2P6/PP1PP1P1P/1SK2S1R1/LN1G1G1NL w Lp 24",
            "l4S2l/4g1gs1/5p1p1/pr2N1pkp/4Gn3/PP3PPPP/2GPP4/1K7/L3r+s2L w BS2N5Pb 1",
            "l6nl/5+P1gk/2np1S3/p1p4Pp/3P2Sp1/1PPb2P1P/P5GS1/R8/LN4bKL w RGgsn5p 1",
        ] {
            let mut pos = Position::new();
            pos.set_sfen(sfen).unwrap();
            let mut old = Position::new();
            let mut path = Vec::new();
            for _ in 0..96 {
                let mut list = MoveList::new();
                generate_legal_all(&pos, &mut list);
                if list.is_empty() {
                    break;
                }
                let mv = list[rng.random_range(0..list.len())];
                capture |= !pos.piece_on(mv.to()).is_none();
                promotion |= mv.is_promotion();
                drop |= mv.is_drop();
                king_move |=
                    !mv.is_drop() && pos.piece_on(mv.from()).piece_type() == PieceType::King;
                let previous = pos.to_sfen();
                path.push((previous, pos.do_move(mv, pos.gives_check(mv))));

                for distance in [2, 3, 4, 6, 12, 24] {
                    let Some(start) = path.len().checked_sub(distance) else {
                        continue;
                    };
                    old.set_sfen(&path[start].0).unwrap();
                    let mut ancestor = ThreatAncestor::new(&pos);
                    for (_, dirty) in path[start..].iter().rev() {
                        ancestor.undo(dirty);
                    }
                    restored |= (ancestor.touched & !ancestor.changed_squares()).is_not_empty();
                    assert_endpoint_diff_matches_full(&old, &ancestor);
                }
            }
        }
        assert!(capture && promotion && drop && king_move && restored);
    }

    #[test]
    fn endpoint_diff_emits_one_slider_edge_through_multiple_vacated_squares() {
        let sfen = "4k4/9/9/9/R1S1S1p2/9/9/9/4K4 b - 1";
        let mut old = Position::new();
        old.set_sfen(sfen).unwrap();
        let mut pos = Position::new();
        pos.set_sfen(sfen).unwrap();
        let dirty = ["7e6d", "5a4a", "5e4d"].map(|text| {
            let mv = pos.to_move(Move::from_usi(text).unwrap()).unwrap();
            assert!(pos.is_legal(mv));
            pos.do_move(mv, pos.gives_check(mv))
        });
        let mut ancestor = ThreatAncestor::new(&pos);
        for entry in dirty.iter().rev() {
            ancestor.undo(entry);
        }
        assert_endpoint_diff_matches_full(&old, &ancestor);
    }

    #[test]
    fn endpoint_diff_removes_one_slider_edge_when_multiple_squares_are_filled() {
        // 上の局面を逆にたどり、飛車の利きが空いた升を 2 つ通る辺が消える側を確かめる
        let mut pos = Position::new();
        pos.set_sfen("4k4/9/9/9/R1S1S1p2/9/9/9/4K4 b - 1").unwrap();
        for text in ["7e6d", "5a4a", "5e4d"] {
            let mv = pos.to_move(Move::from_usi(text).unwrap()).unwrap();
            pos.do_move(mv, pos.gives_check(mv));
        }
        let mut old = Position::new();
        old.set_sfen(&pos.to_sfen()).unwrap();
        let dirty = ["4a5a", "6d7e", "5a4a", "4d5e"].map(|text| {
            let mv = pos.to_move(Move::from_usi(text).unwrap()).unwrap();
            assert!(pos.is_legal(mv));
            pos.do_move(mv, pos.gives_check(mv))
        });
        let mut ancestor = ThreatAncestor::new(&pos);
        for entry in dirty.iter().rev() {
            ancestor.undo(entry);
        }
        assert_endpoint_diff_matches_full(&old, &ancestor);
    }

    #[test]
    fn endpoint_diff_respects_capacity_at_every_prefill() {
        use crate::movegen::generate_legal_all;

        const FILLER: usize = 7;
        let filled = |len: usize| {
            std::array::from_fn::<_, 2, _>(|_| {
                let mut list = IndexList::<MAX_CHANGED_THREAT_FEATURES>::new();
                for _ in 0..len {
                    assert!(list.push(FILLER));
                }
                list
            })
        };
        let (mut fits, mut overflows) = (false, false);
        for sfen in [
            "l4S2l/4g1gs1/5p1p1/pr2N1pkp/4Gn3/PP3PPPP/2GPP4/1K7/L3r+s2L w BS2N5Pb 1",
            "4k4/9/9/9/R1S1S1p2/9/9/9/4K4 b - 1",
        ] {
            let mut pos = Position::new();
            pos.set_sfen(sfen).unwrap();
            let mut list = MoveList::new();
            generate_legal_all(&pos, &mut list);
            for &mv in &list {
                let dirty = pos.do_move(mv, pos.gives_check(mv));
                let mut ancestor = ThreatAncestor::new(&pos);
                ancestor.undo(&dirty);
                let mut expected = [filled(0), filled(0)];
                let [removed, added] = &mut expected;
                assert!(append_threat_endpoint_diff(&ancestor, removed, added));
                for len in 150..=MAX_CHANGED_THREAT_FEATURES {
                    for lens in [[len, 0], [0, len], [len, len]] {
                        let mut actual = lens.map(filled);
                        let [removed, added] = &mut actual;
                        let ok = append_threat_endpoint_diff(&ancestor, removed, added);
                        fits |= ok;
                        overflows |= !ok;
                        for ((actual, expected), len) in actual.iter().zip(&expected).zip(lens) {
                            for (actual, expected) in actual.iter().zip(expected) {
                                let mut want = vec![FILLER; len];
                                if ok {
                                    want.extend(expected.iter());
                                }
                                assert_eq!(actual.iter().collect::<Vec<_>>(), want);
                            }
                        }
                    }
                }
                pos.undo_move(mv);
            }
        }
        assert!(fits && overflows);
    }

    #[test]
    fn endpoint_diff_skips_squares_restored_by_later_moves() {
        let mut pos = Position::new();
        pos.set_sfen(crate::position::SFEN_HIRATE).unwrap();
        let dirty = ["5i5h", "5a5b", "5h5i", "5b5a"].map(|text| {
            let mv = pos.to_move(Move::from_usi(text).unwrap()).unwrap();
            assert!(pos.is_legal(mv));
            pos.do_move(mv, pos.gives_check(mv))
        });
        let mut ancestor = ThreatAncestor::new(&pos);
        for entry in dirty.iter().rev() {
            ancestor.undo(entry);
        }
        assert!(!ancestor.touched.is_empty());
        assert!(ancestor.changed_squares().is_empty());
        let mut removed = std::array::from_fn(|_| IndexList::new());
        let mut added = std::array::from_fn(|_| IndexList::new());
        assert!(append_threat_endpoint_diff(&ancestor, &mut removed, &mut added));
        assert!(removed.iter().chain(&added).all(IndexList::is_empty));
    }

    /// 駒打ち（手駒から打つ手）の差分更新テスト
    #[test]
    fn test_changed_indices_drop() {
        let mut pos = Position::new();
        pos.set_sfen("lnsgkgsnl/1r5b1/ppppppppp/9/9/9/PPPPPPPPP/1B5R1/LNSGKGSNL b - 1")
            .expect("startpos");
        // 角交換で手駒を作る: 7六歩 → 3四歩 → 8八角から2二角成 → 同銀
        for mv_str in &["7g7f", "3c3d", "8h2b+", "3a2b"] {
            let m = Move::from_usi(mv_str).unwrap();
            let gc = pos.gives_check(m);
            pos.do_move(m, gc);
        }
        // 先手の手駒に角がある状態。角を打つ。
        let m = Move::from_usi("B*5e").expect("B*5e");
        verify_incremental(&mut pos, m);
    }

    /// 玉が動く手（開き利き変化）の差分更新テスト
    #[test]
    fn test_changed_indices_king_move() {
        let mut pos = Position::new();
        // 玉が動ける局面（5九の王が 4八 or 6八 に移動可能）
        pos.set_sfen("lnsgkgsnl/1r5b1/ppppppppp/9/9/9/PPPPPPPPP/1BK4R1/LNSG1GSNL b - 1")
            .expect("sfen");
        let m = Move::from_usi("7h6h").expect("7h6h");
        verify_incremental(&mut pos, m);
    }

    /// 複数手を連続で差分更新して正当性を検証
    #[test]
    fn test_changed_indices_sequence() {
        let mut pos = Position::new();
        pos.set_sfen("lnsgkgsnl/1r5b1/ppppppppp/9/9/9/PPPPPPPPP/1B5R1/LNSGKGSNL b - 1")
            .expect("startpos");

        let move_sequence = ["7g7f", "3c3d", "2g2f", "8c8d", "2f2e", "8d8e"];
        for mv_str in &move_sequence {
            let m = Move::from_usi(mv_str).expect(mv_str);
            verify_incremental(&mut pos, m);
            let gc = pos.gives_check(m);
            pos.do_move(m, gc);
        }
    }

    /// 複数局面の全合法手で差分更新(append_changed)を full refresh と照合する網羅テスト。
    /// slider の blocker 変化(取り/成り/開き線/大駒打ち)を広くカバーするため、成駒・手駒(大駒含む)・
    /// 密集局面を入れる。
    #[test]
    fn test_changed_indices_all_legal_moves() {
        let sfens = [
            // 平手初形
            "lnsgkgsnl/1r5b1/ppppppppp/9/9/9/PPPPPPPPP/1B5R1/LNSGKGSNL b - 1",
            // 成駒(+B)・開き線のある中盤
            "+Bn1g2s1l/2skg2r1/ppppp1n1p/5bpp1/5p1P1/2P6/PP1PP1P1P/1SK2S1R1/LN1G1G1NL w Lp 24",
            // 両者が角を手駒に持つ複雑な中盤(大駒打ちが blocker 変化を生む)
            "l4S2l/4g1gs1/5p1p1/pr2N1pkp/4Gn3/PP3PPPP/2GPP4/1K7/L3r+s2L w BS2N5Pb 1",
            // 飛を手駒に持つ密集局面(飛打ち + 取り/成りが多い)
            "l6nl/5+P1gk/2np1S3/p1p4Pp/3P2Sp1/1PPb2P1P/P5GS1/R8/LN4bKL w RGgsn5p 1",
        ];
        for sfen in sfens {
            let mut pos = Position::new();
            pos.set_sfen(sfen).expect("valid sfen");
            let mut list = MoveList::new();
            generate_legal(&pos, &mut list);
            assert!(!list.is_empty(), "no legal moves for {sfen}");
            for &m in &list {
                // verify_incremental は内部で undo_move するため pos は不変。各手を独立検証。
                verify_incremental(&mut pos, m);
            }
        }
    }

    /// BonaPiece デコードのテスト
    #[test]
    fn test_decode_board_square_fb() {
        use super::super::bona_piece::{E_PAWN, F_PAWN};
        use super::super::bona_piece_halfka_hm_merged::{E_KING, F_KING};

        // ZERO → None
        assert!(decode_board_square_fb(BonaPiece::ZERO).is_none());

        // 手駒 → None
        assert!(decode_board_square_fb(BonaPiece::new(1)).is_none());

        // F_PAWN + 0 = sq=0
        let bp = BonaPiece::new(F_PAWN);
        assert_eq!(decode_board_square_fb(bp), Some(Square::from_u8(0).unwrap()));

        // E_PAWN + 40 = sq=40
        let bp = BonaPiece::new(E_PAWN + 40);
        assert_eq!(decode_board_square_fb(bp), Some(Square::from_u8(40).unwrap()));

        // F_KING + 10
        let bp = BonaPiece::new(F_KING as u16 + 10);
        assert_eq!(decode_board_square_fb(bp), Some(Square::from_u8(10).unwrap()));

        // E_KING + 40
        let bp = BonaPiece::new(E_KING as u16 + 40);
        assert_eq!(decode_board_square_fb(bp), Some(Square::from_u8(40).unwrap()));
    }

    /// BonaPiece から Threat 情報デコードのテスト
    #[test]
    fn test_decode_board_threat_info_fb() {
        use super::super::bona_piece::{E_HORSE, E_ROOK, F_HORSE, F_PAWN, F_ROOK};
        use super::super::bona_piece_halfka_hm_merged::F_KING;

        // F_PAWN + 40: Black Pawn at sq=40
        let bp = BonaPiece::new(F_PAWN + 40);
        let (color, class, pt, sq) = decode_board_threat_info_fb(bp).unwrap();
        assert_eq!(color, Color::Black);
        assert_eq!(class, ThreatClass::Pawn);
        assert_eq!(pt, PieceType::Pawn);
        assert_eq!(sq.raw(), 40);

        // Horse/Rook の並び順確認（BonaPiece では Horse が Rook より前）
        // F_HORSE: Black Horse
        let bp = BonaPiece::new(F_HORSE + 20);
        let (color, class, pt, sq) = decode_board_threat_info_fb(bp).unwrap();
        assert_eq!(color, Color::Black);
        assert_eq!(class, ThreatClass::Horse);
        assert_eq!(pt, PieceType::Horse);
        assert_eq!(sq.raw(), 20);

        // E_HORSE: White Horse
        let bp = BonaPiece::new(E_HORSE + 5);
        let (color, class, pt, sq) = decode_board_threat_info_fb(bp).unwrap();
        assert_eq!(color, Color::White);
        assert_eq!(class, ThreatClass::Horse);
        assert_eq!(pt, PieceType::Horse);
        assert_eq!(sq.raw(), 5);

        // F_ROOK: Black Rook
        let bp = BonaPiece::new(F_ROOK + 10);
        let (color, class, pt, sq) = decode_board_threat_info_fb(bp).unwrap();
        assert_eq!(color, Color::Black);
        assert_eq!(class, ThreatClass::Rook);
        assert_eq!(pt, PieceType::Rook);
        assert_eq!(sq.raw(), 10);

        // E_ROOK: White Rook
        let bp = BonaPiece::new(E_ROOK);
        let (color, class, pt, sq) = decode_board_threat_info_fb(bp).unwrap();
        assert_eq!(color, Color::White);
        assert_eq!(class, ThreatClass::Rook);
        assert_eq!(pt, PieceType::Rook);
        assert_eq!(sq.raw(), 0);

        // King → None
        let bp = BonaPiece::new(F_KING as u16);
        assert!(decode_board_threat_info_fb(bp).is_none());

        // ZERO → None
        assert!(decode_board_threat_info_fb(BonaPiece::ZERO).is_none());
    }

    /// 非取り成り手の差分更新テスト
    #[test]
    fn test_changed_indices_promotion_no_capture() {
        let mut pos = Position::new();
        // 歩が 3 段目にいて成れる局面
        pos.set_sfen("lnsgkgsnl/1r5b1/pppppp1pp/9/9/6P2/PPPPPP1PP/1B5R1/LNSGKGSNL b - 1")
            .expect("sfen");
        // 3四歩 → 3三歩成
        for mv_str in &["3f3e", "1c1d", "3e3d", "1d1e"] {
            let m = Move::from_usi(mv_str).unwrap();
            let gc = pos.gives_check(m);
            pos.do_move(m, gc);
        }
        let m = Move::from_usi("3d3c+").expect("3d3c+");
        verify_incremental(&mut pos, m);
    }

    /// 開き利き（スライダーの blocker が外れるケース）の差分更新テスト
    ///
    /// 飛車の前に歩がいて、歩が横に動くと飛車の利きが通る局面。
    #[test]
    fn test_changed_indices_discovered_attack() {
        let mut pos = Position::new();
        pos.set_sfen("lnsgkgsnl/1r5b1/ppppppppp/9/9/9/PPPPPPPPP/1B5R1/LNSGKGSNL b - 1")
            .expect("startpos");
        // 2六歩 → 8四歩 → 2五歩 → 8五歩: 飛車の前の歩が進んで利きが延びる
        let moves = ["2g2f", "8c8d", "2f2e", "8d8e"];
        for mv_str in &moves {
            let m = Move::from_usi(mv_str).expect(mv_str);
            verify_incremental(&mut pos, m);
            let gc = pos.gives_check(m);
            pos.do_move(m, gc);
        }
    }

    /// 取り返しの連続手の差分更新テスト
    #[test]
    fn test_changed_indices_recapture_sequence() {
        let mut pos = Position::new();
        pos.set_sfen("lnsgkgsnl/1r5b1/ppppppppp/9/9/9/PPPPPPPPP/1B5R1/LNSGKGSNL b - 1")
            .expect("startpos");
        // 角交換: 7六歩 → 3四歩 → 2二角成 → 同銀 → B*6e
        let moves = ["7g7f", "3c3d", "8h2b+", "3a2b"];
        for mv_str in &moves {
            let m = Move::from_usi(mv_str).unwrap();
            verify_incremental(&mut pos, m);
            let gc = pos.gives_check(m);
            pos.do_move(m, gc);
        }
    }

    // =========================================================================
    // needs_threat_refresh テスト (Phase 0: HM mirror ベースの refresh 判定)
    // =========================================================================

    use super::super::accumulator::{ChangedBonaPiece, DirtyPiece};
    use super::super::bona_piece::ExtBonaPiece;
    use super::super::bona_piece_halfka_hm_merged::{E_KING, F_KING};

    /// DirtyPiece を king move で組み立てるヘルパー
    fn make_king_move_dirty(king_color: Color, from_sq: Square, to_sq: Square) -> DirtyPiece {
        let (base_fb, base_fw) = match king_color {
            Color::Black => (F_KING, E_KING),
            Color::White => (E_KING, F_KING),
        };
        let old_fb = BonaPiece::new(base_fb as u16 + from_sq.index() as u16);
        let new_fb = BonaPiece::new(base_fb as u16 + to_sq.index() as u16);
        let old_fw = BonaPiece::new(base_fw as u16 + from_sq.inverse().index() as u16);
        let new_fw = BonaPiece::new(base_fw as u16 + to_sq.inverse().index() as u16);

        let mut dp = DirtyPiece::new();
        dp.dirty_num = 1;
        dp.changed_piece[0] = ChangedBonaPiece {
            old_piece: ExtBonaPiece {
                fb: old_fb,
                fw: old_fw,
            },
            new_piece: ExtBonaPiece {
                fb: new_fb,
                fw: new_fw,
            },
        };
        dp.king_moved[king_color as usize] = true;
        dp
    }

    /// 玉が動いていない → refresh 不要
    #[test]
    fn test_needs_threat_refresh_no_king_move() {
        let dp = DirtyPiece::new(); // king_moved = [false, false]
        let king_sq = Square::from_u8(40).unwrap(); // 5五
        assert!(!needs_threat_refresh(&dp, king_sq, Color::Black));
        assert!(!needs_threat_refresh(&dp, king_sq, Color::White));
    }

    /// 先手玉が同じ HM zone 内で動いた → refresh 不要
    ///
    /// HM zone は file >= 5 (perspective 基準) で判定。
    /// 先手玉が 5九 (file=4, rank=8, raw=44) → 4九 (file=3, rank=8, raw=35)
    /// file 4 → file 3 は両方とも同じ zone (file < 5 → !threat_mirror)
    #[test]
    fn test_needs_threat_refresh_black_same_zone() {
        let from = Square::from_u8(44).unwrap(); // 5九 (file=4)
        let to = Square::from_u8(35).unwrap(); // 4九 (file=3)
        let dp = make_king_move_dirty(Color::Black, from, to);
        assert!(!threat_mirror(from, Color::Black));
        assert!(!threat_mirror(to, Color::Black));
        assert!(!needs_threat_refresh(&dp, to, Color::Black));
    }

    /// 先手玉が HM mirror 境界を跨いだ場合は HM 有効時のみ refresh
    ///
    /// 5九 (file=4, !mirror) → 6九 (file=5, mirror)
    #[test]
    fn test_needs_threat_refresh_black_cross_boundary() {
        let from = Square::from_u8(44).unwrap(); // 5九 (file=4)
        let to = Square::from_u8(53).unwrap(); // 6九 (file=5)
        let dp = make_king_move_dirty(Color::Black, from, to);
        assert!(!threat_mirror(from, Color::Black));
        assert_eq!(threat_mirror(to, Color::Black), THREAT_HALF_MIRROR);
        assert_eq!(needs_threat_refresh(&dp, to, Color::Black), THREAT_HALF_MIRROR);
    }

    /// 後手玉が同じ HM zone 内で動いた → refresh 不要
    ///
    /// White perspective では `threat_mirror` 内部で sq.inverse() が適用される。
    /// absolute file 4 → inverted file 4 (!mirror)
    /// absolute file 5 → inverted file 3 (!mirror)
    /// よって absolute file 4→5 (5一→6一) は両方 !mirror で同じ zone
    #[test]
    fn test_needs_threat_refresh_white_same_zone() {
        let from = Square::from_u8(36).unwrap(); // 5一 (file=4)
        let to = Square::from_u8(45).unwrap(); // 6一 (file=5)
        let dp = make_king_move_dirty(Color::White, from, to);
        assert!(!threat_mirror(from, Color::White));
        assert!(!threat_mirror(to, Color::White));
        assert!(!needs_threat_refresh(&dp, to, Color::White));
    }

    /// 後手玉が HM mirror 境界を跨いだ場合は HM 有効時のみ refresh
    ///
    /// absolute file 4 → inverted file 4 (!mirror)
    /// absolute file 3 → inverted file 5 (mirror)
    /// よって absolute file 4→3 (5一→4一) は境界跨ぎ
    #[test]
    fn test_needs_threat_refresh_white_cross_boundary() {
        let from = Square::from_u8(36).unwrap(); // 5一 (file=4)
        let to = Square::from_u8(27).unwrap(); // 4一 (file=3)
        let dp = make_king_move_dirty(Color::White, from, to);
        assert!(!threat_mirror(from, Color::White));
        assert_eq!(threat_mirror(to, Color::White), THREAT_HALF_MIRROR);
        assert_eq!(needs_threat_refresh(&dp, to, Color::White), THREAT_HALF_MIRROR);
    }

    /// 先手玉が動いたが、perspective=White の needs_threat_refresh は false
    ///
    /// 先手玉の移動は White perspective の king_moved[White] を変えない
    #[test]
    fn test_needs_threat_refresh_other_perspective_unaffected() {
        let from = Square::from_u8(44).unwrap();
        let to = Square::from_u8(53).unwrap();
        let dp = make_king_move_dirty(Color::Black, from, to);

        // Black の king_moved = true, White の king_moved = false
        assert!(dp.king_moved[Color::Black as usize]);
        assert!(!dp.king_moved[Color::White as usize]);

        // White perspective から見ると King は動いていない
        let white_king_sq = Square::from_u8(36).unwrap();
        assert!(!needs_threat_refresh(&dp, white_king_sq, Color::White));
    }

    /// extract_prev_king_sq が dirty_piece から正しく prev king sq を取り出せるか
    #[test]
    fn test_extract_prev_king_sq() {
        // 先手玉: 5九 → 6九
        let dp = make_king_move_dirty(
            Color::Black,
            Square::from_u8(44).unwrap(),
            Square::from_u8(53).unwrap(),
        );
        assert_eq!(extract_prev_king_sq(&dp, Color::Black), Some(Square::from_u8(44).unwrap()));

        // 後手玉: 5一 → 6一
        let dp = make_king_move_dirty(
            Color::White,
            Square::from_u8(36).unwrap(),
            Square::from_u8(45).unwrap(),
        );
        assert_eq!(extract_prev_king_sq(&dp, Color::White), Some(Square::from_u8(36).unwrap()));
    }

    #[cfg(feature = "king-features")]
    #[test]
    fn pin_rows_exclude_blocker_behind_a_checking_slider() {
        let mut pos = Position::new();
        pos.set_sfen("k3r4/9/9/9/9/4G4/4r4/9/4K4 b - 1").unwrap();
        assert!(pos.blockers_for_king(Color::Black).is_not_empty());
        assert_eq!(PinRows::collect(&pos).squares, [Bitboard::EMPTY; 2]);
        pos.set_sfen("k3r4/9/9/9/9/4G4/9/9/4K4 b - 1").unwrap();
        assert_eq!(PinRows::collect(&pos).squares[0].count(), 1);
    }
}
