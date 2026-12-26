//! 探索と差分評価の回帰テスト用の決定的な非ゼロ重み。

use super::core;
use core::nnue::*;

/// 合成 LayerStacks モデルの FT 名と入力次元。
pub const LAYER_STACKS_FT: (&str, usize) =
    if cfg!(all(feature = "ft-halfka_merged", not(feature = "ft-halfka_hm_merged"))) {
        ("HalfKaMerged", HALFKA_MERGED_DIMENSIONS)
    } else {
        ("HalfKaHmMerged", HALFKA_HM_DIMENSIONS)
    };

pub fn for_each_model(include_l2_64: bool, mut check: impl FnMut(&str, Vec<u8>)) {
    if cfg!(any(feature = "halfkx-arch", feature = "nnue-runtime-dimensions")) {
        for_each_halfkx_model(&mut check);
    }
    for (l1, l3, enabled) in [
        (1536, 32, cfg!(feature = "layerstacks-1536x15x32")),
        (1536, 64, cfg!(feature = "layerstacks-1536x15x64")),
        (1024, 64, cfg!(feature = "layerstacks-1024x15x64")),
        (2304, 64, cfg!(feature = "layerstacks-2304x15x64")),
        (3072, 64, cfg!(feature = "layerstacks-3072x15x64")),
    ] {
        if l3 == 64 && !include_l2_64 {
            continue;
        }
        // 寸法を実行時に決める build では L1 の大きさで経路が変わらないので、l3=64 は最小の L1 だけにする。
        if cfg!(feature = "nnue-runtime-dimensions") && l3 == 64 && l1 != 1024 {
            continue;
        }
        // 固定深さ探索の期待値は HalfKaHmMerged で採ったので、静的な HalfKaMerged は l3=64 だけで使う。
        if cfg!(feature = "nnue-runtime-dimensions")
            || (enabled
                && (cfg!(feature = "ft-halfka_hm_merged")
                    || (l3 == 64 && cfg!(feature = "ft-halfka_merged"))))
        {
            let (ft, dimensions) = LAYER_STACKS_FT;
            let model = core::nnue::net_delta::test_utils::build_synthetic_layer_stacks(
                ft, dimensions, l1, 16, l3, 4,
            );
            check("LayerStacks", model.bytes);
        }
    }
}

pub fn for_each_halfkx_model(mut check: impl FnMut(&str, Vec<u8>)) {
    for (name, dimensions) in [
        ("HalfKP", HALFKP_DIMENSIONS),
        ("HalfKaSplit", HALFKA_DIMENSIONS),
        ("HalfKaMerged", HALFKA_MERGED_DIMENSIONS),
        ("HalfKaHmSplit", HALFKA_HM_SPLIT_DIMENSIONS),
        ("HalfKaHmMerged", HALFKA_HM_DIMENSIONS),
    ] {
        check(name, halfkx(name, dimensions));
    }
}

fn halfkx(name: &str, dimensions: usize) -> Vec<u8> {
    let l1 = 256;
    let arch = format!("Features={name}[{dimensions}->{l1}x2],l2=32,l3=32");
    let mut bytes = Vec::with_capacity(dimensions * l1 * 2 + 40000);
    for value in [NNUE_VERSION, 0, arch.len() as u32] {
        bytes.extend_from_slice(&value.to_le_bytes());
    }
    bytes.extend_from_slice(arch.as_bytes());
    bytes.extend_from_slice(&0u32.to_le_bytes());
    for i in 0..l1 {
        bytes.extend_from_slice(&(32 + (i % 13) as i16).to_le_bytes());
    }
    for feature in 0..dimensions {
        for i in 0..l1 {
            let weight = ((feature * 17 + feature / 97 + i * 7) % 5) as i16 - 2;
            bytes.extend_from_slice(&weight.to_le_bytes());
        }
    }
    bytes.extend_from_slice(&0u32.to_le_bytes());
    for (input, output) in [(2 * l1, 32), (32, 32), (32, 1)] {
        for i in 0..output {
            bytes.extend_from_slice(&(64 + i as i32 * 3).to_le_bytes());
        }
        for out in 0..output {
            for inp in 0..input {
                bytes.push(if inp % 8 == out % 8 { 3 } else { 0 });
            }
        }
    }
    bytes
}
