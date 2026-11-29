use super::{DrawValueMode, HandRepetitionMode, History, Search};
use rshogi_core::types::Move;

fn check_time(index: usize, expired: &impl Fn() -> bool) -> Result<(), Discard> {
    if index.is_multiple_of(256) && expired() {
        Err(Discard::CopyLimit)
    } else {
        Ok(())
    }
}

// 固定幅の添字を各桁で安定に分配し、残す節点だけを元の格納順に並べる。
fn order_indices(
    indices: &mut Vec<usize>,
    scratch: &mut Vec<usize>,
    upper: usize,
    key: impl Fn(usize) -> usize,
    expired: &impl Fn() -> bool,
) -> Result<(), Discard> {
    for shift in (0..usize::BITS - upper.leading_zeros()).step_by(8) {
        let digit = |i| (key(i) >> shift) & 255;
        let mut offsets = [0usize; 256];
        for (n, &i) in indices.iter().enumerate() {
            check_time(n, expired)?;
            offsets[digit(i)] += 1;
        }
        let mut offset = 0;
        for count in &mut offsets {
            let next = offset + *count;
            *count = offset;
            offset = next;
        }
        for (n, &i) in indices.iter().enumerate() {
            check_time(n, expired)?;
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
}

#[derive(Debug, PartialEq, Eq)]
enum Discard {
    Generation,
    History,
    MissingChild,
    RepetitionOptions,
    RepetitionResult,
    CopyLimit,
}

impl Search {
    /// 次の探索で同じ世代の木を利用する。評価器・推論設定・対局が替わるたびに世代を更新する。
    pub fn reuse_for_next_run(&mut self, generation: u64) {
        self.next_generation = Some(generation);
    }

    /// 今回継承した訪問数と、この探索器で木を破棄した理由別の累計を返す。
    pub fn reuse_diagnostics(&self) -> String {
        let counts = &self.reuse_counts;
        format!(
            "inherited_visits={} discard_generation={} discard_history={} discard_missing_child={} discard_repetition_options={} discard_repetition_result={} discard_copy_limit={}",
            self.inherited_visits,
            counts.generation,
            counts.history,
            counts.missing_child,
            counts.repetition_options,
            counts.repetition_result,
            counts.copy_limit
        )
    }

    pub(super) fn restore_root(
        &mut self,
        previous: Option<(u64, History)>,
        generation: u64,
        history: &History,
        expired: impl Fn() -> bool,
    ) -> bool {
        let Some((old_generation, old_history)) = previous else {
            return false;
        };
        let result = if old_generation != generation {
            Err(Discard::Generation)
        } else if self.config.twofold_repetition
            || self.config.draw_value_mode != DrawValueMode::Fixed
            || self.config.hand_repetition != HandRepetitionMode::Disabled
        {
            Err(Discard::RepetitionOptions)
        } else if let Some(moves) = history.moves_after(&old_history) {
            self.retain_line(moves, expired)
        } else {
            Err(Discard::History)
        };
        let Err(reason) = result else { return true };
        let count = match reason {
            Discard::Generation => &mut self.reuse_counts.generation,
            Discard::History => &mut self.reuse_counts.history,
            Discard::MissingChild => &mut self.reuse_counts.missing_child,
            Discard::RepetitionOptions => &mut self.reuse_counts.repetition_options,
            Discard::RepetitionResult => &mut self.reuse_counts.repetition_result,
            Discard::CopyLimit => &mut self.reuse_counts.copy_limit,
        };
        *count += 1;
        false
    }

    fn retain_line(
        &mut self,
        moves: impl Iterator<Item = Move>,
        expired: impl Fn() -> bool,
    ) -> Result<(), Discard> {
        let mut root = 0;
        for mv in moves {
            root = self.child_after(root, mv).ok_or(Discard::MissingChild)?;
        }
        // 節点の確保順と辺の展開順は異なる。各領域を元の添字順に詰めれば未コピーの要素を上書きしない。
        let limit = self.config.reuse_subtree_max_nodes;
        let mut indices = vec![root];
        let mut scanned = 0;
        while scanned < indices.len() {
            check_time(scanned, &expired)?;
            let node = &self.nodes[indices[scanned]];
            if node.repetition {
                return Err(Discard::RepetitionResult);
            }
            for child in self.edges[node.first_edge..node.first_edge + node.edge_count]
                .iter()
                .filter_map(|e| e.child)
            {
                if limit != 0 && indices.len() >= limit {
                    return Err(Discard::CopyLimit);
                }
                indices.push(child);
            }
            scanned += 1;
        }
        if root == 0 {
            return Ok(());
        }
        let count = indices.len();
        let mut scratch = vec![0; count];
        order_indices(
            &mut indices,
            &mut scratch,
            self.edges.len(),
            |i| self.nodes[i].first_edge,
            &expired,
        )?;
        let mut dest = 0;
        for (n, &old) in indices.iter().enumerate() {
            check_time(n, &expired)?;
            let node = &mut self.nodes[old];
            self.edges.copy_within(node.first_edge..node.first_edge + node.edge_count, dest);
            node.first_edge = dest;
            dest += node.edge_count;
        }
        self.edges.truncate(dest);
        order_indices(&mut indices, &mut scratch, self.nodes.len(), |i| i, &expired)?;
        // 子の旧添字から新添字を引けるよう、辺の開始位置を一時退避する。
        for (new, &old) in indices.iter().enumerate() {
            check_time(new, &expired)?;
            scratch[new] = std::mem::replace(&mut self.nodes[old].first_edge, new);
        }
        for (n, edge) in self.edges.iter_mut().enumerate() {
            check_time(n, &expired)?;
            if let Some(child) = &mut edge.child {
                *child = self.nodes[*child].first_edge;
            }
        }
        for (new, &old) in indices.iter().enumerate() {
            check_time(new, &expired)?;
            self.nodes[new] = self.nodes[old];
            self.nodes[new].first_edge = scratch[new];
            if let Some(priors) = &mut self.selected_prior {
                priors[new] = priors[old];
            }
            if let Some(squares) = &mut self.centered_squares {
                squares[new] = squares[old];
            }
        }
        self.nodes.truncate(count);
        if let Some(priors) = &mut self.selected_prior {
            priors.truncate(count);
        }
        if let Some(squares) = &mut self.centered_squares {
            squares.truncate(count);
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
                tree_memory_mb: 128,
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
            assert_eq!(search.retain_line(std::iter::empty(), || false), Err(Discard::CopyLimit));
            search.config.reuse_subtree_max_nodes = 0;
            let storage = (search.nodes.as_ptr(), search.edges.as_ptr());
            let edge_count = width * count;
            let start = Instant::now();
            let deadline = start + std::time::Duration::from_secs(60);
            assert_eq!(
                search.retain_line(std::iter::once(mv), || Instant::now() >= deadline),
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
                    <= 128 * 1024 * 1024
            );
            assert_eq!(
                search.snapshot(mv, false).hashfull as usize,
                (1000 * count / search.node_limit).max(1000 * edge_count / search.edge_limit)
            );
        }
        Ok(())
    }
}
