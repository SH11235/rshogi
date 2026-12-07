use std::time::{Duration, Instant};

use super::{DrawValueMode, HandRepetitionMode, History, Search, TerminalScope};
use rshogi_core::types::Move;

pub(super) fn check_interrupt(
    index: usize,
    interrupt: &impl Fn() -> Result<(), Discard>,
) -> Result<(), Discard> {
    if index.is_multiple_of(256) {
        interrupt()
    } else {
        Ok(())
    }
}

// 固定幅の添字を各桁で安定に分配し、残す節点だけを元の格納順に並べる。
pub(super) fn order_indices(
    indices: &mut Vec<usize>,
    scratch: &mut Vec<usize>,
    upper: usize,
    mut key: impl FnMut(usize) -> usize,
    interrupt: &impl Fn() -> Result<(), Discard>,
) -> Result<(), Discard> {
    for shift in (0..usize::BITS - upper.leading_zeros()).step_by(8) {
        let mut digit = |i| (key(i) >> shift) & 255;
        let mut offsets = [0usize; 256];
        for (n, &i) in indices.iter().enumerate() {
            check_interrupt(n, interrupt)?;
            offsets[digit(i)] += 1;
        }
        let mut offset = 0;
        for count in &mut offsets {
            let next = offset + *count;
            *count = offset;
            offset = next;
        }
        for (n, &i) in indices.iter().enumerate() {
            check_interrupt(n, interrupt)?;
            let slot = &mut offsets[digit(i)];
            scratch[*slot] = i;
            *slot += 1;
        }
        std::mem::swap(indices, scratch);
    }
    Ok(())
}

#[derive(Default)]
pub(super) struct Counts {
    generation: u64,
    history: u64,
    missing_child: u64,
    repetition_options: u64,
    repetition_result: u64,
    copy_limit: u64,
    capacity: u64,
    allocation: u64,
    time: u64,
    stop: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Discard {
    Generation,
    History,
    MissingChild,
    RepetitionOptions,
    RepetitionResult,
    CopyLimit,
    Capacity,
    Allocation,
    Time,
    Stop,
    CompactionInterrupted,
}

impl Search {
    /// 次の探索で同じ世代の木を利用する。評価器・推論設定・対局が替わるたびに世代を更新する。
    pub fn reuse_for_next_run(&mut self, generation: u64) {
        self.next_generation = Some(generation);
    }

    /// 今回継承した訪問数と、この探索器で木を破棄した理由別の累計を返す。
    pub fn reuse_diagnostics(&self) -> String {
        let counts = &self.reuse_counts;
        let mut diagnostics = format!(
            "inherited_visits={} discard_generation={} discard_history={} discard_missing_child={} discard_repetition_options={} discard_repetition_result={} discard_copy_limit={} discard_capacity={} discard_allocation={} discard_time={} discard_stop={}",
            self.inherited_visits,
            counts.generation,
            counts.history,
            counts.missing_child,
            counts.repetition_options,
            counts.repetition_result,
            counts.copy_limit,
            counts.capacity,
            counts.allocation,
            counts.time,
            counts.stop
        );
        if let Some(tree) = &self.shared_tree {
            use std::fmt::Write;
            let (nodes, edges) = tree.start_space;
            let compaction_us = tree.start_compaction.map_or(0, |elapsed| elapsed.as_micros());
            write!(
                diagnostics,
                " start_free_nodes={nodes} start_free_edges={edges} start_compactions={} start_compaction_us={compaction_us}",
                u8::from(tree.start_compaction.is_some())
            )
            .expect("writing to String");
        }
        diagnostics
    }

    pub(super) fn remember_edge_visits(&mut self) -> bool {
        let root = self.view().root_node();
        if self.inherited_edge_visits.try_reserve(root.edge_count).is_err() {
            self.reuse_counts.allocation += 1;
            return false;
        }
        let range = root.first_edge..root.first_edge + root.edge_count;
        if let Some(tree) = &self.shared_tree {
            self.inherited_edge_visits.extend(range.map(|i| tree.snapshot_edge(i).visits));
        } else {
            self.inherited_edge_visits
                .extend(self.edges[range].iter().map(|edge| edge.visits));
        }
        true
    }

    /// 着手後の共有木を詰め直す。中断時は、書き換え前なら旧木を保持し、書き換え中なら区画を解放する。
    pub fn compact_shared_tree_after_move_until(
        &mut self,
        history: &History,
        generation: u64,
        cancelled: impl Fn() -> bool,
    ) {
        if self.shared_tree.is_none() || cancelled() {
            return;
        }
        let previous = self.previous_root.take();
        let result = previous.as_ref().map(|old| {
            self.restore_root(old, generation, history, true, || {
                if cancelled() {
                    Err(Discard::Stop)
                } else {
                    Ok(())
                }
            })
        });
        match result {
            Some(Err(Discard::Stop)) => {
                self.previous_root = previous;
            }
            Some(Err(Discard::CompactionInterrupted)) => {
                self.count_reuse_discard(Discard::CompactionInterrupted);
                self.clear_shared_tree();
            }
            result => {
                self.inherited_edge_visits.clear();
                if result == Some(Ok(())) && self.remember_edge_visits() {
                    self.previous_root = Some((generation, history.clone()));
                    self.inherited_visits = self.view().root_node().visits;
                } else {
                    if let Some(Err(reason)) = result {
                        self.count_reuse_discard(reason);
                    }
                    self.shared_tree.as_mut().expect("shared tree").reset();
                    self.inherited_visits = 0;
                }
            }
        }
    }

    /// 通常探索の増加履歴から、次の共有木探索に必要な区画を初期化する。
    /// 現在の木を引き継ぐ場合は `reuse` を指定する。中断時は共有木を解放する。
    /// 戻り値は初期化したバイト数と確保に要した時間。
    pub fn prepare_shared_tree_for_next_search(
        &mut self,
        reuse: bool,
        cancelled: impl Fn() -> bool,
    ) -> (usize, Duration) {
        self.prepare_shared_tree_for_next_search_until(reuse, || false, cancelled)
    }

    /// 通常探索の増加履歴から、次の共有木探索に必要な区画を初期化する。
    /// 現在の木を引き継ぐ場合は `reuse` を指定する。中断時は確保済みの区画を保持する。
    /// 対局境界などで `discarded` が真になった場合は共有木を解放する。
    /// 戻り値は初期化したバイト数と確保に要した時間。
    pub fn prepare_shared_tree_for_next_search_until(
        &mut self,
        reuse: bool,
        interrupted: impl Fn() -> bool,
        discarded: impl Fn() -> bool,
    ) -> (usize, Duration) {
        let Some(tree) = &self.shared_tree else {
            return (0, Duration::ZERO);
        };
        let before = tree.prepared_bytes();
        let start = Instant::now();
        tree.prepare_next_search(reuse, &|| discarded() || interrupted());
        let result = (tree.prepared_bytes() - before, start.elapsed());
        if discarded() {
            self.clear_shared_tree();
        }
        result
    }

    /// 共有木を空にし、以前の対局の節点と辺を解放する。
    pub fn clear_shared_tree(&mut self) {
        if let Some(tree) = &mut self.shared_tree {
            tree.release();
            self.previous_root = None;
            self.inherited_edge_visits.clear();
            self.inherited_visits = 0;
        }
    }

    pub(super) fn restore_root(
        &mut self,
        (old_generation, old_history): &(u64, History),
        generation: u64,
        history: &History,
        compact_shared: bool,
        interrupt: impl Fn() -> Result<(), Discard>,
    ) -> Result<(), Discard> {
        let move_path_subtree_reuse = self.config.move_path_subtree_reuse;
        let root_dependent_repetition = !self.config.history_window_repetition
            && (self.config.twofold_repetition
                || self.config.hand_repetition != HandRepetitionMode::Disabled);
        let root_dependent_draw = self.config.draw_value_mode == DrawValueMode::Root
            || (!move_path_subtree_reuse && self.config.draw_value_mode == DrawValueMode::Mover);
        if *old_generation != generation {
            Err(Discard::Generation)
        } else if root_dependent_repetition || root_dependent_draw {
            Err(Discard::RepetitionOptions)
        } else if let Some(moves) = history.moves_after(old_history) {
            self.retain_line(moves, compact_shared, interrupt)
        } else {
            Err(Discard::History)
        }
    }

    pub(super) fn count_reuse_discard(&mut self, reason: Discard) {
        let count = match reason {
            Discard::Generation => &mut self.reuse_counts.generation,
            Discard::History => &mut self.reuse_counts.history,
            Discard::MissingChild => &mut self.reuse_counts.missing_child,
            Discard::RepetitionOptions => &mut self.reuse_counts.repetition_options,
            Discard::RepetitionResult => &mut self.reuse_counts.repetition_result,
            Discard::CopyLimit => &mut self.reuse_counts.copy_limit,
            Discard::Capacity => &mut self.reuse_counts.capacity,
            Discard::Allocation => &mut self.reuse_counts.allocation,
            Discard::Time => &mut self.reuse_counts.time,
            Discard::Stop | Discard::CompactionInterrupted => &mut self.reuse_counts.stop,
        };
        *count += 1;
    }

    pub(super) fn retain_shared_root(
        &mut self,
        root: usize,
        compact_shared: bool,
        interrupt: &impl Fn() -> Result<(), Discard>,
    ) -> Result<(), Discard> {
        interrupt()?;
        let tree = self.shared_tree.as_mut().expect("shared tree");
        let move_path_subtree_reuse = self.config.move_path_subtree_reuse;
        let limit = self.config.reuse_subtree_max_nodes;
        let divisor = if move_path_subtree_reuse { 1 } else { 2 };
        let (node_limit, edge_limit) = (self.node_limit / divisor, self.edge_limit / divisor);
        let trim = move_path_subtree_reuse && compact_shared && tree.exceeds_reuse_budget();
        let collect = compact_shared && (root != 0 || trim);
        let count_live = self.config.batch_tree_percent != 0 && root != tree.root();
        // 確保済み領域が上限内なら、部分木も上限を超えない。
        let must_validate = !(move_path_subtree_reuse && root == tree.root() && limit == 0)
            && (tree.node_count() > node_limit
                || tree.edge_count() > edge_limit
                || (limit != 0 && tree.node_count() > limit)
                || (!move_path_subtree_reuse && tree.may_have_game_repetition()));
        if !collect && !count_live && !must_validate {
            tree.set_root(root, None);
            return Ok(());
        }
        // 収集行数が上限に達した後は、正確な節点数を数えなくてもバッチサイズは同じ。
        let batch_saturation = (self.config.batch_size * 100)
            .div_ceil(usize::from(self.config.batch_tree_percent).max(1));

        let mut indices = Vec::new();
        indices.try_reserve(1).map_err(|_| Discard::Allocation)?;
        indices.push(root);
        let mut edges = 0;
        let mut scanned = 0;
        while scanned < indices.len() {
            if !collect && !must_validate && indices.len() >= batch_saturation {
                break;
            }
            check_interrupt(scanned, interrupt)?;
            let (count, scope, children) = tree.reuse_node(indices[scanned]);
            edges += count;
            if indices.len() > node_limit || edges > edge_limit {
                return Err(Discard::Capacity);
            }
            if scope == TerminalScope::GameRepetition && !move_path_subtree_reuse {
                return Err(Discard::RepetitionResult);
            }
            for child in children {
                if limit != 0 && indices.len() >= limit {
                    return Err(Discard::CopyLimit);
                }
                if indices.len() >= node_limit {
                    return Err(Discard::Capacity);
                }
                indices.try_reserve(1).map_err(|_| Discard::Allocation)?;
                indices.push(child);
            }
            scanned += 1;
        }
        interrupt()?;
        if collect {
            tree.compact(indices, edge_limit, trim, interrupt)
        } else {
            tree.set_root(root, count_live.then_some(indices.len()));
            Ok(())
        }
    }

    fn retain_line(
        &mut self,
        moves: impl Iterator<Item = Move>,
        compact_shared: bool,
        interrupt: impl Fn() -> Result<(), Discard>,
    ) -> Result<(), Discard> {
        let mut root = self.view().root();
        for (n, mv) in moves.enumerate() {
            check_interrupt(n, &interrupt)?;
            root = self.child_after(root, mv).ok_or(Discard::MissingChild)?;
        }
        if self.shared_tree.is_some() {
            return self.retain_shared_root(root, compact_shared, &interrupt);
        }
        // 節点の確保順と辺の展開順は異なる。各領域を元の添字順に詰めれば未コピーの要素を上書きしない。
        let limit = self.config.reuse_subtree_max_nodes;
        let move_path_subtree_reuse = self.config.move_path_subtree_reuse;
        let divisor = if move_path_subtree_reuse { 1 } else { 2 };
        let (node_limit, edge_limit) = (self.node_limit / divisor, self.edge_limit / divisor);
        if move_path_subtree_reuse && root == 0 && limit == 0 {
            return interrupt();
        }
        let mut indices = Vec::new();
        indices.try_reserve(1).map_err(|_| Discard::Allocation)?;
        indices.push(root);
        let mut edges = 0;
        let mut scanned = 0;
        while scanned < indices.len() {
            check_interrupt(scanned, &interrupt)?;
            let id = indices[scanned];
            let node = &self.nodes[id];
            let range = node.first_edge..node.first_edge + node.edge_count;
            let scope = node.terminal_scope;
            edges += range.len();
            if indices.len() > node_limit || edges > edge_limit {
                return Err(Discard::Capacity);
            }
            if scope == TerminalScope::GameRepetition && !move_path_subtree_reuse {
                return Err(Discard::RepetitionResult);
            }
            for child in range.filter_map(|i| self.edges[i].child) {
                if limit != 0 && indices.len() >= limit {
                    return Err(Discard::CopyLimit);
                }
                if indices.len() >= node_limit {
                    return Err(Discard::Capacity);
                }
                indices.try_reserve(1).map_err(|_| Discard::Allocation)?;
                indices.push(child);
            }
            scanned += 1;
        }
        if root == 0 {
            return interrupt();
        }
        let count = indices.len();
        let mut scratch = Vec::new();
        scratch.try_reserve_exact(count).map_err(|_| Discard::Allocation)?;
        while scratch.len() < count {
            interrupt()?;
            scratch.resize((scratch.len() + 4096).min(count), 0);
        }
        order_indices(
            &mut indices,
            &mut scratch,
            self.edges.len(),
            |i| self.nodes[i].first_edge,
            &interrupt,
        )?;
        let mut dest = 0;
        for (n, &old) in indices.iter().enumerate() {
            check_interrupt(n, &interrupt)?;
            let node = &mut self.nodes[old];
            self.edges.copy_within(node.first_edge..node.first_edge + node.edge_count, dest);
            node.first_edge = dest;
            dest += node.edge_count;
        }
        self.edges.truncate(dest);
        order_indices(&mut indices, &mut scratch, self.nodes.len(), |i| i, &interrupt)?;
        // 子の旧添字から新添字を引けるよう、辺の開始位置を一時退避する。
        for (new, &old) in indices.iter().enumerate() {
            check_interrupt(new, &interrupt)?;
            scratch[new] = std::mem::replace(&mut self.nodes[old].first_edge, new);
        }
        for (n, edge) in self.edges.iter_mut().enumerate() {
            check_interrupt(n, &interrupt)?;
            if let Some(child) = &mut edge.child {
                *child = self.nodes[*child].first_edge;
            }
        }
        for (new, &old) in indices.iter().enumerate() {
            check_interrupt(new, &interrupt)?;
            self.nodes[new] = self.nodes[old];
            if let Some(mate) = &mut self.leaf_mate {
                mate.records[new] = mate.records[old];
            }
            self.nodes[new].first_edge = scratch[new];
            if let Some(proofs) = &mut self.proofs {
                proofs[new] = proofs[old];
            }
            if let Some(priors) = &mut self.selected_prior {
                priors[new] = priors[old];
            }
            if let Some(squares) = &mut self.centered_squares {
                squares[new] = squares[old];
            }
        }
        self.nodes.truncate(count);
        if let Some(mate) = &mut self.leaf_mate {
            mate.records.truncate(count);
        }
        if let Some(proofs) = &mut self.proofs {
            proofs.truncate(count);
        }
        if let Some(priors) = &mut self.selected_prior {
            priors.truncate(count);
        }
        if let Some(squares) = &mut self.centered_squares {
            squares.truncate(count);
        }
        interrupt()?;
        if let Some(boost) = &mut self.root_prior_boost {
            boost.extra_visits.fill(0);
        }
        if self.root_dirichlet_rng.is_some() && self.root_exploration_enabled {
            self.mix_root_dirichlet_noise();
            self.sort_edges_by_prior(0);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Config, Edge};
    use std::time::Instant;

    #[test]
    fn large_compaction_preserves_statistics_and_arena_occupancy() -> anyhow::Result<()> {
        for count in [25_000, 100_000, 200_000] {
            let mut search = Search::new(Config {
                tree_memory_mb: 192,
                reuse_subtree_max_nodes: count,
                ..Default::default()
            })?;
            let width = 8;
            let mv = Move::from_usi("7g7f").unwrap();
            for _ in 0..=count {
                search.push_node();
            }
            for i in (0..=count).rev() {
                let node = &mut search.nodes[i];
                node.visits = i as u64;
                node.value_sum = i as f64 * 0.25;
                node.first_edge = search.edges.len();
                node.edge_count = if i == 0 { 1 } else { width };
                for j in 0..node.edge_count {
                    let child = if i == 0 { 1 } else { 2 * i + j };
                    search.edges.push(Edge {
                        mv,
                        child: (j < 2 && child <= count).then_some(child),
                        visits: i as u64,
                        prior: 0.5,
                        value_sum: i as f64 * 0.25,
                    });
                }
            }
            assert_eq!(
                search.retain_line(std::iter::empty(), false, || Ok(())),
                Err(Discard::CopyLimit)
            );
            search.config.reuse_subtree_max_nodes = 0;
            let storage = (search.nodes.as_ptr(), search.edges.as_ptr());
            let edge_count = width * count;
            let start = Instant::now();
            let deadline = start + std::time::Duration::from_secs(60);
            assert_eq!(
                search.retain_line(std::iter::once(mv), false, || if Instant::now() >= deadline {
                    Err(Discard::Time)
                } else {
                    Ok(())
                }),
                Ok(())
            );
            eprintln!("compaction: {count} nodes, {edge_count} edges, {:?}", start.elapsed());
            assert_eq!((search.nodes.as_ptr(), search.edges.as_ptr()), storage);
            assert_eq!((search.nodes.len(), search.edges.len()), (count, edge_count));
            for (i, node) in search.nodes.iter().enumerate() {
                assert_eq!(node.first_edge, (count - i - 1) * width);
                assert_eq!(node.visits, (i + 1) as u64);
                assert_eq!(node.value_sum, (i + 1) as f64 * 0.25);
                for edge in &search.edges[node.first_edge..node.first_edge + width] {
                    assert_eq!((edge.visits, edge.value_sum), (node.visits, node.value_sum));
                }
                for j in 0..2 {
                    let child = 2 * i + 1 + j;
                    assert_eq!(
                        search.edges[node.first_edge + j].child,
                        (child < count).then_some(child)
                    );
                }
            }
            assert!(count <= search.node_limit && edge_count <= search.edge_limit);
            assert!(
                search.nodes.capacity() * size_of::<crate::Node>()
                    + search.edges.capacity() * size_of::<Edge>()
                    <= 192 * 1024 * 1024
            );
            assert_eq!(
                search.snapshot(mv, false).hashfull as usize,
                (1000 * count / search.node_limit).max(1000 * edge_count / search.edge_limit)
            );
        }
        Ok(())
    }
}
