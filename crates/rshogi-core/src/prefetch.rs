//! 置換表プリフェッチのトレイト定義
//!
//! 探索中に次の局面の置換表エントリを事前にキャッシュに読み込むことで、
//! メモリアクセスのレイテンシを隠蔽します。

use crate::types::Color;

/// 置換表のプリフェッチを行うトレイト
///
/// 探索中に `do_move` 実行時に次の局面のTTエントリをプリフェッチすることで、
/// 実際のTT参照時にはキャッシュにヒットしやすくなります。
/// 通常手では局面更新前に子局面のキーを計算してプリフェッチします。
pub(crate) trait TtPrefetch {
    /// 指定されたキーと手番に対応する置換表エントリをプリフェッチする
    fn prefetch(&self, key: u64, side_to_move: Color);
}

/// プリフェッチを行わないダミー実装
///
/// 探索以外の用途（局面生成、棋譜再生、テストなど）で使用します。
/// TTが初期化されていない場合や、プリフェッチが不要な場面で利用されます。
pub(crate) struct NoPrefetch;

impl TtPrefetch for NoPrefetch {
    #[inline]
    fn prefetch(&self, _key: u64, _side_to_move: Color) {}
}

/// 読み取り用に L1 へ保持するプリフェッチ (`PRFM PLDL1KEEP`)。x86_64 の `_MM_HINT_T0` に当たる。
///
/// # Safety
///
/// `ptr` は生存中の領域を指すこと。
#[cfg(target_arch = "aarch64")]
#[inline(always)]
pub(crate) unsafe fn prefetch_read_l1(ptr: *const u8) {
    // SAFETY: 呼び出し側が ptr の生存を保証する。PRFM はメモリを書き換えないヒント命令。
    unsafe {
        core::arch::asm!(
            "prfm pldl1keep, [{0}]",
            in(reg) ptr,
            options(nostack, preserves_flags, readonly)
        );
    }
}
