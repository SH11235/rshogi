use super::*;

/// 根付近の候補をおおむね一度で収める初期容量。
pub(super) const INITIAL_CANDIDATES: usize = MAX_MOVES * 4;

/// 先読みで下りる候補の辺。選択の点数と、その辺に次の候補を超えるまで割り当てる訪問数の見積もりに使う値を持つ。
#[derive(Clone, Copy)]
pub(in crate::parallel) struct Candidate {
    score: f32,
    q: f32,
    weight: f32,
    started: f32,
    index: u16,
}

impl<'tree> WorkerRun<'tree, '_> {
    /// 空いた行を、選択の点数が高い順に下りて見つけた未評価の局面で埋める。
    /// 訪問の予約・節点の追加・統計の更新はせず、結果はキャッシュへの登録だけに使う。
    pub(super) fn prefetch(&mut self, run: &Run<'tree, '_>, end: usize) -> Result<()> {
        let packet = self.batch.workspace.packet.as_ref().expect("collected batch");
        let start = packet.batch().inputs.len();
        let rows = end.saturating_sub(start);
        if rows == 0 || run.expired() || run.memory_limit.load(Relaxed) {
            return Ok(());
        }
        self.prefetch.clear();
        let result = self.prefetch_node(run, run.root, rows, 0);
        self.prefetch.clear();
        let packet = self.batch.workspace.packet.as_mut().expect("collected batch");
        let added = packet.batch().inputs.len() - start;
        debug_assert!(added <= rows);
        packet.prefetched = added;
        self.prefetched_rows += added as u64;
        result.map(|_| ())
    }

    fn prefetch_node(
        &mut self,
        run: &Run<'tree, '_>,
        node: &'tree SharedNode,
        budget: usize,
        depth: usize,
    ) -> Result<usize> {
        if budget == 0 || depth == run.config.max_depth {
            return Ok(0);
        }
        let base = self.prefetch.len();
        if !self.score_edges(run, node, budget) {
            return Ok(0);
        }
        let end = self.prefetch.len();
        self.prefetch[base..end].sort_unstable_by(|a, b| b.score.total_cmp(&a.score));
        let edges = node.edges();
        let mut remaining = budget;
        let mut share = budget;
        let mut spent = 0;
        for i in base..end {
            if remaining == 0 || run.expired() {
                break;
            }
            let candidate = self.prefetch[i];
            // 点数が次の候補を下回るまでに受ける訪問数を割り当てる。最後の候補は直前と同じ割り当てを使う。
            if i + 1 < end {
                let next = self.prefetch[i + 1];
                share = if next.score > candidate.q {
                    let visits = candidate.weight / (next.score - candidate.q) - candidate.started;
                    remaining.min(visits.max(0.0) as usize + 1)
                } else {
                    remaining
                };
            }
            let share = share.min(remaining);
            let index = usize::from(candidate.index);
            let child = node.child(index);
            let expanded = match child.map(SharedNode::state) {
                Some(state) if state.outcome.is_some() => continue,
                Some(state) => match state.stage {
                    Stage::Pending => continue,
                    Stage::Expanded => true,
                    Stage::Fresh => false,
                },
                None => false,
            };
            let mv = edges[index].mv();
            self.pos.do_move(mv, self.pos.gives_check(mv));
            let used = if expanded {
                self.prefetch_node(run, child.expect("expanded child"), share, depth + 1)
            } else {
                self.prefetch_leaf(run)
            };
            self.pos.undo_move(mv);
            let used = used?;
            remaining -= used;
            spent += used;
        }
        self.prefetch.truncate(base);
        Ok(spent)
    }

    /// 選択と同じ式で点数を付けた候補を積む。展開済みでない・結果が確定した節点では積まずに false を返す。
    fn score_edges(
        &mut self,
        run: &Run<'tree, '_>,
        node: &'tree SharedNode,
        budget: usize,
    ) -> bool {
        let config = run.config;
        let metadata = node.lock(&self.waits);
        let state = node.state();
        if state.outcome.is_some() || state.stage != Stage::Expanded {
            return false;
        }
        let edges = node.edges();
        let (visits, sum) = node.stats.read();
        let parent_visits = visits + u64::from(node.stats.pending.load(Relaxed));
        let non_root = usize::from(!ptr::eq(node, run.root));
        let scale = config.puct_scale(
            non_root,
            parent_visits,
            visits,
            sum,
            (config.stdev_scale > 0.0).then(|| node.squares()),
        );
        let touched_end = usize::from(metadata.touched_end).min(edges.len());
        let mass = match config.fpu_mode {
            FpuMode::Fixed => 0.0,
            FpuMode::Cumulative => metadata.selected_prior,
            FpuMode::Visited => edges[..touched_end]
                .iter()
                .filter(|edge| edge.visits() > 0)
                .map(SharedEdge::prior)
                .sum(),
        };
        let fpu = config
            .fpu_value(non_root, visits, parent_visits, sum, metadata.static_value, mass)
            .min(1.0);
        drop(metadata);
        let virtual_loss = config.uses_virtual_loss();
        for (index, edge) in edges[..touched_end].iter().enumerate() {
            let pending = edge.pending.load(Relaxed);
            let visits = edge.visits();
            let q = if visits == 0 {
                if virtual_loss && pending != 0 {
                    0.0
                } else {
                    fpu
                }
            } else {
                let count = visits as f64
                    + if virtual_loss {
                        f64::from(pending)
                    } else {
                        0.0
                    };
                (edge.sum().min(visits as f64) / count) as f32
            }
            .min(1.0);
            self.push_candidate(q, scale, edge.prior(), visits as f32 + pending as f32, index);
        }
        // 未選択の辺は prior の降順に並び、点数も同じ順になる。1 辺で少なくとも 1 行を使うので予算分だけ積む。
        let untouched = (edges.len() - touched_end).min(budget);
        for (index, edge) in edges.iter().enumerate().skip(touched_end).take(untouched) {
            self.push_candidate(fpu, scale, edge.prior(), 0.0, index);
        }
        true
    }

    fn push_candidate(&mut self, q: f32, scale: f32, prior: f32, started: f32, index: usize) {
        let weight = scale * prior;
        self.prefetch.push(Candidate {
            score: q + weight / (1.0 + started),
            q,
            weight,
            started,
            index: index as u16,
        });
    }

    /// 今の局面をキャッシュに無ければ推論の行に加える。使った予算 (0 か 1) を返す。
    fn prefetch_leaf(&mut self, run: &Run<'tree, '_>) -> Result<usize> {
        let mut legal = MoveList::new();
        if run.config.generate_all_legal_moves {
            generate_legal_all(self.pos, &mut legal);
        } else {
            generate_legal(self.pos, &mut legal);
        }
        if legal.is_empty() {
            return Ok(0);
        }
        let count = legal.len();
        let packet = self.batch.workspace.packet.as_mut().expect("collecting batch");
        let input = packet.batch().inputs.len();
        let labels = &mut packet.labels[input * MAX_MOVES..(input + 1) * MAX_MOVES];
        for (label, &mv) in labels.iter_mut().zip(legal.iter()) {
            *label = make_move_label(mv, self.pos.side_to_move());
        }
        if let Some(end) = labels.get_mut(count) {
            *end = LegalLabels::END;
        }
        let batch = packet.batch.as_mut().expect("worker inference buffer");
        batch.inputs.push(self.pos)?;
        let encoded = batch.inputs.view().row(input).expect("prefetched input");
        if run.cache.contains(encoded, &labels[..count])? {
            batch.inputs.truncate(input);
        }
        Ok(1)
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering::Relaxed};

    use rshogi_dl::cache::{CachedEvaluator, PolicyStorage};
    use rshogi_dl::features::MAX_MOVE_LABEL_NUM;
    use rshogi_dl::inference::InferenceSlots;
    use rshogi_dl::{EncodedBatch, Evaluator, InputFormat};

    use crate::*;

    /// 局面ごとに決まった value と policy を返し、受け取った batch の最大幅を記録する。
    #[derive(Clone, Default)]
    struct Hashed {
        max_batch: Arc<AtomicUsize>,
    }

    impl Evaluator for Hashed {
        fn input_format(&self) -> Option<InputFormat> {
            Some(InputFormat::StmTokensV1)
        }

        fn encoded_batch_capacity(&self) -> Option<usize> {
            Some(8)
        }

        fn evaluate(&mut self, _: &Position, _: &mut [f32]) -> Result<f32> {
            anyhow::bail!("unexpected scalar inference")
        }

        fn evaluate_encoded_batch(
            &mut self,
            batch: EncodedBatch<'_>,
            values: &mut [f32],
            logits: &mut [f32],
        ) -> Result<()> {
            self.max_batch.fetch_max(batch.len(), Relaxed);
            for (row, (value, logits)) in values
                .iter_mut()
                .zip(logits.as_chunks_mut::<MAX_MOVE_LABEL_NUM>().0)
                .enumerate()
            {
                let tokens = batch.row(row).and_then(|input| input.tokens()).expect("tokens");
                let seed = tokens.iter().fold(0x811c_9dc5u32, |seed, &token| {
                    (seed ^ u32::from(token)).wrapping_mul(0x0100_0193)
                });
                for (label, logit) in logits.iter_mut().enumerate() {
                    let bits = (label as u32 ^ seed).wrapping_mul(0x85eb_ca6b);
                    *logit = ((bits ^ (bits >> 16)) & 255) as f32 / 64.0;
                }
                *value = 0.3 + (seed % 101) as f32 * 0.004;
            }
            Ok(())
        }
    }

    fn startpos() -> Result<(Position, History)> {
        let mut pos = Position::new();
        pos.set_sfen(rshogi_core::position::SFEN_HIRATE)?;
        let history = History::new(&pos);
        Ok((pos, history))
    }

    fn base() -> Config {
        Config {
            threads: 2,
            batch_size: 8,
            tree_memory_mb: 4,
            virtual_loss: true,
            ..Config::default()
        }
    }

    fn fixed(visits: u64) -> Limits {
        Limits { visits, time: None }
    }

    fn one_worker(config: Config) -> Result<Search> {
        let mut search = Search::new(config)?;
        search.config.threads = 1;
        Ok(search)
    }

    #[test]
    fn prefetch_hits_the_cache_without_changing_the_tree() -> Result<()> {
        let (mut pos, mut history) = startpos()?;
        for (worker_batches, storage) in [
            (1, PolicyStorage::FullPolicy),
            (2, PolicyStorage::FullPolicy),
            (1, PolicyStorage::LegalMoves),
        ] {
            let mut plain = one_worker(Config {
                worker_batches,
                batch_size: 4,
                ..base()
            })?;
            let mut prefetching = one_worker(Config {
                worker_batches,
                prefetch_rows: 4,
                ..base()
            })?;
            let plain_backend = Hashed::default();
            let prefetch_backend = Hashed::default();
            let mut a = CachedEvaluator::with_storage(
                InferenceSlots::new(2, {
                    let backend = plain_backend.clone();
                    move || Ok(backend.clone())
                })?,
                8,
                storage,
            )?;
            let mut b = CachedEvaluator::with_storage(
                InferenceSlots::new(2, {
                    let backend = prefetch_backend.clone();
                    move || Ok(backend.clone())
                })?,
                8,
                storage,
            )?;
            let stop = AtomicBool::new(false);
            let mut prefetched = 0;
            for visits in [64, 400] {
                let left = plain.run(&mut pos, &mut history, &mut a, fixed(visits), &stop)?;
                let right =
                    prefetching.run(&mut pos, &mut history, &mut b, fixed(visits), &stop)?;
                assert_eq!(left.visits, visits);
                assert_eq!(left.best_move, right.best_move);
                assert_eq!(left.value.to_bits(), right.value.to_bits());
                assert_eq!(left.pv, right.pv);
                assert_eq!(left.visits, right.visits);
                assert_eq!(left.evaluations, right.evaluations);
                assert_eq!(
                    plain.root_move_visits().collect::<Vec<_>>(),
                    prefetching.root_move_visits().collect::<Vec<_>>()
                );
                assert_eq!(plain.parallel_stats().prefetched_rows, 0);
                prefetched += prefetching.parallel_stats().prefetched_rows;
                assert!(history.matches(&pos));
            }
            assert!(prefetched > 0);
            assert!(prefetch_backend.max_batch.load(Relaxed) > 4);
            assert!(plain_backend.max_batch.load(Relaxed) <= 4);
            // 木が同じなので葉の要求も同じ。先読みで登録した局面に後から来た分だけ命中が増え、推論した葉が減る。
            let (plain_stats, prefetch_stats) = (a.stats(), b.stats());
            assert_eq!(plain_stats.requests, prefetch_stats.requests);
            assert!(prefetch_stats.hits > plain_stats.hits);
            assert_eq!(
                b.nn_positions() - prefetched,
                prefetch_stats.requests - prefetch_stats.hits
            );
        }
        Ok(())
    }

    #[test]
    fn prefetch_keeps_visit_limits_with_shared_workers() -> Result<()> {
        for (threads, worker_batches) in [(2, 1), (2, 2), (4, 1), (4, 2)] {
            let (mut pos, mut history) = startpos()?;
            let mut search = Search::new(Config {
                threads,
                worker_batches,
                prefetch_rows: 3,
                discard_pending_leaf_collisions: worker_batches == 2,
                ..base()
            })?;
            let backend = Hashed::default();
            let mut evaluator = CachedEvaluator::new(
                InferenceSlots::new(2, {
                    let backend = backend.clone();
                    move || Ok(backend.clone())
                })?,
                8,
            )?;
            for visits in [1, 2, 9, 129, 500] {
                let result = search.run(
                    &mut pos,
                    &mut history,
                    &mut evaluator,
                    fixed(visits),
                    &AtomicBool::new(false),
                )?;
                assert_eq!(result.visits, visits);
                assert_eq!(search.root_move_visits().map(|(_, v)| v).sum::<u64>(), visits - 1);
                assert!(history.matches(&pos));
            }
            assert!(backend.max_batch.load(Relaxed) <= 8);
        }
        Ok(())
    }

    #[test]
    fn prefetch_does_nothing_without_a_cache() -> Result<()> {
        let (mut pos, mut history) = startpos()?;
        let mut search = Search::new(Config {
            prefetch_rows: 4,
            ..base()
        })?;
        let backend = Hashed::default();
        let mut slots = InferenceSlots::new(2, {
            let backend = backend.clone();
            move || Ok(backend.clone())
        })?;
        let result =
            search.run(&mut pos, &mut history, &mut slots, fixed(200), &AtomicBool::new(false))?;
        assert_eq!(result.visits, 200);
        assert_eq!(search.parallel_stats().prefetched_rows, 0);
        // 先読みしないときは葉の収集幅も batch の全幅のまま。
        assert_eq!(backend.max_batch.load(Relaxed), 8);
        Ok(())
    }

    #[test]
    fn prefetch_requires_shared_workers_and_a_leaf_row() {
        let error = |config| Search::new(config).err().map(|error| error.to_string());
        assert_eq!(
            error(Config {
                threads: 1,
                prefetch_rows: 1,
                ..base()
            })
            .as_deref(),
            Some("PrefetchRows requires UCT_Threads > 1")
        );
        assert_eq!(
            error(Config {
                prefetch_rows: 8,
                ..base()
            })
            .as_deref(),
            Some("PrefetchRows must be less than DNN_Batch_Size")
        );
        assert!(
            Search::new(Config {
                prefetch_rows: 7,
                ..base()
            })
            .is_ok()
        );
    }
}
