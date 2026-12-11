//! 局面から作った完全入力を、再 encode せず推論へ渡す借用 view。

use std::mem::size_of;

use anyhow::Result;
use rshogi_core::position::Position;

use crate::InputFormat;
use crate::features::{
    BasicFeatures, FEATURES1_SIZE, FEATURES2_SIZE, SQUARE_NUM, make_input_features,
    write_basic_features,
};
use crate::token_features::{self, TokenFeatures};
use crate::tokens::{self, TOKEN_COUNT};

pub(crate) const KEY_WORDS: usize = (FEATURES1_SIZE + FEATURES2_SIZE).div_ceil(64);
pub(crate) type BasicKey = [u64; KEY_WORDS];

impl BasicFeatures for BasicKey {
    #[inline]
    fn set_square(&mut self, index: usize) {
        self[index / 64] |= 1 << (index % 64);
    }

    fn set_planes(&mut self, start: usize, count: usize) {
        let start = FEATURES1_SIZE + start * SQUARE_NUM;
        let end = start + count * SQUARE_NUM - 1;
        let (first, last) = (start / 64, end / 64);
        self[first] |= u64::MAX << (start % 64);
        self[first + 1..last].fill(u64::MAX);
        self[last] |= u64::MAX >> (63 - end % 64);
    }
}

pub(crate) fn pack_basic(first: &[f32], second: &[f32]) -> BasicKey {
    let mut key = [0; KEY_WORDS];
    // 基本形式の view は encoder だけが作る。0.0 と 1.0 は bit 23 で区別できる。
    let (words, tail) = first.as_chunks::<64>();
    for (out, word) in key.iter_mut().zip(words) {
        let bytes = std::array::from_fn(|i| {
            let byte = &word.as_chunks::<8>().0[i];
            byte.iter()
                .enumerate()
                .map(|(bit, value)| ((value.to_bits() >> 23) as u8 & 1) << bit)
                .sum::<u8>()
        });
        *out = u64::from_le_bytes(bytes);
    }
    for (bit, value) in tail.iter().enumerate() {
        key[words.len()] |= u64::from((value.to_bits() >> 23) & 1) << bit;
    }
    // 特徴量 2 は持駒と王手の plane で、同じ plane の 81 マスは同値。
    for (plane, row) in second.as_chunks::<SQUARE_NUM>().0.iter().enumerate() {
        if row[0] == 0.0 {
            continue;
        }
        key.set_planes(plane, 1);
    }
    key
}

// 各行のキーと dense 入力は同じビットを表す。行を再利用するときは変わった特徴量だけ書く。
fn update_basic_row(first: &mut [f32], second: &mut [f32], old: &BasicKey, new: &BasicKey) {
    let (words, tail) = first.as_chunks_mut::<64>();
    for ((prev, next), row) in old.iter().zip(new).zip(words.iter_mut()) {
        update_squares(row, *prev, *next);
    }
    let tail_mask = (1 << tail.len()) - 1;
    update_squares(tail, old[words.len()] & tail_mask, new[words.len()] & tail_mask);
    for (plane, row) in second.as_chunks_mut::<SQUARE_NUM>().0.iter_mut().enumerate() {
        let index = FEATURES1_SIZE + plane * SQUARE_NUM;
        let bit = 1 << (index % 64);
        if (old[index / 64] ^ new[index / 64]) & bit != 0 {
            row.fill(f32::from(new[index / 64] & bit != 0));
        }
    }
}

#[inline]
fn update_squares(row: &mut [f32], old: u64, new: u64) {
    let mut changed = old ^ new;
    while changed != 0 {
        let bit = changed.trailing_zeros() as usize;
        row[bit] = f32::from(new & (1 << bit) != 0);
        changed &= changed - 1;
    }
}

#[derive(Clone, Copy)]
enum View<'a> {
    Basic(&'a [f32], &'a [f32], Option<&'a BasicKey>),
    Tokens(&'a [u8; TOKEN_COUNT]),
    TokenRow(&'a [u8], TokenFeatures),
}

/// encoder が作った完全入力への読み取り専用 view。元の buffer より長く保持できない。
#[derive(Clone, Copy)]
pub struct EncodedInput<'a> {
    view: View<'a>,
}

impl<'a> EncodedInput<'a> {
    pub(crate) fn basic_encoded(first: &'a [f32], second: &'a [f32]) -> Self {
        Self {
            view: View::Basic(first, second, None),
        }
    }

    pub(crate) fn tokens_encoded(tokens: &'a [u8; TOKEN_COUNT]) -> Self {
        Self {
            view: View::Tokens(tokens),
        }
    }

    pub(crate) fn token_row_encoded(row: &'a [u8], features: TokenFeatures) -> Self {
        Self {
            view: View::TokenRow(row, features),
        }
    }

    /// モデルへ渡す完全入力の形式。
    pub fn format(self) -> InputFormat {
        match self.view {
            View::Basic(..) => InputFormat::Basic,
            View::Tokens(_) => InputFormat::StmTokensV1,
            View::TokenRow(_, features) => InputFormat::StmTokensV2(features),
        }
    }

    /// basic 形式なら盤面・利き plane と持駒 plane を返す。
    pub fn basic(self) -> Option<(&'a [f32], &'a [f32])> {
        match self.view {
            View::Basic(first, second, _) => Some((first, second)),
            View::Tokens(_) | View::TokenRow(..) => None,
        }
    }

    pub(crate) fn basic_key(self) -> Option<&'a BasicKey> {
        match self.view {
            View::Basic(_, _, key) => key,
            View::Tokens(_) | View::TokenRow(..) => None,
        }
    }

    /// token 形式なら正確な持駒と元の先後を含む token 列を返す。追加特徴は含めない。
    pub fn tokens(self) -> Option<&'a [u8; TOKEN_COUNT]> {
        match self.view {
            View::Basic(..) => None,
            View::Tokens(tokens) => Some(tokens),
            View::TokenRow(row, _) => row[..TOKEN_COUNT].try_into().ok(),
        }
    }

    /// token 形式なら、モデルへ渡す追加特徴まで含めた 1 局面の行を返す。
    pub fn token_row(self) -> Option<&'a [u8]> {
        match self.view {
            View::Basic(..) => None,
            View::Tokens(tokens) => Some(tokens),
            View::TokenRow(row, _) => Some(row),
        }
    }
}

enum Storage {
    Basic { first: Vec<f32>, second: Vec<f32> },
    Tokens([u8; TOKEN_COUNT]),
    TokenRow(Vec<u8>, TokenFeatures),
}

/// 一度確保した形式別 buffer を繰り返し encode に使う。
pub struct InputBuffer {
    storage: Storage,
}

impl InputBuffer {
    /// 形式を固定して必要な buffer を確保する。容量不足はエラーで返す。
    pub fn new(format: InputFormat) -> Result<Self> {
        let storage = match format {
            InputFormat::Basic => {
                let mut first = Vec::new();
                first.try_reserve_exact(FEATURES1_SIZE)?;
                first.resize(FEATURES1_SIZE, 0.0);
                let mut second = Vec::new();
                second.try_reserve_exact(FEATURES2_SIZE)?;
                second.resize(FEATURES2_SIZE, 0.0);
                Storage::Basic { first, second }
            }
            InputFormat::StmTokensV1 => Storage::Tokens([0; TOKEN_COUNT]),
            InputFormat::StmTokensV2(features) => {
                anyhow::ensure!(features.is_valid(), "stm-tokens-v2 requires features");
                Storage::TokenRow(zeroed(features.row_len())?, features)
            }
        };
        Ok(Self { storage })
    }

    /// 完全入力を作って view を返す。失敗時は view を返さず、次回も buffer を再利用できる。
    pub fn encode(&mut self, position: &Position) -> Result<EncodedInput<'_>> {
        match &mut self.storage {
            Storage::Basic { first, second } => {
                first.fill(0.0);
                second.fill(0.0);
                make_input_features(position, first, second);
                Ok(EncodedInput::basic_encoded(first, second))
            }
            Storage::Tokens(output) => {
                *output = tokens::encode(position)?;
                Ok(EncodedInput::tokens_encoded(output))
            }
            Storage::TokenRow(row, features) => {
                token_features::encode_row(position, *features, row)?;
                Ok(EncodedInput::token_row_encoded(row, *features))
            }
        }
    }

    /// 照合キーに要る部分だけを作る。stm-tokens-v2 のマスの特徴は [`complete`](Self::complete) まで古いまま。
    /// 他の形式は [`encode`](Self::encode) と同じ。
    pub(crate) fn encode_key(&mut self, position: &Position) -> Result<EncodedInput<'_>> {
        if let Storage::TokenRow(row, features) = &mut self.storage {
            token_features::encode_key_with_ply(position, position.game_ply(), *features, row)?;
            return Ok(self.view());
        }
        self.encode(position)
    }

    /// 最後に書いた入力の view。[`encode_key`](Self::encode_key) の直後はマスの特徴が古い。
    pub(crate) fn view(&self) -> EncodedInput<'_> {
        match &self.storage {
            Storage::Basic { first, second } => EncodedInput::basic_encoded(first, second),
            Storage::Tokens(tokens) => EncodedInput::tokens_encoded(tokens),
            Storage::TokenRow(row, features) => EncodedInput::token_row_encoded(row, *features),
        }
    }

    /// [`encode_key`](Self::encode_key) の後に、推論に要る残りを書いて完全入力を返す。
    pub(crate) fn complete(&mut self, position: &Position) -> EncodedInput<'_> {
        if let Storage::TokenRow(row, features) = &mut self.storage {
            token_features::encode_square_block(position, *features, row);
        }
        self.view()
    }

    /// buffer 本体と所有する Vec の実 capacity の合計。allocator の管理領域は含まない。
    pub fn allocated_bytes(&self) -> usize {
        size_of::<Self>()
            + match &self.storage {
                Storage::Basic { first, second } => {
                    (first.capacity() + second.capacity()) * size_of::<f32>()
                }
                Storage::Tokens(_) => 0,
                Storage::TokenRow(row, _) => row.capacity(),
            }
    }
}

#[derive(Clone, Copy)]
enum BatchView<'a> {
    Basic(&'a [f32], &'a [f32], &'a [BasicKey]),
    Tokens(&'a [u8]),
    TokenRows(&'a [u8], TokenFeatures),
}

/// 同一形式の完全入力を局面順に並べた読み取り専用 view。
#[derive(Clone, Copy)]
pub struct EncodedBatch<'a> {
    view: BatchView<'a>,
    len: usize,
}

impl<'a> EncodedBatch<'a> {
    /// 局面数。
    pub fn len(self) -> usize {
        self.len
    }
    /// 局面を含まないか。
    pub fn is_empty(self) -> bool {
        self.len == 0
    }
    /// 全局面に共通する入力形式。
    pub fn format(self) -> InputFormat {
        match self.view {
            BatchView::Basic(..) => InputFormat::Basic,
            BatchView::Tokens(_) => InputFormat::StmTokensV1,
            BatchView::TokenRows(_, features) => InputFormat::StmTokensV2(features),
        }
    }
    /// basic の平坦な二入力配列。
    pub fn basic(self) -> Option<(&'a [f32], &'a [f32])> {
        match self.view {
            BatchView::Basic(a, b, _) => Some((a, b)),
            BatchView::Tokens(_) | BatchView::TokenRows(..) => None,
        }
    }
    #[cfg(feature = "onnx")]
    pub(crate) fn basic_keys(self) -> Option<&'a [BasicKey]> {
        match self.view {
            BatchView::Basic(_, _, keys) => Some(keys),
            BatchView::Tokens(_) | BatchView::TokenRows(..) => None,
        }
    }
    /// stm-tokens-v1 の平坦な配列。各局面は TOKEN_COUNT 要素。
    pub fn tokens(self) -> Option<&'a [u8]> {
        match self.view {
            BatchView::Tokens(t) => Some(t),
            BatchView::Basic(..) | BatchView::TokenRows(..) => None,
        }
    }
    /// token 形式の平坦な行。各局面は `InputFormat::token_row_len` 要素。
    pub fn token_rows(self) -> Option<&'a [u8]> {
        match self.view {
            BatchView::Tokens(t) | BatchView::TokenRows(t, _) => Some(t),
            BatchView::Basic(..) => None,
        }
    }
    /// 指定した局面の view。範囲外なら None。
    pub fn row(self, index: usize) -> Option<EncodedInput<'a>> {
        if index >= self.len {
            return None;
        }
        Some(match self.view {
            BatchView::Basic(a, b, keys) => EncodedInput {
                view: View::Basic(
                    &a[index * FEATURES1_SIZE..(index + 1) * FEATURES1_SIZE],
                    &b[index * FEATURES2_SIZE..(index + 1) * FEATURES2_SIZE],
                    Some(&keys[index]),
                ),
            },
            BatchView::Tokens(t) => EncodedInput::tokens_encoded(
                t[index * TOKEN_COUNT..(index + 1) * TOKEN_COUNT]
                    .try_into()
                    .expect("fixed token row"),
            ),
            BatchView::TokenRows(t, features) => {
                let width = features.row_len();
                EncodedInput::token_row_encoded(&t[index * width..(index + 1) * width], features)
            }
        })
    }
}

/// batch の入力行ごとの合法手 label。各行は固定幅で、`END` があればその手前までが有効。
#[derive(Clone, Copy)]
pub struct LegalLabels<'a> {
    labels: &'a [usize],
    stride: usize,
}

impl<'a> LegalLabels<'a> {
    /// 行の幅に満たない label 列の終端。
    pub const END: usize = usize::MAX;

    /// 入力行と同じ順に並べた、幅 `stride` の平坦な配列を借用する。
    pub fn new(labels: &'a [usize], stride: usize) -> Result<Self> {
        anyhow::ensure!(
            stride > 0 && labels.len().is_multiple_of(stride),
            "incorrect legal label rows"
        );
        Ok(Self { labels, stride })
    }

    /// 指定した入力行の label。範囲外なら None。
    pub fn row(self, index: usize) -> Option<&'a [usize]> {
        let row = self.labels.chunks_exact(self.stride).nth(index)?;
        let len = row.iter().position(|&label| label == Self::END).unwrap_or(self.stride);
        Some(&row[..len])
    }
}

enum BatchStorage {
    Basic {
        first: Vec<f32>,
        second: Vec<f32>,
        keys: Vec<BasicKey>,
    },
    Tokens(Vec<u8>),
    TokenRows(Vec<u8>, TokenFeatures),
}

pub(crate) fn zeroed<T: Default + Clone>(len: usize) -> Result<Vec<T>> {
    anyhow::ensure!(
        len.checked_mul(size_of::<T>())
            .is_some_and(|bytes| bytes <= isize::MAX as usize),
        "buffer size overflow"
    );
    let mut result = Vec::new();
    result.try_reserve_exact(len)?;
    result.resize(len, T::default());
    Ok(result)
}

/// 最大局面数を固定し、encode と miss の圧縮に再利用する平坦な入力 buffer。
pub struct InputBatchBuffer {
    storage: BatchStorage,
    capacity: usize,
    len: usize,
}

impl InputBatchBuffer {
    pub(crate) fn required_heap_bytes(format: InputFormat, capacity: usize) -> Result<usize> {
        anyhow::ensure!(capacity > 0, "batch capacity must be positive");
        let row = match format {
            InputFormat::Basic => {
                (FEATURES1_SIZE + FEATURES2_SIZE) * size_of::<f32>() + size_of::<BasicKey>()
            }
            InputFormat::StmTokensV1 => TOKEN_COUNT,
            InputFormat::StmTokensV2(features) => {
                anyhow::ensure!(features.is_valid(), "stm-tokens-v2 requires features");
                features.row_len()
            }
        };
        let bytes = capacity
            .checked_mul(row)
            .ok_or_else(|| anyhow::anyhow!("batch size overflow"))?;
        anyhow::ensure!(bytes <= isize::MAX as usize, "batch size overflow");
        Ok(bytes)
    }
    /// 指定した最大局面数の領域を一度だけ確保する。
    pub fn new(format: InputFormat, capacity: usize) -> Result<Self> {
        Self::required_heap_bytes(format, capacity)?;
        let storage = match format {
            InputFormat::Basic => BatchStorage::Basic {
                first: zeroed(capacity * FEATURES1_SIZE)?,
                second: zeroed(capacity * FEATURES2_SIZE)?,
                keys: {
                    let mut keys = Vec::new();
                    keys.try_reserve_exact(capacity)?;
                    keys.resize(capacity, [0; KEY_WORDS]);
                    keys
                },
            },
            InputFormat::StmTokensV1 => BatchStorage::Tokens(zeroed(capacity * TOKEN_COUNT)?),
            InputFormat::StmTokensV2(features) => {
                BatchStorage::TokenRows(zeroed(capacity * features.row_len())?, features)
            }
        };
        Ok(Self {
            storage,
            capacity,
            len: 0,
        })
    }
    /// 有効な局面を破棄する。確保済みの容量は保持する。
    pub fn clear(&mut self) {
        self.len = 0;
    }
    /// 指定した行数を超える末尾の入力を破棄する。
    pub fn truncate(&mut self, len: usize) {
        self.len = self.len.min(len);
    }
    /// 有効な局面数。
    pub fn len(&self) -> usize {
        self.len
    }
    /// 有効な局面がないか。
    pub fn is_empty(&self) -> bool {
        self.len == 0
    }
    /// 最大局面数。
    pub fn capacity(&self) -> usize {
        self.capacity
    }
    /// 局面を encode して末尾へ追加する。失敗時は有効長を変更しない。
    pub fn push(&mut self, position: &Position) -> Result<()> {
        anyhow::ensure!(self.len < self.capacity, "batch capacity exceeded");
        match &mut self.storage {
            BatchStorage::Basic {
                first,
                second,
                keys,
            } => {
                let first = &mut first[self.len * FEATURES1_SIZE..(self.len + 1) * FEATURES1_SIZE];
                let second =
                    &mut second[self.len * FEATURES2_SIZE..(self.len + 1) * FEATURES2_SIZE];
                let mut key = [0; KEY_WORDS];
                write_basic_features(position, &mut key);
                update_basic_row(first, second, &keys[self.len], &key);
                keys[self.len] = key;
            }
            BatchStorage::Tokens(t) => t[self.len * TOKEN_COUNT..(self.len + 1) * TOKEN_COUNT]
                .copy_from_slice(&tokens::encode(position)?),
            BatchStorage::TokenRows(t, features) => {
                let width = features.row_len();
                token_features::encode_row(
                    position,
                    *features,
                    &mut t[self.len * width..(self.len + 1) * width],
                )?
            }
        }
        self.len += 1;
        Ok(())
    }
    /// 照合キーに要る部分だけを書いて末尾へ追加する。stm-tokens-v2 のマスの特徴は書かないので、
    /// 推論に渡す前に [`complete`](Self::complete) で埋める。他の形式は [`push`](Self::push) と同じ。
    pub fn push_key(&mut self, position: &Position) -> Result<()> {
        let BatchStorage::TokenRows(t, features) = &mut self.storage else {
            return self.push(position);
        };
        anyhow::ensure!(self.len < self.capacity, "batch capacity exceeded");
        let width = features.row_len();
        token_features::encode_key_with_ply(
            position,
            position.game_ply(),
            *features,
            &mut t[self.len * width..(self.len + 1) * width],
        )?;
        self.len += 1;
        Ok(())
    }
    /// [`push_key`](Self::push_key) で足した行に、推論に要る残りを書く。他の形式では何もしない。
    pub fn complete(&mut self, row: usize, position: &Position) -> Result<()> {
        anyhow::ensure!(row < self.len, "batch row out of range");
        if let BatchStorage::TokenRows(t, features) = &mut self.storage {
            let width = features.row_len();
            token_features::encode_square_block(
                position,
                *features,
                &mut t[row * width..(row + 1) * width],
            );
        }
        Ok(())
    }
    /// 同じ形式の完全入力をコピーして追加する。再 encode は行わない。
    pub fn push_encoded(&mut self, input: EncodedInput<'_>) -> Result<()> {
        anyhow::ensure!(self.len < self.capacity, "batch capacity exceeded");
        match (&mut self.storage, input.view) {
            (
                BatchStorage::Basic {
                    first,
                    second,
                    keys,
                },
                View::Basic(a, b, key),
            ) => {
                first[self.len * FEATURES1_SIZE..(self.len + 1) * FEATURES1_SIZE]
                    .copy_from_slice(a);
                second[self.len * FEATURES2_SIZE..(self.len + 1) * FEATURES2_SIZE]
                    .copy_from_slice(b);
                keys[self.len] = key.copied().unwrap_or_else(|| pack_basic(a, b));
            }
            (BatchStorage::Tokens(t), View::Tokens(row)) => {
                t[self.len * TOKEN_COUNT..(self.len + 1) * TOKEN_COUNT].copy_from_slice(row)
            }
            (BatchStorage::TokenRows(t, features), View::TokenRow(row, input))
                if *features == input =>
            {
                let width = features.row_len();
                t[self.len * width..(self.len + 1) * width].copy_from_slice(row)
            }
            _ => anyhow::bail!("encoded input format mismatch"),
        }
        self.len += 1;
        Ok(())
    }
    /// 有効な局面だけを借用する。
    pub fn view(&self) -> EncodedBatch<'_> {
        let view = match &self.storage {
            BatchStorage::Basic {
                first,
                second,
                keys,
            } => BatchView::Basic(
                &first[..self.len * FEATURES1_SIZE],
                &second[..self.len * FEATURES2_SIZE],
                &keys[..self.len],
            ),
            BatchStorage::Tokens(t) => BatchView::Tokens(&t[..self.len * TOKEN_COUNT]),
            BatchStorage::TokenRows(t, features) => {
                BatchView::TokenRows(&t[..self.len * features.row_len()], *features)
            }
        };
        EncodedBatch {
            view,
            len: self.len,
        }
    }
    /// 本体と所有する配列の実 capacity。allocator の管理領域は含まない。
    pub fn allocated_bytes(&self) -> usize {
        size_of::<Self>()
            + match &self.storage {
                BatchStorage::Basic {
                    first,
                    second,
                    keys,
                } => {
                    (first.capacity() + second.capacity()) * size_of::<f32>()
                        + keys.capacity() * size_of::<BasicKey>()
                }
                BatchStorage::Tokens(t) | BatchStorage::TokenRows(t, _) => t.capacity(),
            }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn batches_preserve_rows_reuse_capacity_and_reject_invalid_pushes() -> Result<()> {
        let v2 = InputFormat::StmTokensV2(TokenFeatures {
            attacks: true,
            position: Some(Default::default()),
        });
        for format in [InputFormat::Basic, InputFormat::StmTokensV1, v2] {
            assert!(InputBatchBuffer::new(format, 0).is_err());
            assert!(InputBatchBuffer::new(format, usize::MAX).is_err());
            let mut batch = InputBatchBuffer::new(format, 2)?;
            let bytes = batch.allocated_bytes();
            let larger = InputBatchBuffer::new(format, 8)?;
            let row_bytes = match format {
                InputFormat::Basic => {
                    (FEATURES1_SIZE + FEATURES2_SIZE) * size_of::<f32>() + size_of::<BasicKey>()
                }
                InputFormat::StmTokensV1 => TOKEN_COUNT,
                InputFormat::StmTokensV2(features) => features.row_len(),
            };
            assert_eq!(larger.allocated_bytes() - bytes, 6 * row_bytes);
            assert!(batch.is_empty());
            assert!(batch.view().row(0).is_none());
            let mut position = Position::new();
            position.set_sfen("4k4/9/9/9/9/9/9/9/4K4 w 2r2b4g4s4n4l18p 1")?;
            let mut single = InputBuffer::new(format)?;
            let row = single.encode(&position)?;
            batch.push(&position)?;
            batch.push_encoded(row)?;
            for index in 0..2 {
                assert_eq!(batch.view().row(index).unwrap().basic(), row.basic());
                assert_eq!(batch.view().row(index).unwrap().tokens(), row.tokens());
                assert_eq!(batch.view().row(index).unwrap().token_row(), row.token_row());
                assert_eq!(batch.view().row(index).unwrap().format(), format);
            }
            assert!(batch.view().row(2).is_none());
            assert!(batch.push(&position).is_err());
            assert_eq!(batch.len(), 2);
            batch.clear();
            let other = if format == InputFormat::Basic {
                InputFormat::StmTokensV1
            } else {
                InputFormat::Basic
            };
            let mut other = InputBuffer::new(other)?;
            assert!(batch.push_encoded(other.encode(&position)?).is_err());
            assert!(batch.is_empty());
            batch.push(&position)?;
            assert_eq!(batch.view().len(), 1);
            assert_eq!(batch.allocated_bytes(), bytes);
        }
        Ok(())
    }

    #[test]
    fn deferred_square_features_complete_to_the_full_row() -> Result<()> {
        let v2 = InputFormat::StmTokensV2(TokenFeatures {
            attacks: true,
            position: Some(Default::default()),
        });
        let mut position = Position::new();
        for format in [InputFormat::Basic, InputFormat::StmTokensV1, v2] {
            let mut full = InputBatchBuffer::new(format, 2)?;
            let mut deferred = InputBatchBuffer::new(format, 2)?;
            let mut single = InputBuffer::new(format)?;
            let mut keyed = InputBuffer::new(format)?;
            for sfen in [
                "lnsgkgsnl/1r5b1/ppppppppp/9/9/9/PPPPPPPPP/1B5R1/LNSGKGSNL b - 1",
                "k3R4/9/6B2/9/4sG3/3SGS3/3N1N3/9/4K4 w - 480",
            ] {
                position.set_sfen(sfen)?;
                full.push(&position)?;
                deferred.push_key(&position)?;
                let row = deferred.len() - 1;
                let key = deferred.view().row(row).unwrap();
                assert_eq!(key.tokens(), full.view().row(row).unwrap().tokens());
                deferred.complete(row, &position)?;
                let expected = single.encode(&position)?;
                let (expected_row, expected_basic) = (expected.token_row(), expected.basic());
                keyed.encode_key(&position)?;
                let completed = keyed.complete(&position);
                assert_eq!(completed.token_row(), expected_row);
                assert_eq!(completed.basic(), expected_basic);
            }
            for row in 0..2 {
                let (left, right) =
                    (full.view().row(row).unwrap(), deferred.view().row(row).unwrap());
                assert_eq!(left.token_row(), right.token_row());
                assert_eq!(left.basic(), right.basic());
            }
            assert!(deferred.complete(2, &position).is_err());
        }
        Ok(())
    }

    #[test]
    fn basic_batch_keeps_exact_keys_and_planes_when_rows_are_rewritten() -> Result<()> {
        let mut batch = InputBatchBuffer::new(InputFormat::Basic, 1)?;
        let mut single = InputBuffer::new(InputFormat::Basic)?;
        let mut position = Position::new();
        for sfen in [
            rshogi_core::position::SFEN_HIRATE,
            "4k4/9/9/4R4/9/9/9/9/4K4 w r2b4g4s4n4l18p 1",
            "4k4/9/9/9/9/9/9/9/4K4 b - 37",
        ] {
            position.set_sfen(sfen)?;
            let encoded = single.encode(&position)?;
            batch.push(&position)?;
            let row = batch.view().row(0).unwrap();
            assert_eq!(row.basic(), encoded.basic());
            let (first, second) = encoded.basic().unwrap();
            assert_eq!(row.basic_key(), Some(&pack_basic(first, second)));
            batch.truncate(0);
            batch.push_encoded(encoded)?;
            assert_eq!(batch.view().row(0).unwrap().basic_key(), Some(&pack_basic(first, second)));
            batch.clear();
        }
        position.set_sfen(rshogi_core::position::SFEN_HIRATE)?;
        let black_key = position.key();
        batch.push(&position)?;
        let black_input = *batch.view().row(0).unwrap().basic_key().unwrap();
        batch.clear();
        let white_sfen = rshogi_core::position::SFEN_HIRATE.replace(" b ", " w ");
        position.set_sfen(&white_sfen)?;
        batch.push(&position)?;
        assert_ne!(position.key(), black_key);
        assert_eq!(batch.view().row(0).unwrap().basic_key(), Some(&black_input));
        Ok(())
    }

    #[test]
    fn reusable_views_match_both_canonical_encoders() -> Result<()> {
        let mut basic = InputBuffer::new(InputFormat::Basic)?;
        let mut token = InputBuffer::new(InputFormat::StmTokensV1)?;
        let basic_bytes = basic.allocated_bytes();
        let token_bytes = token.allocated_bytes();
        assert_eq!(token_bytes, size_of::<InputBuffer>());
        let mut position = Position::new();
        for sfen in [
            "lnsgkgsnl/1r5b1/ppppppppp/9/9/9/PPPPPPPPP/1B5R1/LNSGKGSNL b - 1",
            "4k4/9/9/9/9/9/9/9/4K4 w 2r2b4g4s4n4l18p 1",
            "4k4/9/9/9/9/9/9/9/4K4 b - 37",
        ] {
            position.set_sfen(sfen)?;
            let mut first = vec![0.0; FEATURES1_SIZE];
            let mut second = vec![0.0; FEATURES2_SIZE];
            make_input_features(&position, &mut first, &mut second);
            let input = basic.encode(&position)?;
            assert_eq!(input.format(), InputFormat::Basic);
            assert_eq!(input.basic(), Some((first.as_slice(), second.as_slice())));
            assert!(input.tokens().is_none());
            let input = token.encode(&position)?;
            assert_eq!(input.format(), InputFormat::StmTokensV1);
            assert_eq!(input.tokens(), Some(&tokens::encode(&position)?));
            assert!(input.basic().is_none());
        }
        assert_eq!(basic.allocated_bytes(), basic_bytes);
        assert_eq!(token.allocated_bytes(), token_bytes);
        Ok(())
    }
}
