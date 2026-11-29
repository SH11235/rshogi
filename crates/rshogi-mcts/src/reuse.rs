use super::{DrawValueMode, HandRepetitionMode, History, Search};
use rshogi_core::types::Move;

const MAX_NODES: usize = 2048;
const MAX_EDGES: usize = 65_536;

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
            self.retain_line(moves)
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

    fn retain_line(&mut self, moves: impl Iterator<Item = Move>) -> Result<(), Discard> {
        let mut root = 0;
        for mv in moves {
            let node = &self.nodes[root];
            root = self.edges[node.first_edge..node.first_edge + node.edge_count]
                .iter()
                .find(|edge| edge.mv == mv)
                .and_then(|edge| edge.child)
                .ok_or(Discard::MissingChild)?;
        }
        // 節点の確保順と辺の展開順は異なる。各領域を元の添字順に詰めれば未コピーの要素を上書きしない。
        let mut indices = [0; MAX_NODES];
        indices[0] = root;
        let mut count = 1;
        let mut scanned = 0;
        let mut edge_count = 0;
        while scanned < count {
            let node = &self.nodes[indices[scanned]];
            if node.repetition {
                return Err(Discard::RepetitionResult);
            }
            edge_count += node.edge_count;
            if edge_count > MAX_EDGES {
                return Err(Discard::CopyLimit);
            }
            for child in self.edges[node.first_edge..node.first_edge + node.edge_count]
                .iter()
                .filter_map(|e| e.child)
            {
                *indices.get_mut(count).ok_or(Discard::CopyLimit)? = child;
                count += 1;
            }
            scanned += 1;
        }
        if root == 0 {
            return Ok(());
        }
        let indices = &mut indices[..count];
        indices.sort_unstable_by_key(|&i| self.nodes[i].first_edge);
        let mut dest = 0;
        for &old in indices.iter() {
            let node = &mut self.nodes[old];
            self.edges.copy_within(node.first_edge..node.first_edge + node.edge_count, dest);
            node.first_edge = dest;
            dest += node.edge_count;
        }
        self.edges.truncate(dest);
        indices.sort_unstable();
        for edge in &mut self.edges {
            if let Some(child) = &mut edge.child {
                *child = indices.binary_search(child).expect("reachable child");
            }
        }
        for (new, &old) in indices.iter().enumerate() {
            self.nodes[new] = self.nodes[old];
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
    fn compaction_at_the_copy_limit_uses_the_existing_arena() -> anyhow::Result<()> {
        let mut search = Search::new(Config::default())?;
        let width = MAX_EDGES / MAX_NODES;
        let mv = Move::from_usi("7g7f").unwrap();
        for i in 0..=MAX_NODES {
            search.push_node();
            let node = &mut search.nodes[i];
            node.first_edge = search.edges.len();
            node.edge_count = if i == 0 { 1 } else { width };
            for j in 0..node.edge_count {
                let child = if i == 0 { 1 } else { 2 * i + j };
                search.edges.push(Edge {
                    mv,
                    child: (j < 2 && child <= MAX_NODES).then_some(child),
                    visits: 1,
                    prior: 0.5,
                    value_sum: 0.5,
                });
            }
        }
        assert_eq!(search.retain_line(std::iter::empty()), Err(Discard::CopyLimit));
        let storage = (search.nodes.as_ptr(), search.edges.as_ptr());
        let start = Instant::now();
        assert_eq!(search.retain_line(std::iter::once(mv)), Ok(()));
        eprintln!("compaction: {MAX_NODES} nodes, {MAX_EDGES} edges, {:?}", start.elapsed());
        assert_eq!((search.nodes.as_ptr(), search.edges.as_ptr()), storage);
        assert_eq!((search.nodes.len(), search.edges.len()), (MAX_NODES, MAX_EDGES));
        for (i, node) in search.nodes.iter().enumerate() {
            assert_eq!(node.first_edge, i * width);
            for j in 0..2 {
                let child = 2 * i + 1 + j;
                assert_eq!(
                    search.edges[node.first_edge + j].child,
                    (child < MAX_NODES).then_some(child)
                );
            }
        }
        Ok(())
    }
}
