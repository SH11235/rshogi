use super::*;
use crate::book_db::{BOOK_HEADER, apply_usi_move};
use std::fs;

fn fixture(dir: &std::path::Path, rows: &[(&str, &[(&str, i32)])]) -> PathBuf {
    let mut blocks = Vec::new();
    for (path, moves) in rows {
        let mut pos = hirate();
        for mv in path.split_whitespace() {
            apply_usi_move(&mut pos, mv).unwrap();
        }
        let mut bytes = Vec::new();
        for (mv, value) in *moves {
            write!(bytes, "{mv} none {value} 10 1\r\n").unwrap();
        }
        blocks.push((pos.to_sfen(), bytes));
    }
    write_fixture(dir, blocks).unwrap()
}

fn write_fixture(dir: &std::path::Path, mut blocks: Vec<(String, Vec<u8>)>) -> Result<PathBuf> {
    blocks.sort_by(|(a, _), (b, _)| strip_ply(a).cmp(strip_ply(b)));
    let mut bytes = format!("{BOOK_HEADER}\r\n").into_bytes();
    for (sfen, moves) in blocks {
        write!(bytes, "sfen {sfen}\r\n")?;
        bytes.extend(moves);
    }
    let db = dir.join("fixture.db");
    fs::write(&db, bytes)?;
    Ok(db)
}

fn args(dir: &std::path::Path, db: PathBuf) -> KifTreeArgs {
    KifTreeArgs {
        db,
        moves: String::new(),
        own: Own::B,
        exit_at_least: 200,
        include_unexpanded_replies: false,
        max_nodes: 2000,
        out: dir.join("tree.kifu"),
        force: false,
    }
}

#[test]
fn skips_unexpanded_replies_unless_requested() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let db = fixture(
        dir.path(),
        &[
            ("", &[("7g7f", 100)]),
            (
                "7g7f",
                &[
                    ("3c3d", -40),
                    ("8c8d", -1974),
                    ("5c5d", -220),
                    ("4c4d", -230),
                ],
            ),
            ("7g7f 3c3d", &[("2g2f", 250), ("6g6f", 240)]),
            ("7g7f 5c5d", &[("none", 0)]),
            ("7g7f 4c4d", &[]),
        ],
    );
    for include_unexpanded_replies in [false, true] {
        let mut args = args(dir.path(), db.clone());
        args.include_unexpanded_replies = include_unexpanded_replies;
        args.force = include_unexpanded_replies;
        let out = args.out.clone();
        let mut summary = Vec::new();
        run_to(args, &mut summary)?;
        let text = fs::read_to_string(out)?;
        assert!(text.contains("   3 ２六歩(27)\n**評価値=250\n*出口 250\n"));
        assert_eq!(text.contains("   2 ５四歩(53)"), include_unexpanded_replies);
        assert_eq!(text.contains("*出口 220\n"), include_unexpanded_replies);
        assert_eq!(text.contains("   2 ４四歩(43)"), include_unexpanded_replies);
        assert_eq!(text.contains("*出口 230\n"), include_unexpanded_replies);
        assert_eq!(text.contains("   2 ８四歩(83)"), include_unexpanded_replies);
        assert_eq!(text.contains("*出口 1974\n"), include_unexpanded_replies);
        assert!(!text.contains("６六歩(67)"));
    }
    Ok(())
}

#[test]
fn exports_ordered_variations_and_prunes_by_exit_and_transposition() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let db = fixture(
        dir.path(),
        &[
            ("", &[("7g7f", 123), ("2g2f", 999)]),
            ("7g7f", &[("8c8d", -60), ("3c3d", -40), ("6c6d", -220), ("5c5d", -20)]),
            ("7g7f 3c3d", &[("8h2b+", 400), ("2g2f", 500)]),
            ("7g7f 3c3d 2g2f", &[("4c4d", -230), ("8c8d", -210)]),
            ("7g7f 3c3d 2g2f 8c8d", &[("2f2e", 210)]),
            ("7g7f 8c8d", &[("2g2f", 700)]),
            ("7g7f 8c8d 2g2f", &[("3c3d", -300), ("9c9d", -240), ("1c1d", -250)]),
            ("7g7f 6c6d", &[("none", 0)]),
        ],
    );
    let mut args = args(dir.path(), db);
    args.include_unexpanded_replies = true;
    args.moves = "7g7f".into();
    args.max_nodes = 12;
    let out = args.out.clone();
    let mut summary = Vec::new();
    run_to(args, &mut summary)?;
    assert_eq!(
        fs::read_to_string(out)?,
        format!(
            "{HIRATE_HEADER}{}",
            concat!(
                "   1 ７六歩(77)\n**評価値=123\n",
                "   2 ３四歩(33)+\n**評価値=40\n",
                "   3 ２六歩(27)\n**評価値=500\n",
                "   4 ８四歩(83)+\n**評価値=210\n",
                "   5 ２五歩(26)\n**評価値=210\n*出口 210\n",
                "\n変化：4手\n   4 ４四歩(43)\n**評価値=230\n*出口 230\n",
                "\n変化：2手\n   2 ８四歩(83)+\n**評価値=60\n",
                "   3 ２六歩(27)\n**評価値=700\n",
                "   4 ９四歩(93)+\n**評価値=240\n*出口 240\n",
                "\n変化：4手\n   4 １四歩(13)\n**評価値=250\n*出口 250\n",
                "\n変化：2手\n   2 ６四歩(63)\n**評価値=220\n*出口 220\n",
            )
        )
    );
    assert_eq!(
        String::from_utf8(summary)?,
        concat!(
            "残した線の数\t5\n出口の値の下限 (自分の側)\t線の数\n",
            "200\t5\n210\t5\n220\t4\n230\t3\n240\t2\n250\t1\n",
            "書いた手の数\t11\nノード数 (初期局面を含む)\t12\n最長の手順\t5\n",
        )
    );
    Ok(())
}

#[test]
fn white_keeps_only_its_best_move_and_uses_white_exit_threshold() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let db = fixture(
        dir.path(),
        &[
            ("", &[("2g2f", -199), ("7g7f", 10)]),
            ("7g7f", &[("8c8d", 300), ("3c3d", 400)]),
            ("7g7f 3c3d", &[("2g2f", -200), ("6g6f", i32::MIN)]),
        ],
    );
    let mut args = args(dir.path(), db);
    args.include_unexpanded_replies = true;
    args.own = Own::W;
    let out = args.out.clone();
    let mut summary = Vec::new();
    run_to(args, &mut summary)?;
    let text = fs::read_to_string(out)?;
    assert!(text.contains("３四歩(33)\n**評価値=-400\n"));
    assert!(text.contains("２六歩(27)+\n**評価値=-200\n*出口 -200\n"));
    assert!(text.contains("変化：3手\n   3 ６六歩(67)\n**評価値=-2147483648\n"));
    assert!(!text.contains("評価値=-199"));
    assert!(!text.contains("評価値=-300"));
    assert!(String::from_utf8(summary)?.contains("200\t2\n2147483648\t1\n"));
    Ok(())
}

#[test]
fn drops_cycles_including_a_return_to_before_the_root() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let db = fixture(
        dir.path(),
        &[
            ("", &[("5i5h", 110)]),
            ("5i5h", &[("5a5b", 10)]),
            ("5i5h 5a5b", &[("5h5i", 123)]),
            ("5i5h 5a5b 5h5i", &[("3c3d", -200), ("5b5a", -900)]),
        ],
    );
    let mut args = args(dir.path(), db);
    args.include_unexpanded_replies = true;
    args.moves = "5i5h".into();
    let out = args.out.clone();
    run_to(args, &mut Vec::new())?;
    let text = fs::read_to_string(out)?;
    assert!(text.ends_with("   4 ３四歩(33)\n**評価値=200\n*出口 200\n"));
    assert!(!text.contains("変化"));
    assert!(!text.contains("900"));
    Ok(())
}
