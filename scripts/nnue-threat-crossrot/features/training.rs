use shogi_features::{FeatureSet, ThreatProfile};
use shogi_format::{Color, PackedSfenValue};
use std::io::{BufWriter, Write};
fn main() {
    let mut out = BufWriter::new(std::io::stdout().lock());
    let bytes = std::fs::read("cases.psv").unwrap();
    let spec = FeatureSet::HalfKaHmMerged
        .spec()
        .with_threat_profile(ThreatProfile::CompactDirect)
        .with_threat_width(512);
    let mut witnesses = vec![];
    for (i, buf) in bytes.chunks_exact(40).enumerate() {
        let mut r = PackedSfenValue::default();
        r.as_bytes_mut().copy_from_slice(buf);
        let b = r.decode();
        if i < 4 {
            let mut vals = vec![];
            for f in FeatureSet::ALL {
                let s = f
                    .spec()
                    .with_threat_profile(ThreatProfile::CompactDirect)
                    .with_threat_width(512);
                let mut a = [-1; 512];
                let mut z = [-1; 512];
                let n = s.extract_active_features(&b, &mut a, &mut z);
                a[..n].sort();
                z[..n].sort();
                vals.push((a[..n].to_vec(), z[..n].to_vec()));
            }
            witnesses.push(vals)
        }
        let mut a = [-1; 512];
        let mut z = [-1; 512];
        let n = spec.extract_active_features(&b, &mut a, &mut z);
        if b.side_to_move == Color::White {
            std::mem::swap(&mut a, &mut z)
        }
        write!(out, "{}", n - 40).unwrap();
        for (view, v) in [(Color::Black, a), (Color::White, z)] {
            let mut direct = vec![];
            let mut shared = v[..40].to_vec();
            let mut full = shared.clone();
            let king = b.king_square(view);
            let mirror = (if view == Color::Black {
                king
            } else {
                king.inverse()
            })
            .file()
                >= 5;
            b.for_each_board_piece(|pc, sq| {
                let t = pc.piece_type as i32;
                if !(9..=12).contains(&t) {
                    return;
                }
                let s = if view == Color::Black {
                    sq
                } else {
                    sq.inverse()
                }
                .index() as i32;
                let u = (t - 9) * 162 + 81 * (pc.color != view) as i32;
                direct.push(u + s);
                let m = if mirror { (8 - s / 9) * 9 + s % 9 } else { s };
                let old = 738 + u % 162 + m;
                let j = v[..40].iter().position(|x| *x % 1629 == old).unwrap();
                shared[j] = 73305 + u + s;
                full[j] = 73305 + (v[j] / 1629) * 648 + u + m;
            });
            for mut plane in [direct, shared, full] {
                plane.sort();
                write!(
                    out,
                    "\t{}",
                    plane
                        .iter()
                        .map(ToString::to_string)
                        .collect::<Vec<_>>()
                        .join(",")
                )
                .unwrap()
            }
        }
        writeln!(out).unwrap();
    }
    for j in 0..FeatureSet::ALL.len() {
        assert_eq!(witnesses[0][j], witnesses[1][j]);
        assert_ne!(witnesses[2][j], witnesses[3][j])
    }
    eprintln!(
        "tatara witness verified for {} feature sets",
        FeatureSet::ALL.len()
    );
}
