#![cfg(feature = "onnx")]

use anyhow::Result;
use rshogi_core::position::Position;
use rshogi_dl::Evaluator;
use rshogi_dl::onnx::{ModelEvaluator, OnnxConfig};

#[test]
#[ignore = "requires ORT_DYLIB_PATH with ONNX Runtime API 24"]
fn compact_planes_preserve_value_and_policy_bits_across_batch_sizes() -> Result<()> {
    let mut baseline = ModelEvaluator::new(&cpu_config("basic-planes.onnx"))?;
    let mut compact_config = cpu_config("basic-planes-u8.onnx");
    let mut compact = ModelEvaluator::new(&compact_config)?;
    compare_planes(&mut baseline, &mut compact)?;

    if let Some(path) = std::env::var_os("RSHOGI_DL_REGENERATED_BASIC_ONNX") {
        compact_config.model_path = path.into();
        let mut regenerated = ModelEvaluator::new(&compact_config)?;
        compare_planes(&mut baseline, &mut regenerated)?;
    }
    Ok(())
}

fn compare_planes(baseline: &mut ModelEvaluator, compact: &mut ModelEvaluator) -> Result<()> {
    use rshogi_dl::inference::InferenceBatch;
    use rshogi_dl::{InputBuffer, InputFormat, features::MAX_MOVE_LABEL_NUM};

    let mut board = Position::new();
    board.set_hirate();
    let mut hand = Position::new();
    hand.set_sfen("4k4/9/9/9/9/9/9/9/4K4 w 2RBP2p 42")?;
    let mut check = Position::new();
    check.set_sfen("4k4/4R4/9/9/9/9/9/9/4K4 w - 2")?;

    let mut batch = InferenceBatch::new(InputFormat::Basic, 3)?;
    let mut values = [0.0; 3];
    let mut policy = vec![0.0; 3 * MAX_MOVE_LABEL_NUM];
    for positions in [
        &[&board, &hand, &check][..],
        &[&hand][..],
        &[&check, &board][..],
        &[&check, &board, &hand][..],
        &[&board][..],
        &[&hand, &check][..],
    ] {
        batch.inputs.clear();
        for position in positions {
            batch.inputs.push(position)?;
        }
        let n = positions.len();
        let policy_len = n * MAX_MOVE_LABEL_NUM;
        baseline.evaluate_encoded_batch(
            batch.inputs.view(),
            &mut batch.values[..n],
            &mut batch.logits[..policy_len],
        )?;
        compact.evaluate_encoded_batch(
            batch.inputs.view(),
            &mut values[..n],
            &mut policy[..policy_len],
        )?;
        for (&actual, &expected) in values[..n]
            .iter()
            .zip(&batch.values[..n])
            .chain(policy[..policy_len].iter().zip(&batch.logits[..policy_len]))
        {
            assert_eq!(actual.to_bits(), expected.to_bits());
        }
    }
    let mut scalar = InputBuffer::new(InputFormat::Basic)?;
    let input = scalar.encode(&hand)?;
    let mut expected = vec![0.0; MAX_MOVE_LABEL_NUM];
    let value = baseline.evaluate_encoded(input, &mut expected)?.unwrap();
    let actual = compact.evaluate_encoded(input, &mut policy[..MAX_MOVE_LABEL_NUM])?.unwrap();
    assert_eq!(actual.to_bits(), value.to_bits());
    for (&a, &b) in policy.iter().zip(&expected) {
        assert_eq!(a.to_bits(), b.to_bits());
    }
    Ok(())
}

fn cpu_config(name: &str) -> OnnxConfig {
    OnnxConfig {
        model_path: std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests/fixtures")
            .join(name),
        gpu_id: -1,
        batch_size: 3,
        use_tensorrt: false,
        tensorrt_cache: None,
        tensorrt_batch_profiles: Vec::new(),
        tensorrt: Default::default(),
        intra_threads: 1,
        gpu_provider: Default::default(),
    }
}
