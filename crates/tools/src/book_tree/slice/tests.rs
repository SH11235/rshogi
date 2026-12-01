use super::*;
use crate::book_db::{BOOK_HEADER, apply_usi_move};
use crate::book_tree::master_table::{COLUMNS, test_line};
use serde_json::{Value, json};
use std::{fs, path::Path};

const TIME: &str = "2026-01-01T00:00:00Z";

fn key(path: &str) -> String {
    let mut pos = position_from_sfen(SFEN_HIRATE).unwrap();
    for usi in path.split_whitespace() {
        apply_usi_move(&mut pos, usi).unwrap();
    }
    strip_ply(&pos.to_sfen()).into()
}

fn row(path: &str, usi: &str, role: &str, evals: &str) -> String {
    test_line(&[
        ("key", key(path)),
        ("move", usi.into()),
        ("role", role.into()),
        ("source", "read".into()),
        ("evals", evals.into()),
    ])
}

fn fixture(dir: &Path, rows: &[String]) -> Result<SliceArgs> {
    schema::test_schema(dir);
    fs::write(dir.join("sources.tsv"), "source\tdescription\treplaceable\nread\t読み\t1\n")?;
    fs::write(
        dir.join("moves.tsv"),
        format!("{}\r\n{}\r\n", COLUMNS.join("\t"), rows.join("\r\n")),
    )?;
    fs::create_dir(dir.join("trees"))?;
    Ok(SliceArgs {
        master: dir.join("moves.tsv"),
        schema: dir.into(),
        master_name: "版".into(),
        moves: String::new(),
        tree_out: vec![dir.join("trees")],
        own: Own::B,
        exit_at_least: None,
        include_unexpanded_replies: false,
        draw_value_black: -70,
        draw_value_white: 70,
        target: Target::Web,
        max_positions: None,
        max_exits: None,
        max_bytes: None,
        out: dir.join("slice.json"),
        force: true,
    })
}

fn read(args: &SliceArgs) -> Result<Value> {
    run_to(args, TIME, &mut Vec::new())?;
    Ok(serde_json::from_slice(&fs::read(&args.out)?)?)
}

#[test]
fn missing_values_provenance_and_hashes_round_trip() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let white = key("7g7f");
    let mut rows = vec![
        row("7g7f", "3c3d", "main", "-70,-80"),
        row("7g7f", "8c8d", "alt", ""),
        row("7g7f", "1c1d", "record", "999"),
    ];
    rows[0] = rows[0].replace("\tunknown\tunknown\t", "\tfast\tmean:2\tbook:original");
    let mut args = fixture(dir.path(), &rows)?;
    let conditions = dir.path().join("conditions.tsv");
    let header = fs::read_to_string(&conditions)?;
    fs::write(conditions, format!("{header}fast\t{}\n", [""; 12].join("\t")))?;
    args.moves = "7g7f".into();
    let tree = dir.path().join("trees/a");
    fs::create_dir(&tree)?;
    fs::write(tree.join("STATUS"), "DONE")?;
    fs::write(tree.join("d0.jsonl"), json!({"key":white}).to_string())?;
    let child = key("7g7f 3c3d");
    fs::write(
        tree.join("tree.db"),
        format!(
            "{BOOK_HEADER}\nsfen {white} 2\nnone none 0 0 1\npass none 0 0 1\n1a1a none 99 0 1\nsfen {child} 3\n2g2f none 100 10 1\n"
        ),
    )?;
    let json = read(&args)?;
    let candidates = &json["positions"][&white]["moves"];
    assert_eq!(candidates["3c3d"]["evals_black"], json!([70, 80]));
    assert_eq!(candidates["3c3d"]["raw_black"], 70);
    assert_eq!(candidates["3c3d"]["value_black"], 100);
    assert_eq!(candidates["3c3d"]["lineage"], json!(["book:original"]));
    assert_eq!(json["sources"]["read"], "読み");
    assert!(json["conditions"]["fast"].is_object());
    let missing = candidates["8c8d"].as_object().unwrap();
    assert_eq!(missing["value_black"], Value::Null);
    assert_eq!(missing["raw_black"], Value::Null);
    assert!(candidates.get("1c1d").is_none());
    assert_eq!(json["positions"][key("")]["moves"]["7g7f"]["value_black"], 100);
    let candidate = &json["positions"][&child]["moves"]["2g2f"];
    assert_eq!(candidate["origin"], "tree");
    assert_eq!(candidate["tree"], 0);
    assert!(candidate.get("role").is_none());
    assert_eq!(json["header"]["trees"][0]["path"], "a");
    assert_eq!(json["exits"][0]["reason"], "own_leaf");
    assert_eq!(json["exits"][0]["path"], json!(["3c3d", "2g2f"]));
    let errors = json["errors"].as_array().unwrap();
    assert_eq!(errors.len(), 3);
    for usi in ["none", "1a1a", "pass"] {
        assert!(errors.iter().any(|e| e["key"] == white
            && e["move"] == usi
            && !e["message"].as_str().unwrap().is_empty()));
    }
    rows.sort();
    assert_eq!(
        json["positions"][&white]["rows_sha256"],
        format!("{:x}", Sha256::digest(rows.join("\n")))
    );
    let bytes = fs::read(&args.out)?;
    let expected = json["content_sha256"].as_str().unwrap();
    let text = std::str::from_utf8(&bytes)?;
    assert!(
        text.starts_with(&format!("{{\n  \"content_sha256\": \"{expected}\""))
            && text.ends_with('\n')
    );
    let zeroed = text.replacen(expected, &"0".repeat(64), 1);
    assert_eq!(format!("{:x}", Sha256::digest(zeroed)), expected);
    read(&args)?;
    assert_eq!(fs::read(&args.out)?, bytes);
    Ok(())
}

#[test]
fn opponent_replies_thresholds_and_missing_exit() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let mut args = fixture(
        dir.path(),
        &[
            row("", "7g7f", "main", "10"),
            row("", "2g2f", "alt", "-500"),
            row("7g7f", "3c3d", "main", "-50"),
            row("7g7f", "8c8d", "alt", ""),
        ],
    )?;
    let slice = read(&args)?;
    assert_eq!(slice["exits"][0]["reason"], "opponent_no_continuation");
    assert_eq!(slice["exits"][0]["path"], json!(["7g7f"]));
    assert!(slice["positions"].get(key("2g2f")).is_none());
    args.include_unexpanded_replies = true;
    let slice = read(&args)?;
    assert_eq!(slice["exits"].as_array().unwrap().len(), 2);
    assert_eq!(slice["exits"][0]["reason"], "unexpanded_reply");
    assert_eq!(slice["exits"][1]["value_black"], Value::Null);
    args.exit_at_least = Some(50);
    assert_eq!(read(&args)?["exits"].as_array().unwrap().len(), 1);
    args.own = Own::W;
    args.moves = "7g7f".into();
    args.exit_at_least = Some(-50);
    assert_eq!(read(&args)?["exits"][0]["value_black"], 50);
    args.exit_at_least = Some(-49);
    let empty = read(&args)?;
    assert_eq!(empty["positions"], json!({}));
    assert_eq!(empty["exits"], json!([]));
    Ok(())
}

#[test]
fn limits_and_input_collisions_preserve_files() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let mut args = fixture(dir.path(), &[row("", "7g7f", "main", "0")])?;
    for label in ["局面数", "出口の数", "バイト数"] {
        args.max_positions = (label == "局面数").then_some(0);
        args.max_exits = (label == "出口の数").then_some(0);
        args.max_bytes = (label == "バイト数").then_some(0);
        let error = read(&args).unwrap_err().to_string();
        assert!(error.contains(label) && error.contains("上限 0"), "{error}");
        assert!(!args.out.exists());
    }
    args.max_bytes = None;
    fs::write(&args.out, "old")?;
    args.force = false;
    assert!(read(&args).is_err());
    assert_eq!(fs::read_to_string(&args.out)?, "old");
    args.force = true;
    args.out = args.master.clone();
    let before = fs::read(&args.master)?;
    assert!(read(&args).is_err());
    assert_eq!(fs::read(&args.master)?, before);
    Ok(())
}

#[test]
fn transposed_continuation_is_traversed_once() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let mut args = fixture(
        dir.path(),
        &[
            row("7g7f", "3c3d", "main", "0"),
            row("7g7f", "8c8d", "alt", "0"),
            row("7g7f 3c3d", "2g2f", "main", "0"),
            row("7g7f 8c8d", "2g2f", "main", "0"),
            row("7g7f 3c3d 2g2f", "8c8d", "main", "0"),
            row("7g7f 8c8d 2g2f", "3c3d", "main", "0"),
            row("7g7f 3c3d 2g2f 8c8d", "2f2e", "main", "90"),
        ],
    )?;
    args.moves = "7g7f".into();
    let slice = read(&args)?;
    assert_eq!(slice["exits"].as_array().unwrap().len(), 1);
    assert_eq!(slice["exits"][0]["path"], json!(["3c3d", "2g2f", "8c8d", "2f2e"]));
    Ok(())
}

#[test]
fn tree_supplies_a_missing_master_value_and_its_kind() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let args = fixture(dir.path(), &[row("", "7g7f", "main", "")])?;
    let tree = &args.tree_out[0];
    let root = key("");
    let child = key("7g7f");
    fs::write(tree.join("STATUS"), "DONE")?;
    fs::write(tree.join("d0.jsonl"), json!({"key":root}).to_string())?;
    let db = format!(
        "{BOOK_HEADER}\nsfen {root} 1\n7g7f none -120 99 1\nsfen {child} 2\n3c3d none 40 99 1\n"
    );
    fs::write(tree.join("tree.db"), &db)?;
    fs::write(
        tree.join(NODE_MOVES),
        format!(
            "{}\n{root}\t1\t0\t6\t100\t7g7f\t-120\t1\t1\n{child}\t2\t1\t5\t100\t3c3d\t40\t0\t1\n",
            super::super::output::NODE_MOVES_HEADER
        ),
    )?;
    let json = read(&args)?;
    let mv = &json["positions"][&root]["moves"]["7g7f"];
    assert_eq!(mv["origin"], "tree");
    assert_eq!(mv["role"], "main");
    assert_eq!(mv["evals_black"], json!([]));
    assert_eq!(mv["raw_black"], -120);
    assert_eq!(mv["value_black"], -40);
    assert_eq!(mv["value_kind"], "tree:6");
    assert_eq!(json["exits"][0]["value_kind"], "tree:6");
    assert_eq!(
        json["header"]["trees"][0]["tree_db_sha256"],
        format!("{:x}", Sha256::digest(&db))
    );
    Ok(())
}

#[test]
fn all_missing_values_keep_the_prefix_and_exit_unknown() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let mut args = fixture(dir.path(), &[row("7g7f", "3c3d", "main", "")])?;
    args.moves = "7g7f".into();
    args.own = Own::W;
    let json = read(&args)?;
    let prefix = &json["positions"][key("")]["moves"]["7g7f"];
    assert_eq!(prefix["origin"], "root_path");
    assert_eq!(prefix["value_black"], Value::Null);
    assert!(prefix.get("value_kind").is_none());
    assert_eq!(json["exits"][0]["reason"], "own_leaf");
    assert_eq!(json["exits"][0]["value_black"], Value::Null);
    Ok(())
}
