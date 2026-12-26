//! 開く・引く・順に読む・索引。

use std::collections::BTreeMap;
use std::io;
use std::ops::ControlFlow;

use rshogi_book::Book;
use rshogi_book_file::book::{BookFile, DbStyle, Entry, Format, Layout};
use rshogi_book_file::error::Error;
use rshogi_book_file::key::Key;
use rshogi_book_file::layer::read_db;
use rshogi_book_file::similar::CompactBuilder;
use rshogi_book_file::source::ReadAt;
use rshogi_book_file::write::{sort_db, sort_entries};

use crate::common::{
    DB, Rng, Watched, YBB, go_on, key, options, random_entries, random_positions, read_all,
    swap_with_next, to_bytes, ybb_record,
};

const KINGS: &str = "sfen 4k4/9/9/9/9/9/9/9/4K4 b - 1\n5i5h none 3 4\n";
const KINGS_SFEN: &str = "4k4/9/9/9/9/9/9/9/4K4 b - 1";

/// `format` のファイルでの順に並んだ、無作為な局面。
fn sorted_entries(rng: &mut Rng, count: usize, format: Format) -> Vec<Entry> {
    let positions = random_positions(rng, count);
    let mut entries = random_entries(rng, &positions);
    sort_entries(&mut entries, format).unwrap();
    entries
}

fn start_of(bytes: &[u8], key: &Key) -> usize {
    BookFile::open(bytes).unwrap().locate(key).unwrap().span.start as usize
}

/// 載っている局面と載っていない局面の、中身・反転・場所が `expected` と一致する。
fn assert_lookups<S: ReadAt>(book: &BookFile<S>, expected: &[Entry], missing: &[Key], what: &str) {
    let by_key: BTreeMap<Key, &Entry> = expected.iter().map(|entry| (entry.key, entry)).collect();
    let format = book.format();
    let mut reader = book.entries();
    let mut spans = Vec::new();
    for entry in expected {
        assert!(reader.read(&mut Entry::default()).unwrap());
        let slot = book.locate(&entry.key).unwrap();
        assert_eq!((slot.found, &slot.span), (true, &reader.span()), "{what}");
        spans.push((format.sort_key(&entry.key).unwrap(), slot.span));
        assert_eq!(book.find(&entry.key).unwrap().as_ref(), Some(entry), "{what}");
        let turned = entry.key.flipped().unwrap();
        let found = book.find_either(&turned).unwrap().unwrap();
        match by_key.get(&turned) {
            Some(own) => assert!(!found.flipped && found.entry == **own, "{what}"),
            None => {
                assert!(found.flipped && found.entry.key == turned, "{what}");
                assert_eq!(found.entry.flipped().unwrap(), *entry, "{what}");
            }
        }
    }
    assert!(spans.windows(2).all(|pair| pair[0].1.end == pair[1].1.start));
    for key in missing {
        assert!(!book.contains(key).unwrap(), "{what}");
        let sort_key = format.sort_key(key).unwrap();
        let after = spans.partition_point(|(key, _)| *key < sort_key);
        let place = spans.get(after).map_or(spans[spans.len() - 1].1.end, |(_, span)| span.start);
        let slot = book.locate(key).unwrap();
        assert_eq!((slot.found, slot.span), (false, place..place), "{what}");
    }
}

/// 塊の大きさ・持ち越しの量・索引の有無を変えても、引いた結果が変わらない。
#[test]
fn lookups_do_not_depend_on_blocks_cache_or_index() {
    let mut rng = Rng(11);
    for format in [DB, YBB] {
        let (mut missing, mut entries) = (Vec::new(), Vec::new());
        for (i, entry) in sorted_entries(&mut rng, 110, format).into_iter().enumerate() {
            if i % 5 == 3 {
                missing.push(entry.key);
                continue;
            }
            if i % 20 == 0 {
                // 反転した局面も、違う手で載っている。
                let mut turned = entry.clone().flipped().unwrap();
                turned.rows.truncate(1);
                entries.push(turned);
            }
            entries.push(entry);
        }
        sort_entries(&mut entries, format).unwrap();
        let bytes = to_bytes(&entries, format);
        // 塊の境目ちょうどで始まる局面を、載っていない局面のすぐ前に作る。
        let sort_key = |key: &Key| format.sort_key(key).unwrap();
        let after = sort_key(&missing[2]);
        let before = entries.iter().rfind(|entry| sort_key(&entry.key) < after).unwrap();
        let aligned = start_of(&bytes, &before.key);
        for (cache, block) in [(0, 64), (3000, aligned), (16 << 20, 65536)] {
            let what = format!("{format:?} cache {cache} block {block}");
            let mut book = BookFile::open_with(bytes.as_slice(), options(cache, block)).unwrap();
            assert_eq!(book.format(), format);
            let keys = book.keys().map(|entry| entry.unwrap().key);
            assert!(keys.eq(entries.iter().map(|entry| entry.key)), "{what}");
            assert_eq!(read_all(&book), entries, "{what}");
            assert_lookups(&book, &entries, &missing, &what);

            let total = book.index_step(1).unwrap().total;
            let progress = book.index_step(total / 2).unwrap();
            assert!(progress.done < total && book.save_index().is_none(), "{what}");
            assert_lookups(&book, &entries, &missing, &format!("{what}, 作りかけの索引"));

            book.build_index(&mut go_on).unwrap();
            let rows: usize = entries.iter().map(|entry| entry.rows.len()).sum();
            let counts = (Some(entries.len() as u64), Some(rows as u64));
            assert_eq!((book.positions(), book.rows()), counts, "{what}");
            assert_lookups(&book, &entries, &missing, &format!("{what}, 索引"));

            let saved = book.save_index().unwrap();
            let mut again = BookFile::open_with(bytes.as_slice(), options(cache, block)).unwrap();
            again.load_index(&saved).unwrap();
            assert!(again.anchors().eq(book.anchors()), "{what}");
            assert_eq!((again.positions(), again.rows()), counts, "{what}");
        }
    }
}

/// コメント・空行・省いた列・手数違い・CRLF の混ざった `.db` を、全体を読み込む読み手と比べる。
#[test]
fn loosely_written_db_matches_the_whole_book_reader() {
    let mut rng = Rng(5);
    let entries = sorted_entries(&mut rng, 120, DB);
    for (newline, ending) in [("\n", ""), ("\r\n", "\r\n")] {
        let mut text = format!("#YANEURAOU-DB2016 1.00{newline}# NOE:7{newline}{newline}");
        for entry in &entries {
            let sfen = entry.key.sfen().unwrap();
            // 手数だけが違う局面は 1 つの局面として読む。
            let plies: &[&str] = match rng.below(6) {
                0 => &[" 1", " 10", " 3"],
                1 => &[""],
                _ => &[" 12"],
            };
            for (i, ply) in plies.iter().enumerate() {
                text += &format!("sfen {sfen}{ply}{newline}");
                for row in entry.rows.iter().skip(i).step_by(plies.len()) {
                    let (mv, value) = (row.mv.usi(), row.value);
                    text += &match rng.below(10) {
                        0 => mv,
                        1 => format!("{mv} 3c3d"),
                        2 => format!("{mv}  none\t{value} "),
                        3 => format!("{mv} none x y z"),
                        4 => format!("{mv} none 2147483648 -0 -1"),
                        5 => format!("{mv} none {value} 3 4 extra"),
                        6 => format!("{mv} # {value} 3 4"),
                        7 => format!("{mv} none {value} #3 4"),
                        _ => format!("{mv} none {value} 5 6"),
                    };
                    text += newline;
                    if rng.below(20) == 0 {
                        text += &format!("// memo{newline}{newline}# memo{newline}");
                    }
                }
            }
        }
        let text = format!("{}{ending}", text.trim_end());
        let whole = Book::from_bytes(text.as_bytes(), true).unwrap();
        for block in [100, 1 << 16] {
            let mut book = BookFile::open_with(text.as_bytes(), options(4096, block)).unwrap();
            let Layout::Db(layout) = book.layout() else {
                panic!("{:?}", book.layout());
            };
            assert_eq!(layout.declared_positions, Some(7));
            for _ in 0..2 {
                let all = read_all(&book);
                assert_eq!(all.len(), entries.len());
                for (entry, read) in entries.iter().zip(&all) {
                    assert_eq!(book.find(&entry.key).unwrap().as_ref(), Some(read));
                    let expected = whole.entry_moves(&entry.key.sfen().unwrap()).unwrap();
                    let expected: Vec<_> = expected
                        .into_iter()
                        .map(|m| (m.move_usi, m.value, m.depth, m.move_count))
                        .collect();
                    let moves = read.rows.iter().filter(|row| row.mv.parts().is_some());
                    let actual: Vec<_> =
                        moves.map(|row| (row.mv.usi(), row.value, row.depth, row.count)).collect();
                    assert_eq!(actual, expected);
                }
                while !book.is_indexed() {
                    book.index_step(1).unwrap();
                }
            }
        }
    }
}

#[test]
fn entries_start_from_any_byte() {
    let mut rng = Rng(8);
    for format in [DB, YBB] {
        let entries = sorted_entries(&mut rng, 12, format);
        let bytes = to_bytes(&entries, format);
        // 塊の境目ちょうどで始まる局面を作る。
        let aligned = start_of(&bytes, &entries[3].key);
        let book = BookFile::open_with(bytes.as_slice(), options(1 << 20, aligned)).unwrap();
        let mut spans = Vec::new();
        let mut entries = book.entries();
        let mut entry = Entry::default();
        while entries.read(&mut entry).unwrap() {
            if format == DB {
                let span = entries.span().start as usize..entries.span().end as usize;
                assert_eq!(entries.raw(), &bytes[span]);
            }
            spans.push((entries.span(), entry.clone()));
        }
        for start in 0..spans[spans.len() - 1].0.end + 2 {
            let mut entries = book.entries_from(start);
            let next = spans.iter().find(|(span, _)| span.start >= start);
            assert_eq!(entries.read(&mut entry).unwrap(), next.is_some(), "{start}");
            if let Some((span, expected)) = next {
                assert_eq!((&entries.span(), &entry), (span, expected), "{start}");
            }
        }
    }
}

#[test]
fn books_without_positions_open_and_find_nothing() {
    let key = key(KINGS_SFEN);
    let head = "#YANEURAOU-DB2016 1.00\r\n// memo\r\n\r\n";
    let long = "# memo\n".repeat(20_000);
    for bytes in [
        b"" as &[u8],
        b"\n",
        head.as_bytes(),
        long.as_bytes(),
        &to_bytes(&[], YBB),
    ] {
        let mut book = BookFile::open(bytes).unwrap();
        for _ in 0..2 {
            assert!(book.find_either(&key).unwrap().is_none());
            assert_eq!(book.entries().count(), 0);
            let slot = book.locate(&key).unwrap();
            assert!(!slot.found && slot.span.is_empty());
            book.build_index(&mut go_on).unwrap();
            assert_eq!((book.positions(), book.rows()), (Some(0), Some(0)));
        }
        let saved = book.save_index().unwrap();
        BookFile::open(bytes).unwrap().load_index(&saved).unwrap();
    }
}

/// 1 塊に収まらない先頭のコメントは読み飛ばし、コメントでない行が混ざっていれば定跡とみなさない。
#[test]
fn comments_longer_than_a_block_are_skipped() {
    for block in [100, 1 << 16] {
        let open = |text: String| BookFile::open_with(text.into_bytes(), options(1 << 20, block));
        for len in [block - 20, block + 600, 3 * block] {
            let (comment, garbage) = ("a".repeat(len), "b".repeat(len));
            let head = format!("#YANEURAOU-DB2016 1.00\r\n# {comment}\r\n// memo\r\n");
            let book = open(format!("{head}{}", KINGS.replace('\n', "\r\n"))).unwrap();
            let (crlf, count) = (true, false);
            assert_eq!(book.format(), Format::Db(DbStyle { crlf, count }), "{block} {len}");
            assert_eq!(read_all(&book).len(), 1);
            assert_eq!(read_all(&open(head).unwrap()).len(), 0);
            for text in [
                format!("# {comment}\n{garbage}"),
                format!("# a\n{garbage}\n# memo\n"),
            ] {
                assert!(matches!(open(text), Err(Error::Format(_))), "{block} {len}");
            }
        }
    }
}

/// 局面の行の頭が壊れているか、前の行とつながっていれば、続く手を前の局面のものにしない。
#[test]
fn a_position_hidden_in_another_line_is_an_error() {
    let next = "sfen 4k4/9/9/9/9/9/9/9/4K4 b P 1\n5i4h none 900\n";
    let first = KINGS.trim_end();
    for text in [
        format!("{first}{next}"),
        format!("{first}# {next}"),
        format!("{first}\n\u{feff}{next}"),
        format!("{first}\n {next}"),
        format!("{first}\n{}", next.replacen(' ', "\t", 1)),
        format!("{first}\n{}", next.replacen('s', "3", 1)),
        format!("{first}\n{}", next.replacen("sfen ", "", 1)),
        format!("{first}\nsfen\tk8/9/9/9/9/9/9/9/8K b -\n9i8i none 900\n"),
    ] {
        let opened = BookFile::open(text.as_bytes());
        assert!(opened.is_err() || opened.unwrap().build_index(&mut go_on).is_err(), "{text}");
        assert!(read_db(&text.as_bytes()).is_err(), "{text}");
        assert!(sort_db(text.as_bytes()).is_err(), "{text}");
    }
    // `#` で始まる列から後ろのコメントには何を書いてもよい。
    let text = format!("{first} 1 # {next}");
    assert_eq!(read_all(&BookFile::open(text.into_bytes()).unwrap())[0].rows.len(), 2);
}

/// 先頭の BOM は読み飛ばす。どの局面のものか分からない手の行は、黙って捨てない。
#[test]
fn a_byte_order_mark_is_skipped_and_rows_before_a_position_are_refused() {
    for head in ["", "#YANEURAOU-DB2016 1.00\n// memo\n"] {
        let mut book = BookFile::open(format!("\u{feff}{head}{KINGS}").into_bytes()).unwrap();
        for _ in 0..2 {
            assert_eq!(read_all(&book).len(), 1);
            assert_eq!(book.find(&key(KINGS_SFEN)).unwrap().unwrap().rows.len(), 1);
            book.build_index(&mut go_on).unwrap();
        }
        for bom in ["", "\u{feff}"] {
            let opened = BookFile::open(format!("{bom}{head}7g7f none 1\n{KINGS}").into_bytes());
            assert!(matches!(opened, Err(Error::Format(_))));
        }
    }
}

/// `sfen` 行の上限は後ろの空白を含めて 512 バイトで、改行の種類や、行が塊のどこから始まるかでは変わらない。
#[test]
fn the_longest_sfen_line_does_not_depend_on_where_it_starts() {
    let sfen = KINGS_SFEN.replace("4K4", "5K3");
    let line = format!("sfen {sfen}");
    for (block, end) in [(64, "\n"), (64, "\r\n"), (1 << 13, "\r\n")] {
        for start in 2 * block - 2..=2 * block + 2 {
            let comment = "a".repeat(start - KINGS.len() - 2);
            for (width, fits) in [(512, true), (513, false)] {
                let text = format!("{KINGS}#{comment}\n{line:<width$}{end}5i5h none 1 1{end}");
                match BookFile::open_with(text.into_bytes(), options(1 << 20, block)) {
                    Ok(mut book) => {
                        assert!(fits, "{block} {start}");
                        assert_eq!(read_all(&book).len(), 2);
                        assert!(book.find(&key(&sfen)).unwrap().is_some());
                        book.build_index(&mut go_on).unwrap();
                        assert_eq!(book.positions(), Some(2));
                    }
                    Err(error) => {
                        assert!(
                            !fits && matches!(error, Error::Format(_)),
                            "{block} {start} {error}"
                        );
                    }
                }
            }
        }
    }
}

#[test]
fn files_that_are_not_books_are_rejected() {
    let binary: Vec<u8> = (0..200_000u32).map(|i| (i * 7 % 251) as u8 | 1).collect();
    let mut unknown_flags = to_bytes(&[], YBB);
    unknown_flags[24] = 2;
    for bytes in [b"hello\nworld\n".as_slice(), &binary, &unknown_flags] {
        assert!(matches!(BookFile::open(bytes), Err(Error::Format(_))));
    }
    let clean = to_bytes(&sorted_entries(&mut Rng(12), 5, YBB), YBB);
    // 局面数と、2 件目の手の位置。
    for (at, number) in [
        (16, 100),
        (16, u64::MAX),
        (ybb_record(2) + 32, clean.len() as u64),
        (ybb_record(2) + 32, u64::MAX),
    ] {
        let mut bytes = clean.clone();
        bytes[at..at + 8].copy_from_slice(&number.to_le_bytes());
        assert!(matches!(BookFile::open(bytes), Err(Error::Truncated(_))), "{at} {number}");
    }
    // 持ち駒の順などが違う SFEN は、鍵から作ったバイト列では引けない。
    let book = |hand: &str| KINGS.replace(" - ", &format!(" {hand} "));
    assert!(BookFile::open(book("RGg").as_bytes()).is_ok());
    for hand in ["GRg", "gRG", "1RGg"] {
        let result = BookFile::open(book(hand).into_bytes());
        assert!(matches!(result, Err(Error::NotCanonical(_))), "{hand}");
    }
}

/// 途中で切れたファイルは、エラーになるか、切れた所より前を読める。
#[test]
fn truncated_files_never_panic() {
    let mut rng = Rng(21);
    let entries = sorted_entries(&mut rng, 12, YBB);
    let full = to_bytes(&entries, YBB);
    for len in 1..full.len() {
        let result = BookFile::open(&full[..len]);
        // 形式の印の途中で切れると、別の種類のファイルに見える。
        let expected = match result {
            Err(Error::Format(_)) => len < 16,
            Err(Error::Truncated(_)) => len >= 16,
            _ => false,
        };
        assert!(expected, "{len} {:?}", result.err());
    }
    let entries = sorted_entries(&mut rng, 12, DB);
    let full = to_bytes(&entries, DB);
    for len in (0..full.len()).filter(|&len| len < 400 || len % 17 == 0) {
        match BookFile::open_with(&full[..len], options(4096, 512)) {
            Ok(mut book) => {
                let read = read_all(&book);
                let whole = read.len().saturating_sub(1);
                assert_eq!(read[..whole], entries[..whole], "{len}");
                book.build_index(&mut go_on).unwrap();
                assert_eq!(book.positions(), Some(read.len() as u64), "{len}");
            }
            Err(Error::Truncated(_) | Error::Format(_)) => {}
            Err(error) => panic!("{len} {error}"),
        }
    }
}

/// 値の列が無いか整数として読めない手は、値を 0 とし、0 と書かれた手とは見分けられる。
#[test]
fn moves_without_a_value_are_told_apart_from_zero() {
    let cases = [
        ("", None),
        (" 5a5b", None),
        (" none none", None),
        (" none 30.5 2 1", None),
        (" none - 5", None),
        (" none 2147483648", None),
        (" none # 7 1", None),
        (" none 0", Some(0)),
        (" none 7 #3 1", Some(7)),
        (" none 7# 3 1", None),
        (" none -0 3", Some(0)),
        (" none +7 3 1", Some(7)),
    ];
    for eol in ["\n", "\r\n"] {
        let rows = cases.map(|(columns, _)| format!("5i5h{columns}{eol}")).concat();
        let text = format!("sfen {KINGS_SFEN}{eol}{rows}");
        // 改行が無くても、最後の行は途中で切れているとは限らない。
        for text in [text.as_str(), text.trim_end()] {
            let book = BookFile::open(text.as_bytes()).unwrap();
            let entries = read_all(&book);
            let values = entries[0].rows.iter().map(|row| (row.value, row.scored));
            let expected = cases.map(|(_, value)| (value.unwrap_or(0), value.is_some()));
            assert_eq!(values.collect::<Vec<_>>(), expected);
            assert_eq!(book.find(&key(KINGS_SFEN)).unwrap().as_ref(), entries.first());
            assert_eq!(read_db(&text.as_bytes()).unwrap(), entries);
            for format in [DB, YBB] {
                let written = read_all(&BookFile::open(to_bytes(&entries, format)).unwrap());
                assert!(written[0].rows.iter().all(|row| row.scored));
            }
        }
    }
}

/// 値の符号の直後でファイルが終わっていれば、塊の境目がどこにあっても、途中で切れているとみなす。改行の無い最後の
/// 行が値の無い手や符号で終わるコメントなら、切れてはいない。
#[test]
fn a_file_cut_right_after_the_sign_of_a_value_is_truncated() {
    let head = format!("{KINGS}5i4h none -1");
    for pad in (0..150).chain([400, 600, 700]) {
        for (block, eol) in [(64, "\n"), (200, "\r\n"), (1 << 16, "\n")] {
            let open = |end: &str| {
                let comment = "a".repeat(pad);
                let text = format!("{head}\n#{comment}\n{end}").replace('\n', eol);
                (BookFile::open_with(text.clone().into_bytes(), options(1 << 16, block)), text)
            };
            for end in [
                "5i6h none -",
                "5i6h none +",
                " 5i6h\t5a5b  -",
                "none none -",
            ] {
                let (book, text) = open(end);
                let what = format!("{block} {text:?}");
                assert!(matches!(book, Err(Error::Truncated(_))), "{what}");
                assert!(matches!(read_db(&text.as_bytes()), Err(Error::Truncated(_))), "{what}");
                assert!(matches!(sort_db(text.as_bytes()), Err(Error::Truncated(_))), "{what}");
            }
            for (end, rows) in [
                ("5i6h none", 3),
                ("5i6h none none", 3),
                ("5i6h none -5", 3),
                ("5i6h none - 5", 3),
                ("5i6h none 5 -", 3),
                ("5i6h -", 3),
                ("5i6h none -\n", 3),
                ("5i6h none -\n ", 3),
                ("5i6h none - ", 3),
                ("5i6h none +\t", 3),
                ("5i6h none -\r", 3),
                ("5i6h none - # 後 +", 3),
                ("5i6h none # -", 3),
                ("# 後 -", 2),
            ] {
                let (book, text) = open(end);
                let what = format!("{block} {text:?}");
                let mut book = book.unwrap();
                assert_eq!(read_all(&book)[0].rows.len(), rows, "{what}");
                assert_eq!(read_all(&book), read_db(&text.as_bytes()).unwrap(), "{what}");
                book.build_index(&mut go_on).unwrap();
                assert_eq!(book.rows(), Some(rows as u64), "{what}");
                assert!(sort_db(text.as_bytes()).is_ok(), "{what}");
            }
        }
    }
    // 1 塊に収まらない最後の行を途中から見て、手の行と取り違えない。
    let text = format!("{KINGS}# {} b -", "a".repeat(1000));
    let book = BookFile::open_with(text.as_bytes(), options(1 << 16, 64)).unwrap();
    assert_eq!(read_all(&book)[0].rows.len(), 1);
}

/// 壊れたバイトがあっても、panic せず、終わらない処理にもならない。
#[test]
fn damaged_bytes_never_panic() {
    let mut rng = Rng(33);
    for format in [DB, YBB] {
        let entries = sorted_entries(&mut rng, 25, format);
        let clean = to_bytes(&entries, format);
        for _ in 0..200 {
            let mut bytes = clean.clone();
            for _ in 0..1 + rng.below(4) {
                let at = rng.below(bytes.len());
                bytes[at] = [b'\n', 0xff, 0, rng.next() as u8][rng.below(4)];
            }
            let Ok(mut book) = BookFile::open_with(bytes.as_slice(), options(2000, 300)) else {
                continue;
            };
            for entry in entries.iter().step_by(5) {
                let _ = book.find_either(&entry.key);
                let _ = book.locate(&entry.key);
            }
            assert!(book.entries().filter(Result::is_ok).count() <= bytes.len());
            while !book.is_indexed() && book.index_step(777).is_ok() {}
        }
    }
}

/// 開くときの抜き取りで見つからない誤りは、順に読むときと索引を作るときに見つかる。
#[test]
fn mistakes_missed_by_sampling_stop_reading_and_the_index() {
    type Damage<'a> = &'a dyn Fn(usize) -> Vec<u8>;
    let mut rng = Rng(4);
    let late_errors = |format, damage: Damage<'_>, is_expected: fn(&Error) -> bool| {
        // 1 塊が数局面になる大きさ。
        let small = options(1 << 20, if format == DB { 1024 } else { 512 });
        // 開くときに見つかった数と、後で見つかった数。
        let mut counts = [0; 2];
        for i in (0..380).step_by(9) {
            let mut book = match BookFile::open_with(damage(i), small) {
                Ok(book) => book,
                Err(error) => {
                    assert!(is_expected(&error), "{error}");
                    counts[0] += 1;
                    continue;
                }
            };
            counts[1] += 1;
            let error = book.entries().find_map(Result::err).unwrap();
            assert!(is_expected(&error), "{error}");
            let error = book.build_index(&mut go_on).unwrap_err();
            assert!(is_expected(&error) && book.anchors().len() == 0, "{error}");
        }
        counts
    };
    for format in [DB, YBB] {
        let entries = sorted_entries(&mut rng, 400, format);
        let clean = to_bytes(&entries, format);
        let starts: Vec<usize> = entries.iter().map(|entry| start_of(&clean, &entry.key)).collect();
        let swapped = |i| swap_with_next(&clean, i);
        let unsorted = late_errors(format, &swapped, |e| matches!(e, Error::Unsorted));
        assert!(unsorted.iter().all(|&count| count > 0), "{format:?} {unsorted:?}");
        if format == DB {
            let too_long = |i: usize| {
                let mut bytes = clean.clone();
                bytes.splice(starts[i] + 5..starts[i] + 5, [b'9'; 70_000]);
                bytes
            };
            let counts = late_errors(format, &too_long, |e| {
                matches!(e, Error::Format(_) | Error::Truncated(_))
            });
            assert!(counts.iter().all(|&count| count > 0), "{counts:?}");
            // 盤の最後の 2 以上の数字を 2 つに分ける。隣とそこまで同じ局面なら、順も変わる。
            let misspelled = |i: usize| {
                let mut bytes = clean.clone();
                let board = 5 + bytes[starts[i] + 5..].iter().position(|&c| c == b' ').unwrap();
                let mut digits = bytes[starts[i]..starts[i] + board].iter();
                let at = starts[i] + digits.rposition(|c| (b'2'..=b'9').contains(c)).unwrap();
                bytes[at] -= 1;
                bytes.insert(at, b'1');
                bytes
            };
            let counts = late_errors(format, &misspelled, |e| {
                matches!(e, Error::NotCanonical(_) | Error::Unsorted)
            });
            assert!(counts.iter().all(|&count| count > 0), "{counts:?}");
        } else {
            let outside = |i: usize| {
                let mut bytes = clean.clone();
                bytes[ybb_record(i as u64) + 32..][..8].fill(0xff);
                bytes
            };
            let counts = late_errors(format, &outside, |e| matches!(e, Error::Truncated(_)));
            assert!(counts.iter().all(|&count| count > 0), "{counts:?}");
            // 1 局面が、ほかの局面の手まで全部指す。
            let rows: usize = entries.iter().map(|entry| entry.rows.len()).sum();
            let overlapping = |i: usize| {
                let mut bytes = clean.clone();
                let record = &mut bytes[ybb_record(i as u64) + 32..][..12];
                record[..8].fill(0);
                record[10..].copy_from_slice(&u16::try_from(rows).unwrap().to_le_bytes());
                bytes
            };
            let counts = late_errors(format, &overlapping, |e| matches!(e, Error::Format(_)));
            assert!(counts[1] > 0, "{counts:?}");
        }
    }
}

#[test]
fn foreign_and_damaged_indexes_are_refused() {
    let mut rng = Rng(6);
    for format in [DB, YBB] {
        let entries = sorted_entries(&mut rng, 40, format);
        let bytes = to_bytes(&entries, format);
        let mut book = BookFile::open_with(bytes.as_slice(), options(1 << 20, 128)).unwrap();
        book.build_index(&mut go_on).unwrap();
        let saved = book.save_index().unwrap();

        // 同じ大きさで 1 件目の局面だけが違うもの、長さだけが違うもの、塊の大きさだけが違うもの。
        let mut other = entries.clone();
        other[0].key = key(KINGS_SFEN);
        let mut other = to_bytes(&other, format);
        other.resize(bytes.len(), b'\n');
        let longer = [&bytes[..], b"\n"].concat();
        for (bytes, block) in [(&other, 128), (&longer, 128), (&bytes, 256), (&bytes, 64)] {
            let mut other = BookFile::open_with(bytes.as_slice(), options(0, block)).unwrap();
            assert!(other.load_index(&saved).is_err(), "{format:?} {block}");
        }
        for len in 0..saved.len() {
            assert!(book.load_index(&saved[..len]).is_err());
        }
        assert!(book.is_indexed(), "失敗しても今の索引が残る");
        for i in 0..saved.len() {
            let mut damaged = saved.clone();
            damaged[i] ^= 1 << rng.below(8);
            assert!(book.load_index(&damaged).is_err(), "{i}");
        }
    }
}

/// 中止や読み取りの失敗を挟んでも、索引作りと順読みを続きからやり直せる。
#[test]
fn indexing_and_reading_resume_after_a_cancel_or_a_failed_read() {
    let mut rng = Rng(10);
    for format in [DB, YBB] {
        let entries = sorted_entries(&mut rng, 300, format);
        let bytes = to_bytes(&entries, format);
        let mut steady = BookFile::open_with(bytes.as_slice(), options(0, 512)).unwrap();
        steady.build_index(&mut go_on).unwrap();
        let mut book = BookFile::open_with(Watched::new(&bytes), options(0, 512)).unwrap();
        book.index_step(1000).unwrap();
        let cancelled = book.build_index(&mut |_| ControlFlow::Break(()));
        assert!(matches!(cancelled, Err(Error::Cancelled)));
        book.build_index(&mut go_on).unwrap();

        let mut failed = BookFile::open_with(Watched::new(&bytes), options(0, 512)).unwrap();
        failed.source().fail(1, 2);
        let mut failures = 0;
        while !failed.is_indexed() {
            match failed.index_step(1000) {
                Ok(_) => {}
                Err(Error::Io(_)) => failures += 1,
                Err(error) => panic!("{error}"),
            }
        }
        assert!(failures > 5, "{failures}");
        failed.source().fail(0, 1);
        for with_rows in [false, true] {
            let mut reader = if with_rows {
                failed.entries()
            } else {
                failed.keys()
            };
            let (mut entry, mut read) = (Entry::default(), Vec::new());
            loop {
                match reader.read(&mut entry) {
                    Ok(true) => read.push(entry.clone()),
                    Ok(false) => break,
                    Err(error) => assert!(matches!(error, Error::Io(_)), "{error}"),
                }
            }
            assert!(read.iter().map(|entry| entry.key).eq(entries.iter().map(|entry| entry.key)));
            assert!(!with_rows || read == entries);
        }
        for book in [book, failed] {
            assert_eq!((book.positions(), book.rows()), (steady.positions(), steady.rows()));
            assert!(book.anchors().eq(steady.anchors()));
        }
    }
}

/// 索引があれば答えのある塊だけを読み、順に読むときは 1 回の量を増やしていく。
#[test]
fn reads_stay_few() {
    let mut rng = Rng(9);
    let mut entries = sorted_entries(&mut rng, 4000, YBB);
    entries.retain(|entry| (1..100).contains(&entry.rows.len()));
    for (format, reads_per_find) in [(DB, 1.05), (YBB, 2.05)] {
        let source = Watched::new(to_bytes(&entries, format));
        let mut book = BookFile::open_with(&source, options(0, 4096)).unwrap();
        source.take();
        assert!(book.entries_from(1000).next().unwrap().is_ok());
        let (reads, bytes) = source.take();
        assert!(reads <= 3 && bytes < 150_000, "{format:?} {reads} {bytes}");
        assert_eq!(book.entries().count(), entries.len());
        let (reads, bytes) = source.take();
        assert!(reads <= 6 && bytes < source.size() * 3 / 2, "{format:?} {reads} {bytes}");

        book.build_index(&mut go_on).unwrap();
        source.take();
        let sample: Vec<_> = entries.iter().step_by(4).collect();
        for entry in &sample {
            assert!(book.find(&entry.key).unwrap().is_some());
        }
        // 塊をまたぐ局面の分だけ増える。
        let per_find = source.take().0 as f64 / sample.len() as f64;
        assert!(per_find < reads_per_find, "{format:?}: {per_find}");
    }
}

/// 1 局面の後ろに、長いコメントの行が続く `.db`。
struct Commented(u64);

impl ReadAt for Commented {
    fn size(&self) -> u64 {
        self.0
    }

    fn read_at(&self, offset: u64, buf: &mut [u8]) -> io::Result<()> {
        assert!(buf.len() <= 64 << 20, "1 回に確保する量の上限を越えた");
        const LINE: usize = 1024;
        buf.fill(b'#');
        let newline = LINE - 1 - offset as usize % LINE;
        buf.iter_mut().skip(newline).step_by(LINE).for_each(|byte| *byte = b'\n');
        let head = KINGS.as_bytes().iter().skip(offset as usize);
        buf.iter_mut().zip(head).for_each(|(to, from)| *to = *from);
        Ok(())
    }
}

#[test]
fn one_step_of_any_size_reads_a_bounded_amount_at_a_time() {
    let mut book = BookFile::open(Commented(70 << 20)).unwrap();
    let mut builder = CompactBuilder::new(Vec::new(), &book).unwrap();
    let progress = builder.step(&book, u64::MAX).unwrap();
    assert_eq!(progress.done, progress.total);
    assert!(builder.finish().is_ok());

    let progress = book.index_step(u64::MAX).unwrap();
    assert!(progress.done < progress.total);
    book.index_step(u64::MAX).unwrap();
    assert_eq!((book.positions(), book.rows()), (Some(1), Some(1)));
    // コメントも前の局面の一部なので、1 局面で上限を越える。上限までは読める。
    let key = key(KINGS_SFEN);
    assert!(matches!(book.find(&key), Err(Error::TooLarge(_))));
    let largest = BookFile::open(Commented(64 << 20)).unwrap();
    assert_eq!(largest.find(&key).unwrap().unwrap().rows.len(), 1);
    assert_eq!(read_all(&largest).len(), 1);
}
