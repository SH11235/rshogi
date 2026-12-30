//! PSV の局面に ONNX モデルの方策を付け、1 手の HCPE3 対局を作る。

pub mod conversion;

use std::path::{Path, PathBuf};

use anyhow::{Context, Result, ensure};
use rayon::prelude::*;
use rshogi_core::{
    movegen::{MoveList, generate_legal_all},
    position::Position,
    types::Color,
};
use rshogi_dl::{
    features::{MAX_MOVE_LABEL_NUM, make_move_label},
    onnx::ModelEvaluator,
};
use serde::Serialize;

use crate::{
    hcpe3::{GameHeader, MAX_LEGAL_MOVES},
    king_zone::EnteredClass,
    packed_sfen::{
        PackedSfenValue, hcpe_move16_to_psv, move_to_hcpe_move16, pack_hcp_from_parts,
        psv_move16_to_hcpe, stm_result_to_hcpe, unpack_sfen_to_parts_checked,
    },
    psv_score::ScoreLabel,
};

/// 展開済みの局面に対応する PSV のラベルと入力行番号。
pub struct PsvTarget {
    hcp: [u8; 32],
    played: Option<(u16, MoveSource)>,
    eval: i16,
    result: u8,
    padding: u8,
    row_number: u64,
}

impl PsvTarget {
    /// PSV の選択済み score 列。
    pub fn score(&self) -> i16 {
        self.eval
    }
}

/// PSV を展開する。dual-label の実着手は、指定された場合に同じ行の通常 PSV から取る。
pub fn decode_row(
    position: &mut Position,
    row_number: u64,
    row: PackedSfenValue,
    score_label: ScoreLabel,
    original: Option<PackedSfenValue>,
) -> Result<PsvTarget> {
    decode(position, row_number, row, score_label, original)
        .with_context(|| format!("PSV 行 {row_number}"))
}

fn decode(
    position: &mut Position,
    row_number: u64,
    row: PackedSfenValue,
    score_label: ScoreLabel,
    original: Option<PackedSfenValue>,
) -> Result<PsvTarget> {
    ensure!(matches!(row.game_result, -1..=1), "不正な game_result: {}", row.game_result);
    let eval = score_label.score(row)?;
    let (raw_move, source) = if let Some(original) = original.filter(|_| score_label.is_dual()) {
        ensure!(
            (row.sfen, row.game_ply, row.game_result)
                == (original.sfen, original.game_ply, original.game_result),
            "通常 PSV と dual-label PSV の局面、手数または勝敗が一致しません"
        );
        (original.move16, MoveSource::MovesPsv)
    } else if score_label.is_dual() {
        (0, MoveSource::PolicyTop1)
    } else {
        (row.move16, MoveSource::Psv)
    };
    let played = if raw_move == 0 {
        None
    } else {
        let move16 = psv_move16_to_hcpe(raw_move);
        ensure!(
            move16 != 0 && hcpe_move16_to_psv(move16) == raw_move,
            "不正な実着手: move16={raw_move:#06x}"
        );
        Some((move16, source))
    };
    let parts = unpack_sfen_to_parts_checked(&row.sfen)
        .map_err(anyhow::Error::msg)
        .context("PSV 局面を展開できません")?;
    position.set_from_parts(&parts.board, &parts.hands, parts.side_to_move)?;
    // 引き分けまでの手数を入力に持つモデルのために PSV の手数を戻す。
    position.set_game_ply(i32::from(row.game_ply))?;
    Ok(PsvTarget {
        hcp: pack_hcp_from_parts(&parts),
        played,
        eval,
        result: stm_result_to_hcpe(row.game_result, parts.side_to_move),
        padding: row.padding,
        row_number,
    })
}

/// モデルを切り替える条件。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum Condition {
    Padding(u8),
    Entered(EnteredClass),
}

impl Condition {
    fn matches(self, position: &Position, target: &PsvTarget) -> bool {
        match self {
            Self::Padding(byte) => target.padding == byte,
            Self::Entered(class) => EnteredClass::of(position) == class,
        }
    }
}

/// 条件と読み込むモデルの組。
#[derive(Clone, Debug, Serialize)]
pub struct Route {
    pub condition: Condition,
    pub model: PathBuf,
}

/// 1 手の HCPE3 対局。候補手はモデルの順位順。
pub struct PolicyGame {
    pub header: GameHeader,
    pub move16: u16,
    pub move_source: MoveSource,
    pub eval: i16,
    pub candidates: Vec<(u16, u16)>,
}

/// HCPE3 に記録した着手の取得元。
#[derive(Clone, Copy)]
pub enum MoveSource {
    Psv,
    MovesPsv,
    PolicyTop1,
}

/// モデル別の推論と HCPE3 レコード生成に使う領域。
pub struct PolicyLabeler {
    top_k: usize,
    temperature: f64,
    batch_size: usize,
    models: Vec<ModelEvaluator>,
    routes: Vec<(Condition, usize)>,
    model_rows: Vec<Vec<usize>>,
    route_counts: Vec<u64>,
    selected_routes: Vec<usize>,
    values: Vec<f32>,
    logits: Vec<f32>,
    parallel_legal: bool,
    legal_moves: Vec<MoveList>,
    ranked: Vec<(u16, f32)>,
    games: Vec<PolicyGame>,
}

impl PolicyLabeler {
    /// モデルパスごとに一度だけ `load` を呼ぶ。同じモデルには同じパスを渡す。
    /// `batch_size` は各モデルの設定上限以下にする。
    pub fn new(
        default_model: &Path,
        routes: &[Route],
        batch_size: usize,
        top_k: usize,
        temperature: f64,
        mut load: impl FnMut(&Path) -> Result<ModelEvaluator>,
    ) -> Result<Self> {
        ensure!(batch_size > 0, "batch-size は正の整数");
        ensure!((1..=MAX_LEGAL_MOVES).contains(&top_k), "top-k は 1〜{MAX_LEGAL_MOVES}");
        ensure!(temperature.is_finite() && temperature > 0.0, "temperature は正の有限値");

        let mut model_ids = std::collections::HashMap::new();
        let mut models = Vec::new();
        let mut model_index = |path: &Path| -> Result<usize> {
            if let Some(&index) = model_ids.get(path) {
                return Ok(index);
            }
            let index = models.len();
            models.push(load(path).with_context(|| format!("モデル {}", path.display()))?);
            model_ids.insert(path.to_owned(), index);
            Ok(index)
        };
        model_index(default_model)?;
        let routes = routes
            .iter()
            .map(|route| Ok((route.condition, model_index(&route.model)?)))
            .collect::<Result<Vec<_>>>()?;
        Ok(Self {
            top_k,
            temperature,
            batch_size,
            model_rows: vec![Vec::new(); models.len()],
            route_counts: vec![0; routes.len() + 1],
            selected_routes: Vec::new(),
            models,
            routes,
            values: Vec::new(),
            logits: Vec::new(),
            parallel_legal: false,
            legal_moves: Vec::new(),
            ranked: Vec::with_capacity(MAX_LEGAL_MOVES),
            games: Vec::new(),
        })
    }

    /// 合法手の列挙だけを並列化する。検査、振り分け、モデルへの入力は元の行順を保つ。
    pub fn set_parallel_legal(&mut self, enabled: bool) {
        self.parallel_legal = enabled;
    }

    /// 既定モデルと各ルート（指定順）の累積出力行数を返す。
    pub fn counts(&self) -> (u64, &[u64]) {
        (self.route_counts[0], &self.route_counts[1..])
    }

    /// 最初に一致した条件で振り分け、入力順に対局と合法手を返す。合法手がない局面は `None`。
    /// 結果の領域は次の呼び出しで再利用する。
    pub fn label_batch(
        &mut self,
        positions: &[Position],
        targets: &[PsvTarget],
    ) -> Result<impl ExactSizeIterator<Item = Option<(&PolicyGame, &MoveList)>>> {
        ensure!(positions.len() == targets.len(), "局面と PSV ラベルの数が一致しません");
        for rows in &mut self.model_rows {
            rows.clear();
        }
        self.selected_routes.clear();
        if self.legal_moves.len() < positions.len() {
            self.legal_moves.resize_with(positions.len(), MoveList::new);
        }
        if self.parallel_legal {
            self.legal_moves[..positions.len()]
                .par_iter_mut()
                .zip(positions.par_iter())
                .for_each(|(legal, position)| {
                    legal.set_len(0);
                    generate_legal_all(position, legal);
                });
        }
        for (index, (position, target)) in positions.iter().zip(targets).enumerate() {
            let legal = &mut self.legal_moves[index];
            if !self.parallel_legal {
                legal.set_len(0);
                generate_legal_all(position, legal);
            }
            if let Some((played, _)) = target.played {
                ensure!(
                    legal.iter().any(|&mv| move_to_hcpe_move16(mv) == played),
                    "PSV 行 {}: 実着手が非合法です (HCPE3 move16={played:#06x})",
                    target.row_number
                );
            }
            if legal.is_empty() {
                continue;
            }
            let (route_slot, model) = self
                .routes
                .iter()
                .enumerate()
                .find(|(_, (condition, _))| condition.matches(position, target))
                .map_or((0, 0), |(route, &(_, model))| (route + 1, model));
            self.model_rows[model].push(index);
            self.selected_routes.push(route_slot);
        }
        while self.games.len() < positions.len() {
            self.games.push(PolicyGame {
                header: GameHeader {
                    hcp: [0; 32],
                    move_count: 1,
                    result: 0,
                    end_flags: 0,
                    game_info: 0,
                },
                move16: 0,
                move_source: MoveSource::PolicyTop1,
                eval: 0,
                candidates: Vec::with_capacity(self.top_k),
            });
        }
        for (model, rows) in self.models.iter_mut().zip(&self.model_rows) {
            for batch in rows.chunks(self.batch_size) {
                let first_row = targets[batch[0]].row_number;
                self.values.clear();
                self.logits.clear();
                model
                    .evaluate_with_policy_iter(
                        batch.par_iter().map(|&index| &positions[index]),
                        &mut self.values,
                        &mut self.logits,
                    )
                    .with_context(|| format!("PSV 行 {first_row} を先頭とするバッチ推論"))?;
                let (policies, tail) = self.logits.as_chunks::<MAX_MOVE_LABEL_NUM>();
                ensure!(
                    tail.is_empty() && policies.len() == batch.len(),
                    "PSV 行 {first_row} を先頭とするバッチの方策出力形状が不正です"
                );
                for (&index, logits) in batch.iter().zip(policies) {
                    let target = &targets[index];
                    let game = &mut self.games[index];
                    rank_candidates(
                        &self.legal_moves[index],
                        positions[index].side_to_move(),
                        logits,
                        self.top_k,
                        self.temperature,
                        &mut self.ranked,
                        &mut game.candidates,
                    )
                    .with_context(|| format!("PSV 行 {}", target.row_number))?;
                    game.header.hcp = target.hcp;
                    game.header.result = target.result;
                    let (move16, source) =
                        target.played.unwrap_or((game.candidates[0].0, MoveSource::PolicyTop1));
                    game.move16 = move16;
                    game.move_source = source;
                    game.eval = target.eval;
                }
            }
        }
        for &route in &self.selected_routes {
            self.route_counts[route] += 1;
        }
        Ok(self.games[..positions.len()]
            .iter()
            .zip(&self.legal_moves)
            .map(|(game, legal)| (!legal.is_empty()).then_some((game, legal))))
    }
}

fn rank_candidates(
    legal: &MoveList,
    side: Color,
    logits: &[f32; MAX_MOVE_LABEL_NUM],
    top_k: usize,
    temperature: f64,
    ranked: &mut Vec<(u16, f32)>,
    candidates: &mut Vec<(u16, u16)>,
) -> Result<()> {
    ranked.clear();
    ranked.extend(
        legal
            .iter()
            .map(|&mv| (move_to_hcpe_move16(mv), logits[make_move_label(mv, side)])),
    );
    ensure!(
        ranked.iter().all(|&(_, logit)| logit.is_finite()),
        "合法手の方策ロジットが非有限です"
    );
    let rank = |a: &(u16, f32), b: &(u16, f32)| {
        b.1.partial_cmp(&a.1).unwrap_or(std::cmp::Ordering::Equal).then(a.0.cmp(&b.0))
    };
    if ranked.len() > top_k {
        ranked.select_nth_unstable_by(top_k, rank);
        ranked.truncate(top_k);
    }
    ranked.sort_unstable_by(rank);
    let max = f64::from(ranked[0].1);
    candidates.clear();
    // 合法手 softmax の最大確率を u16::MAX に合わせると、共通の分母が相殺される。
    candidates.extend(ranked.iter().map(|&(code, logit)| {
        let ratio = ((f64::from(logit) - max) / temperature).exp();
        let visits = (ratio * f64::from(u16::MAX)).round().max(1.0) as u16;
        (code, visits)
    }));
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ranks_only_legal_moves_and_keeps_a_visit_after_underflow() -> Result<()> {
        let mut position = Position::new();
        position.set_sfen("8k/9/4P4/9/9/9/9/9/4K4 b - 1")?;
        let mut legal = MoveList::new();
        generate_legal_all(&position, &mut legal);
        let side = position.side_to_move();
        let mut logits = [f32::NAN; MAX_MOVE_LABEL_NUM];
        for &mv in &legal {
            logits[make_move_label(mv, side)] = -1000.0;
        }
        let best = legal.iter().copied().find(|mv| mv.is_promote()).unwrap();
        logits[make_move_label(best, side)] = 0.0;
        let mut ranked = Vec::new();
        let mut candidates = Vec::new();
        rank_candidates(&legal, side, &logits, 3, 0.001, &mut ranked, &mut candidates)?;
        let mut remaining: Vec<_> = legal
            .iter()
            .copied()
            .filter(|&mv| mv != best)
            .map(move_to_hcpe_move16)
            .collect();
        remaining.sort_unstable();
        assert_eq!(
            candidates,
            [
                (move_to_hcpe_move16(best), u16::MAX),
                (remaining[0], 1),
                (remaining[1], 1)
            ]
        );
        Ok(())
    }
}
