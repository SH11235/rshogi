use ort::value::TensorElementType;

use crate::features::{FEATURES1_SIZE, INPUT1_CHANNELS, INPUT2_CHANNELS, SQUARE_NUM};
use crate::input::{BasicKey, KEY_WORDS};

use super::zeroed_rows;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum BasicInputType {
    Float,
    Byte,
}

impl BasicInputType {
    pub(super) fn element_type(self) -> TensorElementType {
        match self {
            Self::Float => TensorElementType::Float32,
            Self::Byte => TensorElementType::Uint8,
        }
    }

    pub(super) fn names(self) -> [&'static str; 2] {
        match self {
            Self::Float => ["input1", "input2"],
            Self::Byte => ["input1_u8", "input2_u8"],
        }
    }

    pub(super) fn shapes(self, rows: usize) -> [[usize; 4]; 2] {
        let hand_side = if self == Self::Byte { 1 } else { 9 };
        [
            [rows, INPUT1_CHANNELS, 9, 9],
            [rows, INPUT2_CHANNELS, hand_side, hand_side],
        ]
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
}

impl BasicIo {
    pub(super) fn new(rows: usize, kind: BasicInputType) -> anyhow::Result<Self> {
        Ok(match kind {
            BasicInputType::Float => Self::LegacyFloat,
            BasicInputType::Byte => Self::LegacyByte([
                zeroed_rows(rows, FEATURES1_SIZE)?,
                zeroed_rows(rows, INPUT2_CHANNELS)?,
            ]),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn basic_graph_input_shapes_match_the_model_signature() {
        let float = BasicInputType::Float;
        assert_eq!(float.names(), ["input1", "input2"]);
        assert_eq!(float.element_type(), TensorElementType::Float32);
        assert_eq!(float.shapes(8), [[8, 62, 9, 9], [8, 57, 9, 9]]);

        let byte = BasicInputType::Byte;
        assert_eq!(byte.names(), ["input1_u8", "input2_u8"]);
        assert_eq!(byte.element_type(), TensorElementType::Uint8);
        assert_eq!(byte.shapes(8), [[8, 62, 9, 9], [8, 57, 1, 1]]);
    }

    #[test]
    fn byte_buffers_reject_overflowing_row_counts() {
        assert!(BasicIo::new(usize::MAX / FEATURES1_SIZE + 1, BasicInputType::Byte).is_err());
        assert!(
            BasicIo::new(isize::MAX as usize / FEATURES1_SIZE + 1, BasicInputType::Byte).is_err()
        );
    }
}
