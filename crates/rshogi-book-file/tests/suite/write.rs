//! 書き出しと、書き直しの部品。

use rshogi_book_file::book::{BookFile, DbStyle, Entry, Format, Row};
use rshogi_book_file::error::Error;
use rshogi_book_file::key::{BookMove, Key};
use rshogi_book_file::layer::Layer;
use rshogi_book_file::write::{DbWriter, YbbWriter, sort_db, write_entries};

use crate::common::{DB, HIRATE, YBB, entry, key, read_all};

const SMALL_DB: &[u8] =
    include_bytes!(concat!(env!("CARGO_MANIFEST_DIR"), "/../rshogi-book/testdata/small.db"));
const SMALL_YBB: &[u8] =
    include_bytes!(concat!(env!("CARGO_MANIFEST_DIR"), "/../rshogi-book/testdata/small.ybb"));
const SMALL_DEPTH_YBB: &[u8] =
    include_bytes!(concat!(env!("CARGO_MANIFEST_DIR"), "/../rshogi-book/testdata/small_depth.ybb"));

fn row(usi: &str, value: i32, depth: i32, count: u64) -> Row {
    Row {
        mv: BookMove::from_usi(usi),
        value,
        depth,
        count,
    }
}

/// 別の変換器が同じ `.db` から作った `.ybb` と、バイト単位で一致する。
#[test]
fn converting_db_gives_the_same_ybb_as_another_converter() {
    // 局面が並んでいない `.db` なので、層として読む。
    let layer = Layer::read_db(&SMALL_DB).unwrap();
    let mut entries: Vec<Entry> = layer
        .iter()
        .map(|(key, entry)| Entry {
            key: *key,
            ply: entry.ply,
            rows: entry.rows.clone(),
        })
        .collect();
    for (expected, depth) in [(SMALL_YBB, false), (SMALL_DEPTH_YBB, true)] {
        let bytes = write_entries(Vec::new(), Format::Ybb { depth }, &mut entries).unwrap();
        assert_eq!(bytes, expected, "depth {depth}");
    }
}

#[test]
fn db_text_is_written_as_expected() {
    let rows = [row("7g7f", -12, 3, 45), row("none", i32::MIN, 0, u64::MAX)];
    for (crlf, count, expected) in [
        (
            false,
            true,
            "7g7f none -12 3 45\nnone none -2147483648 0 18446744073709551615\n",
        ),
        (true, false, "7g7f none -12 3\r\nnone none -2147483648 0\r\n"),
    ] {
        let style = DbStyle { crlf, count };
        let mut writer = DbWriter::new(Vec::new(), style, Some(1)).unwrap();
        writer.entry(&key(HIRATE), 1, &rows).unwrap();
        assert!(matches!(writer.entry(&key(HIRATE), 1, &rows), Err(Error::Unsorted)));
        let newline = if crlf { "\r\n" } else { "\n" };
        let expected = format!(
            "#YANEURAOU-DB2016 1.00{newline}# NOE:1{newline}sfen {HIRATE}{newline}{expected}"
        );
        let bytes = writer.finish();
        assert_eq!(String::from_utf8(bytes.clone()).unwrap(), expected);
        assert_eq!(BookFile::open(bytes).unwrap().format(), Format::Db(style));
    }
}

#[test]
fn values_outside_ybb_and_wrong_counts_are_errors() {
    let writer = || YbbWriter::new(Vec::new(), 1, true).unwrap();
    let recorded = |rows| {
        let mut writer = writer();
        writer.record(&key(HIRATE), 1, rows).unwrap();
        writer
    };
    let mut clamped = recorded(2);
    for value in [32_768, -32_769] {
        let result = clamped.rows(&[row("7g7f", value, 0, 0), row("2g2f", 0, 0, 0)]);
        assert!(matches!(result, Err(Error::OutOfRange(_))), "{value}");
    }
    clamped
        .rows(&[row("7g7f", 32_767, 70_000, 9), row("2g2f", -32_768, -1, 9)])
        .unwrap();
    let rows = read_all(&BookFile::open(clamped.finish().unwrap()).unwrap()).remove(0).rows;
    assert_eq!(rows, [row("7g7f", 32_767, 65_535, 0), row("2g2f", -32_768, 0, 0)]);

    assert!(matches!(writer().record(&key(HIRATE), 1, 65_536), Err(Error::OutOfRange(_))));
    assert!(writer().finish().is_err());
    assert!(writer().rows(&[]).is_err());
    let mut twice = recorded(1);
    assert!(matches!(twice.record(&key(HIRATE), 1, 1), Err(Error::Unsorted)));
    assert!(twice.record(&Key::from_bytes([0xff; 32]), 1, 1).is_err());
    assert!(twice.rows(&[row("7g7f", 0, 0, 0); 2]).is_err());
    assert!(twice.finish().is_err());

    let entry = entry(key(HIRATE), Vec::new());
    for format in [DB, YBB] {
        let mut twice = [entry.clone(), entry.clone()];
        assert!(write_entries(Vec::new(), format, &mut twice).is_err());
        let mut broken = [Entry::default()];
        assert!(write_entries(Vec::new(), format, &mut broken).is_err());
    }
}

/// 局面を並べ、`sfen` 行の書き方を揃え、足りない改行を補う。ほかの行はそのまま残す。
#[test]
fn sorting_rewrites_sfen_and_joins_repeated_positions() {
    let text = "// 前書き\nsfen 4k4/9/9/9/9/9/9/9/4K4 w - 2\n5a5b none 1\n\
                sfen 4k4/9/9/9/9/9/9/9/4K4 b GR 3\n 5i5h\tnone  2 7 # 後\n// 間\n\n\
                sfen 4k4/9/9/9/9/9/9/9/4K4 w - 4\n5a4b none 3";
    let sorted = String::from_utf8(sort_db(text.as_bytes()).unwrap()).unwrap();
    let expected = "// 前書き\nsfen 4k4/9/9/9/9/9/9/9/4K4 b RG 3\n 5i5h\tnone  2 7 # 後\n// 間\n\n\
                    sfen 4k4/9/9/9/9/9/9/9/4K4 w - 2\n5a5b none 1\n\
                    sfen 4k4/9/9/9/9/9/9/9/4K4 w - 4\n5a4b none 3\n";
    assert_eq!(sorted, expected);
    assert!(matches!(BookFile::open(text.as_bytes()), Err(Error::Unsorted)));
    let entries = read_all(&BookFile::open(sorted.as_bytes()).unwrap());
    assert_eq!(entries.iter().map(|entry| entry.rows.len()).collect::<Vec<_>>(), [1, 2]);
    // 改行の種類と、末尾に改行が無いことも変わらない。
    let crlf = format!("\u{feff}{text}").replace('\n', "\r\n");
    let sorted = String::from_utf8(sort_db(crlf.as_bytes()).unwrap()).unwrap();
    assert_eq!(sorted, expected.replace('\n', "\r\n"));

    let tab = sort_db(b"sfen 4k4/9/9/9/9/9/9/9/4K4\tb -\t12\n").unwrap();
    assert_eq!(tab, b"sfen 4k4/9/9/9/9/9/9/9/4K4 b - 12\n");
    // `sfen` 行の後ろの空白は残さないので、長くても開ける。
    let blank = format!("sfen 4k4/9/9/9/9/9/9/9/4K4 b - 1{}\r\n5i5h none 2 \r\n", " ".repeat(600));
    let sorted = String::from_utf8(sort_db(blank.as_bytes()).unwrap()).unwrap();
    assert_eq!(sorted, "sfen 4k4/9/9/9/9/9/9/9/4K4 b - 1\r\n5i5h none 2 \r\n");

    let cut = "sfen 4k4/9/9/9/9/9/9/9/4K4 b - 1\n5i5h none 2\nsfen 4k4/9/9";
    assert!(matches!(sort_db(cut.as_bytes()), Err(Error::Truncated(_))));
    for bad in [
        "",
        "7g7f none 1\n",
        "7g7f none 1\nsfen 4k4/9/9/9/9/9/9/9/4K4 b - 1\n5i5h none 2\n",
        "sfen 4k4/9/9\n5i5h none 2\n",
        "sfen 9/9/9/9/9/9/9/9/4K4 b - 1\n",
    ] {
        assert!(matches!(sort_db(bad.as_bytes()), Err(Error::Format(_))), "{bad}");
    }
}
