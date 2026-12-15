use super::super::super::reply_graph::HIRATE_KEY;
use super::*;
use serde_json::{Value, json};

const MOVES: &[&str] = &[
    "7g7f", "3c3d", "2g2f", "8c8d", "2f2e", "8d8e", "6i7h", "4a3b", "5g5f", "5c5d",
];

fn args(dir: &Path) -> GameReadsArgs {
    GameReadsArgs {
        games: vec![dir.join("game.jsonl")],
        player: "mine".into(),
        engine_sha256: "ab".repeat(32),
        content_sha256: vec![format!("EvalFile={}", "cd".repeat(32))],
        ignore_options: vec!["BookFile".into()],
        implicit_spsa_sha256: Some("absent".into()),
        min_nodes: 1000,
        schema: None,
        out: dir.join("reads.jsonl"),
        conditions_out: dir.join("conditions_add.tsv"),
    }
}

fn options() -> Vec<&'static str> {
    vec![
        "Threads=8",
        "USI_Hash=256",
        "EvalFile=/remote/eval.bin",
        "BookFile=book.db",
        "DrawValueBlack=-70",
        "DrawValueWhite=70",
    ]
}

/// `evals` は手数ごとの eval の JSON。`black` が先手の対局者名。
fn client(path: &Path, black: &str, options: &[&str], evals: &[(usize, Value)]) {
    let mut pos = position_from_sfen(&format!("{HIRATE_KEY} 1")).unwrap();
    let white = if black == "mine" { "other" } else { "mine" };
    let (ob, ow): (&[&str], &[&str]) = if black == "mine" {
        (options, &[])
    } else {
        (&[], options)
    };
    let mut rows = vec![
        json!({"type":"meta","engine_cmd":{"label_black":black,"label_white":white,
        "usi_options_black":ob,"usi_options_white":ow}}),
    ];
    for (i, m) in MOVES.iter().enumerate() {
        let sfen = pos.to_sfen();
        let side = sfen.split_whitespace().nth(1).unwrap().to_owned();
        let eval = evals.iter().find(|(ply, _)| *ply == i + 1).map(|(_, e)| e.clone());
        rows.push(json!({"type":"move", "game_id":1, "ply":i+1, "side_to_move":side,
            "sfen_before":sfen, "move_usi":m, "eval":eval}));
        apply_usi_move(&mut pos, m).unwrap();
    }
    rows.push(json!({"type":"result","outcome":"black_win"}));
    std::fs::write(path, rows.iter().map(|r| format!("{r}\n")).collect::<String>()).unwrap();
}

fn eval(mv: &str, score: Value, nodes: u64) -> Value {
    let mut e = json!({"depth": 30, "nodes": nodes, "time_ms": 1500, "pv": [mv, "8c8d"]});
    for (k, v) in score.as_object().unwrap() {
        e[k] = v.clone();
    }
    e
}

fn records(path: &Path) -> Vec<Record> {
    std::fs::read_to_string(path)
        .unwrap()
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect()
}

#[test]
fn deep_exact_reads_of_the_player_become_time_condition_records() {
    let dir = tempfile::tempdir().unwrap();
    let a = args(dir.path());
    client(
        &a.games[0],
        "mine",
        &options(),
        &[
            (1, eval("7g7f", json!({"score_cp": 40}), 5000)),
            (2, eval("3c3d", json!({"score_cp": -10}), 5000)),
            (3, eval("2g2f", json!({"score_cp": 30, "score_bound": "lower"}), 5000)),
            (5, eval("2f2e", json!({"score_cp": 30}), 10)),
            (7, eval("5g5f", json!({"score_cp": 30}), 5000)),
            (9, eval("5g5f", json!({"score_mate": 3}), 5000)),
        ],
    );
    run(a).unwrap();
    let rs = records(&dir.path().join("reads.jsonl"));
    assert_eq!(rs.len(), 2);
    let mut validity = Validity::default();
    for r in &rs {
        assert!(validity.valid(r).unwrap());
        assert_eq!(r.settings.stop, Stop::Time);
        assert_eq!(r.settings.nodes, 0);
        assert_eq!(r.settings.options["MultiPV"], "1");
        assert!(!r.settings.options.contains_key("BookFile"));
        assert_eq!(r.settings.content_sha256["EvalFile"], "cd".repeat(32));
        assert_eq!(r.reading.threads, 8);
        assert_eq!(r.reading.nodes, Some(5000));
        assert!(r.reading.tag.starts_with("game:"));
    }
    assert_eq!((rs[0].reading.ply, rs[0].reading.multipv[0].cp), (1, 40));
    assert_eq!(rs[1].reading.multipv[0].mv, "5g5f");
    assert_eq!(rs[1].reading.multipv[0].cp, 29997);
    let fp = &rs[0].settings.fingerprint;
    let text = std::fs::read_to_string(dir.path().join("conditions_add.tsv")).unwrap();
    let lines: Vec<_> = text.lines().collect();
    assert_eq!(lines[0], schema::CONDITIONS);
    assert_eq!(lines.len(), 2);
    let row: Vec<_> = lines[1].split('\t').collect();
    assert_eq!(row[0], format!("game-{}", &fp[..8]));
    assert_eq!((row[1], row[2], row[4], row[7]), (fp.as_str(), "time", "8", "-70"));
}

#[test]
fn white_player_keeps_side_to_move_scores_and_known_conditions_are_not_repeated() {
    let dir = tempfile::tempdir().unwrap();
    let a = args(dir.path());
    client(
        &a.games[0],
        "other",
        &options(),
        &[(2, eval("3c3d", json!({"score_cp": -25}), 2000))],
    );
    run(a).unwrap();
    let rs = records(&dir.path().join("reads.jsonl"));
    assert_eq!((rs.len(), rs[0].reading.ply, rs[0].reading.multipv[0].cp), (1, 2, -25));

    let schema_dir = dir.path().join("schema");
    std::fs::create_dir(&schema_dir).unwrap();
    let added = std::fs::read_to_string(dir.path().join("conditions_add.tsv")).unwrap();
    schema::test_schema(&schema_dir);
    std::fs::write(
        schema_dir.join("sources.tsv"),
        "source\tdescription\treplaceable\nread\t読み\t1\n",
    )
    .unwrap();
    std::fs::write(schema_dir.join("conditions.tsv"), &added).unwrap();
    let mut b = args(dir.path());
    b.schema = Some(schema_dir);
    b.out = dir.path().join("reads2.jsonl");
    b.conditions_out = dir.path().join("conditions_add2.tsv");
    run(b).unwrap();
    let text = std::fs::read_to_string(dir.path().join("conditions_add2.tsv")).unwrap();
    assert_eq!(text.lines().count(), 1);
}

#[test]
fn bad_draw_values_existing_outputs_and_bad_hashes_are_rejected() {
    let dir = tempfile::tempdir().unwrap();
    let a = args(dir.path());
    let bad_draw: Vec<_> = options()
        .into_iter()
        .map(|o| {
            if o.starts_with("DrawValueBlack") {
                "DrawValueBlack=x"
            } else {
                o
            }
        })
        .collect();
    client(
        &a.games[0],
        "mine",
        &bad_draw,
        &[(1, eval("7g7f", json!({"score_cp": 40}), 5000))],
    );
    assert!(run(a).is_err());
    assert!(!dir.path().join("reads.jsonl").exists());

    client(&dir.path().join("game.jsonl"), "mine", &options(), &[]);
    std::fs::write(dir.path().join("reads.jsonl"), "").unwrap();
    assert!(run(args(dir.path())).is_err());
    std::fs::remove_file(dir.path().join("reads.jsonl")).unwrap();

    let mut bad = args(dir.path());
    bad.engine_sha256 = "xyz".into();
    assert!(run(bad).is_err());
    let mut bad = args(dir.path());
    bad.content_sha256 = vec![format!("Missing={}", "cd".repeat(32))];
    assert!(run(bad).is_err());
}

#[test]
fn games_without_draw_values_keep_an_empty_draw_condition() {
    let dir = tempfile::tempdir().unwrap();
    let a = args(dir.path());
    let no_draw: Vec<_> = options().into_iter().filter(|o| !o.starts_with("DrawValue")).collect();
    client(
        &a.games[0],
        "mine",
        &no_draw,
        &[(1, eval("7g7f", json!({"score_cp": 40}), 5000))],
    );
    run(a).unwrap();
    let rs = records(&dir.path().join("reads.jsonl"));
    assert!(rs[0].reading.draw.is_empty());
    assert!(Validity::default().valid(&rs[0]).unwrap());
}

#[test]
fn model_hash_is_required_once_and_mate_zero_is_a_loss() {
    let dir = tempfile::tempdir().unwrap();
    let a = args(dir.path());
    client(
        &a.games[0],
        "mine",
        &options(),
        &[(1, eval("7g7f", json!({"score_mate": 0}), 5000))],
    );
    let mut bad = args(dir.path());
    bad.content_sha256.clear();
    assert!(run(bad).is_err());
    let mut bad = args(dir.path());
    bad.content_sha256.push(format!("EvalFile={}", "ef".repeat(32)));
    assert!(run(bad).is_err());
    run(a).unwrap();
    assert_eq!(records(&dir.path().join("reads.jsonl"))[0].reading.multipv[0].cp, -30000);
}

#[test]
fn the_same_game_in_another_directory_gives_the_same_records() {
    let dir = tempfile::tempdir().unwrap();
    let a = args(dir.path());
    client(
        &a.games[0],
        "mine",
        &options(),
        &[(1, eval("7g7f", json!({"score_cp": 40}), 5000))],
    );
    let other = dir.path().join("other");
    std::fs::create_dir(&other).unwrap();
    std::fs::copy(&a.games[0], other.join("game.jsonl")).unwrap();
    run(a).unwrap();
    let mut b = args(dir.path());
    b.games = vec![other.join("game.jsonl")];
    b.out = dir.path().join("reads2.jsonl");
    b.conditions_out = dir.path().join("conditions_add2.tsv");
    run(b).unwrap();
    let read = |name: &str| std::fs::read(dir.path().join(name)).unwrap();
    assert_eq!(read("reads.jsonl"), read("reads2.jsonl"));
}

#[test]
fn implicit_spsa_params_enter_the_fingerprint_only_without_the_option() {
    let dir = tempfile::tempdir().unwrap();
    let a = args(dir.path());
    client(
        &a.games[0],
        "mine",
        &options(),
        &[(1, eval("7g7f", json!({"score_cp": 40}), 5000))],
    );
    let mut missing = args(dir.path());
    missing.implicit_spsa_sha256 = None;
    assert!(run(missing).is_err());
    run(a).unwrap();
    let absent = records(&dir.path().join("reads.jsonl"));
    assert_eq!(absent[0].settings.content_sha256["implicit:SPSAParamsFile"], "absent");
    let mut b = args(dir.path());
    b.implicit_spsa_sha256 = Some("12".repeat(32));
    b.out = dir.path().join("reads2.jsonl");
    b.conditions_out = dir.path().join("conditions_add2.tsv");
    run(b).unwrap();
    let hashed = records(&dir.path().join("reads2.jsonl"));
    assert_ne!(absent[0].settings.fingerprint, hashed[0].settings.fingerprint);

    let with_option: Vec<_> =
        options().into_iter().chain(["SPSAParamsFile=/remote/p.params"]).collect();
    client(&dir.path().join("game.jsonl"), "mine", &with_option, &[]);
    let mut c = args(dir.path());
    c.out = dir.path().join("reads3.jsonl");
    c.conditions_out = dir.path().join("conditions_add3.tsv");
    assert!(run(c).is_err());
}
