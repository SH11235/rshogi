//! 大きな表を 2 MiB ページに載せるための確保。
//!
//! 履歴表のように全体で数十 MiB あり、探索がばらばらの行を読む表は、4 KiB ページのままだと
//! TLB に収まらない。

/// すべて 0 の `T` をヒープに確保する。Linux では、まだ触れていない領域に 2 MiB ページを要求する。
///
/// ページの大きさは OS が決め、要求が通らなくても 4 KiB ページのまま使える。
///
/// # Safety
/// `T` は全 bit が 0 の値を有効な値として持つこと。
pub(crate) unsafe fn new_zeroed_box<T>() -> Box<T> {
    let table = Box::<T>::new_zeroed();
    request(table.as_ptr().cast(), size_of::<T>());
    // SAFETY: 全 bit が 0 で有効な型であることは呼び出し側が保証する。
    unsafe { table.assume_init() }
}

/// すべて 0 の `T` を `len` 個ヒープに確保する。ページの扱いは [`new_zeroed_box`] と同じ。
///
/// # Safety
/// `T` は全 bit が 0 の値を有効な値として持つこと。
pub(crate) unsafe fn new_zeroed_slice<T>(len: usize) -> Box<[T]> {
    let table = Box::<[T]>::new_zeroed_slice(len);
    request(table.as_ptr().cast(), size_of_val(&*table));
    // SAFETY: 全 bit が 0 で有効な型であることは呼び出し側が保証する。
    unsafe { table.assume_init() }
}

/// 領域のうち 2 MiB 境界で区切れる範囲に 2 MiB ページを要求する。
#[cfg(any(target_os = "linux", target_os = "android"))]
fn request(start: *const u8, len: usize) {
    const SIZE: usize = 2 * 1024 * 1024;
    let head = start.align_offset(SIZE);
    let Some(len) = len.checked_sub(head).map(|rest| rest / SIZE * SIZE).filter(|&len| len != 0)
    else {
        return;
    };
    // SAFETY: start から head + len バイトは呼び出し元が確保した領域の中にあり、head の後ろは
    // ページ境界。MADV_HUGEPAGE は配置のヒントで、内容も有効な範囲も変えない。
    if unsafe { libc::madvise(start.add(head).cast_mut().cast(), len, libc::MADV_HUGEPAGE) } != 0 {
        log::debug!("huge pages unavailable: {}", std::io::Error::last_os_error());
    }
}

#[cfg(not(any(target_os = "linux", target_os = "android")))]
fn request(_start: *const u8, _len: usize) {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tables_are_zeroed_and_writable_at_any_size() {
        for len in [0, 1, 4096, (2 << 20) + 3, 9 << 20] {
            // SAFETY: u8 は 0 が有効な値。
            let mut table = unsafe { new_zeroed_slice::<u8>(len) };
            assert_eq!(table.len(), len);
            assert!(table.iter().all(|&byte| byte == 0));
            table.fill(7);
            assert!(table.iter().all(|&byte| byte == 7));
        }
        // SAFETY: u64 の配列は 0 が有効な値。
        let table = unsafe { new_zeroed_box::<[u64; 1 << 20]>() };
        assert!(table.iter().all(|&word| word == 0));
    }
}
