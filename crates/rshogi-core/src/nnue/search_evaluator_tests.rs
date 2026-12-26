//! 差分更新する評価器と全再計算の一致。
#![cfg(any(
    feature = "nnue-runtime-dimensions",
    all(
        feature = "layerstack-arch",
        any(
            all(
                feature = "layerstacks-1536x15x32",
                any(feature = "ft-halfka_hm_merged", feature = "ft-halfka_hm_split")
            ),
            all(feature = "layerstacks-1024x15x32", feature = "ft-halfka_hm_merged")
        ),
        not(feature = "nnue-effect-bucket")
    )
))]

use super::*;
use crate::nnue;

#[test]
fn spec_buckets_match_full_refresh_after_each_move_and_undo() {
    const HEAD_STEP: i32 = 1 << 20;
    let l1 = if cfg!(feature = "nnue-runtime-dimensions") {
        32
    } else if cfg!(feature = "layerstacks-1536x15x32") {
        1536
    } else {
        1024
    };
    let (feature_name, dimensions) =
        if cfg!(any(feature = "nnue-runtime-dimensions", feature = "ft-halfka_hm_merged")) {
            ("HalfKaHmMerged", nnue::HALFKA_HM_DIMENSIONS)
        } else {
            ("HalfKaHmSplit", nnue::HALFKA_HM_SPLIT_DIMENSIONS)
        };
    for (spec_text, buckets, max_visited, psqt) in [
        ("ownking:2/3/7+oppking:2/3/7", 16, 13, false),
        ("handmajor4+ownking:2/3/4/5/6/7/8", 32, 31, false),
        ("handmajor4+ownking:2/3/7+oppking:2/3/7", 64, 60, false),
        #[cfg(feature = "nnue-psqt")]
        ("handmajor4+ownking:2/3/4/5/6/7/8", 32, 31, true),
    ] {
        let mut model = nnue::net_delta::test_utils::build_synthetic_layer_stacks(
            feature_name,
            dimensions,
            l1,
            16,
            32,
            buckets,
        );
        for (index, bucket) in model.buckets.iter().enumerate() {
            // 隣の head との間隔を、残りの順伝播と PSQT の寄与の合計より広く取る。
            model.bytes[bucket.output_bias..bucket.output_weights]
                .copy_from_slice(&((index as i32 + 1) * HEAD_STEP).to_le_bytes());
        }
        let arch_len = u32::from_le_bytes(model.bytes[8..12].try_into().unwrap()) as usize;
        let mut arch = String::from_utf8(model.bytes[12..12 + arch_len].to_vec()).unwrap();
        arch.push_str(&format!(",ls_bucket={spec_text},fv_scale=16"));
        model.bytes.splice(
            8..12 + arch_len,
            (arch.len() as u32).to_le_bytes().into_iter().chain(arch.bytes()),
        );
        #[cfg(feature = "nnue-psqt")]
        let bytes = if psqt {
            with_psqt_weights(model.bytes, dimensions, buckets)
        } else {
            model.bytes
        };
        #[cfg(not(feature = "nnue-psqt"))]
        let bytes = model.bytes;
        let net = NNUENetwork::from_bytes(&bytes).unwrap();
        let spec = spec_text.parse::<nnue::LayerStackBucketSpec>().unwrap();
        assert_eq!(net.layer_stack_bucket_spec(), Some(spec));
        let mut incremental = SearchEvaluator::from_network(&net);
        #[cfg(feature = "nnue-runtime-dimensions")]
        assert!(matches!(incremental, SearchEvaluator::DynamicLayerStacks { .. }));
        #[cfg(not(feature = "nnue-runtime-dimensions"))]
        assert!(matches!(incremental, SearchEvaluator::LayerStacks { .. }));
        let mut pos = Position::new();
        pos.set_sfen("8k/9/8p/9/9/9/P8/9/4K4 b Rb 1").unwrap();
        let mut visited = std::collections::BTreeSet::new();
        let mut saw_psqt_difference = false;
        let mut compare = |pos: &Position, incremental: &mut SearchEvaluator| {
            let mut fresh = SearchEvaluator::from_network(&net);
            let expected = fresh.evaluate(pos);
            let fresh_snapshot = snapshot(&fresh);
            assert_eq!(incremental.evaluate(pos), expected, "{}", pos.to_sfen());
            assert_eq!(snapshot(incremental), fresh_snapshot, "{}", pos.to_sfen());
            let bucket = spec.bucket(pos);
            let scale = nnue::network::get_fv_scale_override().unwrap_or(16);
            assert_eq!(
                (expected.raw() * scale + HEAD_STEP / 2) / HEAD_STEP,
                bucket as i32 + 1,
                "{}",
                pos.to_sfen()
            );
            if psqt {
                let width = fresh_snapshot.psqt.len() / 2;
                saw_psqt_difference |=
                    fresh_snapshot.psqt[bucket] != fresh_snapshot.psqt[width + bucket];
            }
            if pos.side_to_move() == crate::types::Color::Black {
                visited.insert(bucket);
            }
        };
        compare(&pos, &mut incremental);
        let mut played = Vec::new();
        for usi in [
            "5i5h", "1c1d", "9g9f", "1a1b", "5h5g", "1b1a", "5g5f", "1a1b", "5f5e", "1b1a", "5e5d",
            "1a1b", "5d5c", "1b1a", "5c5b", "1a1b", "5b5a", "1b1c",
        ] {
            let mv = pos.to_move(crate::types::Move::from_usi(usi).unwrap()).unwrap();
            assert!(pos.is_legal(mv), "{usi}: {}", pos.to_sfen());
            incremental.push(pos.do_move(mv, pos.gives_check(mv)));
            played.push(mv);
            compare(&pos, &mut incremental);
        }
        for mv in played.into_iter().rev() {
            pos.undo_move(mv);
            incremental.pop();
            compare(&pos, &mut incremental);
        }
        // 同じ重みで次の探索を始めるとき、前の局面の計算結果を使い回さない。
        pos.set_sfen("8k/9/8p/9/9/9/9/P8/4K4 b Rb 1").unwrap();
        incremental.prepare_network(&net);
        compare(&pos, &mut incremental);
        assert!(visited.len() > 1);
        assert!(visited.contains(&max_visited));
        assert_eq!(saw_psqt_difference, psqt);
    }
}

/// 探索用の評価器を、公開の評価器・新しい評価器での全計算と、手を進めて戻す間と net の差し替え後に比べる。
#[cfg(any(
    feature = "halfkx-arch",
    all(
        feature = "layerstack-arch",
        feature = "layerstacks-1536x15x32",
        feature = "ft-halfka_hm_merged",
        not(feature = "nnue-effect-bucket"),
        not(ls_dense_concat)
    )
))]
pub(in crate::nnue) fn check_typed_evaluator(
    network: NNUENetwork,
    reloaded: NNUENetwork,
    accumulation: fn(&SearchEvaluator) -> Vec<i16>,
) {
    let network = Arc::new(network);
    let mut pos = Position::new();
    pos.set_sfen(crate::position::SFEN_HIRATE).unwrap();
    let mut evaluator = SearchEvaluator::from_network(&network);
    let mut public = nnue::NNUEEvaluator::new_with_position(Arc::clone(&network), &pos);
    let compare = |evaluator: &mut SearchEvaluator, network: &NNUENetwork, pos: &Position| {
        let mut fresh = SearchEvaluator::from_network(network);
        let expected = fresh.evaluate(pos);
        assert_eq!(evaluator.evaluate(pos), expected, "{}", pos.to_sfen());
        assert_eq!(accumulation(evaluator), accumulation(&fresh), "{}", pos.to_sfen());
        expected
    };
    assert_eq!(public.evaluate(&pos), compare(&mut evaluator, &network, &pos));
    let mut played = Vec::new();
    for (ply, usi) in ["7g7f", "5a6b", "5i6h", "3c3d", "8h2b+", "3a2b", "B*7g"]
        .into_iter()
        .enumerate()
    {
        let mv = pos.to_move(crate::types::Move::from_usi(usi).unwrap()).unwrap();
        assert!(pos.is_legal(mv), "{usi}: {}", pos.to_sfen());
        let dirty = pos.do_move(mv, pos.gives_check(mv));
        played.push(mv);
        evaluator.push(dirty);
        public.push(dirty);
        // 評価しない局面を挟み、離れた祖先からの更新も通す。
        if ply % 3 != 0 {
            assert_eq!(public.evaluate(&pos), compare(&mut evaluator, &network, &pos));
        }
    }
    for mv in played.into_iter().rev() {
        pos.undo_move(mv);
        evaluator.pop();
        public.pop();
        assert_eq!(public.evaluate(&pos), compare(&mut evaluator, &network, &pos));
    }

    let before = accumulation(&evaluator);
    evaluator.prepare_network(&reloaded);
    compare(&mut evaluator, &reloaded, &pos);
    assert_ne!(accumulation(&evaluator), before);
}

#[cfg(feature = "halfkx-arch")]
#[test]
fn typed_halfkx_matches_full_refresh_and_reload() {
    const L1: usize = 256;
    let dimensions = nnue::HALFKA_HM_DIMENSIONS;
    let arch = format!("Features=HalfKaHmMerged[{dimensions}->{L1}x2],l2=32,l3=32");
    let mut bytes = Vec::with_capacity(dimensions * L1 * 2 + 40_000);
    for value in [nnue::NNUE_VERSION, 0, arch.len() as u32] {
        bytes.extend_from_slice(&value.to_le_bytes());
    }
    bytes.extend_from_slice(arch.as_bytes());
    bytes.extend_from_slice(&0u32.to_le_bytes());
    let bias_start = bytes.len();
    for i in 0..L1 {
        bytes.extend_from_slice(&(32 + (i % 13) as i16).to_le_bytes());
    }
    for feature in 0..dimensions {
        for i in 0..L1 {
            let weight = ((feature * 17 + feature / 97 + i * 7) % 5) as i16 - 2;
            bytes.extend_from_slice(&weight.to_le_bytes());
        }
    }
    bytes.extend_from_slice(&0u32.to_le_bytes());
    for (input, output) in [(2 * L1, 32), (32, 32), (32, 1)] {
        for i in 0..output {
            bytes.extend_from_slice(&(64 + i as i32 * 3).to_le_bytes());
        }
        for out in 0..output {
            bytes.extend((0..input).map(|inp| if inp % 8 == out % 8 { 3 } else { 0 }));
        }
    }
    let read = |bytes: &[u8]| {
        let network = HalfKaHmMergedNetwork::read(
            &mut std::io::Cursor::new(bytes),
            L1,
            32,
            32,
            nnue::spec::Activation::CReLU,
        )
        .unwrap();
        NNUENetwork::HalfKaHmMerged(Arc::new(network))
    };
    let network = read(&bytes);
    bytes[bias_start..bias_start + 2].copy_from_slice(&49i16.to_le_bytes());
    check_typed_evaluator(network, read(&bytes), |evaluator| {
        let SearchEvaluator::HalfKaHmMerged {
            stack: HalfKaHmMergedStack::L256(stack),
            ..
        } = evaluator
        else {
            unreachable!("HalfKaHmMerged L1=256 以外の評価器")
        };
        stack.current().accumulator.accumulation.iter().flat_map(|a| a.0).collect()
    });
}

#[derive(Debug, PartialEq, Eq)]
struct Snapshot {
    accumulation: Vec<i16>,
    psqt: Vec<i32>,
    threat: Vec<i16>,
    progress: Option<u32>,
}

#[cfg(not(feature = "nnue-runtime-dimensions"))]
fn layer_snapshot<const N: usize>(
    entry: &nnue::accumulator_layer_stacks::StackEntryLayerStacks<N>,
) -> Snapshot {
    let accumulator = &entry.accumulator;
    Snapshot {
        accumulation: accumulator.accumulation.iter().flatten().copied().collect(),
        #[cfg(feature = "nnue-psqt")]
        psqt: accumulator.psqt_accumulation.iter().flatten().copied().collect(),
        #[cfg(not(feature = "nnue-psqt"))]
        psqt: Vec::new(),
        #[cfg(feature = "nnue-threat")]
        threat: accumulator.threat_accumulation.iter().flatten().copied().collect(),
        #[cfg(not(feature = "nnue-threat"))]
        threat: Vec::new(),
        #[cfg(feature = "nnue-progress-diff")]
        progress: entry.computed_progress.then(|| entry.progress_sum.to_bits()),
        #[cfg(not(feature = "nnue-progress-diff"))]
        progress: None,
    }
}

fn snapshot(evaluator: &SearchEvaluator) -> Snapshot {
    match evaluator {
        #[cfg(not(feature = "nnue-runtime-dimensions"))]
        SearchEvaluator::LayerStacks { stack, .. } => match stack {
            #[cfg(feature = "layerstacks-1536x15x32")]
            LayerStacksAccStack::L1536x16x32(s) => layer_snapshot(s.current()),
            #[cfg(feature = "layerstacks-1536x31x32")]
            LayerStacksAccStack::L1536x32x32(s) => layer_snapshot(s.current()),
            #[cfg(feature = "layerstacks-768x15x32")]
            LayerStacksAccStack::L768x16x32(s) => layer_snapshot(s.current()),
            #[cfg(feature = "layerstacks-768x7x32")]
            LayerStacksAccStack::L768x8x32(s) => layer_snapshot(s.current()),
            #[cfg(feature = "layerstacks-512x15x32")]
            LayerStacksAccStack::L512x16x32(s) => layer_snapshot(s.current()),
            #[cfg(feature = "layerstacks-1024x15x32")]
            LayerStacksAccStack::L1024x16x32(s) => layer_snapshot(s.current()),
            #[cfg(feature = "layerstacks-3072x15x32")]
            LayerStacksAccStack::L3072x16x32(s) => layer_snapshot(s.current()),
            #[cfg(feature = "layerstacks-1024x15x64")]
            LayerStacksAccStack::L1024x16x64(s) => layer_snapshot(s.current()),
            #[cfg(feature = "layerstacks-2304x15x64")]
            LayerStacksAccStack::L2304x16x64(s) => layer_snapshot(s.current()),
            #[cfg(ls_dense_concat_dedicated)]
            LayerStacksAccStack::LargeDenseConcat(s) => layer_snapshot(s.current()),
            #[cfg(feature = "layerstacks-3072x15x64")]
            LayerStacksAccStack::L3072x16x64(s) => layer_snapshot(s.current()),
            #[cfg(feature = "layerstacks-1536x15x64")]
            LayerStacksAccStack::L1536x16x64(s) => layer_snapshot(s.current()),
        },
        #[cfg(feature = "nnue-runtime-dimensions")]
        SearchEvaluator::DynamicLayerStacks { stack, .. } => Snapshot {
            accumulation: stack.test_accumulation().to_vec(),
            psqt: stack.test_psqt().to_vec(),
            threat: stack.test_threat().to_vec(),
            progress: None,
        },
        _ => unreachable!("LayerStacks 以外の評価器"),
    }
}

#[cfg(feature = "nnue-psqt")]
fn with_psqt_weights(bytes: Vec<u8>, dimensions: usize, buckets: usize) -> Vec<u8> {
    let arch_len = u32::from_le_bytes(bytes[8..12].try_into().unwrap()) as usize;
    let mut arch = String::from_utf8(bytes[12..12 + arch_len].to_vec()).unwrap();
    arch.push_str(&format!(",PSQT={buckets}"));
    let block_size_offset = 12 + arch_len + 8 + nnue::leb128::LEB128_MAGIC.len();
    let block_size =
        u32::from_le_bytes(bytes[block_size_offset..block_size_offset + 4].try_into().unwrap())
            as usize;
    let ft_end = block_size_offset + 4 + block_size;
    let mut result = bytes[..8].to_vec();
    result.extend_from_slice(&(arch.len() as u32).to_le_bytes());
    result.extend_from_slice(arch.as_bytes());
    result.extend_from_slice(&bytes[12 + arch_len..ft_end]);
    for i in 0..(dimensions + 1) * buckets {
        result.extend_from_slice(&((i % 29) as i32 - 14).to_le_bytes());
    }
    result.extend_from_slice(&bytes[ft_end..]);
    result
}
