//! この crate のエラーと、長い処理の進み具合。

use crate::key::Key;
use std::collections::TryReserveError;
use std::fmt;
use std::io;
use std::ops::ControlFlow;

/// 定跡ファイルの処理で起きるエラー。
#[derive(Debug)]
pub enum Error {
    /// 読み取り・書き込みの失敗。
    Io(io::Error),
    /// ファイルの中身が形式に合わない。
    Format(String),
    /// 索引が壊れているか、この定跡のものでないか、作り終えていない。作り直せば使える。
    Index(String),
    /// ファイルが途中で切れている。中身がファイルの終わりより先を指しているときも含む。
    Truncated(String),
    /// 局面が鍵の昇順に並んでいないので、位置を二分探索で引けない。
    Unsorted,
    /// `sfen` 行の書き方が違うので、並び順の鍵で引けない。[`sort_db`](crate::write::sort_db) で揃えられる。
    NotCanonical(String),
    /// 先手と後手の両方が王手をかけ続ける循環があり、値を決められない。
    MutualCheck {
        /// 該当する局面の番号。
        nodes: Vec<u32>,
        /// 該当する局面のうち先頭の数局面。番号だけで解いたときは空。
        keys: Vec<Key>,
    },
    /// 元の定跡が同じ千日手の値で伝播済みでないので、影響する所だけでは解けない。中身は合わない局面と手。
    NotPropagated(String),
    /// 扱える大きさを超えている。
    TooLarge(String),
    /// 書き出す形式で表せる範囲を超えている。
    OutOfRange(String),
    /// メモリを確保できない。
    OutOfMemory(TryReserveError),
    /// 進み具合のコールバックが止めた。
    Cancelled,
}

/// この crate の処理の結果。
pub type Result<T> = std::result::Result<T, Error>;

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(e) => write!(f, "読み書きに失敗しました: {e}"),
            Self::Format(message) => write!(f, "定跡の形式に合いません: {message}"),
            Self::Index(message) => write!(f, "索引を使えません: {message}"),
            Self::Truncated(message) => write!(f, "定跡が途中で切れています: {message}"),
            Self::Unsorted => f.write_str("定跡の局面が並んでいません"),
            Self::NotCanonical(message) => {
                write!(f, "sfen 行の書き方が違うので、局面を引けません: {message}")
            }
            Self::MutualCheck { nodes, keys } => {
                write!(f, "双方が王手をかけ続ける循環が {} 局面にあります", nodes.len())?;
                keys.iter()
                    .filter_map(|key| key.sfen().ok())
                    .try_for_each(|x| write!(f, "\n{x}"))
            }
            Self::NotPropagated(at) => write!(f, "元の定跡が伝播済みではありません: {at}"),
            Self::TooLarge(message) => write!(f, "大きすぎて扱えません: {message}"),
            Self::OutOfRange(message) => write!(f, "書き出す形式の範囲を超えます: {message}"),
            Self::OutOfMemory(e) => write!(f, "メモリが足りません: {e}"),
            Self::Cancelled => f.write_str("中止しました"),
        }
    }
}

impl std::error::Error for Error {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Io(e) => Some(e),
            Self::OutOfMemory(e) => Some(e),
            _ => None,
        }
    }
}

impl From<io::Error> for Error {
    fn from(e: io::Error) -> Self {
        Self::Io(e)
    }
}

impl From<TryReserveError> for Error {
    fn from(e: TryReserveError) -> Self {
        Self::OutOfMemory(e)
    }
}

/// 長い処理の進み具合。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Progress {
    /// 今の段。
    pub phase: Phase,
    /// 済んだ量。単位は段によって違う。
    pub done: u64,
    /// 全体の量。分からなければ 0。
    pub total: u64,
}

/// 長い処理の段。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Phase {
    /// 索引を作る。
    Index,
    /// 局面を順に読む。
    Read,
    /// 手を進めて行き先を引く。
    Link,
    /// 評価値を解く。
    Solve,
    /// 書き出す。
    Write,
    /// 似た局面を探す。
    Search,
    /// 切り出す。
    Cut,
    /// 親を探す。
    Parents,
}

/// 進み具合を受け取り、続けるかを返す。
pub type Observer<'a> = dyn FnMut(Progress) -> ControlFlow<()> + 'a;

/// `observer` に進み具合を渡し、止めるよう返されたら [`Error::Cancelled`] にする。
pub fn report(observer: &mut Observer<'_>, phase: Phase, done: u64, total: u64) -> Result<()> {
    match observer(Progress { phase, done, total }) {
        ControlFlow::Continue(()) => Ok(()),
        ControlFlow::Break(()) => Err(Error::Cancelled),
    }
}
