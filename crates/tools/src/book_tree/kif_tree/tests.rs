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
fn all_unexpanded_replies_end_at_the_previous_own_move() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let db = fixture(
        dir.path(),
        &[
            ("", &[("7g7f", 0)]),
            ("7g7f", &[("3c3d", 245)]),
            ("7g7f 3c3d", &[("2g2f", -800), ("6g6f", -1974)]),
        ],
    );
    let db = Book::open_on_the_fly(db, true)?;
    for moves in ["7g7f", "7g7f 3c3d"] {
        let tree = collect_tree(&db, moves, Color::White, 245, false)?;
        assert_eq!(tree.exit_counts, BTreeMap::from([(245, 1)]));
        assert_eq!(tree.node_count(), 3);
        assert_eq!(tree.longest, 2);
        assert_eq!(
            String::from_utf8(tree.render()?)?,
            format!(
                "{HIRATE_HEADER}   1 ７六歩(77)\n**評価値=0\n   2 ３四歩(33)\n**評価値=-245\n*出口 -245\n"
            )
        );

        let tree = collect_tree(&db, moves, Color::White, 246, false)?;
        assert!(tree.exit_counts.is_empty());
        assert!(!String::from_utf8(tree.render()?)?.contains("*出口"));
    }
    Ok(())
}

#[test]
fn opponent_root_without_previous_own_move_has_no_exits() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let db = fixture(dir.path(), &[("", &[("7g7f", -250), ("2g2f", -240)])]);
    let mut args = args(dir.path(), db);
    args.own = Own::W;
    let out = args.out.clone();
    let mut summary = Vec::new();
    run_to(args, &mut summary)?;
    assert_eq!(fs::read_to_string(out)?, HIRATE_HEADER);
    assert!(String::from_utf8(summary)?.contains("残した線の数\t0\n"));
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
fn checks_each_route_to_the_same_exit_against_the_threshold() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let db = fixture(
        dir.path(),
        &[
            ("", &[("7g7f", 0)]),
            ("7g7f", &[("3c3d", -40), ("8c8d", -60)]),
            ("7g7f 3c3d", &[("2g2f", 0)]),
            ("7g7f 3c3d 2g2f", &[("8c8d", -199)]),
            ("7g7f 8c8d", &[("2g2f", 0)]),
            ("7g7f 8c8d 2g2f", &[("3c3d", -250)]),
        ],
    );
    let db = Book::open_on_the_fly(db, true)?;
    let tree = collect_tree(&db, "7g7f", Color::Black, 200, true)?;
    assert_eq!(tree.exit_counts, BTreeMap::from([(250, 1)]));
    let text = String::from_utf8(tree.render()?)?;
    assert!(text.contains("   2 ８四歩(83)\n"));
    assert!(text.ends_with("   4 ３四歩(33)\n**評価値=250\n*出口 250\n"));

    let tree = collect_tree(&db, "7g7f", Color::Black, 199, true)?;
    assert_eq!(tree.exit_counts, BTreeMap::from([(199, 1), (250, 1)]));
    Ok(())
}

#[test]
fn exports_a_duplicate_exit_move_once_at_its_highest_rank() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let db = fixture(
        dir.path(),
        &[
            ("", &[("7g7f", 0)]),
            ("7g7f", &[("3c3d", -250)]),
            ("7g7f 5a5b 5i5h 5b5a 5h5i", &[("3c3d", -200)]),
        ],
    );
    let mut args = args(dir.path(), db);
    args.include_unexpanded_replies = true;
    args.moves = "7g7f".into();
    args.max_nodes = 3;
    let out = args.out.clone();
    let mut summary = Vec::new();
    run_to(args, &mut summary)?;
    assert_eq!(
        fs::read_to_string(out)?,
        format!(
            "{HIRATE_HEADER}   1 ７六歩(77)\n**評価値=0\n   2 ３四歩(33)\n**評価値=200\n*出口 200\n"
        )
    );
    let summary = String::from_utf8(summary)?;
    assert!(summary.contains("残した線の数\t1\n"));
    assert!(summary.contains("ノード数 (初期局面を含む)\t3\n"));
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

#[test]
fn own_does_not_fall_back_to_a_lower_ranked_move() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let db = fixture(
        dir.path(),
        &[
            ("", &[("7g7f", 600), ("2g2f", 500)]),
            ("7g7f", &[("3c3d", -199)]),
        ],
    );
    let mut args = args(dir.path(), db);
    args.include_unexpanded_replies = true;
    let out = args.out.clone();
    let mut summary = Vec::new();
    run_to(args, &mut summary)?;
    assert_eq!(fs::read_to_string(out)?, HIRATE_HEADER);
    assert!(String::from_utf8(summary)?.contains("残した線の数\t0\n"));
    Ok(())
}

#[test]
fn rejects_oversize_output_without_creating_or_overwriting_it() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let db = fixture(dir.path(), &[("", &[("7g7f", 200)])]);
    let mut args = args(dir.path(), db);
    args.max_nodes = 1;
    let out = args.out.clone();
    let error = run_to(args, &mut Vec::new()).unwrap_err();
    assert!(error.to_string().contains("ノード数 2 (上限 1)、最長 1 手"));
    assert!(!out.exists());

    fs::write(&out, "old")?;
    let mut args = self::args(dir.path(), dir.path().join("fixture.db"));
    args.force = true;
    args.max_nodes = 1;
    assert!(run_to(args, &mut Vec::new()).is_err());
    assert_eq!(fs::read_to_string(out)?, "old");
    Ok(())
}

#[test]
fn limit_applies_to_the_longest_retained_line() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let mut blocks = Vec::new();
    let mut pos = hirate();
    let setup = ["7g7f", "3c3d", "8h7g", "2b3c"];
    for usi in setup {
        blocks.push((pos.to_sfen(), format!("{usi} none 0 0 1\n").into_bytes()));
        apply_usi_move(&mut pos, usi)?;
    }
    let black = [
        ("2h", "1h"),
        ("7i", "8h"),
        ("4i", "4h"),
        ("5i", "5h"),
        ("6i", "6h"),
    ];
    let white = [
        ("8b", "9b"),
        ("3a", "2b"),
        ("4a", "4b"),
        ("5a", "5b"),
        ("6a", "6b"),
    ];
    let gray = |i: usize| i ^ (i >> 1);
    for i in 0..=(MAX_PLY - setup.len()) {
        let pair = i / 2;
        let step = pair % 32;
        // 先手が 32 局面を一周する間、後手は 1 枚で往復し、周回の境目で別の駒を動かす。
        let (bit, is_home) = if i % 2 == 0 {
            let from = gray(step);
            let bit = (from ^ gray((step + 1) % 32)).trailing_zeros() as usize;
            (bit, from & (1 << bit) == 0)
        } else if step == 31 {
            let from = gray(pair / 32);
            let bit = (from ^ gray(pair / 32 + 1)).trailing_zeros() as usize;
            (bit + 1, from & (1 << bit) == 0)
        } else {
            (0, (pair / 32 + step).is_multiple_of(2))
        };
        let (home, away) = if i % 2 == 0 { black[bit] } else { white[bit] };
        let (from, to) = if is_home { (home, away) } else { (away, home) };
        let usi = format!("{from}{to}");
        let value = if i + setup.len() == MAX_PLY { 200 } else { 0 };
        blocks.push((pos.to_sfen(), format!("{usi} none {value} 0 1\n").into_bytes()));
        apply_usi_move(&mut pos, &usi)?;
    }

    let db = Book::open_on_the_fly(write_fixture(dir.path(), blocks)?, true)?;
    let tree = collect_tree(&db, "", Color::Black, 200, true)?;
    assert_eq!(tree.longest, 1025);
    let error = tree.check_limits(2000).unwrap_err();
    assert!(error.to_string().contains("最長 1025 手 (上限 1024)"));

    let empty = collect_tree(&db, "", Color::Black, 201, true)?;
    assert_eq!(empty.node_count(), 1);
    assert_eq!(empty.longest, 0);
    empty.check_limits(1)?;
    Ok(())
}

#[test]
fn rejects_unsorted_book_before_writing_output() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let db = dir.path().join("unsorted.db");
    let mut pos = hirate();
    let start = pos.to_sfen();
    apply_usi_move(&mut pos, "7g7f")?;
    let child = pos.to_sfen();
    assert!(strip_ply(&start) > strip_ply(&child));
    fs::write(&db, format!("{BOOK_HEADER}\nsfen {start}\n7g7f\nsfen {child}\n3c3d\n"))?;
    let args = args(dir.path(), db);
    let out = args.out.clone();
    let error = run_to(args, &mut Vec::new()).unwrap_err();
    assert!(format!("{error:#}").contains("book file is not sorted by SFEN"));
    assert!(!out.exists());
    Ok(())
}
