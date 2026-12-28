//! NNUE アーキテクチャ定義用マクロ
//!
//! `define_l1_variants!` マクロで L1 enum を生成し、
//! 新しいアーキテクチャ追加時の作業量を最小化する。

/// L1 enum（第3階層）を定義するマクロ
///
/// L2/L3/活性化の組み合わせごとに enum バリアントを生成し、
/// 以下のメソッドを自動実装する:
/// - `evaluate()`: 評価値計算
/// - `refresh_accumulator()`: フル再計算
/// - `update_accumulator()`: 差分更新
/// - `forward_update_incremental()`: 前方差分更新
/// - `read()`: ファイル読み込みルーティング
/// - `architecture_name()`: アーキテクチャ名文字列
/// - `architecture_spec()`: アーキテクチャ仕様
/// - `SUPPORTED_SPECS`: サポートアーキテクチャ一覧
///
/// # 使用例
///
/// ```ignore
/// define_l1_variants!(
///     enum HalfKaHmMergedL512,
///     feature_set HalfKaHmMerged,
///     l1 512,
///     acc AccumulatorHalfKaHmMerged<512>,
///     stack AccumulatorStackHalfKaHmMerged<512>,
///
///     variants {
///         (8,  96, CReLU,        "CReLU")    => CReLU_8_96     : HalfKaHmMerged512CReLU,
///         (8,  96, SCReLU,       "SCReLU")   => SCReLU_8_96    : HalfKaHmMerged512SCReLU,
///         (8,  96, PairwiseCReLU,"Pairwise") => Pairwise_8_96  : HalfKaHmMerged512Pairwise,
///     }
/// );
/// ```
#[macro_export]
macro_rules! define_l1_variants {
    (
        enum $Enum:ident,
        feature_set $FeatureSet:ident,
        l1 $L1:literal,
        acc $Acc:ty,
        stack $Stack:ty,

        variants {
            $(
                ($l2:literal, $l3:literal, $act:ident)
                    => $Var:ident : $Ty:ty
            ),+ $(,)?
        }
    ) => {
        /// L1 サイズ固定のネットワークバリアント
        ///
        /// L2/L3/活性化の組み合わせごとにバリアントを持つ。
        /// 新しい組み合わせ追加は、このマクロ定義に1行追加するだけ。
        #[derive(Clone)]
        pub enum $Enum {
            $(
                $Var(Box<$Ty>),
            )+
        }

        impl $Enum {
            /// 評価値を計算
            ///
            /// stack から現在の Accumulator を取得し、評価を行う。
            #[inline(always)]
            pub fn evaluate(&self, pos: &Position, stack: &$Stack) -> Value {
                let acc = stack.top();
                match self {
                    $(Self::$Var(net) => net.evaluate(pos, acc),)+
                }
            }

            /// Accumulator をフル再計算
            #[inline(always)]
            pub fn refresh_accumulator(&self, pos: &Position, stack: &mut $Stack) {
                let acc = stack.top_mut();
                match self {
                    $(Self::$Var(net) => net.refresh_accumulator(pos, acc),)+
                }
            }

            /// Accumulator をフル再計算（キャッシュ使用版）
            #[inline(always)]
            pub fn refresh_accumulator_with_cache(
                &self,
                pos: &Position,
                stack: &mut $Stack,
                cache: &mut $crate::nnue::accumulator::AccumulatorCacheGeneric,
            ) {
                let acc = stack.top_mut();
                match self {
                    $(Self::$Var(net) => net.refresh_accumulator_with_cache(pos, acc, cache),)+
                }
            }

            /// 差分更新（dirty piece ベース）
            #[inline(always)]
            pub fn update_accumulator(
                &self,
                pos: &Position,
                dirty: &DirtyPiece,
                stack: &mut $Stack,
                source_idx: usize,
            ) {
                let (acc, prev) = stack.top_and_source(source_idx);
                match self {
                    $(Self::$Var(net) => net.update_accumulator(pos, dirty, acc, prev),)+
                }
            }

            /// 差分更新（dirty piece ベース、キャッシュ使用版）
            #[inline(always)]
            pub fn update_accumulator_with_cache(
                &self,
                pos: &Position,
                dirty: &DirtyPiece,
                stack: &mut $Stack,
                source_idx: usize,
                cache: &mut $crate::nnue::accumulator::AccumulatorCacheGeneric,
            ) {
                let (acc, prev) = stack.top_and_source(source_idx);
                match self {
                    $(Self::$Var(net) => net.update_accumulator_with_cache(pos, dirty, acc, prev, cache),)+
                }
            }

            /// 前方差分更新を試みる（成功したら true）
            #[inline(always)]
            pub fn forward_update_incremental(
                &self,
                pos: &Position,
                stack: &mut $Stack,
                source_idx: usize,
            ) -> bool {
                match self {
                    $(Self::$Var(net) => net.forward_update_incremental(pos, stack, source_idx),)+
                }
            }

            /// ファイルから読み込み
            ///
            /// ヘッダー情報の L2/L3/活性化に基づいて適切なバリアントを選択。
            pub fn read<R: std::io::Read + std::io::Seek>(
                reader: &mut R,
                l2: usize,
                l3: usize,
                activation: Activation,
            ) -> std::io::Result<Self> {
                match (l2, l3, activation) {
                    $(
                        ($l2, $l3, Activation::$act) => {
                            let net = <$Ty>::read(reader)?;
                            Ok(Self::$Var(Box::new(net)))
                        }
                    )+
                    _ => Err(std::io::Error::new(
                        std::io::ErrorKind::InvalidData,
                        format!(
                            "Unsupported {} L1={} architecture: L2={}, L3={}, activation={:?}",
                            stringify!($FeatureSet), $L1, l2, l3, activation
                        ),
                    )),
                }
            }

            /// 評価値の除数を固定し、`FV_SCALE` の上書きを受けないようにする
            pub(crate) fn fix_fv_scale(&mut self, scale: Option<i32>) {
                match self {
                    $(Self::$Var(net) => net.fix_fv_scale(scale),)+
                }
            }

            /// アーキテクチャ名を取得
            ///
            /// `architecture_spec().name()` に委譲する。feature set 名は
            /// `FeatureSet::as_str()`、活性化名は `Activation::as_str()` を
            /// 単一の真実源とし、判定と display 名の決定ロジックを共通化する。
            pub fn architecture_name(&self) -> String {
                self.architecture_spec().name()
            }

            /// アーキテクチャ仕様を取得
            pub fn architecture_spec(&self) -> ArchitectureSpec {
                match self {
                    $(
                        Self::$Var(_) => ArchitectureSpec {
                            feature_set: FeatureSet::$FeatureSet,
                            l1: $L1,
                            l2: $l2,
                            l3: $l3,
                            activation: Activation::$act,
                        },
                    )+
                }
            }

            /// サポートするアーキテクチャ一覧
            pub const SUPPORTED_SPECS: &'static [ArchitectureSpec] = &[
                $(
                    ArchitectureSpec {
                        feature_set: FeatureSet::$FeatureSet,
                        l1: $L1,
                        l2: $l2,
                        l3: $l3,
                        activation: Activation::$act,
                    },
                )+
            ];

            /// L1 サイズを取得
            #[inline]
            pub const fn l1_size(&self) -> usize {
                $L1
            }
        }
    };
}

// マクロをクレート内で使えるようにエクスポート
pub use define_l1_variants;

#[cfg(test)]
mod tests {
    // マクロのコンパイルテストは halfka_split/l*.rs で実施
}
