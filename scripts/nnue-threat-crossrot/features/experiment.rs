use rshogi_core::{bitboard::*, movegen::*, position::Position, types::*};
use std::{
    collections::BTreeSet,
    io::{BufWriter, Write},
};
fn cls(p: Piece) -> usize {
    match p.piece_type() as usize {
        1..=4 => p.piece_type() as usize - 1,
        5 => 5,
        6 => 6,
        7 | 9..=12 => 4,
        13 => 7,
        14 => 8,
        _ => 9,
    }
}
fn key(s: Square) -> (usize, usize) {
    ((s.index() / 9).abs_diff(4), (s.index() % 9).abs_diff(4))
}
fn edges(p: &Position) -> BTreeSet<usize> {
    let mut out = BTreeSet::new();
    for t in p.occupied().iter() {
        let b = p.piece_on(t);
        let d = cls(b);
        if d == 9 {
            continue;
        }
        for f in p.attackers_to(t).iter() {
            let a = p.piece_on(f);
            let c = cls(a);
            if c == 9 || ((c < d || c == d && key(f) < key(t)) && p.attackers_to(f).contains(t)) {
                continue;
            }
            let side = 2 * a.color().index() + b.color().index();
            out.insert(((((side * 9 + c) * 9 + d) * 81 + f.index()) * 81) + t.index());
        }
    }
    out
}
type Rows = [BTreeSet<usize>; 2];
fn row(i: usize, b: usize) -> Option<usize> {
    if i >= 30 || !(738..900).contains(&b) {
        return None;
    }
    let t = if i < 18 { 0 } else { 1 + (i - 18) / 4 };
    Some(t * 162 + b - 738)
}
fn from_list(p: &Position) -> Rows {
    [
        p.piece_list().piece_list_fb(),
        p.piece_list().piece_list_fw(),
    ]
    .map(|arr| {
        arr.iter()
            .enumerate()
            .filter_map(|(i, b)| row(i, b.value() as usize))
            .collect()
    })
}
fn board(p: &Position) -> Rows {
    [0, 1].map(|side| {
        p.occupied()
            .iter()
            .filter_map(|s| {
                let pc = p.piece_on(s);
                let t = pc.piece_type() as usize;
                if (9..=12).contains(&t) {
                    Some(
                        (t - 9) * 162
                            + (pc.color().index() ^ side) * 81
                            + if side == 0 {
                                s.index()
                            } else {
                                s.inverse().index()
                            },
                    )
                } else {
                    None
                }
            })
            .collect()
    })
}
fn legal(p: &Position) -> MoveList {
    let mut l = MoveList::new();
    generate_legal_all(p, &mut l);
    l
}
fn checked(p: &mut Position, mv: Move) {
    let mut rows = from_list(p);
    let dirty = p.do_move(mv, p.gives_check(mv));
    for j in 0..dirty.dirty_num as usize {
        let i = dirty.piece_no[j].0 as usize;
        let a = dirty.changed_piece[j].old_piece;
        let b = dirty.changed_piece[j].new_piece;
        for (k, (x, y)) in [(a.fb, b.fb), (a.fw, b.fw)].into_iter().enumerate() {
            if let Some(r) = row(i, x.value() as usize) {
                assert!(rows[k].remove(&r))
            }
            if let Some(r) = row(i, y.value() as usize) {
                assert!(rows[k].insert(r))
            }
        }
    }
    assert_eq!(rows, board(p), "{} on {}", mv.to_usi(), p.to_sfen());
    assert_eq!(rows, from_list(p))
}
fn pick(p: &Position, l: &MoveList, rng: &mut u64, tact: bool) -> Move {
    *rng ^= *rng << 13;
    *rng ^= *rng >> 7;
    *rng ^= *rng << 17;
    let weight = |m: Move| {
        1 + if tact {
            8 * p.piece_on(m.to()).is_some() as u64 + 6 * m.is_promote() as u64
        } else {
            0
        }
    };
    let mut i = *rng % l.iter().map(|&m| weight(m)).sum::<u64>();
    for &m in l.iter() {
        if i < weight(m) {
            return m;
        }
        i -= weight(m)
    }
    unreachable!()
}
fn info(p: &Position, l: &MoveList) -> String {
    let mut cells = vec![];
    for t in p.occupied().iter() {
        let pc = p.piece_on(t);
        if cls(pc) != 4 {
            continue;
        }
        let atk = p.attackers_to_c(t, pc.color().opponent()).is_not_empty();
        let cap = l.iter().any(|m| !m.is_drop() && m.to() == t);
        cells.push(format!(
            "{}.{}.{}.{}.{}",
            t.index(),
            pc.color().index(),
            pc.piece_type() as usize,
            atk as u8,
            cap as u8
        ));
    }
    cells.join(",")
}
fn run() {
    init_bitboard_tables();
    let mut w = BufWriter::new(std::io::stdout().lock());
    for (id, line) in std::fs::read_to_string("seeds.tsv")
        .unwrap()
        .lines()
        .enumerate()
    {
        let (set, s) = line.split_once('\t').unwrap();
        for tact in [false, true] {
            let mut p = Position::new();
            p.set_sfen(s).unwrap();
            let us = p.side_to_move();
            if p.attackers_to_c(p.king_square(us.opponent()), us)
                .is_not_empty()
            {
                if !tact {
                    eprintln!("skipped {}", id)
                }
                continue;
            }
            let mut rng = 0xdea3fac11_u64 + id as u64 * 1009;
            let mut old = BTreeSet::new();
            let mut last = String::from("-");
            let mut hist = vec![];
            let mut undo = vec![];
            for ply in 0..=32 {
                let l = legal(&p);
                assert_eq!(from_list(&p), board(&p));
                let e = edges(&p);
                let de = if ply == 0 {
                    0
                } else {
                    old.symmetric_difference(&e).count()
                };
                let d4 = if ply < 4 {
                    0
                } else {
                    e.symmetric_difference(&hist[ply - 4]).count()
                };
                writeln!(
                    w,
                    "{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}",
                    set,
                    id,
                    tact as u8,
                    ply,
                    p.to_sfen(),
                    last,
                    info(&p, &l),
                    e.len(),
                    de,
                    d4
                )
                .unwrap();
                if ply >= 32 || l.len() == 0 {
                    break;
                }
                hist.push(e.clone());
                old = e;
                let m = pick(&p, &l, &mut rng, tact);
                last = m.to_usi();
                undo.push((m, p.to_sfen(), board(&p)));
                checked(&mut p, m);
            }
            for (m, sf, b) in undo.into_iter().rev() {
                p.undo_move(m);
                assert_eq!(p.to_sfen(), sf);
                assert_eq!(board(&p), b);
                assert_eq!(from_list(&p), b)
            }
        }
    }
}
fn main() {
    std::thread::Builder::new()
        .stack_size(1 << 24)
        .spawn(run)
        .unwrap()
        .join()
        .unwrap()
}
