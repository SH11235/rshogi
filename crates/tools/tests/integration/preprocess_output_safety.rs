use std::fs;
use std::path::Path;
use std::process::Command;

use rshogi_core::position::Position;
use tools::packed_sfen::{PackedSfenValue, pack_position};

fn command(input: &Path, output: &Path, mask: &Path) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_preprocess_psv"));
    command
        .arg("--input")
        .arg(input)
        .arg("--output")
        .arg(output)
        .arg("--moved-mask")
        .arg(mask)
        .arg("--threads")
        .arg("1");
    command
}

#[test]
fn all_outputs_protect_input_and_declared_resources_before_model_load() {
    for resource_index in 0..3 {
        for output_index in 0..4 {
            for hardlink in [false, true] {
                let dir = tempfile::tempdir().unwrap();
                let input = dir.path().join("input.psv");
                let nnue = dir.path().join("model.nnue");
                let coeff = dir.path().join("coeff.bin");
                let mut output = dir.path().join("output.psv");
                let mut mask = dir.path().join("mask.bits");
                let resources = [&input, &nnue, &coeff];
                for path in resources {
                    fs::write(path, b"protected bytes").unwrap();
                }
                let resource = resources[resource_index];
                let target = match output_index {
                    0 => output.clone(),
                    1 => mask.clone(),
                    2 => dir.path().join("output.psv.tmp"),
                    _ => dir.path().join("mask.bits.tmp"),
                };
                if hardlink {
                    fs::hard_link(resource, &target).unwrap();
                } else {
                    match output_index {
                        0 => output = resource.clone(),
                        1 => mask = resource.clone(),
                        _ => {
                            fs::rename(resource, &target).unwrap();
                        }
                    }
                }
                let actual_resource = if !hardlink && output_index >= 2 {
                    &target
                } else {
                    resource
                };
                let actual_input = if resource_index == 0 {
                    actual_resource
                } else {
                    &input
                };
                let mut cmd = command(actual_input, &output, &mask);
                cmd.arg("--nnue").arg(if resource_index == 1 {
                    actual_resource
                } else {
                    &nnue
                });
                cmd.arg("--ls-progress-coeff").arg(if resource_index == 2 {
                    actual_resource
                } else {
                    &coeff
                });
                let result = cmd.output().unwrap();
                let stderr = String::from_utf8_lossy(&result.stderr);
                assert!(!result.status.success(), "{stderr}");
                assert!(stderr.contains("Output path"), "{stderr}");
                assert_eq!(fs::read(actual_resource).unwrap(), b"protected bytes");
                if hardlink {
                    assert_eq!(fs::read(target).unwrap(), b"protected bytes");
                }
            }
        }
    }
}

#[cfg(unix)]
#[test]
fn staging_symlinks_do_not_touch_unrelated_or_missing_targets() {
    for missing in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        let input = dir.path().join("input.psv");
        let output = dir.path().join("output.psv");
        let mask = dir.path().join("mask.bits");
        let staging = dir.path().join("output.psv.tmp");
        let target = dir.path().join("unrelated.bin");
        fs::write(&input, []).unwrap();
        if !missing {
            fs::write(&target, b"untouched").unwrap();
        }
        std::os::unix::fs::symlink(&target, &staging).unwrap();
        let result = command(&input, &output, &mask).output().unwrap();
        assert!(!result.status.success());
        assert!(String::from_utf8_lossy(&result.stderr).contains("symlink"));
        assert!(fs::symlink_metadata(staging).unwrap().file_type().is_symlink());
        if missing {
            assert!(!target.exists());
        } else {
            assert_eq!(fs::read(target).unwrap(), b"untouched");
        }
    }
}

#[test]
fn unused_but_declared_coefficients_must_exist() {
    let dir = tempfile::tempdir().unwrap();
    let input = dir.path().join("input.psv");
    let output = dir.path().join("output.psv");
    fs::write(&input, []).unwrap();
    fs::write(&output, b"previous output").unwrap();
    let result = command(&input, &output, &dir.path().join("mask.bits"))
        .arg("--ls-progress-coeff")
        .arg(dir.path().join("missing.bin"))
        .output()
        .unwrap();
    assert!(!result.status.success());
    assert_eq!(fs::read(output).unwrap(), b"previous output");
}

fn record(sfen: &str, second_score: i16) -> [u8; PackedSfenValue::SIZE] {
    let mut pos = Position::new();
    pos.set_sfen(sfen).unwrap();
    PackedSfenValue {
        sfen: pack_position(&pos),
        score: 723,
        move16: u16::from_le_bytes(second_score.to_le_bytes()),
        game_ply: 1,
        game_result: 1,
        padding: 2,
    }
    .to_bytes()
}

const QUIET: &str = "lnsgkgsnl/1r5b1/ppppppppp/9/9/9/PPPPPPPPP/1B5R1/LNSGKGSNL b - 1";
const CAPTURE: &str = "4k4/9/9/9/4p4/4P4/9/9/4K4 b - 1";
const IN_CHECK: &str = "4k4/9/9/9/4r4/9/9/9/4K4 b - 1";

fn mask_command(input: &Path, dir: &Path) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_preprocess_psv"));
    command.arg("--input").arg(input).arg("--moved-mask").arg(dir.join("mask.bits"));
    command
}

fn with_leaf_outputs<'a>(command: &'a mut Command, dir: &Path) -> &'a mut Command {
    command
        .arg("--moved-leaf")
        .arg(dir.join("moved.psv"))
        .arg("--moved-leaf-index")
        .arg(dir.join("moved.idx"))
}

#[test]
fn mask_and_moved_leaves_match_full_output_across_thread_counts() {
    let dir = tempfile::tempdir().unwrap();
    let input = dir.path().join("input.psv");
    let quiet = record(QUIET, -1);
    let capture = record(CAPTURE, i16::MIN);
    let records = [
        quiet, capture, quiet, quiet, quiet, quiet, quiet, capture, capture, capture,
    ];
    let original = records.concat();
    fs::write(&input, &original).unwrap();
    let mut baseline = None;
    for (case, threads, full_output) in [
        ("full-one", "1", true),
        ("full-four", "4", true),
        ("mask-one", "1", false),
        ("mask-four", "4", false),
    ] {
        let out_dir = dir.path().join(case);
        fs::create_dir(&out_dir).unwrap();
        let full = out_dir.join("full.psv");
        let mut command = mask_command(&input, &out_dir);
        with_leaf_outputs(&mut command, &out_dir).args(["--threads", threads, "--limit", "9"]);
        if full_output {
            command.arg("--output").arg(&full);
        }
        let result = command.output().unwrap();
        let stderr = String::from_utf8_lossy(&result.stderr);
        assert!(result.status.success(), "{stderr}");
        assert!(stderr.contains("Moved: 3 (33.33%)"), "{stderr}");

        let mask = fs::read(out_dir.join("mask.bits")).unwrap();
        let leaf = fs::read(out_dir.join("moved.psv")).unwrap();
        let index = fs::read(out_dir.join("moved.idx")).unwrap();
        let positions = [1u64, 7, 8];
        assert_eq!(mask, [0b1000_0010, 0b0000_0001]);
        assert_eq!(index, positions.map(u64::to_le_bytes).concat());
        assert_eq!(leaf.len(), positions.len() * PackedSfenValue::SIZE);
        let (leaf_records, _) = leaf.as_chunks::<{ PackedSfenValue::SIZE }>();
        for bytes in leaf_records {
            let leaf_record = PackedSfenValue::from_bytes(bytes).unwrap();
            assert_eq!(leaf_record.move16, 0);
            assert_eq!(leaf_record.score, -723);
        }

        let full_bytes = if full_output {
            let full = fs::read(full).unwrap();
            assert_eq!(full.len(), 9 * PackedSfenValue::SIZE);
            let (rows, _) = full.as_chunks::<{ PackedSfenValue::SIZE }>();
            let expected_leaves = positions.map(|index| rows[index as usize]).concat();
            assert_eq!(leaf, expected_leaves);
            Some(full)
        } else {
            assert!(!full.exists());
            None
        };
        if let Some((first_mask, first_leaf, first_index, first_full)) = &baseline {
            assert_eq!(&mask, first_mask);
            assert_eq!(&leaf, first_leaf);
            assert_eq!(&index, first_index);
            if let Some(full) = full_bytes {
                assert_eq!(&full, first_full);
            }
        } else {
            baseline = Some((mask, leaf, index, full_bytes.unwrap()));
        }
    }
    let mask = dir.path().join("mask.bits");
    fs::write(&mask, b"old mask").unwrap();
    let result = mask_command(&input, dir.path()).args(["--limit", "9"]).output().unwrap();
    assert!(result.status.success(), "{}", String::from_utf8_lossy(&result.stderr));
    assert_eq!(fs::read(mask).unwrap(), baseline.unwrap().0);
    assert_eq!(fs::read(input).unwrap(), original);
}

#[test]
fn moved_leaf_indices_keep_physical_input_offsets_after_skips_and_errors() {
    let dir = tempfile::tempdir().unwrap();
    let input = dir.path().join("input.psv");
    let full = dir.path().join("full.psv");
    let records = [
        record(IN_CHECK, -1),
        record(CAPTURE, -1),
        [0xff; PackedSfenValue::SIZE],
        record(QUIET, -1),
        record(CAPTURE, -1),
    ];
    fs::write(&input, records.concat()).unwrap();
    let result = with_leaf_outputs(&mut mask_command(&input, dir.path()), dir.path())
        .arg("--output")
        .arg(&full)
        .arg("--skip-in-check")
        .output()
        .unwrap();
    assert!(result.status.success(), "{}", String::from_utf8_lossy(&result.stderr));
    assert_eq!(fs::read(dir.path().join("mask.bits")).unwrap(), [0b0000_0101]);
    assert_eq!(
        fs::read(dir.path().join("moved.idx")).unwrap(),
        [1u64, 4].map(u64::to_le_bytes).concat()
    );
    let full = fs::read(full).unwrap();
    assert_eq!(full.len(), 3 * PackedSfenValue::SIZE);
    let (rows, _) = full.as_chunks::<{ PackedSfenValue::SIZE }>();
    assert_eq!(fs::read(dir.path().join("moved.psv")).unwrap(), [rows[0], rows[2]].concat());
}

#[test]
fn invalid_output_combinations_fail_before_creating_files() {
    let dir = tempfile::tempdir().unwrap();
    let input = dir.path().join("input.psv");
    fs::write(&input, []).unwrap();
    for (arg, required) in [
        ("--skip-in-check", "--output"),
        ("--moved-leaf", "--moved-leaf-index"),
        ("--moved-leaf-index", "--moved-leaf"),
    ] {
        let mut command = mask_command(&input, dir.path());
        command.arg(arg);
        if arg != "--skip-in-check" {
            command.arg(dir.path().join("unpaired"));
        }
        let result = command.output().unwrap();
        let stderr = String::from_utf8_lossy(&result.stderr);
        assert!(!result.status.success(), "{stderr}");
        assert!(stderr.contains(required), "{stderr}");
    }
    let result = Command::new(env!("CARGO_BIN_EXE_preprocess_psv"))
        .arg("--input")
        .arg(&input)
        .output()
        .unwrap();
    assert!(!result.status.success());
    assert!(String::from_utf8_lossy(&result.stderr).contains("--output"));
    assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 1);
}

#[test]
fn mask_mode_fails_with_input_index_and_cleans_all_staging_files() {
    let dir = tempfile::tempdir().unwrap();
    let input = dir.path().join("input.psv");
    let mut data = [record(QUIET, -1), record(CAPTURE, -1)].concat();
    let mut invalid_result = record(CAPTURE, -1);
    invalid_result[38] = 0x80;
    for invalid in [
        &[0xff; PackedSfenValue::SIZE][..],
        &[0xff; 3][..],
        &invalid_result,
    ] {
        data.truncate(2 * PackedSfenValue::SIZE);
        data.extend(invalid);
        fs::write(&input, &data).unwrap();
        let result = with_leaf_outputs(&mut mask_command(&input, dir.path()), dir.path())
            .output()
            .unwrap();
        let stderr = String::from_utf8_lossy(&result.stderr);
        assert!(!result.status.success(), "{stderr}");
        assert!(stderr.contains("input record 2"), "{stderr}");
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 1);
    }
}

#[test]
fn invalid_index_destination_preserves_existing_outputs() {
    let dir = tempfile::tempdir().unwrap();
    let input = dir.path().join("input.psv");
    let mask = dir.path().join("mask.bits");
    let leaf = dir.path().join("moved.psv");
    let index = dir.path().join("moved.idx");
    fs::write(&input, []).unwrap();
    fs::write(&mask, b"previous mask").unwrap();
    fs::write(&leaf, b"previous leaf").unwrap();
    fs::create_dir(&index).unwrap();

    let result = with_leaf_outputs(&mut mask_command(&input, dir.path()), dir.path())
        .output()
        .unwrap();
    let stderr = String::from_utf8_lossy(&result.stderr);
    assert!(!result.status.success(), "{stderr}");
    assert!(stderr.contains("Output path is not a regular file"), "{stderr}");
    assert_eq!(fs::read(&mask).unwrap(), b"previous mask");
    assert_eq!(fs::read(&leaf).unwrap(), b"previous leaf");
    assert!(index.is_dir());
    assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 4);
}
