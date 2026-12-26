//! SFEN操作ユーティリティ（ミラー変換など）

use crate::common::sfen::normalize_4t;

/// Mirror a Shogi SFEN horizontally (left-right).
/// Keeps side-to-move, hands, and ply intact.
pub fn mirror_horizontal(sfen: &str) -> Option<String> {
    let mut it = sfen.split_whitespace();
    let board = it.next()?;
    let stm = it.next()?;
    let hands = it.next()?;
    let ply = it.next()?;
    let rows: Vec<&str> = board.split('/').collect();
    if rows.len() != 9 {
        return None;
    }
    let mut out_rows = Vec::with_capacity(9);
    for r in rows {
        // expand row to 9 cells
        let mut cells: Vec<String> = Vec::with_capacity(9);
        let mut chars = r.chars().peekable();
        while let Some(c) = chars.next() {
            if c.is_ascii_digit() {
                let n = c.to_digit(10)? as usize;
                for _ in 0..n {
                    cells.push(String::from("1"));
                }
            } else if c == '+' {
                // promoted piece like +P, +r
                {
                    let pc = chars.next()?;
                    cells.push(format!("+{pc}"));
                }
            } else {
                cells.push(c.to_string());
            }
        }
        if cells.len() != 9 {
            return None;
        }
        cells.reverse();
        // compress back
        let mut row_out = String::new();
        let mut run = 0usize;
        for s in cells {
            if s == "1" {
                run += 1;
            } else {
                if run > 0 {
                    row_out.push_str(&run.to_string());
                    run = 0;
                }
                row_out.push_str(&s);
            }
        }
        if run > 0 {
            row_out.push_str(&run.to_string());
        }
        out_rows.push(row_out);
    }
    Some(format!("{} {stm} {hands} {ply}", out_rows.join("/")))
}

/// Canonicalize SFEN considering horizontal mirror symmetry.
/// Returns min(original, mirror) after 4-token normalization.
pub fn canonicalize_4t_with_mirror(sfen: &str) -> Option<String> {
    let a = normalize_4t(sfen)?;
    let b = mirror_horizontal(&a)?;
    Some(if a <= b { a } else { b })
}
