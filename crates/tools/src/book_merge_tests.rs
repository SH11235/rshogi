use crate::book_backprop::{BackpropOptions, DrawValues, MergeMode, backprop_file_with};
use rand::{
    Rng, SeedableRng,
    seq::{IndexedRandom, SliceRandom},
};
use rand_chacha::ChaCha8Rng;
use rshogi_book_file::{
    book::{BookFile, DbStyle, Entry, Format, Row},
    key::{Board, BookMove, Key, MoveParts},
    layer::Layer,
    merge::{Method, Outcome, merge, preview},
    write::write_entries,
};
use rshogi_core::{
    movegen::{MoveList, generate_legal_all},
    position::Position,
    types::{Color, Move, Piece, PieceType},
};
use std::{
    collections::{BTreeMap, BTreeSet},
    ops::{ControlFlow, Range},
};

const DB: Format = Format::Db(DbStyle {
    crlf: false,
    count: true,
});
const YBB: Format = Format::Ybb { depth: true };

/// 玉と飛び駒を狭い範囲で動かし、王手と受けが行き来する定跡。
struct CheckingBook {
    base: Vec<Entry>,
    /// 順に足していく分。
    added: Vec<Vec<Entry>>,
    draw: i32,
}

/// 1 手と、進めた局面の両方の向きの鍵。
struct Step {
    mv: BookMove,
    child: Key,
    flipped: Key,
    check: bool,
}

fn step(position: &mut Position, mv: Move) -> Step {
    let check = position.gives_check(mv);
    position.do_move(mv, check);
    let child = Key::of(position).unwrap();
    let step = Step {
        mv: BookMove::from_move(mv),
        child,
        flipped: child.flipped().unwrap(),
        check,
    };
    position.undo_move(mv);
    step
}

/// 動ける升を絞った駒だけで届く局面と、その合法手。反転した局面は片方だけ載せる。
fn arena(rng: &mut ChaCha8Rng, symmetric: bool) -> Vec<(Key, Vec<Step>)> {
    const SLIDERS: [PieceType; 9] = [
        PieceType::Rook,
        PieceType::Rook,
        PieceType::Dragon,
        PieceType::Dragon,
        PieceType::Lance,
        PieceType::Bishop,
        PieceType::Horse,
        PieceType::Gold,
        PieceType::Silver,
    ];
    // 玉の動く 2 筋 3 段の左上。
    let corner = [0, 1].map(|_| (rng.random_range(2..=5), rng.random_range(2..=4)));
    // [先後][玉以外・玉] の動ける升。
    let mut area = [0, 1].map(|color| {
        let near = |(f, r): (usize, usize), sq: usize| {
            (f..f + 2).contains(&(sq / 9)) && (r..r + 3).contains(&(sq % 9))
        };
        let target = corner[1 - color];
        // 玉以外は、相手の玉へ縦か横に利く升を通る。
        let lines = |sq: &usize| {
            (target.0..target.0 + 2).contains(&(sq / 9))
                || (target.1..target.1 + 3).contains(&(sq % 9))
        };
        let mut squares = [
            (0..81).filter(lines).collect::<Vec<_>>(),
            (0..81).filter(|&sq| near(corner[color], sq)).collect(),
        ];
        for (squares, size) in squares.iter_mut().zip([5..=20, 3..=6]) {
            squares.shuffle(rng);
            squares.truncate(rng.random_range(size));
        }
        squares
    });
    let mut pieces = [1..=2, 0..=2].map(|count| -> Vec<_> {
        (0..rng.random_range(count)).map(|_| *SLIDERS.choose(rng).unwrap()).collect()
    });
    if symmetric {
        area[1] = area[0].clone().map(|v| v.iter().map(|&sq| 80 - sq).collect());
        pieces[1] = pieces[0].clone();
    }
    if !symmetric && rng.random_bool(0.5) {
        pieces.swap(0, 1);
    }
    let hand = rng.random_bool(0.3).then(|| {
        *[
            PieceType::Gold,
            PieceType::Rook,
            PieceType::Lance,
            PieceType::Pawn,
        ]
        .choose(rng)
        .unwrap()
    });
    let limit = rng.random_range(200..=1200);
    let mut ids = BTreeSet::new();
    let mut open = Vec::new();
    for _ in 0..300 {
        let mut board = Board::empty([Color::Black, Color::White][rng.random_range(0..2)]);
        let mut placed = true;
        for color in [Color::Black, Color::White] {
            let c = color as usize;
            for (class, piece) in std::iter::once((1, PieceType::King))
                .chain(pieces[c].iter().map(|&piece| (0, piece)))
            {
                let sq = *area[c][class].choose(rng).unwrap();
                // 行き所の無い香がある定跡は、部分伝播では扱わない。
                let stuck = piece == PieceType::Lance && sq % 9 == [0, 8][c];
                placed &= board.squares[sq].is_none() && !stuck;
                board.squares[sq] = Piece::new(color, piece);
            }
        }
        if let Some(piece) = hand {
            let owner = rng.random_range(0..2);
            board.hands[owner] = board.hands[owner].add(piece);
        }
        let mut before = board;
        before.turn = !board.turn;
        if placed && open.len() < 12 && before.position().is_ok_and(|p| !p.in_check()) {
            let key = board.key().unwrap();
            if !ids.contains(&key.flipped().unwrap()) && ids.insert(key) {
                open.push(key);
            }
        }
    }
    let mut nodes = Vec::new();
    while !open.is_empty() {
        let key = open.swap_remove(rng.random_range(0..open.len()));
        let mut position = key.board().unwrap().position().unwrap();
        let mut legal = MoveList::new();
        generate_legal_all(&position, &mut legal);
        let area = &area[key.turn() as usize];
        let mut moves = Vec::new();
        for &mv in legal.iter() {
            let king =
                !mv.is_drop() && position.piece_on(mv.from()).piece_type() == PieceType::King;
            let next = step(&mut position, mv);
            if area[usize::from(king)].contains(&mv.to().index())
                && ids.len() < limit
                && !ids.contains(&next.flipped)
                && ids.insert(next.child)
            {
                open.push(next.child);
            }
            moves.push(next);
        }
        nodes.push((key, moves));
    }
    nodes.sort_unstable_by_key(|node| node.0);
    nodes
}

/// 載せる局面と手と、王手しかほとんど持たない側 (無ければ 2) を選ぶ。
fn choose_moves(rng: &mut ChaCha8Rng) -> (Vec<(Key, Vec<Step>)>, usize) {
    let symmetric = rng.random_bool(0.4);
    let mut nodes = arena(rng, symmetric);
    // 先後ごとの、定跡の中への王手・中への王手でない手・外への手を載せる割合。王手の多い側は、王手しかほとんど持たない。
    let mut checks = [0; 2];
    for (key, moves) in &nodes {
        checks[key.turn() as usize] += moves.iter().filter(|m| m.check).count();
    }
    let checker = if rng.random_bool(0.2) {
        2
    } else {
        usize::from(checks[0] < checks[1])
    };
    let keeps = [0, 1].map(|color| {
        if color == checker {
            let [quiet, leaf] = [0; 2].map(|_| *[0.0, 0.0, 0.01, 0.05].choose(rng).unwrap());
            (rng.random_range(0.8..=1.0), quiet, leaf)
        } else {
            let leaf = *[0.0, 0.03, 0.2, 0.7, 1.5].choose(rng).unwrap();
            (rng.random_range(0.6..=1.0), rng.random_range(0.2..=1.0), leaf)
        }
    });
    let mut keys: BTreeSet<Key> = nodes.iter().map(|node| node.0).collect();
    for (key, moves) in &mut nodes {
        let (checks, quiet, leaves) = keeps[key.turn() as usize];
        let inside = |m: &Step| keys.contains(&m.child) || keys.contains(&m.flipped);
        let outside = moves.iter().filter(|m| !inside(m)).count();
        moves.retain(|m| {
            rng.random_bool(if !inside(m) {
                (leaves / outside as f64).min(1.0)
            } else if m.check {
                checks
            } else {
                quiet
            })
        });
    }
    // 手の無くなった局面へ進む手を除き、王手と受けがどこまでも続く局面を残す。
    loop {
        let blank: BTreeSet<Key> =
            nodes.iter().filter(|(_, moves)| moves.is_empty()).map(|node| node.0).collect();
        if blank.is_empty() {
            break;
        }
        keys.retain(|key| !blank.contains(key));
        nodes.retain(|node| keys.contains(&node.0));
        for (_, moves) in &mut nodes {
            moves.retain(|m| !blank.contains(&m.child) && !blank.contains(&m.flipped));
        }
    }
    (nodes, checker)
}

fn checking_book(seed: u64) -> CheckingBook {
    let mut rng = ChaCha8Rng::seed_from_u64(seed);
    let draw = *[0, 0, 0, 0, 0, 17, -13, 10, -10, 1, 29999, -30000, 31999]
        .choose(&mut rng)
        .unwrap();
    let (nodes, checker) = loop {
        let (nodes, checker) = choose_moves(&mut rng);
        if nodes.len() >= 100 {
            break (nodes, checker);
        }
    };
    let kind = rng.random_range(0..6);
    let value = |rng: &mut ChaCha8Rng| match kind {
        0 => rng.random_range(-4..=4) * 10,
        1 => rng.random_range(-3..=3),
        2 => rng.random_range(-3000..=3000),
        3 => *[
            -32000, -31999, -31998, 31998, 31999, 32000, 0, 1, -1, draw, -draw, 50, -50,
        ]
        .choose(rng)
        .unwrap(),
        4 => *[-32500, -32001, -32000, 32000, 32001, 32500, 0, 700].choose(rng).unwrap(),
        _ => draw * [-1, 1][rng.random_range(0..2)] + rng.random_range(-2..=2),
    };
    let flip = if draw == 0 {
        0.3
    } else {
        *[0.0, 0.05].choose(&mut rng).unwrap()
    };
    let [late_node, late_row, changed] =
        [0; 3].map(|_| *[0.0, 0.002, 0.01, 0.05].choose(&mut rng).unwrap());
    let mut base = Vec::new();
    let mut added = vec![Vec::new(); 3];
    let empty = rng.random_range(0.0..=0.02);
    for (key, moves) in nodes {
        // 王手しかほとんど持たない側の、王手をやめる手は、後から足すことが多い。
        let exits: BTreeSet<BookMove> = moves
            .iter()
            .filter(|m| !m.check && key.turn() as usize == checker)
            .map(|m| m.mv)
            .collect();
        let mut rows: Vec<_> = moves
            .iter()
            .map(|m| Row {
                mv: m.mv,
                value: value(&mut rng),
                scored: true,
                depth: rng.random_range(0..40),
                count: 1,
            })
            .collect();
        rows.shuffle(&mut rng);
        if rng.random_bool(empty) {
            rows.clear();
        }
        let mut entry = Entry {
            key,
            ply: rng.random_range(1..90),
            rows,
        };
        if rng.random_bool(flip) {
            entry = entry.flipped().unwrap();
        }
        let mut add = |rng: &mut ChaCha8Rng, to: Range<usize>, rows: Vec<Row>| {
            let mut e = Entry {
                key: entry.key,
                ply: entry.ply,
                rows,
            };
            if rng.random_bool(flip) {
                e = e.flipped().unwrap();
            }
            added[rng.random_range(to)].push(e);
        };
        // 0 は元の定跡、i は i 番目に足す分。
        let home = if rng.random_bool(late_node) {
            rng.random_range(1..=3)
        } else {
            0
        };
        let mut kept = Vec::new();
        for row in std::mem::take(&mut entry.rows) {
            let exit = exits.contains(&row.mv) || exits.contains(&row.mv.flipped());
            if home < 3 && rng.random_bool(if exit { 0.3 } else { late_row }) {
                add(&mut rng, home..3, vec![row]);
            } else {
                kept.push(row);
            }
            if home < 3 && rng.random_bool(changed) {
                let row = Row {
                    value: value(&mut rng),
                    depth: 77,
                    ..row
                };
                add(&mut rng, home..3, vec![row]);
            }
        }
        if rng.random_bool(0.02) {
            let blank = MoveParts::Walk {
                from: 0,
                to: 80,
                promote: false,
            };
            let mv = *[BookMove::NONE, BookMove::from_parts(blank)].choose(&mut rng).unwrap();
            let row = Row {
                mv,
                value: 9999,
                scored: true,
                depth: 1,
                count: 1,
            };
            kept.insert(rng.random_range(0..=kept.len()), row);
        }
        if home == 0 {
            entry.rows = kept;
            base.push(entry);
        } else {
            add(&mut rng, home - 1..home, kept);
        }
    }
    add_turned(&mut ChaCha8Rng::seed_from_u64(!seed), &mut base, &mut added);
    CheckingBook { base, added, draw }
}

/// 元の定跡の一部の局面を、手と値の違う反転した向きでも載せる。その一部には、両方の向きに別の値で手を足す。
fn add_turned(rng: &mut ChaCha8Rng, base: &mut Vec<Entry>, added: &mut [Vec<Entry>]) {
    let share = *[0.0, 0.1, 0.5].choose(rng).unwrap();
    for i in 0..base.len() {
        if base[i].rows.is_empty() || !rng.random_bool(share) {
            continue;
        }
        let mut turned = base[i].clone().flipped().unwrap();
        turned.rows.shuffle(rng);
        for row in &mut turned.rows {
            row.value += rng.random_range(-3..=3);
        }
        for added in &mut *added {
            if !rng.random_bool(0.1) {
                continue;
            }
            for side in [&base[i], &turned] {
                let position = side.key.board().unwrap().position().unwrap();
                let legal: Vec<_> =
                    side.rows.iter().filter(|r| r.mv.legal(&position).is_some()).collect();
                if let Some(&&row) = legal.choose(rng) {
                    let value = row.value + rng.random_range(-30..=30);
                    added.push(Entry {
                        rows: vec![Row { value, ..row }],
                        ..*side
                    });
                }
            }
        }
        turned.rows.truncate(rng.random_range(1..=turned.rows.len()));
        base.push(turned);
    }
}

/// 双方が王手をかけ続ける循環を理由にした失敗は `None`。
fn propagate(bytes: &[u8], add: &Layer, draw: i32, method: Method, index: bool) -> Option<Vec<u8>> {
    let mut book = BookFile::open(bytes).unwrap();
    let mut observer = |_| ControlFlow::Continue(());
    if index {
        book.build_index(&mut observer).unwrap();
    }
    let mut result = Vec::new();
    match merge(&book, add, draw, method, &mut result, &mut observer) {
        Ok(Outcome::Done(_)) => Some(result),
        Ok(Outcome::TooWide) => panic!("上限超過"),
        Err(rshogi_book_file::error::Error::MutualCheck { keys, .. }) => {
            assert!(!keys.is_empty());
            None
        }
        Err(e) => panic!("{method:?}: {e}"),
    }
}

/// 強連結成分の番号。
fn components(next: &[Vec<usize>]) -> Vec<usize> {
    let mut previous = vec![Vec::new(); next.len()];
    let mut order = Vec::new();
    let mut seen = vec![false; next.len()];
    for (v, targets) in next.iter().enumerate() {
        for &w in targets {
            previous[w].push(v);
        }
        let mut stack = vec![(v, 0)];
        if std::mem::replace(&mut seen[v], true) {
            continue;
        }
        while let Some((v, j)) = stack.last_mut() {
            if let Some(&w) = next[*v].get(*j) {
                *j += 1;
                if !std::mem::replace(&mut seen[w], true) {
                    stack.push((w, 0));
                }
            } else {
                order.push(*v);
                stack.pop();
            }
        }
    }
    let mut component = vec![usize::MAX; next.len()];
    for &root in order.iter().rev() {
        let mut stack = vec![root];
        while let Some(v) = stack.pop() {
            if component[v] == usize::MAX {
                component[v] = root;
                stack.extend(&previous[v]);
            }
        }
    }
    component
}

/// 書き出した定跡 `bytes` を片方が 1 位の手だけで指し、相手が何を指しても、結果が値を下回らないか。
///
/// 先後どちらの側でも成り立てば、値はちょうどゲームの値になる。`input` は足す前の定跡。`unique` でなければ、
/// 1 位と同じ値の手が残っていてもよい。
fn certify(
    input: &[u8],
    layer: &Layer,
    bytes: &[u8],
    draw: i32,
    unique: bool,
) -> Result<usize, String> {
    let read = |bytes: &[u8]| -> BTreeMap<Key, Entry> {
        let entries = BookFile::open(bytes.to_vec()).unwrap();
        entries.entries().map(|e| e.unwrap()).map(|e| (e.key, e)).collect()
    };
    let (old, new) = (read(input), read(bytes));
    let mut original = BTreeMap::new();
    for e in old.values() {
        original.extend(e.rows.iter().map(|r| ((e.key, r.mv), r.value)));
    }
    let mut count = old.len();
    for (key, e) in layer.iter() {
        let flipped = key.flipped().unwrap();
        let turn = !old.contains_key(key) && old.contains_key(&flipped);
        count += usize::from(!turn && !old.contains_key(key));
        for r in &e.rows {
            let at = if turn {
                (flipped, r.mv.flipped())
            } else {
                (*key, r.mv)
            };
            original.insert(at, r.value);
        }
    }
    let ids: BTreeMap<Key, usize> = new.keys().enumerate().map(|(i, k)| (*k, i)).collect();
    if new.len() != count || new.values().map(|e| e.rows.len()).sum::<usize>() != original.len() {
        return Err(format!("局面か手の数: {} {count}", new.len()));
    }
    let shift = |key: &Key| {
        if key.turn() == Color::Black {
            draw
        } else {
            -draw
        }
    };
    let mut value = Vec::new();
    // 行ごとの (値, 元の値, 行き先)。王手をかける手は、行き先の手番側が王手されているかで見分ける。
    let mut nodes = Vec::new();
    let mut checked = Vec::new();
    for (key, e) in &new {
        let mut position = key.board().unwrap().position().unwrap();
        let mut rows = Vec::new();
        for r in &e.rows {
            let before = *original.get(&(*key, r.mv)).ok_or("余分な手")?;
            let Some(mv) = r.mv.legal(&position) else {
                if r.value != before {
                    return Err(format!("指せない手の値 {} {}", key.sfen().unwrap(), r.mv.usi()));
                }
                continue;
            };
            let next = step(&mut position, mv);
            let flipped = ids.get(&next.flipped).filter(|_| draw == 0);
            let to = ids.get(&next.child).or(flipped);
            rows.push((r.value, before, to.copied()));
        }
        value.push(rows.iter().map(|r| r.0).max().unwrap_or(shift(key)));
        nodes.push(rows);
        checked.push(position.in_check());
    }
    // 状態は 2 * 局面 + (相手の番なら 1)。値の変わらない手だけが循環に残り得る。
    let mut all = vec![Vec::new(); 2 * nodes.len()];
    let mut own_checks = all.clone();
    let mut quiet = Vec::new();
    for (v, (key, rows)) in new.keys().zip(&nodes).enumerate() {
        let best = rows.iter().position(|r| r.0 == value[v]);
        for (j, &(x, before, to)) in rows.iter().enumerate() {
            let exact = to.map_or(before, |w| -value[w]);
            let lowered = exact == value[v] && Some(j) != best && exact > -32000;
            if x != exact - i32::from(lowered) && (unique || x != exact) {
                return Err(format!(
                    "{} の {j} 行目: {x} (正しくは {exact}、局面の値 {})",
                    key.sfen().unwrap(),
                    value[v]
                ));
            }
            let Some(w) = to.filter(|_| exact == value[v]) else {
                continue;
            };
            all[2 * v + 1].push(2 * w);
            own_checks[2 * v + 1].push(2 * w);
            if !checked[w] {
                quiet.push((2 * v + 1, 2 * w));
            }
            if Some(j) == best {
                all[2 * v].push(2 * w + 1);
                if checked[w] {
                    own_checks[2 * v].push(2 * w + 1);
                }
            }
        }
    }
    let keys: Vec<_> = new.keys().collect();
    let sfen = |s: usize| format!("{} (値 {})", keys[s / 2].sfen().unwrap(), value[s / 2]);
    // 状態 s で、1 位の手だけを指す側から見た (約束した値, 千日手の値)。
    let promise = |s: usize| {
        let sign = if s % 2 == 0 { 1 } else { -1 };
        (sign * value[s / 2], sign * shift(keys[s / 2]))
    };
    let component = components(&own_checks);
    for (v, targets) in own_checks.iter().enumerate() {
        if promise(v).0 > -32000 && targets.iter().any(|&w| component[v] == component[w]) {
            return Err(format!("自分の連続王手の千日手になる: {}", sfen(v)));
        }
    }
    let component = components(&all);
    for &(v, w) in &quiet {
        if promise(v).0 > promise(v).1 && component[v] == component[w] {
            return Err(format!("千日手に逃げられる: {}", sfen(v)));
        }
    }
    let mut cycles = 0;
    for (v, targets) in all.iter().enumerate() {
        if targets.iter().any(|&w| component[v] == component[w]) {
            cycles += 1;
            if promise(v).0 > 32000 {
                return Err(format!("循環から出られない: {}", sfen(v)));
            }
        }
    }
    Ok(cycles)
}

fn best_values(bytes: &[u8], draw: i32) -> BTreeMap<Key, i32> {
    let book = BookFile::open(bytes).unwrap();
    let entries = book.entries().map(|e| e.unwrap());
    entries
        .map(|e| {
            let position = e.key.board().unwrap().position().unwrap();
            let rows = e.rows.iter().filter(|r| r.mv.legal(&position).is_some());
            let empty = if e.key.turn() == Color::Black {
                draw
            } else {
                -draw
            };
            (e.key, rows.map(|r| r.value).max().unwrap_or(empty))
        })
        .collect()
}

/// 試した定跡の中身。
#[derive(Default, Debug)]
struct Tally {
    books: usize,
    /// 千日手の値が 0 でない定跡。
    draws: usize,
    /// 双方が王手をかけ続ける循環で、どちらの解き方も失敗した定跡。
    mutual_base: usize,
    mutual_added: usize,
    positions: usize,
    /// 値が ±32000 の局面。
    mates: usize,
    /// 循環の上にある状態。
    cycles: usize,
    /// 足す手が両方の向きにある局面。
    both_ways: usize,
    /// 部分伝播の回数・解き直した局面・値の変わった局面。
    partial: usize,
    solved: usize,
    changed: usize,
    /// ±32000 の葉が無い定跡で、連続王手の千日手だけから ±32000 になった局面。
    perpetual: usize,
    /// そのうち、手を足して ±32000 とそれ以外の間で変わった局面。
    perpetual_changed: usize,
}

fn first_difference(a: &BTreeMap<Key, i32>, b: &BTreeMap<Key, i32>) -> Option<String> {
    if a.len() != b.len() {
        return Some(format!("局面数 {} {}", a.len(), b.len()));
    }
    let (key, x) = a.iter().find(|(key, x)| b.get(key) != Some(x))?;
    Some(format!("{}: {x} {:?}", key.sfen().unwrap(), b.get(key)))
}

fn check_book(seed: u64, dir: &std::path::Path, tally: &mut Tally) -> Result<(), String> {
    let CheckingBook {
        mut base,
        added,
        draw,
    } = checking_book(seed);
    let none = Layer::new();
    let input = dir.join("base.db");
    let out = dir.join("out.db");
    tally.books += 1;
    tally.draws += usize::from(draw != 0);
    let db = write_entries(Vec::new(), DB, &mut base).unwrap();
    std::fs::write(&input, &db).unwrap();
    let full = propagate(&db, &none, draw, Method::Full, false);
    let options = BackpropOptions {
        skip_unusable_moves: true,
        skip_flipped_children: draw != 0,
        ..Default::default()
    };
    let draws = DrawValues {
        black: draw,
        white: -draw,
    };
    // 既存の伝播は千日手の値を ±30000 までしか受け付けず、-32000 より低い同点の手を -32000 に上げて書く。
    let low = base.iter().flat_map(|e| &e.rows).any(|r| r.value < -32000);
    let expected = (draw.abs() <= 30000 && !low).then(|| {
        backprop_file_with(&input, &out, None, draws, MergeMode::Replace, options)
            .map(|_| std::fs::read(&out).unwrap())
    });
    let Some(mut bytes) = full else {
        tally.mutual_base += 1;
        return match expected.unwrap_or(Ok(Vec::new())) {
            Err(e) if e.to_string().contains("双方が王手をかけ続ける循環") => Ok(()),
            other => Err(format!("Full だけが双方の王手で失敗: {other:?}")),
        };
    };
    let expected = expected.transpose().map_err(|e| format!("backprop だけが失敗: {e}"))?;
    let values = best_values(&bytes, draw);
    tally.positions += values.len();
    let mates = values.values().filter(|x| x.abs() == 32000).count();
    let leaf_mates = db.windows(6).any(|w| w == b" 32000" || w == b"-32000");
    tally.mates += mates;
    if !leaf_mates {
        tally.perpetual += mates;
    }
    if let Some(expected) = &expected
        && let Some(e) = first_difference(&best_values(expected, draw), &values)
    {
        return Err(format!("backprop と Full: {e}"));
    }
    tally.cycles += certify(&db, &none, &bytes, draw, true).map_err(|e| format!("Full: {e}"))?;
    let mut unique = true;
    if seed.is_multiple_of(3) {
        base = BookFile::open(bytes.clone()).unwrap().entries().map(|e| e.unwrap()).collect();
        bytes = write_entries(Vec::new(), YBB, &mut base).unwrap();
    } else if seed % 3 == 1
        && let Some(expected) = expected
    {
        // 既存の伝播は、出口までの長さが同じ 1 位の手を複数残す。
        bytes = expected;
        unique = false;
    }
    for (i, added) in added.iter().enumerate() {
        let book = BookFile::open(bytes.as_slice()).unwrap();
        let layer = &mut Layer::new();
        for e in added {
            layer.add(&book, &e.key, e.ply, &e.rows).unwrap();
        }
        let both = |key: &Key| layer.get(&key.flipped().unwrap()).is_some();
        tally.both_ways += layer.iter().filter(|(key, _)| both(key)).count() / 2;
        let full = propagate(&bytes, layer, draw, Method::Full, seed.is_multiple_of(2));
        let method = Method::Partial { limit: usize::MAX };
        let partial = propagate(&bytes, layer, draw, method, seed.is_multiple_of(2));
        let (full, partial) = match (full, partial) {
            (Some(full), Some(partial)) => (full, partial),
            (None, None) => {
                tally.mutual_added += 1;
                return Ok(());
            }
            (full, _) => {
                return Err(format!(
                    "{} 回目: 双方の王手で {} だけが失敗",
                    i + 1,
                    if full.is_none() { "Full" } else { "Partial" }
                ));
            }
        };
        let values = best_values(&full, draw);
        if let Some(e) = first_difference(&values, &best_values(&partial, draw)) {
            return Err(format!("{} 回目の Full と Partial: {e}", i + 1));
        }
        for (name, result) in [("Full", &full), ("Partial", &partial)] {
            tally.cycles += certify(&bytes, layer, result, draw, unique || name == "Full")
                .map_err(|e| format!("{} 回目の {name}: {e}", i + 1))?;
        }
        let Outcome::Done(p) =
            preview(&book, layer, draw, usize::MAX, &mut |_| ControlFlow::Continue(())).unwrap()
        else {
            return Err("preview が上限超過".into());
        };
        let before = best_values(&bytes, draw);
        let changes: BTreeMap<_, _> =
            p.changes.iter().map(|c| (c.key, (c.before, c.after))).collect();
        let differences: BTreeMap<_, _> = values
            .iter()
            .map(|(key, x)| (*key, (before.get(key).copied(), *x)))
            .filter(|(_, (old, new))| *old != Some(*new))
            .collect();
        if changes != differences {
            return Err(format!("{} 回目の preview の変化が合わない", i + 1));
        }
        tally.partial += 1;
        tally.solved += p.solved;
        tally.changed += changes.len();
        if !leaf_mates {
            let mate = |x: i32| x.abs() == 32000;
            tally.perpetual_changed +=
                changes.values().filter(|(a, b)| a.is_some_and(mate) != mate(*b)).count();
        }
        bytes = if seed & 4 == 0 { full } else { partial };
    }
    Ok(())
}

/// 既定の種は、小さくて連続王手の千日手や詰みの多い定跡。`BOOK_MERGE_SEEDS=0..3000` のように広げられる。
#[test]
fn values_match_backprop_and_survive_perpetual_checks() {
    let range = std::env::var("BOOK_MERGE_SEEDS").ok();
    let seeds: Vec<u64> = match range.as_deref().map(|range| range.split_once("..").unwrap()) {
        Some((from, to)) => (from.parse().unwrap()..to.parse().unwrap()).collect(),
        None => vec![7, 10, 15, 24, 33, 179, 209, 1499],
    };
    let dir = tempfile::tempdir().unwrap();
    let mut tally = Tally::default();
    let mut failures = Vec::new();
    for seed in seeds {
        let run = std::panic::AssertUnwindSafe(|| check_book(seed, dir.path(), &mut tally));
        let result = std::panic::catch_unwind(run).unwrap_or_else(|_| Err("panic".into()));
        if let Err(e) = result {
            println!("seed={seed}: {e}");
            failures.push(seed);
        }
    }
    println!("{tally:?}");
    assert!(failures.is_empty(), "{} {failures:?}", failures.len());
    // 足した手で連続王手の千日手の値が変わる定跡、両方の向きに手を足した局面、千日手の値が 0 でない定跡が
    // 含まれていること。
    let enough = tally.perpetual_changed > 20
        && tally.both_ways > 5
        && (1..tally.books).contains(&tally.draws);
    assert!(range.is_some() || enough, "{tally:?}");
}

/// 同一局面の競合は指定順で解消してから分割し、独立な編集の順だけを入れ替える。
/// 同点の優先手は直前の定跡次第なので、全局面の最善値を比較する。
#[test]
fn repeated_merges_match_batch_on_checking_books() {
    use rshogi_book_file::merge::MergeSession;
    let mut perpetual = false;
    let mut cycles = 0;
    for seed in [7, 10, 15, 24, 33, 179, 209, 1499] {
        let CheckingBook {
            mut base,
            added,
            draw,
        } = checking_book(seed);
        let format = if seed.is_multiple_of(2) { YBB } else { DB };
        let bytes = write_entries(Vec::new(), format, &mut base).unwrap();
        let mut all = Layer::new();
        let original = BookFile::open(&bytes).unwrap();
        for e in added.iter().flatten() {
            all.add(&original, &e.key, e.ply, &e.rows).unwrap();
        }
        let mut parts = [Layer::new(), Layer::new(), Layer::new()];
        for (i, (k, e)) in all.iter().enumerate() {
            parts[i % 3].add(&original, k, e.ply, &e.rows).unwrap();
        }
        let expected = propagate(&bytes, &all, draw, Method::Full, false).unwrap();
        let values = best_values(&expected, draw);
        cycles += certify(&bytes, &all, &expected, draw, true).unwrap();
        perpetual |= values.values().any(|x| x.abs() == 32000)
            && base
                .iter()
                .flat_map(|e| &e.rows)
                .chain(all.iter().flat_map(|(_, e)| &e.rows))
                .all(|r| r.value.abs() != 32000);
        for order in [[0, 1, 2], [2, 1, 0]] {
            let mut current = bytes.clone();
            let mut state = None::<Vec<u8>>;
            for (i, index) in order.into_iter().chain([order[2]]).enumerate() {
                let book = BookFile::open(&current).unwrap();
                let mut obs = |_| ControlFlow::Continue(());
                let session = match &state {
                    None => MergeSession::new(&book),
                    Some(raw) => MergeSession::resume(&book, raw, &mut obs).unwrap(),
                };
                let mut next = Vec::new();
                let mut raw = Vec::new();
                let method = if i == 0 || i == 2 && order[0] == 0 {
                    Method::Full
                } else {
                    Method::Partial { limit: usize::MAX }
                };
                let done = session
                    .merge(&parts[index], draw, method, (&mut next, &mut raw), &mut obs)
                    .unwrap();
                assert!(matches!(done, Outcome::Done(_)));
                if i >= 2 {
                    // 各行の補正と、選ばれた手をたどって値を保証できることも元値に照らす。
                    certify(&bytes, &all, &next, draw, true)
                        .unwrap_or_else(|e| panic!("seed={seed} {order:?} i={i}: {e}"));
                    assert_eq!(
                        first_difference(&values, &best_values(&next, draw)),
                        None,
                        "seed={seed} {order:?} i={i}"
                    );
                }
                current = next;
                state = Some(raw);
            }
        }
    }
    assert!(perpetual && cycles > 0);
}
