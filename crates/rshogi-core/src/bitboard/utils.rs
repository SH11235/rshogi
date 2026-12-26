//! Bitboard ユーティリティ関数

/// 64bit整数の最上位ビット位置を返す（MSB: Most Significant Bit）
///
/// # Arguments
/// * `x` - 入力値
///
/// # Returns
/// - `x != 0`: 最上位ビットの位置（0-63）
/// - `x == 0`: 0（未定義動作を避けるため）
///
/// # Examples
/// ```ignore
/// assert_eq!(msb64(0b1000), 3);
/// assert_eq!(msb64(0x8000_0000_0000_0000), 63);
/// assert_eq!(msb64(0), 0);
/// ```
#[inline(always)]
pub fn msb64(x: u64) -> u32 {
    if x == 0 { 0 } else { 63 - x.leading_zeros() }
}
