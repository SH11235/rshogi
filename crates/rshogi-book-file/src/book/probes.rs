//! たくさんの局面をファイルの順に引くための列。

use super::Format;
use crate::error::{Error, Result};
use crate::key::{Board, Key};

/// 引く局面の列。局面ごとに、ファイルでの並び順の鍵と、呼ぶ側の印を持つ。
#[derive(Debug)]
pub(crate) struct Probes<T> {
    format: Format,
    /// 並び順の鍵をつなげたもの。1 つずつ確保すると、数百万件で管理の領域が中身より大きくなる。
    keys: Vec<u8>,
    items: Vec<Probe<T>>,
}

#[derive(Clone, Copy, Debug)]
struct Probe<T> {
    start: u32,
    len: u8,
    tag: T,
}

impl<T: Copy> Probes<T> {
    pub(crate) fn new(format: Format) -> Self {
        Self {
            format,
            keys: Vec::new(),
            items: Vec::new(),
        }
    }

    pub(crate) fn len(&self) -> usize {
        self.items.len()
    }

    /// 鍵の量。
    pub(crate) fn key_bytes(&self) -> usize {
        self.keys.len()
    }

    pub(crate) fn clear(&mut self) {
        self.keys.clear();
        self.items.clear();
    }

    pub(crate) fn push(&mut self, board: &Board, tag: T) -> Result<()> {
        let start = u32::try_from(self.keys.len())
            .map_err(|_| Error::TooLarge("一度に引く局面が多すぎます".to_string()))?;
        match self.format {
            Format::Ybb { .. } => self.keys.extend_from_slice(board.key()?.as_bytes()),
            Format::Db(_) => board.push_sfen(&mut self.keys),
        }
        self.items.push(Probe {
            start,
            // SFEN は長くても 200 byte に届かない。
            len: (self.keys.len() - start as usize) as u8,
            tag,
        });
        Ok(())
    }

    /// ファイルの順に並べ替える。同じ局面は足した順のまま。
    pub(crate) fn sort(&mut self) {
        let keys = &self.keys;
        let key = |probe: &Probe<T>| &keys[probe.start as usize..][..usize::from(probe.len)];
        self.items
            .sort_unstable_by(|a, b| key(a).cmp(key(b)).then(a.start.cmp(&b.start)));
    }

    /// `i` 件目の並び順の鍵と印。
    pub(crate) fn get(&self, i: usize) -> (&[u8], T) {
        let probe = &self.items[i];
        (&self.keys[probe.start as usize..][..usize::from(probe.len)], probe.tag)
    }

    /// `i` 件目の局面。
    pub(crate) fn board(&self, i: usize) -> Result<Board> {
        let (key, _) = self.get(i);
        let board = match self.format {
            Format::Ybb { .. } => {
                key.try_into().ok().and_then(|key| Key::from_bytes(key).board().ok())
            }
            Format::Db(_) => Board::parse(key).map(|(board, _)| board),
        };
        board.ok_or_else(|| Error::Format("局面の鍵が壊れています".to_string()))
    }
}
