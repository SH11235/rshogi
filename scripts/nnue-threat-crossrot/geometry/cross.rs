//! 独立した列挙結果と tatara の既存公開 API を突き合わせる。
use Color::{Black, White};
use shogi_features::{RawThreatEdge, ThreatIndexer, ThreatProfile, for_each_active_threat_edge};
use shogi_format::{
    PackedSfenValue, ShogiBoard,
    types::{Color, Piece, PieceType, Square},
};
use std::{
    fs,
    io::{BufWriter, Write},
};

fn read32(path: &str) -> Vec<u32> {
    fs::read(path)
        .unwrap()
        .chunks_exact(4)
        .map(|c| u32::from_le_bytes(c.try_into().unwrap()))
        .collect()
}
fn color(v: u8) -> Color {
    [Black, White][v as usize]
}
fn pt(v: u8, k: usize) -> PieceType {
    if v == 4 {
        PieceType::from_u8([7, 9, 10, 11, 12][k % 5])
    } else {
        PieceType::from_u8([1, 2, 3, 4, 7, 5, 6, 13, 14][v as usize])
    }
}
struct Layout {
    perm: Vec<u32>,
    flat: Vec<u32>,
    threshold: u32,
}
impl Layout {
    fn open(s: &str) -> Self {
        Self {
            perm: read32(&format!("data/{s}.perm")),
            flat: read32(&format!("data/{s}.flat")),
            threshold: read32(&format!("data/{s}.threshold"))[0],
        }
    }
    #[inline]
    fn rows(&self, e: &RawThreatEdge, hm: [u32; 2]) -> Option<(u32, u32)> {
        let a = e.attacker_color as u32;
        let d = e.target_color as u32;
        let f = if a == 1 {
            80 - e.from_sq.0
        } else {
            e.from_sq.0
        } as usize;
        let t = if a == 1 { 80 - e.to_sq.0 } else { e.to_sq.0 } as usize;
        let tag = self.flat[(e.attacker_class as usize * 81 + f) * 81 + t];
        let sel = 1u32 << ((a ^ d) * 9 + e.attacked_class as u32);
        let mask = (tag & 16383) | ((tag & 0x1e0) << 9);
        if mask & sel == 0 {
            return None;
        }
        let pre = (tag >> 14) & 0x1ffff;
        let pair = (pre < self.threshold) as u32;
        let rank = (mask & (sel - 1)).count_ones();
        let base = 2 * (pre + (rank << pair));
        let ib = base + 2 * ((tag >> 31) ^ (hm[0] & pair)) + a;
        Some((ib, ib ^ 1 ^ (((hm[0] ^ hm[1]) & pair) << 1)))
    }
}
struct Audit {
    full: Layout,
    exact: Layout,
    legal: Layout,
    seen_full: Vec<bool>,
    seen_exact: Vec<bool>,
    seen_legal: Vec<bool>,
    counts: [usize; 3],
    hm_hist: [usize; 4],
    boards: usize,
}
impl Audit {
    fn board(&mut self, b: &ShogiBoard, sample: bool, expected: Option<usize>, w: &mut impl Write) {
        let hm = [
            (b.black_king_sq.0 / 9 >= 5) as u32,
            (b.white_king_sq.0 / 9 < 4) as u32,
        ];
        let mut edges = Vec::new();
        for_each_active_threat_edge(b, |e| edges.push(*e));
        if sample {
            for e in &edges {
                w.write_all(&[
                    e.attacker_color as u8,
                    e.attacker_class as u8,
                    e.from_sq.0,
                    e.target_color as u8,
                    e.attacked_class as u8,
                    e.to_sq.0,
                    hm[0] as u8,
                    hm[1] as u8,
                ])
                .unwrap();
                self.hm_hist[(2 * hm[0] + hm[1]) as usize] += 1;
            }
        }
        for (j, p) in [
            ThreatProfile::Full,
            ThreatProfile::CompactSymDedup,
            ThreatProfile::CompactDirect,
        ]
        .into_iter()
        .enumerate()
        {
            let h = if j == 2 { [0, 0] } else { hm };
            let tbl = if j == 0 { &self.full } else { &self.exact };
            let idx = ThreatIndexer::shared(p);
            let mut pairs = Vec::new();
            idx.for_each_active_threat_index_pair(b, Black, White, |a, b| pairs.push((a, b)));
            if j == 0 {
                if let Some(i) = expected {
                    assert!(pairs.iter().any(|p| p.0 == i));
                }
            }
            for side in [Black, White] {
                let single = idx.active_threat_indices(b, side);
                assert!(
                    single
                        .iter()
                        .copied()
                        .eq(pairs
                            .iter()
                            .map(|(a, b)| if side == Black { *a } else { *b }))
                );
            }
            let mut kept = 0;
            for e in &edges {
                let got = tbl.rows(e, h);
                assert_eq!(got.is_none(), p.drops_edge(e));
                if let Some((u, v)) = got {
                    let (i, k) = pairs[kept];
                    assert_eq!((u, v), (tbl.perm[i], tbl.perm[k]));
                    if j == 0 {
                        self.seen_full[u as usize] = true;
                    } else {
                        self.seen_exact[u as usize] = true;
                        let legal = self.legal.rows(e, h);
                        assert_eq!(legal.is_some(), self.legal.perm[i] != u32::MAX);
                        assert_eq!(legal.is_some(), self.legal.perm[k] != u32::MAX);
                        if sample {
                            assert!(legal.is_some());
                        }
                        if let Some((l, m)) = legal {
                            assert_eq!((l, m), (self.legal.perm[i], self.legal.perm[k]));
                            self.seen_legal[l as usize] = true;
                        }
                    }
                    kept += 1;
                }
            }
            assert_eq!(kept, pairs.len());
            if sample {
                self.counts[j] += kept;
            }
        }
        self.boards += 1;
    }
}
fn main() {
    let mut check = Audit {
        full: Layout::open("full"),
        exact: Layout::open("exact"),
        legal: Layout::open("legal"),
        seen_full: vec![false; 216720],
        seen_exact: vec![false; 178784],
        seen_legal: vec![false; 169078],
        counts: [0; 3],
        boards: 0,
        hm_hist: [0; 4],
    };
    let mut w = BufWriter::new(fs::File::create("data/trace.bin").unwrap());
    let boards = fs::read("data/witness.bin").unwrap();
    for (i, rec) in boards.chunks_exact(8).enumerate() {
        let [a, ac, f, d, dc, t, bk, wk] = <[u8; 8]>::try_from(rec).unwrap();
        for mirror in [false, true] {
            let sq = |s: u8| Square(if mirror { 9 * (8 - s / 9) + s % 9 } else { s });
            let mut b = ShogiBoard {
                black_king_sq: sq(bk),
                white_king_sq: sq(wk),
                ..Default::default()
            };
            for (s, c, p) in [
                (bk, Black, PieceType::King),
                (wk, White, PieceType::King),
                (f, color(a), pt(ac, i)),
                (t, color(d), pt(dc, i / 5)),
            ] {
                b.board[sq(s).index()] = Piece::new(c, p);
            }
            check.board(&b, false, if mirror { None } else { Some(i) }, &mut w);
        }
    }
    assert!(check.seen_full.iter().all(|b| *b));
    assert!(check.seen_exact.iter().all(|b| *b));
    assert!(check.seen_legal.iter().all(|b| *b));
    println!(
        "synthetic boards={} full=216720 exact=178784 legal=169078",
        check.boards
    );
    for rec in fs::read("../paired/train/crates/shogi-format/tests/data/sample.psv")
        .unwrap()
        .chunks_exact(40)
    {
        let mut x = PackedSfenValue::default();
        x.as_bytes_mut().copy_from_slice(rec);
        check.board(&x.decode(), true, None, &mut w);
    }
    println!(
        "sample edges [full,ID6,ID7]={:?}, raw HM [00,01,10,11]={:?}",
        check.counts, check.hm_hist
    );
    assert_eq!(check.counts, [2827, 2531, 2531]);
}
