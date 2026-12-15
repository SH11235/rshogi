use super::super::super::master_table::{Row, format_master};
use super::super::super::reply_graph::HIRATE_KEY;
use super::*;
use serde_json::{Value, json};

const MOVES: &[&str] = &[
    "7g7f", "3c3d", "2g2f", "8c8d", "2f2e", "8d8e", "6i7h", "4a3b", "5g5f", "5c5d",
];

fn args(dir: &Path) -> ExitDriftArgs {
    ExitDriftArgs {
        master: dir.join("moves.tsv"),
        schema: None,
        edition: "e1".into(),
        games: vec![dir.join("game.jsonl")],
        player: "mine".into(),
        exit_secs: 2,
        after: vec![2, 4],
        drift_book: 100,
        drift_eval: 0,
        drift_after: 4,
        table: dir.join("table.tsv"),
        summary: dir.join("summary.tsv"),
    }
}

/// `evals` は手数ごとの (手番側から見た評価値) で、値のある手は読み筋の先頭を実戦の手にする。
fn client(path: &Path, black: &str, evals: &[(usize, i64)], outcome: &str) -> Vec<Value> {
    let evals: Vec<_> = evals.iter().map(|(ply, cp)| (*ply, json!({"score_cp": cp}))).collect();
    client_with(path, black, &evals, outcome)
}

fn client_with(path: &Path, black: &str, evals: &[(usize, Value)], outcome: &str) -> Vec<Value> {
    let mut pos = position_from_sfen(&format!("{HIRATE_KEY} 1")).unwrap();
    let white = if black == "mine" { "other" } else { "mine" };
    let mut rows =
        vec![json!({"type":"meta","engine_cmd":{"label_black":black,"label_white":white}})];
    let mut moves = vec![];
    for (i, m) in MOVES.iter().enumerate() {
        let sfen = pos.to_sfen();
        let side = sfen.split_whitespace().nth(1).unwrap().to_owned();
        let eval = evals.iter().find(|(ply, _)| *ply == i + 1).map(|(_, score)| {
            let mut eval = score.clone();
            eval["pv"] = json!([m]);
            eval
        });
        let row = json!({"type":"move", "game_id":1, "ply":i+1, "side_to_move":side,
            "sfen_before":sfen, "move_usi":m, "eval":eval});
        moves.push(row.clone());
        rows.push(row);
        apply_usi_move(&mut pos, m).unwrap();
    }
    rows.push(json!({"type":"result","outcome":outcome}));
    std::fs::write(path, rows.iter().map(|r| format!("{r}\n")).collect::<String>()).unwrap();
    moves
}

/// `values` は手数ごとの (evals, value_kind)。`missing` の手数の行は置かない。
fn master(path: &Path, moves: &[Value], values: &[(usize, &str, &str)], missing: &[usize]) {
    let rows: Vec<_> = moves
        .iter()
        .enumerate()
        .filter(|(i, _)| !missing.contains(&(i + 1)))
        .map(|(i, m)| {
            let root = parse_root(&format!("sfen {}", m["sfen_before"].as_str().unwrap())).unwrap();
            let mut fields = vec![
                ("key", root.key),
                ("ply", root.ply.to_string()),
                ("move", m["move_usi"].as_str().unwrap().into()),
                ("role", "main".into()),
            ];
            if let Some((_, evals, kind)) = values.iter().find(|(ply, _, _)| *ply == i + 1) {
                fields.push(("evals", (*evals).into()));
                fields.push(("cond", "unknown".into()));
                fields.push(("value_kind", (*kind).into()));
            }
            Row::from_fields(&fields)
        })
        .collect();
    std::fs::write(path, format_master(&rows)).unwrap();
}

fn table(dir: &Path) -> Vec<Vec<String>> {
    std::fs::read_to_string(dir.join("table.tsv"))
        .unwrap()
        .lines()
        .map(|l| l.split('\t').map(str::to_owned).collect())
        .collect()
}

fn summary_row(dir: &Path, own: &str, class: &str, band: &str) -> BTreeMap<String, String> {
    let text = std::fs::read_to_string(dir.join("summary.tsv")).unwrap();
    let mut lines = text.lines();
    let header: Vec<_> = lines.next().unwrap().split('\t').collect();
    lines
        .map(|l| header.iter().map(|h| h.to_string()).zip(l.split('\t').map(str::to_owned)))
        .map(BTreeMap::from_iter)
        .find(|r| r["own"] == own && r["value_kind"] == class && r["book_band"] == band)
        .unwrap()
}

#[test]
fn black_exit_uses_last_book_move_value_and_flags_drift() {
    let dir = tempfile::tempdir().unwrap();
    let a = args(dir.path());
    let moves = client(&a.games[0], "mine", &[(5, 50), (7, 20), (9, -10)], "white_win");
    master(&a.master, &moves, &[(3, "120", "tree:6")], &[5, 6, 7, 8, 9, 10]);
    run(a).unwrap();
    let t = table(dir.path());
    assert_eq!(
        t[0].join(","),
        "edition,game,own,outcome,plies,exit_ply,exit_move,exit_kind,book_ply,book_move,\
         book_value,book_kind,eval_0,eval_2,eval_4,drift"
    );
    assert_eq!(
        t[1].join(","),
        "e1,game,b,white_win,10,5,2f2e,end,3,2g2f,120,tree:6,50,20,-10,yes"
    );
    let s = summary_row(dir.path(), "b", "tree", "+50..+149");
    assert_eq!(s["games"], "1");
    assert_eq!(s["drift_base"], "1");
    assert_eq!(s["drift"], "1");
    assert_eq!(s["eval_4_mean"], "-10.0");
    assert_eq!(s["white_win"], "1");
    assert_eq!(summary_row(dir.path(), "all", "all", "all")["drift"], "1");
}

#[test]
fn white_values_are_written_from_black_view() {
    let dir = tempfile::tempdir().unwrap();
    let mut a = args(dir.path());
    a.after = vec![2, 6];
    a.drift_after = 6;
    // 後手の手番の値は手番側から見た値なので、先手から見た値は符号が逆になる。
    let moves = client(&a.games[0], "other", &[(6, -40), (8, 30), (10, -20)], "black_win");
    master(&a.master, &moves, &[(4, "130", "single")], &[6, 7, 8, 9, 10]);
    run(a).unwrap();
    let t = table(dir.path());
    // 出口 6 手目の 6 手後の後手の手は無いので空。後手の定跡の値 -130 は下限 100 を越える。
    assert_eq!(t[1].join(","), "e1,game,w,black_win,10,6,8d8e,end,4,8c8d,-130,single,40,-30,,");
    let s = summary_row(dir.path(), "w", "single", "-149..-50");
    assert_eq!(s["games"], "1");
    assert_eq!(s["drift_base"], "1");
    assert_eq!(s["drift_judged"], "0");
    assert_eq!(s["eval_6_ended"], "1");
    assert_eq!(s["eval_2_mean"], "-30.0");
}

#[test]
fn opponent_leaving_book_missing_rows_and_no_exit_are_counted() {
    let dir = tempfile::tempdir().unwrap();
    let a = args(dir.path());
    let moves = client(&a.games[0], "mine", &[(5, 50)], "draw");
    master(&a.master, &moves, &[], &[3, 4]);
    run(a).unwrap();
    let t = table(dir.path());
    assert_eq!(t[1][7], "opp-off");
    assert_eq!(t[1][11], "no-row");
    assert_eq!(t[1][15], "");
    // 9 手目には評価値が無い (読み筋も無い) ので、手は残るが値は空。
    assert_eq!(t[1][14], "");
    let s = summary_row(dir.path(), "b", "no-row", "none");
    assert_eq!(s["eval_4_n"], "0");
    assert_eq!(s["eval_4_ended"], "0");
    assert_eq!(s["other"], "1");

    let dir = tempfile::tempdir().unwrap();
    let a = args(dir.path());
    let moves = client(&a.games[0], "mine", &[], "black_win");
    master(&a.master, &moves, &[], &[]);
    run(a).unwrap();
    let t = table(dir.path());
    assert_eq!(t[1].len(), t[0].len());
    assert_eq!(t[1][7], "no-exit");
    assert_eq!(summary_row(dir.path(), "b", "no-exit", "none")["games"], "1");
}

#[test]
fn output_is_identical_across_runs_and_rejects_bad_offsets() {
    let dir = tempfile::tempdir().unwrap();
    let a = args(dir.path());
    let moves = client(&a.games[0], "mine", &[(5, 50), (9, -10)], "white_win");
    master(&a.master, &moves, &[(3, "120", "tree:6")], &[5]);
    let read = |name: &str| std::fs::read(dir.path().join(name)).unwrap();
    run(args(dir.path())).unwrap();
    let first = (read("table.tsv"), read("summary.tsv"));
    run(args(dir.path())).unwrap();
    assert_eq!(first, (read("table.tsv"), read("summary.tsv")));

    let mut bad = args(dir.path());
    bad.drift_after = 6;
    assert!(run(bad).is_err());
    let mut bad = args(dir.path());
    bad.after = vec![4, 2];
    assert!(run(bad).is_err());
    let mut bad = args(dir.path());
    bad.after = vec![4, u32::MAX];
    assert!(run(bad).is_err());
}

#[test]
fn mate_scores_are_written_as_marks_and_clamped_in_means() {
    let dir = tempfile::tempdir().unwrap();
    let a = args(dir.path());
    let evals = [(5, json!({"score_cp": 30})), (9, json!({"score_mate": 3}))];
    let moves = client_with(&a.games[0], "mine", &evals, "black_win");
    master(&a.master, &moves, &[(3, "40", "single")], &[5]);
    run(a).unwrap();
    assert_eq!(table(dir.path())[1][14], "+mate");
    let s = summary_row(dir.path(), "b", "single", "-49..+49");
    assert_eq!(s["eval_4_mean"], format!("{MEAN_CLAMP}.0"));
}
