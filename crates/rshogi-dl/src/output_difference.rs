//! 同じ局面に対する 2 つの推論設定の出力差の集計。

use anyhow::{Result, ensure};

use crate::features::MAX_MOVE_LABEL_NUM;

/// 許容する出力差の上限。None の項目は判定しない。
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct OutputDifferenceLimits {
    /// value の絶対差の最大。
    pub value_max_abs: Option<f64>,
    /// 合法手確率の全変動距離の最大。
    pub legal_total_variation_max: Option<f64>,
    /// 全 policy logits の絶対差の最大。
    pub policy_max_abs: Option<f64>,
    /// 合法手の最上位が変わった局面数。
    pub legal_top_mismatches: Option<u64>,
}

/// 基準と対象の出力差を局面ごとに加算した結果。
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct OutputDifference {
    positions: u64,
    positions_without_legal_moves: u64,
    value_max_abs: f64,
    value_abs_sum: f64,
    legal_total_variation_max: f64,
    legal_total_variation_sum: f64,
    legal_top_mismatches: u64,
    policy_max_abs: f64,
}

impl OutputDifference {
    /// 1 局面の出力を加える。policy は 2187 個の logits、`legal_labels` はその局面の全合法手のラベル。
    ///
    /// 最上位は合法手の中で最大の logit を持つ最初のラベルとする。合法手が無い局面は value と
    /// 全 logits の差だけを集計する。入力が不正なら集計を変更せずエラーを返す。
    pub fn add(
        &mut self,
        legal_labels: &[usize],
        reference_value: f32,
        reference_policy: &[f32],
        candidate_value: f32,
        candidate_policy: &[f32],
    ) -> Result<()> {
        ensure!(
            reference_policy.len() == MAX_MOVE_LABEL_NUM
                && candidate_policy.len() == MAX_MOVE_LABEL_NUM,
            "policy must have {MAX_MOVE_LABEL_NUM} logits"
        );
        ensure!(
            legal_labels.iter().all(|&label| label < MAX_MOVE_LABEL_NUM),
            "legal label is out of range"
        );
        ensure!(
            reference_value.is_finite()
                && candidate_value.is_finite()
                && reference_policy.iter().chain(candidate_policy).all(|logit| logit.is_finite()),
            "outputs must be finite"
        );

        let value_abs = (f64::from(reference_value) - f64::from(candidate_value)).abs();
        let policy_abs = reference_policy
            .iter()
            .zip(candidate_policy)
            .map(|(&reference, &candidate)| (f64::from(reference) - f64::from(candidate)).abs())
            .fold(0.0, f64::max);

        self.positions += 1;
        self.value_max_abs = self.value_max_abs.max(value_abs);
        self.value_abs_sum += value_abs;
        self.policy_max_abs = self.policy_max_abs.max(policy_abs);
        if legal_labels.is_empty() {
            self.positions_without_legal_moves += 1;
            return Ok(());
        }
        let (reference_top, reference_max) = top(legal_labels, reference_policy);
        let (candidate_top, candidate_max) = top(legal_labels, candidate_policy);
        let weight = |policy: &[f32], max: f32, label: usize| {
            (f64::from(policy[label]) - f64::from(max)).exp()
        };
        let reference_sum: f64 =
            legal_labels.iter().map(|&l| weight(reference_policy, reference_max, l)).sum();
        let candidate_sum: f64 =
            legal_labels.iter().map(|&l| weight(candidate_policy, candidate_max, l)).sum();
        let total_variation = legal_labels
            .iter()
            .map(|&l| {
                (weight(reference_policy, reference_max, l) / reference_sum
                    - weight(candidate_policy, candidate_max, l) / candidate_sum)
                    .abs()
            })
            .sum::<f64>()
            / 2.0;
        self.legal_total_variation_max = self.legal_total_variation_max.max(total_variation);
        self.legal_total_variation_sum += total_variation;
        self.legal_top_mismatches += u64::from(reference_top != candidate_top);
        Ok(())
    }

    /// 集計した局面数。
    pub fn positions(&self) -> u64 {
        self.positions
    }

    /// 合法手が無く、合法手確率の比較から外した局面数。
    pub fn positions_without_legal_moves(&self) -> u64 {
        self.positions_without_legal_moves
    }

    /// value の絶対差の最大。
    pub fn value_max_abs(&self) -> f64 {
        self.value_max_abs
    }

    /// value の絶対差の平均。局面が無ければ 0。
    pub fn value_mean_abs(&self) -> f64 {
        mean(self.value_abs_sum, self.positions)
    }

    /// 合法手確率の全変動距離の最大。
    pub fn legal_total_variation_max(&self) -> f64 {
        self.legal_total_variation_max
    }

    /// 合法手確率の全変動距離の平均。合法手のある局面が無ければ 0。
    pub fn legal_total_variation_mean(&self) -> f64 {
        mean(
            self.legal_total_variation_sum,
            self.positions - self.positions_without_legal_moves,
        )
    }

    /// 合法手の最上位が基準と異なる局面数。
    pub fn legal_top_mismatches(&self) -> u64 {
        self.legal_top_mismatches
    }

    /// 全 policy logits の絶対差の最大。
    pub fn policy_max_abs(&self) -> f64 {
        self.policy_max_abs
    }

    /// 上限を超えた項目の説明を返す。空なら合格。
    pub fn exceeded(&self, limits: &OutputDifferenceLimits) -> Vec<String> {
        let mut failures = Vec::new();
        let mut check = |name: &str, actual: f64, limit: Option<f64>| {
            if let Some(limit) = limit
                && actual > limit
            {
                failures.push(format!("{name} {actual} exceeds {limit}"));
            }
        };
        check("value_max_abs", self.value_max_abs, limits.value_max_abs);
        check(
            "legal_total_variation_max",
            self.legal_total_variation_max,
            limits.legal_total_variation_max,
        );
        check("policy_max_abs", self.policy_max_abs, limits.policy_max_abs);
        if let Some(limit) = limits.legal_top_mismatches
            && self.legal_top_mismatches > limit
        {
            failures.push(format!(
                "legal_top_mismatches {} exceeds {limit}",
                self.legal_top_mismatches
            ));
        }
        failures
    }
}

fn top(legal_labels: &[usize], policy: &[f32]) -> (usize, f32) {
    let mut best = (legal_labels[0], policy[legal_labels[0]]);
    for &label in &legal_labels[1..] {
        if policy[label] > best.1 {
            best = (label, policy[label]);
        }
    }
    best
}

fn mean(sum: f64, count: u64) -> f64 {
    if count == 0 { 0.0 } else { sum / count as f64 }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn policy(entries: &[(usize, f32)]) -> Vec<f32> {
        let mut policy = vec![0.0; MAX_MOVE_LABEL_NUM];
        for &(label, logit) in entries {
            policy[label] = logit;
        }
        policy
    }

    #[test]
    fn identical_outputs_have_no_difference() {
        let logits = policy(&[(3, 1.5), (40, -2.0), (2186, 0.25)]);
        let mut difference = OutputDifference::default();
        difference.add(&[3, 40, 2186], 0.6, &logits, 0.6, &logits).unwrap();
        assert_eq!(difference.positions(), 1);
        assert_eq!(difference.value_max_abs(), 0.0);
        assert_eq!(difference.legal_total_variation_max(), 0.0);
        assert_eq!(difference.legal_top_mismatches(), 0);
        assert_eq!(difference.policy_max_abs(), 0.0);
        assert!(
            difference
                .exceeded(&OutputDifferenceLimits {
                    value_max_abs: Some(0.0),
                    legal_total_variation_max: Some(0.0),
                    policy_max_abs: Some(0.0),
                    legal_top_mismatches: Some(0),
                })
                .is_empty()
        );
    }

    #[test]
    fn total_variation_uses_legal_softmax_only() {
        let ln3 = 3.0f32.ln();
        let reference = policy(&[(10, 0.0), (20, 0.0), (500, 9.0)]);
        let candidate = policy(&[(10, ln3), (20, 0.0), (500, 2.0)]);
        let mut difference = OutputDifference::default();
        difference.add(&[10, 20], 0.5, &reference, 0.25, &candidate).unwrap();
        assert!((difference.legal_total_variation_max() - 0.25).abs() < 1e-6);
        assert!((difference.legal_total_variation_mean() - 0.25).abs() < 1e-6);
        assert_eq!(difference.legal_top_mismatches(), 0);
        assert_eq!(difference.value_max_abs(), 0.25);
        assert_eq!(difference.policy_max_abs(), 7.0);
    }

    #[test]
    fn top_mismatch_and_means_accumulate_over_positions() {
        let reference = policy(&[(1, 1.0), (2, 0.0)]);
        let swapped = policy(&[(1, 0.0), (2, 1.0)]);
        let mut difference = OutputDifference::default();
        difference.add(&[1, 2], 0.5, &reference, 0.5, &reference).unwrap();
        difference.add(&[1, 2], 0.5, &reference, 0.75, &swapped).unwrap();
        difference.add(&[], 0.0, &reference, 0.5, &reference).unwrap();
        assert_eq!(difference.positions(), 3);
        assert_eq!(difference.positions_without_legal_moves(), 1);
        assert_eq!(difference.legal_top_mismatches(), 1);
        assert_eq!(difference.value_max_abs(), 0.5);
        assert!((difference.value_mean_abs() - 0.25).abs() < 1e-12);
        let e = std::f64::consts::E;
        let tv = (e - 1.0) / (e + 1.0);
        assert!((difference.legal_total_variation_max() - tv).abs() < 1e-6);
        assert!((difference.legal_total_variation_mean() - tv / 2.0).abs() < 1e-6);
    }

    #[test]
    fn tied_top_uses_the_first_legal_label_and_extreme_logits_stay_bounded() {
        let tied = policy(&[(5, 2.0), (9, 2.0)]);
        let second = policy(&[(5, 2.0), (9, 2.5)]);
        let mut difference = OutputDifference::default();
        difference.add(&[9, 5], 0.5, &tied, 0.5, &second).unwrap();
        assert_eq!(difference.legal_top_mismatches(), 0);
        difference.add(&[5, 9], 0.5, &tied, 0.5, &second).unwrap();
        assert_eq!(difference.legal_top_mismatches(), 1);

        let low = policy(&[(1, 1000.0), (2, -1000.0)]);
        let high = policy(&[(1, -1000.0), (2, 1000.0)]);
        let mut extreme = OutputDifference::default();
        extreme.add(&[1, 2], 0.0, &low, 1.0, &high).unwrap();
        assert_eq!(extreme.legal_total_variation_max(), 1.0);
        assert_eq!(extreme.policy_max_abs(), 2000.0);

        let mut no_legal = OutputDifference::default();
        no_legal.add(&[], 0.5, &low, 0.5, &high).unwrap();
        assert_eq!(no_legal.legal_total_variation_mean(), 0.0);
    }

    #[test]
    fn limits_report_each_exceeded_quantity() {
        let reference = policy(&[(1, 1.0), (2, 0.0)]);
        let swapped = policy(&[(1, 0.0), (2, 1.0)]);
        let mut difference = OutputDifference::default();
        difference.add(&[1, 2], 0.5, &reference, 0.75, &swapped).unwrap();
        assert!(difference.exceeded(&OutputDifferenceLimits::default()).is_empty());
        let failures = difference.exceeded(&OutputDifferenceLimits {
            value_max_abs: Some(0.1),
            legal_total_variation_max: Some(0.1),
            policy_max_abs: Some(0.5),
            legal_top_mismatches: Some(0),
        });
        assert_eq!(failures.len(), 4);
        let loose = difference.exceeded(&OutputDifferenceLimits {
            value_max_abs: Some(0.25),
            legal_total_variation_max: Some(1.0),
            policy_max_abs: Some(1.0),
            legal_top_mismatches: Some(1),
        });
        assert!(loose.is_empty());
    }

    #[test]
    fn invalid_input_leaves_the_summary_unchanged() {
        let logits = policy(&[]);
        let mut nan = logits.clone();
        nan[7] = f32::NAN;
        let mut difference = OutputDifference::default();
        assert!(difference.add(&[MAX_MOVE_LABEL_NUM], 0.5, &logits, 0.5, &logits).is_err());
        assert!(difference.add(&[0], 0.5, &logits[1..], 0.5, &logits).is_err());
        assert!(difference.add(&[0], 0.5, &logits, 0.5, &nan).is_err());
        assert!(difference.add(&[0], f32::INFINITY, &logits, 0.5, &logits).is_err());
        assert_eq!(difference, OutputDifference::default());
    }
}
