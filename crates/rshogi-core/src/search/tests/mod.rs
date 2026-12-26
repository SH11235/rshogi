//! 探索モジュールのテスト

mod alpha_beta;
mod history_update;
mod in_tree_declaration;
#[cfg(feature = "use-lazy-evaluate")]
mod lazy_evaluate;
mod multi_pv;
mod node_limit;
mod nodes_time;
#[cfg(feature = "search-updates")]
mod search_updates;
#[cfg(not(target_arch = "wasm32"))]
mod soft_stop_vote;
mod time_management;
#[cfg(feature = "search-tree-sample")]
mod tree_sample;

mod mate1_tt;
mod probcut_abort;

#[cfg(all(feature = "search-pass-rules", not(target_arch = "wasm32")))]
mod pass_bonus;
mod pv_legality;
mod terminal_result;
