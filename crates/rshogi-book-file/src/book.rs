//! 定跡ファイルを、全体を読まずに引く・順に読む。
//!
//! ファイルを決まった大きさの塊に分け、塊ごとに読んで持ち越す。隣の塊を続けて引くときは、先の塊も 1 回で
//! 読む。局面の場所は塊の番号の二分探索で絞る。
//! 塊の先頭の鍵だけを集めた索引 ([`BookFile::index_step`]) があれば、読むのは答えのある塊だけになる。
//!
//! `.db` は手数を除いた SFEN のバイト順、`.ybb` は PackedSfen のバイト順に並ぶので、同じ局面の集合でも
//! 順番が違う。順番の比べ方は [`Format::sort_key`] に集めてある。

mod cache;
mod entries;
mod index;
pub(crate) mod lines;
pub(crate) mod probes;

use std::cell::{Ref, RefCell};
use std::ops::Range;

pub use self::entries::Entries;

use self::cache::{Area, Cache};
use self::index::Index;
use self::lines::{
    BOM, Line, MAX_SFEN_LINE, bad_sfen, check_canonical, check_last_value, check_sfen_line,
    classify, columns, find_newline, parse_entry, strip_ply,
};
use crate::error::{Error, Observer, Phase, Progress, Result, report};
use crate::key::{Board, BookMove, Key};
use crate::source::ReadAt;

pub(crate) const YBB_MAGIC: &[u8; 16] = b"YANE-BINBOOK-V1\0";
pub(crate) const YBB_HEADER_BYTES: u64 = 32;
pub(crate) const YBB_RECORD_BYTES: u64 = 44;

const YBB_BLOCK_BYTES: usize = 16 << 10;
const DB_BLOCK_BYTES: usize = 64 << 10;
/// 開くときに並びを確かめる塊の数。塊の中は全部の局面を比べる。
const ORDER_SAMPLES: u64 = 32;
/// これより長い 1 局面は、改行の無い別のファイルを読んでいるとみなす。1 回に確保する量の上限も兼ねる。
pub(crate) const MAX_ENTRY_BYTES: u64 = 64 << 20;

/// 定跡の 1 行。
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Row {
    /// 指し手。
    pub mv: BookMove,
    /// 手番側から見た値。
    pub value: i32,
    /// 値が書かれているか。`.db` で値の列が無いか、`i32` の整数として読めなければ `false` で、[`Row::value`] は 0。
    ///
    /// 値の無い手も、計算では 0 とし、新しく書く行には 0 と書く。伝え直した値を重ねた
    /// [`Overlay`](crate::layer::Overlay) から引くと、同じ値の手が並んで 1 下がり、[`Row::value`] が -1 の
    /// ことがある。書き出す値も -1 になる。
    pub scored: bool,
    /// 深さ。`.ybb` が持っていなければ 0。
    pub depth: i32,
    /// 採択回数。`.db` で省かれていれば 1、`.ybb` は持たないので 0。
    pub count: u64,
}

/// 1 局面。
#[derive(Clone, PartialEq, Eq, Debug, Default)]
pub struct Entry {
    /// 局面。
    pub key: Key,
    /// ファイルに書かれた手数。正しいとは限らない。無ければ 0。
    pub ply: u16,
    /// 手。ファイルに書かれた順。
    pub rows: Vec<Row>,
}

impl Entry {
    /// 盤を 180 度回して先後を入れ替えた局面と手にする。値は手番側から見たものなので変わらない。
    pub fn flipped(mut self) -> Result<Self> {
        self.key = self.key.flipped()?;
        flip_moves(&mut self.rows);
        Ok(self)
    }
}

fn flip_moves(rows: &mut [Row]) {
    for row in rows {
        row.mv = row.mv.flipped();
    }
}

/// [`BookFile::find_either`] の結果。
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Found {
    /// 引いた向きの局面と手。
    pub entry: Entry,
    /// 定跡には反転した向きで載っているか。
    pub flipped: bool,
}

impl Found {
    /// 定跡に載っている向きの局面と手。
    pub(crate) fn recorded(self) -> Result<Entry> {
        if self.flipped {
            self.entry.flipped()
        } else {
            Ok(self.entry)
        }
    }
}

/// `.db` の書き方の違い。
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct DbStyle {
    /// 改行が CRLF か。
    pub crlf: bool,
    /// 手の行に 5 列目 (採択回数) を書くか。
    pub count: bool,
}

/// 定跡ファイルの形式。
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Format {
    /// テキストの `.db`。
    Db(DbStyle),
    /// バイナリの `.ybb`。
    Ybb {
        /// 手ごとに depth を持つか。
        depth: bool,
    },
}

impl Format {
    /// この形式のファイルでの並び順。返したバイト列の大小が、局面の前後になる。
    pub fn sort_key(self, key: &Key) -> Result<Vec<u8>> {
        match self {
            Self::Ybb { .. } => Ok(key.as_bytes().to_vec()),
            Self::Db(_) => {
                let mut sfen = Vec::with_capacity(96);
                key.board()?.push_sfen(&mut sfen);
                Ok(sfen)
            }
        }
    }
}

/// 開くときの設定。
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Options {
    /// 読んだ塊を持ち越す量の上限。
    pub cache_bytes: usize,
    /// 1 回で読む塊の大きさ。`None` なら `.ybb` は 16 KiB、`.db` は 64 KiB。
    pub block_bytes: Option<usize>,
}

impl Default for Options {
    fn default() -> Self {
        Self {
            cache_bytes: 16 << 20,
            block_bytes: None,
        }
    }
}

/// 局面のファイルでの場所。
///
/// `.db` ではバイト位置、`.ybb` では局面の番号 (0 から) で表す。
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Slot {
    /// 載っていればその局面の範囲。載っていなければ、差し込む場所を表す空の範囲。
    pub span: Range<u64>,
    /// 載っているか。
    pub found: bool,
}

/// `.ybb` の index の 1 件。
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct YbbRecord {
    /// 局面。
    pub key: Key,
    /// 手の領域の先頭からのバイト位置。
    pub offset: u64,
    /// 手数。
    pub ply: u16,
    /// 手の数。
    pub count: u16,
}

impl YbbRecord {
    pub(crate) fn parse(bytes: &[u8; YBB_RECORD_BYTES as usize]) -> Self {
        let [key @ .., o0, o1, o2, o3, o4, o5, o6, o7, p0, p1, c0, c1] = *bytes;
        Self {
            key: Key::from_bytes(key),
            offset: u64::from_le_bytes([o0, o1, o2, o3, o4, o5, o6, o7]),
            ply: u16::from_le_bytes([p0, p1]),
            count: u16::from_le_bytes([c0, c1]),
        }
    }
}

/// `.ybb` の区画。
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct YbbLayout {
    /// 局面数。
    pub positions: u64,
    /// 1 手のバイト数 (4 か 6)。
    pub row_bytes: u64,
    /// 手の領域の先頭のバイト位置。
    pub rows_start: u64,
}

/// `.db` の区画。
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct DbLayout {
    /// 最初の `sfen` 行のバイト位置。局面が無ければファイルの大きさ。
    pub entries_start: u64,
    /// `# NOE:` の行に書かれた局面数。書いた道具の申告なので、中身と合うとは限らない。
    pub declared_positions: Option<u64>,
}

/// 形式ごとの区画。
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Layout {
    /// テキストの `.db`。
    Db(DbLayout),
    /// バイナリの `.ybb`。
    Ybb(YbbLayout),
}

/// 開いた定跡ファイル。
#[derive(Debug)]
pub struct BookFile<S> {
    source: S,
    size: u64,
    format: Format,
    layout: Layout,
    /// `.db`: 塊の大きさ。`.ybb`: 手の領域の塊の大きさ。
    block_bytes: u64,
    /// `.ybb` の index の 1 塊の局面数。
    group: u64,
    cache: RefCell<Cache>,
    index: Index,
}

impl<S: ReadAt> BookFile<S> {
    /// 定跡を開く。形式を見分け、header と、抜き取った塊の並びを確かめる。全体は読まない。
    ///
    /// 並んでいなければ [`Error::Unsorted`]、`sfen` 行の書き方が違えば [`Error::NotCanonical`]。抜き取りで
    /// 見つからなかった分は、索引を作るときと [`Entries`] で読むときに見つかる。それまでは、載っている局面を
    /// 引けないことがある。
    ///
    /// `.db` が最後の手の値の符号で終わっていれば、途中で切れているので [`Error::Truncated`]。
    pub fn open(source: S) -> Result<Self> {
        Self::open_with(source, Options::default())
    }

    /// 設定を指定して開く。
    pub fn open_with(source: S, options: Options) -> Result<Self> {
        let size = source.size();
        let mut head = vec![0; size.min(YBB_HEADER_BYTES) as usize];
        source.read_at(0, &mut head)?;
        if head.starts_with(YBB_MAGIC) {
            Self::open_ybb(source, options, &head)
        } else {
            Self::open_db(source, options)
        }
    }

    fn open_ybb(source: S, options: Options, head: &[u8]) -> Result<Self> {
        let size = source.size();
        let Ok(head) = <[u8; YBB_HEADER_BYTES as usize]>::try_from(head) else {
            return Err(Error::Truncated("header".to_string()));
        };
        let (numbers, _) = head[YBB_MAGIC.len()..].as_chunks();
        let [positions, flags] = [numbers[0], numbers[1]].map(u64::from_le_bytes);
        if flags > 1 {
            return Err(Error::Format(format!("知らない flags です: {flags:#x}")));
        }
        let rows_start = positions
            .checked_mul(YBB_RECORD_BYTES)
            .and_then(|bytes| bytes.checked_add(YBB_HEADER_BYTES))
            .filter(|&end| end <= size)
            .ok_or_else(|| {
                Error::Truncated(format!("{size} byte のファイルに {positions} 局面は入りません"))
            })?;
        let block_bytes = options
            .block_bytes
            .unwrap_or(YBB_BLOCK_BYTES)
            .clamp(YBB_RECORD_BYTES as usize, MAX_ENTRY_BYTES as usize);
        let book = Self {
            source,
            size,
            format: Format::Ybb { depth: flags == 1 },
            layout: Layout::Ybb(YbbLayout {
                positions,
                row_bytes: if flags == 1 { 6 } else { 4 },
                rows_start,
            }),
            block_bytes: block_bytes as u64,
            group: block_bytes as u64 / YBB_RECORD_BYTES,
            cache: RefCell::new(Cache::new(options.cache_bytes, block_bytes)),
            index: Index::default(),
        };
        book.check_samples()?;
        Ok(book)
    }

    fn open_db(source: S, options: Options) -> Result<Self> {
        let size = source.size();
        let block_bytes = options
            .block_bytes
            .unwrap_or(DB_BLOCK_BYTES)
            // 塊の終わりから始まる局面を読み足せるよう、1 局面の上限より小さくする。
            .clamp(64, MAX_ENTRY_BYTES as usize / 4);
        let mut book = Self {
            source,
            size,
            format: Format::Db(DbStyle {
                crlf: false,
                count: true,
            }),
            layout: Layout::Db(DbLayout {
                entries_start: size,
                declared_positions: None,
            }),
            block_bytes: block_bytes as u64,
            group: 0,
            cache: RefCell::new(Cache::new(options.cache_bytes, db_page_bytes(block_bytes))),
            index: Index::default(),
        };
        let mut style = DbStyle {
            crlf: false,
            count: true,
        };
        let mut layout = DbLayout {
            entries_start: size,
            declared_positions: None,
        };
        for block in 0..book.blocks() {
            let page = book.page(block)?;
            if block == 0 {
                style = page.style(0);
                layout.declared_positions = page.declared_positions();
            }
            let first = page.sfen_from(0)?.map(|(start, _)| start);
            if !page.is_only_comments(first.unwrap_or(page.block_bytes + 1)) {
                return Err(no_position());
            }
            if let Some(start) = first {
                style = page.style(start);
                layout.entries_start = page.offset + start as u64;
                break;
            }
        }
        book.format = Format::Db(style);
        book.layout = Layout::Db(layout);
        if layout.entries_start == size {
            // 局面が無いことは全部読んで分かったので、引くたびに読み直さない。
            book.index.next = size;
            book.index.complete = true;
            return Ok(book);
        }
        // 塊は次の塊の頭まで読むので、この位置を含む塊はファイルの終わりまで届く。
        let tail = book.block_of(size.saturating_sub(MAX_SFEN_LINE as u64));
        check_last_value(&book.page(tail)?.bytes)?;
        book.check_samples()?;
        Ok(book)
    }

    /// 等間隔に抜き取った塊の中と、塊どうしの並びを確かめる。
    fn check_samples(&self) -> Result<()> {
        let blocks = self.blocks();
        let samples = blocks.min(ORDER_SAMPLES);
        let mut last: Vec<u8> = Vec::new();
        for i in 0..samples {
            // 最初と最後の塊を必ず含める。
            let block = if samples == 1 {
                0
            } else {
                (u128::from(blocks - 1) * u128::from(i) / u128::from(samples - 1)) as u64
            };
            match self.layout {
                Layout::Ybb(layout) => self.check_group(layout, block, &mut last)?,
                Layout::Db(_) => self.page(block)?.check_order(&mut last)?,
            }
        }
        if let Layout::Db(_) = self.layout {
            // 途中で切れたファイルは最後の sfen 行が壊れていることがある。最後の塊に無ければ前を見る。
            for block in (0..blocks).rev() {
                let page = self.page(block)?;
                if page.sfen_from(0)?.is_some() {
                    return page.check_order(&mut Vec::new());
                }
            }
        }
        Ok(())
    }

    fn check_group(&self, layout: YbbLayout, group: u64, last: &mut Vec<u8>) -> Result<()> {
        let records = self.group_records(layout, group)?;
        for (i, bytes) in records.as_chunks().0.iter().enumerate() {
            let record = YbbRecord::parse(bytes);
            if !last.is_empty() && last.as_slice() >= record.key.as_bytes().as_slice() {
                return Err(Error::Unsorted);
            }
            last.clear();
            last.extend_from_slice(record.key.as_bytes());
            self.rows_range(layout, &record)?;
            if i == 0 {
                record.key.board()?;
            }
        }
        Ok(())
    }

    /// 読み取り口。
    pub fn source(&self) -> &S {
        &self.source
    }

    /// ファイルの大きさ。
    pub fn size(&self) -> u64 {
        self.size
    }

    /// 形式。
    pub fn format(&self) -> Format {
        self.format
    }

    /// 区画。
    pub fn layout(&self) -> Layout {
        self.layout
    }

    /// 局面数。`.db` は索引ができるまで `None`。
    pub fn positions(&self) -> Option<u64> {
        match self.layout {
            Layout::Ybb(layout) => Some(layout.positions),
            Layout::Db(_) => self.index.complete.then_some(self.index.positions),
        }
    }

    /// 手の数。索引ができるまで `None`。
    pub fn rows(&self) -> Option<u64> {
        self.index.complete.then_some(self.index.rows)
    }

    /// 局面を引く。手が 0 件で載っている局面も返す。
    pub fn find(&self, key: &Key) -> Result<Option<Entry>> {
        self.find_sorted(&self.format.sort_key(key)?)
    }

    /// 並び順の鍵 ([`Format::sort_key`]) で局面を引く。
    pub(crate) fn find_sorted(&self, sort_key: &[u8]) -> Result<Option<Entry>> {
        let (place, found) = self.lower_bound(sort_key)?;
        if !found {
            return Ok(None);
        }
        let mut entry = Entry::default();
        match self.layout {
            Layout::Ybb(layout) => {
                let record = self.record(layout, place)?;
                entry.key = record.key;
                entry.ply = record.ply;
                self.read_rows(layout, &record, &mut entry.rows)?;
            }
            Layout::Db(_) => {
                self.db_entry(place, true, &mut entry)?;
            }
        }
        Ok(Some(entry))
    }

    /// 局面が載っているか。手は読まない。
    pub fn contains(&self, key: &Key) -> Result<bool> {
        Ok(self.lower_bound(&self.format.sort_key(key)?)?.1)
    }

    /// 局面を引き、無ければ反転した局面を引く。反転で当たったときの手は、引いた向きに直して返す。
    pub fn find_either(&self, key: &Key) -> Result<Option<Found>> {
        if let Some(entry) = self.find(key)? {
            return Ok(Some(Found {
                entry,
                flipped: false,
            }));
        }
        let found = self.find(&key.flipped()?)?;
        Ok(found.map(|mut entry| {
            entry.key = *key;
            flip_moves(&mut entry.rows);
            Found {
                entry,
                flipped: true,
            }
        }))
    }

    /// 局面の場所。載っていなければ差し込む場所。
    pub fn locate(&self, key: &Key) -> Result<Slot> {
        let (start, found) = self.lower_bound(&self.format.sort_key(key)?)?;
        let end = match self.layout {
            _ if !found => start,
            Layout::Ybb(_) => start + 1,
            Layout::Db(_) => self.db_entry(start, false, &mut Entry::default())?,
        };
        Ok(Slot {
            span: start..end,
            found,
        })
    }

    /// 全局面を順に読む。
    pub fn entries(&self) -> Entries<'_, S> {
        self.entries_from(0)
    }

    /// `start` から後ろの局面を順に読む。
    ///
    /// `start` は [`Slot::span`] や [`Entries::span`] と同じ数え方。`.db` では途中のバイト位置でもよく、
    /// そこから後ろで最初に始まる `sfen` 行から読む。
    pub fn entries_from(&self, start: u64) -> Entries<'_, S> {
        Entries::new(self, start, true)
    }

    /// 手を読まずに、局面だけを順に読む。[`Entry::rows`] は空になる。`.ybb` では index だけを読む。
    pub fn keys(&self) -> Entries<'_, S> {
        Entries::new(self, 0, false)
    }

    // ---- 索引 ----

    /// 索引を `max_bytes` ほど先まで作る。返した `done` が `total` に届けば完成。
    ///
    /// 作りかけでも、できた所までは [`BookFile::find`] などが使う。並びの乱れ、`sfen` 行の書き方の違い、
    /// 範囲の外を指す手はここで見つかる。
    pub fn index_step(&mut self, max_bytes: u64) -> Result<Progress> {
        index::step(self, max_bytes)?;
        let (done, total) = match self.layout {
            Layout::Db(_) => (self.index.next, self.size),
            Layout::Ybb(layout) => {
                (self.index.next * YBB_RECORD_BYTES, layout.positions * YBB_RECORD_BYTES)
            }
        };
        Ok(Progress {
            phase: Phase::Index,
            done,
            total,
        })
    }

    /// 索引を最後まで作る。
    pub fn build_index(&mut self, observer: &mut Observer<'_>) -> Result<()> {
        const STEP: u64 = 4 << 20;
        while !self.index.complete {
            let progress = self.index_step(STEP)?;
            report(observer, Phase::Index, progress.done, progress.total)?;
        }
        Ok(())
    }

    /// 索引が完成しているか。
    pub fn is_indexed(&self) -> bool {
        self.index.complete
    }

    /// 完成した索引を保存用のバイト列にする。作りかけなら `None`。
    pub fn save_index(&self) -> Option<Vec<u8>> {
        self.index.complete.then(|| index::save(self))
    }

    /// [`BookFile::save_index`] のバイト列から索引を戻す。
    ///
    /// 壊れたものや、大きさ・塊の大きさ・抜き取った局面が合わないものはエラーにし、今の索引を変えない。
    /// 同じ大きさで中身が少し違うファイルとは見分けられないので、更新時刻などは呼ぶ側が確かめる。
    pub fn load_index(&mut self, bytes: &[u8]) -> Result<()> {
        self.index = index::load(self, bytes)?;
        Ok(())
    }

    /// 索引にある、塊の先頭の局面。場所 ([`Slot::span`] と同じ数え方) と [`Format::sort_key`] の組で、
    /// 作りかけならできた所まで。
    pub fn anchors(&self) -> impl ExactSizeIterator<Item = (u64, &[u8])> {
        (0..self.index.len()).map(|i| self.index.anchor(i))
    }

    // ---- 塊 ----

    /// 場所を絞るときの塊の数。`.ybb` では index だけを数える。
    fn blocks(&self) -> u64 {
        match self.layout {
            Layout::Ybb(layout) => layout.positions.div_ceil(self.group),
            Layout::Db(_) => self.size.div_ceil(self.block_bytes),
        }
    }

    fn block(&self, area: Area, n: u64) -> Result<Ref<'_, [u8]>> {
        let slot = self.cache.borrow_mut().load(&self.source, area, n)?;
        Ok(Ref::map(self.cache.borrow(), |cache| cache.bytes(slot)))
    }

    /// 鍵が `target` 以上の最初の局面の場所と、それが `target` そのものか。
    pub(crate) fn lower_bound(&self, target: &[u8]) -> Result<(u64, bool)> {
        // 答えは、塊 lo..hi の中にあるか、無ければ `answer`。
        let below = self.index.count_below(target);
        let mut lo = below.checked_sub(1).map_or(0, |i| self.block_of(self.index.anchor(i).0));
        let (mut hi, mut answer) = if below < self.index.len() {
            let (place, key) = self.index.anchor(below);
            (lo + u64::from(below > 0), (place, key == target))
        } else {
            let end = match self.layout {
                Layout::Ybb(layout) => layout.positions,
                Layout::Db(_) => self.size,
            };
            let hi = if self.index.complete {
                lo + u64::from(below > 0)
            } else {
                self.blocks()
            };
            (hi, (end, false))
        };
        while lo < hi {
            let middle = lo + (hi - lo) / 2;
            let mut block = middle;
            let hit = loop {
                match self.search_block(block, target)? {
                    Hit::Empty if block + 1 < hi => block += 1,
                    hit => break hit,
                }
            };
            match hit {
                Hit::Empty => hi = middle,
                Hit::Below => lo = block + 1,
                Hit::First(place, equal) => {
                    answer = (place, equal);
                    hi = middle;
                }
                Hit::Inside(place, equal) => return Ok((place, equal)),
            }
        }
        Ok(answer)
    }

    fn search_block(&self, block: u64, target: &[u8]) -> Result<Hit> {
        let layout = match self.layout {
            Layout::Ybb(layout) => layout,
            Layout::Db(_) => return self.page(block)?.search(target),
        };
        let records = self.group_records(layout, block)?;
        let records = records.as_chunks::<{ YBB_RECORD_BYTES as usize }>().0;
        let below = records.partition_point(|record| &record[..32] < target);
        let Some(record) = records.get(below) else {
            return Ok(Hit::Below);
        };
        let place = block * self.group + below as u64;
        let equal = &record[..32] == target;
        Ok(if below == 0 {
            Hit::First(place, equal)
        } else {
            Hit::Inside(place, equal)
        })
    }

    /// `place` にある局面と、次の局面の場所。`place` がファイルの終わりなら `None`。
    pub(crate) fn key_at(&self, place: u64) -> Result<Option<(Key, u64)>> {
        match self.layout {
            Layout::Ybb(layout) if place < layout.positions => {
                Ok(Some((self.record(layout, place)?.key, place + 1)))
            }
            Layout::Db(_) if place < self.size => {
                let mut entry = Entry::default();
                let next = self.db_entry(place, false, &mut entry)?;
                Ok(Some((entry.key, next)))
            }
            _ => Ok(None),
        }
    }

    /// 局面の場所がどの塊に属するか。
    fn block_of(&self, place: u64) -> u64 {
        match self.layout {
            Layout::Ybb(_) => place / self.group,
            // 塊の先頭のバイトが行頭かどうかは前の塊を見ないと分からないので、前の塊のものとする。
            Layout::Db(_) => place.saturating_sub(1) / self.block_bytes,
        }
    }

    // ---- .ybb ----

    fn group_records(&self, layout: YbbLayout, group: u64) -> Result<Ref<'_, [u8]>> {
        let group_bytes = self.group * YBB_RECORD_BYTES;
        let index = Area {
            id: 0,
            range: YBB_HEADER_BYTES..layout.rows_start,
            stride: group_bytes,
            block_bytes: group_bytes,
        };
        self.block(index, group)
    }

    fn record(&self, layout: YbbLayout, n: u64) -> Result<YbbRecord> {
        let records = self.group_records(layout, n / self.group)?;
        Ok(YbbRecord::parse(&records.as_chunks().0[(n % self.group) as usize]))
    }

    /// `record` の手の、ファイルでの範囲。
    pub(crate) fn rows_range(&self, layout: YbbLayout, record: &YbbRecord) -> Result<Range<u64>> {
        let start = record.offset.checked_add(layout.rows_start);
        start
            .and_then(|start| {
                let end = start.checked_add(u64::from(record.count) * layout.row_bytes)?;
                (end <= self.size).then_some(start..end)
            })
            .ok_or_else(|| Error::Truncated("手の位置がファイルの外を指しています".to_string()))
    }

    /// 読んだ局面の手の数の合計 `rows` が、手の領域に収まるか。同じ手を何度も指すファイルで、大きさに
    /// 見合わない数の手を処理しない。
    pub(crate) fn check_row_total(&self, layout: YbbLayout, rows: u64) -> Result<()> {
        if rows > (self.size - layout.rows_start) / layout.row_bytes {
            return Err(Error::Format("違う局面の手の位置が重なっています".to_string()));
        }
        Ok(())
    }

    fn read_rows(&self, layout: YbbLayout, record: &YbbRecord, rows: &mut Vec<Row>) -> Result<()> {
        let mut range = self.rows_range(layout, record)?;
        let mut bytes = Vec::with_capacity((range.end - range.start) as usize);
        while !range.is_empty() {
            let n = (range.start - layout.rows_start) / self.block_bytes;
            let offset = layout.rows_start + n * self.block_bytes;
            let area = Area {
                id: 1,
                range: layout.rows_start..self.size,
                stride: self.block_bytes,
                block_bytes: self.block_bytes,
            };
            let block = self.block(area, n)?;
            let end = range.end.min(offset + block.len() as u64);
            bytes.extend_from_slice(
                &block[(range.start - offset) as usize..(end - offset) as usize],
            );
            range.start = end;
        }
        parse_ybb_rows(&bytes, layout.row_bytes, rows);
        Ok(())
    }

    // ---- .db ----

    fn page(&self, block: u64) -> Result<Page<'_>> {
        let offset = block * self.block_bytes;
        let block_bytes = self.block_bytes as usize;
        let pages = Area {
            id: 0,
            range: 0..self.size,
            stride: self.block_bytes,
            block_bytes: db_page_bytes(block_bytes) as u64,
        };
        let bytes = self.block(pages, block)?;
        Ok(Page {
            at_end: offset + bytes.len() as u64 == self.size,
            bytes,
            offset,
            block_bytes,
        })
    }

    /// `offset` 以降で最初に始まる `sfen` 行の位置。無ければファイルの大きさ。
    fn next_sfen(&self, offset: u64) -> Result<u64> {
        let first = self.block_of(offset);
        for block in first..self.blocks() {
            let page = self.page(block)?;
            let from = offset.saturating_sub(page.offset) as usize;
            if let Some((start, _)) = page.sfen_from(from)? {
                return Ok(page.offset + start as u64);
            }
        }
        Ok(self.size)
    }

    /// `place` の局面を読み、次の局面の場所を返す。
    fn db_entry(&self, place: u64, with_rows: bool, entry: &mut Entry) -> Result<u64> {
        let page = self.page(self.block_of(place))?;
        let rest = &page.bytes[(place - page.offset) as usize..];
        if let Some((end, _)) = parse_entry(rest, page.at_end, with_rows, entry)? {
            return Ok(place + end as u64);
        }
        let mut len = longer_entry(page.bytes.len() as u64)?;
        drop(page);
        let mut bytes = Vec::new();
        loop {
            let complete = len >= self.size - place;
            bytes.resize(len.min(self.size - place) as usize, 0);
            self.source.read_at(place, &mut bytes)?;
            if let Some((end, _)) = parse_entry(&bytes, complete, with_rows, entry)? {
                return Ok(place + end as u64);
            }
            if complete {
                return Err(Error::Format(format!("{place} byte 目から後ろに局面がありません")));
            }
            len = longer_entry(len)?;
        }
    }
}

/// 塊の中で、鍵が目的以上の最初の局面を探した結果。中身は局面の場所と、目的そのものか。
enum Hit {
    /// 塊に局面が無い。
    Empty,
    /// 全部が目的より小さい。
    Below,
    /// 塊の先頭の局面。前の塊に目的があるかもしれない。
    First(u64, bool),
    /// 塊の途中の局面。
    Inside(u64, bool),
}

/// 1 局面を読むために `len` バイトを確保してよいか。
pub(crate) fn entry_bytes(len: u64) -> Result<u64> {
    if len > MAX_ENTRY_BYTES {
        return Err(Error::TooLarge("1 局面が 64 MiB を越えています".to_string()));
    }
    Ok(len)
}

/// 続けて書く `.db` の局面が、読み直せる長さか。
#[derive(Default, Debug)]
pub(crate) struct WrittenEntries {
    /// 前に書いた局面のバイト数。
    last: usize,
}

impl WrittenEntries {
    /// 次に `entry` を書いてよいか。前の局面の終わりは `entry` の `sfen` 行を読むまで決まらないので、
    /// その行までが 1 局面の上限に収まるかも見る。
    pub(crate) fn check(&mut self, entry: &[u8]) -> Result<()> {
        // 前の局面が改行で終わっていないと、`sfen` 行の前に改行がある。
        let start = lines::find_sfen(entry).unwrap_or(0);
        let line = lines::find_newline(&entry[start..]).map_or(entry.len(), |end| start + end + 1);
        entry_bytes((self.last + line) as u64)?;
        self.last = entry.len() - start;
        entry_bytes(self.last as u64).map(drop)
    }
}

/// 1 局面が `len` バイトに収まらなかったとき、次に読む大きさ。
pub(crate) fn longer_entry(len: u64) -> Result<u64> {
    entry_bytes(len + 1)?;
    Ok((len * 2).min(MAX_ENTRY_BYTES))
}

pub(crate) fn no_position() -> Error {
    Error::Format("定跡の局面が見つかりません".to_string())
}

fn parse_ybb_rows(bytes: &[u8], row_bytes: u64, rows: &mut Vec<Row>) {
    rows.extend(bytes.chunks_exact(row_bytes as usize).map(|row| Row {
        mv: BookMove::from_raw(u16::from_le_bytes([row[0], row[1]])),
        value: i32::from(i16::from_le_bytes([row[2], row[3]])),
        scored: true,
        depth: match row.get(4..6) {
            Some(depth) => i32::from(u16::from_le_bytes([depth[0], depth[1]])),
            None => 0,
        },
        count: 0,
    }));
}

/// `.db` の 1 塊として読む大きさ。塊の境目をまたぐ局面を読み足さずに済むよう、次の塊の頭も読む。
/// 塊の終わりで始まる `sfen` 行も必ず収まる。
fn db_page_bytes(block_bytes: usize) -> usize {
    block_bytes + (block_bytes / 8).max(MAX_SFEN_LINE + b"\r\n".len())
}

/// `.db` の 1 塊。局面は、`sfen` 行の直前の改行がある塊のものとする。
struct Page<'a> {
    bytes: Ref<'a, [u8]>,
    offset: u64,
    /// `bytes` のうち、この塊の分の長さ。残りは次の塊の頭。
    block_bytes: usize,
    at_end: bool,
}

impl Page<'_> {
    /// この塊の局面のうち、`from` 以降で最初の `sfen` 行の位置と SFEN。
    fn sfen_from(&self, from: usize) -> Result<Option<(usize, &[u8])>> {
        let bytes = &*self.bytes;
        let mut start = from;
        if self.offset == 0 && from == 0 && bytes.starts_with(BOM) {
            start = BOM.len();
        }
        let at_line_start = match from {
            0 => self.offset == 0,
            _ => bytes.get(from - 1) == Some(&b'\n'),
        };
        if !at_line_start {
            match bytes.get(from..).and_then(find_newline) {
                Some(end) => start += end + 1,
                None => return Ok(None),
            }
        }
        while start <= self.block_bytes && start < bytes.len() {
            let rest = &bytes[start..];
            let end = find_newline(rest);
            let line = &rest[..end.unwrap_or(rest.len())];
            if let Line::Sfen(sfen) = classify(line) {
                check_sfen_line(line)?;
                return Ok(Some((start, sfen)));
            }
            match end {
                Some(end) => start += end + 1,
                None => break,
            }
        }
        Ok(None)
    }

    fn search(&self, target: &[u8]) -> Result<Hit> {
        let Some((first, sfen)) = self.sfen_from(0)? else {
            return Ok(Hit::Empty);
        };
        let first_key = strip_ply(sfen);
        if first_key >= target {
            return Ok(Hit::First(self.offset + first as u64, first_key == target));
        }
        // 不変条件: lo より前の sfen 行は target より小さく、hi 以降の最初の sfen 行は target 以上か、無い。
        let (mut lo, mut hi) = (first + 1, self.block_bytes + 1);
        while lo < hi {
            let middle = lo + (hi - lo) / 2;
            match self.sfen_from(middle)? {
                Some((start, sfen)) if strip_ply(sfen) < target => lo = start + 1,
                _ => hi = middle,
            }
        }
        Ok(match self.sfen_from(lo)? {
            Some((start, sfen)) => {
                Hit::Inside(self.offset + start as u64, strip_ply(sfen) == target)
            }
            None => Hit::Below,
        })
    }

    /// 塊の局面が並んでいて、前に見た局面 `last` より後ろにあることを確かめる。
    ///
    /// 局面は [`Format::sort_key`] のバイト列で引くので、持ち駒の順などの書き方が違う SFEN もエラーにする。
    fn check_order(&self, last: &mut Vec<u8>) -> Result<()> {
        let mut from = 0;
        while let Some((start, sfen)) = self.sfen_from(from)? {
            // 改行の無い最後の行が前より小さいか読めなければ、書き方の誤りでなく、途中で切れている。
            let is_cut = self.at_end && find_newline(&self.bytes[start..]).is_none();
            let broken = |error: Error| {
                if is_cut {
                    Error::Truncated("最後の sfen 行".to_string())
                } else {
                    error
                }
            };
            let key = strip_ply(sfen);
            if last.as_slice() > key {
                return Err(broken(Error::Unsorted));
            }
            last.clear();
            last.extend_from_slice(key);
            Board::parse(sfen).ok_or_else(|| broken(bad_sfen(sfen)))?;
            check_canonical(key)?;
            from = start + 1;
        }
        Ok(())
    }

    /// `from` から後ろの、塊の端で切れていない行。改行を含む。
    fn lines(&self, from: usize) -> impl Iterator<Item = &[u8]> {
        self.bytes[from..]
            .split_inclusive(|&c| c == b'\n')
            .filter(|line| self.at_end || line.ends_with(b"\n"))
    }

    /// この塊の `to` より前で始まる行が、コメントと空行だけか。
    fn is_only_comments(&self, to: usize) -> bool {
        let mut start = if self.offset == 0 {
            if self.bytes.starts_with(BOM) {
                BOM.len()
            } else {
                0
            }
        } else {
            match find_newline(&self.bytes) {
                Some(end) => end + 1,
                None => return true,
            }
        };
        while start < to && start < self.bytes.len() {
            // 行の終わりが塊に無くても、コメントかどうかは頭で決まる。
            let rest = &self.bytes[start..];
            let end = find_newline(rest);
            if !matches!(classify(&rest[..end.unwrap_or(rest.len())]), Line::Skip) {
                return false;
            }
            match end {
                Some(end) => start += end + 1,
                None => break,
            }
        }
        true
    }

    /// 書き方。最初の `sfen` 行の位置 `from` から後ろに手の行が無ければ、5 列とみなす。
    fn style(&self, from: usize) -> DbStyle {
        let row = self.lines(from).find_map(|line| match classify(line) {
            Line::Row(row) => Some(row),
            _ => None,
        });
        DbStyle {
            crlf: self.lines(0).next().is_some_and(|line| line.ends_with(b"\r\n")),
            count: row.is_none_or(|row| columns(row).count() >= 5),
        }
    }

    fn declared_positions(&self) -> Option<u64> {
        self.lines(0)
            .take_while(|line| !matches!(classify(line), Line::Sfen(_)))
            .find_map(|line| line.trim_ascii_end().strip_prefix(b"# NOE:"))
            .and_then(|number| std::str::from_utf8(number).ok()?.trim().parse().ok())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn places_without_a_following_position_are_errors() {
        let text = "sfen 4k4/9/9/9/9/9/9/9/4K4 b - 1\n5i5h none 3 4\n5i4h none 3 4\n";
        let book = BookFile::open(text.as_bytes()).unwrap();
        assert_eq!(book.key_at(0).unwrap().unwrap().1, text.len() as u64);
        for place in 1..text.len() as u64 {
            assert!(matches!(book.key_at(place), Err(Error::Format(_))), "{place}");
        }
        assert!(book.key_at(text.len() as u64).unwrap().is_none());
    }
}
