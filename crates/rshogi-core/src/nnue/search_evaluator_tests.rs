//! 型付き評価器と従来 dispatch・全再計算の一致。
use super::*;
use crate as core;
#[path = "../../tests/common/search_models.rs"]
mod search_models;
use crate::nnue::{self, AccumulatorStackVariant, get_network};
use crate::position::SFEN_HIRATE;

fn prepared() -> SearchEvaluator {
    let mut evaluator = SearchEvaluator::Uninitialized;
    evaluator.prepare(get_network());
    evaluator
}

#[cfg(any(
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
        let bytes = if psqt {
            with_auxiliary_weights(model.bytes, dimensions, buckets, false)
        } else {
            model.bytes
        };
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
        assert!(visited.len() > 1);
        assert!(visited.contains(&max_visited));
        assert_eq!(saw_psqt_difference, psqt);
    }
}

#[cfg(all(feature = "layerstacks-1536x15x32", feature = "ft-halfka_hm_merged"))]
#[test]
fn q16_static_evaluation_matches_original_board_routing() {
    use crate::movegen::{MoveList, generate_legal_all};
    use nnue::progress_q16::reference_board_sums;
    use rand::{Rng, SeedableRng};
    use rand_xoshiro::Xoshiro256PlusPlus;

    let _guard = nnue::network::layer_stack_routing_test_guard();
    nnue::configure_layer_stack_routing(nnue::LayerStackBucketMode::ProgressKPAbsQ16, 4, Some(4))
        .unwrap();
    let mut rng = Xoshiro256PlusPlus::seed_from_u64(0x0051_3136);
    let weights: Vec<i32> = (0..nnue::SHOGI_PROGRESS_KP_ABS_NUM_WEIGHTS)
        .map(|_| rng.random_range(-20000..=20000))
        .collect();
    nnue::set_layer_stack_progress_kpabs_q16_weights(weights.clone().into_boxed_slice()).unwrap();
    let model = nnue::net_delta::test_utils::build_synthetic_layer_stacks(
        "HalfKaHmMerged",
        nnue::HALFKA_HM_DIMENSIONS,
        1536,
        16,
        32,
        4,
    );
    let net = Arc::new(
        LayerStacksNetwork::read_with_options(
            &mut std::io::Cursor::new(model.bytes),
            1536,
            16,
            32,
            None,
        )
        .unwrap(),
    );
    let mut evaluator = SearchEvaluator::from_network(&NNUENetwork::LayerStacks(Arc::clone(&net)));
    let mut fresh = net.new_acc_stack();
    let mut pos = Position::new();
    pos.set_hirate();
    let mut played = Vec::new();
    let mut buckets = std::collections::BTreeSet::new();
    let mut values = std::collections::BTreeSet::new();
    let mut compare = |pos: &Position, evaluator: &mut SearchEvaluator| {
        let sum = reference_board_sums(pos, &weights).iter().sum();
        let bucket = nnue::progress_q16_sum_to_bucket(sum, 4);
        fresh.reset();
        net.update_accumulator(pos, &mut fresh, &mut None);
        let expected = net.evaluate_with_bucket(pos, &fresh, bucket);
        assert_eq!(evaluator.evaluate(pos), expected, "{}", pos.to_sfen());
        assert_eq!(net.evaluate(pos, &fresh), expected);
        buckets.insert(bucket);
        values.insert(expected.raw());
    };
    compare(&pos, &mut evaluator);
    for ply in 0..180 {
        if !pos.in_check() && ply % 13 == 0 {
            pos.do_null_move();
            evaluator.push(DirtyPiece::default());
            compare(&pos, &mut evaluator);
            pos.undo_null_move();
            evaluator.pop();
        }
        let mut moves = MoveList::new();
        generate_legal_all(&pos, &mut moves);
        if moves.is_empty() {
            break;
        }
        let mv = moves.at(rng.random_range(0..moves.len()));
        evaluator.push(pos.do_move(mv, pos.gives_check(mv)));
        played.push(mv);
        // 中間ノードの静的評価が省略された探索も照合する。
        if ply % 5 == 0 {
            compare(&pos, &mut evaluator);
        }
    }
    for mv in played.into_iter().rev() {
        pos.undo_move(mv);
        evaluator.pop();
        compare(&pos, &mut evaluator);
    }
    assert!(buckets.len() > 1);
    assert!(values.len() > 1);
    nnue::reset_layer_stack_progress_kpabs_q16_weights();
    nnue::reset_layer_stack_progress_buckets();
}

#[derive(Debug, Default, PartialEq, Eq)]
struct Snapshot {
    accumulation: Vec<i16>,
    psqt: Vec<i32>,
    threat: Vec<i16>,
    progress: Option<u32>,
}

#[cfg(feature = "layerstack-arch")]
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

#[cfg(feature = "nnue-runtime-dimensions")]
fn dynamic_layer_snapshot(stack: &DynamicLayerStacksStack) -> Snapshot {
    Snapshot {
        accumulation: stack.test_accumulation().to_vec(),
        psqt: stack.test_psqt().to_vec(),
        threat: stack.test_threat().to_vec(),
        progress: None,
    }
}

// 各次元の stack から同じ観測を取り、型付き経路と従来経路を比較する。
#[cfg(feature = "halfkx-arch")]
macro_rules! halfkx_observe {
    ($stack:expr, $kind:ident, $entry:ident, $body:expr) => {
        match $stack {
            $kind::L256($entry) => $body,
            $kind::L512($entry) => $body,
            $kind::L768($entry) => $body,
            $kind::L1024($entry) => $body,
        }
    };
}

#[cfg(feature = "layerstack-arch")]
macro_rules! layer_observe {
    ($stack:expr, $entry:ident, $body:expr) => {
        match $stack {
            #[cfg(feature = "layerstacks-1536x15x32")]
            LayerStacksAccStack::L1536x16x32($entry) => $body,
            #[cfg(feature = "layerstacks-1536x31x32")]
            LayerStacksAccStack::L1536x32x32($entry) => $body,
            #[cfg(feature = "layerstacks-768x15x32")]
            LayerStacksAccStack::L768x16x32($entry) => $body,
            #[cfg(feature = "layerstacks-768x7x32")]
            LayerStacksAccStack::L768x8x32($entry) => $body,
            #[cfg(feature = "layerstacks-512x15x32")]
            LayerStacksAccStack::L512x16x32($entry) => $body,
            #[cfg(feature = "layerstacks-1024x15x32")]
            LayerStacksAccStack::L1024x16x32($entry) => $body,
            #[cfg(feature = "layerstacks-3072x15x32")]
            LayerStacksAccStack::L3072x16x32($entry) => $body,
            #[cfg(feature = "layerstacks-1024x15x64")]
            LayerStacksAccStack::L1024x16x64($entry) => $body,
            #[cfg(feature = "layerstacks-2304x15x64")]
            LayerStacksAccStack::L2304x16x64($entry) => $body,
            #[cfg(ls_dense_concat_dedicated)]
            LayerStacksAccStack::LargeDenseConcat($entry) => $body,
            #[cfg(feature = "layerstacks-3072x15x64")]
            LayerStacksAccStack::L3072x16x64($entry) => $body,
            #[cfg(feature = "layerstacks-1536x15x64")]
            LayerStacksAccStack::L1536x16x64($entry) => $body,
        }
    };
}

fn snapshot(evaluator: &SearchEvaluator) -> Snapshot {
    match evaluator {
        #[cfg(feature = "halfkx-arch")]
        SearchEvaluator::HalfKP { stack, .. } => halfkx_observe!(
            stack,
            HalfKPStack,
            s,
            Snapshot {
                accumulation: s
                    .current()
                    .accumulator
                    .accumulation
                    .iter()
                    .flat_map(|a| a.0)
                    .collect(),
                ..Snapshot::default()
            }
        ),
        #[cfg(feature = "halfkx-arch")]
        SearchEvaluator::HalfKaSplit { stack, .. } => halfkx_observe!(
            stack,
            HalfKaSplitStack,
            s,
            Snapshot {
                accumulation: s
                    .current()
                    .accumulator
                    .accumulation
                    .iter()
                    .flat_map(|a| a.0)
                    .collect(),
                ..Snapshot::default()
            }
        ),
        #[cfg(feature = "halfkx-arch")]
        SearchEvaluator::HalfKaMerged { stack, .. } => halfkx_observe!(
            stack,
            HalfKaMergedStack,
            s,
            Snapshot {
                accumulation: s
                    .current()
                    .accumulator
                    .accumulation
                    .iter()
                    .flat_map(|a| a.0)
                    .collect(),
                ..Snapshot::default()
            }
        ),
        #[cfg(feature = "halfkx-arch")]
        SearchEvaluator::HalfKaHmSplit { stack, .. } => halfkx_observe!(
            stack,
            HalfKaHmSplitStack,
            s,
            Snapshot {
                accumulation: s
                    .current()
                    .accumulator
                    .accumulation
                    .iter()
                    .flat_map(|a| a.0)
                    .collect(),
                ..Snapshot::default()
            }
        ),
        #[cfg(feature = "halfkx-arch")]
        SearchEvaluator::HalfKaHmMerged { stack, .. } => halfkx_observe!(
            stack,
            HalfKaHmMergedStack,
            s,
            Snapshot {
                accumulation: s
                    .current()
                    .accumulator
                    .accumulation
                    .iter()
                    .flat_map(|a| a.0)
                    .collect(),
                ..Snapshot::default()
            }
        ),
        #[cfg(feature = "layerstack-arch")]
        SearchEvaluator::LayerStacks { stack, .. } => {
            layer_observe!(stack, s, layer_snapshot(s.current()))
        }
        #[cfg(feature = "nnue-runtime-dimensions")]
        SearchEvaluator::DynamicHalfKx { stack, .. } => Snapshot {
            accumulation: stack.test_accumulation().to_vec(),
            ..Snapshot::default()
        },
        #[cfg(feature = "nnue-runtime-dimensions")]
        SearchEvaluator::DynamicLayerStacks { stack, .. } => dynamic_layer_snapshot(stack),
        SearchEvaluator::Material { .. } | SearchEvaluator::Uninitialized => Snapshot::default(),
    }
}

fn legacy_snapshot(evaluator: &AccumulatorStackVariant) -> Snapshot {
    match evaluator {
        #[cfg(feature = "halfkx-arch")]
        AccumulatorStackVariant::HalfKP(stack) => halfkx_observe!(
            stack,
            HalfKPStack,
            s,
            Snapshot {
                accumulation: s
                    .current()
                    .accumulator
                    .accumulation
                    .iter()
                    .flat_map(|a| a.0)
                    .collect(),
                ..Snapshot::default()
            }
        ),
        #[cfg(feature = "halfkx-arch")]
        AccumulatorStackVariant::HalfKaSplit(stack) => halfkx_observe!(
            stack,
            HalfKaSplitStack,
            s,
            Snapshot {
                accumulation: s
                    .current()
                    .accumulator
                    .accumulation
                    .iter()
                    .flat_map(|a| a.0)
                    .collect(),
                ..Snapshot::default()
            }
        ),
        #[cfg(feature = "halfkx-arch")]
        AccumulatorStackVariant::HalfKaMerged(stack) => halfkx_observe!(
            stack,
            HalfKaMergedStack,
            s,
            Snapshot {
                accumulation: s
                    .current()
                    .accumulator
                    .accumulation
                    .iter()
                    .flat_map(|a| a.0)
                    .collect(),
                ..Snapshot::default()
            }
        ),
        #[cfg(feature = "halfkx-arch")]
        AccumulatorStackVariant::HalfKaHmSplit(stack) => halfkx_observe!(
            stack,
            HalfKaHmSplitStack,
            s,
            Snapshot {
                accumulation: s
                    .current()
                    .accumulator
                    .accumulation
                    .iter()
                    .flat_map(|a| a.0)
                    .collect(),
                ..Snapshot::default()
            }
        ),
        #[cfg(feature = "halfkx-arch")]
        AccumulatorStackVariant::HalfKaHmMerged(stack) => halfkx_observe!(
            stack,
            HalfKaHmMergedStack,
            s,
            Snapshot {
                accumulation: s
                    .current()
                    .accumulator
                    .accumulation
                    .iter()
                    .flat_map(|a| a.0)
                    .collect(),
                ..Snapshot::default()
            }
        ),
        #[cfg(feature = "layerstack-arch")]
        AccumulatorStackVariant::LayerStacks(stack) => {
            layer_observe!(stack, s, layer_snapshot(s.current()))
        }
        #[cfg(feature = "nnue-runtime-dimensions")]
        AccumulatorStackVariant::DynamicHalfKx(stack) => Snapshot {
            accumulation: stack.borrow().test_accumulation().to_vec(),
            ..Snapshot::default()
        },
        #[cfg(feature = "nnue-runtime-dimensions")]
        AccumulatorStackVariant::DynamicLayerStacks(stack) => {
            dynamic_layer_snapshot(&stack.borrow())
        }
        #[cfg(not(feature = "halfkx-arch"))]
        _ => unreachable!("loader rejects HalfKX in this build"),
    }
}

fn compare(
    evaluator: &mut SearchEvaluator,
    legacy: &mut AccumulatorStackVariant,
    cache: &mut Option<nnue::LayerStacksAccCache>,
    pos: &Position,
) {
    let expected = nnue::evaluate_dispatch(pos, legacy, cache);
    assert_eq!(evaluator.evaluate(pos), expected, "{}", pos.to_sfen());
    assert_eq!(snapshot(evaluator), legacy_snapshot(legacy), "{}", pos.to_sfen());
    if let Some(progress) = snapshot(evaluator).progress {
        assert_eq!(
            progress,
            nnue::compute_progresskpabs_sum(pos, &nnue::get_layer_stack_progress_kpabs_weights())
                .to_bits()
        );
    }
    let network = get_network().unwrap();
    let mut refreshed = SearchEvaluator::from_network(&network);
    assert_eq!(refreshed.evaluate(pos), expected);
    assert_eq!(snapshot(evaluator), snapshot(&refreshed), "{}", pos.to_sfen());
}

#[cfg(all(
    feature = "threat-refresh",
    feature = "layerstacks-dense-concat-768x16x64"
))]
fn check_public_threat_accumulator() {
    let model = nnue::net_delta::test_utils::build_synthetic_layer_stacks(
        "HalfKaHmMerged",
        nnue::HALFKA_HM_DIMENSIONS,
        768,
        16,
        64,
        4,
    );
    let bytes = with_auxiliary_weights(
        with_dense_concat_head(model.bytes),
        nnue::HALFKA_HM_DIMENSIONS,
        4,
        true,
    );
    nnue::init_nnue_from_bytes(&bytes).unwrap();
    let network = get_network().unwrap();
    let mut pos = Position::new();
    pos.set_sfen("9/5k3/4g4/9/9/9/4R4/9/2K6 b - 1").unwrap();
    let width = nnue::expected_threat_width(768);
    let mut expected = vec![0i16; 2 * width];
    nnue::threat_features::for_each_active_threat_index_both(&pos, |side, row| {
        let start = side.index() * width;
        for (col, sum) in expected[start..start + width].iter_mut().enumerate() {
            *sum += i16::from(test_threat_weight(row, col));
        }
    });
    assert!(expected.iter().any(|&value| value != 0));

    let mut stack = AccumulatorStackVariant::from_network(&network);
    nnue::ensure_accumulator_computed(&pos, &mut stack, &mut None);
    assert_eq!(legacy_snapshot(&stack).threat, expected);
    nnue::clear_nnue();
}

#[cfg(feature = "nnue-threat")]
const THREAT_PROFILE_ID: u32 = nnue::threat_exclusion::THREAT_PROFILE_ID;
#[cfg(not(feature = "nnue-threat"))]
const THREAT_PROFILE_ID: u32 = 0;

/// 合成 LayerStacks モデルに Threat を付けるか。動的ローダーが読む Threat は profile 0 だけ。
const MODEL_HAS_THREAT: bool = cfg!(feature = "nnue-threat")
    && (THREAT_PROFILE_ID == 0 || !cfg!(feature = "nnue-runtime-dimensions"));

fn check_models() {
    material::disable_material();
    nnue::configure_layer_stack_routing(nnue::LayerStackBucketMode::ProgressKPAbs, 4, Some(4))
        .unwrap();
    install_progress_weights();
    check_loader_matrix();
    #[cfg(all(
        feature = "threat-refresh",
        feature = "layerstacks-dense-concat-768x16x64"
    ))]
    check_public_threat_accumulator();

    let mut layer_stacks_models = 0;
    search_models::for_each_model(true, |name, mut bytes| {
        if name == "LayerStacks" {
            layer_stacks_models += 1;
            #[cfg(ls_dense_concat)]
            {
                bytes = with_dense_concat_head(bytes);
            }
            bytes = with_auxiliary_weights(
                bytes,
                search_models::LAYER_STACKS_FT.1,
                4,
                MODEL_HAS_THREAT,
            );
            #[cfg(feature = "nnue-threat")]
            if MODEL_HAS_THREAT && nnue::threat_exclusion::THREAT_PROFILE_ID != 0 {
                assert_mismatched_threat_profile_is_rejected(&bytes);
            }
        }
        nnue::init_nnue_from_bytes(&bytes).unwrap();
        let network = get_network().unwrap();
        let mut eager = prepared();
        let mut lazy = prepared();
        let mut legacy = AccumulatorStackVariant::from_network(&network);
        let mut cache = None;
        let mut pos = Position::new();
        pos.set_sfen(SFEN_HIRATE).unwrap();
        compare(&mut eager, &mut legacy, &mut cache, &pos);
        let original = snapshot(&eager);
        if name == "LayerStacks" {
            if cfg!(feature = "nnue-psqt") {
                assert!(original.psqt.iter().any(|&value| value != 0));
            }
            if MODEL_HAS_THREAT && !cfg!(feature = "threat-profile-cross-side") {
                assert!(original.threat.iter().any(|&value| value != 0));
            }
            if cfg!(all(feature = "nnue-progress-diff", not(feature = "nnue-runtime-dimensions"))) {
                assert!(original.progress.is_some());
            }
        }
        let original_value = eager.evaluate(&pos);
        let root_storage = accumulation_address(&eager);
        eager.prepare(get_network());
        assert_eq!(accumulation_address(&eager), root_storage, "{name}: stack reuse");
        compare(&mut eager, &mut legacy, &mut cache, &pos);
        let mut buckets = std::collections::BTreeSet::new();
        let mut progress_values = std::collections::BTreeSet::new();
        record_progress(&pos, &mut buckets, &mut progress_values);
        lazy.evaluate(&pos);
        let mut moves = Vec::new();
        let mut threat_changed = false;
        for (index, usi) in [
            "7g7f", "5a6b", "5i6h", "3c3d", "6h5i", "6b5a", "2g2f", "8c8d", "8h2b+", "3a2b",
            "B*7g", "B*3c", "2f2e", "8d8e", "7f7e",
        ]
        .iter()
        .enumerate()
        {
            let mv = pos.to_move(crate::types::Move::from_usi(usi).unwrap()).unwrap();
            assert!(pos.is_legal(mv));
            let dirty = pos.do_move(mv, pos.gives_check(mv));
            moves.push(mv);
            eager.push(dirty);
            lazy.push(dirty);
            legacy.push(dirty);
            compare(&mut eager, &mut legacy, &mut cache, &pos);
            threat_changed |= snapshot(&eager).threat != original.threat;
            record_progress(&pos, &mut buckets, &mut progress_values);
            if index % 3 == 2 {
                assert_eq!(lazy.evaluate(&pos), eager.evaluate(&pos));
                assert_eq!(snapshot(&lazy), snapshot(&eager));
            }
        }
        assert!(buckets.len() > 1, "{name}: bucket must change");
        assert!(progress_values.len() > 1, "{name}: progress must change");
        if name == "LayerStacks" && cfg!(feature = "nnue-psqt") {
            assert_ne!(snapshot(&eager).psqt, original.psqt);
        }
        if name == "LayerStacks" && MODEL_HAS_THREAT && !cfg!(feature = "threat-refresh") {
            assert!(threat_changed);
        }
        // 未評価の子孫からの再準備でも root と cache を無効化する。
        let mut reused = prepared();
        reused.evaluate(&pos);
        let reused_root = accumulation_address(&reused);
        reused.push(DirtyPiece::default());
        reused.prepare(get_network());
        assert_eq!(accumulation_address(&reused), reused_root);
        let mut initial = Position::new();
        initial.set_sfen(SFEN_HIRATE).unwrap();
        assert_eq!(reused.evaluate(&initial), original_value);
        assert_eq!(snapshot(&reused), original);
        reused.prepare(get_network());
        assert_eq!(reused.evaluate(&pos), eager.evaluate(&pos));
        assert_eq!(snapshot(&reused), snapshot(&eager));
        for mv in moves.into_iter().rev() {
            pos.undo_move(mv);
            eager.pop();
            lazy.pop();
            legacy.pop();
            compare(&mut eager, &mut legacy, &mut cache, &pos);
            assert_eq!(lazy.evaluate(&pos), eager.evaluate(&pos));
            assert_eq!(snapshot(&lazy), snapshot(&eager));
        }
        assert_eq!(snapshot(&eager), original);
        // null move の空差分も同じスタック寿命で扱う。
        pos.do_null_move();
        eager.push(DirtyPiece::default());
        legacy.push(DirtyPiece::default());
        compare(&mut eager, &mut legacy, &mut cache, &pos);
        pos.undo_null_move();
        eager.pop();

        material::set_material_level(MaterialLevel::Lv1);
        let mut selected = prepared();
        if cfg!(feature = "layerstack-arch")
            && matches!(name, "LayerStacks")
            && !cfg!(feature = "nnue-runtime-dimensions")
        {
            assert_eq!(selected.evaluate(&pos), original_value);
        } else {
            assert_eq!(selected.evaluate(&pos), material::evaluate_material(&pos));
        }
        material::disable_material();
        {
            let lazy_owner = lazy;
            let selected_owner = selected;
            assert!(!matches!(lazy_owner, SearchEvaluator::Uninitialized));
            assert!(!matches!(selected_owner, SearchEvaluator::Uninitialized));
        }
        drop(network);
        // Material の設定・net の解放は、準備済み評価器の所有する重みを変えない。
        nnue::clear_nnue();
        material::set_material_level(MaterialLevel::Lv9);
        assert_eq!(eager.evaluate(&pos), original_value);
        material::disable_material();
        if name == "LayerStacks" && !cfg!(ls_dense_concat) {
            use nnue::net_delta::{NetCoefficientId, NetDelta, NetTensorKind};
            let mut standalone = NNUENetwork::from_bytes(&bytes).unwrap();
            let id = NetCoefficientId {
                kind: NetTensorKind::FtBias,
                bucket: None,
                index: 0,
            };
            let before = standalone.net_coefficient(&id).unwrap();
            let deltas = [NetDelta {
                id: id.clone(),
                delta: 17,
            }];
            {
                let owner = SearchEvaluator::from_network(&standalone);
                assert!(!matches!(owner, SearchEvaluator::Uninitialized));
                assert_eq!(
                    standalone.apply_net_deltas(&deltas),
                    Err(nnue::NetDeltaError::SharedNetwork)
                );
                assert_eq!(standalone.net_coefficient(&id).unwrap(), before);
            }
            standalone.apply_net_deltas(&deltas).unwrap();
            assert_eq!(standalone.net_coefficient(&id).unwrap(), before + 17);
            nnue::init_nnue_from_bytes_with_deltas(
                &bytes,
                &[NetDelta {
                    id: NetCoefficientId {
                        kind: NetTensorKind::FtBias,
                        bucket: None,
                        index: 0,
                    },
                    delta: 17,
                }],
            )
            .unwrap();
        } else {
            let arch_len = u32::from_le_bytes(bytes[8..12].try_into().unwrap()) as usize;
            let bias = 12 + arch_len + 4;
            if name == "LayerStacks" {
                let bias = bias + 8 + nnue::leb128::LEB128_MAGIC.len();
                bytes[bias] += 17;
            } else {
                let old = i16::from_le_bytes(bytes[bias..bias + 2].try_into().unwrap());
                bytes[bias..bias + 2].copy_from_slice(&(old + 17).to_le_bytes());
            }
            nnue::init_nnue_from_bytes(&bytes).unwrap();
        }
        let mut replaced = prepared();
        replaced.evaluate(&pos);
        reused.prepare(get_network());
        assert_eq!(reused.evaluate(&pos), replaced.evaluate(&pos));
        assert_eq!(snapshot(&reused), snapshot(&replaced));
        assert_ne!(snapshot(&replaced), original, "{name}: net 再読み込みの bias");
        assert_eq!(eager.evaluate(&pos), original_value);
        assert_eq!(snapshot(&eager), original);
    });
    if cfg!(all(
        any(feature = "ft-halfka_hm_merged", feature = "ft-halfka_merged"),
        any(
            feature = "layerstacks-1024x15x64",
            feature = "layerstacks-1536x15x64",
            feature = "layerstacks-2304x15x64",
            feature = "layerstacks-3072x15x64"
        )
    )) {
        assert!(layer_stacks_models > 0);
    }
    nnue::clear_nnue();
    let mut pos = Position::new();
    pos.set_sfen(SFEN_HIRATE).unwrap();
    for level in [
        MaterialLevel::Lv1,
        MaterialLevel::Lv2,
        MaterialLevel::Lv3,
        MaterialLevel::Lv4,
        MaterialLevel::Lv7,
        MaterialLevel::Lv8,
        MaterialLevel::Lv9,
    ] {
        material::set_material_level(level);
        let mut evaluator = prepared();
        let expected = material::evaluate_material(&pos);
        material::disable_material();
        assert_eq!(evaluator.evaluate(&pos), expected);
    }
}

#[test]
fn typed_evaluator_matches_dispatch_refresh_and_reload() {
    const CHILD: &str = "RSHOGI_TYPED_EVALUATOR_CHILD";
    if std::env::var_os(CHILD).is_some() {
        check_models();
        return;
    }
    let output = std::process::Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "nnue::search_evaluator::tests::typed_evaluator_matches_dispatch_refresh_and_reload",
            "--nocapture",
        ])
        .env(CHILD, "1")
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}

#[test]
#[should_panic(
    expected = "NNUE network not loaded and MaterialLevel not set. Use 'setoption name EvalFile' or 'setoption name MaterialLevel'."
)]
fn unloaded_evaluator_preserves_error() {
    SearchEvaluator::Uninitialized.evaluate(&Position::new());
}

fn install_progress_weights() {
    use crate::types::{Color, Square};
    let mut weights = vec![0.0; nnue::SHOGI_PROGRESS_KP_ABS_NUM_WEIGHTS];
    let mut pos = Position::new();
    pos.set_sfen(SFEN_HIRATE).unwrap();
    let pawn = pos.piece_on(Square::from_usi("7g").unwrap());
    // 2 進数で厳密に表現できる係数で差分更新と全再計算の bit 一致を検証する。
    for (square, weight) in [("7g", -4.0), ("7f", 4.0)] {
        let bp = nnue::BonaPiece::from_piece_square(
            pawn,
            Square::from_usi(square).unwrap(),
            Color::Black,
        );
        for king in 0..Square::NUM {
            weights[king * nnue::FE_OLD_END + bp.value() as usize] = weight;
        }
    }
    nnue::set_layer_stack_progress_kpabs_weights(weights.into_boxed_slice()).unwrap();
}

fn record_progress(
    pos: &Position,
    buckets: &mut std::collections::BTreeSet<usize>,
    sums: &mut std::collections::BTreeSet<u32>,
) {
    let sum = nnue::compute_progresskpabs_sum(pos, &nnue::get_layer_stack_progress_kpabs_weights());
    sums.insert(sum.to_bits());
    buckets.insert(nnue::progress_sum_to_bucket(sum, 4));
}

fn check_loader_matrix() {
    let mut pos = Position::new();
    pos.set_sfen(SFEN_HIRATE).unwrap();
    let mut evaluator = SearchEvaluator::Uninitialized;
    let mut check = |name: &str, bytes: Vec<u8>, enabled: bool| {
        let result = nnue::init_nnue_from_bytes(&bytes);
        if enabled {
            result.unwrap_or_else(|error| panic!("{name}: {error}"));
            evaluator.prepare(get_network());
            let network = get_network().unwrap();
            let mut legacy = AccumulatorStackVariant::from_network(&network);
            compare(&mut evaluator, &mut legacy, &mut None, &pos);
            let mut search = crate::search::Search::new_with_eval_hash(1, 1);
            let limits = crate::search::LimitsType {
                depth: 1,
                ..Default::default()
            };
            let result = search.go(&mut pos, limits, None::<fn(&crate::search::SearchInfo)>);
            assert_eq!(result.depth, 1, "{name}");
        } else {
            let error = result.expect_err(name);
            assert!(
                matches!(
                    error.kind(),
                    std::io::ErrorKind::Unsupported | std::io::ErrorKind::InvalidData
                ),
                "{name}: {error}"
            );
            assert!(!error.to_string().is_empty());
        }
        nnue::clear_nnue();
    };
    // FT slot で絞らず、edition と異なる全 FT も loader へ渡す。
    search_models::for_each_halfkx_model(|name, bytes| {
        check(
            name,
            bytes,
            cfg!(any(feature = "halfkx-arch", feature = "nnue-runtime-dimensions")),
        );
    });
    for (name, dimensions, enabled) in [
        ("HalfKP", nnue::HALFKP_DIMENSIONS, cfg!(feature = "ft-halfkp")),
        ("HalfKaSplit", nnue::HALFKA_DIMENSIONS, cfg!(feature = "ft-halfka_split")),
        (
            "HalfKaMerged",
            nnue::HALFKA_MERGED_DIMENSIONS,
            cfg!(feature = "ft-halfka_merged"),
        ),
        (
            "HalfKaHmSplit",
            nnue::HALFKA_HM_SPLIT_DIMENSIONS,
            cfg!(feature = "ft-halfka_hm_split"),
        ),
        (
            "HalfKaHmMerged",
            nnue::HALFKA_HM_DIMENSIONS,
            cfg!(feature = "ft-halfka_hm_merged"),
        ),
    ] {
        // 各 edition の有効形状と、どの静的 edition にも存在しない形状を含める。
        for (l1, l2, l3, shape_enabled) in [
            (1536, 16, 32, cfg!(feature = "layerstacks-1536x15x32")),
            (1536, 32, 32, cfg!(feature = "layerstacks-1536x31x32")),
            (768, 16, 32, cfg!(feature = "layerstacks-768x15x32")),
            (768, 8, 32, cfg!(feature = "layerstacks-768x7x32")),
            (512, 16, 32, cfg!(feature = "layerstacks-512x15x32")),
            (1024, 16, 32, cfg!(feature = "layerstacks-1024x15x32")),
            (3072, 16, 32, cfg!(feature = "layerstacks-3072x15x32")),
            (1024, 16, 64, cfg!(feature = "layerstacks-1024x15x64")),
            (2304, 16, 64, cfg!(feature = "layerstacks-2304x15x64")),
            (3072, 16, 64, cfg!(feature = "layerstacks-3072x15x64")),
            (1536, 16, 64, cfg!(feature = "layerstacks-1536x15x64")),
            (128, 8, 16, false),
        ] {
            if !shape_enabled && l1 != 128 && (l1, l2) != (1536, 16) {
                continue;
            }
            // 1 モデルの生成と読み込みに数秒かかるので、寸法を実行時に決める build では全 FT と全形状の
            // 直積にしない。汎用側は形状によらず同じコードなので最小の形状だけを使い、静的側は FT と
            // 形状を片方ずつ変えて、それぞれの型を 1 度は通す。
            if cfg!(feature = "nnue-runtime-dimensions")
                && l1 != 128
                && !(shape_enabled && (name == "HalfKaHmMerged" || (l1, l2, l3) == (1536, 16, 32)))
            {
                continue;
            }
            let model = nnue::net_delta::test_utils::build_synthetic_layer_stacks(
                name, dimensions, l1, l2, l3, 4,
            );
            check(
                name,
                model.bytes,
                cfg!(feature = "nnue-runtime-dimensions")
                    || (cfg!(feature = "layerstack-arch")
                        && !cfg!(feature = "nnue-effect-bucket")
                        && !cfg!(ls_dense_concat)
                        && enabled
                        && shape_enabled),
            );
        }
    }
    #[cfg(feature = "nnue-effect-bucket")]
    for config in [
        nnue::EffectBucketConfig::KINGFIXED_2X2,
        nnue::EffectBucketConfig::KINGFIXED_3X3,
    ] {
        let l1 = if cfg!(feature = "layerstacks-512x15x32") {
            512
        } else {
            1024
        };
        let mut model = nnue::net_delta::test_utils::build_synthetic_layer_stacks(
            "HalfKaHmMerged",
            config.dimensions(),
            l1,
            16,
            32,
            4,
        );
        let old_len = u32::from_le_bytes(model.bytes[8..12].try_into().unwrap()) as usize;
        let arch = format!(
            "Features=HalfKaHmMerged[{}->{l1}x2],LayerStacks,l2=16,l3=32,EffectBucket={}x{}fixed",
            config.dimensions(),
            if config.nb == 4 { 2 } else { 3 },
            if config.nb == 4 { 2 } else { 3 },
        );
        model.bytes.splice(
            8..12 + old_len,
            (arch.len() as u32).to_le_bytes().into_iter().chain(arch.bytes()),
        );
        check(
            "EffectBucket",
            model.bytes,
            config == nnue::bona_piece_effect_bucket::EFFECT_BUCKET_CONFIG,
        );
    }
}

#[cfg(ls_dense_concat)]
fn with_dense_concat_head(mut bytes: Vec<u8>) -> Vec<u8> {
    let arch_len = u32::from_le_bytes(bytes[8..12].try_into().unwrap()) as usize;
    let (ft, l1, l2) =
        nnue::spec::parse_arch_dimensions(std::str::from_utf8(&bytes[12..12 + arch_len]).unwrap());
    let split_skip_bucket_bytes = 4 + (4 + ft) * l1 + (4 + 32) * l2 + 4 + l2;
    let buckets = u32::from_le_bytes(bytes[12 + arch_len..16 + arch_len].try_into().unwrap());
    // SplitSkip の fc_1 は 30 入力を 32 に padding 済み。fc_2 に fc_0 と fc_1 の二乗分を足す。
    let mut bucket_end = bytes.len();
    for _ in 0..buckets {
        bytes.splice(bucket_end..bucket_end, std::iter::repeat_n(0, 2 * l1 + l2));
        bucket_end -= split_skip_bucket_bytes;
    }
    let arch = super::super::dense_concat_tests::dense_concat_arch(ft, l1, l2);
    bytes.splice(
        8..12 + arch_len,
        (arch.len() as u32).to_le_bytes().into_iter().chain(arch.bytes()),
    );
    bytes
}

/// ヘッダの ID だけを変えたモデルを読み込めないことを確かめる。
#[cfg(feature = "nnue-threat")]
fn assert_mismatched_threat_profile_is_rejected(bytes: &[u8]) {
    let stored = nnue::threat_exclusion::THREAT_PROFILE_ID;
    let header = stored ^ 1;
    let (from, to) = (format!("ThreatProfile={stored}"), format!("ThreatProfile={header}"));
    let arch_len = u32::from_le_bytes(bytes[8..12].try_into().unwrap()) as usize;
    let arch = std::str::from_utf8(&bytes[12..12 + arch_len]).unwrap();
    let position = 12 + arch.find(&from).expect("ThreatProfile token");
    assert_eq!(from.len(), to.len());
    let mut mismatched = bytes.to_vec();
    mismatched[position..position + to.len()].copy_from_slice(to.as_bytes());
    let error = nnue::init_nnue_from_bytes(&mismatched).err().unwrap().to_string();
    assert!(
        error.contains(&format!("header ThreatProfile={header}, stored id={stored}")),
        "{error}"
    );
}

#[cfg(feature = "nnue-threat")]
fn test_threat_weight(row: usize, col: usize) -> u8 {
    ((row * 7 + col) % 5) as u8
}

fn with_auxiliary_weights(
    bytes: Vec<u8>,
    dimensions: usize,
    buckets: usize,
    has_threat: bool,
) -> Vec<u8> {
    let has_psqt = cfg!(feature = "nnue-psqt");
    if !has_psqt && !has_threat {
        return bytes;
    }
    let arch_len = u32::from_le_bytes(bytes[8..12].try_into().unwrap()) as usize;
    let mut arch = String::from_utf8(bytes[12..12 + arch_len].to_vec()).unwrap();
    let mut extensions = String::new();
    use std::fmt::Write;
    if has_psqt {
        write!(extensions, "PSQT={buckets},").unwrap();
    }
    #[cfg(feature = "nnue-threat")]
    let threat_profile = nnue::threat_exclusion::THREAT_PROFILE_ID;
    #[cfg(feature = "nnue-threat")]
    let threat_width = {
        let (l1, _, _) = nnue::spec::parse_arch_dimensions(&arch);
        let width = nnue::expected_threat_width(l1);
        if has_threat {
            write!(extensions, "Threat={},", nnue::threat_features::THREAT_DIMENSIONS).unwrap();
            if threat_profile != 0 {
                write!(extensions, "ThreatProfile={threat_profile},").unwrap();
            }
            if width != l1 {
                arch.push_str(&format!(",ThreatWidth={width}"));
            }
        }
        width
    };
    if let Some(head) = arch.find("Head=DenseConcat,") {
        arch.insert_str(head, &extensions);
        #[cfg(feature = "nnue-threat")]
        if has_threat {
            arch = arch.replacen(
                &format!("[{dimensions}->"),
                &format!("[{}->", dimensions + nnue::threat_features::THREAT_DIMENSIONS),
                1,
            );
        }
    } else {
        arch.push(',');
        arch.push_str(extensions.trim_end_matches(','));
    }
    let block_size_offset = 12 + arch_len + 8 + nnue::leb128::LEB128_MAGIC.len();
    let block_size =
        u32::from_le_bytes(bytes[block_size_offset..block_size_offset + 4].try_into().unwrap())
            as usize;
    let ft_end = block_size_offset + 4 + block_size;
    let mut result = bytes[..8].to_vec();
    result.extend_from_slice(&(arch.len() as u32).to_le_bytes());
    result.extend_from_slice(arch.as_bytes());
    result.extend_from_slice(&bytes[12 + arch_len..ft_end]);
    if has_psqt {
        for i in 0..(dimensions + 1) * buckets {
            result.extend_from_slice(&((i % 29) as i32 - 14).to_le_bytes());
        }
    }
    #[cfg(feature = "nnue-threat")]
    if has_threat {
        if threat_profile != 0 {
            result.extend_from_slice(&threat_profile.to_le_bytes());
        }
        for row in 0..nnue::threat_features::THREAT_DIMENSIONS {
            for col in 0..threat_width {
                result.push(test_threat_weight(row, col));
            }
        }
    }
    result.extend_from_slice(&bytes[ft_end..]);
    result
}

fn accumulation_address(evaluator: &SearchEvaluator) -> *const i16 {
    match evaluator {
        #[cfg(feature = "halfkx-arch")]
        SearchEvaluator::HalfKP { stack, .. } => halfkx_observe!(
            stack,
            HalfKPStack,
            s,
            s.current().accumulator.accumulation[0].0.as_ptr()
        ),
        #[cfg(feature = "halfkx-arch")]
        SearchEvaluator::HalfKaSplit { stack, .. } => halfkx_observe!(
            stack,
            HalfKaSplitStack,
            s,
            s.current().accumulator.accumulation[0].0.as_ptr()
        ),
        #[cfg(feature = "halfkx-arch")]
        SearchEvaluator::HalfKaMerged { stack, .. } => halfkx_observe!(
            stack,
            HalfKaMergedStack,
            s,
            s.current().accumulator.accumulation[0].0.as_ptr()
        ),
        #[cfg(feature = "halfkx-arch")]
        SearchEvaluator::HalfKaHmSplit { stack, .. } => halfkx_observe!(
            stack,
            HalfKaHmSplitStack,
            s,
            s.current().accumulator.accumulation[0].0.as_ptr()
        ),
        #[cfg(feature = "halfkx-arch")]
        SearchEvaluator::HalfKaHmMerged { stack, .. } => halfkx_observe!(
            stack,
            HalfKaHmMergedStack,
            s,
            s.current().accumulator.accumulation[0].0.as_ptr()
        ),
        #[cfg(feature = "layerstack-arch")]
        SearchEvaluator::LayerStacks { stack, .. } => {
            layer_observe!(stack, s, s.current().accumulator.accumulation[0].as_ptr())
        }
        #[cfg(feature = "nnue-runtime-dimensions")]
        SearchEvaluator::DynamicHalfKx { stack, .. } => stack.test_accumulation().as_ptr(),
        #[cfg(feature = "nnue-runtime-dimensions")]
        SearchEvaluator::DynamicLayerStacks { stack, .. } => stack.test_accumulation().as_ptr(),
        SearchEvaluator::Material { .. } | SearchEvaluator::Uninitialized => std::ptr::null(),
    }
}
