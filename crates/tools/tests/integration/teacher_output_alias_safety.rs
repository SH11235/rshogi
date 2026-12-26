use std::fs;
use std::path::Path;
use std::process::{Command, Output};

use tempfile::TempDir;
use tools::packed_sfen::{PackedSfenValue, unpack_sfen};

const JSONL: &str = env!("CARGO_BIN_EXE_psv_to_jsonl");
const FILTER: &str = env!("CARGO_BIN_EXE_filter_teacher_data");
const FIX: &str = env!("CARGO_BIN_EXE_fix_scores");

fn record() -> Vec<u8> {
    include_bytes!("../fixtures/psv_to_hcpe3_yaneuraou_sample.psv")[..40].to_vec()
}

fn assert_success(output: &Output) {
    assert!(
        output.status.success(),
        "stdout={}\nstderr={}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}

fn assert_rejected(output: &Output) {
    assert!(
        !output.status.success(),
        "unexpected success: stdout={}\nstderr={}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}

fn fix_command(original: &Path, preprocessed: &Path) -> Command {
    let mut command = Command::new(FIX);
    command.arg("--original").arg(original).arg("--preprocessed").arg(preprocessed);
    command.args(["--sample-count", "0"]);
    command
}

fn preprocessed_record() -> Vec<u8> {
    let mut bytes = record();
    bytes[32..34].copy_from_slice(&1234i16.to_le_bytes());
    bytes
}

#[test]
fn hardlinked_outputs_are_rejected_without_changing_inputs() {
    let run = |bytes: &[u8], command: &dyn Fn(&Path, &Path) -> Command| {
        let dir = TempDir::new().unwrap();
        let input = dir.path().join("input.psv");
        let output = dir.path().join("output.psv");
        fs::write(&input, bytes).unwrap();
        fs::hard_link(&input, &output).unwrap();
        assert_rejected(&command(&input, &output).output().unwrap());
        assert_eq!(fs::read(&input).unwrap(), bytes);
    };
    for binary in [JSONL, FILTER] {
        run(&record(), &|input, output| {
            let mut command = Command::new(binary);
            command.arg("--input").arg(input).arg("--output").arg(output);
            command
        });
    }
    run(&record(), &|input, output| {
        let preprocessed = input.with_file_name("preprocessed.psv");
        fs::write(&preprocessed, preprocessed_record()).unwrap();
        let mut command = fix_command(input, &preprocessed);
        command.arg("--output").arg(output).arg("--yes");
        command
    });
}

#[test]
fn jsonl_distinct_output_preserves_record_content() {
    let dir = TempDir::new().unwrap();
    let bytes = record();
    fs::write(dir.path().join("input.psv"), &bytes).unwrap();
    let result = Command::new(JSONL)
        .current_dir(dir.path())
        .args(["--input", "input.psv", "--output", "output.jsonl"])
        .output()
        .unwrap();
    assert_success(&result);
    let psv = PackedSfenValue::from_bytes(&bytes).unwrap();
    let json: serde_json::Value =
        serde_json::from_slice(&fs::read(dir.path().join("output.jsonl")).unwrap()).unwrap();
    assert_eq!(json["sfen"], unpack_sfen(&psv.sfen).unwrap());
    assert_eq!(json["score"], 136);
    assert_eq!(json["best_move"], "1g1f");
    assert_eq!(json["depth"], 0);
    assert_eq!(json["nodes"], 0);
    assert_eq!(fs::read(dir.path().join("input.psv")).unwrap(), bytes);
}

#[test]
fn fix_preserves_preview_and_supports_distinct_and_in_place_outputs() {
    let original_bytes = record();
    let prep_bytes = preprocessed_record();
    for in_place in [false, true] {
        for explicit in [false, true] {
            if !in_place && !explicit {
                continue;
            }
            let dir = TempDir::new().unwrap();
            let original = dir.path().join("original.psv");
            let prep = dir.path().join("preprocessed.psv");
            let output = if in_place {
                prep.clone()
            } else {
                dir.path().join("output.psv")
            };
            fs::write(&original, &original_bytes).unwrap();
            fs::write(&prep, &prep_bytes).unwrap();
            let mut preview = fix_command(&original, &prep);
            if explicit {
                preview.arg("--output").arg(&output);
            }
            assert_success(&preview.output().unwrap());
            assert_eq!(fs::read(&prep).unwrap(), prep_bytes);
            if !in_place {
                assert!(!output.exists());
            }
            let mut fix = fix_command(&original, &prep);
            fix.arg("--yes");
            if explicit {
                fix.arg("--output").arg(&output);
            }
            assert_success(&fix.output().unwrap());
            assert_eq!(fs::read(&output).unwrap(), original_bytes);
            assert_eq!(fs::read(&original).unwrap(), original_bytes);
            if !in_place {
                assert_eq!(fs::read(&prep).unwrap(), prep_bytes);
            }
        }
    }
}
