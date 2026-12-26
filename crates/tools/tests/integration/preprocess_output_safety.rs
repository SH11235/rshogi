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
        for target_name in ["output.psv", "mask.bits", "output.psv.tmp", "mask.bits.tmp"] {
            let dir = tempfile::tempdir().unwrap();
            let paths = ["input.psv", "model.nnue", "coeff.bin"].map(|name| dir.path().join(name));
            for path in &paths {
                fs::write(path, b"protected bytes").unwrap();
            }
            fs::hard_link(&paths[resource_index], dir.path().join(target_name)).unwrap();
            let result =
                command(&paths[0], &dir.path().join("output.psv"), &dir.path().join("mask.bits"))
                    .arg("--nnue")
                    .arg(&paths[1])
                    .arg("--ls-progress-coeff")
                    .arg(&paths[2])
                    .output()
                    .unwrap();
            let stderr = String::from_utf8_lossy(&result.stderr);
            assert!(!result.status.success(), "{stderr}");
            assert!(stderr.contains("Output path"), "{stderr}");
            assert_eq!(fs::read(&paths[resource_index]).unwrap(), b"protected bytes");
        }
    }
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
