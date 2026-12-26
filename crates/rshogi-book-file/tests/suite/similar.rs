//! 局面の検索を、全部の局面との近さを 1 つずつ求めた結果と突き合わせる。

use std::collections::BTreeSet;
use std::io;

use rshogi_book_file::book::{BookFile, Entry, Options};
use rshogi_book_file::error::Error;
use rshogi_book_file::key::{Board, Key};
use rshogi_book_file::similar::{
    Blocks, Cell, CompactBuilder, CompactIndex, Difference, Groups, Hit, Matches, Measure, Metric,
    Nearest, Outline, Placed, Query, SAME_SHAPE, SCALE, find_board, gap,
};
use rshogi_book_file::source::ReadAt;
use rshogi_book_file::write::sort_entries;
use rshogi_core::types::{Color, Hand, Piece, PieceType};

use crate::common::{
    DB, HIRATE, Rng, YBB, board, canonical, entry, go_on, options, random_positions, row,
    swap_with_next, to_bytes, ybb_record,
};

/// 無作為な局面の定跡。1 つおきに、盤を 180 度回した向きで載せる。
fn entries(seed: u64, count: usize) -> Vec<Entry> {
    let positions = random_positions(&mut Rng(seed), count);
    let entry = |(i, position)| {
        let entry = entry(Key::of(position).unwrap(), vec![row("none", 0); i % 4]);
        if i % 2 == 0 {
            entry.flipped().unwrap()
        } else {
            entry
        }
    };
    positions.iter().enumerate().map(entry).collect()
}

fn small_blocks(block_bytes: usize) -> Options {
    options(1 << 20, block_bytes)
}

fn compact(book: &BookFile<Vec<u8>>, block_positions: u32) -> Vec<u8> {
    let mut builder = CompactBuilder::with_block_positions(Vec::new(), book, block_positions);
    let builder = builder.as_mut().unwrap();
    let mut progress = builder.step(book, 10_000).unwrap();
    while progress.done < progress.total {
        progress = builder.step(book, 10_000).unwrap();
    }
    let empty = CompactBuilder::new(Vec::new(), book).unwrap();
    std::mem::replace(builder, empty).finish().unwrap()
}

/// 同じ中身の置き場を、形式と作り方を変えて試す。`.db` では、同じ局面の `sfen` 行を並べて塊をまたがせる。
fn for_each_shelf(entries: &[Entry], mut check: impl FnMut(&str, &BookFile<Vec<u8>>, &Blocks<'_>)) {
    let bom = ".db that starts with a BOM and a position";
    for (format, name) in [(YBB, ".ybb"), (DB, ".db"), (DB, bom)] {
        let mut bytes = to_bytes(entries, format);
        if format == DB {
            let mut text = String::from_utf8(bytes).unwrap();
            if let Some(first) = text.find("sfen ").filter(|_| name == bom) {
                text.replace_range(..first, "\u{feff}");
            }
            let lines = text.split_inclusive('\n').enumerate();
            let repeat = |i, line: &str| {
                if i % 10 == 0 && line.starts_with("sfen ") {
                    9
                } else {
                    1
                }
            };
            bytes = lines.flat_map(|(i, line)| line.repeat(repeat(i, line)).into_bytes()).collect();
        }
        let mut book = BookFile::open_with(bytes, small_blocks(300)).unwrap();
        let mut sampled = Outline::with_block_bytes(&book, 400);
        while !sampled.is_ready() {
            assert!(sampled.blocks(&book).is_err());
            sampled.step(&book, 7).unwrap();
        }
        check(&format!("{name}, sampled"), &book, &sampled.blocks(&book).unwrap());
        book.build_index(&mut go_on).unwrap();
        let indexed = Outline::with_block_bytes(&book, 500);
        check(&format!("{name}, indexed"), &book, &indexed.blocks(&book).unwrap());
        let index = CompactIndex::open(compact(&book, 11), &book).unwrap();
        assert_eq!(index.positions(), entries.len() as u64);
        check(&format!("{name}, compact"), &book, &index.blocks());
    }
}

/// いろいろな探し方。
fn queries(rng: &mut Rng, entries: &[Entry]) -> Vec<(&'static str, Query)> {
    let mut any = || entries[rng.below(entries.len())].key.board().unwrap();
    let (a, b, c, d) = (any(), any(), any(), any());
    let outside = random_positions(rng, 40).pop().unwrap();
    let mut misread = Query {
        hands: None,
        turn: None,
        ..Query::of(&a)
    };
    for sq in [3, 20, 41, 77] {
        misread.squares[sq] = Cell::Is(Piece::W_SILVER);
    }
    let mut unsure = Query {
        turn: None,
        ..Query::of(&b)
    };
    for (sq, cell) in unsure.squares.iter_mut().enumerate().step_by(3) {
        *cell = Cell::Maybe(vec![
            (Piece::B_GOLD, 0.2),
            (b.squares[sq], 0.5),
            (Piece::NONE, 0.05),
        ]);
    }
    let mut pattern = Query::default();
    for sq in (0..81).filter(|&sq| c.squares[sq].is_some()).step_by(6) {
        pattern.squares[sq] = Cell::Is(c.squares[sq]);
    }
    let mut empty_file = Query::default();
    for cell in &mut empty_file.squares[36..42] {
        *cell = Cell::Is(Piece::NONE);
    }
    let kings = |sfen: &str| Query::pieces_of(&board(sfen));
    vec![
        ("a king", kings("9/9/9/9/9/9/9/7K1/9 b -")),
        ("a king in the corner", kings("7sk/7g1/9/9/9/9/9/9/9 b -")),
        ("too many kings", kings("9/9/9/9/9/9/2SK5/4K4/3G5 b -")),
        ("in the book", Query::of(&a)),
        ("flipped", Query::of(&b).flipped()),
        ("outside", Query::of(&Board::of(&outside))),
        ("misread board", misread),
        ("unsure squares", unsure),
        ("pattern", pattern),
        ("pieces only", Query::pieces_of(&d)),
        ("empty squares", empty_file),
        ("anything", Query::default()),
    ]
}

/// 1 度出した順位は、読み進めても変わらない。
#[test]
fn nearest_agrees_with_measuring_every_position() {
    let entries = entries(11, 250);
    let boards: Vec<Board> = entries.iter().map(|entry| entry.key.board().unwrap()).collect();
    let queries = queries(&mut Rng(12), &entries);
    let mut early = 0;
    for_each_shelf(&entries, |shelf, book, blocks| {
        assert!(blocks.len() > 20, "{shelf}");
        for ((name, query), metric) in queries
            .iter()
            .flat_map(|query| [Metric::Squares, Metric::Weighted].map(|m| (query, m)))
        {
            let label = format!("{shelf}, {name}, {metric:?}");
            let measure = Measure::new(query, metric);
            let mut all: Vec<u32> = boards.iter().map(|b| measure.distance(b).0).collect();
            all.sort_unstable();
            for (count, limit) in [(1, u32::MAX), (30, u32::MAX), (400, all[9])] {
                let expected: Vec<u32> =
                    all.iter().copied().filter(|&d| d <= limit).take(count).collect();
                let mut runs = [3000, u64::MAX].map(|step| {
                    let mut search = Nearest::new(&measure, count, limit, blocks).unwrap();
                    let mut shown: Vec<Hit> = Vec::new();
                    while !search.is_done() {
                        let progress = search.step(blocks, step).unwrap();
                        assert_eq!(search.hits()[..shown.len()], shown, "{label}");
                        shown = search.hits().to_vec();
                        assert_eq!(progress.done == progress.total, search.is_done());
                        early += u32::from(!shown.is_empty() && !search.is_done());
                    }
                    shown
                });
                let hits = std::mem::take(&mut runs[0]);
                assert!(runs[1] == hits, "{label}");
                assert!(hits.iter().map(|hit| hit.distance).eq(expected), "{label}");
                check_hits(book, &measure, &hits, &label);
            }
        }
    });
    assert!(early > 100, "順位が途中で決まったのは {early} 回");
}

/// 見つかった局面の鍵・向き・場所が、定跡と合っているか。
fn check_hits(book: &BookFile<Vec<u8>>, measure: &Measure, hits: &[Hit], label: &str) {
    let mut places = BTreeSet::new();
    for hit in hits {
        let found = hit.key.board().unwrap();
        let stored = if hit.flipped {
            hit.key.flipped().unwrap()
        } else {
            hit.key
        };
        assert_eq!(measure.distance(&found).0, hit.distance, "{label}");
        let expected = (hit.distance, hit.flipped);
        assert_eq!(measure.distance(&stored.board().unwrap()), expected, "{label}");
        let slot = book.locate(&stored).unwrap();
        assert!(slot.found && slot.span.contains(&hit.place), "{label}");
        assert!(places.insert(hit.place), "{label}");
    }
}

#[test]
fn squares_metric_counts_what_differs() {
    let entries = entries(21, 60);
    let mut rng = Rng(22);
    for _ in 0..100 {
        let mut any = || entries[rng.below(entries.len())].key.board().unwrap();
        let (a, b) = (any(), any());
        let count = |b: &Board| {
            let squares = a.squares.iter().zip(&b.squares).filter(|(a, b)| a != b).count() as u32;
            let hands: u32 = [0, 1]
                .iter()
                .flat_map(|&side| {
                    PieceType::HAND_PIECES
                        .map(|p| a.hands[side].count(p).abs_diff(b.hands[side].count(p)))
                })
                .sum();
            (squares + hands + u32::from(a.turn != b.turn)) * SCALE
        };
        let (straight, flipped) = (count(&b), count(&b.flipped()));
        let measure = Measure::new(&Query::of(&a), Metric::Squares);
        assert_eq!(measure.distance(&b), (straight.min(flipped), flipped < straight));
    }
    // 盤はどう組み立ててもよいので、あり得ない数の持ち駒でも測れる。
    let mut crowded = Board::empty(Color::Black);
    crowded.hands[0] = crowded.hands[0].set(PieceType::Pawn, 31);
    let measure = Measure::new(&Query::of(&board(HIRATE)), Metric::Squares);
    assert!(measure.distance(&crowded).0 > 0);
}

/// 0 は、どちらの重さでも「形がそのまま当てはまる」になる。玉が見ない升へ動いていても当てはまらない。
#[test]
fn zero_means_the_same_shape_in_both_metrics() {
    let entries = entries(25, 400);
    let mut boards: Vec<Board> = entries.iter().map(|entry| entry.key.board().unwrap()).collect();
    // 探す形になる局面から、玉以外の駒を 1 枚だけ除いたものを加える。
    for (i, sq) in (0..5).flat_map(|i| (0..81).map(move |sq| (i, sq))) {
        let mut board = boards[i];
        let piece = std::mem::replace(&mut board.squares[sq], Piece::NONE);
        if piece.is_some() && piece.piece_type() != PieceType::King {
            boards.push(board);
        }
    }
    for (name, query) in queries(&mut Rng(26), &entries[..5]) {
        let [squares, weighted] = [Metric::Squares, Metric::Weighted].map(|metric| {
            let straight = Measure::new(&query, metric);
            let turned = Measure::new(&query.flipped(), metric);
            let distance = |board: &Board| {
                let (distance, _) = straight.distance(board);
                assert_eq!(turned.distance(board).0, distance, "{name}");
                distance == 0
            };
            boards.iter().map(distance).collect::<Vec<bool>>()
        });
        assert_eq!(squares, weighted, "{name}");
        if name == "a king" {
            assert!(squares.contains(&true) && squares.contains(&false));
        }
    }
}

/// 呼び出し先が止めても、続きから数え漏れも重複も無く見つかる。
#[test]
fn matches_agree_with_measuring_every_position() {
    let entries = entries(31, 250);
    let mut order: Vec<Key> = entries.iter().map(|entry| entry.key).collect();
    let queries = queries(&mut Rng(32), &entries);
    let mut stops = 0;
    for_each_shelf(&entries, |shelf, book, blocks| {
        order.sort_by_key(|key| book.format().sort_key(key).unwrap());
        for (name, query) in &queries {
            let measure = Measure::new(query, Metric::Squares);
            for (limit, step) in [(0, 4000), (3 * SCALE, u64::MAX), (25 * SCALE, 4000)] {
                let label = format!("{shelf}, {name}, {limit}");
                let distances = order.iter().map(|key| {
                    let (distance, flipped) = measure.distance(&key.board().unwrap());
                    (*key, distance, flipped)
                });
                let expected: Vec<_> = distances.filter(|found| found.1 <= limit).collect();
                let mut search = Matches::new(&measure, limit, blocks);
                let mut found = Vec::new();
                while !search.is_done() {
                    let result = search.step(blocks, step, &mut |hit| {
                        let key = hit.stored_key()?;
                        assert_eq!(book.locate(&key)?.span.start, hit.place, "{label}");
                        assert_eq!(hit.key()?, if hit.flipped { key.flipped()? } else { key });
                        found.push((key, hit.distance, hit.flipped));
                        if found.len() % 7 == 0 {
                            Err(Error::Cancelled)
                        } else {
                            Ok(())
                        }
                    });
                    match result {
                        Ok(progress) => {
                            assert_eq!(progress.done == progress.total, search.is_done());
                        }
                        Err(error) => {
                            assert!(matches!(error, Error::Cancelled));
                            stops += 1;
                        }
                    }
                }
                assert_eq!(search.count(), found.len() as u64);
                assert!(found == expected, "{label}");
            }
        }
    });
    assert!(stops > 100, "{stops}");
}

/// 読めない鍵を黙って飛ばすと、順位が決まったと言えなくなる。
#[test]
fn a_broken_key_is_reported_every_time() {
    let entries = entries(43, 100);
    let mut bytes = to_bytes(&entries, YBB);
    // 並びを崩さないように、最後の局面の先手玉の升を盤の外にする。
    bytes[32 + 99 * 44] |= 0xfe;
    let mut book = BookFile::open_with(bytes, small_blocks(1000)).unwrap();
    book.build_index(&mut go_on).unwrap();
    let outline = Outline::with_block_bytes(&book, 2000);
    let blocks = outline.blocks(&book).unwrap();
    let measure = Measure::new(&Query::default(), Metric::Squares);
    let mut nearest = Nearest::new(&measure, 1000, u32::MAX, &blocks).unwrap();
    let mut matches = Matches::new(&measure, 0, &blocks);
    for _ in 0..3 {
        assert!(nearest.step(&blocks, u64::MAX).is_err());
        assert!(matches.step(&blocks, u64::MAX, &mut |_| Ok(())).is_err());
    }
    assert!(!nearest.is_done() && !matches.is_done());
}

/// 並びの乱れた塊を黙って走査すると、同じ局面を数え直したり見落としたりする。
#[test]
fn positions_out_of_order_are_reported() {
    let entries = entries(44, 300);
    for format in [YBB, DB] {
        let clean = to_bytes(&entries, format);
        let mut found_late = 0;
        let swapped = (0..298).step_by(7).map(|i| swap_with_next(&clean, i));
        // `.db` では、手数だけが違う同じ局面が続いてもよい。
        let repeated = (0..298).step_by(7).filter(|_| format == YBB).map(|i| {
            let mut bytes = clean.clone();
            bytes.copy_within(ybb_record(i)..ybb_record(i) + 32, ybb_record(i + 1));
            bytes
        });
        for (i, bytes) in swapped.chain(repeated).enumerate() {
            let Ok(book) = BookFile::open_with(bytes, small_blocks(300)) else {
                continue;
            };
            let mut outline = Outline::with_block_bytes(&book, 700);
            while !outline.is_ready() && outline.step(&book, 100).is_ok() {}
            if !outline.is_ready() {
                continue;
            }
            let blocks = outline.blocks(&book).unwrap();
            let measure = Measure::new(&Query::default(), Metric::Squares);
            let result =
                Matches::new(&measure, 0, &blocks).step(&blocks, u64::MAX, &mut |_| Ok(()));
            assert!(matches!(result, Err(Error::Unsorted)), "{format:?} {i}");
            found_late += 1;
        }
        assert!(found_late > 5, "{format:?} {found_late}");
    }
}

/// 頭の `sfen ` が抜けた局面を、走査から黙って外さない。
#[test]
fn a_position_without_its_mark_is_not_skipped() {
    let clean = String::from_utf8(to_bytes(&entries(37, 300), DB)).unwrap();
    let (at, mark) = clean.match_indices("\nsfen ").nth(150).unwrap();
    let broken = format!("{}\n{}", &clean[..at], &clean[at + mark.len()..]);
    let book = BookFile::open_with(broken.into_bytes(), small_blocks(300)).unwrap();
    let mut builder = CompactBuilder::new(Vec::new(), &book).unwrap();
    assert!(matches!(builder.step(&book, u64::MAX), Err(Error::Format(_))));
}

#[test]
fn an_empty_book_has_no_hits() {
    for_each_shelf(&[], |shelf, _, blocks| {
        assert!(blocks.is_empty(), "{shelf}");
        let measure = Measure::new(&Query::default(), Metric::Squares);
        let mut nearest = Nearest::new(&measure, 5, u32::MAX, blocks).unwrap();
        let progress = nearest.step(blocks, 1).unwrap();
        assert_eq!((progress.done, progress.total, nearest.hits().len()), (0, 0, 0));
        assert!(nearest.is_done() && Matches::new(&measure, 0, blocks).is_done());
    });
}

/// 索引の先頭と末尾の間に、空の 3 GiB がある。
struct Hollow([u8; 41]);

impl ReadAt for Hollow {
    fn size(&self) -> u64 {
        8 + (3 << 30) + 41
    }

    fn read_at(&self, offset: u64, buf: &mut [u8]) -> io::Result<()> {
        match offset {
            0 => buf.copy_from_slice(&self.0[33..]),
            _ if offset == self.size() - 41 => buf.copy_from_slice(&self.0),
            _ => assert!(buf.len() <= 1 << 20, "{} バイトを読もうとしました", buf.len()),
        }
        Ok(())
    }
}

#[test]
fn compact_index_of_another_book_or_a_broken_one_is_rejected() {
    for format in [YBB, DB] {
        let (one, other) = (entries(51, 60), entries(52, 60));
        let mut fewer_rows = one.clone();
        fewer_rows[30].rows.pop();
        let open = |entries: &[Entry]| {
            BookFile::open_with(to_bytes(entries, format), small_blocks(1000)).unwrap()
        };
        let book = open(&one);
        let bytes = compact(&book, 7);
        for other in [open(&other), open(&fewer_rows)] {
            assert!(CompactIndex::open(bytes.clone(), &other).is_err());
        }
        let unfinished = CompactBuilder::new(Vec::new(), &book).unwrap();
        assert!(unfinished.finish().is_err());
        for len in (0..bytes.len()).step_by(37).chain([bytes.len() - 1]) {
            assert!(CompactIndex::open(bytes[..len].to_vec(), &book).is_err(), "{len}");
        }
        // 目次の 2 つ目と 3 つ目の塊を入れ替えたもの。どの塊の先頭も定跡にはある。
        let mut sorted = one.clone();
        sort_entries(&mut sorted, format).unwrap();
        let [(start, _), (middle, end)] = [7, 14].map(|i| {
            let key = format.sort_key(&sorted[i].key).unwrap();
            let at = bytes.windows(key.len()).rposition(|found| found == key).unwrap();
            (at - 13, at + key.len())
        });
        let mut swapped = bytes.clone();
        swapped[start..end].rotate_left(middle - start);
        assert!(CompactIndex::open(swapped, &book).is_err());
        // 塊の並びに入らない局面数。
        for positions in [1, 1 << 40] {
            let mut broken = bytes.clone();
            let at = bytes.len() - 41 + 16;
            broken[at..at + 8].copy_from_slice(&u64::to_le_bytes(positions));
            assert!(CompactIndex::open(broken, &book).is_err());
        }
        // 目次の位置と、塊と局面の数がそろって壊れていても、その大きさのメモリは取らない。
        let mut footer = *bytes.last_chunk::<41>().unwrap();
        for (number, broken) in [8 + (32 << 20), 1 << 24, 1 << 24].into_iter().enumerate() {
            footer[number * 8..][..8].copy_from_slice(&u64::to_le_bytes(broken));
            assert!(CompactIndex::open(Hollow(footer), &book).is_err());
        }
        // どこが壊れても panic しない。
        let measure = Measure::new(&Query::of(&one[7].key.board().unwrap()), Metric::Weighted);
        for at in (0..bytes.len()).step_by(11) {
            let mut broken = bytes.clone();
            broken[at] ^= 1 << (at % 8);
            if let Ok(index) = CompactIndex::open(broken, &book) {
                let blocks = index.blocks();
                if let Ok(mut search) = Nearest::new(&measure, 50, u32::MAX, &blocks) {
                    while !search.is_done() && search.step(&blocks, 3000).is_ok() {}
                }
                let mut search = Matches::new(&measure, 20 * SCALE, &blocks);
                while !search.is_done() && search.step(&blocks, 3000, &mut |_| Ok(())).is_ok() {}
            }
        }
    }
}

#[test]
fn find_board_ignores_hands_and_turn() {
    let mut entries = entries(61, 120);
    // 盤が同じで手番と持ち駒だけが違う局面と、盤の最後の升だけが違う局面を足す。
    let positions: Vec<Board> = entries.iter().map(|entry| entry.key.board().unwrap()).collect();
    for (i, board) in positions.iter().enumerate().step_by(3) {
        let mut changed = if i % 4 == 0 { board.flipped() } else { *board };
        changed.turn = !changed.turn;
        if i % 2 == 0 {
            changed.hands.swap(0, 1);
        }
        if i % 5 == 0 {
            changed.squares[80] = Piece::NONE;
        }
        let key = changed.key().unwrap();
        if entries.iter().all(|entry| entry.key != key) {
            entries.push(entry(key, Vec::new()));
        }
        // 両方の向きで載っている局面。
        if i % 9 == 0 {
            let turned = entries[i].clone().flipped().unwrap();
            entries.push(turned);
        }
    }
    let boards: Vec<Board> = entries.iter().map(|entry| entry.key.board().unwrap()).collect();
    let mut found_two = 0;
    for format in [YBB, DB] {
        let book = BookFile::open_with(to_bytes(&entries, format), small_blocks(1000)).unwrap();
        for mut wanted in boards.iter().step_by(5).flat_map(|board| [*board, board.flipped()]) {
            wanted.hands = [Hand::EMPTY; 2];
            let any = Query {
                hands: None,
                turn: None,
                ..Query::of(&wanted)
            };
            let measure = Measure::new(&any, Metric::Squares);
            let found = find_board(&book, &wanted).unwrap();
            check_hits(&book, &measure, &found, "find_board");
            let same: BTreeSet<Key> =
                boards.iter().filter(|b| measure.distance(b).0 == 0).map(canonical).collect();
            assert_eq!(found.len(), same.len());
            assert!(found.iter().all(|hit| hit.distance == 0));
            found_two += usize::from(found.len() > 1);
        }
        let mut impossible = boards[0];
        impossible.squares[0..4].fill(Piece::B_ROOK);
        assert_eq!(find_board(&book, &impossible).unwrap(), []);
    }
    assert!(found_two > 10, "{found_two}");
}

/// 違いを短い文字にしたもの。
fn describe(query: &Query, found: &str) -> Vec<String> {
    let at = |square: u8| format!("{}{}", square / 9 + 1, char::from(b'a' + square % 9));
    let on = |placed: Placed| format!("{:?} {}", placed.piece.piece_type(), at(placed.square));
    let describe = |difference: &Difference| match *difference {
        Difference::Moved { from, to } => format!("{} -> {}", on(from), on(to)),
        Difference::Missing(placed) => format!("- {}", on(placed)),
        Difference::Added(placed) => format!("+ {}", on(placed)),
        Difference::PawnsTraded { squares, traded } => {
            format!("{} {} {traded}", at(squares[0]), at(squares[1]))
        }
        Difference::Hand {
            color,
            piece_type,
            change,
        } => {
            format!("{color:?} {piece_type:?} {change:+}")
        }
        Difference::Turn { found } => format!("{found:?}"),
    };
    query.differences(&board(found)).iter().map(describe).collect()
}

#[test]
fn differences_are_named_the_way_people_say_them() {
    let traded = "lnsgkgsnl/1r5b1/ppppppp1p/9/9/7R1/PPPPPPP1P/1B7/LNSGKGSNL b Pp";
    for (from, to, expected) in [
        (HIRATE, HIRATE, &[][..]),
        (
            HIRATE,
            "lnsgkgsnl/1r5b1/ppppppppp/9/9/9/PPPPPPPPP/1B1K3R1/LNSG1GSNL w -",
            &["King 5i -> King 6h", "White"],
        ),
        // ２筋の歩交換が済んで、飛が浮いている。増えた持ち歩は、交換に含めて数えない。
        (HIRATE, traded, &["Rook 2h -> Rook 2f", "2g 2c true"]),
        (traded, HIRATE, &["Rook 2f -> Rook 2h", "2g 2c false"]),
        // 角交換。盤から 2 枚が消え、1 枚ずつ持つ。
        (
            HIRATE,
            "lnsgkgsnl/1r7/ppppppppp/9/9/9/PPPPPPPPP/7R1/LNSGKGSNL b Bb",
            &[
                "- Bishop 2b",
                "- Bishop 8h",
                "Black Bishop +1",
                "White Bishop +1",
            ],
        ),
        // 同じ升で成っている駒と、別の筋の歩。歩は筋をまたいで動いたとはみなさない。
        (
            "4k4/9/4S4/9/9/9/P8/9/4K4 b -",
            "4k4/9/4+S4/9/9/9/1P7/9/4K4 b -",
            &["Silver 5c -> ProSilver 5c", "- Pawn 9g", "+ Pawn 8g"],
        ),
    ] {
        assert_eq!(describe(&Query::of(&board(from)), to), expected);
    }
    // 見ない升と、分からない持ち駒・手番は比べず、確率の並ぶ候補はどれでもよい。
    let mut query = Query::pieces_of(&board("4k4/9/9/9/9/9/1P7/9/4K4 b -"));
    query.squares[7 * 9 + 6] = Cell::Maybe(vec![(Piece::B_LANCE, 0.5), (Piece::B_PAWN, 0.5)]);
    assert_eq!(describe(&query, "4k4/9/9/9/9/9/PP7/9/3K5 w P"), ["- King 5i"]);
}

/// 違いを全部当てはめると、見つかった局面になる。
#[test]
fn applying_the_differences_gives_the_found_position() {
    let entries = entries(71, 100);
    let mut rng = Rng(72);
    let count = |board: &Board| {
        board
            .hands
            .map(|hand| PieceType::HAND_PIECES.map(|piece| hand.count(piece) as i8))
    };
    for _ in 0..300 {
        let mut any = || entries[rng.below(entries.len())].key.board().unwrap();
        let (from, to) = (any(), any());
        let differences = Query::of(&from).differences(&to);
        assert!(differences.is_sorted_by_key(|d| std::cmp::Reverse(d.weight())));
        let (mut squares, mut hands, mut turn) = (from.squares, count(&from), from.turn);
        let (mut removed, mut added) = (Vec::new(), Vec::new());
        for difference in &differences {
            match *difference {
                Difference::Moved { from, to } => {
                    removed.push(from);
                    added.push(to);
                }
                Difference::Missing(placed) => removed.push(placed),
                Difference::Added(placed) => added.push(placed),
                Difference::PawnsTraded {
                    squares: [black, white],
                    traded,
                } => {
                    let pawns = [(black, Piece::B_PAWN), (white, Piece::W_PAWN)];
                    let side = if traded { &mut removed } else { &mut added };
                    side.extend(pawns.map(|(square, piece)| Placed { square, piece }));
                    hands.iter_mut().for_each(|hand| hand[0] += if traded { 1 } else { -1 });
                }
                Difference::Hand {
                    color,
                    piece_type,
                    change,
                } => {
                    let i = PieceType::HAND_PIECES.iter().position(|&p| p == piece_type).unwrap();
                    hands[color as usize][i] += change;
                }
                Difference::Turn { found } => turn = found,
            }
        }
        for placed in removed {
            let square = &mut squares[usize::from(placed.square)];
            assert_eq!(std::mem::replace(square, Piece::NONE), placed.piece);
        }
        for placed in added {
            let square = &mut squares[usize::from(placed.square)];
            assert!(std::mem::replace(square, placed.piece).is_none());
        }
        assert_eq!((squares, hands, turn), (to.squares, count(&to), to.turn));
    }
}

#[test]
fn groups_gather_positions_with_small_differences() {
    let base = "lnsgk1snl/1r4gb1/p1ppppppp/9/1p7/9/P1PPPPPPP/1BG4R1/LNS1KGSNL b -";
    let pawn = "lnsgk1snl/1r4gb1/p1ppppppp/9/1p7/2P6/P2PPPPPP/1BG4R1/LNS1KGSNL b -";
    let king = "lnsgk1snl/1r4gb1/p1ppppppp/9/1p7/9/P1PPPPPPP/1BGK3R1/LNS2GSNL b -";
    let king_and_pawn = "lnsgk1snl/1r4gb1/p1ppppppp/9/1p7/2P6/P2PPPPPP/1BGK3R1/LNS2GSNL b -";
    let mut groups = Groups::new(SAME_SHAPE);
    let added = [base, pawn, king, king_and_pawn, base].map(|sfen| groups.add(&board(sfen)));
    assert_eq!(added, [0, 0, 1, 1, 0]);
    assert_eq!(groups.len(), 2);
    let gap = |found: &str| gap(&Query::of(&board(base)).differences(&board(found)));
    assert!(gap(pawn) < gap(king));
}
