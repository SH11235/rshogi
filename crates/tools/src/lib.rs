//! 将棋エンジン性能ベンチマークツール
//!
//! 指定した局面を探索し、処理時間・探索ノード数・NPS を測定します。
//!
//! ## 機能
//! - **内部APIモード**: Rust の Search API を直接呼び出してベンチマーク
//! - **USIモード**: 外部エンジンバイナリをUSIプロトコル経由で測定
//! - **複数スレッド対応**: スレッド数別のスケーリング測定
//! - **並列効率計算**: 理想的なスケーリングとの比較
//! - **Floodgate棋譜取得**: Floodgateサーバーから棋譜をダウンロード・変換
//!
//! ## 使用例
//!
//! ```rust,no_run
//! use tools::{BenchmarkConfig, EvalConfig, LimitType, runner};
//! use std::path::PathBuf;
//!
//! let config = BenchmarkConfig {
//!     threads: vec![1, 2, 4],
//!     tt_mb: 1024,
//!     limit_type: LimitType::Depth,
//!     limit: 10,
//!     sfens: None,
//!     iterations: 1,
//!     verbose: false,
//!     eval_config: EvalConfig::default(),
//!     reuse_search: false,
//!     warmup: 0,
//!     eval_hash_mb: 256,
//!     use_eval_hash: false,
//! };
//!
//! // 内部APIモード
//! let report = runner::internal::run_internal_benchmark(&config).unwrap();
//! report.print_summary();
//!
//! // USIモード
//! let engine_path = PathBuf::from("./engine");
//! let report = runner::usi::run_usi_benchmark(&config, &engine_path).unwrap();
//! report.print_summary();
//! ```

// rshogi-core の `ls_dispatch_ft_size!` は macro なので、その `cfg(feature = ...)` は呼び出し側の
// tools の feature で評価される。tools の slot が無いと診断ツールの dispatch が空になる。
#[cfg(all(
    feature = "layerstack-arch",
    not(any(
        feature = "layerstacks-1536x15x32",
        feature = "layerstacks-1536x31x32",
        feature = "layerstacks-768x15x32",
        feature = "layerstacks-768x7x32",
        feature = "layerstacks-512x15x32",
        feature = "layerstacks-1024x15x32",
        feature = "layerstacks-3072x15x32",
        feature = "layerstacks-1024x15x64",
        feature = "layerstacks-2304x15x64",
        feature = "layerstacks-3072x15x64",
        feature = "layerstacks-1536x15x64",
        feature = "layerstacks-dense-concat-768x16x64",
        feature = "layerstacks-dense-concat-4096x16x64",
        feature = "layerstacks-dense-concat-6144x16x64",
        feature = "layerstacks-dense-concat-8192x16x64",
        feature = "layerstacks-dense-concat-12288x16x64"
    ))
))]
compile_error!(
    "tools の layerstack-arch には tools の layerstacks-* feature を 1 個以上指定してください。"
);
#[cfg(all(
    feature = "layerstack-arch",
    not(any(
        feature = "ft-halfkp",
        feature = "ft-halfka_split",
        feature = "ft-halfka_merged",
        feature = "ft-halfka_hm_split",
        feature = "ft-halfka_hm_merged"
    ))
))]
compile_error!("tools の layerstack-arch には tools の ft-* feature を 1 個以上指定してください。");

pub mod aobazero_features;
// 静的 LayerStacks NNUE (`NNUENetwork::load_static_layer_stacks`) を直接読む診断ツール。
#[cfg(feature = "layerstack-arch")]
pub mod bench_nnue_eval_tool;
pub mod book_backprop;
pub mod book_db;
pub mod book_fingerprint;
#[cfg(test)]
mod book_merge_tests;
mod book_retrograde;
pub mod book_tree;
pub mod common;
pub mod config;
pub mod dlshogi_features;
// ek_testset は CSA replay (`replay` モジュール) に依存するため csa-replay に gate する。
#[cfg(feature = "csa-replay")]
pub mod ek_testset;
#[cfg(feature = "layerstack-arch")]
pub mod eval_sfens_tool;
pub mod game_record_psv;
pub mod hcpe;
pub mod hcpe3;
pub mod job_cli;
pub mod kif;
pub mod kifu_publish;
pub mod king_zone;
pub mod mask_io;
pub mod nnue_routing;
#[cfg(feature = "layerstack-arch")]
pub mod nnue_saturation_tool;
// nyugyoku_metrics は CSA replay (`replay` モジュール) に依存するため csa-replay に gate する。
#[cfg(feature = "csa-replay")]
pub mod nyugyoku_metrics;
#[cfg(any(feature = "aobazero-onnx", feature = "dlshogi-onnx"))]
pub mod onnx_env;
#[cfg(feature = "dlshogi-onnx")]
pub mod onnx_value;
pub mod ort_teardown;
pub mod output_path;
pub mod packed_sfen;
pub mod policy_rollout;
pub mod position_rules;
pub mod positions;
pub mod progress;
#[cfg(feature = "dlshogi-onnx")]
pub mod psv_policy;
pub mod psv_score;
pub mod qsearch_pv;
#[cfg(feature = "csa-replay")]
pub mod replay;
pub mod report;
pub mod runner;
pub mod selfplay;
pub mod sprt;
pub mod spsa_param_mapping;
pub mod system;
pub mod teacher_labeler;
mod utils;
#[cfg(feature = "layerstack-arch")]
pub mod verify_nnue_accumulator_tool;

// 公開API
pub use config::{BenchmarkConfig, EvalConfig, LimitType};
pub use positions::{DEFAULT_POSITIONS, load_positions};
pub use report::{Aggregate, BenchResult, BenchmarkReport, EvalInfo, ThreadResult};
pub use system::{SystemInfo, collect_system_info};

/// tournament JSONL の先後交換ペアの選別。
pub mod tournament_pairs;
