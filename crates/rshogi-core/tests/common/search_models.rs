//! 固定深さ探索の回帰テスト用の決定的な非ゼロ重み。

use rshogi_core::nnue::HALFKA_HM_DIMENSIONS;
use rshogi_core::nnue::net_delta::test_utils::build_synthetic_layer_stacks;

/// ビルドが読める場合だけ、HalfKaHmMerged の LayerStacks 1536x15x32 モデルを返す。
pub fn layer_stacks_model() -> Option<Vec<u8>> {
    (cfg!(feature = "nnue-runtime-dimensions")
        || cfg!(all(feature = "layerstacks-1536x15x32", feature = "ft-halfka_hm_merged")))
    .then(|| {
        build_synthetic_layer_stacks("HalfKaHmMerged", HALFKA_HM_DIMENSIONS, 1536, 16, 32, 4).bytes
    })
}
