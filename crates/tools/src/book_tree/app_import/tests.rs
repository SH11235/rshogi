use super::*;
use crate::book_tree::{
    TreeArgs,
    master_table::{self, COLUMNS},
    reply_graph::HIRATE_KEY,
};
use clap::Parser;

#[derive(Parser)]
struct TreeCli {
    #[command(flatten)]
    tree: TreeArgs,
}

fn fixture(d: &Path) -> Result<(Args, Value)> {
    let schema = d.join("schema");
    fs::create_dir(&schema)?;
    schema::test_schema(&schema);
    fs::write(
        schema.join("sources.tsv"),
        "source\tdescription\treplaceable\napp\t研究ノート\t1\n",
    )?;
    fs::write(schema.join("lineage_kinds.tsv"), "kind\tdescription\napp\t研究ノート\n")?;
    let master = d.join("moves.tsv");
    fs::write(&master, format!("{}\n", COLUMNS.join("\t")))?;
    let args = Args {
        export: d.join("export.json"),
        master,
        schema,
        slice: None,
        app_journal: d.join("app.jsonl"),
        out: d.join("out"),
        force: true,
        min_nodes: 100,
        accept_drift: true,
        exclude_short: false,
        tree_own: Some("bw".into()),
    };
    let time = "2026-12-02T00:00:00Z";
    let export = json!({"format":"ramu-study-book-export","version":1,"app":{"name":"ramu-shogi","platform":"web","version":"1"},
        "study":{"id":"study","title":"研究"},"exported_at":time,"book_slice_sha256":null,"start_sfen":format!("sfen {HIRATE_KEY} 1"),
        "options":{"exclude_pass_lines":true,"min_nodes":100},"nodes":[{"id":"r","parent":null,"move":null,"imported":null,"imported_score":null,"comment":null},{"id":"a","parent":"r","move":"7g7f","imported":null,"imported_score":null,"comment":"端を確かめる"}],
        "readings":[{"node":"a","read_at":time,"condition":{"engine":{"kind":"wasm","version":"v1","name":"試験","sha256":"a".repeat(64)},"eval_sha256":null,"usi_options":{},"stop":"time","nodes_limit":null,"time_limit_ms":200,"multipv":1,"threads":1,"hash_mb":8,"draw_value_black":-70,"draw_value_white":70},
        "result":{"completion":"completed","nodes":90,"time_ms":190,"depth":3,"seldepth":5,"bestmove":"3c3d","multipv":[{"move":"3c3d","pv":["3c3d"],"depth":3,"score":{"cp":81}}]}}],
        "tree_requests":["a"],"human_ok":["a"]});
    Ok((args, export))
}
fn import(args: &Args, v: &Value) -> Result<()> {
    fs::write(&args.export, serde_json::to_vec(v)?)?;
    run(args.clone())
}
fn report(args: &Args) -> Result<Value> {
    Ok(serde_json::from_slice(&fs::read(args.out.join("report.json"))?)?)
}

#[test]
fn conditions_then_register_and_enqueue() -> Result<()> {
    let d = tempfile::tempdir()?;
    let (args, mut v) = fixture(d.path())?;
    let mut weaker = v["readings"][0].clone();
    weaker["result"]["nodes"] = json!(50);
    weaker["result"]["multipv"][0]["score"] = json!({"cp":20});
    v["readings"].as_array_mut().unwrap().push(weaker);
    let mut parent = v["readings"][0].clone();
    parent["node"] = json!("r");
    parent["condition"]["engine"]["kind"] = json!("native");
    parent["condition"]["engine"]["sha256"] = json!("b".repeat(64));
    parent["result"]["nodes"] = json!(150);
    parent["result"]["bestmove"] = json!("7g7f");
    parent["result"]["multipv"][0] =
        json!({"move":"7g7f","score":{"cp":33},"depth":2,"pv":["7g7f"]});
    v["readings"].as_array_mut().unwrap().push(parent);
    assert!(import(&args, &v).is_err());
    assert!(!args.app_journal.exists());
    fs::copy(args.out.join("conditions_add.tsv"), args.schema.join("conditions.tsv"))?;
    import(&args, &v)?;
    let first = fs::read(&args.app_journal)?;
    assert_eq!(report(&args)?["appended"], 3);
    import(&args, &v)?;
    assert_eq!(report(&args)?["duplicates"], 3);
    assert_eq!(fs::read(&args.app_journal)?, first);
    assert_eq!(report(&args)?["moves"][0]["value"], 81);
    let tree = args.out.join("tree");
    let conflict = d.path().join("conflicts.tsv");
    let tree_args = TreeCli::try_parse_from([
        "tree",
        "register",
        "--master",
        args.master.to_str().unwrap(),
        "--schema",
        args.schema.to_str().unwrap(),
        "--journal",
        args.app_journal.to_str().unwrap(),
        "--since",
        "v1",
        "--conflicts",
        conflict.to_str().unwrap(),
        "--switch-rule",
        "propagated",
        "--apply",
        tree.to_str().unwrap(),
    ])?;
    crate::book_tree::run(tree_args.tree)?;
    let rows = master_table::parse_master(&fs::read_to_string(&args.master)?)?;
    let row = rows.iter().find(|r| r.get("key") == HIRATE_KEY).context("根に行がありません")?;
    assert_eq!(
        (row.get("source"), row.get("lineage"), row.get("evals")),
        ("app", "app:human-ok", "81")
    );
    assert!(row.get("cond").starts_with("app-wasm-"));
    let req = args.out.join("tree_requests.jsonl");
    let line: targets::Line = serde_json::from_slice(&fs::read(&req)?)?;
    let defaults = targets::Defaults {
        skip: None,
        multipv: 1,
        nodes: 100,
        opp_n: 1,
        stop: 300,
        stop_run: 1,
        rounds: 0,
        extend: 0,
        extend_rounds: 1,
        settle_rounds: 0,
        draw: 0,
    };
    let resolved = line.resolve(&line.check()?, &defaults)?;
    let mut request_tree = resolved.build("b", d.path())?;
    assert_eq!(resolved.ply, 2);
    assert_eq!(
        request_tree.advance(&BTreeMap::<String, Reading>::new())?,
        vec![(model::child(HIRATE_KEY, "7g7f")?, 0)]
    );
    let state = d.path().join("state");
    let cli = TreeCli::try_parse_from([
        "tree",
        "enqueue",
        "--state",
        state.to_str().unwrap(),
        "--from",
        req.to_str().unwrap(),
    ])?;
    crate::book_tree::run(cli.tree)?;
    Ok(())
}

#[test]
fn invalid_and_short_only_publish_report() -> Result<()> {
    let d = tempfile::tempdir()?;
    let (mut a, mut v) = fixture(d.path())?;
    v["human_ok"] = json!([]);
    assert!(import(&a, &v).is_err());
    assert_eq!(report(&a)?["short"].as_array().unwrap().len(), 1);
    assert!(!a.app_journal.exists());
    assert!(!a.out.join("tree").exists());
    a.exclude_short = true;
    import(&a, &v)?;
    assert!(!a.out.join("conditions_add.tsv").exists());
    assert_eq!(report(&a)?["unvalued"].as_array().unwrap().len(), 1);
    let original = fs::read(&a.app_journal)?;
    let mut repeated = v.clone();
    repeated["nodes"]
        .as_array_mut()
        .unwrap()
        .push(json!({"id":"a","parent":"a","move":"3c3d","imported":null,"imported_score":null,"comment":null}));
    assert!(import(&a, &repeated).is_err());
    for mv in ["pass", "7g7e"] {
        v["nodes"][1]["move"] = json!(mv);
        assert!(import(&a, &v).is_err());
        assert!(!a.out.join("tree").exists());
        assert_eq!(report(&a)?["passes"].as_array().unwrap().len(), usize::from(mv == "pass"));
    }
    v["nodes"][1]["move"] = json!("7g7f");
    for (pointer, value) in [
        ("/readings/0/condition/stop", json!("nodes")),
        ("/readings/0/result/bestmove", json!("8c8d")),
        ("/readings/0/result/multipv/0/pv", json!(["8c8d"])),
        ("/readings/0/condition/multipv", json!(0)),
    ] {
        let mut invalid = v.clone();
        *invalid.pointer_mut(pointer).unwrap() = value;
        assert!(import(&a, &invalid).is_err());
    }
    v["readings"][0]["result"]["unknown"] = json!(true);
    assert!(import(&a, &v).is_err());
    assert_eq!(fs::read(&a.app_journal)?, original);
    Ok(())
}

#[test]
fn touched_positions_are_compared_with_slice() -> Result<()> {
    let d = tempfile::tempdir()?;
    let (mut a, mut v) = fixture(d.path())?;
    a.accept_drift = false;
    v["book_slice_sha256"] = json!("f".repeat(64));
    assert!(import(&a, &v).is_err());
    assert_eq!(report(&a)?["drift"][0]["status"], "基の切り出しが無く比べられない");
    let base = d.path().join("slice.json");
    a.slice = Some(base.clone());
    let mut slice =
        json!({"content_sha256":"f".repeat(64),"positions":{HIRATE_KEY:{"rows_sha256":null}}});
    fs::write(&base, slice.to_string())?;
    assert!(import(&a, &v).is_err());
    let report1 = report(&a)?;
    let statuses: Vec<_> = report1["drift"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v["status"].as_str().unwrap())
        .collect();
    assert!(statuses.contains(&"当時から無かった") && statuses.contains(&"切り出しに入っていない"));
    fs::copy(a.out.join("conditions_add.tsv"), a.schema.join("conditions.tsv"))?;
    slice["positions"][HIRATE_KEY]["rows_sha256"] = json!("1".repeat(64));
    fs::write(&base, slice.to_string())?;
    assert!(import(&a, &v).is_err());
    assert!(
        report(&a)?["drift"]
            .as_array()
            .unwrap()
            .iter()
            .any(|v| v["status"] == "変わった")
    );
    a.accept_drift = true;
    import(&a, &v)?;
    slice["content_sha256"] = json!("0".repeat(64));
    fs::write(&base, slice.to_string())?;
    assert!(import(&a, &v).is_err());
    Ok(())
}

#[test]
fn transposed_root_and_cycle_use_tree_draw_value() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let (mut a, mut v) = fixture(dir.path())?;
    a.min_nodes = 1;
    v["start_sfen"] = json!("sfen 4k4/9/9/9/9/9/9/9/4K4 b - 1");
    let template = v["readings"][0].clone();
    v["nodes"] = json!([{"id":"r","parent":null,"move":null,"imported":null,"imported_score":null,"comment":null}]);
    v["readings"] = json!([]);
    v["tree_requests"] = json!(["r", "r4"]);
    v["human_ok"] = json!([]);
    let mut from = String::from("r");
    for (i, mv) in ["5i4i", "5a4a", "4i5i", "4a5a"].iter().enumerate() {
        let to = format!("r{}", i + 1);
        v["nodes"].as_array_mut().unwrap().push(
            json!({"id":to,"parent":from,"move":mv,"imported":"book","comment":null,"imported_score":{"cp":999}}),
        );
        let mut read = template.clone();
        read["node"] = json!(from);
        read["result"]["bestmove"] = json!(mv);
        read["result"]["multipv"][0] = json!({"move":mv,"pv":[mv],"score":{"cp":10},"depth":3});
        v["readings"].as_array_mut().unwrap().push(read);
        from = to;
    }
    assert!(import(&a, &v).is_err());
    fs::copy(a.out.join("conditions_add.tsv"), a.schema.join("conditions.tsv"))?;
    import(&a, &v)?;
    let r = report(&a)?;
    assert_eq!(r["book_moves"], 4);
    let moves = r["moves"].as_array().unwrap();
    assert_eq!(moves.len(), 4);
    assert!(moves.iter().all(|m| m["value"].as_i64().unwrap().abs() == 70));
    assert_eq!(fs::read_to_string(a.out.join("tree_requests.jsonl"))?.lines().count(), 1);
    Ok(())
}

#[test]
fn node_limit_mate_and_existing_incomplete_journal() -> Result<()> {
    let d = tempfile::tempdir()?;
    let (a, mut v) = fixture(d.path())?;
    let entry = &mut v["readings"][0];
    entry["condition"]["stop"] = json!("nodes");
    entry["condition"]["nodes_limit"] = json!(100);
    entry["condition"]["time_limit_ms"] = Value::Null;
    entry["result"]["nodes"] = json!(101);
    entry["result"]["multipv"][0]["score"] = json!({"mate":-5});
    assert!(import(&a, &v).is_err());
    fs::copy(a.out.join("conditions_add.tsv"), a.schema.join("conditions.tsv"))?;
    import(&a, &v)?;
    let record: journal::Record = serde_json::from_slice(&fs::read(&a.app_journal)?)?;
    assert_eq!(record.reading.multipv[0].cp, 29995);
    assert_eq!(report(&a)?["moves"][0]["value"], -29995);
    let mut damaged = fs::read(&a.app_journal)?;
    damaged.extend_from_slice(b"{");
    fs::write(&a.app_journal, &damaged)?;
    assert!(import(&a, &v).is_err());
    assert_eq!(fs::read(&a.app_journal)?, damaged);
    for (ptr, value) in [
        ("/readings/0/condition/draw_value_white", json!(i32::MIN)),
        ("/readings/0/result/nodes", json!(10_000_000)),
    ] {
        let mut bad = v.clone();
        *bad.pointer_mut(ptr).unwrap() = value;
        assert!(import(&a, &bad).is_err());
        assert!(report(&a)?["errors"].as_array().unwrap()[0].as_str().unwrap().contains("読み"));
    }
    Ok(())
}

#[test]
fn searches_without_a_pv_only_increment_the_report_count() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let (args, mut data) = fixture(dir.path())?;
    let result = &mut data["readings"][0]["result"];
    result["bestmove"] = Value::Null;
    result["multipv"] = json!([]);
    let mut aborted = data["readings"][0].clone();
    aborted["result"]["completion"] = json!("aborted");
    data["readings"].as_array_mut().unwrap().push(aborted);
    import(&args, &data)?;
    let r = report(&args)?;
    assert_eq!(r["appended"], 0);
    assert_eq!(r["empty_readings"], 2);
    assert!(r["moves"].as_array().unwrap().is_empty());
    assert_eq!(r["unvalued"].as_array().unwrap().len(), 1);
    assert!(fs::read(&args.app_journal)?.is_empty());
    assert!(!args.out.join("tree/d1.jsonl").exists());
    Ok(())
}

#[test]
fn interrupted_publication_leaves_an_unregistrable_tree() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let (args, data) = fixture(dir.path())?;
    assert!(import(&args, &data).is_err());
    fs::copy(args.out.join("conditions_add.tsv"), args.schema.join("conditions.tsv"))?;
    let staging = dir.path().join("prepared");
    fs::create_dir(&staging)?;
    let journal = prepare(&args, &staging, &mut Report::default())?.unwrap();
    let published = dir.path().join("published");
    fs::rename(staging, &published)?;
    drop(journal);
    assert!(published.join("tree/node_moves.tsv").is_file());
    assert!(!published.join("tree/STATUS").exists());
    let tree = published.join("tree");
    let conflicts = dir.path().join("conflicts.tsv");
    let cli = TreeCli::try_parse_from([
        "tree",
        "register",
        "--master",
        args.master.to_str().unwrap(),
        "--schema",
        args.schema.to_str().unwrap(),
        "--journal",
        args.app_journal.to_str().unwrap(),
        "--since",
        "v1",
        "--conflicts",
        conflicts.to_str().unwrap(),
        "--apply",
        tree.to_str().unwrap(),
    ])?;
    let err = crate::book_tree::run(cli.tree).unwrap_err();
    assert!(format!("{err:#}").contains("STATUS"));
    assert!(fs::read(&args.app_journal)?.is_empty());
    import(&args, &data)?;
    assert_eq!(fs::read_to_string(args.out.join("tree/STATUS"))?, "DONE\n");
    assert!(!fs::read(&args.app_journal)?.is_empty());
    Ok(())
}

#[test]
fn fixed_node_rereads_keep_exact_tree_records_and_condition() -> Result<()> {
    let d = tempfile::tempdir()?;
    let (a, mut data) = fixture(d.path())?;
    let r = &mut data["readings"][0];
    r["condition"]["stop"] = json!("nodes");
    r["condition"]["threads"] = json!(2);
    r["condition"]["nodes_limit"] = json!(100);
    r["condition"]["time_limit_ms"] = Value::Null;
    r["result"]["nodes"] = json!(100);
    assert!(import(&a, &data).is_err());
    fs::copy(a.out.join("conditions_add.tsv"), a.schema.join("conditions.tsv"))?;
    import(&a, &data)?;
    let first = data["readings"][0].clone();
    for (nodes, score) in [(101, 81), (102, 33)] {
        data["readings"][0]["result"]["nodes"] = json!(nodes);
        data["readings"][0]["result"]["multipv"][0]["score"] = json!({"cp":score});
        let repeated = data["readings"][0].clone();
        data["readings"] = json!([repeated, first, repeated]);
        import(&a, &data)?;
        assert_eq!(report(&a)?["appended"], 1);
        assert_eq!(report(&a)?["duplicates"], 2);
        let line = fs::read_to_string(a.out.join("tree/d1.jsonl"))?;
        assert_eq!(serde_json::from_str::<Value>(&line)?["nodes"], nodes);
        let ledger = fs::read_to_string(&a.app_journal)?;
        assert!(ledger.lines().any(|record| record.contains(line.trim_end())));
        let reading: Reading = serde_json::from_str(&line)?;
        let matches =
            journal::match_fingerprints(std::slice::from_ref(&a.app_journal), &[vec![reading]])?;
        assert!(matches[0][0].is_some());
    }
    assert_eq!(fs::read_to_string(&a.app_journal)?.lines().count(), 3);
    Ok(())
}

#[test]
fn register_and_export_use_the_same_node_reread() -> Result<()> {
    for deep_first in [false, true] {
        check_separate_imports(deep_first)?;
    }
    Ok(())
}

fn check_separate_imports(deep_first: bool) -> Result<()> {
    use crate::book_tree::export;
    use std::io::Read;
    #[derive(Parser)]
    struct ExportCli {
        #[command(flatten)]
        args: export::ExportArgs,
    }

    let dir = tempfile::tempdir()?;
    let (args, mut data) = fixture(dir.path())?;
    let mut first = data["readings"][0].clone();
    first["node"] = json!("r");
    first["condition"]["stop"] = json!("nodes");
    first["condition"]["nodes_limit"] = json!(100);
    first["condition"]["time_limit_ms"] = Value::Null;
    first["result"]["bestmove"] = json!("7g7f");
    first["result"]["multipv"][0] =
        json!({"move":"7g7f","pv":["7g7f"],"score":{"cp":20},"depth":3});
    let mut second = first.clone();
    second["result"]["nodes"] = json!(105);
    second["result"]["multipv"][0]["score"] = json!({"cp":44});
    second["result"]["multipv"][0]["depth"] = json!(7);
    let [earlier, later] = if deep_first {
        [second, first]
    } else {
        [first, second]
    };
    data["readings"] = json!([earlier]);
    assert!(import(&args, &data).is_err());
    fs::copy(args.out.join("conditions_add.tsv"), args.schema.join("conditions.tsv"))?;
    import(&args, &data)?;
    data["readings"] = json!([later]);
    import(&args, &data)?;
    let source = journal::read_source(&args.app_journal, None, |_| true)?;
    assert_eq!(source.readings.len(), 2);
    assert_eq!(source.selected(None)[HIRATE_KEY].0.multipv[0].depth, 7);
    let mut marks = Vec::new();
    journal::stage_live_source(&args.app_journal)?
        .row_marks
        .read_to_end(&mut marks)?;
    assert_eq!(marks, if deep_first { [0, 8] } else { [8, 0] });
    let tree = args.out.join("tree");
    let conflicts = dir.path().join("conflicts.tsv");
    let cli = TreeCli::try_parse_from([
        "tree",
        "register",
        "--master",
        args.master.to_str().unwrap(),
        "--schema",
        args.schema.to_str().unwrap(),
        "--journal",
        args.app_journal.to_str().unwrap(),
        "--since",
        "v1",
        "--conflicts",
        conflicts.to_str().unwrap(),
        "--switch-rule",
        "propagated",
        "--apply",
        tree.to_str().unwrap(),
    ])?;
    crate::book_tree::run(cli.tree)?;
    let rows = master_table::parse_master(&fs::read_to_string(&args.master)?)?;
    assert_eq!(rows[0].get("evals"), "44");
    let out = dir.path().join("book");
    let cli = ExportCli::try_parse_from([
        "export",
        "--master",
        args.master.to_str().unwrap(),
        "--schema",
        args.schema.to_str().unwrap(),
        "--journal",
        args.app_journal.to_str().unwrap(),
        "--out",
        out.to_str().unwrap(),
    ])?;
    export::run(cli.args)?;
    let annotation: Value = serde_json::from_slice(&fs::read(out.with_extension("annot.json"))?)?;
    assert_eq!(annotation["positions"][HIRATE_KEY]["moves"]["7g7f"]["depths"], json!([7]));
    Ok(())
}

#[test]
fn completed_node_limit_tolerance_and_aborted_search() -> Result<()> {
    let d = tempfile::tempdir()?;
    let (a, mut data) = fixture(d.path())?;
    data["human_ok"] = json!([]);
    let r = &mut data["readings"][0];
    r["condition"]["stop"] = json!("nodes");
    r["condition"]["threads"] = json!(2);
    r["condition"]["nodes_limit"] = json!(109);
    r["condition"]["time_limit_ms"] = Value::Null;
    r["result"]["nodes"] = json!(109 + 10 + 2048);
    assert!(import(&a, &data).is_err());
    fs::copy(a.out.join("conditions_add.tsv"), a.schema.join("conditions.tsv"))?;
    import(&a, &data)?;
    let ledger = fs::read(&a.app_journal)?;
    data["readings"][0]["result"]["nodes"] = json!(109 + 10 + 2048 + 1);
    assert!(import(&a, &data).is_err());
    assert!(report(&a)?["errors"][0].as_str().unwrap().contains("上限"));
    data["readings"][0]["result"]["nodes"] = json!(1);
    data["readings"][0]["result"]["completion"] = json!("aborted");
    import(&a, &data)?;
    assert_eq!(fs::read(&a.app_journal)?, ledger);
    assert_eq!(report(&a)?["aborted_nodes"], 1);
    assert!(report(&a)?["moves"].as_array().unwrap().is_empty());
    Ok(())
}

#[test]
fn empty_child_search_uses_parent_pv_without_minimum() -> Result<()> {
    let d = tempfile::tempdir()?;
    let (a, mut data) = fixture(d.path())?;
    data["human_ok"] = json!([]);
    let mut parent = data["readings"][0].clone();
    parent["node"] = json!("r");
    parent["result"]["nodes"] = json!(100);
    parent["result"]["bestmove"] = json!("7g7f");
    parent["result"]["multipv"][0] =
        json!({"move":"7g7f","score":{"cp":42},"depth":3,"pv":["7g7f"]});
    data["readings"].as_array_mut().unwrap().push(parent);
    data["readings"][0]["result"]["multipv"] = json!([]);
    for best in [Value::Null, json!("resign"), json!("win"), json!("3c3d")] {
        data["readings"][0]["result"]["bestmove"] = best;
        if !a.app_journal.exists() {
            assert!(import(&a, &data).is_err());
            fs::copy(a.out.join("conditions_add.tsv"), a.schema.join("conditions.tsv"))?;
        }
        import(&a, &data)?;
        assert_eq!(report(&a)?["moves"][0]["value"], 42);
        assert_eq!(report(&a)?["empty_readings"], 1);
        assert_eq!(fs::read_to_string(&a.app_journal)?.lines().count(), 1);
        assert!(report(&a)?["short"].as_array().unwrap().is_empty());
        assert!(!a.out.join("tree/d1.jsonl").exists());
    }
    Ok(())
}

#[test]
fn required_node_fields_mate_and_schema() -> Result<()> {
    let d = tempfile::tempdir()?;
    let (a, data) = fixture(d.path())?;
    for field in ["imported", "imported_score", "comment"] {
        let mut bad = data.clone();
        bad["nodes"][0].as_object_mut().unwrap().remove(field);
        assert!(import(&a, &bad).is_err());
        assert!(report(&a)?["errors"][0].as_str().unwrap().contains(field));
    }
    for ptr in [
        "/nodes/1/imported_score",
        "/readings/0/result/multipv/0/score",
    ] {
        let mut bad = data.clone();
        *bad.pointer_mut(ptr).unwrap() = json!({"mate":0});
        assert!(import(&a, &bad).is_err());
        assert!(!a.out.join("conditions_add.tsv").exists());
    }
    for name in ["sources.tsv", "lineage_kinds.tsv"] {
        let path = a.schema.join(name);
        let original = fs::read_to_string(&path)?;
        fs::write(&path, original.replace("app\t", "other\t"))?;
        assert!(import(&a, &data).is_err());
        assert!(report(&a)?["errors"][0].as_str().unwrap().contains(name));
        fs::write(path, original)?;
    }
    let _lock = journal::LockedFile::open(&d.path().join("out.app-import.lock"))?;
    assert!(format!("{:#}", import(&a, &data).unwrap_err()).contains("lock"));
    assert!(!a.app_journal.exists());
    Ok(())
}
