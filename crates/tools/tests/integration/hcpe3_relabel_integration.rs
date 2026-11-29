use std::{fs, path::Path, process::Command};

use clap::Parser;
use rshogi_core::{position::Position, types::Move};
use rshogi_dl::features::{MAX_MOVE_LABEL_NUM, make_move_label};
use tools::{
    hcpe3::relabel::{Mix, relabel},
    packed_sfen::{move_to_hcpe_move16, pack_position_hcp},
};

#[derive(Parser)]
struct Options {
    #[command(flatten)]
    mix: Mix,
}

fn ply(raw: &mut Vec<u8>, played: &str, eval: i16, candidate: &str, visits: u16) {
    for n in [
        move_to_hcpe_move16(Move::from_usi(played).unwrap()),
        eval as u16,
        1,
        move_to_hcpe_move16(Move::from_usi(candidate).unwrap()),
        visits,
    ] {
        raw.extend(n.to_le_bytes());
    }
}

fn rows(path: &Path, weight: &str) -> Vec<u8> {
    let result = Command::new(env!("CARGO_BIN_EXE_hcpe3_to_dl_rows"))
        .args(["--value-eval-weight", weight])
        .arg(path)
        .output()
        .unwrap();
    assert!(result.status.success(), "{}", String::from_utf8_lossy(&result.stderr));
    result.stdout
}

#[test]
fn mixed_hcpe3_matches_expected_policy_and_value_in_training_rows() {
    let mut position = Position::new();
    position.set_hirate();
    let mut header = pack_position_hcp(&position).to_vec();
    header.extend([3, 0, 1 | 8, 13]);
    ply(&mut header, "7g7f", 413, "7g7f", 0);
    let mut input = header.clone();
    ply(&mut input, "3c3d", -200, "3c3d", 19);
    ply(&mut input, "2g2f", 700, "2g2f", 37);
    let dir = tempfile::tempdir().unwrap();
    let actual_path = dir.path().join("actual.hcpe3");
    let expected_path = dir.path().join("expected.hcpe3");
    for alpha in ["0", "1"] {
        let mix = Options::parse_from(["test", "--alpha-p", alpha, "--alpha-v", alpha]).mix;
        let mut actual = Vec::new();
        relabel(input.as_slice(), &mut actual, &mix, 3, |positions, values, policy| {
            assert_eq!(alpha, "1");
            assert_eq!(positions.len(), 2);
            for (pos, usi, winrate) in
                [(&positions[0], "8c8d", 0.75), (&positions[1], "6g6f", 0.25)]
            {
                let mv = pos.to_move(Move::from_usi(usi).unwrap()).unwrap();
                let label = make_move_label(mv, pos.side_to_move());
                let offset = policy.len();
                policy.resize(offset + MAX_MOVE_LABEL_NUM, -20.0);
                policy[offset + label] = 20.0;
                values.push(winrate);
            }
            Ok(())
        })
        .unwrap();
        let expected = if alpha == "0" {
            input.clone()
        } else {
            let mut bytes = header.clone();
            let cp = (3.0_f64.ln() / 0.0013226).round() as i16;
            ply(&mut bytes, "3c3d", cp, "8c8d", u16::MAX);
            ply(&mut bytes, "2g2f", -cp, "6g6f", u16::MAX);
            bytes
        };
        assert_eq!(actual, expected);
        fs::write(&actual_path, actual).unwrap();
        fs::write(&expected_path, expected).unwrap();
        for weight in ["0", "0.35", "1"] {
            let actual_rows = rows(&actual_path, weight);
            assert_eq!(actual_rows, rows(&expected_path, weight));
            if alpha == "1" && weight == "0.35" {
                assert_eq!(&actual_rows[..8], b"RSDLHC02");
                let mut pos = Position::new();
                pos.set_hirate();
                let first = pos.to_move(Move::from_usi("7g7f").unwrap()).unwrap();
                pos.do_move(first, pos.gives_check(first));
                let mut offset = 8 + 36;
                for (model_move, played, value, outcome) in
                    [("8c8d", "3c3d", 0.75, 0.0), ("6g6f", "2g2f", 0.25, 1.0)]
                {
                    let row = &actual_rows[offset..];
                    let legal_count =
                        usize::from(u16::from_le_bytes(row[100..102].try_into().unwrap()));
                    assert_eq!(&row[102..104], &1u16.to_le_bytes());
                    let target = f32::from_le_bytes(row[104..108].try_into().unwrap());
                    assert!((target - (0.65 * outcome + 0.35 * value)).abs() < 0.0001);
                    let candidate = 108 + 2 * legal_count;
                    let mv = pos.to_move(Move::from_usi(model_move).unwrap()).unwrap();
                    let label = make_move_label(mv, pos.side_to_move()) as u16;
                    assert_eq!(&row[candidate..candidate + 2], &label.to_le_bytes());
                    assert_eq!(&row[candidate + 2..candidate + 4], &u16::MAX.to_le_bytes());
                    let mv = pos.to_move(Move::from_usi(played).unwrap()).unwrap();
                    pos.do_move(mv, pos.gives_check(mv));
                    offset += candidate + 4;
                }
                assert_eq!(offset, actual_rows.len());
            }
        }
    }
}

#[cfg(feature = "dlshogi-onnx")]
#[test]
fn default_cli_preserves_input_and_default_training_rows() {
    use sha2::{Digest, Sha256};

    let dir = tempfile::tempdir().unwrap();
    let input = dir.path().join("input.hcpe3");
    let sample = include_bytes!("../fixtures/psv_to_hcpe3_sample.hcpe3");
    let mut raw = sample[..36 + 6 + 4].to_vec();
    raw[35] = 13;
    fs::write(&input, raw).unwrap();
    let output = dir.path().join("copy.hcpe3");
    let run = Command::new(env!("CARGO_BIN_EXE_relabel_hcpe3"))
        .arg(&input)
        .arg(&output)
        .output()
        .unwrap();
    assert!(run.status.success(), "{}", String::from_utf8_lossy(&run.stderr));
    assert_eq!(fs::read(&input).unwrap(), fs::read(&output).unwrap());
    let original = rows(&input, "0");
    assert_eq!(
        format!("{:x}", Sha256::digest(&original)),
        "819e5ec9204d29446212abfac2047f71b30f3243be407eb6845b43cc85a4870d"
    );
    assert_eq!(original, rows(&output, "0"));
}
