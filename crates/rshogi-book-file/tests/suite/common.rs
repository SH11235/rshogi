//! 定跡を作る部品と、読み取りを数えたり失敗させたりする読み取り口。

use std::cell::Cell;
use std::collections::{BTreeMap, BTreeSet};
use std::io;
use std::ops::ControlFlow;

use rshogi_book_file::book::{BookFile, DbStyle, Entry, Format, Options, Row};
use rshogi_book_file::error::Progress;
use rshogi_book_file::key::{Board, BookMove, Key};
use rshogi_book_file::layer::Layer;
use rshogi_book_file::source::ReadAt;
use rshogi_book_file::write::write_entries;
use rshogi_core::movegen::{MoveList, generate_legal_all};
use rshogi_core::position::Position;

pub const DB: Format = Format::Db(DbStyle {
    crlf: false,
    count: true,
});
pub const YBB: Format = Format::Ybb { depth: true };
pub const HIRATE: &str = "lnsgkgsnl/1r5b1/ppppppppp/9/9/9/PPPPPPPPP/1B5R1/LNSGKGSNL b - 1";

/// 決まった列を返す乱数 (splitmix64)。
pub struct Rng(pub u64);

impl Rng {
    pub fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        z ^ (z >> 31)
    }

    pub fn below(&mut self, n: usize) -> usize {
        (self.next() % n as u64) as usize
    }
}

pub fn go_on(_: Progress) -> ControlFlow<()> {
    ControlFlow::Continue(())
}

pub fn board(sfen: &str) -> Board {
    Board::from_sfen(sfen).unwrap().0
}

pub fn key(sfen: &str) -> Key {
    board(sfen).key().unwrap()
}

pub fn row(usi: &str, value: i32) -> Row {
    Row {
        mv: BookMove::from_usi(usi),
        value,
        scored: true,
        depth: 1,
        count: 1,
    }
}

pub fn entry(key: Key, rows: Vec<Row>) -> Entry {
    Entry { key, ply: 1, rows }
}

pub fn options(cache_bytes: usize, block_bytes: usize) -> Options {
    Options {
        cache_bytes,
        block_bytes: Some(block_bytes),
    }
}

pub fn legal_moves(position: &Position) -> Vec<BookMove> {
    let mut list = MoveList::new();
    generate_legal_all(position, &mut list);
    list.iter().map(|&mv| BookMove::from_move(mv)).collect()
}

pub fn to_bytes(entries: &[Entry], format: Format) -> Vec<u8> {
    write_entries(Vec::new(), format, &mut entries.to_vec()).unwrap()
}

/// `n` 件目と次の局面を入れ替えた定跡。`.ybb` では index だけを入れ替える。
pub fn swap_with_next(bytes: &[u8], n: usize) -> Vec<u8> {
    let book = BookFile::open(bytes).unwrap();
    let mut entries = book.entries();
    let mut spans = Vec::new();
    while entries.read(&mut Entry::default()).unwrap() {
        let span = entries.span();
        spans.push(match book.format() {
            Format::Db(_) => span.start as usize..span.end as usize,
            Format::Ybb { .. } => ybb_record(span.start)..ybb_record(span.end),
        });
    }
    let mut out = bytes.to_vec();
    out[spans[n].start..spans[n + 1].end].rotate_left(spans[n].len());
    out
}

/// `.ybb` の index の `n` 件目のバイト位置。
pub fn ybb_record(n: u64) -> usize {
    32 + 44 * n as usize
}

pub fn read_all<S: ReadAt>(book: &BookFile<S>) -> Vec<Entry> {
    book.entries().collect::<Result<_, _>>().unwrap()
}

/// 平手から無作為に指し進めて通った局面。重複は無い。
pub fn random_positions(rng: &mut Rng, count: usize) -> Vec<Position> {
    let mut seen = BTreeMap::new();
    while seen.len() < count {
        let mut position = board(HIRATE).position().unwrap();
        for _ in 0..200 {
            seen.entry(Key::of(&position).unwrap())
                .or_insert_with(|| Board::of(&position).position().unwrap());
            let moves = legal_moves(&position);
            if moves.is_empty() || seen.len() >= count {
                break;
            }
            let mv = moves[rng.below(moves.len())].legal(&position).unwrap();
            let gives_check = position.gives_check(mv);
            position.do_move(mv, gives_check);
        }
    }
    seen.into_values().collect()
}

/// `positions` を局面とする定跡。手の無い局面、`none` の行、塊をまたぐ長い局面を混ぜる。
/// 値は `.ybb` に収まる範囲。
pub fn random_entries(rng: &mut Rng, positions: &[Position]) -> Vec<Entry> {
    let mut entries = Vec::new();
    for (i, position) in positions.iter().enumerate() {
        let moves = legal_moves(position);
        let rows = match i % 50 {
            0 => 0,
            1 => 100 + rng.below(100),
            _ => 1 + rng.below(12),
        };
        let row = |n: usize| Row {
            mv: match moves.get((n + i) % moves.len().max(1)) {
                Some(&mv) if n % 97 != 5 => mv,
                _ => BookMove::NONE,
            },
            value: rng.below(60_001) as i32 - 30_000,
            scored: true,
            depth: rng.below(65_536) as i32,
            count: 0,
        };
        entries.push(Entry {
            key: Key::of(position).unwrap(),
            ply: (i % 300) as u16,
            rows: (0..rows).map(row).collect(),
        });
    }
    entries
}

/// `root` から、どの局面でも決まった順で選ぶ `width` 手ずつを進めて着く局面。同じ手を違う順に指すので
/// 合流が多い。
pub fn nearby_positions(rng: &mut Rng, root: &Board, width: usize, plies: usize) -> Vec<Board> {
    let mut all = BTreeMap::new();
    let salt = rng.next();
    let mut level = vec![*root];
    for _ in 0..=plies {
        let mut next = Vec::new();
        for board in level {
            if all.insert(board.key().unwrap(), board).is_some() {
                continue;
            }
            let mut moves = legal_moves(&board.position().unwrap());
            moves.sort_by_key(|mv| Rng(salt ^ u64::from(mv.raw())).next());
            next.extend(moves.into_iter().take(width).map(|mv| board.play(mv).unwrap()));
        }
        level = next;
    }
    all.into_values().collect()
}

/// 向きに依らない鍵。
pub fn canonical(board: &Board) -> Key {
    board.key().unwrap().min(board.flipped().key().unwrap())
}

/// `boards` どうしを結ぶ手の全部と、外へ出る手の一部を載せた定跡。向きは無作為で、反転した局面は載せない。
/// 反則の手と `none` も混ぜ、どの手よりよい値を付ける。
pub fn connected_entries(rng: &mut Rng, boards: &[Board]) -> Vec<Entry> {
    let inside: BTreeSet<Key> = boards.iter().map(canonical).collect();
    let mut entries = BTreeMap::new();
    for board in boards {
        let position = board.position().unwrap();
        let mut moves = legal_moves(&position);
        moves.retain(|mv| {
            let next = canonical(&board.play(*mv).unwrap());
            position.in_check() || inside.contains(&next) || rng.below(10) == 0
        });
        let row = |mv, value| Row {
            mv,
            count: 0,
            ..row("", value)
        };
        let mut rows: Vec<Row> =
            moves.into_iter().map(|mv| row(mv, rng.below(300) as i32 - 150)).collect();
        for _ in 0..60 {
            // `.db` に書いて戻しても変わらない値にする。
            let mv = BookMove::from_usi(&BookMove::from_raw(rng.next() as u16).usi());
            if board.play(mv).is_some() && mv.legal(&position).is_none() {
                rows.push(row(mv, 9000));
            }
        }
        rows.push(row(BookMove::NONE, 9999));
        let mut entry = entry(board.key().unwrap(), rows);
        if rng.below(2) == 0 {
            entry = entry.flipped().unwrap();
        }
        entries.entry(canonical(board)).or_insert(entry);
    }
    entries.into_values().collect()
}

/// 定跡 `base` に `entries` を順に足した層。
pub fn layer_on(base: &[u8], entries: &[Entry]) -> Layer {
    let book = BookFile::open(base).unwrap();
    let mut layer = Layer::new();
    for entry in entries {
        layer.add(&book, &entry.key, entry.ply, &entry.rows).unwrap();
    }
    layer
}

/// 局面ごとに、元の定跡だけ・足した分だけ・手を両方に分ける、のどれかにする。両方に分けた手は、反転した
/// 向きで足す。両方の向きで載っている局面は、どちらの向きも手を両方に分け、同じ向きで足す。
pub fn split_in_three(entries: &[Entry]) -> (Vec<Entry>, Layer) {
    let keys: BTreeSet<Key> = entries.iter().map(|entry| entry.key).collect();
    let (mut base, mut added) = (Vec::new(), Vec::new());
    for (i, entry) in entries.iter().enumerate() {
        let mut kept = entry.clone();
        let both_ways = keys.contains(&kept.key.flipped().unwrap());
        if both_ways || i % 3 == 2 {
            let rows = kept.rows.split_off(kept.rows.len() / 2);
            let half = Entry { rows, ..kept };
            added.push(if both_ways {
                half
            } else {
                half.flipped().unwrap()
            });
        } else if i % 3 == 1 {
            added.push(kept);
            continue;
        }
        base.push(kept);
    }
    let layer = layer_on(&to_bytes(&base, DB), &added);
    (base, layer)
}

/// 読み取りの回数と量を数え、頼まれた回数目に失敗する。
pub struct Watched<S> {
    inner: S,
    reads: Cell<u64>,
    bytes: Cell<u64>,
    until_failure: Cell<u64>,
    between_failures: Cell<u64>,
}

impl<S> Watched<S> {
    pub fn new(inner: S) -> Self {
        Self {
            inner,
            reads: Cell::new(0),
            bytes: Cell::new(0),
            until_failure: Cell::new(u64::MAX),
            between_failures: Cell::new(u64::MAX),
        }
    }

    /// 前に呼んでからの回数と量。
    pub fn take(&self) -> (u64, u64) {
        (self.reads.take(), self.bytes.take())
    }

    /// `first` 回読めた後で失敗し、その後も `between` 回ごとに失敗する。
    pub fn fail(&self, first: u64, between: u64) {
        self.until_failure.set(first);
        self.between_failures.set(between);
    }
}

impl<S: ReadAt> ReadAt for Watched<S> {
    fn size(&self) -> u64 {
        self.inner.size()
    }

    fn read_at(&self, offset: u64, buf: &mut [u8]) -> io::Result<()> {
        self.reads.set(self.reads.get() + 1);
        self.bytes.set(self.bytes.get() + buf.len() as u64);
        let Some(left) = self.until_failure.get().checked_sub(1) else {
            self.until_failure.set(self.between_failures.get());
            // 途中まで読めた中身を残して失敗する。
            buf.fill(0xaa);
            return Err(io::Error::other("読み取り"));
        };
        self.until_failure.set(left);
        self.inner.read_at(offset, buf)
    }
}
