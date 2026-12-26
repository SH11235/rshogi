use super::super::reply_graph::fixture::{ROOT, after, master_text, positions};
use super::*;
use crate::book_db::{BookDb, BookMove, PositionEntry};

type Table = BTreeMap<String, Vec<(&'static str, i32, u64)>>;

/// 根で自分 (先手) は 5i4h。相手の局面 A では頻度 5a5b 6 局・5a4b 3 局・5a6b 1 局。
fn freq() -> Table {
    let a = after(ROOT, &["5i4h"]);
    BTreeMap::from([(a, vec![("5a5b", 0, 6), ("5a4b", 0, 3), ("5a6b", 0, 1)])])
}

/// 大きい定跡。A で 5a5b +10・5a4b 0・5a6b -50。A の 5a5b の後 (先手番) から最善が 4h3h +20、
/// 5b5c +15、3h2h +5 と続く。
fn book() -> Table {
    let a = after(ROOT, &["5i4h"]);
    BTreeMap::from([
        (a.clone(), vec![("5a5b", 10, 1), ("5a4b", 0, 1), ("5a6b", -50, 1)]),
        (after(&a, &["5a5b"]), vec![("4h3h", 20, 1)]),
        (after(&a, &["5a5b", "4h3h"]), vec![("5b5c", 15, 1)]),
        (after(&a, &["5a5b", "4h3h", "5b5c"]), vec![("3h2h", 5, 1)]),
    ])
}

fn probe(table: Table) -> Probe<'static> {
    Probe::new(move |sfen: &str| {
        Ok(table
            .get(strip_ply(sfen))
            .into_iter()
            .flatten()
            .map(|(m, v, n)| BookEntryMove {
                move_usi: (*m).into(),
                value: *v,
                depth: 10,
                move_count: *n,
            })
            .collect())
    })
}

fn sources(freq: Option<Table>, book: Option<Table>) -> Sources<'static> {
    Sources {
        freq: freq.map(probe),
        book: book.map(probe),
    }
}

fn master_rows() -> Vec<(&'static str, &'static str, &'static str, &'static str)> {
    vec![(ROOT, "5i4h", "main", "")]
}

fn options() -> WalkOptions {
    WalkOptions {
        max_ply: 80,
        floor: 1e-5,
        cont_max: 100,
        opp: OppOptions {
            min_games: 3,
            book_diff: 30,
            book_best: 0.9,
            book_first: false,
        },
    }
}

fn walk(src: &mut Sources, side: &'static str, options: WalkOptions) -> Vec<Row> {
    walk_side(&positions(&master_rows()), src, side, ROOT, &[], options, None).unwrap()
}

fn find<'a>(rows: &'a [Row], stop: Stop, key: &str) -> &'a Row {
    rows.iter().find(|r| r.stop == stop && r.key == key).unwrap()
}

fn close(a: f64, b: f64) -> bool {
    (a - b).abs() < 1e-12
}

#[test]
fn frequency_splits_by_games_and_rare_moves_stop() {
    let a = after(ROOT, &["5i4h"]);
    let rows = walk(&mut sources(Some(freq()), None), "b", options());
    let b = find(&rows, Stop::Own, &after(&a, &["5a5b"]));
    assert!(close(b.weight, 0.6));
    assert_eq!(b.moves, ["5i4h", "5a5b"]);
    assert_eq!((b.ply, b.games), (2, Some(0)));
    assert!(close(find(&rows, Stop::Own, &after(&a, &["5a4b"])).weight, 0.3));
    assert!(close(find(&rows, Stop::Rare, &a).weight, 0.1));
    assert!(close(rows.iter().map(|r| r.weight).sum(), 1.0));
}

#[test]
fn book_first_uses_book_moves_and_falls_back_to_frequency_outside_the_book() {
    let a = after(ROOT, &["5i4h"]);
    let first = WalkOptions {
        opp: OppOptions {
            book_first: true,
            ..options().opp
        },
        ..options()
    };
    // 定跡に A があるので、局数の多い頻度 (5a5b 0.6・5a4b 0.3) でなく定跡の手 (0.9・0.1) で指す。
    let rows = walk(&mut sources(Some(freq()), Some(book())), "b", first);
    assert!(close(find(&rows, Stop::Own, &after(&a, &["5a5b"])).weight, 0.9));
    assert!(close(find(&rows, Stop::Own, &after(&a, &["5a4b"])).weight, 0.1));
    assert!(close(rows.iter().map(|r| r.weight).sum(), 1.0));
    // 定跡に無い局面は頻度で指す。
    let rows = walk(&mut sources(Some(freq()), Some(Table::new())), "b", first);
    assert!(close(find(&rows, Stop::Own, &after(&a, &["5a5b"])).weight, 0.6));
    assert!(close(find(&rows, Stop::Rare, &a).weight, 0.1));
}

#[test]
fn book_fills_positions_without_games_and_reports_continuation() {
    let a = after(ROOT, &["5i4h"]);
    let rows = walk(&mut sources(None, Some(book())), "b", options());
    let b = find(&rows, Stop::Own, &after(&a, &["5a5b"]));
    assert!(close(b.weight, 0.9));
    assert_eq!(b.cont, ["4h3h", "5b5c", "3h2h"]);
    // 最後に引けた局面は先手番の +5。
    assert_eq!(b.cont_end_black, Some(5));
    assert_eq!(b.book_moves, Some(1));
    assert!(close(find(&rows, Stop::Own, &after(&a, &["5a4b"])).weight, 0.1));
    assert!(rows.iter().all(|r| r.stop != Stop::Rare));
}

#[test]
fn rare_share_follows_book_when_games_suffice() {
    let a = after(ROOT, &["5i4h"]);
    let rows = walk(&mut sources(Some(freq()), Some(book())), "b", options());
    // 頻度で 5a5b 0.6・5a4b 0.3、5a6b (1 局) の 0.1 を大きい定跡で 5a5b 0.09・5a4b 0.01。
    assert!(close(find(&rows, Stop::Own, &after(&a, &["5a5b"])).weight, 0.69));
    assert!(close(find(&rows, Stop::Own, &after(&a, &["5a4b"])).weight, 0.31));
    assert!(rows.iter().all(|r| r.stop != Stop::Rare));
}

#[test]
fn equal_best_moves_share_the_best_weight() {
    let moves: Vec<BookEntryMove> = [("a", 10), ("b", 10), ("c", -15), ("d", -21)]
        .iter()
        .map(|(m, v)| BookEntryMove {
            move_usi: (*m).into(),
            value: *v,
            depth: 0,
            move_count: 1,
        })
        .collect();
    let got = book_moves(&moves, options().opp);
    let want = [("a", 0.45), ("b", 0.45), ("c", 0.1)];
    assert_eq!(got.len(), want.len());
    for ((m, w), (wm, ww)) in got.iter().zip(want) {
        assert_eq!(m, wm);
        assert!(close(*w, ww));
    }
}

#[test]
fn continuation_stops_at_cycle_limit_and_illegal_move() {
    let b = after(ROOT, &["5i4h", "5a5b"]);
    let cycle = ["4h3h", "5b4b", "3h4h", "4b5b"];
    let mut table = Table::new();
    let mut key = b.clone();
    for mv in cycle {
        table.insert(key.clone(), vec![(mv, 1, 1)]);
        key = after(&key, &[mv]);
    }
    assert_eq!(key, b);
    let mut book = probe(table.clone());
    assert_eq!(continuation(&b, &mut book, 100).unwrap().0, cycle);
    assert_eq!(continuation(&b, &mut book, 2).unwrap().0, cycle[..2]);
    let illegal = BTreeMap::from([(b.clone(), vec![("1a1b", 7, 1)])]);
    assert_eq!(continuation(&b, &mut probe(illegal), 100).unwrap(), (Vec::new(), Some(7)));
}

fn own_row(key: &str, ply: usize, weight: f64) -> Row {
    Row {
        side: "b",
        stop: Stop::Own,
        ply,
        weight,
        key: key.to_owned(),
        tag: 0,
        moves: vec![format!("p{ply}")],
        previous_keys: Default::default(),
        games: None,
        book_moves: None,
        cont: Vec::new(),
        cont_end_black: None,
    }
}

#[test]
fn queue_merges_plies_into_the_shortest_root_with_a_stable_id() {
    let dir = tempfile::tempdir().unwrap();
    let args = args(dir.path(), PathBuf::new(), None, PathBuf::new(), 1);
    let key = after(ROOT, &["5i4h", "5a5b"]);
    let lines = |rows: &[Row]| queue_lines(rows, &args, &Excluded::new()).unwrap().0;
    let first = lines(&[own_row(&key, 4, 0.4), own_row(&key, 2, 0.2)]);
    let swapped = lines(&[own_row(&key, 4, 0.2), own_row(&key, 2, 0.4)]);
    assert_eq!(first.len(), 1);
    assert_eq!(first[0].root, format!("sfen {key} 3"));
    assert!(first[0].id.starts_with("x19_3_"));
    assert_eq!(first[0].id, swapped[0].id);
    assert_eq!(first[0].memo.as_deref(), Some("walk weight=0.60000 moves=p2"));
    let summary = format_summary(&[own_row(&key, 4, 0.4), own_row(&key, 2, 0.2)], 0.5, None);
    assert!(summary.contains("b: 読み始める局面 1 (重み 0.5 以上 1)"), "{summary}");
}

fn write_book(path: &Path, table: Table) {
    let mut db = BookDb::default();
    for (k, moves) in table {
        let moves = moves
            .iter()
            .map(|(m, v, n)| BookMove {
                move_usi: Some((*m).into()),
                ponder_usi: None,
                value: *v,
                depth: 10,
                count: *n,
            })
            .collect();
        db.entries.insert(
            k.clone(),
            PositionEntry {
                sfen: format!("{k} 1"),
                moves,
            },
        );
    }
    db.write(path).unwrap();
}

fn write_inputs(dir: &Path) -> (PathBuf, PathBuf, PathBuf) {
    let master = dir.join("moves.tsv");
    std::fs::write(&master, master_text(&master_rows())).unwrap();
    let (freq_path, big) = (dir.join("freq.db"), dir.join("big.db"));
    write_book(&freq_path, freq());
    write_book(&big, book());
    (master, freq_path, big)
}

fn args(dir: &Path, master: PathBuf, freq: Option<PathBuf>, big: PathBuf, n: usize) -> WalkArgs {
    WalkArgs {
        master,
        table: dir.join(format!("walk{n}.tsv")),
        side: SideArg::Both,
        own_alts: false,
        own_main_share: 0.5,
        opp_freq: freq,
        min_games: 3,
        max_ply: 80,
        weight_floor: 1e-5,
        min_weight: 0.5,
        opp_book: Some(big),
        opp_book_diff: 30,
        opp_book_best: 0.9,
        opp_book_first: false,
        cont_max: 100,
        enqueue_out: Some(dir.join(format!("queue{n}.jsonl"))),
        max_root_ply: None,
        exclude_queue: Vec::new(),
        opp_n: None,
        stop: None,
        rounds: None,
        draw_black: None,
        draw_white: None,
        depth: 1,
        priority: 300,
        tag: "x19".into(),
        game_from_book: true,
        start_moves: None,
        opp_records: None,
        records_min_rate: 3800.0,
        records_max_ply: 130,
    }
}

#[test]
fn run_writes_table_and_queue_deterministically() {
    let dir = tempfile::tempdir().unwrap();
    let (master, freq, big) = write_inputs(dir.path());
    let run = |n| {
        run_from(args(dir.path(), master.clone(), Some(freq.clone()), big.clone(), n), ROOT)
            .unwrap()
    };
    run(1);
    run(2);
    let read = |name: &str| std::fs::read_to_string(dir.path().join(name)).unwrap();
    assert_eq!(read("walk1.tsv"), read("walk2.tsv"));
    assert_eq!(read("queue1.jsonl"), read("queue2.jsonl"));
    let lines: Vec<Line> =
        read("queue1.jsonl").lines().map(|l| serde_json::from_str(l).unwrap()).collect();
    // 重み 0.5 以上は 5a5b の後 (頻度 0.6 と定跡 0.09) だけ。後手は根で相手の手が分からず止まる。
    assert_eq!(lines.len(), 1);
    let a = after(ROOT, &["5i4h"]);
    assert_eq!(lines[0].root, format!("sfen {} 3", after(&a, &["5a5b"])));
    assert_eq!((lines[0].own.as_str(), lines[0].priority, lines[0].depth), ("b", 300, 1));
    assert!(lines[0].id.starts_with("x19_3_") && lines[0].id.ends_with("_b"));
    // game は段数 + 1 手で切る。
    assert_eq!(lines[0].game, vec![vec!["4h3h".to_owned(), "5b5c".to_owned()]]);
    assert!(lines[0].memo.as_deref().unwrap().starts_with("walk weight=0.69000 "));
    assert!(read("walk1.tsv").starts_with("side\tstop\tply\tweight"));
}

#[test]
fn own_alts_walk_matches_table_with_merges_cycles_and_records() {
    let dir = tempfile::tempdir().unwrap();
    let root = after(HIRATE_KEY, &["7g7f", "3c3d"]);
    let left = after(&root, &["5i4h", "5a5b"]);
    let right = after(&root, &["5i6h", "5a5b"]);
    let returning = after(&left, &["4h5i"]);
    let cycle = ["5b6b", "5i5h", "6b5b", "5h5i"];
    let loop_key = |n| after(&returning, &cycle[..n]);
    let (loop_a, loop_b, loop_c) = (loop_key(1), loop_key(2), loop_key(3));
    let master = dir.path().join("moves.tsv");
    std::fs::write(
        &master,
        master_text(&[
            (&root, "5i4h", "main", "12,88"),
            (&root, "5i6h", "alt", "10"),
            (&root, "5i5h", "alt", "8"),
            (&left, "4h5i", "main", "16"),
            (&right, "6h5i", "main", "14"),
            (&returning, "5b6b", "main", "-13"),
            (&loop_a, "5i5h", "main", "13"),
            (&loop_c, "5h5i", "main", "15"),
        ]),
    )
    .unwrap();
    let freq = dir.path().join("freq.db");
    write_book(
        &freq,
        BTreeMap::from([
            (after(&root, &["5i4h"]), vec![("5a5b", 0, 16), ("5a4b", 0, 3), ("5a6b", 0, 1)]),
            (after(&root, &["5i6h"]), vec![("5a5b", 0, 9), ("5a4b", 0, 11)]),
            (returning, vec![("5b6b", 0, 10)]),
            (loop_b, vec![("6b5b", 0, 10)]),
        ]),
    );
    let mut prefix = ["5i5h", "5a5b", "5h5i", "5b5a"].repeat(4);
    prefix.extend(["7g7f", "3c3d"]);
    let records = dir.path().join("games.jsonl");
    let games = [
        ("b", ["5i4h", "5a5b", "4h5i"], cycle.repeat(6)),
        ("w", ["5i6h", "5a5b", "6h5i"], cycle.repeat(2)),
        ("d", ["5i4h", "5a4b", "4h5i"], vec!["4b5a"]),
    ];
    let mut jsonl = String::new();
    for (res, branch, tail) in games {
        let moves: Vec<_> =
            prefix.iter().copied().chain(branch).chain(tail).map(|mv| [mv]).collect();
        writeln!(
            jsonl,
            "{}",
            serde_json::json!({"br": 3900, "wr": 3900, "res": res, "mv": moves})
        )
        .unwrap();
    }
    std::fs::write(&records, jsonl).unwrap();
    let mut args = args(dir.path(), master, Some(freq), PathBuf::new(), 1);
    args.side = SideArg::B;
    args.own_alts = true;
    args.start_moves = Some(prefix.join(" "));
    args.opp_book = None;
    args.opp_records = Some(records);
    args.enqueue_out = None;
    args.game_from_book = false;
    args.weight_floor = 0.09;
    args.max_ply = 43;
    let table = args.table.clone();
    let summary = run_from(args, HIRATE_KEY).unwrap();
    assert_eq!(
        std::fs::read(table).unwrap(),
        include_bytes!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/tests/golden/book_mine/walk-own-alts.tsv"
        ))
    );
    assert_eq!(
        summary,
        concat!(
            "b: 止まった重み own 0.1375 / out 0.2500 / rare 0.0250 / tiny 0.0750 / max 0.5125\n",
            "b: 読み始める重み (手数の帯) 20-29: 0.1375\n",
            "b: 読み始める局面 1 (重み 0.5 以上 0)\n",
        )
    );
}

#[test]
fn outputs_must_not_overwrite_inputs_or_each_other() {
    let dir = tempfile::tempdir().unwrap();
    let (master, freq, big) = write_inputs(dir.path());
    let base = || args(dir.path(), master.clone(), Some(freq.clone()), big.clone(), 1);
    let mut same = base();
    same.table = freq.clone();
    assert!(run_from(same, ROOT).is_err());
    let mut same = base();
    same.enqueue_out = Some(master.clone());
    assert!(run_from(same, ROOT).is_err());
    let mut same = base();
    same.enqueue_out = Some(dir.path().join("sub").join("..").join("walk1.tsv"));
    let err = run_from(same, ROOT).unwrap_err().to_string();
    assert!(err.contains("--table"), "{err}");
}

fn queue_args(dir: &Path) -> WalkArgs {
    args(dir, PathBuf::new(), None, PathBuf::new(), 1)
}

fn existing_line() -> Line {
    Line {
        group: None,
        id: "existing".into(),
        root: format!("sfen {ROOT} 9"),
        roots: Vec::new(),
        own: "b".into(),
        depth: 1,
        priority: 100,
        hold: false,
        game: Vec::new(),
        opts: Opts::default(),
        memo: None,
    }
}

fn exclusions(dir: &Path, lines: &[Line]) -> Excluded {
    let path = dir.join("exclude.jsonl");
    std::fs::write(&path, format_queue(lines).unwrap()).unwrap();
    excluded_positions(&[path]).unwrap()
}

#[test]
fn queue_excludes_roots_by_position_and_own_and_counts_every_matching_id() {
    let dir = tempfile::tempdir().unwrap();
    let args = queue_args(dir.path());
    let more = after(ROOT, &["5i4h", "5a5b"]);
    let mut line = existing_line();
    line.roots.push(format!("sfen {more} 33"));
    let mut other = line.clone();
    other.id = "other".into();
    let excluded = exclusions(dir.path(), &[line, other]);
    let mut white = own_row(ROOT, 0, 0.8);
    white.side = "w";
    let rows = vec![own_row(ROOT, 0, 0.8), own_row(&more, 2, 0.8), white];
    let (lines, counts) = queue_lines(&rows, &args, &excluded).unwrap();
    assert_eq!(lines.len(), 1);
    assert_eq!(lines[0].own, "w");
    assert_eq!(counts.sides["b"], 2);
    assert_eq!(counts.ids, BTreeMap::from([("existing".into(), 2), ("other".into(), 2)]));
    assert!(counts.format().contains("w: 既存の木で除いたキューの行 0"));
}

#[test]
fn queue_excludes_game_positions_only_for_own_within_depth_plus_one() {
    let dir = tempfile::tempdir().unwrap();
    let args = queue_args(dir.path());
    let moves = ["5i4h", "5a5b", "4h3h", "5b5c"];
    let mut line = existing_line();
    line.depth = 2;
    line.game = vec![moves.iter().map(|m| (*m).into()).collect()];
    for own in ["b", "w", "bw"] {
        line.own = own.into();
        let excluded = exclusions(dir.path(), &[line.clone()]);
        for n in 1..=4 {
            for side in ["b", "w"] {
                let mut row = own_row(&after(ROOT, &moves[..n]), n, 1.0);
                row.side = side;
                let expected = n <= 3 && own.contains(side) && (n % 2 == 0) == (side == "b");
                let (lines, _) = queue_lines(&[row], &args, &excluded).unwrap();
                assert_eq!(lines.is_empty(), expected, "own={own} side={side} n={n}");
            }
        }
    }
}

/// E1 と E2 の重みを別の印にする。
struct SplitAt(String, String);

impl Tagger for SplitAt {
    fn start(&mut self, _: &str) -> Result<u32> {
        Ok(0)
    }
    fn step(&mut self, tag: u32, parent: &str, _: &str, _: &str) -> Result<u32> {
        Ok(if parent == self.0 {
            1
        } else if parent == self.1 {
            2
        } else {
            tag
        })
    }
    fn coarsen(&mut self, _: u32) -> u32 {
        0
    }
}

/// 2 本の手順が F で合流する (それぞれ重み 0.25)。下限 0.3 は合流した 0.5 で判定し、印の違う 0.25 ずつは粗い印で足す。
#[test]
fn tags_split_weights_without_changing_where_the_walk_stops() {
    let b = after(ROOT, &["5i4h", "5a5b"]);
    let c = after(&b, &["4h3h"]);
    let (d1, d2) = (after(&c, &["5b5c"]), after(&c, &["5b4c"]));
    let (e1, e2) = (after(&d1, &["3h3g"]), after(&d2, &["3h3g"]));
    let master = positions(&[
        (ROOT, "5i4h", "main", ""),
        (&b, "4h3h", "main", ""),
        (&d1, "3h3g", "main", ""),
        (&d2, "3h3g", "main", ""),
    ]);
    let freq = BTreeMap::from([
        (after(ROOT, &["5i4h"]), vec![("5a5b", 0, 10)]),
        (c.clone(), vec![("5b5c", 0, 5), ("5b4c", 0, 5)]),
        (e1.clone(), vec![("5c4d", 0, 5), ("5c6d", 0, 5)]),
        (e2.clone(), vec![("4c4d", 0, 5), ("4c3d", 0, 5)]),
    ]);
    let options = WalkOptions {
        floor: 0.3,
        ..options()
    };
    let sums = |rows: &[Row]| {
        let mut sums: BTreeMap<(&str, String), f64> = BTreeMap::new();
        for r in rows {
            *sums.entry((r.stop.as_str(), r.key.clone())).or_default() += r.weight;
        }
        sums
    };
    let plain =
        walk_side(&master, &mut sources(Some(freq.clone()), None), "b", ROOT, &[], options, None)
            .unwrap();
    let overrides = HashMap::new();
    let from = WalkFrom {
        start: ROOT,
        start_moves: &[],
        overrides: &overrides,
    };
    let mut tagger = SplitAt(e1, e2);
    let tagged =
        walk_side_with(&master, &mut sources(Some(freq), None), "b", &from, &mut tagger, options)
            .unwrap();
    assert_eq!(sums(&plain), sums(&tagged));
    let f = after(&after(&d1, &["3h3g"]), &["5c4d"]);
    let own: Vec<&Row> = tagged.iter().filter(|r| r.stop == Stop::Own).collect();
    assert_eq!(own.len(), 1);
    assert_eq!((own[0].key.as_str(), own[0].tag), (f.as_str(), 0));
    assert!(close(own[0].weight, 0.5));
    assert_eq!(tagged.iter().filter(|r| r.stop == Stop::Tiny).count(), 2);
}
