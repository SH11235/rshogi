//! HCPE3 の学習対象手にモデルの方策と手番側勝率を混ぜる。

use std::io::{Read, Write};

use anyhow::{Context, Result, ensure};
use clap::Args;
use rshogi_core::{
    movegen::{MoveList, generate_legal_all},
    position::Position,
};
use rshogi_dl::features::{MAX_MOVE_LABEL_NUM, make_move_label};

use super::{GameHeader, GameRecord, find_legal_move, read_game, start_position};
use crate::packed_sfen::move_to_hcpe_move16;

/// HCPE3 の元の教師に対するモデルの重みと、モデル方策の選別条件。
#[derive(Args)]
pub struct Mix {
    /// 方策に占めるモデルの割合。
    #[arg(long, default_value_t = 0.0)]
    alpha_p: f64,
    /// 評価値を勝率に直して混ぜる際のモデルの割合。
    #[arg(long, default_value_t = 0.0)]
    alpha_v: f64,
    /// HCPE3 評価値を勝率に換算する sigmoid の係数。
    #[arg(long, default_value_t = 0.0013226)]
    eval_scale: f64,
    /// モデル方策の順位境界。同率はすべて残す。
    #[arg(long, default_value_t = 10)]
    limit_candidates: usize,
    /// 残すモデル方策の最大確率からの差。
    #[arg(long, default_value_t = 0.5)]
    dropoff: f32,
    /// 合法手に適用する softmax の温度。
    #[arg(long, default_value_t = 1.0)]
    temperature: f32,
}

impl Mix {
    /// モデルの推論が必要かを返す。
    pub fn needs_model(&self) -> bool {
        self.alpha_p > 0.0 || self.alpha_v > 0.0
    }

    fn validate(&self) -> Result<()> {
        ensure!(
            (0.0..=1.0).contains(&self.alpha_p) && (0.0..=1.0).contains(&self.alpha_v),
            "混合率は 0〜1"
        );
        ensure!(self.eval_scale.is_finite() && self.eval_scale > 0.0, "eval-scale は正の有限値");
        ensure!(self.limit_candidates > 0, "limit-candidates は正の整数");
        ensure!(self.dropoff.is_finite() && self.dropoff >= 0.0, "dropoff は非負の有限値");
        ensure!(
            self.temperature.is_finite() && self.temperature > 0.0,
            "temperature は正の有限値"
        );
        Ok(())
    }

    fn eval(&self, old: i16, model: f32) -> i16 {
        if self.alpha_v == 0.0 || old.unsigned_abs() >= 30_000 {
            return old;
        }
        let x = f64::from(old) * self.eval_scale;
        let e = (-x.abs()).exp();
        let (win, loss) = if old >= 0 { (1.0, e) } else { (e, 1.0) };
        let mix = |weight, probability| {
            (1.0 - self.alpha_v) * (weight / (1.0 + e)) + self.alpha_v * probability
        };
        let model = f64::from(model);
        let win = mix(win, model);
        let loss = mix(loss, 1.0 - model);
        let score = if self.alpha_v < 1.0
            && ((win == 0.0 && model == 0.0) || (loss == 0.0 && model == 1.0))
        {
            // 極端な尺度で元の少数側確率がアンダーフローしても、元の対数オッズは評価値から復元できる。
            let correction = win.max(loss).ln() + e.ln_1p() - (-self.alpha_v).ln_1p();
            f64::from(old) + x.signum() * (correction / self.eval_scale)
        } else {
            (win.ln() - loss.ln()) / self.eval_scale
        };
        score.round().clamp(-29_999.0, 29_999.0) as i16
    }

    fn policy(
        &self,
        moves: &[(u16, usize)],
        logits: &[f32],
        old: &[(u16, u16)],
    ) -> Result<Vec<(u16, u16)>> {
        let max = moves.iter().map(|&(_, label)| logits[label]).fold(f32::NEG_INFINITY, f32::max);
        let mut p: Vec<f32> = moves
            .iter()
            .map(|&(_, label)| {
                ((f64::from(logits[label]) - f64::from(max)) / f64::from(self.temperature)).exp()
                    as f32
            })
            .collect();
        let sum: f32 = p.iter().sum();
        ensure!(sum.is_finite() && sum > 0.0, "不正なモデル方策");
        for x in &mut p {
            *x /= sum;
        }
        let mut ranked = p.clone();
        ranked.sort_unstable_by(|a, b| b.total_cmp(a));
        let threshold = (1.0_f32 / 594.0)
            .max(ranked[0] - self.dropoff)
            .max(ranked[self.limit_candidates.min(ranked.len()) - 1]);
        let kept: f64 = p.iter().filter(|&&x| x >= threshold).map(|&x| f64::from(x)).sum();
        let total: f64 = old.iter().map(|&(_, n)| f64::from(n)).sum();
        let mut weights = vec![0.0; moves.len()];
        for &(code, n) in old.iter().filter(|entry| entry.1 > 0) {
            let i = moves.iter().position(|&(m, _)| m == code).context("非合法な候補手")?;
            ensure!(weights[i] == 0.0, "重複する候補手");
            weights[i] = f64::from(n) / total;
        }
        for (w, x) in weights.iter_mut().zip(p) {
            *w *= 1.0 - self.alpha_p;
            if x >= threshold {
                *w += self.alpha_p * f64::from(x) / kept;
            }
        }
        let mut quotas: Vec<_> = moves
            .iter()
            .zip(weights)
            .map(|(&(m, _), w)| {
                let exact = w * f64::from(u16::MAX);
                (m, exact.floor() as u16, exact.fract())
            })
            .collect();
        let assigned: usize = quotas.iter().map(|q| usize::from(q.1)).sum();
        quotas.sort_unstable_by(|a, b| b.2.total_cmp(&a.2).then(a.0.cmp(&b.0)));
        for q in quotas.iter_mut().take(usize::from(u16::MAX) - assigned) {
            q.1 += 1;
        }
        quotas.sort_unstable_by_key(|q| q.0);
        Ok(quotas.into_iter().filter(|q| q.1 > 0).map(|(m, n, _)| (m, n)).collect())
    }
}

/// 入力順に対局を再生し、訪問数のある手だけを最大 batch_size 局面ずつ推論する。
pub fn relabel(
    mut input: impl Read,
    mut output: impl Write,
    mix: &Mix,
    batch_size: usize,
    mut evaluate: impl FnMut(&[Position], &mut Vec<f32>, &mut Vec<f32>) -> Result<()>,
) -> Result<()> {
    mix.validate()?;
    ensure!(batch_size > 0, "batch-size は正の整数");
    if !mix.needs_model() {
        std::io::copy(&mut input, &mut output)?;
        return Ok(());
    }
    let mut record = GameRecord::default();
    let mut positions = Vec::new();
    let mut values = Vec::new();
    let mut logits = Vec::new();
    let mut write_game = |header: GameHeader, record: &GameRecord| -> Result<()> {
        output.write_all(&header.hcp)?;
        output.write_all(&header.move_count.to_le_bytes())?;
        output.write_all(&[header.result | header.end_flags, header.game_info])?;
        let mut position = start_position(&header.hcp)?;
        let mut plies = record.plies();
        while plies.len() > 0 {
            positions.clear();
            let mut legal_labels = Vec::new();
            for (ply, candidates) in plies.clone().take(batch_size) {
                let mut legal = MoveList::new();
                generate_legal_all(&position, &mut legal);
                let selected = find_legal_move(&legal, ply.move16).context("非合法な実着手")?;
                if candidates.iter().any(|&(_, n)| n > 0) {
                    let side = position.side_to_move();
                    legal_labels.push(
                        legal
                            .iter()
                            .map(|&m| (move_to_hcpe_move16(m), make_move_label(m, side)))
                            .collect::<Vec<_>>(),
                    );
                    let mut snapshot = Position::new();
                    snapshot.set_sfen(&position.to_sfen())?;
                    positions.push(snapshot);
                }
                position.do_move(selected, position.gives_check(selected));
            }
            values.clear();
            logits.clear();
            if !positions.is_empty() {
                evaluate(&positions, &mut values, &mut logits)?;
            }
            ensure!(
                values.len() == positions.len()
                    && logits.len() == positions.len() * MAX_MOVE_LABEL_NUM,
                "推論出力の形状が不正です"
            );
            let mut row = 0;
            for (ply, mut candidates) in plies.by_ref().take(batch_size) {
                let mut eval = ply.eval;
                let mixed;
                if candidates.iter().any(|&(_, n)| n > 0) {
                    ensure!((0.0..=1.0).contains(&values[row]), "不正なモデル勝率");
                    eval = mix.eval(eval, values[row]);
                    if mix.alpha_p > 0.0 {
                        mixed = mix.policy(
                            &legal_labels[row],
                            &logits[row * MAX_MOVE_LABEL_NUM..][..MAX_MOVE_LABEL_NUM],
                            candidates,
                        )?;
                        candidates = &mixed;
                    }
                    row += 1;
                }
                output.write_all(&ply.move16.to_le_bytes())?;
                output.write_all(&eval.to_le_bytes())?;
                output.write_all(&u16::try_from(candidates.len())?.to_le_bytes())?;
                for &(m, n) in candidates {
                    output.write_all(&m.to_le_bytes())?;
                    output.write_all(&n.to_le_bytes())?;
                }
            }
        }
        Ok(())
    };
    for number in 1u64.. {
        let context = || format!("対局 {number}");
        let Some(header) = read_game(&mut input, &mut record).with_context(context)? else {
            break;
        };
        write_game(header, &record).with_context(context)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn model_only() -> Mix {
        Mix {
            alpha_p: 1.0,
            alpha_v: 1.0,
            eval_scale: 0.0013226,
            limit_candidates: 10,
            dropoff: 1.0,
            temperature: 1.0,
        }
    }

    #[test]
    fn mixed_evaluations_preserve_mate_scores_and_finite_range() {
        let mix = Mix {
            alpha_v: 0.5,
            ..model_only()
        };
        let steep = Mix {
            eval_scale: 1.0,
            ..mix
        };
        assert_eq!(steep.eval(1000, 1.0), 1001);
        assert_eq!(steep.eval(-1000, 0.0), -1001);
        for score in [30_000, -30_000, i16::MIN, i16::MAX] {
            assert_eq!(mix.eval(score, 0.5), score);
        }
        for (old, expected) in [(29_000, 29_524), (29_999, 29_999)] {
            assert_eq!(mix.eval(old, 1.0), expected);
            assert_eq!(mix.eval(-old, 0.0), -expected);
        }
    }

    #[test]
    fn dropoff_and_tied_remainders_use_probability_and_move_code() {
        let mix = Mix {
            dropoff: 0.1,
            ..model_only()
        };
        assert_eq!(
            mix.policy(&[(9, 0), (5, 1), (2, 2)], &[1.0, 0.0, 1.0], &[(5, 4)]).unwrap(),
            [(2, 32_768), (9, 32_767)]
        );
    }

    #[test]
    fn probability_floor_uses_the_reference_denominator() {
        let keep = 1.0_f32 / 593.5;
        let drop = 1.0_f32 / 595.0;
        let logits = [(1.0 - keep - drop).ln(), keep.ln(), drop.ln()];
        let votes = model_only().policy(&[(1, 0), (2, 1), (3, 2)], &logits, &[(3, 1)]).unwrap();
        assert_eq!(votes.iter().map(|&(m, _)| m).collect::<Vec<_>>(), [1, 2]);
        assert_eq!(votes.iter().map(|&(_, n)| u32::from(n)).sum::<u32>(), 65535);
    }

    #[test]
    fn ties_at_rank_and_single_move_survive_truncation() {
        let mix = Mix {
            limit_candidates: 2,
            ..model_only()
        };
        let votes = mix
            .policy(&[(1, 0), (2, 1), (3, 2), (4, 3)], &[1.0, 0.0, 0.0, -1.0], &[(4, 1)])
            .unwrap();
        assert_eq!(votes.iter().map(|&(m, _)| m).collect::<Vec<_>>(), [1, 2, 3]);
        assert_eq!(mix.policy(&[(4, 0)], &[-9.0], &[(4, 1)]).unwrap(), [(4, 65535)]);
    }

    #[test]
    fn intermediate_mix_uses_normalized_visits_and_win_probabilities() {
        let mix = Mix {
            alpha_p: 0.5,
            alpha_v: 0.5,
            dropoff: 0.0,
            ..model_only()
        };
        assert_eq!(
            mix.policy(&[(1, 0), (2, 1)], &[0.0, 1.0], &[(1, 13)]).unwrap(),
            [(1, 32768), (2, 32767)]
        );
        assert_eq!(mix.eval(0, 1.0), (3.0_f64.ln() / mix.eval_scale).round() as i16);
        assert_eq!(model_only().eval(0, 0.0), -29_999);
        assert_eq!(model_only().eval(0, 1.0), 29_999);
    }
}
