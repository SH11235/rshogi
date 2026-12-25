use super::super::master_table::{format_master, test_row};
use super::*;
use clap::Parser;
use tempfile::TempDir;

#[derive(Parser)]
struct Cli {
    #[command(flatten)]
    args: MainLineArgs,
}

/// 初期局面から `moves` を辿った局面に `role`・`evals` の行を置く。
fn row(moves: &[&str], mv: &str, role: &str, evals: &str) -> super::super::master_table::Row {
    let mut key = HIRATE_KEY.to_owned();
    for m in moves {
        key = child(&key, m).unwrap();
    }
    test_row(&[
        ("key", key),
        ("move", mv.into()),
        ("role", role.into()),
        ("evals", evals.into()),
    ])
}

fn run_with(dir: &TempDir, rows: &[super::super::master_table::Row], extra: &[&str]) -> String {
    let master = dir.path().join("moves.tsv");
    std::fs::write(&master, format_master(rows)).unwrap();
    let table = dir.path().join("line.tsv");
    let out = dir.path().join("line.jsonl");
    let mut argv = vec![
        "test".to_owned(),
        "--master".into(),
        master.display().to_string(),
        "--table".into(),
        table.display().to_string(),
        "--enqueue-out".into(),
        out.display().to_string(),
    ];
    argv.extend(extra.iter().map(|s| s.to_string()));
    let mut stdout = Vec::new();
    run_to(Cli::try_parse_from(argv).unwrap().args, &mut stdout).unwrap();
    String::from_utf8(stdout).unwrap()
}

fn lines(dir: &TempDir) -> Vec<Line> {
    std::fs::read_to_string(dir.path().join("line.jsonl"))
        .unwrap()
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect()
}

#[test]
fn missing_position_emits_bw_tree_and_black_view_values() {
    let d = TempDir::new().unwrap();
    let rows = [
        row(&[], "7g7f", "main", "30"),
        row(&[], "2g2f", "alt", "20"),
        row(&["7g7f"], "3c3d", "main", "-20"),
    ];
    let stdout = run_with(&d, &rows, &["--priority", "7", "--depth", "4"]);
    assert!(stdout.starts_with("2 手で切れる。理由: missing"), "{stdout}");
    assert!(stdout.contains("次は先手番"), "{stdout}");
    let table = std::fs::read_to_string(d.path().join("line.tsv")).unwrap();
    let cells: Vec<Vec<_>> = table.lines().map(|l| l.split('\t').collect()).collect();
    assert_eq!(cells[0], ["ply", "key", "move", "value_black", "reason"]);
    assert_eq!((cells[1][2], cells[1][3]), ("7g7f", "30"));
    assert_eq!((cells[2][2], cells[2][3]), ("3c3d", "20"));
    assert_eq!((cells[3][0], cells[3][4]), ("2", "missing"));
    let queued = lines(&d);
    assert_eq!(queued.len(), 1);
    let line = &queued[0];
    let key = child(&child(HIRATE_KEY, "7g7f").unwrap(), "3c3d").unwrap();
    assert_eq!(line.root, format!("sfen {key} 3"));
    assert_eq!((line.own.as_str(), line.depth, line.priority), ("bw", 4, 7));
    assert_eq!(line.memo.as_deref(), Some("main-line reason=missing moves=7g7f 3c3d"));
    assert_eq!(line.id, queue_id("mainline", 3, &key, "bw"));
}

#[test]
fn cycle_selects_best_black_alternative_only_inside_loop() {
    let d = TempDir::new().unwrap();
    let path = ["2g2f", "5a5b", "5i5h", "5b5a", "5h5i"];
    let mut rows: Vec<_> =
        (0..path.len()).map(|i| row(&path[..i], path[i], "main", "500")).collect();
    rows.extend([
        row(&[], "7g7f", "alt", "300"),
        row(&path[..1], "3c3d", "alt", "400"),
        row(&path[..2], "7g7f", "alt", "60,62"),
        row(&path[..4], "2f2e", "bench", "100,20"),
    ]);
    let stdout = run_with(&d, &rows, &["--priority", "0", "--opp-n", "3"]);
    let queued = lines(&d);
    assert_eq!(queued.len(), 1);
    let line = &queued[0];
    let key = start_path(&path[..2].join(" "), 5).unwrap().0;
    assert_eq!(line.root, format!("sfen {key} 3"));
    assert_eq!(line.id, queue_id("mainline-9d7463fc", 3, &key, "b"));
    assert_eq!((line.own.as_str(), line.depth, line.priority), ("b", 6, 0));
    assert_eq!(line.opts.opp_n, Some(3));
    assert_eq!(line.game, [["7g7f"]]);
    assert_eq!(
        line.memo.as_deref(),
        Some("main-line reason=cycle break=7g7f moves=2g2f 5a5b 5i5h 5b5a 5h5i")
    );
    assert!(stdout.contains(&format!("break=7g7f root={}", line.root)));
    let table = std::fs::read_to_string(d.path().join("line.tsv")).unwrap();
    assert!(table.ends_with("\t\t\tcycle\n"));
}

#[test]
fn cycle_excludes_shortcuts_to_another_position_in_loop_and_unscored_moves() {
    let d = TempDir::new().unwrap();
    let path = [
        "2h3h", "5a5b", "3h4h", "5b5a", "4h5h", "5a5b", "5h2h", "5b5a",
    ];
    let mut rows: Vec<_> = (0..path.len()).map(|i| row(&path[..i], path[i], "main", "")).collect();
    rows.extend([
        row(&[], "2h5h", "alt", "90"),
        row(&[], "7g7f", "bench", ""),
        row(&path[..6], "2g2f", "bench", "-20"),
    ]);
    run_with(&d, &rows, &[]);
    assert_eq!(lines(&d)[0].game, [["2g2f"]]);
}

#[test]
fn outputs_must_differ_from_inputs() {
    let d = TempDir::new().unwrap();
    let master = d.path().join("moves.tsv");
    std::fs::write(&master, format_master(&[row(&[], "7g7f", "main", "")])).unwrap();
    let m = master.display().to_string();
    for extra in [["--table", m.as_str()], ["--enqueue-out", m.as_str()]] {
        let argv = ["test", "--master", m.as_str()].into_iter().chain(extra);
        let args = Cli::try_parse_from(argv).unwrap().args;
        assert!(run_to(args, &mut Vec::new()).is_err());
    }
}

#[test]
fn exports_kif_with_direct_book_values_and_promotion() {
    use crate::book_db::BOOK_HEADER;
    use crate::kifu_publish::kif_convert::kif_to_csa;

    let d = TempDir::new().unwrap();
    let path = ["7g7f", "3c3d", "8h2b+", "3a2b", "2g2f"];
    let rows: Vec<_> = (2..path.len()).map(|i| row(&path[..i], path[i], "main", "9")).collect();
    let keys: Vec<_> = path
        .iter()
        .scan(HIRATE_KEY.to_owned(), |key, mv| {
            let next = child(key, mv).unwrap();
            Some(std::mem::replace(key, next))
        })
        .collect();
    let values = d.path().join("values.db");
    let flipped = rshogi_book::flipped_key(&format!("{} 3", keys[2])).unwrap();
    let flipped_move = rshogi_book::flip_usi_move(path[2]).unwrap();
    std::fs::write(
        &values,
        format!(
            "{BOOK_HEADER}\nsfen {} 99\n7g7f none 101 1 2\nsfen {} 88\n3c3d none -2147483648 1 2\nsfen {flipped}\n{flipped_move} none 999 1 2\nsfen {} 4\n8c8d none invalid 1 1\nsfen {} 5\n2g2f none 0 1 2\n",
            keys[0], keys[1], keys[3], keys[4],
        ),
    )
    .unwrap();
    let kif = d.path().join("line.kif");
    let args = ["--start-moves", "7g7f 3c3d", "--kif", kif.to_str().unwrap()];
    let mut with_values = args.to_vec();
    with_values.extend(["--values-db", values.to_str().unwrap()]);
    let stdout = run_with(&d, &rows, &with_values);
    assert!(stdout.contains(&format!("moves={}\n", path.join(" "))), "{stdout}");
    let text = std::fs::read_to_string(&kif).unwrap();
    assert_eq!(
        text,
        concat!(
            "手合割：平手\n先手：\n後手：\n手数----指手---------消費時間--\n",
            "   1 ７六歩(77)\n**評価値=101\n",
            "   2 ３四歩(33)\n**評価値=2147483648\n*ここから定跡の main\n",
            "   3 ２二角成(88)\n   4 同　銀(31)\n   5 ２六歩(27)\n**評価値=0\n",
            "   6 中断\n\nまで5手で中断\n",
        )
    );
    // CSA 変換に必要な対局情報を補い、中断は変換器が扱える終局行なしの形式にする。
    let for_csa = format!(
        "開始日時：2026/01/01 12:00:00\n{}",
        text.replace("先手：\n後手：\n", "先手：先手\n後手：後手\n")
            .strip_suffix("   6 中断\n\nまで5手で中断\n")
            .unwrap()
    );
    let csa = kif_to_csa(&for_csa).unwrap();
    let moves: Vec<_> = csa
        .lines()
        .filter(|line| line.starts_with(['+', '-']) && line.len() == 7)
        .collect();
    assert_eq!(moves, ["+7776FU", "-3334FU", "+8822UM", "-3122GI", "+2726FU"]);

    run_with(&d, &rows, &args);
    let without_values = std::fs::read_to_string(&kif).unwrap();
    assert!(!without_values.contains("**評価値"));
}
