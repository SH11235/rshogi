// tests/ に置くと、cargo はこのテストのために tools の全 bin をビルドする。必要な bin は 3 つなので、
// bin の単体テストとして置き、先にビルドした実行ファイルを探して起動する。

use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use rshogi_core::{
    movegen::{MoveList, generate_legal_all},
    position::Position,
    types::Move,
};
use rshogi_dl::{
    features::make_move_label,
    onnx::{ModelEvaluator, OnnxConfig},
    tokens::{TOKEN_COUNT, encode},
};
use serde_json::Value;
use tempfile::TempDir;
use tools::{
    hcpe3::{GameRecord, read_game, start_position},
    packed_sfen::{
        PackedSfenValue, hcpe_move16_to_move, move_to_hcpe_move16, move_to_psv_move16,
        pack_position, stm_result_to_hcpe,
    },
};

const TEMPERATURE: f64 = 8192.0;
const K: usize = 16;

/// 同じプロファイルで `cargo build -p tools --bin psv_to_hcpe3_policy --bin psv_to_dl_rows
/// --bin hcpe3_to_dl_rows` を済ませておく。
fn bin(name: &str) -> PathBuf {
    let file = format!("{name}{}", std::env::consts::EXE_SUFFIX);
    // テスト実行ファイルの深さは Cargo の版で変わるので、親をたどって bin を探す。
    std::env::current_exe()
        .unwrap()
        .ancestors()
        .skip(1)
        .map(|dir| dir.join(&file))
        .find(|path| path.is_file())
        .unwrap_or_else(|| {
            panic!("{name} が見つからない。`cargo build -p tools --bin {name}` を先に実行する")
        })
}

fn fixture(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../rshogi-dl/tests/fixtures")
        .join(name)
}

fn row(sfen: &str, usi: &str, score: i16, result: i8, padding: u8) -> PackedSfenValue {
    let mut position = Position::new();
    position.set_sfen(sfen).unwrap();
    PackedSfenValue {
        sfen: pack_position(&position),
        move16: move_to_psv_move16(Move::from_usi(usi).unwrap()),
        score,
        game_result: result,
        game_ply: 1,
        padding,
    }
}

fn rows() -> [PackedSfenValue; 6] {
    [
        row(
            "lnsgkgsnl/1r5b1/ppppppppp/9/9/9/PPPPPPPPP/1B5R1/LNSGKGSNL b - 1",
            "7g7f",
            120,
            1,
            0,
        ),
        row("4k4/9/9/9/9/9/9/9/4K4 w p 1", "P*4e", -600, 1, 1),
        row("8k/9/4P4/9/9/9/9/9/4K4 b - 1", "5c5b+", 300, -1, 0),
        row("8k/9/4K4/9/9/9/9/9/9 b - 1", "5c5d", 37, 0, 7),
        row("9/9/4K4/9/9/9/8k/9/9 w - 1", "1g1f", 40, -1, 0),
        row("8k/9/4K4/9/9/9/9/9/9 b - 1", "5c5d", -50, 1, 0),
    ]
}

fn write_psv(path: &Path, rows: &[PackedSfenValue]) {
    let mut file = fs::File::create(path).unwrap();
    for row in rows {
        file.write_all(&row.to_bytes()).unwrap();
    }
}

fn label(input: &Path, output: &Path, model: &Path) -> Command {
    let mut command = Command::new(bin("psv_to_hcpe3_policy"));
    command
        .env("RAYON_NUM_THREADS", "2")
        .arg("--input")
        .arg(input)
        .arg("--output")
        .arg(output)
        .arg("--model")
        .arg(model)
        .args(["--gpu-id", "-1"]);
    command
}

fn success(output: Output) -> Output {
    assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
    output
}

fn direct(model: &Path) -> ModelEvaluator {
    ModelEvaluator::new(&OnnxConfig {
        model_path: model.to_owned(),
        gpu_id: -1,
        batch_size: 4,
        use_tensorrt: false,
        tensorrt_cache: None,
        tensorrt_batch_profiles: Vec::new(),
        tensorrt: Default::default(),
        intra_threads: 1,
        gpu_provider: Default::default(),
    })
    .unwrap()
}

fn take<const N: usize>(bytes: &mut &[u8]) -> [u8; N] {
    let (head, rest) = bytes.split_at(N);
    *bytes = rest;
    head.try_into().unwrap()
}

fn next_u16(bytes: &mut &[u8]) -> u16 {
    u16::from_le_bytes(take(bytes))
}

fn metadata(output: &Path) -> Value {
    serde_json::from_slice(&fs::read(output.with_extension("hcpe3.json")).unwrap()).unwrap()
}

#[test]
#[ignore = "requires ORT_DYLIB_PATH with ONNX Runtime API 24 and prebuilt bins"]
fn routed_policy_and_value_match_direct_inference() {
    let dir = TempDir::new().unwrap();
    let input = dir.path().join("source.psv");
    let output = dir.path().join("policy.hcpe3");
    let basic = fixture("basic-planes.onnx");
    let token = fixture("token-column.onnx");
    let mut rows = rows();
    rows[0].move16 = 0;
    write_psv(&input, &rows);
    success(
        label(&input, &output, &basic)
            .args(["--batch-size", "4", "--temperature", "8192", "--route"])
            .arg(format!("padding:7={}", token.display()))
            .arg("--route")
            .arg(format!("entered:one={}", basic.display()))
            .arg("--route")
            .arg(format!("entered:both={}", token.display()))
            .output()
            .unwrap(),
    );
    assert!(check_round_trip(
        &output,
        &rows,
        &mut [direct(&basic), direct(&token)],
        |index| { usize::from(matches!(index, 3 | 4)) }
    ));
}

fn check_round_trip(
    output: &Path,
    rows: &[PackedSfenValue],
    evaluators: &mut [ModelEvaluator],
    model_index: impl Fn(usize) -> usize,
) -> bool {
    let encoded = success(
        Command::new(bin("hcpe3_to_dl_rows"))
            .args([
                "--value-eval-weight",
                "1",
                "--value-eval-scale",
                "0.0016666666666666668",
            ])
            .arg(output)
            .output()
            .unwrap(),
    );
    let mut frames = encoded.stdout.as_slice();
    let archive = fs::read(output).unwrap();
    let mut contents = archive.as_slice();
    assert_eq!(&take::<8>(&mut frames), b"RSDLHC02");
    let mut game = GameRecord::default();
    let mut saw_nonuniform = false;
    for (index, row) in rows.iter().enumerate() {
        let header = read_game(&mut contents, &mut game).unwrap().unwrap();
        let position = start_position(&header.hcp).unwrap();
        let side = position.side_to_move();
        assert_eq!(header.move_count, 1);
        assert_eq!(header.result, stm_result_to_hcpe(row.game_result, side));
        assert_eq!(pack_position(&position), row.sfen);
        let mut values = Vec::new();
        let mut logits = Vec::new();
        evaluators[model_index(index)]
            .evaluate_with_policy(std::slice::from_ref(&position), &mut values, &mut logits)
            .unwrap();
        let mut legal = MoveList::new();
        generate_legal_all(&position, &mut legal);
        let mut expected: Vec<_> = legal
            .iter()
            .map(|&mv| {
                let label = make_move_label(mv, side);
                (move_to_hcpe_move16(mv), label, (f64::from(logits[label]) / TEMPERATURE).exp())
            })
            .collect();
        let all_legal_sum: f64 = expected.iter().map(|&(_, _, weight)| weight).sum();
        for (_, _, weight) in &mut expected {
            *weight /= all_legal_sum;
        }
        expected.sort_by(|a, b| b.2.total_cmp(&a.2).then(a.0.cmp(&b.0)));
        expected.truncate(K);
        let top_sum: f64 = expected.iter().map(|&(_, _, probability)| probability).sum();
        let (ply, visits) = game.plies().next().unwrap();
        let expected_move = if row.move16 == 0 {
            expected[0].0
        } else {
            tools::packed_sfen::psv_move16_to_hcpe(row.move16)
        };
        assert_eq!(ply.move16, expected_move);
        assert_eq!(ply.eval, row.score);
        assert_eq!(visits.len(), legal.len().min(K));
        let played = hcpe_move16_to_move(expected_move);
        if row.move16 != 0 && played.is_promotion() {
            assert!(visits.iter().any(|&(code, _)| hcpe_move16_to_move(code).is_promotion()));
            assert!(legal.len() < K);
        }
        if row.move16 != 0 && played.is_drop() {
            assert!(visits.iter().any(|&(code, _)| hcpe_move16_to_move(code).is_drop()));
        }
        take::<32>(&mut frames);
        assert_eq!(next_u16(&mut frames), 1);
        assert_eq!(next_u16(&mut frames), 1);
        assert_eq!(next_u16(&mut frames), 0);
        assert_eq!(take::<TOKEN_COUNT>(&mut frames), encode(&position).unwrap());
        assert_eq!(next_u16(&mut frames) as usize, make_move_label(played, side));
        assert_eq!(next_u16(&mut frames) as usize, legal.len());
        assert_eq!(next_u16(&mut frames) as usize, expected.len());
        let value = f32::from_le_bytes(take(&mut frames));
        let sigmoid = 1.0 / (1.0 + (-f64::from(row.score) / 600.0).exp());
        assert!((f64::from(value) - sigmoid).abs() < 1e-7);
        for &mv in &legal {
            assert_eq!(next_u16(&mut frames) as usize, make_move_label(mv, side));
        }
        let max_probability = expected[0].2;
        let visit_sum: f64 = visits.iter().map(|&(_, count)| f64::from(count)).sum();
        for (&(code, visits), &(expected_code, label, probability)) in visits.iter().zip(&expected)
        {
            assert_eq!(code, expected_code);
            assert_eq!(visits, (probability / max_probability * 65535.0).round().max(1.0) as u16);
            assert_eq!(next_u16(&mut frames) as usize, label);
            assert_eq!(next_u16(&mut frames), visits);
            assert!((f64::from(visits) / visit_sum - probability / top_sum).abs() <= 1e-5);
            saw_nonuniform |= visits != u16::MAX;
        }
    }
    assert!(contents.is_empty());
    assert!(frames.is_empty());
    saw_nonuniform
}

fn online(input: &Path, dump: &Path, model: &Path) -> Command {
    let mut command = Command::new(bin("psv_to_dl_rows"));
    command
        .env("RAYON_NUM_THREADS", "2")
        .args(["--score-label", "single", "--gpu-id", "-1", "--model"])
        .arg(model)
        .arg("--dump-hcpe3")
        .arg(dump)
        .arg(input);
    command
}

#[test]
#[ignore = "requires ORT_DYLIB_PATH with ONNX Runtime API 24 and prebuilt bins"]
fn online_policy_and_dump_match_offline_on_a_routed_slice() {
    let dir = TempDir::new().unwrap();
    let input = dir.path().join("source.psv");
    let archive = dir.path().join("reference.hcpe3");
    let dump = dir.path().join("online.hcpe3");
    let basic = fixture("basic-planes.onnx");
    let token = fixture("token-column.onnx");
    let mut source = rows().to_vec();
    let mut mate = Position::new();
    mate.set_sfen("8k/8G/8R/9/9/9/9/9/4K4 w - 1").unwrap();
    source.insert(
        2,
        PackedSfenValue {
            sfen: pack_position(&mate),
            move16: 0,
            ..source[2]
        },
    );
    source[3].move16 = 0;
    write_psv(&input, &source);
    let route = format!("padding:7={}", token.display());
    let model_options = [
        "--top-k",
        "5",
        "--temperature",
        "8192",
        "--batch-size",
        "2",
        "--read-rows",
        "3",
        "--route",
        &route,
    ];
    success(
        label(&input, &archive, &basic)
            .args(["--start-row", "1"])
            .args(model_options)
            .output()
            .unwrap(),
    );
    let direct = success(
        online(&input, &dump, &basic)
            .args(["--start-record", "1"])
            .args(model_options)
            .output()
            .unwrap(),
    );
    assert_eq!(fs::read(&dump).unwrap(), fs::read(&archive).unwrap());
    assert_eq!(
        fs::read(dump.with_extension("hcpe3.json")).unwrap(),
        fs::read(archive.with_extension("hcpe3.json")).unwrap()
    );
    let stats = metadata(&dump);
    assert_eq!(stats["rows"], 5);
    assert_eq!(stats["start_row"], 1);
    assert_eq!(stats["skipped_no_legal_moves"], 1);
    assert_eq!(stats["routes"][0]["rows"], 1);

    let replay = success(
        Command::new(bin("hcpe3_to_dl_rows"))
            .args([
                "--value-eval-weight",
                "1",
                "--value-eval-scale",
                "0.0016666666666666668",
            ])
            .arg(&archive)
            .output()
            .unwrap(),
    );
    let value_only = success(
        Command::new(bin("psv_to_dl_rows"))
            .args(["--score-label", "single", "--start-record", "1"])
            .arg(&input)
            .output()
            .unwrap(),
    );
    let mut replay = &replay.stdout[8..];
    let mut direct = direct.stdout.as_slice();
    assert_eq!(&take::<8>(&mut direct), b"RSDLPS02");
    let mut value_only = value_only.stdout.as_slice();
    assert_eq!(&take::<8>(&mut value_only), b"RSDLPS01");
    for index in 1..source.len() {
        let tokens = take::<TOKEN_COUNT>(&mut direct);
        let value = take::<4>(&mut direct);
        assert_eq!(tokens, take::<TOKEN_COUNT>(&mut value_only));
        assert_eq!(value, take::<4>(&mut value_only));
        let played = next_u16(&mut direct);
        let legal = next_u16(&mut direct);
        let visits = next_u16(&mut direct);
        if index == 2 {
            assert_eq!((played, legal, visits), (0, 0, 0));
            continue;
        }
        take::<38>(&mut replay);
        assert_eq!(tokens, take::<TOKEN_COUNT>(&mut replay));
        assert_eq!(played, next_u16(&mut replay));
        assert_eq!(legal, next_u16(&mut replay));
        assert_eq!(visits, next_u16(&mut replay));
        assert_eq!(value, take::<4>(&mut replay));
        let payload = usize::from(legal) * 2 + usize::from(visits) * 4;
        assert_eq!(direct[..payload], replay[..payload]);
        direct = &direct[payload..];
        replay = &replay[payload..];
    }
    assert!(direct.is_empty() && replay.is_empty() && value_only.is_empty());
}
