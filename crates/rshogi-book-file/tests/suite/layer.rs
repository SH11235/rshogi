//! 足した分を重ねる。

use rshogi_book_file::book::{BookFile, Row};
use rshogi_book_file::key::{Board, BookMove, Key};
use rshogi_book_file::layer::{Layer, Overlay, read_db};
use rshogi_book_file::parents::parents;

use crate::common::{
    DB, HIRATE, Rng, YBB, board, entry, key, layer_on, random_entries, random_positions, row,
    to_bytes,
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
    let key = key_after(&["7g7f"]);
    let flipped = key.flipped().unwrap();
    // 元の定跡に無いか、片方の向きだけがある。
    for base in [
        vec![],
        vec![entry(key, vec![])],
        vec![entry(flipped, vec![])],
    ] {
        let book = BookFile::open(to_bytes(&base, YBB)).unwrap();
        let mut layer = Layer::new();
        layer.add(&book, &key, 1, &[row("3c3d", 10), row("8c8d", 20)]).unwrap();
        layer.add(&book, &flipped, 5, &[row("7g7f", 11), row("1g1f", 30)]).unwrap();
        assert_eq!(layer.len(), 1);
        let expected = [("3c3d", 11), ("8c8d", 20), ("9c9d", 30)];
        let expected: Vec<_> = expected.map(|(mv, value)| (mv.to_string(), value)).into();
        assert_eq!(values(&layer.get(&key).unwrap().rows), expected);
        assert_eq!(layer.get(&key).unwrap().ply, 1);
        assert!(layer.get(&flipped).is_none());
        let found = layer.find_either(&book, &flipped).unwrap().unwrap();
        assert!(found.flipped);
        assert_eq!(found.entry.key, flipped);
        assert_eq!(values(&found.entry.rows)[0], ("7g7f".to_string(), 11));
    }
}

#[test]
fn layer_round_trips_through_db_and_accepts_unsorted_text() {
    let mut rng = Rng(13);
    let positions = random_positions(&mut rng, 80);
    let entries = random_entries(&mut rng, &positions);
    let layer = layer_on(b"", &entries);
    let bytes = layer.write_db(Vec::new()).unwrap();
    assert_eq!(layer_on(b"", &read_db(&bytes).unwrap()), layer);
    assert!(BookFile::open(bytes).is_ok());

    let after = "lnsgkgsnl/1r5b1/ppppppppp/9/9/2P6/PP1PPPPPP/1B5R1/LNSGKGSNL w - 2";
    let text = format!(
        "\u{feff}sfen {after}\r\n3c3d none 1\r\nsfen {HIRATE}\r\n7g7f none 2\r\nsfen {after}\r\n3c3d none 3"
    );
    let entries = read_db(&text.as_bytes()).unwrap();
    let hirate = key(HIRATE);
    let after = key_after(&["7g7f"]);
    assert_eq!(
        entries.iter().map(|entry| entry.key).collect::<Vec<_>>(),
        [after, hirate, after]
    );
    let layer = layer_on(b"", &entries);
    assert_eq!(layer.len(), 2);
    assert_eq!(values(&layer.get(&after).unwrap().rows), [("3c3d".into(), 3)]);

    assert!(read_db(&b"".as_slice()).unwrap().is_empty());
    assert!(read_db(&b"#YANEURAOU-DB2016 1.00\n".as_slice()).unwrap().is_empty());
    for bad in [
        b"hello\n".as_slice(),
        b"sfen broken b - 1\n",
        format!("7g7f none 1\n{text}").as_bytes(),
        &to_bytes(&[], YBB),
    ] {
        assert!(read_db(&bad).is_err());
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
    let hirate_rows = vec![
        row("7g7f", 101),
        row("2g2f", 102),
        row("5g5f", 103),
        row("9g9f", 106),
        row("1g1f", 104),
    ];
    let added = [
        entry(hirate, hirate_rows),
        entry(key_after(&["2g2f"]).flipped().unwrap(), vec![row("2g2f", 5)]),
        entry(key_after(&["9g9f"]), vec![row("1c1d", 8)]),
    ];
    let layer = layer_on(&to_bytes(&base, DB), &added);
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
    layer.add(&book, &hirate, 1, &added).unwrap();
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
        entry(flipped, vec![row("8c8d", 10), row("3c3d", 20)]),
    ];
    let one = entry(hirate, vec![row("5g5f", 100), row("7g7f", 80)]);
    let other = entry(flipped, vec![row("3c3d", 110)]);
    // 足した向きと、重ねた後の `hirate`・`flipped` の手。
    let hirate_rows = [&[("7g7f", 30)][..], &[("7g7f", 80), ("5g5f", 100)]];
    let flipped_rows = [[("8c8d", 10), ("3c3d", 20)], [("8c8d", 10), ("3c3d", 110)]];
    for (added, sides) in [
        (vec![one.clone()], [1, 0]),
        (vec![other.clone()], [0, 1]),
        (vec![one.clone(), other.clone()], [1, 1]),
        (vec![other, one], [1, 1]),
    ] {
        for format in [DB, YBB] {
            let base = to_bytes(&base, format);
            let layer = layer_on(&base, &added);
            assert_eq!(layer.len(), added.len());
            let written = layer.write_db(Vec::new()).unwrap();
            assert_eq!(layer_on(&base, &read_db(&written).unwrap()), layer);
            let book = BookFile::open(base).unwrap();
            for (key, side) in [(hirate, sides[0]), (flipped, sides[1])] {
                let found = layer.find_either(&book, &key).unwrap();
                assert_eq!(found.map(|found| found.flipped), (side == 1).then_some(false));
            }
            for draw in [0, -50] {
                let overlay = Overlay::new(&book, &layer, draw);
                for (key, expected) in [
                    (hirate, hirate_rows[sides[0]]),
                    (flipped, &flipped_rows[sides[1]][..]),
                ] {
                    let found = overlay.find_either(&key).unwrap().unwrap();
                    assert!(!found.flipped);
                    let expected: Vec<_> =
                        expected.iter().map(|&(mv, value)| (mv.to_string(), value)).collect();
                    assert_eq!(values(&found.entry.rows), expected);
                }
            }
            // どちらの向きで着く局面の親にも、片方の向きに足した手は 1 度だけ出る。
            let overlay = Overlay::new(&book, &layer, 0);
            let child = key_after(&["5g5f"]);
            for (key, mv) in [(child, "5g5f"), (child.flipped().unwrap(), "5c5d")] {
                let found = parents(&overlay, &key).unwrap();
                let moves: Vec<_> = found.iter().map(|parent| parent.mv.usi()).collect();
                assert_eq!(moves, vec![mv; sides[0]]);
            }
        }
    }
}
