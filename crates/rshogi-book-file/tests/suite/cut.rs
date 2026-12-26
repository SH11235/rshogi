//! 切り出しを、全体を表に読み込んで素直に広げた結果と突き合わせる。

use std::collections::{BTreeMap, BTreeSet};
use std::ops::ControlFlow;

use rshogi_book_file::book::{BookFile, Entry, Row};
use rshogi_book_file::cut::{Conditions, Cut, Cutter, Ends};
use rshogi_book_file::error::Error;
use rshogi_book_file::key::{Board, Key};
use rshogi_book_file::layer::{Layer, Overlay};
use rshogi_book_file::source::ReadAt;

use crate::common::{
    DB, HIRATE, Rng, Watched, YBB, board, canonical, connected_entries, entry, go_on, legal_moves,
    nearby_positions, options, random_positions, row, split_in_three, to_bytes,
};

/// `root` と、近くの局面の一部の定跡。
fn random_book(rng: &mut Rng, root: &Board, plies: usize) -> Vec<Entry> {
    let mut boards = nearby_positions(rng, root, 4, plies);
    boards.retain(|board| board == root || rng.below(6) != 0);
    connected_entries(rng, &boards)
}

fn cut<S: ReadAt>(overlay: &Overlay<'_, S>, starts: &[Key], conditions: Conditions) -> Cut {
    let mut cutter = Cutter::new(overlay, starts, conditions).unwrap();
    cutter.run(&mut go_on).unwrap();
    cutter.finish()
}

/// 局面と、始めの局面から指し進めたときの手番の組ごとに 1 度だけ広げる。
fn naive(entries: &[Entry], starts: &[Key], conditions: Conditions) -> Cut {
    let mut plies: BTreeMap<Key, u32> = BTreeMap::new();
    let mut expanded: BTreeSet<Key> = BTreeSet::new();
    let mut result = BTreeMap::new();
    let mut ends = Ends::default();
    let mut level: Vec<Board> = starts.iter().map(|key| key.board().unwrap()).collect();
    for ply in 0.. {
        let mut next = Vec::new();
        for board in level {
            let first = *plies.entry(canonical(&board)).or_insert(ply);
            // `expanded` は向きを区別するので、反転した局面は手番ごとに別に広げる。
            if conditions.max_plies.is_some_and(|max| ply > max) {
                ends.ply_limit += u64::from(first == ply && expanded.insert(canonical(&board)));
                continue;
            }
            let keys = [board.key().unwrap(), board.flipped().key().unwrap()];
            if !expanded.insert(keys[0]) {
                continue;
            }
            let Some(entry) = entries.iter().find(|entry| keys.contains(&entry.key)) else {
                continue;
            };
            result.insert(entry.key, entry.clone());
            let here = if entry.key == keys[0] {
                entry.clone()
            } else {
                entry.clone().flipped().unwrap()
            };
            let position = board.position().unwrap();
            let rows = here.rows.iter().filter(|row| row.mv.legal(&position).is_some());
            let best = rows.clone().map(|row| row.value).max().unwrap_or(0);
            let margin = conditions.margins[board.turn as usize];
            let wanted =
                rows.filter(|row| margin.is_none_or(|margin| best - row.value <= margin as i32));
            next.extend(wanted.map(|row| board.play(row.mv).unwrap()));
        }
        if next.is_empty() {
            break;
        }
        level = next;
    }
    let reached = plies.values().filter(|&&ply| conditions.max_plies.is_none_or(|max| ply <= max));
    ends.outside = (reached.count() - result.len()) as u64;
    Cut {
        entries: result.into_values().collect(),
        ends,
    }
}

/// 元の定跡だけでも、手と局面の一部を足した分に移しても、素直に広げた結果と同じになる。
#[test]
fn cuts_match_a_plain_breadth_first_walk() {
    let mut rng = Rng(31);
    let played = random_positions(&mut rng, 200);
    let (mut largest, mut two_sided) = (0, 0);
    for (root, format) in [
        (board(HIRATE), YBB),
        (Board::of(&played[40]), DB),
        (Board::of(&played[130]), YBB),
    ] {
        let entries = random_book(&mut rng, &root, 4);
        let (base, added) = split_in_three(&entries);
        let whole = BookFile::open(to_bytes(&entries, format)).unwrap();
        let base = BookFile::open(to_bytes(&base, format)).unwrap();
        let none = Layer::new();
        let overlays = [
            Overlay::new(&whole, &none, 0),
            Overlay::new(&base, &added, 0),
        ];
        let key = root.key().unwrap();
        // 反転した始めの局面を加えると、同じ局面に両方の手番で着く。
        let turned = key.flipped().unwrap();
        let elsewhere = Key::of(&played[90]).unwrap();
        for (margins, max_plies) in [
            ([None; 2], None),
            ([Some(100); 2], None),
            ([Some(0), Some(120)], None),
            ([Some(120), Some(0)], Some(3)),
            ([None, Some(50)], Some(2)),
            ([Some(0); 2], Some(0)),
        ] {
            let conditions = Conditions {
                margins,
                max_plies,
                max_positions: None,
            };
            let mut lens = Vec::new();
            for starts in [&[key][..], &[turned, elsewhere], &[key, turned, key]] {
                let expected = naive(&entries, starts, conditions);
                lens.push(expected.entries.len());
                for (overlay, name) in overlays.iter().zip(["元だけ", "足した分"]) {
                    let found = cut(overlay, starts, conditions);
                    let what = format!("{name} {conditions:?} {}", root.sfen());
                    assert_eq!(found.ends, expected.ends, "{what}");
                    assert!(found == expected, "{what}");
                }
            }
            two_sided += usize::from(lens[2] > lens[0].max(lens[1]));
            largest = largest.max(lens[2]);
        }
    }
    assert!(two_sided > 3 && largest > 40, "{two_sided} {largest}");
}

#[test]
fn the_position_limit_keeps_the_nearest_positions() {
    let mut rng = Rng(32);
    let root = Board::of(&random_positions(&mut rng, 60)[50]);
    let entries = random_book(&mut rng, &root, 4);
    let book = BookFile::open(to_bytes(&entries, DB)).unwrap();
    let layer = Layer::new();
    let overlay = Overlay::new(&book, &layer, 0);
    let cut = |max_plies, max_positions| {
        let conditions = Conditions {
            max_plies,
            max_positions,
            ..Conditions::default()
        };
        cut(&overlay, &[root.key().unwrap()], conditions)
    };
    let all = cut(None, None);
    let count = all.entries.len();
    assert!(count > 30, "{count}");
    for max in [0, 1, 10, count - 1, count + 1, usize::MAX] {
        let found = cut(None, Some(max));
        assert_eq!(found.entries.len(), max.min(count));
        assert!(found.entries.iter().all(|entry| all.entries.contains(entry)));
        assert_eq!(found.ends.position_limit > 0, max < count, "{max}");
        assert_eq!((found.ends.ply_limit, found.ends.unfinished), (0, 0));
        // 収まる手数までは全部ある。
        let whole = (0..4).map(|ply| cut(Some(ply), None)).filter(|cut| cut.entries.len() <= max);
        for cut in whole {
            assert!(cut.entries.iter().all(|entry| found.entries.contains(entry)), "{max}");
        }
    }
}

#[test]
fn stopped_cuts_are_usable_and_continue_to_the_same_result() {
    let mut rng = Rng(33);
    let root = board(HIRATE);
    let entries = random_book(&mut rng, &root, 6);
    let starts = [root.key().unwrap(), root.flipped().key().unwrap()];
    let conditions = Conditions {
        margins: [None, Some(200)],
        max_plies: Some(5),
        max_positions: None,
    };
    let source = Watched::new(to_bytes(&entries, YBB));
    let book = BookFile::open_with(source, options(0, 512)).unwrap();
    let layer = Layer::new();
    let overlay = Overlay::new(&book, &layer, 0);
    let whole = cut(&overlay, &starts, conditions);
    assert!(whole.entries.len() > 300 && whole.ends.ply_limit > 0);

    // 止まるたびに、そこまでの結果が全体の一部になっている。
    let mut stops = 0;
    loop {
        let mut cutter = Cutter::new(&overlay, &starts, conditions).unwrap();
        let stopped = (0..=stops)
            .all(|_| matches!(cutter.run(&mut |_| ControlFlow::Break(())), Err(Error::Cancelled)));
        let part = cutter.finish();
        if !stopped {
            assert_eq!(part, whole);
            break;
        }
        stops += 1;
        assert!(part.ends.unfinished > 0 && part.ends.position_limit == 0);
        assert!(part.entries.iter().all(|entry| whole.entries.contains(entry)));
    }
    assert!(stops > 1, "{stops}");

    book.source().fail(5, 50);
    let mut cutter = Cutter::new(&overlay, &starts, conditions).unwrap();
    let mut failures = 0;
    while let Err(error) = cutter.run(&mut go_on) {
        assert!(matches!(error, Error::Io(_)));
        failures += 1;
    }
    assert!(failures > 20, "{failures}");
    assert_eq!(cutter.finish(), whole);
}

/// 1 手先の局面が少ないまま長く続いても、途中で止められる。
#[test]
fn cuts_stop_in_a_long_narrow_line() {
    let start = board("4k4/9/9/9/9/9/9/9/4K4 b - 1");
    let mut rng = Rng(34);
    let (mut board, mut seen, mut entries) = (start, BTreeSet::new(), Vec::new());
    for _ in 0..300 {
        seen.insert(canonical(&board));
        let mut moves = legal_moves(&board.position().unwrap());
        moves.retain(|mv| !seen.contains(&canonical(&board.play(*mv).unwrap())));
        let mv = moves[rng.below(moves.len())];
        entries.push(entry(board.key().unwrap(), vec![Row { mv, ..row("", 0) }]));
        board = board.play(mv).unwrap();
    }
    let book = BookFile::open(to_bytes(&entries, YBB)).unwrap();
    let layer = Layer::new();
    let overlay = Overlay::new(&book, &layer, 0);
    let starts = [start.key().unwrap()];
    let mut cutter = Cutter::new(&overlay, &starts, Conditions::default()).unwrap();
    let stopped = cutter.run(&mut |_| ControlFlow::Break(()));
    assert!(matches!(stopped, Err(Error::Cancelled)));
    assert!(cutter.finish().entries.len() < 300);
}
