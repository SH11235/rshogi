use super::super::super::master_table::COLUMNS;
use super::*;
use tempfile::TempDir;

type Table = BTreeMap<String, Vec<(&'static str, i32, u64)>>;

fn probe(table: Table) -> Probe<'static> {
    Probe::new(move |sfen| {
        Ok(table
            .get(strip_ply(sfen))
            .into_iter()
            .flatten()
            .map(|(mv, value, count)| BookEntryMove {
                move_usi: (*mv).to_owned(),
                value: *value,
                depth: 10,
                move_count: *count,
            })
            .collect())
    })
}

fn master(path: &Path, rows: &[(&str, &str, &str, &str)]) {
    let mut text = COLUMNS.join("\t") + "\n";
    for (key, mv, evals, kind) in rows {
        writeln!(
            text,
            "{key}\t1\t{mv}\tmain\tread\t{evals}\t1\tunknown\t{kind}\ttest:fixture\twide\ttest\t"
        )
        .unwrap();
    }
    std::fs::write(path, text).unwrap();
}

fn args(dir: &Path) -> CompareArgs {
    CompareArgs {
        master: dir.join("master.tsv"),
        schema: None,
        opp_book: dir.join("external.db"),
        table: dir.join("report.tsv"),
        markdown: dir.join("report.md"),
        side: SideArg::Both,
        opp_book_diff: 0,
        opp_book_best: 0.9,
        max_ply: 160,
        weight_floor: 1e-5,
        cont_max: 100,
        start_moves: None,
        opp_records: None,
        records_min_rate: 3800.0,
        records_max_ply: 200,
    }
}

fn step(key: &str, moves: &[&str]) -> String {
    moves.iter().fold(key.to_owned(), |key, mv| advance(&key, mv).unwrap())
}

fn row(side: &'static str, moves: &[&str]) -> Row {
    Row {
        side,
        stop: Stop::Own,
        ply: moves.len(),
        weight: 1.0,
        key: step(HIRATE_KEY, moves),
        tag: 0,
        moves: moves.iter().map(|m| (*m).to_owned()).collect(),
        previous_keys: Default::default(),
        games: None,
        book_moves: None,
        cont: Vec::new(),
        cont_end_black: None,
    }
}

#[test]
fn last_own_value_is_not_the_last_opponent_value_and_uses_black_sign() {
    let d = TempDir::new().unwrap();
    let a = args(d.path());
    let one = step(HIRATE_KEY, &["7g7f"]);
    let two = step(HIRATE_KEY, &["7g7f", "3c3d"]);
    master(
        &a.master,
        &[
            (HIRATE_KEY, "7g7f", "30,32", "mean:2"),
            (&one, "3c3d", "-10", "tree:6"),
            (&two, "2g2f", "200", "single"),
        ],
    );
    let mut index = MasterIndex::open(&a.master, &Schema::default()).unwrap();
    let black = last_own(&mut index, &row("b", &["7g7f", "3c3d"]), HIRATE_KEY).unwrap();
    assert_eq!((black.ply, black.value, black.kind.as_str()), (Some(1), Some(31), "mean:2"));
    let white = last_own(&mut index, &row("w", &["7g7f", "3c3d", "2g2f"]), HIRATE_KEY).unwrap();
    assert_eq!((white.ply, white.value, white.kind.as_str()), (Some(2), Some(10), "tree:6"));
    let unknown =
        last_own(&mut index, &row("b", &["7g7f", "3c3d", "1g1f", "8c8d"]), HIRATE_KEY).unwrap();
    assert_eq!((unknown.ply, unknown.value), (Some(3), None));
}

#[test]
fn continuation_distinguishes_out_limit_repetition_and_illegal() {
    let king = "9/4k4/9/9/9/9/9/4K4/9 b -";
    let moves = ["5h4h", "5b4b", "4h5h", "4b5b"];
    let mut table = Table::new();
    for (i, mv) in moves.iter().enumerate() {
        table.insert(step(king, &moves[..i]), vec![(*mv, 10, 0)]);
    }
    let mut p = probe(table);
    assert_eq!(follow(king, &mut p, 0).unwrap().stop, "max");
    assert_eq!(follow(king, &mut p, 3).unwrap().stop, "max");
    let r = follow(king, &mut p, 100).unwrap();
    assert_eq!((r.stop, r.moves.len(), r.values), ("repetition", 4, vec![10, -10, 10, -10]));
    let mut p = probe(BTreeMap::from([(HIRATE_KEY.to_owned(), vec![("7g7f", 50, 0)])]));
    let r = follow(HIRATE_KEY, &mut p, 1).unwrap();
    assert_eq!((r.stop, r.moves.len()), ("out", 1));
    let mut p = probe(BTreeMap::from([(HIRATE_KEY.to_owned(), vec![("5e5d", 999, 0)])]));
    let r = follow(HIRATE_KEY, &mut p, 10).unwrap();
    assert_eq!((r.stop, r.moves.len(), r.values.len()), ("illegal", 0, 0));
}
