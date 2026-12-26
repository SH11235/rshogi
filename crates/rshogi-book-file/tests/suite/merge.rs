//! 合流と伝播。全体を解いた結果・部分伝播・元のファイルの 3 つを突き合わせる。

use std::collections::{BTreeMap, BTreeSet};
use std::io::{self, Write};
use std::ops::ControlFlow;

use rshogi_book::Book;
use rshogi_book_file::book::{BookFile, DbStyle, Entry, Format, Row};
use rshogi_book_file::cut::{Conditions, Cutter};
use rshogi_book_file::error::{Error, Phase, Progress, Result};
use rshogi_book_file::key::{Board, BookMove, Key};
use rshogi_book_file::layer::{Layer, Overlay, read_db};
use rshogi_book_file::merge::{
    MergeSession, Method, Outcome, Preview, Sample, Summary, estimate, merge, preview, sample,
};
use rshogi_book_file::parents::parents;
use rshogi_book_file::source::ReadAt;
use rshogi_book_file::write::{sort_db, sort_entries};
use rshogi_core::types::{Color, Piece, PieceType};

use crate::common::{
    self, DB, HIRATE, Rng, Watched, YBB, go_on, key, layer_on, legal_moves, options, read_all, row,
    to_bytes, ybb_record,
};

const PARTIAL: Method = Method::Partial { limit: usize::MAX };
const METHODS: [Method; 2] = [Method::Full, PARTIAL];

fn go<S: ReadAt>(
    book: &BookFile<S>,
    layer: &Layer,
    draw: i32,
    method: Method,
    out: impl Write,
) -> Result<Summary> {
    // 同じ段では、総量が分かった後の済んだ量が減らず、総量も変わらない。親は、範囲を広げるたびに
    // 数え直して探す。
    let mut last: Option<Progress> = None;
    let mut observer = |now: Progress| {
        if let Some(last) = last.replace(now).filter(|last| last.total != 0)
            && last.phase == now.phase
            && !matches!(now.phase, Phase::Solve | Phase::Parents)
        {
            assert!(last.done <= now.done && last.total == now.total, "{last:?} {now:?}");
        }
        ControlFlow::Continue(())
    };
    match merge(book, layer, draw, method, out, &mut observer)? {
        Outcome::Done(summary) => Ok(summary),
        Outcome::TooWide => panic!("上限超過"),
    }
}

fn run(base: &[u8], layer: &Layer, draw: i32, method: Method) -> Result<(Summary, Vec<u8>)> {
    let mut out = Vec::new();
    let summary = go(&BookFile::open(base)?, layer, draw, method, &mut out)?;
    let entries = read(&out);
    assert_eq!(summary.positions, entries.len() as u64);
    assert_eq!(summary.rows, entries.values().map(|entry| entry.rows.len() as u64).sum::<u64>());
    Ok((summary, out))
}

fn previewed(base: &[u8], layer: &Layer, draw: i32, limit: usize) -> Outcome<Preview> {
    preview(&BookFile::open(base).unwrap(), layer, draw, limit, &mut go_on).unwrap()
}

fn previewed_values(found: Preview) -> BTreeMap<Key, Vec<i32>> {
    let values = |rows: Vec<(i32, bool)>| rows.into_iter().map(|(value, _)| value).collect();
    found.values.into_iter().map(|(key, rows)| (key, values(rows))).collect()
}

fn sampled(bytes: &[u8], draw: i32) -> Sample {
    sample(&BookFile::open(bytes).unwrap(), draw, 10_000, &mut go_on).unwrap()
}

fn read(bytes: &[u8]) -> BTreeMap<Key, Entry> {
    let entries = read_all(&BookFile::open(bytes).unwrap());
    entries.into_iter().map(|entry| (entry.key, entry)).collect()
}

/// 合法手のうち、最高値の先頭。
fn top(entry: &Entry) -> Option<(i32, BookMove)> {
    let position = entry.key.board().unwrap().position().unwrap();
    let legal = entry.rows.iter().rev().filter(|row| row.mv.legal(&position).is_some());
    legal.max_by_key(|row| row.value).map(|row| (row.value, row.mv))
}

fn bests(bytes: &[u8]) -> BTreeMap<Key, Option<i32>> {
    read(bytes)
        .iter()
        .map(|(key, entry)| (*key, top(entry).map(|top| top.0)))
        .collect()
}

fn entry(sfen: &str, rows: &[Row]) -> Entry {
    common::entry(key(sfen), rows.to_vec())
}

/// 両方の向きで載っている局面の無い定跡に足す層。
fn layer(entries: &[Entry]) -> Layer {
    let entries = entries.iter().map(|entry| Entry {
        ply: 3,
        ..entry.clone()
    });
    layer_on(b"", &entries.collect::<Vec<_>>())
}

const P: &str = "4k4/9/9/9/9/9/9/9/4K4 b - 1";
const U: &str = "4k4/9/9/9/9/9/9/4K4/9 w - 2";
const V: &str = "9/4k4/9/9/9/9/9/4K4/9 b - 3";

/// P から U、U から V へ進む定跡。
fn chain(p: i32, u: i32, v: i32) -> Vec<Entry> {
    vec![
        entry(P, &[row("5i5h", p)]),
        entry(U, &[row("5a5b", u)]),
        entry(V, &[row("5h4h", v)]),
    ]
}

/// 玉だけの局面を密につないだ、`24 * whites` 局面の定跡。行き先の多くが定跡の中にある。一部の局面は、手の違う
/// 反転した向きでも載せる。
fn kings(rng: &mut Rng, whites: usize) -> Vec<Entry> {
    let mut entries = Vec::new();
    for i in 0..24 * whites {
        let (black, white) = (i / 2 / whites, i / 2 % whites);
        let mut board = Board::empty([Color::Black, Color::White][i % 2]);
        board.squares[black / 3 * 9 + 6 + black % 3] = Piece::new(Color::Black, PieceType::King);
        board.squares[white / 4 * 9 + white % 4] = Piece::new(Color::White, PieceType::King);
        let sides = match rng.below(6) {
            0 => vec![board, board.flipped()],
            1 | 2 => vec![board.flipped()],
            _ => vec![board],
        };
        for board in sides {
            let mut moves = legal_moves(&board.position().unwrap());
            let mut rows = Vec::new();
            for _ in 0..(2 + rng.below(4)).min(moves.len()) {
                rows.push(Row {
                    mv: moves.swap_remove(rng.below(moves.len())),
                    depth: 7,
                    ..row("", rng.below(9) as i32 * 10 - 40)
                });
            }
            entries.push(common::entry(board.key().unwrap(), rows));
        }
    }
    entries
}

/// `entries` の一部を抜き、足す分にする。先頭・末尾・中ほどの続いた局面と、残した局面の手を含む。両方の向きで
/// 載っている局面には、足す手を多くする。
fn split(rng: &mut Rng, mut entries: Vec<Entry>, format: Format) -> (Vec<Entry>, Vec<Entry>) {
    sort_entries(&mut entries, format).unwrap();
    let keys: BTreeSet<Key> = entries.iter().map(|entry| entry.key).collect();
    let n = entries.len();
    let middle = 5 + rng.below(n - 20);
    let (mut base, mut added) = (Vec::new(), Vec::new());
    for (i, mut entry) in entries.into_iter().enumerate() {
        if i < 3 || i + 3 >= n || (middle..middle + 4).contains(&i) || rng.below(40) == 0 {
            added.push(entry);
            continue;
        }
        let both_ways = keys.contains(&entry.key.flipped().unwrap());
        let row = match rng.below(if both_ways { 3 } else { 20 }) {
            0 => entry.rows.pop(),
            1 => Some(Row {
                value: 31 + rng.below(9) as i32,
                depth: 99,
                ..entry.rows[0]
            }),
            _ => None,
        };
        added.extend(row.map(|row| Entry {
            ply: 9,
            rows: vec![row],
            ..entry
        }));
        base.push(entry);
    }
    (base, added)
}

/// `added` を 1 つずつ、向きの同じ局面か、無ければ反転した局面に重ねた定跡。
fn joined(base: &[u8], added: &[Entry]) -> Vec<Entry> {
    let mut joined = read(base);
    for entry in added {
        let mut entry = entry.clone();
        let flipped = entry.key.flipped().unwrap();
        if !joined.contains_key(&entry.key) && joined.contains_key(&flipped) {
            entry = entry.flipped().unwrap();
        }
        let old = joined.entry(entry.key).or_insert(Entry {
            rows: Vec::new(),
            ..entry
        });
        for row in entry.rows {
            old.rows.retain(|old| old.mv != row.mv);
            old.rows.push(row);
        }
    }
    joined.into_values().collect()
}

/// 空白・列の数・コメント・手数だけが違う `sfen` 行の揺れを混ぜたテキスト。
fn decorated(rng: &mut Rng, entries: &[Entry], eol: &str, last_newline: bool) -> String {
    let head = ["#YANEURAOU-DB2016 1.00", "# NOE:12345", "// 前書き", ""];
    let mut lines = head.map(str::to_string).to_vec();
    for (i, entry) in entries.iter().enumerate() {
        let (sfen, ply) = (entry.key.sfen().unwrap(), entry.ply);
        lines.push(match rng.below(5) {
            0 => format!("sfen {sfen}"),
            1 => format!("sfen {sfen} {ply}  "),
            _ => format!("sfen {sfen} {ply}"),
        });
        if rng.below(10) == 0 {
            lines.push(format!("sfen {sfen} {}", ply + 2));
        }
        for row in &entry.rows {
            let (mv, x) = (row.mv.usi(), row.value);
            lines.push(match rng.below(6) {
                0 => format!("{mv} 5a5b {x} 7 123"),
                1 => format!(" {mv}\tnone  {x:+} 007 1 余分 "),
                2 => format!("{mv} none {x}"),
                3 => format!("{mv} none {x} 7"),
                _ => format!("{mv} none {x} 7 1"),
            });
            match rng.below(30) {
                0 => lines.push(format!("# 手の後 {i}")),
                1 => lines.push(String::new()),
                2 => lines.push("none none 77 1 1".to_string()),
                _ => {}
            }
        }
        if rng.below(20) == 0 {
            lines.push(format!("// 局面の後 {i}"));
        }
    }
    lines.join(eol) + if last_newline { eol } else { "" }
}

/// `text` の行から、足した局面と手を除き、残った手の値を伏せたもの。`base` は足す前の定跡。
fn kept_lines(text: &str, base: &str, layer: &Layer) -> Vec<String> {
    let book = BookFile::open(base.as_bytes()).unwrap();
    let base = read(base.as_bytes());
    let mut lines = Vec::new();
    let (mut before, mut added) = (None, Vec::new());
    for line in text.lines() {
        if let Some(sfen) = line.strip_prefix("sfen ") {
            let key = key(sfen.trim());
            before = base.get(&key);
            added = layer
                .find_either(&book, &key)
                .unwrap()
                .map_or(Vec::new(), |found| found.entry.rows);
        }
        let mut columns = line.split_whitespace();
        let mv = columns.next().map(BookMove::from_usi);
        let value = columns.nth(1).filter(|_| !line.starts_with(['#', '/', 's']));
        let has = |rows: &[Row]| rows.iter().any(|row| Some(row.mv) == mv);
        match (before, value) {
            // 足した局面は、手の行だけを持つ。
            (None, Some(_)) => assert!(has(&added), "{line:?}"),
            (None, None) if line.starts_with("sfen ") => assert!(!added.is_empty(), "{line:?}"),
            (Some(before), Some(_)) if has(&added) && !has(&before.rows) => {}
            (Some(_), Some(value)) => {
                let at = value.as_ptr().addr() - line.as_ptr().addr();
                // 足した分にもある手は、深さも替わる。
                let rest = if has(&added) {
                    ""
                } else {
                    &line[at + value.len()..]
                };
                lines.push(format!("{}値{rest}", &line[..at]));
            }
            _ => lines.push(line.to_string()),
        }
    }
    lines
}

/// 触らない行はバイト単位で残り、部分伝播と全体の伝播が一致し、書いた値が行き先と合う。
#[test]
fn merged_text_keeps_untouched_lines_and_both_methods_agree() {
    let (mut added_rows, mut changed_moves, mut both_ways) = (0, 0, 0);
    for seed in 0..6 {
        let mut rng = Rng(seed);
        let entries = kings(&mut rng, 8);
        let (base, added) = split(&mut rng, entries, DB);
        let (eol, last_newline) = (["\n", "\r\n"][seed as usize % 2], seed % 4 < 2);
        let draw = [0, 25, 0, -25][seed as usize % 4];
        let text = decorated(&mut rng, &base, eol, last_newline);

        let solved = run(text.as_bytes(), &Layer::new(), draw, Method::Full).unwrap().1;
        for method in METHODS {
            let again = run(&solved, &Layer::new(), draw, method).unwrap();
            assert!(again.1 == solved && again.0.changed_values == 0, "{seed} {method:?}");
        }
        let solved = String::from_utf8(solved).unwrap();
        assert_eq!(solved.ends_with('\n'), last_newline);
        let noe = |positions: u64| format!("# NOE:{positions}");
        let expected = text.replace("# NOE:12345", &noe(base.len() as u64));
        let before = read(solved.as_bytes());
        let none = Layer::new();
        assert_eq!(kept_lines(&solved, &solved, &none), kept_lines(&expected, &solved, &none));

        let layer = layer_on(solved.as_bytes(), &added);
        both_ways += layer
            .iter()
            .filter(|(key, _)| layer.get(&key.flipped().unwrap()).is_some())
            .count();
        let outs = METHODS.map(|method| {
            let (mut summary, out) = run(solved.as_bytes(), &layer, draw, method).unwrap();
            let sample = sampled(&out, draw);
            assert_eq!(sample.ratio(), Some(1.0), "{seed} {method:?}");
            let book = BookFile::open(solved.as_bytes()).unwrap();
            let cost = estimate(&book, &layer, draw, method, sample, &mut go_on).unwrap();
            assert_eq!((cost.positions, cost.rows), (summary.positions, summary.rows));

            let after = read(&out);
            let changed = |changed: fn(&(i32, BookMove), &(i32, BookMove)) -> bool| {
                let tops = before.iter().map(|(key, old)| (top(old), top(&after[key])));
                tops.filter(|(old, new)| changed(&old.unwrap(), &new.unwrap())).count() as u64
            };
            assert_eq!(summary.changed_values, changed(|old, new| old.0 != new.0));
            assert_eq!(summary.changed_moves, changed(|old, new| old.1 != new.1));
            assert_eq!(summary.added_positions, (after.len() - before.len()) as u64);
            changed_moves += summary.changed_moves;
            added_rows += summary.added_rows;

            let out = String::from_utf8(out).unwrap();
            let newlines = out.matches('\n').count();
            assert_eq!(out.matches("\r\n").count(), if eol == "\n" { 0 } else { newlines });
            let expected = solved.replace(&noe(base.len() as u64), &noe(summary.positions));
            assert_eq!(kept_lines(&out, &solved, &layer), kept_lines(&expected, &solved, &layer));
            (summary.method, summary.solved) = (Method::Full, 0);
            (summary, bests(out.as_bytes()))
        });
        assert!(outs[0] == outs[1], "{seed} {draw}");
        let whole = to_bytes(&joined(solved.as_bytes(), &added), DB);
        let expected = bests(&run(&whole, &Layer::new(), draw, Method::Full).unwrap().1);
        assert!(outs[0].1 == expected, "{seed} {draw}");
    }
    assert!(added_rows > 100 && changed_moves > 20, "{added_rows} {changed_moves}");
    assert!(both_ways > 20, "{both_ways}");
}

/// 値の無い手を含む定跡と、足す分。U の手は 1 位・葉・Z へ進む手の順。
const BLANKS: [&str; 5] = [
    "4k4/9/9/9/9/9/9/9/4K4 b - 1\n5i5h none -30\n5i4i none -20\n5i6i none\n5i5g none\nnone none\n",
    "4k4/9/9/9/9/9/9/4K4/9 w - 2\n5a6a none 30\n5a5b none 30.5 7\n5a4a\n",
    "5k3/9/9/9/9/9/9/4K4/9 b - 3\n5h4h none 0\n",
    "k8/9/9/9/9/9/9/9/4K4 b - 1\n5i4i none none 5 6\n",
    "8k/9/9/9/9/9/9/9/4K4 b - 1\n5i4i none 50\n",
];
const BLANKS_ADDED: &str = "sfen 4k4/9/9/9/9/9/9/4K4/9 w - 2\n5a6a none 40 1 1\n\
                            sfen 8k/9/9/9/9/9/9/9/4K4 b - 1\n5i6i\n";

fn blanks() -> (Vec<u8>, Layer) {
    let text = BLANKS.map(|entry| format!("sfen {entry}")).concat();
    let base = sort_db(text.as_bytes()).unwrap();
    let layer = layer_on(&base, &read_db(&BLANKS_ADDED.as_bytes()).unwrap());
    (base, layer)
}

/// 値の無い手は 0 として解く。定跡の中へ進む手には決まった値を書き、外へ進む手は 0 のままなら元の列を残す。数える
/// のは外へ進む手だけ。
#[test]
fn moves_without_a_value_are_solved_as_zero_and_counted() {
    let (base, layer) = blanks();
    assert_eq!(sampled(&base, 0).unscored, 3);
    let text = String::from_utf8(base.clone()).unwrap().replace("5a4a\n", "5a4a none 0\n");
    let (summary, out) = run(&base, &Layer::new(), 0, Method::Full).unwrap();
    assert_eq!((summary.unscored, String::from_utf8(out).unwrap()), (3, text.clone()));
    let (summary, out) = run(&base, &Layer::new(), 0, PARTIAL).unwrap();
    assert_eq!((summary.unscored, out == base), (0, true));

    let expected = text
        .replace("5i5h none -30", "5i5h none -40")
        .replace("5a6a none 30", "5a6a none 40 1")
        .replace("5i4i none 50\n", "5i4i none 50\n5i6i none 0 0\n");
    // 部分伝播が解き直すのは U だけで、U の葉と足した手を数える。
    for (method, unscored) in [(Method::Full, 4), (PARTIAL, 2)] {
        let (summary, out) = run(&base, &layer, 0, method).unwrap();
        assert_eq!(String::from_utf8(out).unwrap(), expected);
        assert_eq!(summary.unscored, unscored, "{method:?}");
    }

    // 元の定跡にも値の無い同じ手は、足しても解き直さず、部分伝播では数えない。
    let base = format!("sfen {P}\n5i5h none none\n5i4i none 30\n");
    let added = read_db(&format!("sfen {P}\n5i5h none none 5\n").as_bytes()).unwrap();
    let layer = layer_on(base.as_bytes(), &added);
    let [full, partial] = METHODS.map(|method| run(base.as_bytes(), &layer, 0, method).unwrap());
    assert!(full.1 == partial.1);
    assert_eq!((full.0.unscored, partial.0.unscored, partial.0.solved), (1, 0, 0));
}

/// 伝え直した値を重ねると、行き先から値の決まった手は値を持ち、0 として計算した手は値の無いまま。
#[test]
fn previewed_values_fill_only_moves_that_lead_into_the_book() {
    let (base, layer) = blanks();
    let book = BookFile::open(&base).unwrap();
    let scored = |overlay: &Overlay<'_, _>, key: &Key| {
        let rows = overlay.find_either(key).unwrap().unwrap().entry.rows;
        rows.iter().map(|row| (row.value, row.scored)).collect::<Vec<_>>()
    };
    let u = [(40, true), (0, false), (0, false)];
    assert_eq!(scored(&Overlay::new(&book, &layer, 0), &key(U)), u);
    let Outcome::Done(found) = previewed(&base, &layer, 0, usize::MAX) else {
        panic!("上限超過");
    };
    let overlay = Overlay::new(&book, &layer, 0).with_values(&found.values);
    let p = [(-40, true), (-20, true), (0, false), (0, false), (0, false)];
    let u = [(40, true), (0, false), (0, true)];
    for (sfen, expected) in [
        (P, &p[..]),
        (U, &u),
        ("8k/9/9/9/9/9/9/9/4K4 b - 1", &[(50, true), (0, false)]),
    ] {
        assert_eq!(scored(&overlay, &key(sfen)), expected, "{sfen}");
        assert_eq!(scored(&overlay, &key(sfen).flipped().unwrap()), expected, "{sfen}");
    }
}

/// 値の無い手の行き先を足したとき、行き先の値が 0 でも、値のある手になる。
#[test]
fn previewed_zeros_fill_moves_that_lead_into_the_book() {
    let base = format!("sfen {P}\n5i5h none none\n5i4i none 30\n");
    let book = BookFile::open(base.as_bytes()).unwrap();
    let layer = layer(&[entry(U, &[row("5a6a", 0)])]);
    for draw in [0, 25] {
        let Outcome::Done(found) = previewed(base.as_bytes(), &layer, draw, usize::MAX) else {
            panic!("上限超過");
        };
        let overlay = Overlay::new(&book, &layer, draw).with_values(&found.values);
        let rows = overlay.find_either(&key(P)).unwrap().unwrap().entry.rows;
        let shown: Vec<_> = rows.iter().map(|row| (row.value, row.scored)).collect();
        assert_eq!(shown, [(0, true), (30, true)], "{draw}");
        for method in METHODS {
            assert_eq!(run(base.as_bytes(), &layer, draw, method).unwrap().0.unscored, 0);
        }
    }
}

/// 手を足した局面では、解き直さなくても、定跡の中へ進む値の無い手に、決まっている 0 を付ける。重ねた値と書き出した
/// 値は揃う。
#[test]
fn zeros_that_lead_into_the_book_are_written_even_without_solving() {
    let base = format!(
        "sfen {P}\n5i5h none  # {P}\n5i4i none 30\n5i6i none none\nsfen {U}\n5a6a none 0\n"
    );
    let base = sort_db(base.as_bytes()).unwrap();
    let book = BookFile::open(&base).unwrap();
    for (value, solved) in [(10, 0), (40, 1)] {
        let layer = layer_on(&base, &[entry(P, &[row("5i4h", value)])]);
        let Outcome::Done(found) = previewed(&base, &layer, 0, usize::MAX) else {
            panic!("上限超過");
        };
        assert_eq!(found.solved, solved);
        let expected = [(0, true), (30, true), (0, false), (value, true)];
        let shown = |entry: Entry| -> Vec<_> {
            entry.rows.iter().map(|row| (row.value, row.scored)).collect()
        };
        let overlay = Overlay::new(&book, &layer, 0).with_values(&found.values);
        assert_eq!(shown(overlay.find_either(&key(P)).unwrap().unwrap().entry), expected);
        for method in METHODS {
            let (_, out) = run(&base, &layer, 0, method).unwrap();
            assert_eq!(shown(read(&out).remove(&key(P)).unwrap()), expected, "{method:?}");
        }
    }
}

/// 同じ値で並んで 1 下がっても、値の無い手は値の無いまま。書き出す値とは揃える。
#[test]
fn previewed_ties_leave_moves_without_a_value_blank() {
    let base = format!("sfen {P}\n5i5h none none\n5i4i none none\n5i6i none none\n");
    let added = [
        entry(U, &[row("5a6a", 50)]),
        read_db(&format!("sfen {P}\n5i4h\n").as_bytes()).unwrap().remove(0),
    ];
    let book = BookFile::open(base.as_bytes()).unwrap();
    let layer = layer_on(base.as_bytes(), &added);
    let Outcome::Done(found) = previewed(base.as_bytes(), &layer, 0, usize::MAX) else {
        panic!("上限超過");
    };
    let overlay = Overlay::new(&book, &layer, 0).with_values(&found.values);
    let rows = overlay.find_either(&key(P)).unwrap().unwrap().entry.rows;
    let shown: Vec<_> = rows.iter().map(|row| (row.value, row.scored)).collect();
    assert_eq!(shown, [(-50, true), (0, false), (-1, false), (-1, false)]);
    for method in METHODS {
        let (summary, out) = run(base.as_bytes(), &layer, 0, method).unwrap();
        assert_eq!(summary.unscored, 3, "{method:?}");
        let written: Vec<_> = read(&out)[&key(P)].rows.iter().map(|row| row.value).collect();
        assert_eq!(written, [-50, 0, -1, -1], "{method:?}");
    }
}

/// 値を `none` に替えた定跡と足す分は、0 と書いたものと同じに解け、0 として計算した手の数だけが違う。
#[test]
fn a_book_without_values_is_solved_like_a_book_with_zeros() {
    let blank = |bytes: &[u8]| {
        let text = std::str::from_utf8(bytes).unwrap();
        text.replace(" none 0 ", " none none ").into_bytes()
    };
    let (mut in_full, mut in_partial, mut tied) = (0, 0, 0);
    for seed in 0..12 {
        let mut rng = Rng(seed);
        let draw = [0, 25][seed as usize % 2];
        let entries = kings(&mut rng, 8);
        let (base, added) = split(&mut rng, entries, DB);
        let base = run(&to_bytes(&base, DB), &Layer::new(), draw, Method::Full).unwrap().1;
        let blank_base = blank(&base);
        let blank_added: Vec<Entry> = added
            .iter()
            .flat_map(|entry| read_db(&blank(&to_bytes(std::slice::from_ref(entry), DB))).unwrap())
            .collect();
        let blank_layer = layer_on(&blank_base, &blank_added);
        let unscored = METHODS.map(|method| {
            let expected = run(&base, &layer_on(&base, &added), draw, method).unwrap();
            assert_eq!(expected.0.unscored, 0);
            let (summary, out) = run(&blank_base, &blank_layer, draw, method).unwrap();
            let text = String::from_utf8(out).unwrap().replace(" none none ", " none 0 ");
            assert!(text.as_bytes() == expected.1, "{seed} {method:?}");
            summary.unscored
        });

        let whole = joined(&blank_base, &blank_added);
        let keys: BTreeSet<Key> = whole.iter().map(|entry| entry.key).collect();
        let has = |board: Board| keys.contains(&board.key().unwrap());
        let Outcome::Done(found) = previewed(&blank_base, &blank_layer, draw, usize::MAX) else {
            panic!("上限超過");
        };
        let book = BookFile::open(&blank_base).unwrap();
        let overlay = Overlay::new(&book, &blank_layer, draw).with_values(&found.values);
        let mut leaves = 0;
        for entry in &whole {
            let board = entry.key.board().unwrap();
            let shown = overlay.find_either(&entry.key).unwrap().unwrap().entry.rows;
            assert_eq!(shown.len(), entry.rows.len());
            for row in &entry.rows {
                let child = board.play(row.mv).unwrap();
                if !has(child) && !(draw == 0 && has(child.flipped())) {
                    let shown = shown.iter().find(|shown| shown.mv == row.mv).unwrap();
                    assert_eq!(shown.scored, row.scored, "{seed} {shown:?}");
                    leaves += u64::from(!row.scored);
                    tied += u64::from(!shown.scored && shown.value == -1);
                }
            }
        }
        assert_eq!(unscored[0], leaves, "{seed}");
        assert!(unscored[1] <= leaves, "{seed}");
        in_full += unscored[0];
        in_partial += unscored[1];

        // 元の定跡の手に値が揃っていれば、部分伝播も同じ数になる。
        let blank_layer = layer_on(&base, &blank_added);
        let [full, partial] =
            METHODS.map(|method| run(&base, &blank_layer, draw, method).unwrap().0.unscored);
        assert_eq!(full, partial, "{seed}");
    }
    assert!(
        0 < in_partial && in_partial < in_full && in_full > 100,
        "{in_partial} {in_full}"
    );
    assert!(tied > 0);
}

#[test]
fn tiny_text_books() {
    let new = entry(P, &[row("5i4i", 42)]);
    let added = layer(std::slice::from_ref(&new));
    let long = format!("sfen {}\n5i4i none 42 1 1\n", P.replace(" 1", " 3"));
    let head = "#YANEURAOU-DB2016 1.00";
    for (base, expected) in [
        (String::new(), long.clone()),
        (head.to_string(), format!("{head}\n{long}")),
        (
            format!("{head}\r\n# NOE:0\r\n"),
            format!("{head}\r\n# NOE:1\r\n{}", long.replace('\n', "\r\n")),
        ),
        (format!("sfen {P}"), format!("sfen {P}\n5i4i none 42 1 1\n")),
        (format!("\u{feff}sfen {P}\n"), format!("\u{feff}sfen {P}\n5i4i none 42 1 1\n")),
        (
            format!("sfen {P}\n5i4i none 7 1 9 # x"),
            format!("sfen {P}\n5i4i none 42 1 9 # x"),
        ),
        (
            format!("sfen {P}\n5i4i none 7 # 1 {P}"),
            format!("sfen {P}\n5i4i none 42 1 # 1 {P}"),
        ),
        (format!("sfen {P}\n5i4i #{P} "), format!("sfen {P}\n5i4i none 42 1 #{P} ")),
        (format!("sfen {P}\n5i4i 5a5b"), format!("sfen {P}\n5i4i 5a5b 42 1")),
        (format!("sfen {P}\n5i4i"), format!("sfen {P}\n5i4i none 42 1")),
        (
            format!("sfen {P}\n5i5h none 7\n\n# 後"),
            format!("sfen {P}\n5i5h none 7\n5i4i none 42 1\n\n# 後"),
        ),
    ] {
        for method in METHODS {
            let out = run(base.as_bytes(), &added, 0, method).unwrap().1;
            assert_eq!(String::from_utf8(out).unwrap(), expected, "{base:?}");
            let out = run(base.as_bytes(), &Layer::new(), 0, method).unwrap().1;
            assert_eq!(String::from_utf8(out).unwrap(), base);
        }
    }
    let empty = to_bytes(&[], YBB);
    for method in METHODS {
        assert_eq!(run(&empty, &Layer::new(), 0, method).unwrap().1, empty);
        let out = run(&empty, &added, 0, method).unwrap().1;
        let written = Entry {
            ply: 3,
            ..new.clone()
        };
        assert_eq!(out, to_bytes(&[written], YBB));
    }
}

#[test]
fn only_the_changed_columns_are_rewritten() {
    let child = "4k4/9/9/9/9/9/9/9/5K3 w - 4";
    let unchanged = "sfen 2k6/9/9/9/9/9/9/9/4K4 b - 007\r\n6a6b none 099 11 2\r\n// memo\r\n";
    let input = format!(
        "#YANEURAOU-DB2016 1.00\r\n# NOE:2\r\n{unchanged}sfen {} 003\r\n5i4i  5a4a +7  9  87\r\n5i6i\tnone  -1  8  91\r\nnone none 300 10 3\r\n",
        &P[..P.len() - 2]
    );
    let deep = |usi, value| Row {
        depth: 12,
        count: 3,
        ..row(usi, value)
    };
    let flipped = common::entry(key(P).flipped().unwrap(), vec![deep("5a4a", 4), deep("5a5b", 4)]);
    let added = layer(&[entry(child, &[deep("5a4a", 20)]), flipped]);
    let expected = format!(
        "#YANEURAOU-DB2016 1.00\r\n# NOE:3\r\n{unchanged}sfen {} 003\r\n5i4i  5a4a -20  9  87\r\n5i6i\tnone  4  12  91\r\nnone none 300 10 3\r\n5i5h none 3 12 3\r\nsfen {} 3\r\n5a4a none 20 12 3\r\n",
        &P[..P.len() - 2],
        &child[..child.len() - 2]
    );
    for method in METHODS {
        let out = run(input.as_bytes(), &added, 0, method).unwrap().1;
        assert_eq!(String::from_utf8(out).unwrap(), expected);
    }
}

/// 64 KiB ずつ写すので、その境目が先頭部の終わりと局面数の行に来る長さで試す。
#[test]
fn long_header_is_copied() {
    let added = layer(&[entry(P, &[row("5i4i", 42)])]);
    let ends = [65_535, 65_536, 65_537, 140_000].map(|len| (9, len));
    let counts = [65_525, 65_527, 65_530, 65_533].map(|comment| (comment, 65_600));
    for (comment, len) in ends.into_iter().chain(counts) {
        let head = format!("# {}\n# NOE:7\n#", "a".repeat(comment));
        let head = format!("{head}{}\n", "b".repeat(len - head.len() - 1));
        let body = format!("sfen {P}\n5i5h none 1 1 1\n");
        let out = run(format!("{head}{body}").as_bytes(), &added, 0, Method::Full).unwrap().1;
        let expected = head.replace("NOE:7", "NOE:1") + &body + "5i4i none 42 1 1\n";
        assert!(out == expected.as_bytes(), "{comment} {len}");
    }
}

/// 書き出した定跡は読み直せる。1 局面が読める大きさを越えるなら、書き終えずにエラーにする。
#[test]
fn a_position_too_long_to_read_back_is_an_error() {
    let added = layer(&[entry(P, &[row("5i4i", 42)])]);
    let head = format!("sfen {P}\n5i5h none 1 1 1\n");
    // 局面の終わりは次の sfen 行で決まるので、その行の後ろの空白まで長さに入る。
    let line = format!("sfen {}{}\n", P.replace("4K4", "5K3"), " ".repeat(300));
    for next in [line.as_str(), ""] {
        let longest = (64 << 20) - next.len() - head.len() - "#\n5i4i none 42 1 1\n".len();
        for (comment, fits) in [(longest, true), (longest + 1, false)] {
            let text = format!("{head}#{}\n{next}", "a".repeat(comment));
            match run(text.as_bytes(), &added, 0, Method::Full) {
                Ok((_, out)) => assert!(fits && read(&out).contains_key(&key(P))),
                Err(error) => assert!(!fits && matches!(error, Error::TooLarge(_)), "{error}"),
            }
        }
    }
}

/// 改行の無い最後の `sfen` 行に CRLF を補っても、読める長さに収まる。
#[test]
fn a_newline_added_to_the_longest_sfen_line_keeps_it_readable() {
    let next = P.replace("4K4", "5K3");
    let line = format!("sfen {next}");
    let base = format!("sfen {P}\r\n5i5h none 1 1 1\r\n{line:<512}");
    let added = layer(&[entry(&next, &[row("4i4h", 7)])]);
    for method in METHODS {
        let out = run(base.as_bytes(), &added, 0, method).unwrap().1;
        assert_eq!(bests(&out)[&key(&next)], Some(7), "{method:?}");
    }
}

/// 壊れた `.ybb` で多くの局面が同じ手を指していても、ファイルに見合わない数の手を広げない。
#[test]
fn positions_sharing_the_same_rows_are_not_expanded() {
    let entries = kings(&mut Rng(77), 2);
    let mut bytes = to_bytes(&entries, YBB);
    let rows = (bytes.len() - ybb_record(entries.len() as u64)) / 6;
    for n in 0..entries.len() as u64 {
        let at = ybb_record(n) + 32;
        bytes[at..at + 8].copy_from_slice(&0u64.to_le_bytes());
        bytes[at + 10..at + 12].copy_from_slice(&(rows as u16).to_le_bytes());
    }
    let book = BookFile::open(bytes.as_slice()).unwrap();
    let result = preview(&book, &layer(&entries), 0, usize::MAX, &mut go_on);
    assert!(matches!(result, Err(Error::Format(_))));
}

/// `.ybb` では打つ手に成りの印が付いていることがある。印だけが違う手は同じ手。
#[test]
fn a_drop_marked_as_a_promotion_is_the_same_move() {
    let sfen = "4k4/9/9/9/9/9/9/9/4K4 b P 1";
    let marked = |value| Row {
        mv: BookMove::from_raw(BookMove::from_usi("P*5e").raw() | 1 << 15),
        ..row("P*5e", value)
    };
    let base = to_bytes(&[entry(sfen, &[marked(100)])], YBB);
    let added = layer(&[entry(sfen, &[marked(50)]), entry(sfen, &[row("P*5e", 10)])]);
    assert_eq!(added.iter().map(|(_, entry)| entry.rows.len()).sum::<usize>(), 1);
    for method in METHODS {
        let out = run(&base, &added, 0, method).unwrap().1;
        assert_eq!(read(&out)[&key(sfen)].rows.len(), 1, "{method:?}");
        assert_eq!(bests(&out)[&key(sfen)], Some(10), "{method:?}");
    }
}

/// 手数だけが違う局面を 1 つにまとめると、同じ手が何行もあることがある。足した値はその全部に入る。
#[test]
fn an_added_value_replaces_every_row_of_the_move() {
    let kings = P.strip_suffix('1').unwrap();
    let base = format!("sfen {kings}1\n5i4i none 100\nsfen {kings}3\n5i4i none 99\n");
    let added = layer(&[entry(P, &[row("5i4i", 10)])]);
    for method in [Method::Full, Method::Partial { limit: 9 }] {
        let out = run(base.as_bytes(), &added, 0, method).unwrap().1;
        assert_eq!(bests(&out).into_values().collect::<Vec<_>>(), [Some(10)], "{method:?}");
    }
}

/// 手の領域を並べ替え、間にごみを挟んだ `.ybb`。
fn shuffled_ybb(rng: &mut Rng, bytes: &[u8]) -> Vec<u8> {
    let n = u64::from_le_bytes(bytes[16..24].try_into().unwrap()) as usize;
    let rows_start = 32 + n * 44;
    let mut out = bytes[..rows_start].to_vec();
    let mut order: Vec<usize> = (0..n).collect();
    for i in (1..n).rev() {
        order.swap(i, rng.below(i + 1));
    }
    for i in order {
        out.extend(std::iter::repeat_n(0xff, rng.below(9)));
        let record = 32 + i * 44;
        let at = |a: usize, b: usize| &bytes[record + a..record + b];
        let offset = u64::from_le_bytes(at(32, 40).try_into().unwrap()) as usize;
        let count = usize::from(u16::from_le_bytes(at(42, 44).try_into().unwrap()));
        let to = (out.len() - rows_start) as u64;
        out.extend_from_slice(&bytes[rows_start + offset..][..count * 6]);
        out[record + 32..record + 40].copy_from_slice(&to.to_le_bytes());
    }
    out
}

#[test]
fn ybb_rows_may_be_out_of_order_with_gaps() {
    for (seed, draw) in [(0, 0), (1, -25), (2, 0)] {
        let mut rng = Rng(seed);
        let entries = kings(&mut rng, 8);
        let (base, added) = split(&mut rng, entries, YBB);
        let solved = run(&to_bytes(&base, YBB), &Layer::new(), draw, Method::Full).unwrap().1;
        let layer = layer_on(&solved, &added);
        let shuffled = shuffled_ybb(&mut rng, &solved);
        assert!(run(&shuffled, &Layer::new(), draw, PARTIAL).unwrap().1 == solved);
        let values = METHODS.map(|method| {
            let expected = run(&solved, &layer, draw, method).unwrap();
            assert!(run(&shuffled, &layer, draw, method).unwrap() == expected);
            assert_eq!(sampled(&expected.1, draw).ratio(), Some(1.0));
            bests(&expected.1)
        });
        assert_eq!(values[0], values[1]);
    }
}

#[test]
fn ybb_value_depth_and_row_limits() {
    let mut entries = chain(-32767, 32767, -32767);
    entries[0].rows.resize(65_535, row("none", 9));
    let base = to_bytes(&entries, YBB);
    let high = Row {
        depth: 70_000,
        ..row("5h4h", 40_000)
    };
    let mut added = vec![entry(V, &[high])];
    let full = layer(&[entry(P, &[row("5i4i", 1)])]);
    // 葉を −32768 まで下げると、その親の 32768 が i16 に入らない。
    let low = layer(&[entry(V, &[row("5h4h", -40_000)])]);
    for method in METHODS {
        assert!(run(&base, &Layer::new(), 0, method).unwrap().1 == base);
        let values = |added: &Layer| {
            let out = read(&run(&base, added, 0, method).unwrap().1);
            assert_eq!(out[&key(P)].rows.len(), 65_535);
            [P, U, V].map(|sfen| (out[&key(sfen)].rows[0].value, out[&key(sfen)].rows[0].depth))
        };
        assert_eq!(values(&layer(&added)), [(32767, 1), (-32767, 1), (32767, 65_535)]);
        assert_eq!(values(&low), [(-32767, 1), (32767, 1), (-32767, 1)]);
        assert!(matches!(run(&base, &full, 0, method), Err(Error::OutOfRange(_))));
    }
    added.push(entry(V, &[row("5h4i", i32::MIN)]));
    assert!(run(&base, &layer(&added), 0, PARTIAL).is_ok());
    // 伝播していない定跡の −32768 から来る 32768 を、丸めて書かない。
    let lowest = to_bytes(&[entry(V, &[row("5h4h", -32768)])], YBB);
    for method in METHODS {
        assert!(run(&lowest, &Layer::new(), 0, method).unwrap().1 == lowest);
    }
    let parent = layer(&[entry(U, &[row("5a5b", 0)])]);
    assert!(matches!(run(&lowest, &parent, 0, PARTIAL), Err(Error::OutOfRange(_))));
}

#[test]
fn extreme_values_are_errors_or_consistent() {
    for x in [i32::MIN, -32_769, -32_000, 32_000, 32_768, i32::MAX] {
        for draw in [-31_999, 0, 31_999] {
            let base = to_bytes(&chain(1, 2, x), DB);
            for added in [Layer::new(), layer(&[entry(P, &[row("5i4i", x)])])] {
                let full = run(&base, &added, draw, Method::Full);
                assert!(full.is_ok() || !(-32_000..=32_000).contains(&x), "{x} {draw}");
                if let Ok((_, out)) = full {
                    let values = bests(&out);
                    assert_eq!((values[&key(V)], values[&key(U)]), (Some(x), Some(-x)));
                    assert_eq!(bests(&run(&out, &added, draw, PARTIAL).unwrap().1), values);
                }
                // 伝播前の定跡なのでエラーでもよいが、止まってはいけない。
                let partial = run(&base, &added, draw, PARTIAL);
                assert!(partial.is_err() || partial.unwrap().0.positions == 3);
            }
        }
    }
    for draw in [-32_000, 32_000, i32::MIN, i32::MAX] {
        assert!(run(&to_bytes(&chain(1, 2, 3), DB), &Layer::new(), draw, Method::Full).is_err());
    }
}

struct FailingOut(usize);

impl Write for FailingOut {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.0 = self.0.checked_sub(1).ok_or_else(|| io::Error::other("書き込み"))?;
        Ok(buf.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

/// 読み書きの失敗と中止はエラーで返り、同じ [`BookFile`] で続けてやり直せる。
#[test]
fn failures_and_cancellation_are_errors_and_the_book_stays_usable() {
    let mut rng = Rng(3);
    for (format, method) in [DB, YBB].into_iter().flat_map(|f| METHODS.map(|m| (f, m))) {
        let entries = kings(&mut rng, 3);
        let (base, added) = split(&mut rng, entries, format);
        let solved = run(&to_bytes(&base, format), &Layer::new(), 0, Method::Full).unwrap().1;
        let layer = layer_on(&solved, &added);
        let expected = run(&solved, &layer, 0, method).unwrap().1;
        let open =
            || BookFile::open_with(Watched::new(solved.as_slice()), options(4096, 1024)).unwrap();
        let book = open();
        book.source().take();
        go(&book, &layer, 0, method, io::sink()).unwrap();
        let (reads, _) = book.source().take();
        assert!(reads > 10, "{reads}");
        for i in (0..reads).step_by(1 + reads as usize / 20) {
            let book = open();
            book.source().fail(i, u64::MAX);
            let failed = go(&book, &layer, 0, method, io::sink());
            assert!(matches!(failed, Err(Error::Io(_))), "{i} {failed:?}");
            let mut out = Vec::new();
            go(&book, &layer, 0, method, &mut out).unwrap();
            assert!(out == expected, "{i}");
        }

        let mut writes = 0;
        while let Err(error) = go(&book, &layer, 0, method, FailingOut(writes)) {
            assert!(matches!(error, Error::Io(_)));
            writes += 1 + writes / 5;
        }
        assert!(writes > 50, "{writes}");

        let mut stop = 0;
        loop {
            let mut left = stop;
            let mut observer = |_| {
                left -= 1;
                if left < 0 {
                    ControlFlow::Break(())
                } else {
                    ControlFlow::Continue(())
                }
            };
            match merge(&book, &layer, 0, method, io::sink(), &mut observer) {
                Err(Error::Cancelled) => stop += 1 + stop / 5,
                Ok(Outcome::Done(_)) => break,
                other => panic!("{other:?}"),
            }
        }
        assert!(stop > 10, "{stop}");
    }
}

/// 切れたファイルと、1 byte を書き換えたファイル。
#[test]
fn damaged_books_never_panic() {
    let mut rng = Rng(8);
    for format in [DB, YBB] {
        let entries = kings(&mut rng, 2);
        let (base, added) = split(&mut rng, entries, format);
        let solved = run(&to_bytes(&base, format), &Layer::new(), 0, Method::Full).unwrap().1;
        let layer = layer_on(&solved, &added);
        let mut accepted = 0;
        for i in 0..100 {
            let mut bytes = solved.clone();
            let at = rng.below(solved.len());
            if i % 4 == 0 {
                bytes.truncate(at);
            } else {
                bytes[at] = rng.below(256) as u8;
            }
            let ok = METHODS.map(|method| run(&bytes, &layer, 0, method).is_ok());
            accepted += usize::from(ok[0]);
        }
        assert!((5..95).contains(&accepted), "{format:?} {accepted}");
    }
    // 先手玉の升を盤の外にした最後の局面。並びは崩れず、解き直す範囲にも入らない。
    let mut bytes = to_bytes(&chain(100, -100, 100), YBB);
    bytes[32 + 2 * 44] |= 0xfe;
    for method in METHODS {
        assert!(run(&bytes, &Layer::new(), 0, method).is_err(), "{method:?}");
    }
}

#[test]
fn partial_refuses_a_book_whose_values_are_not_propagated() {
    // U の値は、V の値 100 の符号違い -100 になっているはずの所が -50 のまま。
    let base = to_bytes(&chain(50, -50, 100), DB);
    let sample = sampled(&base, 0);
    assert_eq!((sample.inside, sample.matched), (2, 1));
    let added = layer(&[entry(V, &[row("5h4h", 200)])]);
    assert!(matches!(run(&base, &added, 0, PARTIAL), Err(Error::NotPropagated(_))));
    let full = bests(&run(&base, &added, 0, Method::Full).unwrap().1);
    assert_eq!([P, U, V].map(|sfen| full[&key(sfen)]), [Some(200), Some(-200), Some(200)]);

    // 値の無いまま残る手も、0 が行き先に合わなければ、0 と決まったことにしない。
    let base = format!("sfen {P}\n5i5h\n5i4i none 60\nsfen {U}\n5a6a none -50\n");
    let base = sort_db(base.as_bytes()).unwrap();
    let added = layer(&[entry(P, &[row("5i4h", 10)])]);
    assert!(matches!(run(&base, &added, 0, PARTIAL), Err(Error::NotPropagated(_))));
}

/// 足した手の行き先が、同じ回に解き直しても値の変わらない局面でも、その値が足した手に入る。
#[test]
fn an_added_move_takes_the_value_of_a_solved_position_that_does_not_change() {
    let (x, y) = (key(P).flipped().unwrap().sfen().unwrap(), "3k5/9/9/9/9/9/9/9/4K4 b - 1");
    let base = [entry(&x, &[row("5a4a", 10)]), entry(y, &[row("5i4i", 30)])];
    let added = layer(&[entry(&x, &[row("5a6a", 20)]), entry(y, &[row("5i6i", 30)])]);
    let base = to_bytes(&base, DB);
    let expected = BTreeMap::from([(key(&x), vec![10, -30]), (key(y), vec![30, 29])]);
    for method in METHODS {
        let out = read(&run(&base, &added, 0, method).unwrap().1);
        let values = |entry: Entry| entry.rows.iter().map(|row| row.value).collect::<Vec<_>>();
        let out: BTreeMap<_, _> =
            out.into_iter().map(|(key, entry)| (key, values(entry))).collect();
        assert_eq!(out, expected, "{method:?}");
    }
    let Outcome::Done(found) = previewed(&base, &added, 0, usize::MAX) else {
        panic!("上限超過");
    };
    assert_eq!(previewed_values(found), expected);
}

/// 反転した局面も別に載っていれば、手はそのままの向きの局面へ進む。
#[test]
fn both_orientations_of_a_position_are_separate() {
    let turned = key(V).flipped().unwrap().sfen().unwrap();
    let mut entries = chain(100, -100, 100);
    entries.push(entry(&turned, &[row("5b6b", 30)]));
    let one = entry(&turned, &[row("5b4a", 500)]);
    // `one` の手を反転した手。
    let other = entry(V, &[row("5h6i", 200)]);
    for (added, v, u) in [
        (vec![one.clone()], 100, -100),
        (vec![one, other], 200, -200),
    ] {
        for (format, draw) in [(DB, 0), (YBB, 0), (DB, 25), (YBB, 25)] {
            let bytes = to_bytes(&entries, format);
            let solved = run(&bytes, &Layer::new(), draw, Method::Full).unwrap().1;
            let layer = layer_on(&solved, &added);
            for method in METHODS {
                let values = bests(&run(&solved, &layer, draw, method).unwrap().1);
                let expected = [(P, v), (U, u), (V, v), (turned.as_str(), 500)];
                assert_eq!(values, expected.map(|(sfen, x)| (key(sfen), Some(x))).into());
            }
        }
    }
}

/// 元の定跡が両方の向きで載せている局面では、互いに反転した手の値も、向きごとに替わる。
#[test]
fn values_changed_on_both_sides_of_a_position_stay_apart() {
    let turned = key(HIRATE).flipped().unwrap();
    let changed = |value, other| {
        [
            entry(HIRATE, &[row("7g7f", value)]),
            common::entry(turned, vec![row("3c3d", other)]),
        ]
    };
    for format in [DB, YBB] {
        let base = to_bytes(&changed(30, 10), format);
        for added in [
            changed(80, 110).to_vec(),
            changed(80, 110).into_iter().rev().collect(),
        ] {
            let layer = layer_on(&base, &added);
            let expected = BTreeMap::from([(key(HIRATE), Some(80)), (turned, Some(110))]);
            for method in METHODS {
                assert_eq!(bests(&run(&base, &layer, 0, method).unwrap().1), expected);
            }
            let Outcome::Done(found) = previewed(&base, &layer, 0, usize::MAX) else {
                panic!("上限超過");
            };
            let expected = [(key(HIRATE), vec![80]), (turned, vec![110])].into();
            assert_eq!(previewed_values(found), expected);
            // 片方の向きしか無い定跡に重ねても、もう片方の手を黙って落とさない。
            let one_way = to_bytes(&changed(30, 10)[..1], format);
            let failed = run(&one_way, &layer, 0, Method::Full);
            assert!(matches!(failed, Err(Error::Format(_))));
        }
    }
}

/// P から双方の玉が 1 手ずつ動いて戻る 4 局面。`side` は、循環を抜ける手の値。
fn cycle(side: [i32; 4]) -> Vec<Entry> {
    let mut board = key(P).board().unwrap();
    let moves = [
        ("5i4i", "5i6i"),
        ("5a4a", "5a6a"),
        ("4i5i", "4i3i"),
        ("4a5a", "4a3a"),
    ];
    let entries = moves.iter().zip(side).map(|(&(back, exit), value)| {
        let key = board.key().unwrap();
        board = board.play(BookMove::from_usi(back)).unwrap();
        common::entry(key, vec![row(back, 0), row(exit, value)])
    });
    entries.collect()
}

#[test]
fn repetition_has_the_draw_value() {
    for draw in [0, 30, -30] {
        let base = to_bytes(&cycle([-100; 4]), DB);
        let solved = run(&base, &Layer::new(), draw, Method::Full).unwrap().1;
        for (key, value) in bests(&solved) {
            let expected = if key.turn() == Color::Black {
                draw
            } else {
                -draw
            };
            assert_eq!(value, Some(expected), "{draw}");
        }
    }
    // 抜ける手の 1 つを 0 に下げると、1 位の並びだけが変わって循環が閉じる。
    let entries = cycle([-10, 20, -100, -100]);
    let added = layer(&[entry(&entries[1].key.sfen().unwrap(), &[row("5a6a", 0)])]);
    let base = run(&to_bytes(&entries, DB), &Layer::new(), 0, Method::Full).unwrap().1;
    assert_eq!(bests(&base)[&key(P)], Some(-10));
    for method in [Method::Full, Method::Partial { limit: 16 }] {
        assert_eq!(bests(&run(&base, &added, 0, method).unwrap().1)[&key(P)], Some(0));
    }
}

/// 足した子の値が親へ伝わり、書いた定跡は全体を読み込む実装でも同じに読める。反転した子へは、
/// 千日手の値が 0 のときだけ進む。
#[test]
fn value_of_an_added_child_reaches_the_parent_in_every_format() {
    let child = "4k4/9/9/9/9/9/9/9/5K3 w - 2";
    let crlf = Format::Db(DbStyle {
        crlf: true,
        count: true,
    });
    for (flipped, draw, expected) in [
        (false, 0, -42),
        (false, 17, -42),
        (true, 0, -42),
        (true, 17, 7),
        (true, -13, 7),
    ] {
        let mut child = entry(child, &[row("5a4a", 42)]);
        if flipped {
            child = child.flipped().unwrap();
        }
        let added = layer(std::slice::from_ref(&child));
        for format in [crlf, Format::Ybb { depth: false }, YBB] {
            let base = to_bytes(&[entry(P, &[row("5i4i", 7)])], format);
            for method in METHODS {
                let (summary, out) = run(&base, &added, draw, method).unwrap();
                assert_eq!(summary.changed_values, u64::from(expected != 7));
                assert_eq!((summary.added_positions, summary.added_rows), (1, 1));
                let book = BookFile::open(&out).unwrap();
                let whole = Book::from_bytes(&out, true).unwrap();
                for (key, value) in [(key(P), expected), (child.key, 42)] {
                    assert_eq!(book.find(&key).unwrap().unwrap().rows[0].value, value);
                    let moves = whole.entry_moves(&format!("{} 1", key.sfen().unwrap())).unwrap();
                    assert_eq!(moves[0].value, value);
                }
            }
        }
    }
}

/// 1 位に並ぶ手は、先頭のほかを 1 下げる。一番低い値は下げない。
#[test]
fn only_the_first_of_the_best_moves_keeps_its_value() {
    for (value, lowered) in [(10, 9), (-32_000, -32_000)] {
        let rows = [row("5i4i", value), row("5i6i", value)];
        let book = |rows| to_bytes(&[entry(P, rows)], DB);
        let (whole, first) = (book(&rows), book(&rows[..1]));
        let (none, second) = (Layer::new(), layer(&[entry(P, &rows[1..])]));
        for (base, added, method) in [
            (&whole, &none, Method::Full),
            (&first, &second, Method::Full),
            (&first, &second, PARTIAL),
        ] {
            let out = read(&run(base, added, 0, method).unwrap().1);
            let values = out[&key(P)].rows.iter().map(|row| row.value);
            assert_eq!(values.collect::<Vec<_>>(), [value, lowered], "{method:?}");
        }
    }
}

#[test]
fn position_without_a_usable_move_has_the_draw_value() {
    let child = "4k4/9/9/9/9/9/9/9/5K3 w - 2";
    let rows = [row("none", 900), row("1a1b", 999)];
    let base = to_bytes(&[entry(P, &[row("5i4i", 7)])], DB);
    for method in METHODS {
        let out = read(&run(&base, &layer(&[entry(child, &rows)]), -70, method).unwrap().1);
        assert_eq!(out[&key(P)].rows[0].value, -70);
        assert_eq!(out[&key(child)].rows, rows);
    }
}

/// 解き直すのは、1 位に関わる所だけ。1 位に並ぶ手を足したときは、値が変わらなくても循環が閉じ得るので
/// 同じ値でつながる祖先を解き直す。
#[test]
fn partial_solves_only_what_the_added_moves_can_change() {
    let solved = |base: Vec<Entry>, added: Entry, solved: usize| {
        let base = to_bytes(&base, DB);
        let added = layer(&[added]);
        let Outcome::Done(found) = previewed(&base, &added, 0, solved.max(1)) else {
            panic!("上限超過");
        };
        assert_eq!(found.solved, solved);
        let limit = solved.max(1) - 1;
        assert_eq!(previewed(&base, &added, 0, limit), Outcome::TooWide);
        let book = BookFile::open(&base).unwrap();
        let mut out = Vec::new();
        let method = Method::Partial { limit };
        let outcome = merge(&book, &added, 0, method, &mut out, &mut go_on).unwrap();
        assert!(outcome == Outcome::TooWide && out.is_empty());
        let changes: Vec<_> = found
            .changes
            .iter()
            .map(|change| (change.key, change.before, change.after))
            .collect();
        (changes, previewed_values(found))
    };
    let base = || chain(100, -100, 100);

    let (changes, values) = solved(base(), entry(V, &[row("5h4i", -900)]), 0);
    assert_eq!((changes, values), (vec![], [(key(V), vec![100, -900])].into()));

    let (changes, values) = solved(base(), entry(V, &[row("5h4i", 100)]), 3);
    assert_eq!((changes, values), (vec![], [(key(V), vec![100, 99])].into()));

    let (changes, values) = solved(base(), entry(V, &[row("5h4i", 120)]), 3);
    let change = |sfen: &str, before, after| (key(sfen), Some(before), after);
    let expected = [
        change(V, 100, 120),
        change(U, -100, -120),
        change(P, 100, 120),
    ];
    assert_eq!(changes, expected);
    assert_eq!(values.into_values().collect::<Vec<_>>().concat().len(), 4);

    // 親の 1 位が別の手なら、親は解かずに行の値だけが替わる。
    let mut base = chain(100, -100, 100);
    base[1].rows.push(row("5a4a", 30));
    base[0].rows[0].value = -30;
    let (changes, values) = solved(base, entry(V, &[row("5h4h", 90)]), 1);
    assert_eq!(changes, [change(V, 100, 90)]);
    assert_eq!(values, [(key(U), vec![-90, 30]), (key(V), vec![90])].into());
}

/// 伝え直した値を重ねると、局面・親・切り出しのどれを引いても、書き出した定跡を引いたのと同じになる。
#[test]
fn overlay_with_previewed_values_reads_like_the_written_book() {
    for (seed, format, draw) in [(3, DB, 0), (4, YBB, 0), (5, DB, 25), (6, YBB, -25)] {
        let mut rng = Rng(seed);
        let mut entries = kings(&mut rng, 8);
        for entry in entries.iter_mut().step_by(6) {
            entry.rows.push(row("5e5d", 900));
        }
        let (base, mut added) = split(&mut rng, entries, format);
        for entry in base.iter().step_by(5) {
            added.push(common::entry(entry.key, vec![row("5e5d", 1)]));
        }
        let base = run(&to_bytes(&base, format), &Layer::new(), draw, Method::Full).unwrap().1;
        let layer = layer_on(&base, &added);
        let written = read(&run(&base, &layer, draw, PARTIAL).unwrap().1);
        let Outcome::Done(found) = previewed(&base, &layer, draw, usize::MAX) else {
            panic!("上限超過");
        };
        assert!(found.changes.iter().any(|change| change.before.is_some()));
        let book = BookFile::open(&base).unwrap();
        let overlay = Overlay::new(&book, &layer, draw).with_values(&found.values);
        let check = |entry: Entry, flipped: bool| {
            let entry = if flipped {
                entry.flipped().unwrap()
            } else {
                entry
            };
            let moves =
                |rows: &[Row]| rows.iter().map(|r| (r.mv, r.value, r.depth)).collect::<Vec<_>>();
            assert_eq!(moves(&entry.rows), moves(&written[&entry.key].rows));
        };
        let mut both_ways = 0;
        for (i, key) in written.keys().enumerate() {
            let found = overlay.find_either(key).unwrap().unwrap();
            assert!(!found.flipped && found.entry.key == *key);
            check(found.entry, false);
            let turned = key.flipped().unwrap();
            if written.contains_key(&turned) {
                both_ways += 1;
                let nearest = Conditions {
                    max_plies: Some(0),
                    ..Conditions::default()
                };
                let mut cutter = Cutter::new(&overlay, &[*key], nearest).unwrap();
                cutter.run(&mut go_on).unwrap();
                let mut cut = cutter.finish().entries;
                assert!(cut.len() == 1 && cut[0].key == *key);
                check(cut.remove(0), false);
            } else {
                let found = overlay.find_either(&turned).unwrap().unwrap();
                assert!(found.flipped);
                check(found.entry, true);
            }
            assert!(overlay.contains_either(key).unwrap());
            let board = key.board().unwrap();
            for row in &written[key].rows {
                let is_inside = board.play(row.mv).is_some_and(|child| {
                    let has = |board: Board| written.contains_key(&board.key().unwrap());
                    has(child) || draw == 0 && has(child.flipped())
                });
                assert_eq!(overlay.is_inside(&board, row.mv).unwrap(), is_inside);
            }
            if i % 4 == 0 {
                for parent in parents(&overlay, key).unwrap() {
                    check(parent.entry, parent.flipped);
                }
            }
        }
        assert!(both_ways > 20, "{both_ways}");
        let starts: Vec<Key> = written.keys().copied().collect();
        let mut cutter = Cutter::new(&overlay, &starts, Conditions::default()).unwrap();
        cutter.run(&mut go_on).unwrap();
        let cut = cutter.finish();
        assert_eq!(cut.entries.len(), written.len() - both_ways / 2);
        cut.entries.into_iter().for_each(|entry| check(entry, false));
    }
}

fn edit_book(
    base: &[u8],
    state: Option<&Vec<u8>>,
    add: &Layer,
    draw: i32,
    method: Method,
) -> Result<(Vec<u8>, Vec<u8>)> {
    let book = BookFile::open(base)?;
    let session = match state {
        Some(s) => MergeSession::resume(&book, s, &mut go_on)?,
        None => MergeSession::new(&book),
    };
    let mut result = (Vec::new(), Vec::new());
    let outcome = session.merge(add, draw, method, (&mut result.0, &mut result.1), &mut go_on)?;
    assert!(matches!(outcome, Outcome::Done(_)));
    Ok(result)
}

#[test]
fn repeated_ties_keep_leaf_value_and_previous_winner() {
    for format in [DB, YBB, Format::Ybb { depth: false }] {
        // 先頭の葉より後ろの内部辺が優先。子を少しずつ改善しても葉の元値は残る。
        let base = to_bytes(
            &[
                entry(P, &[row("5i4i", 10), row("5i5h", 20)]),
                entry(U, &[row("5a5b", -10)]),
            ],
            format,
        );
        let (first, state) = edit_book(&base, None, &Layer::new(), 0, Method::Full).unwrap();
        let winner = top(&read(&first)[&key(P)]).unwrap();
        assert_eq!(winner, (10, BookMove::from_usi("5i5h")));
        assert_eq!(read(&first)[&key(P)].rows[0].value, 9);
        for method in METHODS {
            let mut pair = (first.clone(), state.clone());
            for x in -9..=-5 {
                let add = layer(&[entry(U, &[row("5a5b", x)])]);
                pair = edit_book(&pair.0, Some(&pair.1), &add, 0, method).unwrap();
                assert_eq!(bests(&pair.0), bests(&run(&base, &add, 0, Method::Full).unwrap().1));
                assert_eq!(read(&pair.0)[&key(P)].rows[0].value, 10);
                assert_eq!(edit_book(&pair.0, Some(&pair.1), &add, 0, method).unwrap(), pair);
            }
        }
    }
}

#[test]
fn session_requires_matching_book_and_draw() {
    let base = to_bytes(&cycle([-100; 4]), DB);
    let none = Layer::new();
    let (book, state) = edit_book(&base, None, &none, 17, Method::Full).unwrap();
    for bad in [None, Some(&state)] {
        assert!(matches!(
            edit_book(&book, bad, &none, -7, PARTIAL),
            Err(Error::NotPropagated(_))
        ));
    }
    let solved = edit_book(&book, Some(&state), &none, -7, Method::Full).unwrap();
    assert_eq!(bests(&solved.0)[&key(P)], Some(-7));
    assert!(edit_book(&solved.0, Some(&state), &none, 17, PARTIAL).is_err());
    for at in [0, state.len() - 36, state.len() - 1] {
        let mut corrupt = state.clone();
        corrupt[at] ^= 1;
        assert!(edit_book(&book, Some(&corrupt), &none, 17, PARTIAL).is_err());
    }
    let opened = BookFile::open(&book).unwrap();
    let session = MergeSession::resume(&opened, &state, &mut go_on).unwrap();
    assert!(session.preview(&none, -7, 8, &mut go_on).is_err());
}

#[test]
fn changing_draw_restores_edited_value_of_flipped_edge() {
    let base = to_bytes(&[entry(P, &[row("5i5h", 10)])], DB);
    let a = entry(P, &[row("5i5h", 42)]);
    let b = entry(U, &[row("5a5b", 19)]).flipped().unwrap();
    for edits in [
        vec![layer(&[a.clone(), b.clone()])],
        vec![
            layer(std::slice::from_ref(&a)),
            layer(std::slice::from_ref(&b)),
        ],
        vec![layer(&[b]), layer(&[a])],
    ] {
        let mut pair = edit_book(&base, None, &Layer::new(), 0, Method::Full).unwrap();
        for add in edits {
            pair = edit_book(&pair.0, Some(&pair.1), &add, 0, PARTIAL).unwrap();
        }
        assert_eq!(bests(&pair.0)[&key(P)], Some(-19));
        let changed = edit_book(&pair.0, Some(&pair.1), &Layer::new(), 1, Method::Full).unwrap();
        assert_eq!(bests(&changed.0)[&key(P)], Some(42));
    }
}

#[test]
fn session_preserves_missing_scores_when_ties_are_written_as_numbers() {
    let input = format!("sfen {P}\n5i4i none 0 1 1\n5i6i none none 1 1\n");
    let none = Layer::new();
    let mut pair = edit_book(input.as_bytes(), None, &none, 0, Method::Full).unwrap();
    assert_eq!(read(&pair.0)[&key(P)].rows[1].value, -1);
    for method in [Method::Full, PARTIAL, Method::Full] {
        let book = BookFile::open(&pair.0).unwrap();
        let session = MergeSession::resume(&book, &pair.1, &mut go_on).unwrap();
        let edit = layer(&[entry(P, &[row("5i4i", -2)])]);
        let mut next = (Vec::new(), Vec::new());
        let Outcome::Done(summary) =
            session.merge(&edit, 0, method, (&mut next.0, &mut next.1), &mut go_on).unwrap()
        else {
            panic!("上限超過")
        };
        assert_eq!(summary.unscored, 1);
        assert_eq!(bests(&next.0)[&key(P)], Some(0));
        pair = next;
    }
}
