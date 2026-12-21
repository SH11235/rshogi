use super::super::super::master_table::format_master;
use super::*;

const LINE: &[&str] = &[
    "7g7f", "3c3d", "2g2f", "8c8d", "2f2e", "8d8e", "6i7h", "4a3b",
];

/// 平手から `moves` を指した CSA。`evals` は手ごとの `'**` の値 (先手から見た値)、`end` は終局の行。
fn csa(moves: &[&str], evals: &[Option<i64>], times: &[u32], end: &str, header: &str) -> String {
    let mut pos = rshogi_csa::parse_csa_full("PI\n+\n").unwrap().0;
    let mut text = format!("V2.2\nN+black\nN-white\n{header}PI\n+\n");
    for (i, m) in moves.iter().enumerate() {
        let mv = rshogi_csa::usi_move_to_csa(m, &pos).unwrap();
        text.push_str(&format!("{mv}\nT{}\n", times.get(i).copied().unwrap_or(5)));
        if let Some(Some(e)) = evals.get(i) {
            text.push_str(&format!("'** {e}\n"));
        }
        pos.apply_csa_move(&mv).unwrap();
    }
    text.push_str(end);
    text.push('\n');
    text
}

/// 先手の main を 7g7f・2g2f・2f2e、後手の main を 3c3d・8c8d とする元データ。値は手番側から見た値。
fn master(path: &Path) {
    master_with(path, &[]);
}

/// `master` の線の後に `extra` の main を続けた元データ。
fn master_with(path: &Path, extra: &[(&str, &str)]) {
    let mut rows = vec![];
    let mut key = HIRATE_KEY.to_owned();
    let base = [
        ("7g7f", "60"),
        ("3c3d", "-40"),
        ("2g2f", "70"),
        ("8c8d", "20"),
        ("2f2e", "80"),
    ];
    for (i, (mv, eval)) in base.iter().chain(extra).enumerate() {
        rows.push(Row::from_fields(&[
            ("key", key.clone()),
            ("ply", (i + 1).to_string()),
            ("move", (*mv).into()),
            ("role", "main".into()),
            ("evals", (*eval).into()),
            ("cond", "unknown".into()),
            ("value_kind", "tree:3".into()),
        ]));
        key = child(&key, mv).unwrap();
    }
    std::fs::write(path, format_master(&rows)).unwrap();
}

fn args(dir: &Path) -> GameExitsArgs {
    GameExitsArgs {
        master: dir.join("moves.tsv"),
        schema: None,
        csa_dirs: vec![("fg".into(), dir.join("fg"))],
        from: None,
        to: None,
        min_rates: vec![],
        rates: vec![],
        own_players: vec![],
        target_black: 50,
        target_white: 80,
        draw_value_black: -70,
        draw_value_white: 70,
        instant_secs: 1,
        prep_run: 1,
        prep_gap: 10,
        after: vec![2],
        table: dir.join("exits.tsv"),
        summary: dir.join("summary.tsv"),
    }
}

fn table(path: &Path) -> Vec<BTreeMap<String, String>> {
    let text = std::fs::read_to_string(path).unwrap();
    let mut lines = text.lines();
    let header: Vec<_> = lines.next().unwrap().split('\t').collect();
    lines
        .map(|l| {
            header
                .iter()
                .zip(l.split('\t'))
                .map(|(h, v)| (h.to_string(), v.to_string()))
                .collect()
        })
        .collect()
}

#[test]
fn exits_count_games_and_wrong_outcomes() {
    let dir = tempfile::tempdir().unwrap();
    master(&dir.path().join("moves.tsv"));
    std::fs::create_dir_all(dir.path().join("fg/2026/12")).unwrap();
    // 先手が main どおりに指して 7 手目の出口に着き、後手が即指しを 1 手続け、先手が負けた局 (先手の値 +80 なので誤り)。
    // 後手の側では 6 手目の出口に着き、後手の値 −20 (後手から見て +20) で後手が勝った局。
    let evals = [
        None,
        None,
        None,
        None,
        Some(30),
        Some(10),
        Some(-50),
        Some(-90),
    ];
    std::fs::write(
        dir.path().join("fg/2026/12/a+b+20261201000000.csa"),
        csa(LINE, &evals, &[5, 5, 5, 5, 3, 0, 4, 1], "%TORYO", ""),
    )
    .unwrap();
    // 先手が 3 手目で main を外れた局は先手の側では数えない。
    std::fs::write(
        dir.path().join("fg/2026/12/c+d+20261202000000.csa"),
        csa(&["7g7f", "3c3d", "6g6f", "8c8d"], &[], &[], "%TORYO", ""),
    )
    .unwrap();
    let a = args(dir.path());
    run(a).unwrap();
    let rows = table(&dir.path().join("exits.tsv"));
    let b = rows.iter().find(|r| r["side"] == "b").unwrap();
    assert_eq!(b["ply"], "7");
    assert_eq!(b["games"], "1");
    assert_eq!(b["book_ply"], "5");
    assert_eq!(b["book_value"], "+80");
    assert_eq!(b["target_miss"], "no");
    assert_eq!(b["score"], "0.00");
    assert_eq!((b["wins"].as_str(), b["draws"].as_str(), b["losses"].as_str()), ("0", "0", "1"));
    assert_eq!(b["miss_loss"], "1");
    assert_eq!(b["miss_games"], "fg:a+b+20261201000000.csa@7");
    assert_eq!(b["eval_0"], "-70");
    assert_eq!(b["eval_2"], "");
    assert_eq!(b["opp_run_max"], "1");
    assert_eq!(b["opp_run_long"], "1");
    // 後手は即指しのまま終局したので、速指しのエンジンと見て定跡の続きには数えない。
    assert_eq!(b["prep_games"], "");
    // --prep-run 0 でも数えない。
    let mut zero = args(dir.path());
    zero.prep_run = 0;
    run(zero).unwrap();
    let rows = table(&dir.path().join("exits.tsv"));
    let b0 = rows.iter().find(|r| r["side"] == "b").unwrap();
    assert_eq!((b0["opp_book_games"].as_str(), b0["prep_games"].as_str()), ("0", ""));
    assert_eq!(b["opp_off_book"], "1");
    assert_eq!(b["moves"], "7g7f 3c3d 2g2f 8c8d 2f2e 8d8e");
    assert_eq!(b["moves_ja"], "1▲７六歩 2△３四歩 3▲２六歩 4△８四歩 5▲２五歩 6△８五歩");
    let w: Vec<_> = rows.iter().filter(|r| r["side"] == "w").collect();
    assert_eq!(w.len(), 2, "後手の側は両局とも出口に着く");
    let w1 = w.iter().find(|r| r["ply"] == "6").unwrap();
    assert_eq!(w1["book_value"], "-20");
    assert_eq!(w1["score"], "1.00");
    assert_eq!(
        (w1["wins"].as_str(), w1["draws"].as_str(), w1["losses"].as_str()),
        ("1", "0", "0")
    );
    assert_eq!(w1["miss_loss"], "0");
    assert_eq!(w1["prep_games"], "");
    assert_eq!(w1["eval_0"], "-20");
    assert_eq!(w1["eval_2"], "-90");
    assert!(w.iter().any(|r| r["ply"] == "4"), "6g6f の後で後手の定跡が切れる");
    let summary = table(&dir.path().join("summary.tsv"));
    assert_eq!(summary[0]["side"], "b");
    assert_eq!(summary[0]["games"], "2");
    assert_eq!(summary[0]["reached_exit"], "1");
    assert_eq!(summary[0]["left_main"], "1");
}

#[test]
fn rates_and_dates_select_games() {
    let dir = tempfile::tempdir().unwrap();
    master(&dir.path().join("moves.tsv"));
    std::fs::create_dir_all(dir.path().join("fg")).unwrap();
    let rated = "'rating:black+h1:white+h2\n";
    std::fs::write(
        dir.path().join("fg/x+20261201000000.csa"),
        csa(LINE, &[], &[], "%TORYO", rated),
    )
    .unwrap();
    std::fs::write(
        dir.path().join("fg/y+20261202000000.csa"),
        csa(LINE, &[], &[], "%TORYO", rated),
    )
    .unwrap();
    std::fs::write(
        dir.path().join("fg/z+20261130000000.csa"),
        csa(LINE, &[], &[], "%TORYO", rated),
    )
    .unwrap();
    std::fs::write(dir.path().join("rates.tsv"), "black+h1\t1600\nwhite\t1400\n").unwrap();
    let mut a = args(dir.path());
    a.from = Some("20261201".into());
    a.min_rates = vec![("fg".into(), 1500.0)];
    a.rates = vec![("fg".into(), dir.path().join("rates.tsv"))];
    run(a).unwrap();
    // 後手のレートが下限に届かないので全局を除く。
    assert!(table(&dir.path().join("exits.tsv")).is_empty());

    std::fs::write(dir.path().join("rates.tsv"), "black+h1\t1600\nwhite+h2\t1500\n").unwrap();
    let mut a = args(dir.path());
    a.from = Some("20261201".into());
    a.min_rates = vec![("fg".into(), 1500.0)];
    a.rates = vec![("fg".into(), dir.path().join("rates.tsv"))];
    run(a).unwrap();
    let rows = table(&dir.path().join("exits.tsv"));
    let b = rows.iter().find(|r| r["side"] == "b").unwrap();
    assert_eq!(b["games"], "2", "11-30 の局は期間の外");
}

#[test]
fn rejoining_main_by_transposition_continues() {
    let dir = tempfile::tempdir().unwrap();
    master(&dir.path().join("moves.tsv"));
    std::fs::create_dir_all(dir.path().join("fg")).unwrap();
    // 2g2f と 7g7f の順を入れ替えても、4 手目の後に main の線の局面に戻る。
    let moves = ["2g2f", "3c3d", "7g7f", "8c8d", "2f2e", "8d8e"];
    std::fs::write(dir.path().join("fg/t+20261201000000.csa"), csa(&moves, &[], &[], "%TORYO", ""))
        .unwrap();
    run(args(dir.path())).unwrap();
    let rows = table(&dir.path().join("exits.tsv"));
    let b = rows.iter().find(|r| r["side"] == "b").unwrap();
    assert_eq!(b["ply"], "7", "4 手目の後に main の線の局面へ戻って辿り直す");
    assert_eq!(b["book_ply"], "5");
    let w = rows.iter().find(|r| r["side"] == "w").unwrap();
    assert_eq!(w["ply"], "2", "1 手目の 2g2f が元データに無い");
    let summary = table(&dir.path().join("summary.tsv"));
    assert_eq!(summary[0]["rejoined"], "1");
}

#[test]
fn rejoining_directly_at_an_exit_is_judged_by_the_exit_value() {
    let dir = tempfile::tempdir().unwrap();
    // 後手の 8d8e も元データにあり、その後の先手の局面 (出口) へ相手の定跡の手で着く。
    master_with(&dir.path().join("moves.tsv"), &[("8d8e", "10")]);
    std::fs::create_dir_all(dir.path().join("fg")).unwrap();
    // main の線で 7 手目の出口に着いた局と、main を外れたまま手順前後で同じ出口に着いて負けた局。
    let line = ["7g7f", "3c3d", "2g2f", "8c8d", "2f2e", "8d8e"];
    let swapped = ["2g2f", "8c8d", "2f2e", "3c3d", "7g7f", "8d8e"];
    std::fs::write(dir.path().join("fg/b+20261202000000.csa"), csa(&line, &[], &[], "%KACHI", ""))
        .unwrap();
    std::fs::write(
        dir.path().join("fg/a+20261201000000.csa"),
        csa(&swapped, &[], &[], "%TORYO", ""),
    )
    .unwrap();
    run(args(dir.path())).unwrap();
    let rows = table(&dir.path().join("exits.tsv"));
    let b = rows.iter().find(|r| r["side"] == "b" && r["ply"] == "7").unwrap();
    assert_eq!(b["games"], "2");
    assert_eq!(b["book_value"], "+80");
    assert_eq!(
        b["miss_loss"], "1",
        "合流した局は、元データで出口の手前の main の値 +80 で判定する"
    );
    assert_eq!(b["miss_games"], "fg:a+20261201000000.csa@7");
}

#[test]
fn csa_variants_are_read_or_skipped_per_game() {
    let dir = tempfile::tempdir().unwrap();
    master(&dir.path().join("moves.tsv"));
    std::fs::create_dir_all(dir.path().join("fg")).unwrap();
    // 終局の行の消費時間と、指し手と同じ行の評価値。
    let mut text = csa(LINE, &[], &[], "%TORYO,T0", "");
    text = text.replacen("-8485FU\nT5\n", "-8485FU,T5,'** -30 +6978KI\n", 1);
    std::fs::write(dir.path().join("fg/a+20261201000000.csa"), text).unwrap();
    // 中断を summary で勝敗にしている局は使わない。
    let abnormal = csa(LINE, &[], &[], "%CHUDAN\n'summary:abnormal:black win:white lose", "");
    std::fs::write(dir.path().join("fg/b+20261202000000.csa"), abnormal).unwrap();
    // 指せない手を含む局は、その局だけを除く。
    let illegal = "V2.2\nPI\n+\n+7776FU\n+2726FU\n%TORYO\n";
    std::fs::write(dir.path().join("fg/c+20261203000000.csa"), illegal).unwrap();
    run(args(dir.path())).unwrap();
    let rows = table(&dir.path().join("exits.tsv"));
    let w = rows.iter().find(|r| r["side"] == "w" && r["ply"] == "6").unwrap();
    assert_eq!(w["games"], "1");
    assert_eq!(w["score"], "1.00");
    assert_eq!(w["eval_0"], "-30", "指し手と同じ行の評価値");
    let summary = table(&dir.path().join("summary.tsv"));
    assert_eq!(summary[0]["games"], "1");
}

#[test]
fn rejects_output_inside_the_archive_and_unknown_rates() {
    let dir = tempfile::tempdir().unwrap();
    master(&dir.path().join("moves.tsv"));
    std::fs::create_dir_all(dir.path().join("fg")).unwrap();
    std::fs::write(dir.path().join("fg/a+20261201000000.csa"), csa(LINE, &[], &[], "%TORYO", ""))
        .unwrap();
    let mut a = args(dir.path());
    a.table = dir.path().join("fg/a+20261201000000.csa");
    assert!(run(a).is_err());
    assert!(
        std::fs::read_to_string(dir.path().join("fg/a+20261201000000.csa"))
            .unwrap()
            .starts_with("V2.2")
    );

    std::fs::write(dir.path().join("rates.tsv"), "black\tNaN\nwhite\t4000\n").unwrap();
    let mut a = args(dir.path());
    a.min_rates = vec![("fg".into(), 3800.0)];
    a.rates = vec![("fg".into(), dir.path().join("rates.tsv"))];
    run(a).unwrap();
    assert!(
        table(&dir.path().join("exits.tsv")).is_empty(),
        "数でないレートは下限に届かない"
    );
}

#[test]
fn joined_games_use_the_main_before_the_exit_in_the_book() {
    let dir = tempfile::tempdir().unwrap();
    master_with(&dir.path().join("moves.tsv"), &[("8d8e", "10")]);
    // 2f2e の値をマイナスにする。合流した負けの局は誤りに数えず、main で着いた勝ちの局を逆の誤りに数える。
    let path = dir.path().join("moves.tsv");
    let text = std::fs::read_to_string(&path).unwrap();
    let changed = text.replace("\t2f2e\tmain\t\t80\t", "\t2f2e\tmain\t\t-80\t");
    assert_ne!(text, changed);
    std::fs::write(&path, changed).unwrap();
    std::fs::create_dir_all(dir.path().join("fg")).unwrap();
    let line = ["7g7f", "3c3d", "2g2f", "8c8d", "2f2e", "8d8e"];
    let swapped = ["2g2f", "8c8d", "2f2e", "3c3d", "7g7f", "8d8e"];
    std::fs::write(
        dir.path().join("fg/a+20261201000000.csa"),
        csa(&swapped, &[], &[], "%TORYO", ""),
    )
    .unwrap();
    std::fs::write(dir.path().join("fg/b+20261202000000.csa"), csa(&line, &[], &[], "%KACHI", ""))
        .unwrap();
    run(args(dir.path())).unwrap();
    let rows = table(&dir.path().join("exits.tsv"));
    let b = rows.iter().find(|r| r["side"] == "b" && r["ply"] == "7").unwrap();
    assert_eq!(b["book_value"], "-80");
    assert_eq!(b["miss_loss"], "0");
    assert_eq!(b["miss_win"], "1");
}

#[test]
fn draws_are_judged_against_the_draw_value_of_each_side() {
    let dir = tempfile::tempdir().unwrap();
    master(&dir.path().join("moves.tsv"));
    std::fs::create_dir_all(dir.path().join("fg")).unwrap();
    std::fs::write(
        dir.path().join("fg/a+20261201000000.csa"),
        csa(LINE, &[], &[], "%SENNICHITE", ""),
    )
    .unwrap();
    run(args(dir.path())).unwrap();
    let rows = table(&dir.path().join("exits.tsv"));
    // 先手は +80 の線で千日手 (先手の千日手の値 −70 より先手に良い) なので誤り。
    let b = rows.iter().find(|r| r["side"] == "b").unwrap();
    assert_eq!(b["miss_draw"], "1");
    assert_eq!((b["wins"].as_str(), b["draws"].as_str(), b["losses"].as_str()), ("0", "1", "0"));
    // 後手は −20 (後手から見て +20) の線で千日手 (後手の千日手の値 +70 より悪い) なので誤りではない。
    let w = rows.iter().find(|r| r["side"] == "w").unwrap();
    assert_eq!(w["miss_draw"], "0");
}

#[test]
fn joined_only_exit_takes_the_value_from_the_book() {
    let dir = tempfile::tempdir().unwrap();
    master_with(&dir.path().join("moves.tsv"), &[("8d8e", "10")]);
    // 2f2e の行の手数を空にする。main で着く局が無い出口でも、値は元データの手前の main から取り、手数は空欄にする。
    let path = dir.path().join("moves.tsv");
    let text = std::fs::read_to_string(&path).unwrap();
    let changed: String = text
        .lines()
        .map(|l| {
            let mut f: Vec<&str> = l.split('\t').collect();
            if f.get(2) == Some(&"2f2e") {
                f[1] = "";
            }
            f.join("\t") + "\n"
        })
        .collect();
    assert_ne!(text, changed);
    std::fs::write(&path, changed).unwrap();
    std::fs::create_dir_all(dir.path().join("fg")).unwrap();
    let swapped = ["2g2f", "8c8d", "2f2e", "3c3d", "7g7f", "8d8e"];
    std::fs::write(
        dir.path().join("fg/a+20261201000000.csa"),
        csa(&swapped, &[], &[], "%TORYO", ""),
    )
    .unwrap();
    run(args(dir.path())).unwrap();
    let rows = table(&dir.path().join("exits.tsv"));
    let b = rows.iter().find(|r| r["side"] == "b" && r["ply"] == "7").unwrap();
    assert_eq!(b["book_value"], "+80");
    assert_eq!(b["book_move"], "2f2e");
    assert_eq!(b["book_ply"], "");
    assert_eq!(b["miss_loss"], "1");
}

#[test]
fn prep_games_list_longer_instant_runs_first() {
    let dir = tempfile::tempdir().unwrap();
    master(&dir.path().join("moves.tsv"));
    std::fs::create_dir_all(dir.path().join("fg")).unwrap();
    let line = [
        "7g7f", "3c3d", "2g2f", "8c8d", "2f2e", "8d8e", "6i7h", "4a3b", "3i3h", "7a6b", "5g5f",
        "5c5d", "9g9f", "9c9d", "1g1f", "1c1d", "3g3f", "7c7d", "1f1e", "7d7e",
    ];
    // 先手の 7 手目の出口の後に、後手 (8・10・12・14 手目) が即指しを何手続けたか。16 手目からは考える。
    // 出口の局面 (7 手目の前) の評価値。d には無い。
    let evals = [Some(50), Some(-20), Some(100), None];
    for ((name, run), eval) in [("a", 2), ("b", 4), ("c", 4), ("d", 1)].into_iter().zip(evals) {
        let times: Vec<u32> = (0..line.len())
            .map(|i| {
                if i % 2 == 1 && i >= 7 && (i - 7) / 2 < run {
                    0
                } else {
                    5
                }
            })
            .collect();
        std::fs::write(
            dir.path().join(format!("fg/{name}+x+20261201000000.csa")),
            csa(&line, &[None, None, None, None, None, None, eval], &times, "%TORYO", ""),
        )
        .unwrap();
    }
    let mut a = args(dir.path());
    a.prep_run = 2;
    run(a).unwrap();
    let rows = table(&dir.path().join("exits.tsv"));
    let b = rows.iter().find(|r| r["side"] == "b").unwrap();
    assert_eq!(b["opp_run_long"], "3");
    assert_eq!(b["opp_run_max"], "4");
    assert_eq!(
        b["prep_games"],
        "fg:b+x+20261201000000.csa@7,fg:c+x+20261201000000.csa@7,fg:a+x+20261201000000.csa@7"
    );
    assert_eq!(b["opp_book_reach"], "4");
    assert_eq!(b["opp_book_games"], "3");
    assert_eq!(
        b["best_games"],
        "fg:c+x+20261201000000.csa@7,fg:a+x+20261201000000.csa@7,fg:b+x+20261201000000.csa@7"
    );
}

/// 相手の手の消費時間だけを並べた列から、自分の手を挟んだ `times` を作る (相手の最初の手が添字 0)。
fn opp_times(opp: &[Option<u32>]) -> Vec<Option<u32>> {
    opp.iter().flat_map(|&t| [t, Some(5)]).collect()
}

#[test]
fn book_chain_joins_runs_after_thinking() {
    let s = |v: &[u32]| opp_times(&v.iter().map(|&t| Some(t)).collect::<Vec<_>>());
    // 出口の直後の 2 手と、2 手考えてから合流した 3 手をつなぐ。
    assert_eq!(book_chain(&s(&[0, 0, 5, 5, 0, 0, 0, 5]), 0, 1, 10), (7, 5));
    // 合流の後の即指しが 1 手だけなら、予想手が当たっただけとみなしてつながない。
    assert_eq!(book_chain(&s(&[0, 5, 0, 5, 5]), 0, 1, 10), (1, 1));
    // 考えた手が gap を超えたら、その先の即指しはつながない。
    assert_eq!(book_chain(&s(&[0, 5, 5, 5, 0, 0, 0]), 0, 1, 2), (1, 1));
    // 出口の直後に考えても、gap 以内に合流すれば数える。
    assert_eq!(book_chain(&s(&[5, 0, 0, 0, 5]), 0, 1, 10), (4, 3));
    // 間の 1 手の即指しは、即指しでない手の数に入れない (即指しでない手は 2 手なので gap 2 でつなぐ)。
    assert_eq!(book_chain(&s(&[0, 0, 0, 5, 0, 5, 0, 0, 0, 5]), 0, 1, 2), (9, 6));
    // 消費時間の無い手は即指しとみなさない。
    assert_eq!(book_chain(&opp_times(&[None, Some(0)]), 0, 1, 10), (0, 0));
    // 出口の後に考えた手が 4 分の 1 に満たなければ、速指しのエンジンと見て数えない。
    assert_eq!(book_chain(&s(&[0, 0, 0, 0, 0, 0]), 0, 1, 10), (0, 0));
    assert_eq!(book_chain(&s(&[0, 0, 0, 0, 0, 0, 0, 5, 0]), 0, 1, 10), (0, 0));
}

#[test]
fn fractional_seconds_are_truncated() {
    assert_eq!(whole_seconds("T0.058"), "T0");
    assert_eq!(whole_seconds("T12.5"), "T12");
    assert_eq!(whole_seconds("+7776FU,T1.9,'** 30"), "+7776FU,T1,'** 30");
    assert_eq!(whole_seconds("T3"), "T3");
    assert_eq!(whole_seconds("'T0.5 のコメント"), "'T0.5 のコメント");
    assert_eq!(whole_seconds("+7776FU,T1.9,'x,T0.5"), "+7776FU,T1,'x,T0.5");
    assert_eq!(whole_seconds("T12."), "T12.");
}
