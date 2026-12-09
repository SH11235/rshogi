//! hcpe3_duplicate_stats が数える行が、hcpe3_to_dl_rows の出す学習行と一致することを確認する。

use std::path::Path;
use std::process::Command;

use rshogi_core::position::Position;
use rshogi_core::types::Move;
use tools::packed_sfen::{move_to_hcpe_move16, pack_position_hcp};

const STATS: &str = env!("CARGO_BIN_EXE_hcpe3_duplicate_stats");
const ROWS: &str = env!("CARGO_BIN_EXE_hcpe3_to_dl_rows");

type PlySpec<'a> = (&'a str, &'a [(&'a str, u16)]);

fn move_code(usi: &str) -> u16 {
    move_to_hcpe_move16(Move::from_usi(usi).unwrap())
}

fn game(plies: &[PlySpec]) -> Vec<u8> {
    let mut position = Position::new();
    position.set_hirate();
    let mut bytes = pack_position_hcp(&position).to_vec();
    bytes.extend_from_slice(&u16::try_from(plies.len()).unwrap().to_le_bytes());
    bytes.extend_from_slice(&[1, 0]);
    for &(played, visits) in plies {
        bytes.extend_from_slice(&move_code(played).to_le_bytes());
        bytes.extend_from_slice(&0i16.to_le_bytes());
        bytes.extend_from_slice(&u16::try_from(visits.len()).unwrap().to_le_bytes());
        for &(candidate, count) in visits {
            bytes.extend_from_slice(&move_code(candidate).to_le_bytes());
            bytes.extend_from_slice(&count.to_le_bytes());
        }
    }
    bytes
}

/// 標準エラー出力の最後の行 `<入力> <対局数> games, <行数> policy rows` を読む。
fn converted_counts(input: &Path) -> (u64, u64) {
    let output = Command::new(ROWS)
        .arg("--skip-invalid-games")
        .arg(input)
        .output()
        .expect("failed to run hcpe3_to_dl_rows");
    assert!(output.status.success());
    let stderr = String::from_utf8(output.stderr).unwrap();
    let summary = stderr.lines().last().unwrap().strip_suffix(" policy rows").unwrap();
    let (rest, rows) = summary.rsplit_once(" games, ").unwrap();
    let games = rest.rsplit_once(' ').unwrap().1;
    (games.parse().unwrap(), rows.parse().unwrap())
}

#[test]
fn counts_the_same_games_and_rows_as_the_row_converter() {
    let dir = tempfile::tempdir().unwrap();
    let input = dir.path().join("games.hcpe3");
    let games = [
        // 訪問数 0 の候補だけの手と候補の無い手は行にならない。
        game(&[
            ("7g7f", &[("7g7f", 3), ("2g2f", 0)]),
            ("3c3d", &[("3c3d", 0)]),
            ("2g2f", &[]),
            ("8c8d", &[("8c8d", 2), ("4c4d", 2)]),
        ]),
        // 訪問数 0 の候補は非合法でも重複していても対局を不正にしない。
        game(&[("7g7f", &[("7g7f", 1), ("7g7e", 0), ("7g7f", 0)])]),
        // 不正な対局: 正の訪問数の非合法候補、重複候補、非合法な実着手。
        game(&[("7g7f", &[("7g7f", 1)]), ("3c3d", &[("7g7f", 1)])]),
        game(&[("7g7f", &[("7g7f", 1), ("7g7f", 2)])]),
        game(&[("7g7f", &[("7g7f", 1)]), ("7g7e", &[])]),
        game(&[]),
    ];
    std::fs::write(&input, games.concat()).unwrap();

    let output = Command::new(STATS)
        .arg("--skip-invalid-games")
        .arg("--work-dir")
        .arg(dir.path())
        .arg(&input)
        .output()
        .expect("failed to run hcpe3_duplicate_stats");
    assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
    let stats: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    let source = &stats["sources"][0];

    assert_eq!(converted_counts(&input), (3, 3));
    assert_eq!((source["games"].as_u64().unwrap(), stats["rows"].as_u64().unwrap()), (3, 3));
    assert_eq!(source["rejected_games"], 3);
    assert_eq!(source["rows"], 3);
}
