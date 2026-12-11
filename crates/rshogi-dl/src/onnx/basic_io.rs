use ort::value::{Shape, TensorElementType};

use crate::features::{
    FEATURES1_SIZE, FEATURES2_SIZE, INPUT1_CHANNELS, INPUT2_CHANNELS, SQUARE_NUM,
};
use crate::input::{BasicKey, KEY_WORDS};

use super::zeroed_rows;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum BasicInputType {
    Float,
    Byte,
    /// 二値の plane を 1 要素 1 bit に詰めた u8。ONNX の前段で f32 の plane に戻す。
    Packed,
}

/// 盤上の plane を平面の並びのまま LSB から詰めたバイト数。
pub(super) const PACKED1_BYTES: usize = FEATURES1_SIZE.div_ceil(8);
/// 持駒・王手の plane を 1 plane 1 bit で詰めたバイト数。
pub(super) const PACKED2_BYTES: usize = INPUT2_CHANNELS.div_ceil(8);

impl BasicInputType {
    pub(super) fn element_type(self) -> TensorElementType {
        match self {
            Self::Float => TensorElementType::Float32,
            Self::Byte | Self::Packed => TensorElementType::Uint8,
        }
    }

    pub(super) fn label(self) -> &'static str {
        match self {
            Self::Float => "f32",
            Self::Byte => "u8",
            Self::Packed => "bit-packed u8",
        }
    }

    pub(super) fn names(self) -> [&'static str; 2] {
        match self {
            Self::Float => ["input1", "input2"],
            Self::Byte => ["input1_u8", "input2_u8"],
            Self::Packed => ["input1_packed", "input2_packed"],
        }
    }

    /// batch 軸を除いた各入力の形。
    pub(super) fn row_shapes(self) -> [&'static [i64]; 2] {
        const C1: i64 = INPUT1_CHANNELS as i64;
        const C2: i64 = INPUT2_CHANNELS as i64;
        match self {
            Self::Float => [&[C1, 9, 9], &[C2, 9, 9]],
            Self::Byte => [&[C1, 9, 9], &[C2, 1, 1]],
            Self::Packed => [&[PACKED1_BYTES as i64], &[PACKED2_BYTES as i64]],
        }
    }

    /// TensorRT EP の profile の形の指定 (`name:NxCxHxW,...`)。
    pub(super) fn tensorrt_profile_shapes(self, rows: usize) -> String {
        let inputs = self.names().into_iter().zip(self.row_shapes()).map(|(name, tail)| {
            let dims = tail.iter().map(|dim| format!("x{dim}")).collect::<String>();
            format!("{name}:{rows}{dims}")
        });
        inputs.collect::<Vec<_>>().join(",")
    }

    pub(super) fn shapes(self, rows: usize) -> [Shape; 2] {
        // Shape は 4 次元までヒープを使わずに持つので、推論ごとに作っても確保は起きない。
        self.row_shapes()
            .map(|tail| Shape::new(std::iter::once(rows as i64).chain(tail.iter().copied())))
    }
}

pub(super) struct BasicPlanes<'a> {
    pub(super) first: &'a [f32],
    pub(super) second: &'a [f32],
    pub(super) keys: Option<&'a [BasicKey]>,
}

impl BasicPlanes<'_> {
    pub(super) fn write_bytes(&self, out1: &mut [u8], out2: &mut [u8]) {
        if let Some(keys) = self.keys {
            for ((key, first), second) in keys
                .iter()
                .zip(out1.as_chunks_mut::<FEATURES1_SIZE>().0)
                .zip(out2.as_chunks_mut::<INPUT2_CHANNELS>().0)
            {
                expand_key(key, first, second);
            }
            return;
        }
        for (out, &x) in out1.iter_mut().zip(self.first) {
            *out = u8::from(x != 0.0);
        }
        for (out, row) in out2.iter_mut().zip(self.second.as_chunks::<SQUARE_NUM>().0) {
            *out = u8::from(row[0] != 0.0);
        }
    }

    pub(super) fn write_packed(&self, out1: &mut [u8], out2: &mut [u8]) {
        let rows1 = out1.as_chunks_mut::<PACKED1_BYTES>().0;
        let rows2 = out2.as_chunks_mut::<PACKED2_BYTES>().0;
        if let Some(keys) = self.keys {
            for ((key, first), second) in keys.iter().zip(rows1).zip(rows2) {
                pack_key(key, first, second);
            }
            return;
        }
        let firsts = self.first.as_chunks::<FEATURES1_SIZE>().0;
        let seconds = self.second.as_chunks::<FEATURES2_SIZE>().0;
        for (((first, second), out1), out2) in firsts.iter().zip(seconds).zip(rows1).zip(rows2) {
            out1.fill(0);
            for (index, &x) in first.iter().enumerate() {
                out1[index / 8] |= u8::from(x != 0.0) << (index % 8);
            }
            out2.fill(0);
            for (plane, row) in second.as_chunks::<SQUARE_NUM>().0.iter().enumerate() {
                out2[plane / 8] |= u8::from(row[0] != 0.0) << (plane % 8);
            }
        }
    }
}

fn pack_key(key: &BasicKey, first: &mut [u8; PACKED1_BYTES], second: &mut [u8; PACKED2_BYTES]) {
    const { assert!(KEY_WORDS * 8 >= PACKED1_BYTES) };
    // key は盤上の plane を同じビット順で先頭に持つので、バイト列をそのまま写せる。
    for (out, byte) in first.iter_mut().zip(key.iter().flat_map(|word| word.to_le_bytes())) {
        *out = byte;
    }
    // 末尾のバイトに入っている持駒 plane のビットを落とす。
    first[PACKED1_BYTES - 1] &= u8::MAX >> (PACKED1_BYTES * 8 - FEATURES1_SIZE);
    second.fill(0);
    for plane in 0..INPUT2_CHANNELS {
        let index = FEATURES1_SIZE + plane * SQUARE_NUM;
        second[plane / 8] |= (((key[index / 64] >> (index % 64)) & 1) as u8) << (plane % 8);
    }
}

const EXPANDED_BITS: [[u8; 8]; 256] = {
    let mut table = [[0; 8]; 256];
    let mut byte = 0;
    while byte < table.len() {
        let mut bit = 0;
        while bit < 8 {
            table[byte][bit] = ((byte >> bit) & 1) as u8;
            bit += 1;
        }
        byte += 1;
    }
    table
};

fn expand_key(
    key: &BasicKey,
    first: &mut [u8; FEATURES1_SIZE],
    second: &mut [u8; INPUT2_CHANNELS],
) {
    const { assert!(KEY_WORDS * 64 >= FEATURES1_SIZE + INPUT2_CHANNELS * SQUARE_NUM) };
    let (words, tail) = first.as_chunks_mut::<8>();
    let bytes = key.iter().flat_map(|word| word.to_le_bytes());
    for (word, byte) in words.iter_mut().zip(bytes) {
        *word = EXPANDED_BITS[usize::from(byte)];
    }
    let last = key[FEATURES1_SIZE / 64].to_le_bytes()[(FEATURES1_SIZE / 8) % 8];
    tail.copy_from_slice(&EXPANDED_BITS[usize::from(last)][..tail.len()]);
    // 持駒・王手は各 plane の先頭ビットだけで復元できる。
    for (plane, out) in second.iter_mut().enumerate() {
        let index = FEATURES1_SIZE + plane * SQUARE_NUM;
        *out = ((key[index / 64] >> (index % 64)) & 1) as u8;
    }
}

pub(super) enum BasicIo {
    LegacyFloat,
    LegacyByte([Vec<u8>; 2]),
    Packed([Vec<u8>; 2]),
}

impl BasicIo {
    pub(super) fn new(rows: usize, kind: BasicInputType) -> anyhow::Result<Self> {
        Ok(match kind {
            BasicInputType::Float => Self::LegacyFloat,
            BasicInputType::Byte => Self::LegacyByte([
                zeroed_rows(rows, FEATURES1_SIZE)?,
                zeroed_rows(rows, INPUT2_CHANNELS)?,
            ]),
            BasicInputType::Packed => Self::Packed([
                zeroed_rows(rows, PACKED1_BYTES)?,
                zeroed_rows(rows, PACKED2_BYTES)?,
            ]),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn basic_graph_input_shapes_match_the_model_signature() {
        let dims = |kind: BasicInputType| kind.shapes(8).map(|shape| shape.to_vec());

        let float = BasicInputType::Float;
        assert_eq!(float.names(), ["input1", "input2"]);
        assert_eq!(float.element_type(), TensorElementType::Float32);
        assert_eq!(dims(float), [vec![8, 62, 9, 9], vec![8, 57, 9, 9]]);

        let byte = BasicInputType::Byte;
        assert_eq!(byte.names(), ["input1_u8", "input2_u8"]);
        assert_eq!(byte.element_type(), TensorElementType::Uint8);
        assert_eq!(dims(byte), [vec![8, 62, 9, 9], vec![8, 57, 1, 1]]);

        let packed = BasicInputType::Packed;
        assert_eq!(packed.names(), ["input1_packed", "input2_packed"]);
        assert_eq!(packed.element_type(), TensorElementType::Uint8);
        assert_eq!(dims(packed), [vec![8, 628], vec![8, 8]]);
    }

    #[test]
    fn tensorrt_profile_shapes_follow_the_input_signature() {
        assert_eq!(
            BasicInputType::Float.tensorrt_profile_shapes(16),
            "input1:16x62x9x9,input2:16x57x9x9"
        );
        assert_eq!(
            BasicInputType::Byte.tensorrt_profile_shapes(16),
            "input1_u8:16x62x9x9,input2_u8:16x57x1x1"
        );
        assert_eq!(
            BasicInputType::Packed.tensorrt_profile_shapes(16),
            "input1_packed:16x628,input2_packed:16x8"
        );
    }

    #[test]
    fn packed_rows_match_from_keys_and_from_planes() {
        use crate::InputFormat;
        use crate::input::InputBatchBuffer;
        use rshogi_core::position::Position;

        let sfens = [
            "lnsgkgsnl/1r5b1/ppppppppp/9/9/9/PPPPPPPPP/1B5R1/LNSGKGSNL b - 1",
            "4k4/9/9/9/9/9/9/9/4K4 w 2RBP2p 42",
            "4k4/4R4/9/9/9/9/9/9/4K4 w - 2",
            "l6nl/5+P1gk/2np1S3/p1p4Pp/3P2Sp1/1PPb2P1P/P5GS1/R8/LN4bKL w RGgsn5p 1",
        ];
        let mut batch = InputBatchBuffer::new(InputFormat::Basic, sfens.len()).unwrap();
        for sfen in sfens {
            let mut position = Position::new();
            position.set_sfen(sfen).unwrap();
            batch.push(&position).unwrap();
        }
        let view = batch.view();
        let (first, second) = view.basic().unwrap();
        let rows = sfens.len();
        let mut from_keys = [vec![0; rows * PACKED1_BYTES], vec![0; rows * PACKED2_BYTES]];
        let mut from_planes = [
            vec![0xff; rows * PACKED1_BYTES],
            vec![0xff; rows * PACKED2_BYTES],
        ];
        let keys = view.basic_keys();
        assert!(keys.is_some());
        let [a, b] = &mut from_keys;
        BasicPlanes {
            first,
            second,
            keys,
        }
        .write_packed(a, b);
        let [a, b] = &mut from_planes;
        BasicPlanes {
            first,
            second,
            keys: None,
        }
        .write_packed(a, b);
        assert_eq!(from_keys, from_planes);

        for (row, (packed1, packed2)) in from_keys[0]
            .as_chunks::<PACKED1_BYTES>()
            .0
            .iter()
            .zip(from_keys[1].as_chunks::<PACKED2_BYTES>().0)
            .enumerate()
        {
            let planes1 = &first[row * FEATURES1_SIZE..][..FEATURES1_SIZE];
            for (index, &x) in planes1.iter().enumerate() {
                assert_eq!((packed1[index / 8] >> (index % 8)) & 1, u8::from(x != 0.0));
            }
            assert_eq!(packed1[PACKED1_BYTES - 1] >> (FEATURES1_SIZE % 8), 0);
            let planes2 = &second[row * INPUT2_CHANNELS * SQUARE_NUM..];
            for plane in 0..INPUT2_CHANNELS {
                let expected = u8::from(planes2[plane * SQUARE_NUM] != 0.0);
                assert_eq!((packed2[plane / 8] >> (plane % 8)) & 1, expected);
            }
            assert_eq!(packed2[PACKED2_BYTES - 1] >> (INPUT2_CHANNELS % 8), 0);
        }
    }

    #[test]
    fn byte_buffers_reject_overflowing_row_counts() {
        assert!(BasicIo::new(usize::MAX / FEATURES1_SIZE + 1, BasicInputType::Byte).is_err());
        assert!(
            BasicIo::new(isize::MAX as usize / FEATURES1_SIZE + 1, BasicInputType::Byte).is_err()
        );
        assert!(BasicIo::new(usize::MAX / PACKED1_BYTES + 1, BasicInputType::Packed).is_err());
    }
}
