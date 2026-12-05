use std::sync::atomic::{
    AtomicU32, AtomicU64, AtomicUsize,
    Ordering::{Acquire, Relaxed, Release},
};
use std::sync::{Mutex, MutexGuard, OnceLock, TryLockError};

use super::*;

const CHUNK_LEN: usize = 2048;
const NO_CHILD: usize = usize::MAX;

fn update_capacity(
    counter: &AtomicUsize,
    update: impl Fn(usize) -> Option<usize>,
) -> Option<usize> {
    let mut current = counter.load(Relaxed);
    loop {
        let next = update(current)?;
        match counter.compare_exchange_weak(current, next, Relaxed, Relaxed) {
            Ok(_) => return Some(current),
            Err(observed) => current = observed,
        }
    }
}

struct Arena<T> {
    chunks: Box<[OnceLock<Box<[T]>>]>,
    limit: usize,
    len: AtomicUsize,
}

impl<T: Default> Arena<T> {
    fn new(limit: usize) -> Self {
        Self {
            chunks: (0..limit.div_ceil(CHUNK_LEN)).map(|_| OnceLock::new()).collect(),
            limit,
            len: AtomicUsize::new(0),
        }
    }

    // 区画を一度だけ公開し、追加時にも以前の参照を保つ。
    fn chunk(&self, index: usize) -> &[T] {
        self.chunks[index].get_or_init(|| {
            let len = (self.limit - index * CHUNK_LEN).min(CHUNK_LEN);
            (0..len).map(|_| T::default()).collect()
        })
    }

    fn allocate(&self, count: usize) -> Option<usize> {
        let first = update_capacity(&self.len, |len| {
            len.checked_add(count).filter(|&end| end <= self.limit)
        })?;
        for index in first / CHUNK_LEN..=(first + count - 1) / CHUNK_LEN {
            self.chunk(index);
        }
        Some(first)
    }

    fn get(&self, id: usize) -> &T {
        &self.chunks[id / CHUNK_LEN].get().expect("published chunk")[id % CHUNK_LEN]
    }

    fn get_mut(&mut self, id: usize) -> &mut T {
        &mut self.chunks[id / CHUNK_LEN].get_mut().expect("initialized chunk")[id % CHUNK_LEN]
    }

    fn occupied_mut(&mut self) -> impl Iterator<Item = &mut T> {
        let len = *self.len.get_mut();
        self.chunks[..len.div_ceil(CHUNK_LEN)]
            .iter_mut()
            .flat_map(|chunk| chunk.get_mut().expect("initialized chunk").iter_mut())
            .take(len)
    }

    fn len(&self) -> usize {
        self.len.load(Relaxed)
    }
}

#[derive(Default)]
pub(super) struct Stats {
    visits: AtomicU64,
    sum: AtomicU64,
    pub pending: AtomicU32,
}

fn add_float(bits: &AtomicU64, value: f64) {
    let mut old = bits.load(Relaxed);
    loop {
        let new = (f64::from_bits(old) + value).to_bits();
        match bits.compare_exchange_weak(old, new, Relaxed, Relaxed) {
            Ok(_) => return,
            Err(current) => old = current,
        }
    }
}

impl Stats {
    fn store(&self, visits: u64, sum: f64) {
        self.visits.store(visits, Relaxed);
        self.sum.store(sum.to_bits(), Relaxed);
    }

    pub fn read(&self) -> (u64, f64) {
        (self.visits.load(Relaxed), f64::from_bits(self.sum.load(Relaxed)))
    }

    pub fn visits(&self) -> u64 {
        self.visits.load(Relaxed)
    }

    pub fn record(&self, value: f32) {
        add_float(&self.sum, f64::from(value));
        self.visits.fetch_add(1, Relaxed);
    }
}

#[derive(Clone, Copy)]
pub(super) struct Metadata {
    pub first: usize,
    pub count: usize,
    pub static_value: f32,
    pub scope: TerminalScope,
    pub declaration_move: Move,
    pub mate: mate::Record,
    pub selected_prior: f32,
}

impl Default for Metadata {
    fn default() -> Self {
        Self {
            first: 0,
            count: 0,
            static_value: 0.5,
            scope: TerminalScope::Position,
            declaration_move: Move::NONE,
            mate: mate::Record::Unsearched,
            selected_prior: 0.0,
        }
    }
}

impl Metadata {
    pub fn edges(self) -> std::ops::Range<usize> {
        self.first..self.first + self.count
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Stage {
    Fresh,
    Pending,
    Expanded,
}

#[derive(Clone, Copy)]
pub(super) struct State {
    pub stage: Stage,
    pub outcome: Option<Outcome>,
    pub proof: Proof,
}

impl State {
    const FRESH: Self = Self {
        stage: Stage::Fresh,
        outcome: None,
        proof: Proof::UNKNOWN,
    };

    fn bits(self) -> u32 {
        let stage = self.stage as u32;
        let outcome = match self.outcome {
            None => 0,
            Some(Outcome::Win) => 1,
            Some(Outcome::Loss) => 2,
            Some(Outcome::Draw) => 3,
        };
        stage
            | outcome << 2
            | ((self.proof.lower + 1) as u32) << 4
            | ((self.proof.upper + 1) as u32) << 6
            | u32::from(self.proof.distance) << 8
    }

    fn from_bits(bits: u32) -> Self {
        Self {
            stage: match bits & 3 {
                1 => Stage::Pending,
                2 => Stage::Expanded,
                _ => Stage::Fresh,
            },
            outcome: match (bits >> 2) & 3 {
                1 => Some(Outcome::Win),
                2 => Some(Outcome::Loss),
                3 => Some(Outcome::Draw),
                _ => None,
            },
            proof: Proof {
                lower: ((bits >> 4) & 3) as i8 - 1,
                upper: ((bits >> 6) & 3) as i8 - 1,
                distance: (bits >> 8) as u16,
            },
        }
    }
}

pub(super) struct SharedNode {
    metadata: Mutex<Metadata>,
    state: AtomicU32,
    pub stats: Stats,
    squares: AtomicU64,
}

impl Default for SharedNode {
    fn default() -> Self {
        Self {
            metadata: Mutex::default(),
            state: AtomicU32::new(State::FRESH.bits()),
            stats: Stats::default(),
            squares: AtomicU64::new(0),
        }
    }
}

impl SharedNode {
    // 子の証明を親のロック内から読み、親子のロックを同時に取得しない。
    pub fn state(&self) -> State {
        State::from_bits(self.state.load(Acquire))
    }

    pub fn publish(&self, state: State) {
        self.state.store(state.bits(), Release);
    }

    pub fn lock(&self, waits: &LockWait) -> MutexGuard<'_, Metadata> {
        match self.metadata.try_lock() {
            Ok(metadata) => metadata,
            Err(TryLockError::Poisoned(error)) => error.into_inner(),
            Err(TryLockError::WouldBlock) => {
                let start = Instant::now();
                let metadata = self.metadata.lock().unwrap_or_else(|error| error.into_inner());
                waits.count.fetch_add(1, Relaxed);
                waits.nanos.fetch_add(start.elapsed().as_nanos() as u64, Relaxed);
                metadata
            }
        }
    }

    pub fn snapshot(&self) -> Node {
        let metadata = self.metadata.lock().unwrap_or_else(|error| error.into_inner());
        let (visits, value_sum) = self.stats.read();
        Self::read_node(*metadata, self.state(), visits, value_sum)
    }

    pub fn mate_move(&self) -> Option<Move> {
        if self.state().outcome != Some(Outcome::Win) {
            return None;
        }
        let metadata = self.metadata.lock().unwrap_or_else(|error| error.into_inner());
        match metadata.mate {
            mate::Record::Mate { first, .. } => Some(first),
            _ => None,
        }
    }

    fn export(&mut self, search: &mut Search) -> Node {
        let metadata = *self.metadata.get_mut().unwrap_or_else(|error| error.into_inner());
        let state = State::from_bits(*self.state.get_mut());
        if let Some(proofs) = &mut search.proofs {
            proofs.push(state.proof);
        }
        if let Some(mate) = &mut search.leaf_mate {
            mate.records.push(metadata.mate);
        }
        if let Some(priors) = &mut search.selected_prior {
            priors.push(metadata.selected_prior);
        }
        if let Some(squares) = &mut search.centered_squares {
            squares.push(f64::from_bits(*self.squares.get_mut()));
        }
        Self::read_node(
            metadata,
            state,
            *self.stats.visits.get_mut(),
            f64::from_bits(*self.stats.sum.get_mut()),
        )
    }

    fn read_node(metadata: Metadata, state: State, visits: u64, value_sum: f64) -> Node {
        Node {
            first_edge: metadata.first,
            edge_count: metadata.count,
            expanded: state.stage == Stage::Expanded,
            terminal_scope: metadata.scope,
            static_value: metadata.static_value,
            declaration_move: metadata.declaration_move,
            outcome: state.outcome,
            visits,
            value_sum,
        }
    }

    pub fn squares(&self) -> f64 {
        f64::from_bits(self.squares.load(Relaxed))
    }

    pub fn record(&self, value: f32, variance: bool) {
        if variance {
            add_float(&self.squares, (f64::from(value) - 0.5).powi(2));
        }
        self.stats.record(value);
    }
}

#[derive(Default)]
pub(super) struct LockWait {
    pub count: AtomicU64,
    pub nanos: AtomicU64,
}

pub(super) struct SharedEdge {
    pub mv: Move,
    pub prior: f32,
    child: AtomicUsize,
    pub stats: Stats,
}

impl SharedEdge {
    pub fn child(&self) -> Option<usize> {
        let id = self.child.load(Acquire);
        (id != NO_CHILD).then_some(id)
    }

    pub fn set_child(&self, id: usize) {
        self.child.store(id, Release);
    }

    fn new(edge: Edge) -> Self {
        let stats = Stats::default();
        stats.store(edge.visits, edge.value_sum);
        Self {
            mv: edge.mv,
            prior: edge.prior,
            child: AtomicUsize::new(edge.child.unwrap_or(NO_CHILD)),
            stats,
        }
    }

    pub fn snapshot(&self) -> Edge {
        let (visits, value_sum) = self.stats.read();
        Edge {
            mv: self.mv,
            prior: self.prior,
            child: self.child(),
            visits,
            value_sum,
        }
    }

    fn export(&mut self) -> Edge {
        let child = *self.child.get_mut();
        Edge {
            mv: self.mv,
            prior: self.prior,
            child: (child != NO_CHILD).then_some(child),
            visits: *self.stats.visits.get_mut(),
            value_sum: f64::from_bits(*self.stats.sum.get_mut()),
        }
    }
}

pub(crate) fn limits(bytes: usize, config: &Config) -> (usize, usize) {
    // 再利用と最終 PV で使う直列形式への変換中は、両方の領域が存在する。
    let node_size = size_of::<SharedNode>()
        + size_of::<OnceLock<Box<[SharedNode]>>>().div_ceil(CHUNK_LEN)
        + size_of::<Node>()
        + usize::from(config.outcome_bounds || config.prefer_mate_distance) * size_of::<Proof>()
        + usize::from(config.fpu_mode == FpuMode::Cumulative) * size_of::<f32>()
        + usize::from(config.stdev_scale > 0.0) * size_of::<f64>()
        + usize::from(config.leaf_mate_plies > 0 || config.leaf_dfpn_nodes_limit > 0)
            * size_of::<mate::Record>();
    let edge_size = size_of::<OnceLock<SharedEdge>>()
        + size_of::<OnceLock<Box<[OnceLock<SharedEdge>]>>>().div_ceil(CHUNK_LEN)
        + size_of::<Edge>();
    let nodes = bytes / 4 / node_size;
    (nodes, (bytes - nodes * node_size) / edge_size)
}

pub(crate) struct Tree {
    nodes: Arena<SharedNode>,
    edges: Arena<OnceLock<SharedEdge>>,
    available_edges: AtomicUsize,
}

impl Tree {
    pub fn from_search(search: &Search, interrupted: impl Fn() -> bool) -> Option<Self> {
        let mut tree = Self {
            nodes: Arena::new(search.node_limit),
            edges: Arena::new(search.edge_limit),
            available_edges: AtomicUsize::new(search.edge_limit - search.edges.len()),
        };
        *tree.nodes.len.get_mut() = search.nodes.len();
        *tree.edges.len.get_mut() = search.edges.len();
        for (id, &node) in search.nodes.iter().enumerate() {
            if id.is_multiple_of(CHUNK_LEN) {
                if interrupted() {
                    return None;
                }
                tree.nodes.chunk(id / CHUNK_LEN);
            }
            let shared = tree.nodes.get_mut(id);
            *shared.metadata.get_mut().expect("new node") = Metadata {
                first: node.first_edge,
                count: node.edge_count,
                static_value: node.static_value,
                scope: node.terminal_scope,
                declaration_move: node.declaration_move,
                mate: search.leaf_mate.as_ref().map_or(mate::Record::Unsearched, |m| m.records[id]),
                selected_prior: search.selected_prior.as_ref().map_or(0.0, |p| p[id]),
            };
            *shared.stats.visits.get_mut() = node.visits;
            *shared.stats.sum.get_mut() = node.value_sum.to_bits();
            if let Some(squares) = &search.centered_squares {
                *shared.squares.get_mut() = squares[id].to_bits();
            }
            *shared.state.get_mut() = State {
                stage: if node.expanded {
                    Stage::Expanded
                } else {
                    Stage::Fresh
                },
                outcome: node.outcome,
                proof: search.proofs.as_ref().map_or(Proof::UNKNOWN, |p| p[id]),
            }
            .bits();
        }
        for (id, &edge) in search.edges.iter().enumerate() {
            if id.is_multiple_of(CHUNK_LEN) {
                if interrupted() {
                    return None;
                }
                tree.edges.chunk(id / CHUNK_LEN);
            }
            *tree.edges.get_mut(id) = OnceLock::from(SharedEdge::new(edge));
        }
        Some(tree)
    }

    pub(super) fn node(&self, id: usize) -> &SharedNode {
        self.nodes.get(id)
    }

    pub(super) fn edge(&self, id: usize) -> &SharedEdge {
        self.edges.get(id).get().expect("published edge")
    }

    pub(crate) fn snapshot_node(&self, id: usize) -> Node {
        self.node(id).snapshot()
    }

    pub(crate) fn snapshot_edge(&self, id: usize) -> Edge {
        self.edge(id).snapshot()
    }

    pub(crate) fn result(&self, id: usize) -> (Option<Outcome>, Proof) {
        let state = self.node(id).state();
        (state.outcome, state.proof)
    }

    pub(crate) fn mate_move(&self, id: usize) -> Option<Move> {
        self.node(id).mate_move()
    }

    pub fn add_node(&self) -> Option<usize> {
        self.nodes.allocate(1)
    }

    pub fn node_count(&self) -> usize {
        self.nodes.len()
    }

    pub fn edge_count(&self) -> usize {
        self.edges.len()
    }

    pub fn reserve_edges(&self, count: usize) -> bool {
        update_capacity(&self.available_edges, |left| left.checked_sub(count)).is_some()
    }

    pub fn return_edges(&self, count: usize) {
        self.available_edges.fetch_add(count, Relaxed);
    }

    pub fn expand(&self, moves: &[Move], priors: &[f32]) -> usize {
        let first = self.edges.allocate(moves.len()).expect("reserved edge capacity");
        for (id, (&mv, &prior)) in moves.iter().zip(priors).enumerate() {
            let edge = Edge {
                mv,
                prior,
                child: None,
                visits: 0,
                value_sum: 0.0,
            };
            self.edges.get(first + id).set(SharedEdge::new(edge)).ok().expect("new edge");
        }
        first
    }

    pub fn assert_no_reservations(&self) {
        #[cfg(debug_assertions)]
        {
            for id in 0..self.node_count() {
                debug_assert_eq!(self.node(id).stats.pending.load(Relaxed), 0);
            }
            for id in 0..self.edge_count() {
                debug_assert_eq!(self.edge(id).stats.pending.load(Relaxed), 0);
            }
            debug_assert_eq!(
                self.available_edges.load(Relaxed) + self.edge_count(),
                self.edges.limit
            );
        }
    }

    pub fn export(
        &mut self,
        search: &mut Search,
        interrupt: &impl Fn() -> Result<(), reuse::Discard>,
    ) -> Result<(), reuse::Discard> {
        clear(search);
        for (i, node) in self.nodes.occupied_mut().enumerate() {
            if i.is_multiple_of(256) {
                interrupt()?;
            }
            let node = node.export(search);
            search.nodes.push(node);
        }
        for (i, slot) in self.edges.occupied_mut().enumerate() {
            if i.is_multiple_of(CHUNK_LEN) {
                interrupt()?;
            }
            search.edges.push(slot.get_mut().expect("published edge").export());
        }
        Ok(())
    }

    pub fn export_subtree(
        &mut self,
        search: &mut Search,
        indices: &[usize],
        interrupt: &impl Fn() -> Result<(), reuse::Discard>,
    ) -> Result<(), reuse::Discard> {
        let mut first_edges = Vec::new();
        first_edges
            .try_reserve_exact(indices.len())
            .map_err(|_| reuse::Discard::Allocation)?;
        // 元の木は破棄されるため、辺の位置を退避して旧節点に新しい添字を記録できる。
        for (new, &old) in indices.iter().enumerate() {
            if new.is_multiple_of(256) {
                interrupt()?;
            }
            let metadata =
                self.nodes.get_mut(old).metadata.get_mut().expect("joined search worker");
            first_edges.push(std::mem::replace(&mut metadata.first, new));
        }
        clear(search);
        for (new, (&old, first)) in indices.iter().zip(first_edges).enumerate() {
            if new.is_multiple_of(256) {
                interrupt()?;
            }
            let mut node = self.nodes.get_mut(old).export(search);
            node.first_edge = search.edges.len();
            search.nodes.push(node);
            for i in first..first + node.edge_count {
                let mut edge = self.edges.get_mut(i).get_mut().expect("published edge").export();
                if let Some(child) = &mut edge.child {
                    *child = self
                        .nodes
                        .get_mut(*child)
                        .metadata
                        .get_mut()
                        .expect("joined search worker")
                        .first;
                }
                search.edges.push(edge);
            }
        }
        interrupt()
    }
}

pub(super) fn clear(search: &mut Search) {
    search.nodes.clear();
    search.edges.clear();
    if let Some(proofs) = &mut search.proofs {
        proofs.clear();
    }
    if let Some(mate) = &mut search.leaf_mate {
        mate.records.clear();
    }
    if let Some(priors) = &mut search.selected_prior {
        priors.clear();
    }
    if let Some(squares) = &mut search.centered_squares {
        squares.clear();
    }
}
