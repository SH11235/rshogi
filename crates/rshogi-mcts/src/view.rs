use super::*;
use crate::parallel::{SharedNode, Stage, Tree};

#[derive(Clone, Copy)]
pub(super) enum NodeRef<'a> {
    Serial(usize),
    Shared(Option<&'a SharedNode>),
}

impl PartialEq for NodeRef<'_> {
    fn eq(&self, other: &Self) -> bool {
        match (*self, *other) {
            (Self::Serial(a), Self::Serial(b)) => a == b,
            (Self::Shared(Some(a)), Self::Shared(Some(b))) => std::ptr::eq(a, b),
            (Self::Shared(None), Self::Shared(None)) => true,
            _ => false,
        }
    }
}

#[derive(Clone, Copy)]
pub(super) enum EdgeRef<'a> {
    Serial(usize),
    Shared(usize, &'a SharedNode),
}

impl PartialEq for EdgeRef<'_> {
    fn eq(&self, other: &Self) -> bool {
        match (*self, *other) {
            (Self::Serial(a), Self::Serial(b)) => a == b,
            (Self::Shared(i, a), Self::Shared(j, b)) => i == j && std::ptr::eq(a, b),
            _ => false,
        }
    }
}

#[cfg(test)]
impl EdgeRef<'_> {
    pub(super) fn serial(self) -> usize {
        match self {
            Self::Serial(index) => index,
            Self::Shared(..) => unreachable!("serial edge"),
        }
    }
}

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

    pub(super) fn root(&self) -> NodeRef<'a> {
        self.tree.map_or(NodeRef::Serial(0), |tree| NodeRef::Shared(tree.root()))
    }

    pub(super) fn root_node(&self) -> Node {
        self.node(self.root())
    }

    pub(super) fn node(&self, id: NodeRef<'a>) -> Node {
        self.node_opt(id).unwrap_or_else(|| {
            let mut node = Node::new();
            if let Some(terminal) = self.search.unallocated_root_terminal {
                node.outcome = terminal.outcome;
                node.declaration_move = terminal.declaration_move;
                node.terminal_scope = terminal.scope;
            }
            node
        })
    }

    pub(super) fn node_opt(&self, id: NodeRef<'a>) -> Option<Node> {
        match id {
            NodeRef::Serial(index) => self.search.nodes.get(index).copied(),
            NodeRef::Shared(node) => node.map(SharedNode::snapshot),
        }
    }

    pub(super) fn edge(&self, edge: EdgeRef<'a>) -> Edge {
        match edge {
            EdgeRef::Serial(index) => self.search.edges[index],
            EdgeRef::Shared(i, node) => node.edges()[i].snapshot(),
        }
    }

    pub(super) fn edge_ids(&self, id: NodeRef<'a>) -> impl Iterator<Item = EdgeRef<'a>> + use<'a> {
        let range = match id {
            NodeRef::Serial(index) => self
                .search
                .nodes
                .get(index)
                .map_or(0..0, |node| node.first_edge..node.first_edge + node.edge_count),
            NodeRef::Shared(_) => 0..0,
        };
        let shared = match id {
            NodeRef::Shared(Some(node)) if node.state().stage == Stage::Expanded => Some(node),
            _ => None,
        };
        range.map(EdgeRef::Serial).chain(
            shared
                .into_iter()
                .flat_map(|node| (0..node.edges().len()).map(move |i| EdgeRef::Shared(i, node))),
        )
    }

    pub(super) fn child(&self, edge: EdgeRef<'a>) -> Option<NodeRef<'a>> {
        match edge {
            EdgeRef::Serial(index) => self.search.edges[index].child.map(NodeRef::Serial),
            EdgeRef::Shared(i, node) => node.child(i).map(|child| NodeRef::Shared(Some(child))),
        }
    }

    pub(super) fn child_after(&self, node: NodeRef<'a>, mv: Move) -> Option<NodeRef<'a>> {
        self.child(self.edge_ids(node).find(|&edge| self.edge(edge).mv == mv)?)
    }

    fn outcome(&self, node: NodeRef<'a>) -> Option<Outcome> {
        match node {
            NodeRef::Serial(index) => self.search.nodes[index].outcome,
            NodeRef::Shared(node) => node.and_then(|node| node.state().outcome),
        }
    }

    pub(super) fn proof(&self, node: NodeRef<'a>) -> Option<Proof> {
        let proofs = self.search.proofs.as_ref()?;
        match node {
            NodeRef::Serial(index) => Some(proofs[index]),
            NodeRef::Shared(node) => node.map(|node| node.state().proof),
        }
    }

    fn draw_preserving(&self, node: NodeRef<'a>) -> bool {
        match node {
            NodeRef::Shared(Some(node)) => {
                let state = node.state();
                state.proof.at_node(state.outcome).upper <= 0
            }
            _ => self
                .proof(node)
                .is_some_and(|proof| proof.at_node(self.outcome(node)).upper <= 0),
        }
    }

    pub(super) fn mate_move(&self, node: NodeRef<'a>) -> Option<Move> {
        match node {
            NodeRef::Serial(index) => self.search.mate_move(index),
            NodeRef::Shared(node) => node.and_then(SharedNode::mate_move),
        }
    }

    pub(super) fn rank(&self, edge: EdgeRef<'a>) -> u8 {
        Edge::rank(self.child(edge).and_then(|child| self.outcome(child)))
    }

    pub(super) fn edge_stats(&self, edge: EdgeRef<'a>) -> RootMoveStats {
        self.edge(edge)
            .stats_for(self.child(edge).and_then(|child| self.outcome(child)))
    }

    pub(super) fn root_stats(&self, edge: EdgeRef<'a>) -> RootMoveStats {
        let i = match edge {
            EdgeRef::Serial(index) => index - self.root_node().first_edge,
            EdgeRef::Shared(index, _) => index,
        };
        let mut stats = self.edge_stats(edge);
        stats.new_visits -= self.search.inherited_edge_visits.get(i).copied().unwrap_or(0);
        stats
    }

    /// `depth` は `next` の親の、根からの手数。
    pub(super) fn variation(&self, mut next: Option<EdgeRef<'a>>, depth: usize) -> Vec<Move> {
        let lcb = self.search.config.best_lcb_in_variation
            && self.search.config.best_move_mode == BestMoveMode::LowerConfidenceBound;
        let mut pv = Vec::new();
        for ply in depth + 1..=depth + self.search.config.max_depth {
            let Some(edge) = next else {
                break;
            };
            pv.push(self.edge(edge).mv);
            let child = self.child(edge);
            if let Some(first) = child.and_then(|node| self.mate_move(node)) {
                pv.push(first);
                break;
            }
            next = child.and_then(|child| {
                if lcb {
                    self.choose_edge(child, true, ply)
                } else {
                    self.best_edge(child)
                }
            });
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
        best: Option<EdgeRef<'a>>,
        evaluations: u64,
    ) -> SearchResult {
        let root = self.root_node();
        let best_move_value = best
            .filter(|_| root.declaration_move == Move::NONE)
            .and_then(|i| self.edge_stats(i).value);
        let pv = self
            .mate_move(self.root())
            .map_or_else(|| self.variation(best, 0), |first| vec![first]);
        let best_move = if root.declaration_move != Move::NONE {
            root.declaration_move
        } else if root.outcome == Some(Outcome::Loss) && root.edge_count == 0 {
            Move::NONE
        } else {
            pv.first().copied().unwrap_or(fallback)
        };
        SearchResult {
            variations: if self.search.variation_count > 1 && root.declaration_move == Move::NONE {
                let mut indices: Vec<_> = self
                    .edge_ids(self.root())
                    .filter(|&i| Some(i) != best)
                    .map(|i| (i, self.edge_key(i)))
                    .collect();
                indices.sort_by(|&(_, a), &(_, b)| compare_edge_keys(b, a));
                best.into_iter()
                    .chain(indices.into_iter().map(|(i, _)| i))
                    .take(self.search.variation_count)
                    .map(|i| (self.root_stats(i), self.variation(Some(i), 0)))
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
            hashfull: if self.tree.is_some() {
                0
            } else {
                ((self.search.edges.len() * 1000 / self.search.edge_limit)
                    .max(self.search.nodes.len() * 1000 / self.search.node_limit))
                    as u32
            },
            memory_full: self.tree.is_none() && memory_full,
            shared_memory_limit: self.tree.is_some() && memory_full,
        }
    }

    pub(super) fn lines_converge(
        &self,
        position: &mut Position,
        first: EdgeRef<'a>,
        second: EdgeRef<'a>,
    ) -> bool {
        let keys = |position: &mut Position, mut edge: EdgeRef<'a>| {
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
                let Some(next) = self.child(edge).and_then(|child| self.best_edge(child)) else {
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

    fn edge_key(&self, edge: EdgeRef<'a>) -> (u8, i32, u64, f32) {
        let rank = self.rank(edge);
        let distance = if self.search.config.prefer_mate_distance {
            self.child(edge)
                .and_then(|i| self.proof(i))
                .map_or(0, |proof| (1 - i32::from(rank)) * i32::from(proof.distance))
        } else {
            0
        };
        let edge = self.edge(edge);
        (rank, distance, edge.visits, edge.prior)
    }

    pub(super) fn best_edge(&self, index: NodeRef<'a>) -> Option<EdgeRef<'a>> {
        let root = index == self.root();
        self.choose_edge(index, root, usize::from(!root))
    }

    /// `final_move` は根の最終着手の規則を使うか。`depth` は `index` の根からの手数で、
    /// 確定した引き分けの価値の向きに使う（根以外の最終着手は予想手の後の局面で 1）。
    pub(super) fn choose_edge(
        &self,
        index: NodeRef<'a>,
        final_move: bool,
        depth: usize,
    ) -> Option<EdgeRef<'a>> {
        let node = self.node(index);
        let mode = self.search.config.best_move_mode;
        let gated = final_move && mode != BestMoveMode::Visits && node.outcome.is_none();
        let use_visit_gated_q = gated && mode == BestMoveMode::VisitGatedQ;
        let root_q = |id| self.final_q(id, depth);
        let mut best = None;
        let mut key = (0, 0, 0, 0.0, f32::NEG_INFINITY);
        for i in self.edge_ids(index) {
            if self.search.config.outcome_bounds
                && node.outcome == Some(Outcome::Draw)
                && !self.child(i).is_some_and(|child| self.draw_preserving(child))
            {
                continue;
            }
            let (rank, distance, visits, prior) = self.edge_key(i);
            let q = if use_visit_gated_q && rank == 1 && visits > 0 {
                root_q(i)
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
        if !gated || key.0 != 1 || key.2 == 0 {
            return Some(leader);
        }
        if mode == BestMoveMode::LowerConfidenceBound {
            return Some(self.lower_bound_edge(index, leader, key.2, root_q));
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
        for i in self.edge_ids(index) {
            let edge = self.edge(i);
            if edge.visits == 0 || self.rank(i) != key.0 {
                continue;
            }
            let q = root_q(i);
            if q <= base_q || q < highest_q {
                continue;
            }
            let delta = (2.0 * (q - base_q)).clamp(0.0, 1.0);
            let fraction = (1.0 - delta).powf(power as f32).max(floor as f32 / 1000.0);
            if edge.visits > (base_visits as f32 * fraction) as u64
                && (q > highest_q
                    || compare_edge_keys(self.edge_key(i), self.edge_key(chosen)).is_gt())
            {
                highest_q = q;
                chosen = i;
            }
        }
        Some(chosen)
    }

    /// 着手選択で比べる辺の勝率。確定した引き分けの子は引き分けの価値で表す。
    fn final_q(&self, id: EdgeRef<'a>, depth: usize) -> f32 {
        let edge = self.edge(id);
        if self.child(id).is_some_and(|child| self.outcome(child) == Some(Outcome::Draw)) {
            if self.search.config.draw_value_mode == DrawValueMode::Mover {
                let mover = if depth.is_multiple_of(2) {
                    self.search.root_side
                } else {
                    !self.search.root_side
                };
                self.search.config.mover_draw_values[mover.index()]
            } else {
                self.search.outcome_value(Outcome::Draw, depth)
            }
        } else {
            (edge.value_sum / edge.visits as f64) as f32
        }
    }

    /// 辺が `extra` 回の訪問を平均を変えずに追加で得たときの、勝率の下側信頼限界。
    fn lcb_bound(&self, id: EdgeRef<'a>, q: &impl Fn(EdgeRef<'a>) -> f32, extra: u64) -> f64 {
        let config = &self.search.config;
        let stdevs = f64::from(config.best_lcb_stdevs_milli) / 1000.0;
        let edge = self.edge(id);
        let mean = f64::from(q(id));
        let child = self.child(id);
        if child.is_some_and(|child| self.outcome(child).is_some()) {
            return mean;
        }
        let visits = edge.visits.saturating_add(extra);
        let stderr = match config.best_lcb_spread {
            LcbSpread::Fixed => FIXED_LCB_STDEV / (visits.saturating_add(1) as f64).sqrt(),
            // 観測した分散のまま標本だけが増えたとして、事前の分散の重みも訪問数に合わせて減らす。
            LcbSpread::Measured => {
                child.and_then(|child| self.measured_stderr(child, visits)).unwrap_or_else(|| {
                    if extra == 0 {
                        MAX_LCB_STDEV
                    } else {
                        MAX_LCB_STDEV * (edge.visits as f64 / visits as f64).sqrt()
                    }
                })
            }
        };
        mean - stdevs * stderr
    }

    /// 根の手のどれもが残り訪問 `left` をすべて得て標準誤差が縮んでも、下側信頼限界による
    /// 根の着手を超えられないか。平均は今の値のまま据え置くので、選んだ手の平均が下がる場合や、
    /// 未訪問の手が新たに候補になる場合は見込まない（未訪問の手が候補の割合に届き得るなら超え得るとする）。
    pub(super) fn lcb_choice_settled(&self, left: u64) -> bool {
        let root = self.root();
        if self.node(root).outcome.is_some() {
            return false;
        }
        let Some(best) = self.choose_edge(root, true, 0) else {
            return false;
        };
        if self.rank(best) != 1 || self.edge(best).visits == 0 {
            return false;
        }
        let min_visits_milli = self.search.config.best_lcb_min_visits_milli;
        let leader_visits = self
            .edge_ids(root)
            .filter(|&i| self.rank(i) == 1)
            .map(|i| self.edge(i).visits)
            .max()
            .unwrap_or(0);
        // 最多訪問手でない手を選んでいるなら、最多訪問手が残り訪問をすべて得ると候補の割合を割り得る。
        let best_visits = self.edge(best).visits;
        if best_visits < leader_visits
            && u128::from(best_visits) * 1000
                < u128::from(min_visits_milli) * u128::from(leader_visits.saturating_add(left))
        {
            return false;
        }
        let q = |id| self.final_q(id, 0);
        let highest = self.lcb_bound(best, &q, 0);
        self.edge_ids(root).all(|i| {
            if i == best || self.rank(i) != 1 {
                return true;
            }
            let edge = self.edge(i);
            if u128::from(edge.visits.saturating_add(left)) * 1000
                < u128::from(min_visits_milli) * u128::from(leader_visits)
            {
                return true;
            }
            edge.visits > 0 && self.lcb_bound(i, &q, left) < highest
        })
    }

    /// 中間順位の訪問済みの手のうち、訪問数が最多手の割合の下限以上の手から下側信頼限界が
    /// 最大の手を返す。限界が等しければ訪問数・事前確率の順で上の手を残す。
    fn lower_bound_edge(
        &self,
        index: NodeRef<'a>,
        leader: EdgeRef<'a>,
        leader_visits: u64,
        q: impl Fn(EdgeRef<'a>) -> f32,
    ) -> EdgeRef<'a> {
        let config = &self.search.config;
        let bound = |id: EdgeRef<'a>| self.lcb_bound(id, &q, 0);
        let mut chosen = leader;
        let mut highest = bound(leader);
        for i in self.edge_ids(index) {
            let edge = self.edge(i);
            if i == leader
                || edge.visits == 0
                || self.rank(i) != 1
                || u128::from(edge.visits) * 1000
                    < u128::from(config.best_lcb_min_visits_milli) * u128::from(leader_visits)
            {
                continue;
            }
            let lcb = bound(i);
            if lcb > highest
                || (lcb == highest
                    && compare_edge_keys(self.edge_key(i), self.edge_key(chosen)).is_gt())
            {
                highest = lcb;
                chosen = i;
            }
        }
        chosen
    }

    /// 子の値の 2 乗和から、辺の訪問数を標本数とした平均の標準誤差を返す。少数訪問で 0 に
    /// 潰れないよう、勝率の幅の最大の分散を重み `1/n²` で混ぜる。
    pub(super) fn measured_stderr(&self, child: NodeRef<'a>, edge_visits: u64) -> Option<f64> {
        let (visits, sum, squares) = match child {
            NodeRef::Serial(index) => {
                let node = &self.search.nodes[index];
                (node.visits, node.value_sum, self.search.centered_squares.as_ref()?[index])
            }
            NodeRef::Shared(node) => {
                let node = node?;
                let snapshot = node.snapshot();
                (snapshot.visits, snapshot.value_sum, node.squares())
            }
        };
        if visits == 0 || edge_visits == 0 {
            return None;
        }
        let n = edge_visits as f64;
        // 2 乗和は勝率 0.5 からの偏差なので、平均も同じ原点で測れば手番の向きに依らない。
        let mean = sum / visits as f64 - 0.5;
        let mean_sq = mean * mean;
        let observed = (squares / visits as f64).max(mean_sq + 1e-8);
        let prior_weight = 1.0 / (n * n);
        let blended = (observed * n + (observed + MAX_LCB_STDEV * MAX_LCB_STDEV) * prior_weight)
            / (n + prior_weight);
        let effective = (n + prior_weight).powi(2) / (n + prior_weight * prior_weight);
        Some(((blended - mean_sq).max(0.0) / effective).sqrt())
    }

    pub(super) fn final_edge(&self, index: NodeRef<'a>, ply: i32) -> Option<EdgeRef<'a>> {
        if ply > 0
            && ply as u32 <= self.search.config.random_ply
            && let Some(edge) = self.random_edge(index, ply, opening_draw)
        {
            return Some(edge);
        }
        self.choose_edge(index, true, usize::from(index != self.root()))
    }

    pub(super) fn random_edge(
        &self,
        index: NodeRef<'a>,
        ply: i32,
        draw: impl FnOnce() -> f64,
    ) -> Option<EdgeRef<'a>> {
        let root = self.node(index);
        if root.outcome.is_some() || self.edge_ids(index).any(|i| self.rank(i) == 2) {
            return self.choose_edge(index, true, usize::from(index != self.root()));
        }
        let mut indices: Vec<_> = self.edge_ids(index).filter(|&i| self.rank(i) == 1).collect();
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

/// 固定の分散の方式で使う、勝率尺度の標準偏差。
const FIXED_LCB_STDEV: f64 = 0.25;
/// 0〜1 の勝率がとり得る最大の標準偏差。
const MAX_LCB_STDEV: f64 = 0.5;

fn compare_edge_keys(a: (u8, i32, u64, f32), b: (u8, i32, u64, f32)) -> std::cmp::Ordering {
    a.0.cmp(&b.0)
        .then(a.1.cmp(&b.1))
        .then(a.2.cmp(&b.2))
        .then_with(|| a.3.total_cmp(&b.3))
}
