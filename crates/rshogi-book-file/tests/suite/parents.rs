//! 親探しを、定跡の全部の手を前に進めて作った辺と突き合わせる。

use std::collections::{BTreeMap, BTreeSet};
use std::ops::ControlFlow;

use rshogi_book_file::book::{BookFile, Entry, Row};
use rshogi_book_file::error::Error;
use rshogi_book_file::key::{Board, BookMove, Key, MoveParts};
use rshogi_book_file::layer::{Layer, Overlay};
use rshogi_book_file::parents::{Parent, parents, parents_of_all};
use rshogi_core::types::{Color, PieceType};

use crate::common::{
    DB, Rng, Watched, YBB, board, connected_entries, entry, go_on, nearby_positions, options,
    random_entries, random_positions, row, split_in_three, to_bytes,
};

/// 親の局面・手・反転で当たったか。
type Edge = (Key, BookMove, bool);

#[derive(Default)]
struct Graph {
    /// 進んだ先の局面ごとの親。
    edges: BTreeMap<Key, BTreeSet<Edge>>,
    /// 反則の手の行き先。
    unreachable: BTreeSet<Key>,
}

fn graph(entries: &[Entry]) -> Graph {
    let mut graph = Graph::default();
    for entry in entries {
        let board = entry.key.board().unwrap();
        let position = board.position().unwrap();
        for row in &entry.rows {
            let Some(child) = board.play(row.mv) else {
                continue;
            };
            let (key, turned) = (child.key().unwrap(), child.flipped().key().unwrap());
            if row.mv.legal(&position).is_none() {
                graph.unreachable.extend([key, turned]);
                continue;
            }
            let mv = BookMove::from_parts(row.mv.parts().unwrap());
            graph.edges.entry(key).or_default().insert((entry.key, mv, false));
            let parent = (entry.key.flipped().unwrap(), mv.flipped(), true);
            graph.edges.entry(turned).or_default().insert(parent);
        }
    }
    graph
}

/// 持ち駒と、双方の成り駒が多い局面。打つ手・成り・成り駒を取る手が現れる。
fn complex_board(rng: &mut Rng) -> Board {
    let is_complex = |board: &Board| {
        let hands = board.hands.iter().all(|hand| {
            PieceType::HAND_PIECES.into_iter().filter(|&piece| hand.has(piece)).count() >= 2
        });
        let promoted = [Color::Black, Color::White].map(|color| {
            let pieces = board.squares.iter().filter(|p| p.is_some() && p.color() == color);
            pieces.filter(|p| p.piece_type().is_promoted()).count()
        });
        hands && promoted.iter().all(|&count| count >= 2)
    };
    loop {
        let played = random_positions(rng, 200);
        if let Some(board) = played.iter().map(Board::of).find(is_complex) {
            return board;
        }
    }
}

/// 行き先 `key` と、そこへ進む手の種類。
fn kinds(graph: &Graph, key: &Key) -> BTreeSet<&'static str> {
    let mut kinds = BTreeSet::new();
    let edges = graph.edges.get(key);
    let mut add = |kind, happened: bool| kinds.extend(happened.then_some(kind));
    add("illegal", graph.unreachable.contains(key));
    add("merged", edges.is_some_and(|edges| edges.len() > 1));
    for (key, mv, flipped) in edges.into_iter().flatten() {
        let before = key.board().unwrap();
        add("flipped", *flipped);
        add("evasion", before.position().unwrap().in_check());
        match mv.parts().unwrap() {
            MoveParts::Drop { .. } => add("drop", true),
            MoveParts::Walk { from, to, promote } => {
                let [piece, taken] = [from, to].map(|square| before.squares[usize::from(square)]);
                add("king", piece.piece_type() == PieceType::King);
                add("capture", taken.is_some());
                let promoted = taken.is_some() && taken.piece_type().is_promoted();
                add("capture a promoted piece", promoted);
                add("promote", promote);
            }
        }
    }
    kinds
}

/// 抜き取った局面で、親が過不足なく見つかる。手と局面の一部を足した分に移しても変わらない。
#[test]
fn parents_match_the_reversed_edges_of_the_whole_book() {
    let mut rng = Rng(21);
    let mut roots: Vec<Board> = (0..3).map(|_| complex_board(&mut rng)).collect();
    roots.push(Board::of(&random_positions(&mut rng, 40)[20]));
    let mut tried: BTreeMap<&str, usize> = BTreeMap::new();
    for (i, root) in roots.iter().enumerate() {
        let boards = nearby_positions(&mut rng, root, 4, 3);
        let mut entries = connected_entries(&mut rng, &boards);
        // 一部の局面は、値の違う反転した向きでも載せる。
        for i in (0..entries.len()).step_by(5) {
            let mut turned = entries[i].clone().flipped().unwrap();
            turned.rows.iter_mut().for_each(|row| row.value -= 1);
            entries.push(turned);
        }
        let recorded: BTreeSet<Key> = entries.iter().map(|entry| entry.key).collect();
        let graph = graph(&entries);
        let mut all: BTreeSet<Key> =
            graph.edges.keys().chain(&graph.unreachable).copied().collect();
        all.extend(entries.iter().flat_map(|entry| [entry.key, entry.key.flipped().unwrap()]));
        // どの種類の手も 4 局面までは入れ、残りは等間隔に抜き取る。
        let mut counts: BTreeMap<&str, usize> = BTreeMap::new();
        let mut keys = Vec::new();
        for (i, key) in all.iter().enumerate() {
            let mut wanted = i % (all.len() / 20) == 0;
            for kind in kinds(&graph, key) {
                let count = counts.entry(kind).or_default();
                *count += 1;
                wanted |= *count <= 4;
            }
            if wanted {
                keys.push(*key);
            }
        }
        counts
            .into_iter()
            .for_each(|(kind, count)| *tried.entry(kind).or_default() += count);

        let format = [DB, YBB][i % 2];
        let (base, added) = split_in_three(&entries);
        let whole = BookFile::open(to_bytes(&entries, format)).unwrap();
        let base = BookFile::open(to_bytes(&base, format)).unwrap();
        let none = Layer::new();
        for (what, overlay, turned_too) in [
            ("元だけ", Overlay::new(&whole, &none, 0), true),
            ("足した分、千日手の値が 0 でない", Overlay::new(&base, &added, 20), false),
            ("足した分", Overlay::new(&base, &added, 0), true),
        ] {
            let found = parents_of_all(&overlay, &keys, &mut go_on).unwrap();
            for (key, parents) in keys.iter().zip(found) {
                let mut expected = graph.edges.get(key).cloned().unwrap_or_default();
                expected.retain(|(_, _, flipped)| turned_too || !flipped);
                let edge = |parent: &Parent| (parent.entry.key, parent.mv, parent.flipped);
                let edges: BTreeSet<Edge> = parents.iter().map(edge).collect();
                assert_eq!(edges, expected, "{what} {}", key.sfen().unwrap());
                assert_eq!(edges.len(), parents.len());
                for Parent { entry, flipped, .. } in parents.into_iter().take(2) {
                    // 両方の向きで載っていれば、引いた向きが先に当たる。
                    if !flipped || !recorded.contains(&entry.key) {
                        let found = overlay.find_either(&entry.key).unwrap().unwrap();
                        assert_eq!((found.entry, found.flipped), (entry, flipped));
                    }
                }
            }
        }
    }
    assert!(tried.len() == 9 && tried.values().all(|&count| count > 5), "{tried:?}");
}

/// 1 局面 1 手の定跡で、その手の先の親を探して見つかる数。
fn parents_of_single(before: &Board, mv: BookMove) -> usize {
    let after = before.play(mv).unwrap().key().unwrap();
    let entry = entry(before.key().unwrap(), vec![Row { mv, ..row("", 0) }]);
    let book = BookFile::open(to_bytes(&[entry], YBB)).unwrap();
    parents(&Overlay::new(&book, &Layer::new(), 0), &after).unwrap().len()
}

#[test]
fn illegal_moves_and_positions_that_break_the_rules_are_not_parents() {
    for (what, sfen, usi, expected) in [
        ("相手の玉を取れる", "4k4/9/9/4R4/9/9/9/9/4K4 b - 1", "5d4d", 0),
        ("相手の玉を取れる", "4k4/9/9/4R4/9/9/9/9/4K4 b - 1", "5i4i", 0),
        ("相手の玉を取れる", "4k4/9/5N3/9/9/9/9/9/4K4 b G 1", "G*1a", 0),
        ("相手の玉を取れる", "4k4/9/9/4R4/9/3p5/3G5/9/4K4 b - 1", "6g6f", 0),
        ("二歩の歩を取る", "4k4/9/4p4/9/4p4/9/9/4R4/3K5 b - 1", "5h5e", 0),
        ("二歩の歩が成る", "4k4/9/9/2P6/9/9/2P6/9/4K4 b - 1", "7d7c+", 0),
        ("行き所の無い歩を取る", "4k4/9/9/9/9/9/9/8R/3K4p b - 1", "1h1i", 0),
        ("行き所の無い香を取る", "4k4/9/9/9/9/9/9/8R/3K4l b - 1", "1h1i", 0),
        ("行き所の無い桂を取る", "4k4/9/9/9/9/9/8R/8n/3K5 b - 1", "1g1h", 0),
        ("動ける桂を取る", "4k4/9/9/9/9/9/8n/8R/3K5 b - 1", "1h1g", 1),
        ("二歩", "4k4/9/9/9/9/9/2P6/9/4K4 b P 1", "P*7e", 0),
        ("動いて王手を放置", "4r1k2/9/9/9/9/9/9/4G4/4K4 b - 1", "5h4h", 0),
        ("打って王手を放置", "4r1k2/9/9/9/9/9/9/9/4K4 b G 1", "G*1a", 0),
        ("打ち歩詰め", "7lk/6G2/8L/9/9/9/9/9/4K4 b P 1", "P*1b", 0),
        ("敵陣の外で成る", "4k4/9/9/9/2S6/9/9/9/4K4 b - 1", "7e7d+", 0),
    ] {
        let (before, mv) = (board(sfen), BookMove::from_usi(usi));
        for (before, mv) in [(before, mv), (before.flipped(), mv.flipped())] {
            assert_eq!(parents_of_single(&before, mv), expected, "{what} {} {usi}", before.sfen());
        }
    }
}

#[test]
fn a_batch_reads_less_and_can_be_stopped() {
    let mut rng = Rng(23);
    let positions = random_positions(&mut rng, 800);
    let entries = random_entries(&mut rng, &positions);
    let keys: Vec<Key> = entries.iter().step_by(20).map(|entry| entry.key).collect();
    let source = Watched::new(to_bytes(&entries, YBB));
    let mut book = BookFile::open_with(&source, options(0, 1024)).unwrap();
    book.build_index(&mut go_on).unwrap();
    let layer = Layer::new();
    let overlay = Overlay::new(&book, &layer, 0);
    source.take();
    let one_by_one: Vec<_> = keys.iter().map(|key| parents(&overlay, key).unwrap()).collect();
    let (single, _) = source.take();
    let together = parents_of_all(&overlay, &keys, &mut go_on).unwrap();
    let (batch, _) = source.take();
    assert_eq!(together, one_by_one);
    assert!(batch * 2 < single, "{batch} {single}");

    let stopped = parents_of_all(&overlay, &keys, &mut |_| ControlFlow::Break(()));
    assert!(matches!(stopped, Err(Error::Cancelled)));
    assert!(parents(&overlay, &Key::default()).is_err());
}
