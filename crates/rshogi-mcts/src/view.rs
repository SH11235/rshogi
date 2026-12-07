use super::*;
use crate::parallel::Tree;

pub(super) struct View<'a> {
    search: &'a Search,
    tree: Option<&'a Tree>,
}

impl<'a> View<'a> {
    pub(super) fn serial(search: &'a Search) -> Self {
        Self { search, tree: None }
    }

    pub(super) fn shared(search: &'a Search, tree: &'a Tree) -> Self {
        Self {
            search,
            tree: Some(tree),
        }
    }

    pub(super) fn root(&self) -> usize {
        self.tree.map_or(0, Tree::root)
    }

    pub(super) fn root_node(&self) -> Node {
        self.node(self.root())
    }

    pub(super) fn node(&self, id: usize) -> Node {
        self.tree.map_or_else(|| self.search.nodes[id], |tree| tree.snapshot_node(id))
    }

    pub(super) fn edge(&self, id: usize) -> Edge {
        self.tree.map_or_else(|| self.search.edges[id], |tree| tree.snapshot_edge(id))
    }

    pub(super) fn node_opt(&self, id: usize) -> Option<Node> {
        match self.tree {
            Some(tree) => (id < tree.node_count()).then(|| tree.snapshot_node(id)),
            None => self.search.nodes.get(id).copied(),
        }
    }

    pub(super) fn edge_ids(&self, id: usize) -> std::ops::Range<usize> {
        self.node_opt(id)
            .map_or(0..0, |node| node.first_edge..node.first_edge + node.edge_count)
    }

    fn len(&self) -> (usize, usize) {
        self.tree.map_or_else(
            || (self.search.nodes.len(), self.search.edges.len()),
            |tree| (tree.node_count(), tree.edge_count()),
        )
    }

    fn outcome(&self, id: usize) -> Option<Outcome> {
        self.tree
            .map_or_else(|| self.search.nodes[id].outcome, |tree| tree.result(id).0)
    }

    pub(super) fn proof(&self, id: usize) -> Option<Proof> {
        self.search.proofs.as_ref()?;
        Some(self.tree.map_or_else(
            || self.search.proofs.as_ref().expect("proof tracking")[id],
            |tree| tree.result(id).1,
        ))
    }

    fn draw_preserving(&self, id: usize) -> bool {
        if let Some(tree) = self.tree {
            let (outcome, proof) = tree.result(id);
            return proof.at_node(outcome).upper <= 0;
        }
        self.proof(id).is_some_and(|proof| proof.at_node(self.outcome(id)).upper <= 0)
    }

    pub(super) fn mate_move(&self, id: usize) -> Option<Move> {
        self.tree.map_or_else(|| self.search.mate_move(id), |tree| tree.mate_move(id))
    }

    pub(super) fn rank(&self, edge: Edge) -> u8 {
        Edge::rank(edge.child.and_then(|child| self.outcome(child)))
    }

    pub(super) fn edge_stats(&self, edge: Edge) -> RootMoveStats {
        edge.stats_for(edge.child.and_then(|child| self.outcome(child)))
    }

    pub(super) fn root_stats(&self, id: usize) -> RootMoveStats {
        let mut stats = self.edge_stats(self.edge(id));
        stats.new_visits -= self
            .search
            .inherited_edge_visits
            .get(id - self.root_node().first_edge)
            .copied()
            .unwrap_or(0);
        stats
    }

    pub(super) fn variation(&self, mut next: Option<usize>) -> Vec<Move> {
        let mut pv = Vec::new();
        for _ in 0..self.search.config.max_depth {
            let Some(edge) = next else {
                break;
            };
            let edge = self.edge(edge);
            pv.push(edge.mv);
            if let Some(first) = edge.child.and_then(|i| self.mate_move(i)) {
                pv.push(first);
                break;
            }
            next = edge.child.and_then(|child| self.best_edge(child));
        }
        pv
    }

    pub(super) fn snapshot(
        &self,
        fallback: Move,
        memory_full: bool,
        evaluations: u64,
    ) -> SearchResult {
        self.snapshot_with_best(fallback, memory_full, self.best_edge(self.root()), evaluations)
    }

    pub(super) fn snapshot_with_best(
        &self,
        fallback: Move,
        memory_full: bool,
        best: Option<usize>,
        evaluations: u64,
    ) -> SearchResult {
        let root = self.root_node();
        let best_move_value = best
            .filter(|_| root.declaration_move == Move::NONE)
            .and_then(|i| self.edge_stats(self.edge(i)).value);
        let pv = self
            .mate_move(self.root())
            .map_or_else(|| self.variation(best), |first| vec![first]);
        let best_move = if root.declaration_move != Move::NONE {
            root.declaration_move
        } else if root.outcome == Some(Outcome::Loss) && root.edge_count == 0 {
            Move::NONE
        } else {
            pv.first().copied().unwrap_or(fallback)
        };
        let (nodes, edges) = self.len();
        SearchResult {
            variations: if self.search.variation_count > 1 && root.declaration_move == Move::NONE {
                let mut indices: Vec<_> = (root.first_edge..root.first_edge + root.edge_count)
                    .filter(|&i| Some(i) != best)
                    .map(|i| (i, self.edge_key(self.edge(i))))
                    .collect();
                indices.sort_by(|&(_, a), &(_, b)| compare_edge_keys(b, a));
                best.into_iter()
                    .chain(indices.into_iter().map(|(i, _)| i))
                    .take(self.search.variation_count)
                    .map(|i| (self.root_stats(i), self.variation(Some(i))))
                    .collect()
            } else {
                Vec::new()
            },
            best_move_value,
            best_move,
            value: root
                .outcome
                .map(|outcome| self.search.outcome_value(outcome, 0))
                .unwrap_or_else(|| {
                    if root.visits == 0 {
                        0.5
                    } else {
                        (root.value_sum / root.visits as f64) as f32
                    }
                }),
            visits: root.visits - self.search.inherited_visits,
            evaluations,
            outcome: root.outcome,
            pv,
            hashfull: ((edges * 1000 / self.search.edge_limit)
                .max(nodes * 1000 / self.search.node_limit)) as u32,
            memory_full,
        }
    }

    pub(super) fn lines_converge(
        &self,
        position: &mut Position,
        first: usize,
        second: usize,
    ) -> bool {
        let keys = |position: &mut Position, mut edge: usize| {
            let mut keys = [None; 2];
            let mut moves = [Move::NONE; 4];
            let mut count = 0;
            for (depth, slot) in moves.iter_mut().enumerate() {
                let current = self.edge(edge);
                if current.visits == 0 {
                    break;
                }
                *slot = current.mv;
                position.do_move(*slot, position.gives_check(*slot));
                count += 1;
                if depth % 2 == 1 {
                    keys[depth / 2] = Some(position.key());
                }
                let Some(next) = current.child.and_then(|child| self.best_edge(child)) else {
                    break;
                };
                edge = next;
            }
            for &mv in moves[..count].iter().rev() {
                position.undo_move(mv);
            }
            keys
        };
        keys(position, first)
            .into_iter()
            .zip(keys(position, second))
            .any(|(a, b)| a.is_some() && a == b)
    }

    fn edge_key(&self, edge: Edge) -> (u8, i32, u64, f32) {
        let rank = self.rank(edge);
        let distance = if self.search.config.prefer_mate_distance {
            edge.child
                .and_then(|i| self.proof(i))
                .map_or(0, |proof| (1 - i32::from(rank)) * i32::from(proof.distance))
        } else {
            0
        };
        (rank, distance, edge.visits, edge.prior)
    }

    pub(super) fn best_edge(&self, index: usize) -> Option<usize> {
        self.choose_edge(index, index == self.root())
    }

    pub(super) fn choose_edge(&self, index: usize, final_move: bool) -> Option<usize> {
        let node = self.node(index);
        let use_visit_gated_q = final_move
            && self.search.config.best_move_mode == BestMoveMode::VisitGatedQ
            && node.outcome.is_none();
        let root_q = |edge: &Edge| {
            if edge.child.is_some_and(|child| self.outcome(child) == Some(Outcome::Draw)) {
                if index != self.root()
                    && self.search.config.draw_value_mode == DrawValueMode::Mover
                {
                    self.search.config.mover_draw_values[(!self.search.root_side).index()]
                } else {
                    self.search.outcome_value(Outcome::Draw, usize::from(index != self.root()))
                }
            } else {
                (edge.value_sum / edge.visits as f64) as f32
            }
        };
        let mut best = None;
        let mut key = (0, 0, 0, 0.0, f32::NEG_INFINITY);
        for i in node.first_edge..node.first_edge + node.edge_count {
            let edge = self.edge(i);
            if self.search.config.outcome_bounds
                && node.outcome == Some(Outcome::Draw)
                && !edge.child.is_some_and(|child| self.draw_preserving(child))
            {
                continue;
            }
            let (rank, distance, visits, prior) = self.edge_key(edge);
            let q = if use_visit_gated_q && rank == 1 && visits > 0 {
                root_q(&edge)
            } else {
                0.0
            };
            let candidate = (rank, distance, visits, q, prior);
            if best.is_none() || candidate > key {
                best = Some(i);
                key = candidate;
            }
        }
        let leader = best?;
        if !use_visit_gated_q || key.0 != 1 || key.2 == 0 {
            return Some(leader);
        }
        let base_visits = key.2;
        let base_q = key.3;
        let mut chosen = leader;
        let (power, floor) =
            if node.visits < u64::from(self.search.config.best_q_strict_below_visits) {
                (
                    self.search.config.best_q_strict_exponent,
                    self.search.config.best_q_strict_floor_milli,
                )
            } else {
                (self.search.config.best_q_exponent, self.search.config.best_q_floor_milli)
            };
        let mut highest_q = base_q;
        for i in node.first_edge..node.first_edge + node.edge_count {
            let edge = self.edge(i);
            if edge.visits == 0 || self.rank(edge) != key.0 {
                continue;
            }
            let q = root_q(&edge);
            if q <= base_q || q < highest_q {
                continue;
            }
            let delta = (2.0 * (q - base_q)).clamp(0.0, 1.0);
            let fraction = (1.0 - delta).powf(power as f32).max(floor as f32 / 1000.0);
            if edge.visits > (base_visits as f32 * fraction) as u64
                && (q > highest_q
                    || compare_edge_keys(self.edge_key(edge), self.edge_key(self.edge(chosen)))
                        .is_gt())
            {
                highest_q = q;
                chosen = i;
            }
        }
        Some(chosen)
    }
    pub(super) fn final_edge(&self, index: usize, ply: i32) -> Option<usize> {
        if ply > 0
            && ply as u32 <= self.search.config.random_ply
            && let Some(edge) = self.random_edge(index, ply, opening_draw)
        {
            return Some(edge);
        }
        self.choose_edge(index, true)
    }

    pub(super) fn random_edge(
        &self,
        index: usize,
        ply: i32,
        draw: impl FnOnce() -> f64,
    ) -> Option<usize> {
        let root = self.node(index);
        let range = root.first_edge..root.first_edge + root.edge_count;
        if root.outcome.is_some() || range.clone().any(|i| self.rank(self.edge(i)) == 2) {
            return self.choose_edge(index, true);
        }
        let mut indices: Vec<_> = range.filter(|&i| self.rank(self.edge(i)) == 1).collect();
        indices.sort_by(|&a, &b| {
            let a = &self.edge(a);
            let b = &self.edge(b);
            b.visits.cmp(&a.visits).then_with(|| b.prior.total_cmp(&a.prior))
        });
        let first = self.edge(*indices.first()?);
        if first.visits == 0 {
            return None;
        }
        let step = ((ply - 1) / 2) as u32;
        let reduced = |initial: u32, drop: u32| {
            (initial as f32 / 1000.0 - drop as f32 / 1000.0 * step as f32).max(0.0)
        };
        let threshold = (first.value_sum / first.visits as f64) as f32
            - reduced(self.search.config.random_cutoff, self.search.config.random_cutoff_drop);
        let temperature = reduced(
            self.search.config.random_temperature,
            self.search.config.random_temperature_drop,
        )
        .max(0.1);
        let weights = indices.iter().copied().map_while(|i| {
            let edge = self.edge(i);
            (edge.visits > 0 && (edge.value_sum / edge.visits as f64) as f32 >= threshold)
                .then(|| (i, (edge.visits as f64).powf(f64::from(temperature.recip()))))
        });
        let mut target = draw() * weights.clone().map(|(_, w)| w).sum::<f64>();
        let mut last = None;
        for (i, weight) in weights {
            last = Some(i);
            if target < weight {
                break;
            }
            target -= weight;
        }
        last
    }
}

fn compare_edge_keys(a: (u8, i32, u64, f32), b: (u8, i32, u64, f32)) -> std::cmp::Ordering {
    a.0.cmp(&b.0)
        .then(a.1.cmp(&b.1))
        .then(a.2.cmp(&b.2))
        .then_with(|| a.3.total_cmp(&b.3))
}
