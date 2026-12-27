use super::nnue_fixture::write_sparse_zero_halfkp;
use std::collections::HashSet;
use std::fs::File;
use std::io::{BufRead, BufReader};
use std::process::Command;

use serde_json::Value;
use tempfile::TempDir;
use tools::packed_sfen::PackedSfenValue;

const BIN: &str = env!("CARGO_BIN_EXE_gensfen");

#[test]
fn real_native_gensfen_concatenates_psv_and_game_id_sidecar_in_lockstep() {
    let dir = TempDir::new().unwrap();
    let out_dir = dir.path().join("out");
    let eval_file = dir.path().join("zero.nnue");
    let sidecar = dir.path().join("game_ids.bin");
    write_sparse_zero_halfkp(&eval_file);

    let result = Command::new(BIN)
        .args([
            "--out-dir",
            out_dir.to_str().unwrap(),
            "--eval-file",
            eval_file.to_str().unwrap(),
            "--games",
            "2",
            "--max-moves",
            "2",
            "--depth",
            "1",
            "--concurrency",
            "2",
            "--hash-mb",
            "1",
            "--dedup-hash-size",
            "0",
            "--startpos-no-repeat=false",
            "--emit-game-id-sidecar",
            sidecar.to_str().unwrap(),
        ])
        .output()
        .unwrap();
    assert!(result.status.success(), "{}", String::from_utf8_lossy(&result.stderr));

    let psv = out_dir.join("gensfen.psv");
    let psv_records = std::fs::metadata(psv).unwrap().len() as usize / PackedSfenValue::SIZE;
    let sidecar_bytes = std::fs::read(sidecar).unwrap();
    assert_eq!(sidecar_bytes.len() % 4, 0);
    let game_ids: Vec<u32> = sidecar_bytes
        .as_chunks::<4>()
        .0
        .iter()
        .map(|bytes| u32::from_le_bytes(*bytes))
        .collect();
    assert!(psv_records > 0);
    assert_eq!(psv_records, game_ids.len());

    let result_ids: HashSet<u32> =
        BufReader::new(File::open(out_dir.join("gensfen.jsonl")).unwrap())
            .lines()
            .map(|line| serde_json::from_str::<Value>(&line.unwrap()).unwrap())
            .filter(|value| value["type"] == "result")
            .map(|value| value["game_id"].as_u64().unwrap() as u32)
            .collect();
    assert_eq!(result_ids, HashSet::from([1, 2]));
    assert!(game_ids.iter().all(|game_id| result_ids.contains(game_id)));

    let meta: Value = serde_json::from_str(
        std::fs::read_to_string(out_dir.join("gensfen.jsonl"))
            .unwrap()
            .lines()
            .next()
            .unwrap(),
    )
    .unwrap();
    let native_sha = meta["fingerprint"]["engine"]["sha256_black"].as_str().unwrap();
    assert_eq!(native_sha.len(), 64);
    assert_eq!(native_sha, meta["fingerprint"]["engine"]["sha256_white"].as_str().unwrap());

    for worker in 0..2 {
        assert!(!out_dir.join(format!("gensfen.w{worker}.jsonl")).exists());
        assert!(!out_dir.join(format!("gensfen.w{worker}.psv")).exists());
        assert!(!out_dir.join(format!("gensfen.w{worker}.game_ids.bin")).exists());
    }
}

#[cfg(feature = "search-tree-sample")]
#[test]
fn real_native_gensfen_tree_sample_is_reproducible_and_resumable() {
    let dir = TempDir::new().unwrap();
    let eval_file = dir.path().join("zero.nnue");
    write_sparse_zero_halfkp(&eval_file);
    let run = |name: &str, resume: bool, probability: &str, fault: Option<&str>| {
        let out = dir.path().join(name);
        let tree = out.join("samples.psv");
        let mut command = Command::new(BIN);
        command.args([
            "--out-dir",
            out.to_str().unwrap(),
            "--eval-file",
            eval_file.to_str().unwrap(),
            "--games",
            "2",
            "--max-moves",
            "3",
            "--depth",
            "2",
            "--concurrency",
            "1",
            "--hash-mb",
            "1",
            "--dedup-hash-size",
            "0",
            "--startpos-no-repeat=false",
            "--shuffle-seed",
            "123",
            "--tree-sample-p",
            probability,
            "--tree-sample-out",
            tree.to_str().unwrap(),
        ]);
        if resume {
            command.arg("--resume");
        }
        if let Some(fault) = fault {
            command.env("RSHOGI_GENSFEN_FAULT", fault);
        }
        command.output().unwrap()
    };
    for name in ["first", "second"] {
        let result = run(name, false, "1", None);
        assert!(result.status.success(), "{}", String::from_utf8_lossy(&result.stderr));
        assert!(String::from_utf8_lossy(&result.stdout).contains("records_written="));
    }
    let first = std::fs::read(dir.path().join("first/samples.psv")).unwrap();
    assert!(!first.is_empty());
    assert_eq!(first.len() % PackedSfenValue::SIZE, 0);
    for bytes in first.as_chunks::<{ PackedSfenValue::SIZE }>().0 {
        let record = PackedSfenValue::from_bytes(bytes).unwrap();
        assert_ne!(record.score, 0, "score は静的評価値で、0 は使わない");
        assert_eq!((record.move16, record.game_result, record.padding), (0, 0, 2));
        assert!(record.game_ply >= 1);
    }
    assert_eq!(first, std::fs::read(dir.path().join("second/samples.psv")).unwrap());
    let resumed = run("first", true, "1", None);
    assert!(resumed.status.success(), "{}", String::from_utf8_lossy(&resumed.stderr));
    assert_eq!(first, std::fs::read(dir.path().join("first/samples.psv")).unwrap());
    let mismatch = run("first", true, "0.5", None);
    assert!(!mismatch.status.success());
    assert!(String::from_utf8_lossy(&mismatch.stderr).contains("fingerprint mismatch"));

    let failed = run("interrupted", false, "1", Some("before_result:2"));
    assert!(!failed.status.success(), "fault injection did not fail");
    let recovered = run("interrupted", true, "1", None);
    assert!(recovered.status.success(), "{}", String::from_utf8_lossy(&recovered.stderr));
    assert_eq!(first, std::fs::read(dir.path().join("interrupted/samples.psv")).unwrap());
}
