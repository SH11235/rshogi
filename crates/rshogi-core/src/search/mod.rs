//! 探索モジュール
//!
//! Alpha-Beta探索と各種枝刈り。
//!
//! - Iterative Deepening
//! - Alpha-Beta with PVS
//! - Aspiration Windows
//! - 静止探索（Quiescence Search）
//! - 各種枝刈り（NMP, LMR, Futility, SEE, Razoring, Singular Extension）

mod stats;

mod alpha_beta;
mod analysis;
mod engine;
mod eval_helpers;
#[cfg(not(target_arch = "wasm32"))]
mod game_proof;
mod history;
mod limits;
mod movepicker;
mod numa;
#[cfg(any(not(target_arch = "wasm32"), feature = "wasm-threads"))]
mod progress;
mod pruning;
mod qsearch;
mod search_helpers;
mod shared_history;
mod skill;
mod spsa_params;
mod thread;
mod time_manager;
mod time_options;
#[cfg(feature = "search-tree-sample")]
mod tree_sample;
mod tt_history;
mod tt_sanity;
mod tune_params;
mod types;
#[cfg(feature = "search-updates")]
mod updates;

#[cfg(test)]
mod tests;

pub use alpha_beta::*;
pub use analysis::{
    AnalysisBudget, AnalysisEndReason, AnalysisError, AnalysisFinished, AnalysisRunHandle,
    AnalysisSession,
};
pub use engine::*;
pub use history::*;
pub use limits::*;
pub use movepicker::*;
pub use numa::NumaPolicy;
pub use shared_history::SharedHistories;
pub use skill::*;
pub use spsa_params::parse_spsa_params;
#[cfg(feature = "search-stats")]
pub use stats::SearchStats;
pub use thread::*;
pub use time_manager::*;
pub use time_options::*;
#[cfg(feature = "search-tree-sample")]
pub use tree_sample::{TreeSample, TreeSampleConfig, TreeSampleStats};
pub use tt_history::*;
pub use tune_params::*;
pub use types::*;
#[cfg(feature = "search-updates")]
pub use updates::*;
