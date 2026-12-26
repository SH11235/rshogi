//! 足した分を重ねる。

use rshogi_book_file::book::{BookFile, Row};
use rshogi_book_file::key::{Board, BookMove, Key};
use rshogi_book_file::layer::{Layer, Overlay};
use rshogi_book_file::parents::parents;

use crate::common::{
    DB, HIRATE, Rng, YBB, board, entry, key, random_entries, random_positions, row, to_bytes,
};

fn key_after(moves: &[&str]) -> Key {
    let start = board(HIRATE);
    let play = |board: Board, usi: &&str| board.play(BookMove::from_usi(usi)).unwrap();
    moves.iter().fold(start, play).key().unwrap()
}

fn values(rows: &[Row]) -> Vec<(String, i32)> {
    rows.iter().map(|row| (row.mv.usi(), row.value)).collect()
}

#[test]
fn positions_of_either_side_are_kept_together() {
    let mut layer = Layer::new();
    let key = key_after(&["7g7f"]);
    let flipped = key.flipped().unwrap();
    layer.add(&key, 1, &[row("3c3d", 10), row("8c8d", 20)]).unwrap();
    layer.add(&flipped, 5, &[row("7g7f", 11), row("1g1f", 30)]).unwrap();
    assert_eq!(layer.len(), 1);
    let expected = [("3c3d", 11), ("8c8d", 20), ("9c9d", 30)];
    let expected: Vec<_> = expected.map(|(mv, value)| (mv.to_string(), value)).into();
    assert_eq!(values(&layer.get(&key).unwrap().rows), expected);
    assert_eq!(layer.get(&key).unwrap().ply, 1);
    assert!(layer.get(&flipped).is_none());
    let found = layer.find_either(&flipped).unwrap().unwrap();
    assert!(found.flipped);
    assert_eq!(found.entry.key, flipped);
    assert_eq!(values(&found.entry.rows)[0], ("7g7f".to_string(), 11));
    assert!(layer.remove(&flipped).unwrap().is_some());
    assert!(layer.is_empty() && layer.remove(&key).unwrap().is_none());
}

#[test]
fn layer_round_trips_through_db_and_accepts_unsorted_text() {
    let mut rng = Rng(13);
    let mut layer = Layer::new();
    let positions = random_positions(&mut rng, 80);
    for entry in random_entries(&mut rng, &positions) {
        layer.add(&entry.key, entry.ply, &entry.rows).unwrap();
    }
    let bytes = layer.write_db(Vec::new()).unwrap();
    assert_eq!(Layer::read_db(&bytes).unwrap(), layer);
    assert!(BookFile::open(bytes).is_ok());

    let after = "lnsgkgsnl/1r5b1/ppppppppp/9/9/2P6/PP1PPPPPP/1B5R1/LNSGKGSNL w - 2";
    let text = format!(
        "\u{feff}sfen {after}\r\n3c3d none 1\r\nsfen {HIRATE}\r\n7g7f none 2\r\nsfen {after}\r\n3c3d none 3"
    );
    let layer = Layer::read_db(&text.as_bytes()).unwrap();
    assert_eq!(layer.len(), 2);
    assert_eq!(values(&layer.get(&key_after(&["7g7f"])).unwrap().rows), [("3c3d".into(), 3)]);

    assert!(Layer::read_db(&b"".as_slice()).unwrap().is_empty());
    assert!(Layer::read_db(&b"#YANEURAOU-DB2016 1.00\n".as_slice()).unwrap().is_empty());
    for bad in [
        b"hello\n".as_slice(),
        b"sfen broken b - 1\n",
        format!("7g7f none 1\n{text}").as_bytes(),
        &to_bytes(&[], YBB),
    ] {
        assert!(Layer::read_db(&bad).is_err());
    }
}

#[test]
fn overlay_replaces_only_moves_that_leave_the_book() {
    // 7g7f の先は定跡にあり、2g2f の先は足した分に反転した向きであり、5g5f の先は無い。9g9f の先は定跡に
    // 反転した向きであり、そこへそのままの向きで手を足す。
    let hirate = key(HIRATE);
    let base = [
        entry(
            hirate,
            vec![
                row("7g7f", 1),
                row("2g2f", 2),
                row("5g5f", 3),
                row("9g9f", 6),
            ],
        ),
        entry(key_after(&["7g7f"]), vec![row("3c3d", 4)]),
        entry(key_after(&["9g9f"]).flipped().unwrap(), vec![row("1g1f", 7)]),
    ];
    let mut layer = Layer::new();
    let added = [
        row("7g7f", 101),
        row("2g2f", 102),
        row("5g5f", 103),
        row("9g9f", 106),
        row("1g1f", 104),
    ];
    layer.add(&hirate, 1, &added).unwrap();
    layer
        .add(&key_after(&["2g2f"]).flipped().unwrap(), 2, &[row("2g2f", 5)])
        .unwrap();
    layer.add(&key_after(&["9g9f"]), 2, &[row("1c1d", 8)]).unwrap();
    for format in [DB, YBB] {
        let book = BookFile::open(to_bytes(&base, format)).unwrap();
        for (draw, expected) in [(0, [1, 2, 103, 6, 104]), (-50, [1, 102, 103, 106, 104])] {
            let overlay = Overlay::new(&book, &layer, draw);
            let found = overlay.find_either(&hirate).unwrap().unwrap();
            assert!(!found.flipped);
            assert_eq!(found.entry.rows.iter().map(|r| r.value).collect::<Vec<_>>(), expected);
            // 平手は反転すると手番だけが変わる。
            let found = overlay.find_either(&hirate.flipped().unwrap()).unwrap().unwrap();
            assert!(found.flipped);
            assert_eq!(found.entry.rows[0].mv.usi(), "3c3d");
            assert_eq!(found.entry.rows.iter().map(|r| r.value).collect::<Vec<_>>(), expected);
        }
        let overlay = Overlay::new(&book, &layer, 0);
        let only_added = overlay.find_either(&key_after(&["2g2f"])).unwrap().unwrap();
        assert!(only_added.flipped);
        assert_eq!(values(&only_added.entry.rows), [("8c8d".into(), 5)]);
        let only_base = overlay.find_either(&key_after(&["7g7f"])).unwrap().unwrap();
        assert_eq!(values(&only_base.entry.rows), [("3c3d".into(), 4)]);
        assert!(overlay.find_either(&key_after(&["5g5f"])).unwrap().is_none());
        assert!(!overlay.contains_either(&key_after(&["5g5f"])).unwrap());
        assert!(overlay.contains_either(&key_after(&["2g2f"])).unwrap());
    }
}

/// 駒を動かさない行と反則の手は、足した分に同じものがあっても元の行を残す。
#[test]
fn rows_that_cannot_be_played_keep_the_original_values() {
    let hirate = key(HIRATE);
    let base = [
        row("7g7f", 1),
        row("none", 2),
        row("resign", 3),
        row("5e5d", 4),
    ];
    let added = [
        row("none", 20),
        row("resign", 30),
        row("win", 40),
        row("5e5d", 50),
        row("7g7f", 10),
    ];
    let book = BookFile::open(to_bytes(&[entry(hirate, base.to_vec())], DB)).unwrap();
    let mut layer = Layer::new();
    layer.add(&hirate, 1, &added).unwrap();
    let found = Overlay::new(&book, &layer, 0).find_either(&hirate).unwrap().unwrap();
    let expected = [
        ("7g7f", 10),
        ("none", 2),
        ("resign", 3),
        ("5e5d", 4),
        ("win", 40),
    ];
    assert_eq!(values(&found.entry.rows), expected.map(|(usi, value)| (usi.to_string(), value)));
}

#[test]
fn moves_join_only_the_added_side_of_a_position_recorded_both_ways() {
    let hirate = key(HIRATE);
    let flipped = hirate.flipped().unwrap();
    let base = [
        entry(hirate, vec![row("7g7f", 30)]),
        entry(flipped, vec![row("8c8d", 10)]),
    ];
    let mut layer = Layer::new();
    layer.add(&hirate, 1, &[row("5g5f", 100)]).unwrap();
    for format in [DB, YBB] {
        let book = BookFile::open(to_bytes(&base, format)).unwrap();
        let overlay = Overlay::new(&book, &layer, 0);
        let rows = |key: &Key| values(&overlay.find_either(key).unwrap().unwrap().entry.rows);
        assert_eq!(rows(&hirate), [("7g7f".into(), 30), ("5g5f".into(), 100)]);
        assert_eq!(rows(&flipped), [("8c8d".into(), 10)]);
        // どちらの向きで着く局面の親にも、足した手が 1 度だけ出る。
        let child = key_after(&["5g5f"]);
        for (key, mv) in [(child, "5g5f"), (child.flipped().unwrap(), "5c5d")] {
            let found = parents(&overlay, &key).unwrap();
            assert_eq!(found.iter().map(|parent| parent.mv.usi()).collect::<Vec<_>>(), [mv]);
        }
    }
}
