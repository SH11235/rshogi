use std::io::Cursor;

use super::constants::NNUE_VERSION_LAYERSTACK_NUM_BUCKETS;
#[cfg(all(ls_dense_concat, feature = "ft-halfka_merged"))]
const BASE: (&str, usize) = ("HalfKaMerged", super::constants::HALFKA_MERGED_DIMENSIONS);
#[cfg(not(all(ls_dense_concat, feature = "ft-halfka_merged")))]
const BASE: (&str, usize) = ("HalfKaHmMerged", super::constants::HALFKA_HM_DIMENSIONS);
const BASE_NAME: &str = BASE.0;
const BASE_DIMS: usize = BASE.1;
#[cfg(ls_dense_concat)]
use super::dense_concat::DENSE_CONCAT_FT;
#[cfg(feature = "layerstack-arch")]
use super::{LayerStacksNetwork, NNUENetwork};

pub(super) fn dense_concat_arch(ft: usize, l1: usize, l2: usize) -> String {
    let ft2 = 2 * ft;
    let l2_in = 2 * l1;
    let c = l2_in + 2 * l2;
    format!(
        "Features={BASE_NAME}(Friend)[{BASE_DIMS}->{ft}x2],Head=DenseConcat,Network=AffineTransform[1<-{c}](DenseConcat[{c}](AffineTransform[{l2}<-{l2_in}](SqrClippedReLU[{l2_in}](AffineTransform[{l1}<-{ft2}](InputSlice[{ft2}(0:{ft2})]))))),fv_scale=28"
    )
}

#[cfg(ls_dense_concat)]
/// tatara と同じく、Threat 付きの net は Features= の入力次元に Threat の次元を足す。
pub(super) fn dense_concat_threat_arch(ft: usize, l1: usize, l2: usize, threat: usize) -> String {
    dense_concat_arch(ft, l1, l2)
        .replace(&format!("[{BASE_DIMS}->"), &format!("[{}->", BASE_DIMS + threat))
        .replace(",Head=", &format!(",Threat={threat},Head="))
}

fn header(arch: &str) -> Vec<u8> {
    let mut bytes = NNUE_VERSION_LAYERSTACK_NUM_BUCKETS.to_le_bytes().to_vec();
    bytes.extend_from_slice(&0x4443_4e43_u32.to_le_bytes());
    bytes.extend_from_slice(&(arch.len() as u32).to_le_bytes());
    bytes.extend_from_slice(arch.as_bytes());
    bytes
}

#[cfg(feature = "layerstack-arch")]
fn static_read_error(arch: &str, ft: usize) -> String {
    LayerStacksNetwork::read_with_options(&mut Cursor::new(header(arch)), ft, 16, 64, None)
        .err()
        .expect("header should fail before the FT payload")
        .to_string()
}

#[test]
fn dense_concat_rejects_unknown_head_and_layout_tools_reject_dense_concat() {
    for ft in [1536, 2304] {
        assert_dense_concat_head_handling(ft);
    }
}

fn assert_dense_concat_head_handling(ft: usize) {
    let arch = dense_concat_arch(ft, 16, 64);
    for head in ["Unknown", "SplitSkip"] {
        let unknown = arch.replace("Head=DenseConcat", &format!("Head={head}"));
        let expected = format!("Unknown LayerStacks Head={head}");
        #[cfg(feature = "layerstack-arch")]
        assert!(static_read_error(&unknown, ft).contains(&expected));
        assert!(
            super::detect_format(&header(&unknown), 0)
                .unwrap_err()
                .to_string()
                .contains(&expected)
        );
    }

    let bytes = header(&arch);
    let info = super::detect_format(&bytes, bytes.len() as u64).unwrap();
    assert_eq!(info.architecture, "LayerStacks-DenseConcat");
    assert_eq!(info.arch_string, arch);
    let error = super::net_bin_layout::LayerStacksBinLayout::from_bytes(&bytes).unwrap_err();
    assert!(error.to_string().contains("does not support Head=DenseConcat"));

    #[cfg(feature = "nnue-runtime-dimensions")]
    {
        let error = super::dynamic_layer_stacks::DynamicLayerStacksNetwork::read_with_source(
            &mut Cursor::new(&bytes),
            None,
            #[cfg(feature = "prepacked-nnue")]
            None,
        )
        .err()
        .unwrap();
        assert!(error.to_string().contains("Dynamic LayerStacks reader"));
    }
}

#[test]
fn dense_concat_requires_layerstack_arch_to_load() {
    for ft in [1536, 2304] {
        let arch = dense_concat_arch(ft, 16, 64);
        let err = super::network::validate_read_head(&arch, false).unwrap_err();
        assert_eq!(err.kind(), std::io::ErrorKind::Unsupported);
        assert!(err.to_string().contains("requires a static DenseConcat edition"));

        #[cfg(not(feature = "layerstack-arch"))]
        {
            let err = super::NNUENetwork::read(&mut Cursor::new(header(&arch))).err().unwrap();
            assert_eq!(err.kind(), std::io::ErrorKind::Unsupported);
            assert!(err.to_string().contains("requires a static DenseConcat edition"));
        }
    }
}

#[cfg(all(feature = "layerstack-arch", not(ls_dense_concat)))]
#[test]
fn dense_concat_is_rejected_by_split_skip_build() {
    for ft in [1536, 2304] {
        let arch = dense_concat_arch(ft, 16, 64);
        assert!(static_read_error(&arch, ft).contains("SplitSkip LayerStacks build"));
        let mut bytes = header(&arch);
        bytes.extend_from_slice(&9u32.to_le_bytes());
        let error = NNUENetwork::read(&mut Cursor::new(bytes)).err().unwrap();
        assert!(error.to_string().contains("does not support Head=DenseConcat"));
    }
}

#[cfg(ls_dense_concat)]
#[test]
fn dense_concat_build_rejects_split_skip_and_mismatched_dimensions() {
    let ft = DENSE_CONCAT_FT;
    let split_skip_arch =
        format!("Features={BASE_NAME}(Friend)[{BASE_DIMS}->{ft}x2],LayerStacks,l2=16,l3=64");
    assert!(static_read_error(&split_skip_arch, ft).contains("model head is SplitSkip"));
    let error = NNUENetwork::read(&mut Cursor::new(header(&split_skip_arch))).err().unwrap();
    assert!(error.to_string().contains("model head is SplitSkip"));

    let other_ft = if ft == 1536 { 2304 } else { 1536 };
    for (model_ft, l1, l2) in [(other_ft, 16, 64), (ft, 32, 64), (ft, 16, 32)] {
        let arch = dense_concat_arch(model_ft, l1, l2);
        let expected = "DenseConcat dimensions (FT, L1, L2) mismatch";
        assert!(static_read_error(&arch, ft).contains(expected));
        let error = NNUENetwork::read(&mut Cursor::new(header(&arch))).err().unwrap();
        assert!(error.to_string().contains(expected));
    }
    let wrong_concat =
        dense_concat_arch(ft, 16, 64).replace("DenseConcat[160]", "DenseConcat[128]");
    assert!(
        static_read_error(&wrong_concat, ft).contains("Invalid DenseConcat network architecture")
    );
}

#[cfg(ls_dense_concat)]
#[test]
fn dense_concat_rejects_noncanonical_arch_tokens() {
    let arch = dense_concat_arch(DENSE_CONCAT_FT, 16, 64);
    for malformed in [
        arch.replace(",Head=", ",Network=Duplicate,Head="),
        arch.replace(",Head=", ",PSQT=9,PSQT=9,Head="),
        arch.replace(",Head=", ",Unknown=1,Head="),
        arch.replace(",Head=", ",ThreatProfile=1,Head="),
        arch.replace("(Friend)", "(Enemy)"),
        arch.replace(&BASE_DIMS.to_string(), "1"),
        arch.replace(",fv_scale=28", ",fv_scale=28,fv_scale=28"),
        format!("{arch},ThreatWidth=768"),
        format!("{arch},"),
    ] {
        let err = static_read_error(&malformed, DENSE_CONCAT_FT);
        assert!(err.contains("Invalid DenseConcat network architecture"), "{malformed}: {err}");
    }
}

#[cfg(ls_dense_concat)]
#[test]
fn dense_concat_threat_arch_counts_threat_dimensions_in_features() {
    use super::network_layer_stacks::validate_dense_concat_dimensions;

    let threat = 216_720;
    for (ft, partial) in [
        (1024, Some(512)),
        (1536, Some(512)),
        (2304, Some(768)),
        (4096, None),
        (6144, Some(3072)),
        (8192, Some(2816)),
        (12288, None),
    ] {
        let shape = (ft, 16, 64);
        let without_threat = dense_concat_arch(ft, 16, 64);
        validate_dense_concat_dimensions(&without_threat, shape).unwrap();

        let full = dense_concat_threat_arch(ft, 16, 64, threat);
        validate_dense_concat_dimensions(&full, shape).unwrap();
        let mut with_threat = full;
        if let Some(width) = partial {
            use std::fmt::Write;
            write!(with_threat, ",ThreatWidth={width}").unwrap();
        }
        with_threat.push_str(",ls_bucket=ownking:2/3/7+oppking:2/3/7");
        validate_dense_concat_dimensions(&with_threat, shape).unwrap();

        let piece_dims_only =
            with_threat.replace(&format!("[{}->", BASE_DIMS + threat), &format!("[{BASE_DIMS}->"));
        let err = validate_dense_concat_dimensions(&piece_dims_only, shape).unwrap_err();
        assert!(err.to_string().contains("Invalid DenseConcat network architecture"), "{err}");
    }
}

#[cfg(ls_dense_concat)]
mod scalar_reference {
    #[cfg(ls_dense_concat_large)]
    use rand::{Rng, SeedableRng};
    #[cfg(ls_dense_concat_large)]
    use rand_xoshiro::Xoshiro256PlusPlus;

    #[cfg(ls_dense_concat_large)]
    use super::super::dense_concat::DenseConcatBucket;

    pub(super) struct Affine {
        input_width: usize,
        biases: Vec<i32>,
        weights: Vec<i8>,
    }

    impl Affine {
        pub(super) fn random(
            rng: &mut impl rand::Rng,
            input_width: usize,
            output_width: usize,
        ) -> Self {
            Self {
                input_width,
                biases: (0..output_width).map(|_| rng.random_range(-8000..8000)).collect(),
                weights: (0..input_width * output_width)
                    .map(|_| rng.random_range(-32..32))
                    .collect(),
            }
        }

        pub(super) fn write(&self, bytes: &mut Vec<u8>) {
            bytes.extend(self.biases.iter().flat_map(|bias| bias.to_le_bytes()));
            for weights in self.weights.chunks_exact(self.input_width) {
                bytes.extend(weights.iter().map(|&w| w as u8));
                bytes.resize(
                    bytes.len() + self.input_width.next_multiple_of(32) - self.input_width,
                    0,
                );
            }
        }

        fn eval(&self, input: &[u8]) -> Vec<i32> {
            assert_eq!(input.len(), self.input_width);
            self.biases
                .iter()
                .zip(self.weights.chunks_exact(self.input_width))
                .map(|(&bias, row)| {
                    bias + row
                        .iter()
                        .zip(input)
                        .map(|(&w, &x)| i32::from(w) * i32::from(x))
                        .sum::<i32>()
                })
                .collect()
        }
    }

    fn activations(xs: &[i32]) -> impl Iterator<Item = u8> + '_ {
        xs.iter()
            .map(|&x| (i64::from(x).pow(2) / 524_288).min(127) as u8)
            .chain(xs.iter().map(|&x| (x / 64).clamp(0, 127) as u8))
    }

    pub(super) fn eval(layers: &[Affine; 3], input: &[u8]) -> (i32, Vec<u8>) {
        let [fc0, fc1, fc2] = layers;
        let o0 = fc0.eval(input);
        let mut concat: Vec<_> = activations(&o0).collect();
        let o1 = fc1.eval(&concat);
        concat.extend(activations(&o1));
        (fc2.eval(&concat)[0] + o0[14] - o0[15], concat)
    }

    #[cfg(ls_dense_concat_large)]
    fn check_bucket<const FT: usize>() {
        let mut rng = Xoshiro256PlusPlus::seed_from_u64(0x4443_4e43);
        let mut bytes = Vec::new();
        let layers = [(FT, 16), (32, 64), (160, 1)].map(|(i, o)| Affine::random(&mut rng, i, o));
        for layer in &layers {
            layer.write(&mut bytes);
        }
        let bucket = DenseConcatBucket::<FT, 16, 64>::read(&mut bytes.as_slice()).unwrap();

        for _ in 0..4 {
            let us: [i16; FT] = std::array::from_fn(|_| rng.random_range(-32..160));
            let them: [i16; FT] = std::array::from_fn(|_| rng.random_range(-32..160));
            let input: Vec<_> = [&us, &them]
                .into_iter()
                .flat_map(|acc| {
                    let (left, right) = acc.split_at(FT / 2);
                    left.iter()
                        .zip(right)
                        .map(|(&a, &b)| (a.clamp(0, 127) * b.clamp(0, 127) / 128) as u8)
                })
                .collect();
            let (expected, _) = eval(&layers, &input);
            let transformed = super::super::layer_stacks::sqr_clipped_relu_new(&us, &them);
            assert_eq!(transformed.0.as_slice(), input, "FT={FT}");
            assert_eq!(bucket.propagate(&transformed.0), expected, "FT={FT}");
            #[cfg(all(
                target_arch = "x86_64",
                target_feature = "avx512f",
                target_feature = "avx512bw",
                any(target_feature = "avx512vnni", ls_avx512bw_fused_1536)
            ))]
            assert_eq!(bucket.propagate_accumulators::<127, 7>(&us, &them), expected, "FT={FT}");
        }
    }

    #[cfg(ls_dense_concat_large)]
    #[test]
    fn dense_concat_large_buckets_match_scalar_reference() {
        check_bucket::<4096>();
        check_bucket::<6144>();
        check_bucket::<8192>();
        check_bucket::<12288>();
    }
}

#[cfg(ls_dense_concat_large)]
#[test]
fn dense_concat_large_static_loader_accepts_the_configured_header() {
    let ft = DENSE_CONCAT_FT;
    #[cfg(feature = "nnue-threat")]
    let arch = {
        use std::fmt::Write;

        let mut arch =
            dense_concat_threat_arch(ft, 16, 64, super::threat_features::THREAT_DIMENSIONS);
        let width = super::threat_width::width(ft);
        if width != ft {
            write!(arch, ",ThreatWidth={width}").unwrap();
        }
        arch
    };
    #[cfg(not(feature = "nnue-threat"))]
    let arch = dense_concat_arch(ft, 16, 64);

    let mut bytes = header(&arch);
    bytes.extend_from_slice(&9u32.to_le_bytes());
    bytes.extend_from_slice(&0u32.to_le_bytes());
    let error = NNUENetwork::read(&mut Cursor::new(bytes)).err().unwrap();
    assert_eq!(error.kind(), std::io::ErrorKind::UnexpectedEof, "{error}");
}

#[cfg(all(ls_dense_concat, not(ls_dense_concat_large)))]
#[test]
fn dense_concat_file_forward_matches_scalar_and_refresh_matches_update() {
    check_dense_concat_file_forward_and_update(127, 128);
}

#[cfg(all(ls_dense_concat, not(ls_dense_concat_large)))]
#[test]
fn qa255_dense_concat_file_forward_matches_scalar_and_refresh_matches_update() {
    check_dense_concat_file_forward_and_update(255, 512);
}

#[cfg(all(ls_dense_concat, not(ls_dense_concat_large)))]
fn check_dense_concat_file_forward_and_update(qa: i32, divisor: i32) {
    use rand::{Rng, SeedableRng};
    use rand_xoshiro::Xoshiro256PlusPlus;

    use self::scalar_reference::{Affine, eval};
    use super::leb128::{LEB128_MAGIC, encode_signed_leb128};
    use super::{AccumulatorLayerStacks, LsNetByFt, LsSaturationCounts};
    use crate::position::{Position, SFEN_HIRATE};
    use crate::types::Move;

    const FT: usize = DENSE_CONCAT_FT;
    const BUCKETS: usize = 2;
    let mut rng = Xoshiro256PlusPlus::seed_from_u64(0x4443_4e43);
    let mut arch = format!("{},ls_bucket=ownking:5", dense_concat_arch(FT, 16, 64));
    if qa == 255 {
        arch.push_str(",qa=255");
    }
    let mut bytes = header(&arch);
    bytes.extend_from_slice(&(BUCKETS as u32).to_le_bytes());
    bytes.extend_from_slice(&0u32.to_le_bytes());
    let mut ft_biases = Vec::new();
    for _ in 0..FT {
        encode_signed_leb128(rng.random_range(60..qa as i64 + 13), &mut ft_biases);
    }
    // 1 バイトの LEB128 で表せる重み行を繰り返し、全 FT 分の乱数生成を避ける。
    let mut weight_pattern = Vec::new();
    for _ in 0..FT * 32 {
        encode_signed_leb128(rng.random_range(-4..5), &mut weight_pattern);
    }

    let mut bucket_bytes = Vec::new();
    let params: [[Affine; 3]; BUCKETS] = std::array::from_fn(|_| {
        let layers = [(FT, 16), (32, 64), (160, 1)].map(|(i, o)| Affine::random(&mut rng, i, o));
        bucket_bytes.extend_from_slice(&0x4443_4e43_u32.to_le_bytes());
        for layer in &layers {
            layer.write(&mut bucket_bytes);
        }
        layers
    });
    let weights_len = FT * BASE_DIMS;
    let ft_len = ft_biases.len() + weights_len;
    bytes.reserve_exact(LEB128_MAGIC.len() + 4 + ft_len + bucket_bytes.len());
    bytes.extend_from_slice(LEB128_MAGIC);
    bytes.extend_from_slice(&(ft_len as u32).to_le_bytes());
    bytes.extend_from_slice(&ft_biases);
    let weight_offset = bytes.len();
    bytes.resize(weight_offset + weights_len, 0);
    for chunk in bytes[weight_offset..].chunks_mut(weight_pattern.len()) {
        chunk.copy_from_slice(&weight_pattern[..chunk.len()]);
    }
    bytes.extend_from_slice(&bucket_bytes);

    assert!(NNUENetwork::from_bytes(&bytes[..bytes.len() - 1]).is_err());
    let network = NNUENetwork::from_bytes(&bytes).unwrap();
    assert_eq!(network.architecture_name(), format!("LayerStacks-DenseConcat {FT}-16-64"));
    let NNUENetwork::LayerStacks(network) = network else {
        panic!("expected static LayerStacks");
    };
    #[cfg(feature = "ft-halfka_merged")]
    let LayerStacksNetwork::HalfKaMerged(network) = network.as_ref();
    #[cfg(feature = "ft-halfka_hm_merged")]
    let LayerStacksNetwork::HalfKaHmMerged(network) = network.as_ref();
    #[cfg(feature = "layerstacks-dense-concat-768x16x64")]
    let LsNetByFt::LargeDenseConcat(net) = network;
    #[cfg(feature = "layerstacks-1536x15x64")]
    let LsNetByFt::L1536x16x64(net) = network;
    #[cfg(feature = "layerstacks-1024x15x64")]
    let LsNetByFt::L1024x16x64(net) = network;
    #[cfg(feature = "layerstacks-2304x15x64")]
    let LsNetByFt::L2304x16x64(net) = network;
    let mut pos = Position::new();
    pos.set_sfen(SFEN_HIRATE).unwrap();
    let mut acc = AccumulatorLayerStacks::new();
    net.refresh_accumulator(&pos, &mut acc);

    for move_text in [None, Some("7g7f"), Some("3c3d"), Some("5i6h")] {
        if let Some(move_text) = move_text {
            let mv = pos.to_move(Move::from_usi(move_text).unwrap()).unwrap();
            assert!(pos.is_legal(mv));
            let dirty = pos.do_move(mv, pos.gives_check(mv));
            let mut updated = AccumulatorLayerStacks::new();
            net.update_accumulator(&pos, &dirty, &mut updated, &acc);
            acc = updated;
        }
        let mut refreshed = AccumulatorLayerStacks::new();
        net.refresh_accumulator(&pos, &mut refreshed);
        assert_eq!(acc.get(0), refreshed.get(0));
        assert_eq!(acc.get(1), refreshed.get(1));

        let side = pos.side_to_move();
        let input: Vec<_> = [side, !side]
            .into_iter()
            .flat_map(|side| {
                let values = refreshed.get(side as usize);
                let (a, b) = values.split_at(FT / 2);
                a.iter().zip(b).map(|(&a, &b)| {
                    (i32::from(a).clamp(0, qa) * i32::from(b).clamp(0, qa) / divisor) as u8
                })
            })
            .collect();
        for (bucket, layers) in params.iter().enumerate() {
            let (expected, concat) = eval(layers, &input);
            let (score, raw) = net.evaluate_with_bucket_and_raw(&pos, &acc, bucket);
            assert_eq!(raw, expected, "{move_text:?}, bucket {bucket}");
            assert_eq!(score, crate::types::Value::new(expected / 28));
            if net.bucket_spec().unwrap().bucket(&pos) == bucket {
                assert_eq!(net.evaluate(&pos, &acc), score);
            }
            let mut counts = LsSaturationCounts::default();
            let expected_ft_saturation = [0, 1]
                .into_iter()
                .flat_map(|perspective| acc.get(perspective))
                .filter(|&&value| i32::from(value) >= qa)
                .count() as u64;
            assert_eq!(
                net.accumulate_saturation_counts(&acc, side, bucket, &mut counts),
                expected_ft_saturation,
            );
            assert_eq!(counts.l1_act_total, 32);
            assert_eq!(counts.l2_act_total, 128);
            assert_eq!(
                counts.l1_act_sat,
                concat[..32].iter().filter(|&&x| x == 127).count() as u64
            );
            assert_eq!(
                counts.l2_act_sat,
                concat[32..].iter().filter(|&&x| x == 127).count() as u64
            );
        }
    }
}
