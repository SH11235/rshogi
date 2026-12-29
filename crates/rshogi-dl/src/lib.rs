//! 将棋の policy/value 推論とモデル入力。

use anyhow::Result;
use rshogi_core::position::Position;

pub mod cache;
#[cfg(feature = "inference-diagnostics")]
pub mod diagnostics;
#[cfg(feature = "inference-diagnostics")]
pub use diagnostics::{InferenceStage, InferenceTimings, StageTiming};
#[cfg(feature = "onnx")]
pub mod environment;
pub mod features;
pub mod inference;
pub use inference::FirstInference;
pub mod input;
pub use input::{EncodedBatch, EncodedInput, InputBatchBuffer, InputBuffer, LegalLabels};
#[cfg(feature = "onnx")]
pub mod onnx;
pub mod output_difference;
pub mod token_features;
pub mod tokens;
pub use token_features::{PositionRules, TokenFeatures};

/// モデルへ渡す完全入力の形式。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum InputFormat {
    /// 盤面・利きの62 plane と、持駒・王手の57 plane。
    Basic,
    /// 手番正規化した盤面・正確な持駒枚数・元の先後からなる 96 token。
    StmTokensV1,
    /// stm-tokens-v1 の token に、利き・当たりと局面全体の特徴を u8 で足した行。
    StmTokensV2(TokenFeatures),
}

impl InputFormat {
    /// token 形式の 1 局面の byte 数。basic は None。
    pub fn token_row_len(self) -> Option<usize> {
        match self {
            Self::Basic => None,
            Self::StmTokensV1 => Some(tokens::TOKEN_COUNT),
            Self::StmTokensV2(features) => Some(features.row_len()),
        }
    }
}

/// 合法手の生成や終局判定を含まない、局面単独の推論。
pub trait Evaluator {
    /// 両方の encoded batch API が成功時に全 value の有限性と 0〜1 の範囲、
    /// 全 logit の有限性を保証するか。構築後は変わらない。
    fn validates_batch_outputs(&self) -> bool {
        false
    }
    /// evaluator 構築以降の累積 forward 診断。未対応なら None。cache の統計 reset とは独立。
    #[cfg(feature = "inference-diagnostics")]
    fn inference_timings(&self) -> Option<InferenceTimings> {
        None
    }

    /// 宣言した入力だけに依存する決定的な推論に限り、キャッシュを有効にできる。
    fn input_format(&self) -> Option<InputFormat> {
        None
    }

    /// encode 済み入力を推論する。未対応なら出力を変更せず None を返す。
    /// 対応する実装は、形式不一致や推論失敗をエラーにし、Position による再試行を要求しない。
    fn evaluate_encoded(&mut self, _: EncodedInput<'_>, _: &mut [f32]) -> Result<Option<f32>> {
        Ok(None)
    }

    /// 明示的な encode 済み batch 推論の最大局面数。入力形式の宣言だけでは対応を意味しない。
    fn encoded_batch_capacity(&self) -> Option<usize> {
        None
    }

    /// 事前に作成した並列推論スロット。所有権の移動と結果待ちは探索スレッドが行う。
    fn inference_slots(&mut self) -> Option<&mut inference::InferenceSlots> {
        None
    }

    /// 推論スロットと、並列探索から参照できるキャッシュを借りる。
    fn parallel_inference(&mut self) -> Option<inference::ParallelInference<'_>> {
        Some(inference::ParallelInference {
            slots: self.inference_slots()?,
            cache: cache::ParallelCache::uncached(),
        })
    }

    /// スロットに送る miss の局面と推論呼び出しを計数する。
    fn record_inference_batch(&mut self, _: EncodedBatch<'_>) {}

    /// スロットから受け取った、検証済みの miss の結果を探索側のキャッシュに登録する。
    fn store_inferred_batch(
        &mut self,
        _: EncodedBatch<'_>,
        _: LegalLabels<'_>,
        _: &[f32],
        _: &[f32],
    ) -> Result<()> {
        Ok(())
    }

    /// 局面順の value と平坦な policy を返す。未対応はエラー。失敗時は両出力を変更しない。
    fn evaluate_encoded_batch(
        &mut self,
        _: EncodedBatch<'_>,
        _: &mut [f32],
        _: &mut [f32],
    ) -> Result<()> {
        anyhow::bail!("encoded batch inference is unsupported")
    }

    /// 手番側の期待スコア（勝ち 1・引き分け 0.5・負け 0）と共通の 2187 policy logits を返す。
    fn evaluate(&mut self, position: &Position, logits: &mut [f32]) -> Result<f32>;

    /// スカラー推論を実行し、診断用に実際の投入と成功の時刻を記録する。
    fn evaluate_traced(
        &mut self,
        position: &Position,
        logits: &mut [f32],
        trace: &FirstInference,
    ) -> Result<f32> {
        let submitted = std::time::Instant::now();
        let result = self.evaluate(position, logits);
        trace.record(submitted, result.is_ok().then(std::time::Instant::now));
        result
    }

    /// 完全入力に一致するキャッシュの価値と合法手の logits を返す。未登録なら推論せず None を返す。
    /// 実装は指定した label 以外の位置を書き換えない場合があり、呼び出し側はその位置を読まない。
    fn lookup_cached_legal(
        &mut self,
        _: EncodedInput<'_>,
        _: &[usize],
        _: &mut [f32],
    ) -> Result<Option<f32>> {
        Ok(None)
    }

    /// 合法手の label だけを読む呼び出し側向けの `evaluate`。
    /// `labels` の位置の logit は `evaluate` と一致する。それ以外の位置は有限な任意の値でよい。
    fn evaluate_legal(
        &mut self,
        position: &Position,
        _: &[usize],
        logits: &mut [f32],
    ) -> Result<f32> {
        self.evaluate(position, logits)
    }

    /// 合法手の label だけを読む呼び出し側向けの `evaluate_encoded_batch`。
    /// 各行の合法手の位置の logit は `evaluate_encoded_batch` と一致する。それ以外の位置は有限な任意の値でよい。
    fn evaluate_encoded_batch_legal(
        &mut self,
        input: EncodedBatch<'_>,
        _: LegalLabels<'_>,
        values: &mut [f32],
        policies: &mut [f32],
    ) -> Result<()> {
        self.evaluate_encoded_batch(input, values, policies)
    }
}
