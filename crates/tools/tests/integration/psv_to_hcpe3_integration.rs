//! psv_to_hcpe3 の bit 一致 / 決定性 integration テスト
//!
//! `tests/fixtures/psv_to_hcpe3_yaneuraou_sample.psv` を入力に、cshogi 製オラクル
//! （`psv_to_hcpe3.py` / dlshogi `psv_to_hcpe.py`）の出力 `.hcpe3` / `.hcpe` と
//! byte 完全一致することを確認する。旧形式 fixture は混入ガードの回帰テストに使う。

use std::path::{Path, PathBuf};
use std::process::Command;

const BIN: &str = env!("CARGO_BIN_EXE_psv_to_hcpe3");

fn fixture(name: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures").join(name)
}

fn run(input: &Path, output: &Path, format: &str, threads: &str, chunk: &str) {
    let status = Command::new(BIN)
        .args([
            "--input",
            input.to_str().unwrap(),
            "--output",
            output.to_str().unwrap(),
            "--format",
            format,
            "--threads",
            threads,
            "--chunk",
            chunk,
        ])
        .status()
        .expect("failed to run psv_to_hcpe3");
    assert!(status.success(), "psv_to_hcpe3 exited with failure");
}

#[test]
fn legacy_move16_fixture_is_rejected() {
    let input = fixture("psv_to_hcpe3_sample.psv");
    let dir = tempfile::tempdir().unwrap();
    let out = dir.path().join("legacy.bin");
    let status = Command::new(BIN)
        .args([
            "--input",
            input.to_str().unwrap(),
            "--output",
            out.to_str().unwrap(),
        ])
        .status()
        .expect("failed to run psv_to_hcpe3");
    assert!(!status.success(), "legacy move16 input must be rejected");
}

#[test]
fn hardlinked_input_aliases_are_rejected_without_modifying_files() {
    for staging_alias in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        let input = dir.path().join("input.psv");
        let output = dir.path().join("output.hcpe3");
        let original = std::fs::read(fixture("psv_to_hcpe3_yaneuraou_sample.psv")).unwrap();
        std::fs::write(&input, &original).unwrap();
        let alias = if staging_alias {
            std::fs::write(&output, b"existing output").unwrap();
            tools::common::io::partial_path(&output)
        } else {
            output.clone()
        };
        std::fs::hard_link(&input, &alias).unwrap();

        let result = Command::new(BIN)
            .args(["--input"])
            .arg(&input)
            .arg("--output")
            .arg(&output)
            .output()
            .unwrap();

        assert!(!result.status.success(), "input alias must be rejected");
        assert_eq!(std::fs::read(&input).unwrap(), original);
        assert_eq!(std::fs::read(&alias).unwrap(), original);
        if staging_alias {
            assert_eq!(std::fs::read(&output).unwrap(), b"existing output");
        } else {
            assert!(!tools::common::io::partial_path(&output).exists());
        }
    }
}

// 実 YaneuraOu PSV 形式（成り=bit15 / 駒打ち=bit14+from=駒種）の move16 を含む fixture。
// 旧 0x1800 減算方式は bit15 の成りを誤変換するため、この fixture は回帰ガードになる。
#[test]
fn hcpe3_matches_cshogi_oracle_for_psv_drop_and_promote() {
    let input = fixture("psv_to_hcpe3_yaneuraou_sample.psv");
    let expected = std::fs::read(fixture("psv_to_hcpe3_yaneuraou_sample.hcpe3")).unwrap();
    let dir = tempfile::tempdir().unwrap();
    let out = dir.path().join("yo.hcpe3");
    for (threads, chunk) in [("1", "200000"), ("4", "7")] {
        run(&input, &out, "hcpe3", threads, chunk);
        assert_eq!(
            std::fs::read(&out).unwrap(),
            expected,
            "threads={threads}: PSV (bit15 promote / bit14 drop) must byte-match the cshogi oracle"
        );
    }
}

#[test]
fn hcpe_matches_cshogi_oracle_for_psv_drop_and_promote() {
    let input = fixture("psv_to_hcpe3_yaneuraou_sample.psv");
    let expected = std::fs::read(fixture("psv_to_hcpe3_yaneuraou_sample.hcpe")).unwrap();
    let dir = tempfile::tempdir().unwrap();
    let out = dir.path().join("yo.hcpe");
    run(&input, &out, "hcpe", "1", "200000");
    assert_eq!(
        std::fs::read(&out).unwrap(),
        expected,
        "PSV hcpe output must byte-match the cshogi oracle"
    );
}
