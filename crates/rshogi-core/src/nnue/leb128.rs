//! LEB128（Little Endian Base 128）デコーダ
//!
//! nnue-pytorch の圧縮形式で使用される可変長整数エンコーディング。

use std::io::{self, Read};
use std::ops::DerefMut;

/// COMPRESSED_LEB128 マジック文字列
pub const LEB128_MAGIC: &[u8] = b"COMPRESSED_LEB128";

pub(crate) const MAX_COMPRESSED_SIZE: usize = 2 * 1024 * 1024 * 1024;

/// LayerStacks FT の biases / weights を LEB128 から読む。
pub(crate) fn read_layer_stacks_ft_i16<R, W, F>(
    reader: &mut R,
    biases: &mut [i16],
    weight_count: usize,
    allocate_weights: F,
) -> io::Result<W>
where
    R: Read,
    W: DerefMut<Target = [i16]>,
    F: FnOnce(usize) -> io::Result<W>,
{
    let combined_count = biases
        .len()
        .checked_add(weight_count)
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "FT element count overflow"))?;
    let mut first = read_compressed_i16_block(reader, combined_count)?;
    first.decode_into(biases, "FT biases")?;

    if first.is_exhausted() {
        drop(first);
        let mut weights_block = read_compressed_i16_block(reader, weight_count)?;
        weights_block.validate_remaining_count(weight_count, "FT weights")?;
        let mut weights = allocate_weights(weight_count)?;
        weights_block.decode_into(&mut weights, "FT weights")?;
        weights_block.require_exhausted("FT weights", weight_count)?;
        Ok(weights)
    } else {
        first.validate_remaining_count(weight_count, "combined FT weights")?;
        let mut weights = allocate_weights(weight_count)?;
        first.decode_into(&mut weights, "combined FT weights")?;
        first.require_exhausted("combined FT", combined_count)?;
        Ok(weights)
    }
}

struct CompressedI16Block {
    payload: Vec<u8>,
    position: usize,
}

impl CompressedI16Block {
    fn validate_remaining_count(&self, expected: usize, name: &str) -> io::Result<()> {
        let mut position = self.position;
        for index in 0..expected {
            if position == self.payload.len() {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    format!("{name} block size mismatch: got {index} values, expected {expected}"),
                ));
            }
            let (_, consumed) = decode_single_leb128(&self.payload[position..])?;
            position += consumed;
        }
        if position != self.payload.len() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("{name} block size mismatch: expected {expected} values"),
            ));
        }
        Ok(())
    }

    fn decode_into(&mut self, destination: &mut [i16], name: &str) -> io::Result<()> {
        let expected = destination.len();
        for (index, value) in destination.iter_mut().enumerate() {
            if self.is_exhausted() {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    format!("{name} block size mismatch: got {index} values, expected {expected}"),
                ));
            }
            let (decoded, consumed) = decode_single_leb128(&self.payload[self.position..])?;
            *value = decoded as i16;
            self.position += consumed;
        }
        Ok(())
    }

    fn require_exhausted(&self, name: &str, expected: usize) -> io::Result<()> {
        if self.is_exhausted() {
            Ok(())
        } else {
            Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("{name} block size mismatch: expected {expected} values"),
            ))
        }
    }

    fn is_exhausted(&self) -> bool {
        self.position == self.payload.len()
    }
}

fn read_compressed_i16_block<R: Read>(
    reader: &mut R,
    max_values: usize,
) -> io::Result<CompressedI16Block> {
    let mut magic_buf = [0u8; 17];
    reader.read_exact(&mut magic_buf)?;
    if magic_buf != LEB128_MAGIC {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "Expected COMPRESSED_LEB128 magic"));
    }

    let mut size_buf = [0u8; 4];
    reader.read_exact(&mut size_buf)?;
    let compressed_size = u32::from_le_bytes(size_buf) as usize;
    let limit = compressed_i16_block_limit(max_values);
    validate_compressed_size(compressed_size, limit)?;
    // 既存 decoder は非最短形も受け付けるため、i64 の最大符号化長を使う。
    if compressed_size > max_values.saturating_mul(10) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "compressed FT block exceeds its maximum encoded element count",
        ));
    }

    let mut payload = Vec::new();
    let mut chunk = [0; 8192];
    while payload.len() < compressed_size {
        let requested = chunk.len().min(compressed_size - payload.len());
        let read = match reader.read(&mut chunk[..requested]) {
            Ok(0) => return Err(io::ErrorKind::UnexpectedEof.into()),
            Ok(read) => read,
            Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
            Err(error) => return Err(error),
        };
        let new_len = payload.len() + read;
        if new_len > payload.capacity() {
            let capacity = new_len.max(payload.capacity().saturating_mul(2)).min(compressed_size);
            payload
                .try_reserve_exact(capacity - payload.len())
                .map_err(|_| io::Error::from(io::ErrorKind::OutOfMemory))?;
        }
        payload.extend_from_slice(&chunk[..read]);
    }
    Ok(CompressedI16Block {
        payload,
        position: 0,
    })
}

/// 符号付きLEB128を読み込み
///
/// 各バイトの下位7ビットがデータ、最上位ビットが継続フラグ。
/// 継続フラグが0になるまで読み込む。
pub fn read_signed_leb128<R: Read>(reader: &mut R) -> io::Result<i64> {
    let mut result: i64 = 0;
    let mut shift = 0;
    let mut byte = [0u8; 1];

    loop {
        reader.read_exact(&mut byte)?;
        let b = byte[0];

        if shift == 63 && b != 0x00 && b != 0x7f {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "LEB128 overflow: value too large",
            ));
        }

        // 下位7ビットを結果に追加
        result |= ((b & 0x7f) as i64) << shift;
        shift += 7;

        // 継続フラグが0なら終了
        if b & 0x80 == 0 {
            // 符号拡張（最後のバイトの6ビット目が符号ビット）
            if shift < 64 && (b & 0x40) != 0 {
                result |= !0i64 << shift;
            }
            break;
        }

        // i64 の符号付き表現は最大10バイト。
        if shift >= 64 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "LEB128 overflow: value too large",
            ));
        }
    }

    Ok(result)
}

/// バイトスライスからLEB128値を1つデコード
///
/// 戻り値: (デコードされた値, 消費したバイト数)
pub(crate) fn decode_single_leb128(data: &[u8]) -> io::Result<(i64, usize)> {
    let mut result: i64 = 0;
    let mut shift = 0;
    let mut pos = 0;

    loop {
        if pos >= data.len() {
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "Unexpected end of LEB128 data",
            ));
        }

        let b = data[pos];
        pos += 1;

        if shift == 63 && b != 0x00 && b != 0x7f {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "LEB128 overflow: value too large",
            ));
        }

        result |= ((b & 0x7f) as i64) << shift;
        shift += 7;

        if b & 0x80 == 0 {
            // 符号拡張
            if shift < 64 && (b & 0x40) != 0 {
                result |= !0i64 << shift;
            }
            break;
        }

        if shift >= 64 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "LEB128 overflow: value too large",
            ));
        }
    }

    Ok((result, pos))
}

/// 符号付き整数を最短形の LEB128 として追記する。
pub(crate) fn encode_signed_leb128(mut value: i64, output: &mut Vec<u8>) {
    loop {
        let byte = (value as u8) & 0x7f;
        value >>= 7;
        let done = (value == 0 && byte & 0x40 == 0) || (value == -1 && byte & 0x40 != 0);
        output.push(if done { byte } else { byte | 0x80 });
        if done {
            break;
        }
    }
}

fn compressed_i16_block_limit(max_values: usize) -> usize {
    if cfg!(ls_dense_concat_large) {
        // 12288 の FT は i16 の最短符号化でも 3 byte/係数なら 2 GiB を超える。
        MAX_COMPRESSED_SIZE.max(max_values.saturating_mul(3)).min(isize::MAX as usize)
    } else {
        MAX_COMPRESSED_SIZE
    }
}

fn validate_compressed_size(compressed_size: usize, limit: usize) -> io::Result<()> {
    // 不正ファイルの巨大 alloc を防ぐ sanity 上限。HalfKaHmMerged + EffectBucket は base 特徴を NB 倍に
    // 拡張するため FT block が大きく (2x2×1024=600MB 生 / ~300MB 圧縮、3x3 系はさらに大)、
    // 旧 256MB では正当な effect bucket net を弾く。size field は u32 なので上限は 4GiB 未満。
    if compressed_size == 0 || compressed_size > limit {
        Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("Invalid compressed size: {compressed_size} (max: {limit})"),
        ))
    } else {
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    fn compressed_block(values: &[i16]) -> Vec<u8> {
        assert!(values.iter().all(|value| (-64..=63).contains(value)));
        let mut block = Vec::new();
        block.extend_from_slice(LEB128_MAGIC);
        block.extend_from_slice(&(values.len() as u32).to_le_bytes());
        block.extend(values.iter().map(|value| (*value as u8) & 0x7f));
        block
    }

    #[test]
    fn layer_stacks_ft_reads_combined_and_split_blocks() {
        let biases = [1, -2, 3];
        let weights = [4, -5, 6, -7];
        let combined =
            compressed_block(&biases.iter().chain(&weights).copied().collect::<Vec<_>>());
        let mut split = compressed_block(&biases);
        split.extend_from_slice(&compressed_block(&weights));

        for bytes in [combined, split] {
            let mut actual_biases = vec![0; biases.len()];
            let actual_weights = read_layer_stacks_ft_i16(
                &mut Cursor::new(bytes),
                &mut actual_biases,
                weights.len(),
                |len| Ok(vec![0; len]),
            )
            .expect("streaming FT");
            assert_eq!(actual_biases, biases);
            assert_eq!(actual_weights, weights);
        }
    }

    #[test]
    fn layer_stacks_ft_validates_values_before_weight_allocation() {
        let combined_too_short = compressed_block(&[1, 2, 3]);
        let mut split_too_long = compressed_block(&[1, 2]);
        split_too_long.extend_from_slice(&compressed_block(&[3, 4, 5]));
        let mut split_too_short = compressed_block(&[1, 2]);
        split_too_short.extend_from_slice(&compressed_block(&[3]));
        for bytes in [combined_too_short, split_too_long, split_too_short] {
            let mut allocated = false;
            let result = read_layer_stacks_ft_i16(&mut Cursor::new(bytes), &mut [0; 2], 2, |len| {
                allocated = true;
                Ok(vec![0; len])
            });
            assert!(result.is_err());
            assert!(!allocated);
        }
    }

    #[test]
    fn compressed_block_reads_fragmented_payload_without_seek() {
        struct Fragmented<'a> {
            bytes: &'a [u8],
            interrupt: bool,
        }
        impl Read for Fragmented<'_> {
            fn read(&mut self, destination: &mut [u8]) -> io::Result<usize> {
                self.interrupt = !self.interrupt;
                if self.interrupt {
                    return Err(io::ErrorKind::Interrupted.into());
                }
                let len = destination.len().min(3);
                self.bytes.read(&mut destination[..len])
            }
        }
        let values = [i16::MIN as i64, i16::MAX as i64, 32_768, -32_769, 0, -1];
        let mut encoded = Vec::new();
        for value in values {
            encode_signed_leb128(value, &mut encoded);
        }
        encoded.extend_from_slice(&[0x80; 9]);
        encoded.push(0x00);
        let mut bytes = LEB128_MAGIC.to_vec();
        bytes.extend_from_slice(&(encoded.len() as u32).to_le_bytes());
        bytes.extend_from_slice(&encoded);
        let mut reader = Fragmented {
            bytes: &bytes,
            interrupt: false,
        };
        let mut biases = [0; 2];
        let weights =
            read_layer_stacks_ft_i16(&mut reader, &mut biases, 5, |len| Ok(vec![0; len])).unwrap();
        assert_eq!(biases, [i16::MIN, i16::MAX]);
        assert_eq!(weights, [i16::MIN, i16::MAX, 0, -1, 0]);
        assert!(reader.bytes.is_empty());
    }

    #[test]
    fn compressed_block_rejects_short_payload_and_impossible_encoded_count() {
        let mut bytes = LEB128_MAGIC.to_vec();
        bytes.extend_from_slice(&(16 * 1024 * 1024u32).to_le_bytes());
        bytes.extend_from_slice(&[1, 2, 3]);
        let error = read_compressed_i16_block(&mut &bytes[..], usize::MAX).err().unwrap();
        assert_eq!(error.kind(), io::ErrorKind::UnexpectedEof);
        let error = read_compressed_i16_block(&mut &bytes[..], 3).err().unwrap();
        assert_eq!(error.kind(), io::ErrorKind::InvalidData);
    }

    #[test]
    fn signed_leb128_encode_decode_round_trip_uses_shortest_form() {
        for value in [
            i16::MIN as i64,
            -129,
            -128,
            -65,
            -64,
            -1,
            0,
            1,
            63,
            64,
            127,
            128,
            i16::MAX as i64,
        ] {
            let mut encoded = Vec::new();
            encode_signed_leb128(value, &mut encoded);
            let (decoded, consumed) = decode_single_leb128(&encoded).expect("decode");
            assert_eq!(decoded, value);
            assert_eq!(consumed, encoded.len());
        }
        assert_eq!(encode(-64), [0x40]);
        assert_eq!(encode(63), [0x3f]);
        assert_eq!(encode(64), [0xc0, 0x00]);
        assert_eq!(encode(-65), [0xbf, 0x7f]);

        fn encode(value: i64) -> Vec<u8> {
            let mut bytes = Vec::new();
            encode_signed_leb128(value, &mut bytes);
            bytes
        }
    }
}
