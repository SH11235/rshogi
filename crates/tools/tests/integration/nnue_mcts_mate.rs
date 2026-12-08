use super::nnue_fixture::write_sparse_zero_halfkp;
use anyhow::Result;
use rshogi_core::position::Position;
use rshogi_core::types::Move;
use std::process::Command;
use tools::hcpe3::{read_game_header, read_move_header};
use tools::packed_sfen::{move_to_hcpe_move16, pack_position_hcp};

#[test]
fn mating_move_ends_the_game_without_a_training_row() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let net = dir.path().join("zero.nnue");
    write_sparse_zero_halfkp(&net);
    let start = dir.path().join("start.hcp");
    for (sfen, mating_move, winner) in [
        ("7lk/6R2/9/9/9/9/9/9/4K4 b G 1", "G*1b", 1),
        ("4k4/9/9/9/9/9/9/2r6/KL7 w g 1", "G*9h", 2),
    ] {
        let output = dir.path().join(format!("game-{winner}.hcpe3"));
        let diag = dir.path().join(format!("diag-{winner}.jsonl"));
        let mut position = Position::new();
        position.set_sfen(sfen)?;
        let hcp = pack_position_hcp(&position);
        std::fs::write(&start, hcp)?;
        let generated = Command::new(env!("CARGO_BIN_EXE_nnue_mcts_gensfen"))
            .arg("--eval-file")
            .arg(&net)
            .arg("--startpos-file")
            .arg(&start)
            .arg("--output")
            .arg(&output)
            .arg("--diagnostics")
            .arg(&diag)
            .args([
                "--games",
                "1",
                "--visits",
                "2",
                "--cheap-visits",
                "2",
                "--cheap-probability",
                "1",
                "--root-dfpn-nodes-limit",
                "1000",
                "--leaf-dfpn-nodes-limit",
                "40",
                "--resign-threshold",
                "0.6",
                "--resign-consecutive",
                "1",
                "--root-dirichlet-weight",
                "0.25",
                "--root-forced-visits-coeff",
                "2",
            ])
            .output()?;
        assert!(generated.status.success(), "{}", String::from_utf8_lossy(&generated.stderr));
        let bytes = std::fs::read(&output)?;
        let mut reader = bytes.as_slice();
        let header = read_game_header(&mut reader)?.unwrap();
        assert_eq!(header.hcp, hcp);
        assert_eq!((header.move_count, header.result, header.end_flags), (1, winner, 0));
        let ply = read_move_header(&mut reader)?;
        assert_eq!(ply.move16, move_to_hcpe_move16(Move::from_usi(mating_move).unwrap()));
        assert_eq!((ply.eval, ply.candidate_count), (30000, 0));
        assert!(reader.is_empty());
        let diagnostic: serde_json::Value = serde_json::from_slice(&std::fs::read(&diag)?)?;
        assert_eq!(
            diagnostic,
            serde_json::json!({
                "game": 1, "ply": 1, "played": mating_move,
                "static_value": null, "search_value": 1.0, "candidates": []
            })
        );
        let rows = Command::new(env!("CARGO_BIN_EXE_hcpe3_to_dl_rows")).arg(&output).output()?;
        assert!(rows.status.success(), "{}", String::from_utf8_lossy(&rows.stderr));
        // 形式ヘッダーと対局キーの後に、本譜の手数と学習行数が並ぶ。
        assert_eq!(&rows.stdout[8 + 32..], &[1, 0, 0, 0]);
    }
    Ok(())
}
