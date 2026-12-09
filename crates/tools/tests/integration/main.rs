//! 結合テストを 1 つのテストバイナリにまとめる。`tests/*.rs` はファイルごとに別バイナリになり、
//! バイナリごとに依存 crate 込みのリンクが走るため。結合テストはこのディレクトリにモジュールとして追加する。
//! ただし global allocator・global recorder・評価関数の設定などプロセス全体の状態を書き換えるテストは、
//! `cargo test` で他のテストと同じプロセスに同居しないよう `tests/*.rs` に別バイナリとして置く。

mod analyze_selfplay_validity;
mod book_backprop_check;
mod book_tree_parallel;
mod book_tree_serve;
mod game_history_integration;
mod gensfen_resume_integration;
mod gensfen_sidecar_integration;
mod gensfen_teacher_labels_integration;
mod hcpe3_duplicate_stats_integration;
mod hcpe3_relabel_integration;
mod hcpe3_to_psv_integration;
mod net_spsa_finalize;
mod nnue_fixture;
mod nnue_mcts_mate;
mod pack_to_psv_integration;
mod psv_scatter_by_mask_integration;
mod psv_to_hcpe3_integration;
mod relabel_psv_integration;
mod rescore_output_safety;
mod shuffle_psv_determinism;
mod sprt_negative_nelo_args;
mod spsa_async_integration;
mod spsa_fischer_integration;
mod spsa_game_records_integration;
mod spsa_params_format;
mod spsa_plot_output;
mod spsa_remote_integration;
mod spsa_run_dir_integration;
mod spsa_schedule_validation;
// 診断 bin は required-features で外れても `CARGO_BIN_EXE_*` は定義されるため、実行時に
// bin が無くて落ちる。合成 net も HalfKaHmMerged × 1536x16x32 固定なので、その構成に限る。
#[cfg(all(
    feature = "layerstack-arch",
    feature = "layerstacks-1536x15x32",
    feature = "ft-halfka_hm_merged"
))]
mod static_layer_stacks_load;
mod teacher_output_alias_safety;
mod teacher_resource_output_safety;
mod tournament_adjudication_integration;
mod tournament_error_retry_integration;
mod tournament_output_identity;
mod tournament_ponder;
mod tournament_shutdown_integration;

mod csa_terminal_outcomes;

#[cfg(all(
    feature = "layerstack-arch",
    feature = "layerstacks-1536x15x64",
    feature = "ft-halfka_hm_merged"
))]
mod eval_sfens_spec;

mod preprocess_output_safety;

mod data_output_safety;

mod compare_nodes_failures;

mod params_boundaries;

mod book_fingerprint_compat;

mod prep_hcpe_memory;
