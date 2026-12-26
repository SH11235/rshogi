use serde_json::json;
use std::path::Path;
use std::process::Command;

const HEADER: &str =
    "key\tply\tmove\trole\tsource\tevals\tnodes\tcond\tvalue_kind\tlineage\ttier\tsince\tnote\n";
const ROOT: &str = "4k4/9/9/9/9/9/9/9/4K4 b -";

fn master_command(command: &str, master: &Path) -> Command {
    let mut process = Command::new(env!("CARGO_BIN_EXE_book_mine"));
    process
        .args(["master", command, "--master"])
        .arg(master)
        .env("RUST_BACKTRACE", "0")
        .env("RUST_LIB_BACKTRACE", "0");
    process
}

#[test]
fn master_export_keeps_first_journal_error_summary_and_files_across_batches() {
    const BATCH_BYTES: usize = 2 * 1024 * 1024;
    const VERSION: &str = "book-tree-v1/newgame-ready/node-calib-last-multipv-v1";
    const SUFFIXES: [&str; 4] = [
        ".db",
        ".default.explore.txt",
        ".random.explore.txt",
        ".annot.json",
    ];
    let dir = tempfile::tempdir().unwrap();
    let master = dir.path().join("moves.tsv");
    let journal = dir.path().join("journal.jsonl");
    let prefix = dir.path().join("book");
    std::fs::write(
        &master,
        format!("{HEADER}{ROOT}\t1\t5i5h\tmain\ttest\t10\t\tunknown\tsingle\t\twide\ttest\t\n"),
    )
    .unwrap();
    let export = |threads: &str| {
        let mut command = master_command("export", &master);
        command.arg("--out").arg(&prefix).args(["--threads", threads]);
        command
    };
    let initial = export("1").output().unwrap();
    assert!(initial.status.success(), "{}", String::from_utf8_lossy(&initial.stderr));
    let files =
        || SUFFIXES.map(|suffix| std::fs::read(dir.path().join(format!("book{suffix}"))).unwrap());
    let expected_files = files();

    let mut record = json!({
        "kind": VERSION, "provenance": "engine",
        "settings": {"fingerprint": "invalid", "version": VERSION, "engine_sha256": "test",
            "options": {}, "content_sha256": {}, "nodes": 1000, "multipv": 1, "hash": 256},
        "reading": {"tag": "test", "ply": 1, "key": ROOT, "nodes_limit": 1000,
            "nodes": 1000, "sec": 1.0, "threads": 1, "hash": 256, "draw": {},
            "multipv": [{"move": "5i5h", "cp": 10, "depth": 30}], "bestmove": "5i5h"}
    });
    let invalid_readings = format!("{record}\n").repeat(40);
    record["kind"] = json!("book-tree-unsupported");
    let version_error = record.to_string();
    for (first_padding, second_padding) in [(0, 0), (0, BATCH_BYTES), (BATCH_BYTES, 0)] {
        for (first, second, message) in [
            ("{invalid}", version_error.as_str(), "tree 台帳の形式が不正です"),
            (version_error.as_str(), "{invalid}", "台帳の版が違います"),
        ] {
            std::fs::write(
                &journal,
                format!(
                    "{invalid_readings}{first}{}\n{second}{}\n",
                    " ".repeat(first_padding),
                    " ".repeat(second_padding)
                ),
            )
            .unwrap();
            let run = |threads| {
                let output =
                    export(threads).arg("--force").arg("--journal").arg(&journal).output().unwrap();
                assert_eq!(output.status.code(), Some(1));
                assert_eq!(files(), expected_files);
                // 計測の行は秒だけを消し、段の名前・本数・順は比べる。
                String::from_utf8(output.stderr)
                    .unwrap()
                    .lines()
                    .map(|line| match line.strip_prefix("export timing: ") {
                        Some(rest) => format!("export timing: {}", rest.split('=').next().unwrap()),
                        None => line.to_owned(),
                    })
                    .collect::<Vec<_>>()
                    .join("\n")
            };
            let serial = run("1");
            assert!(serial.lines().any(|line| line == "journal: engine=40, imported=0, other=0, used=0, duplicates=0, invalid=40, conflicting=0, ignored-tail=0, skipped-files=0, errors=1"), "{serial}");
            let (_, error) = serial.split_once("Error: ").unwrap();
            assert!(error.contains(message), "{error}");
            assert_eq!(run("4"), serial);
        }
    }
}
