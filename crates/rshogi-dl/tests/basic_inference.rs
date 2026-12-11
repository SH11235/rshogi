#![cfg(feature = "onnx")]

use anyhow::Result;
use rshogi_core::position::Position;
use rshogi_dl::Evaluator;
use rshogi_dl::onnx::{ModelEvaluator, ModelOptions, OnnxConfig};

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

#[test]
#[ignore = "requires ORT_DYLIB_PATH with ONNX Runtime API 24"]
fn bit_packed_planes_preserve_value_and_policy_bits_across_batch_sizes() -> Result<()> {
    let mut baseline = ModelEvaluator::new(&cpu_config("basic-planes.onnx"))?;
    let mut packed_config = cpu_config("basic-planes-packed.onnx");
    let mut packed = ModelEvaluator::new(&packed_config)?;
    compare_planes(&mut baseline, &mut packed)?;

    if let Some(path) = std::env::var_os("RSHOGI_DL_REGENERATED_PACKED_ONNX") {
        packed_config.model_path = path.into();
        let mut regenerated = ModelEvaluator::new(&packed_config)?;
        compare_planes(&mut baseline, &mut regenerated)?;
    }
    Ok(())
}

#[test]
#[ignore = "requires ORT_DYLIB_PATH with ONNX Runtime API 24"]
fn padding_keeps_basic_policy_and_value_for_real_rows() -> Result<()> {
    for fixture in [
        "basic-planes.onnx",
        "basic-planes-u8.onnx",
        "basic-planes-packed.onnx",
    ] {
        let config = cpu_config(fixture);
        let mut baseline = ModelEvaluator::new(&config)?;
        for min_batch in [2, 3] {
            let mut padded = ModelEvaluator::with_options(
                &config,
                &ModelOptions {
                    min_batch,
                    ..ModelOptions::default()
                },
            )?;
            compare_planes(&mut baseline, &mut padded)?;
        }
    }
    Ok(())
}

fn compare_planes(baseline: &mut ModelEvaluator, candidate: &mut ModelEvaluator) -> Result<()> {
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
        candidate.evaluate_encoded_batch(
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
    let mut baseline_values = Vec::new();
    let mut candidate_values = Vec::new();
    let mut baseline_policy = Vec::new();
    let mut candidate_policy = Vec::new();
    for positions in [[board, check].as_slice(), std::slice::from_ref(&hand)] {
        baseline.evaluate_with_policy(positions, &mut baseline_values, &mut baseline_policy)?;
        candidate.evaluate_with_policy(positions, &mut candidate_values, &mut candidate_policy)?;
        assert_eq!(candidate.evaluate_values(positions)?, baseline.evaluate_values(positions)?);
    }
    assert_eq!(candidate_values, baseline_values);
    assert_eq!(candidate_policy, baseline_policy);
    let mut scalar = InputBuffer::new(InputFormat::Basic)?;
    let input = scalar.encode(&hand)?;
    let mut expected = vec![0.0; MAX_MOVE_LABEL_NUM];
    let value = baseline.evaluate_encoded(input, &mut expected)?.unwrap();
    let actual = candidate.evaluate_encoded(input, &mut policy[..MAX_MOVE_LABEL_NUM])?.unwrap();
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
