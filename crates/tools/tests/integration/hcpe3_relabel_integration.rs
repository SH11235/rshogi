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

#[test]
fn single_mix_preserves_other_field_and_allows_pawn_nonpromotion() {
    let mut position = Position::new();
    position.set_sfen("4k4/9/9/2P6/9/9/9/9/4K4 b 2R2B4G4S4N4L17P 1").unwrap();
    let mut raw = pack_position_hcp(&position).to_vec();
    raw.extend([1, 0, 1, 0]);
    ply(&mut raw, "7d7c+", -317, "7d7c+", 23);
    raw[40..42].copy_from_slice(&2u16.to_le_bytes());
    let code = move_to_hcpe_move16(Move::from_usi("7d7c").unwrap());
    raw.extend(code.to_le_bytes());
    raw.extend(7u16.to_le_bytes());
    for (alpha_p, alpha_v) in [("0", "1"), ("1", "0")] {
        let mix = Options::parse_from(["test", "--alpha-p", alpha_p, "--alpha-v", alpha_v]).mix;
        let mut actual = Vec::new();
        relabel(&raw[..], &mut actual, &mix, 1, |positions, values, logits| {
            let pos = &positions[0];
            let mv = pos.to_move(Move::from_usi("7d7c").unwrap()).unwrap();
            logits.resize(MAX_MOVE_LABEL_NUM, -20.0);
            logits[make_move_label(mv, pos.side_to_move())] = 20.0;
            values.push(0.5);
            Ok(())
        })
        .unwrap();
        let mut expected = raw.clone();
        if alpha_p == "0" {
            expected[38..40].copy_from_slice(&0i16.to_le_bytes());
        } else {
            expected.truncate(40);
            expected.extend(1u16.to_le_bytes());
            expected.extend(code.to_le_bytes());
            expected.extend(u16::MAX.to_le_bytes());
        }
        assert_eq!(actual, expected);
    }
}

#[test]
fn relabeled_mate_tail_is_excluded_from_training_rows() {
    let mut position = Position::new();
    position.set_hirate();
    let mut raw = pack_position_hcp(&position).to_vec();
    raw.extend([3, 0, 1, 0]);
    ply(&mut raw, "7g7f", 310, "7g7f", 1);
    ply(&mut raw, "3c3d", -30_000, "3c3d", 1);
    ply(&mut raw, "2g2f", 30_000, "2g2f", 1);
    let mix = Options::parse_from(["test", "--alpha-v", "1"]).mix;
    let mut actual = Vec::new();
    relabel(&raw[..], &mut actual, &mix, 2, |positions, values, logits| {
        values.resize(positions.len(), 0.5);
        logits.resize(positions.len() * MAX_MOVE_LABEL_NUM, 0.0);
        Ok(())
    })
    .unwrap();
    raw[38..40].copy_from_slice(&0i16.to_le_bytes());
    assert_eq!(actual, raw);
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("mixed.hcpe3");
    fs::write(&path, actual).unwrap();
    let result = Command::new(env!("CARGO_BIN_EXE_hcpe3_to_dl_rows"))
        .arg("--exclude-mate-tail")
        .arg(&path)
        .output()
        .unwrap();
    assert!(result.status.success(), "{}", String::from_utf8_lossy(&result.stderr));
    assert_eq!(&result.stdout[42..44], &1u16.to_le_bytes());
    assert_eq!(&result.stdout[44..46], &0u16.to_le_bytes());
}

#[test]
fn relabel_reports_game_number_for_read_and_replay_errors() {
    let sample = include_bytes!("../fixtures/psv_to_hcpe3_sample.hcpe3");
    let mut good = sample[..36].to_vec();
    good[32..34].copy_from_slice(&0u16.to_le_bytes());
    let mut illegal = good.clone();
    illegal[32..34].copy_from_slice(&1u16.to_le_bytes());
    ply(&mut illegal, "7g7e", 0, "7g7e", 1);
    let mix = Options::parse_from(["test", "--alpha-v", "1"]).mix;
    for bad in [&illegal[..], &good[..4]] {
        let input = [&good[..], bad].concat();
        let error = relabel(&input[..], Vec::new(), &mix, 1, |_, _, _| unreachable!()).unwrap_err();
        assert_eq!(error.to_string(), "対局 2");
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
