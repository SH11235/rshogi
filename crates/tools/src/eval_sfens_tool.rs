//! eval_sfens - SFEN テキストファイルから指定局面を LayerStacks NNUE で評価
//!
//! # 使用方法
//!
//! ```bash
//! cargo run --release -p tools --bin eval_sfens -- \
//!   --nnue path/to/quantised.bin \
//!   --sfens path/to/sfens.txt \
//!   --progress-coeff path/to/progress.bin \
//!   --progress-buckets 8 \
//!   --count 10
//! ```

use crate::nnue_routing::{LayerStackBucketer, NativeRouting, ProgressCoefficients};
use anyhow::{Context, Result};
use clap::{Parser, ValueEnum};
use std::io::{BufRead, BufReader};
use std::path::PathBuf;

use rshogi_core::nnue::{
    AccumulatorLayerStacks, AffineTransform, FeatureSet, LayerStackBucketMode, LsFeatureSpec,
    NNUENetwork, NetworkLayerStacks, ls_dispatch_ft_size, sqr_clipped_relu_transform,
};
use rshogi_core::position::Position;
use rshogi_core::types::Color;

#[derive(Parser)]
#[command(name = "eval_sfens", about = "LayerStacks NNUE で SFEN 局面を評価")]
struct Cli {
    /// NNUE ファイルパス
    #[arg(long)]
    nnue: PathBuf,

    /// SFEN ファイルパス（1行1局面）
    #[arg(long)]
    sfens: PathBuf,

    /// 評価する局面数
    #[arg(long, default_value_t = 10)]
    count: usize,

    /// 進行度方式（既定: progresskpabs）。ヘッダに ls_bucket= があれば spec を使う。
    #[arg(long, value_enum)]
    bucket_mode: Option<BucketMode>,

    /// progress.bin (f64 LE の KP-absolute 進行度重み) のパス
    #[arg(long)]
    progress_coeff: Option<PathBuf>,

    /// 進行度方式が推論に使う bucket 数。
    #[arg(long)]
    progress_buckets: Option<usize>,

    /// Dump detailed intermediates for the first evaluated position (to stderr)
    #[arg(long, default_value_t = false)]
    dump_debug_first: bool,
}

#[derive(Debug, Clone, Copy, ValueEnum)]
enum BucketMode {
    #[value(name = "kingrank9")]
    KingRank9,
    #[value(name = "progresskpabs")]
    ProgressKpabs,
    #[value(name = "progresskpabsq16")]
    ProgressKpabsQ16,
}

impl BucketMode {
    fn mode(self) -> LayerStackBucketMode {
        match self {
            Self::KingRank9 => LayerStackBucketMode::KingRank9,
            Self::ProgressKpabs => LayerStackBucketMode::ProgressKPAbs,
            Self::ProgressKpabsQ16 => LayerStackBucketMode::ProgressKPAbsQ16,
        }
    }
}

fn padded_input(input_dim: usize) -> usize {
    input_dim.div_ceil(32) * 32
}

fn scrambled_weight_index(linear: usize, padded_input_dim: usize, output_dim: usize) -> usize {
    const CHUNK_SIZE: usize = 4;
    (linear / CHUNK_SIZE) % (padded_input_dim / CHUNK_SIZE) * output_dim * CHUNK_SIZE
        + linear / padded_input_dim * CHUNK_SIZE
        + linear % CHUNK_SIZE
}

fn affine_scalar<const INPUT_DIM: usize, const OUTPUT_DIM: usize>(
    layer: &AffineTransform<INPUT_DIM, OUTPUT_DIM>,
    input: &[u8],
    output: &mut [i32; OUTPUT_DIM],
) {
    let padded = padded_input(INPUT_DIM);
    debug_assert!(input.len() >= padded);
    let use_scrambled = if cfg!(all(target_arch = "x86_64", target_feature = "avx2")) {
        OUTPUT_DIM.is_multiple_of(8) && OUTPUT_DIM > 0
    } else if cfg!(all(
        target_arch = "x86_64",
        target_feature = "ssse3",
        not(target_feature = "avx2")
    )) {
        OUTPUT_DIM.is_multiple_of(4) && OUTPUT_DIM > 0
    } else {
        false
    };
    for (j, out) in output.iter_mut().enumerate() {
        let mut acc = layer.biases[j];
        let row_offset = j * padded;
        for (i, &in_val) in input.iter().enumerate().take(INPUT_DIM) {
            let linear = row_offset + i;
            let weight_idx = if use_scrambled {
                scrambled_weight_index(linear, padded, OUTPUT_DIM)
            } else {
                linear
            };
            acc += i32::from(layer.weights[weight_idx]) * i32::from(in_val);
        }
        *out = acc;
    }
}

fn compare_i32_slices(label: &str, lhs: &[i32], rhs: &[i32]) {
    let mut mismatch = 0usize;
    let mut max_abs = 0i32;
    let mut first_mismatch: Option<usize> = None;
    for (idx, (&a, &b)) in lhs.iter().zip(rhs.iter()).enumerate() {
        let d = (a - b).abs();
        if d != 0 {
            mismatch += 1;
            if first_mismatch.is_none() {
                first_mismatch = Some(idx);
            }
            if d > max_abs {
                max_abs = d;
            }
        }
    }
    if let Some(idx) = first_mismatch {
        eprintln!(
            "[debug] {label}: mismatch={} max_abs_diff={} first_idx={} lhs={} rhs={}",
            mismatch, max_abs, idx, lhs[idx], rhs[idx]
        );
    } else {
        eprintln!("[debug] {label}: exact match");
    }
}

fn compare_i16_vs_i32(label: &str, lhs: &[i16], rhs: &[i32]) {
    let mut mismatch = 0usize;
    let mut max_abs = 0i32;
    let mut first_mismatch: Option<usize> = None;
    for (idx, (&a, &b)) in lhs.iter().zip(rhs.iter()).enumerate() {
        let d = (i32::from(a) - b).abs();
        if d != 0 {
            mismatch += 1;
            if first_mismatch.is_none() {
                first_mismatch = Some(idx);
            }
            if d > max_abs {
                max_abs = d;
            }
        }
    }
    if let Some(idx) = first_mismatch {
        eprintln!(
            "[debug] {label}: mismatch={} max_abs_diff={} first_idx={} lhs={} rhs={}",
            mismatch, max_abs, idx, lhs[idx], rhs[idx]
        );
    } else {
        eprintln!("[debug] {label}: exact match");
    }
}

fn recompute_ft_scalar<
    const L1: usize,
    const LS_L1_OUT: usize,
    const LS_L2_IN: usize,
    const LS_L2_PADDED_INPUT: usize,
    const LS_L2_OUT: usize,
    FT: LsFeatureSpec,
>(
    network: &NetworkLayerStacks<L1, LS_L1_OUT, LS_L2_IN, LS_L2_PADDED_INPUT, FT, LS_L2_OUT>,
    pos: &Position,
    perspective: Color,
) -> [i32; L1] {
    let mut acc = [0i32; L1];
    for (dst, &b) in acc.iter_mut().zip(network.feature_transformer.biases.0.iter()) {
        *dst = i32::from(b);
    }
    let active = <FT::Set as FeatureSet>::collect_active_indices(pos, perspective);
    for index in active.iter() {
        let offset = index * L1;
        for (i, dst) in acc.iter_mut().enumerate() {
            *dst += i32::from(network.feature_transformer.piece_weight(offset + i));
        }
    }
    acc
}

fn dump_debug_first<
    const L1: usize,
    const LS_L1_OUT: usize,
    const LS_L2_IN: usize,
    const LS_L2_PADDED_INPUT: usize,
    const LS_L2_OUT: usize,
    FT: LsFeatureSpec,
>(
    network: &NetworkLayerStacks<L1, LS_L1_OUT, LS_L2_IN, LS_L2_PADDED_INPUT, FT, LS_L2_OUT>,
    pos: &Position,
    acc: &AccumulatorLayerStacks<L1>,
    sfen: &str,
    bucket_index: usize,
    raw: i32,
    score: i32,
) {
    eprintln!("[debug] ==================================================");
    eprintln!("[debug] sfen={sfen}");
    eprintln!("[debug] side_to_move={:?}", pos.side_to_move());
    eprintln!("[debug] bucket={bucket_index} raw={raw} score={score}");

    let black_active = <FT::Set as FeatureSet>::collect_active_indices(pos, Color::Black);
    let white_active = <FT::Set as FeatureSet>::collect_active_indices(pos, Color::White);
    eprintln!(
        "[debug] active_features black={} white={}",
        black_active.len(),
        white_active.len()
    );
    eprintln!(
        "[debug] active_features black first16={:?}",
        black_active.iter().take(16).collect::<Vec<_>>()
    );
    eprintln!(
        "[debug] active_features white first16={:?}",
        white_active.iter().take(16).collect::<Vec<_>>()
    );

    let black_scalar = recompute_ft_scalar(network, pos, Color::Black);
    let white_scalar = recompute_ft_scalar(network, pos, Color::White);
    compare_i16_vs_i32(
        "FT acc black(simd vs scalar)",
        acc.get(Color::Black as usize),
        &black_scalar,
    );
    compare_i16_vs_i32(
        "FT acc white(simd vs scalar)",
        acc.get(Color::White as usize),
        &white_scalar,
    );

    let side_to_move = pos.side_to_move();
    let (us_acc, them_acc) = if side_to_move == Color::Black {
        (acc.get(Color::Black as usize), acc.get(Color::White as usize))
    } else {
        (acc.get(Color::White as usize), acc.get(Color::Black as usize))
    };
    eprintln!("[debug] us_acc first16={:?}", &us_acc[..16]);
    eprintln!("[debug] them_acc first16={:?}", &them_acc[..16]);

    let mut transformed = [0u8; L1];
    sqr_clipped_relu_transform(us_acc, them_acc, &mut transformed);
    eprintln!("[debug] transformed first32={:?}", &transformed[..32]);

    let bucket = &network.layer_stacks.buckets[bucket_index];

    let mut l1_simd = [0i32; LS_L1_OUT];
    let mut l1_scalar = [0i32; LS_L1_OUT];
    bucket.l1().propagate(&transformed, &mut l1_simd);
    affine_scalar(bucket.l1(), &transformed, &mut l1_scalar);
    compare_i32_slices("LayerStack L1(simd vs scalar)", &l1_simd, &l1_scalar);
    eprintln!("[debug] l1_out={l1_simd:?}");

    #[cfg(not(any(
        feature = "layerstacks-dense-concat-2304x16x64",
        feature = "layerstacks-dense-concat-1536x16x64",
        feature = "layerstacks-dense-concat-4096x16x64",
        feature = "layerstacks-dense-concat-6144x16x64",
        feature = "layerstacks-dense-concat-8192x16x64",
        feature = "layerstacks-dense-concat-12288x16x64"
    )))]
    {
        let main_dim = LS_L1_OUT - 1;
        let l1_skip = l1_simd[main_dim];
        let mut l2_input = [0u8; LS_L2_PADDED_INPUT];
        for i in 0..main_dim {
            let v = i64::from(l1_simd[i]);
            let sqr = ((v * v) >> 19).clamp(0, 127) as u8;
            let crelu = (l1_simd[i] >> 6).clamp(0, 127) as u8;
            l2_input[i] = sqr;
            l2_input[main_dim + i] = crelu;
        }
        eprintln!("[debug] l2_input[0..{LS_L2_IN}]={:?}", &l2_input[..LS_L2_IN]);

        let mut l2_simd = [0i32; LS_L2_OUT];
        let mut l2_scalar = [0i32; LS_L2_OUT];
        bucket.l2.propagate(&l2_input, &mut l2_simd);
        affine_scalar(&bucket.l2, &l2_input, &mut l2_scalar);
        compare_i32_slices("LayerStack L2(simd vs scalar)", &l2_simd, &l2_scalar);
        eprintln!("[debug] l2_out first16={:?}", &l2_simd[..16]);

        let mut l2_relu = [0u8; LS_L2_OUT];
        for (dst, &v) in l2_relu.iter_mut().zip(l2_simd.iter()) {
            *dst = (v >> 6).clamp(0, 127) as u8;
        }

        let mut out_simd = [0i32; 1];
        let mut out_scalar = [0i32; 1];
        bucket.output.propagate(&l2_relu, &mut out_simd);
        affine_scalar(&bucket.output, &l2_relu, &mut out_scalar);
        compare_i32_slices("LayerStack Output(simd vs scalar)", &out_simd, &out_scalar);

        let raw_reconstructed = out_simd[0] + l1_skip;
        eprintln!(
            "[debug] raw_reconstructed={} (output={} + skip={})",
            raw_reconstructed, out_simd[0], l1_skip
        );
    }
    eprintln!("[debug] raw_from_network={raw}");
    eprintln!("[debug] ==================================================");
}

fn run_eval_for_network<
    const L1: usize,
    const LS_L1_OUT: usize,
    const LS_L2_IN: usize,
    const LS_L2_PADDED_INPUT: usize,
    const LS_L2_OUT: usize,
    FT: LsFeatureSpec,
>(
    cli: &Cli,
    network: &NetworkLayerStacks<L1, LS_L1_OUT, LS_L2_IN, LS_L2_PADDED_INPUT, FT, LS_L2_OUT>,
) -> Result<()> {
    eprintln!("fv_scale: {}", network.fv_scale);
    let spec = network.bucket_spec();
    let bucketer = if let Some(spec) = spec {
        eprintln!("bucket_mode: spec");
        LayerStackBucketer::Spec(spec)
    } else {
        eprintln!(
            "bucket_mode: {}",
            cli.bucket_mode.unwrap_or(BucketMode::ProgressKpabs).mode().as_str()
        );
        LayerStackBucketer::from_configured(network.num_buckets, cli.progress_buckets.unwrap_or(1))?
    };

    let file = std::fs::File::open(&cli.sfens)
        .with_context(|| format!("Failed to open: {:?}", cli.sfens))?;
    let reader = BufReader::new(file);

    let mut pos = Position::new();
    let mut acc = AccumulatorLayerStacks::<L1>::new();
    let mut dumped_debug = false;

    // raw は network head 出力、score は Value 内部スケール (歩=90)、score_cp は cp (歩=100)。
    println!("sfen\tbucket\traw\tscore\tscore_cp");
    for (i, line) in reader.lines().enumerate() {
        if i >= cli.count {
            break;
        }
        let sfen = line?;
        let sfen = sfen.trim().to_string();
        if sfen.is_empty() {
            continue;
        }

        pos.set_sfen(&sfen).with_context(|| format!("Invalid SFEN: {sfen}"))?;
        network.refresh_accumulator(&pos, &mut acc);

        let bucket_index = bucketer.bucket(&pos);
        #[cfg(any(
            feature = "layerstacks-dense-concat-2304x16x64",
            feature = "layerstacks-dense-concat-1536x16x64",
            feature = "layerstacks-dense-concat-4096x16x64",
            feature = "layerstacks-dense-concat-6144x16x64",
            feature = "layerstacks-dense-concat-8192x16x64",
            feature = "layerstacks-dense-concat-12288x16x64"
        ))]
        let (value, raw) = network.evaluate_with_bucket_and_raw(&pos, &acc, bucket_index);
        #[cfg(not(any(
            feature = "layerstacks-dense-concat-2304x16x64",
            feature = "layerstacks-dense-concat-1536x16x64",
            feature = "layerstacks-dense-concat-4096x16x64",
            feature = "layerstacks-dense-concat-6144x16x64",
            feature = "layerstacks-dense-concat-8192x16x64",
            feature = "layerstacks-dense-concat-12288x16x64"
        )))]
        let (value, raw) = {
            let value = network.evaluate_with_bucket(&pos, &acc, bucket_index);
            let us = pos.side_to_move() as usize;
            let mut transformed = [0u8; L1];
            sqr_clipped_relu_transform(acc.get(us), acc.get(us ^ 1), &mut transformed);
            (value, network.layer_stacks.evaluate_raw(bucket_index, &transformed))
        };

        if cli.dump_debug_first && !dumped_debug {
            dump_debug_first(network, &pos, &acc, &sfen, bucket_index, raw, value.raw());
            dumped_debug = true;
        }

        println!("{sfen}\t{bucket_index}\t{raw}\t{}\t{}", value.raw(), value.to_cp());
    }

    Ok(())
}

pub fn run() -> Result<()> {
    let cli = Cli::parse();

    eprintln!("Loading NNUE: {:?}", cli.nnue);
    // 中間層を dump するため静的 network の内部にアクセスする。
    let ls_net = NNUENetwork::load_static_layer_stacks(&cli.nnue)
        .with_context(|| format!("静的 LayerStacks NNUE を読み込めません: {:?}", cli.nnue))?;
    if ls_net.bucket_spec().is_some() {
        if matches!(cli.bucket_mode, Some(BucketMode::ProgressKpabsQ16)) {
            anyhow::bail!("NNUE ls_bucket routing conflicts with --bucket-mode progresskpabsq16");
        }
        if matches!(cli.bucket_mode, Some(BucketMode::KingRank9)) {
            anyhow::bail!("NNUE ls_bucket routing conflicts with --bucket-mode kingrank9");
        }
        if cli.progress_buckets.is_some() {
            anyhow::bail!("NNUE ls_bucket routing conflicts with --progress-buckets");
        }
        if cli.progress_coeff.is_some() {
            anyhow::bail!("NNUE ls_bucket routing conflicts with --progress-coeff");
        }
    } else {
        let mode = cli.bucket_mode.unwrap_or(BucketMode::ProgressKpabs).mode();
        if mode != LayerStackBucketMode::KingRank9 && cli.progress_buckets.is_none() {
            anyhow::bail!("--progress-buckets is required for progress routing without ls_bucket");
        }
        let plan = NativeRouting::prepare(
            Some(ls_net.num_buckets()),
            None,
            Some(mode),
            cli.progress_buckets,
            cli.progress_coeff.is_some(),
        )
        .context("native routing: --progress-buckets / --progress-coeff")?
        .expect("LayerStacks routing");
        plan.apply(|| {
            cli.progress_coeff
                .as_ref()
                .map(|path| ProgressCoefficients::load(path.as_ref()))
                .transpose()
        })?;
    }

    ls_dispatch_ft_size!(
        &ls_net,
        |concrete_net| run_eval_for_network(&cli, concrete_net),
        _ => anyhow::bail!("有効な LayerStacks (FT × L1) バリアントがありません"),
    )
}
