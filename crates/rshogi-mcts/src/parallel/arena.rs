use std::sync::atomic::{
    AtomicBool, AtomicU32, AtomicU64, AtomicUsize,
    Ordering::{AcqRel, Acquire, Relaxed, Release},
};
use std::sync::{Mutex, MutexGuard, OnceLock, TryLockError};

use anyhow::Context;

use super::*;

const CHUNK_LEN: usize = 2048;
const NO_CHILD: usize = usize::MAX;
const INITIAL_HEADROOM: usize = 2 * CHUNK_LEN;
const START_PREPARE_LIMIT: usize = 4 * CHUNK_LEN;
const REFILL_HEADROOM: usize = 4 * CHUNK_LEN;

#[cfg(debug_assertions)]
thread_local! {
    pub(super) static SEARCH_WORKER: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

#[derive(Debug, PartialEq, Eq)]
pub(super) enum CapacityError {
    Unprepared,
    Full,
}

fn update_capacity(
    counter: &AtomicUsize,
    update: impl Fn(usize) -> Result<usize, CapacityError>,
) -> Result<usize, CapacityError> {
    let mut current = counter.load(Acquire);
    loop {
        let next = update(current)?;
        match counter.compare_exchange_weak(current, next, AcqRel, Acquire) {
            Ok(_) => return Ok(current),
            Err(observed) => current = observed,
        }
    }
}

struct Arena<T> {
    chunks: Vec<OnceLock<Vec<T>>>,
    limit: usize,
    len: AtomicUsize,
    initialized: AtomicUsize,
    refill_failed: AtomicBool,
}

impl<T: Default> Arena<T> {
    fn new(limit: usize) -> Result<Self> {
        let count = limit.div_ceil(CHUNK_LEN);
        let mut chunks = Vec::new();
        chunks.try_reserve_exact(count)?;
        chunks.resize_with(count, OnceLock::new);
        Ok(Self {
            chunks,
            limit,
            len: AtomicUsize::new(0),
            initialized: AtomicUsize::new(0),
            refill_failed: AtomicBool::new(false),
        })
    }

    // 区画を初期化するのは調停役のみ。公開済みの区画はワーカーが同時に参照する。
    fn prepare(&self, end: usize, interrupted: &impl Fn() -> bool) -> Option<()> {
        #[cfg(debug_assertions)]
        debug_assert!(!SEARCH_WORKER.get(), "search worker must not prepare arena chunks");

        let required = end.min(self.limit).div_ceil(CHUNK_LEN);
        for index in self.initialized.load(Relaxed)..required {
            if interrupted() {
                break;
            }
            let len = (self.limit - index * CHUNK_LEN).min(CHUNK_LEN);
            let mut chunk = Vec::new();
            chunk.try_reserve_exact(len).ok()?;
            chunk.resize_with(len, T::default);
            self.chunks[index].set(chunk).ok().expect("new chunk");
            self.initialized.store(index + 1, Release);
        }
        Some(())
    }

    fn prepared(&self) -> usize {
        (self.initialized.load(Acquire) * CHUNK_LEN).min(self.limit)
    }

    fn checked_end(&self, used: usize, count: usize) -> Result<usize, CapacityError> {
        let end = used
            .checked_add(count)
            .filter(|&end| end <= self.limit)
            .ok_or(CapacityError::Full)?;
        if end > self.prepared() {
            return Err(if self.refill_failed.load(Acquire) && end > self.prepared() {
                CapacityError::Full
            } else {
                CapacityError::Unprepared
            });
        }
        Ok(end)
    }

    fn allocate_prepared(&self, count: usize) -> Result<usize, CapacityError> {
        update_capacity(&self.len, |len| self.checked_end(len, count))
    }

    fn crosses_refill_threshold(&self, used: usize, count: usize) -> bool {
        let prepared = self.prepared();
        let threshold = prepared.saturating_sub(CHUNK_LEN);
        prepared < self.limit && used <= threshold && used + count > threshold
    }

    fn refill_needed(&self, used: usize) -> bool {
        let prepared = self.prepared();
        prepared < self.limit
            && prepared.saturating_sub(used) < CHUNK_LEN
            && !self.refill_failed.load(Relaxed)
    }

    fn refill(&self, used: usize, demand: usize, interrupted: &impl Fn() -> bool) {
        if self.refill_needed(used)
            && self
                .prepare(used.saturating_add(demand.max(REFILL_HEADROOM)), interrupted)
                .is_none()
        {
            // 確保できた区画は使い切れるよう、未確保の枠を要求されたときだけ上限を返す。
            self.refill_failed.store(true, Release);
        }
    }

    fn prepare_search(&self, used: usize, growth: usize, interrupted: &impl Fn() -> bool) {
        self.refill_failed.store(false, Relaxed);
        let end = used
            .saturating_add(if growth == 0 {
                INITIAL_HEADROOM
            } else {
                growth
            })
            .min(self.prepared().saturating_add(START_PREPARE_LIMIT));
        let _ = self.prepare(end, interrupted);
    }

    fn get(&self, id: usize) -> &T {
        &self.chunks[id / CHUNK_LEN].get().expect("published chunk")[id % CHUNK_LEN]
    }

    fn get_mut(&mut self, id: usize) -> &mut T {
        &mut self.chunks[id / CHUNK_LEN].get_mut().expect("initialized chunk")[id % CHUNK_LEN]
    }

    fn move_down(&mut self, old: usize, new: usize) {
        if old != new {
            debug_assert!(new < old);
            *self.get_mut(new) = std::mem::take(self.get_mut(old));
        }
    }

    fn move_range_down(&mut self, range: std::ops::Range<usize>, mut new: usize) {
        let mut old = range.start;
        if range.is_empty() || old == new {
            return;
        }
        debug_assert!(new < old);
        while old < range.end {
            let (old_chunk, from) = (old / CHUNK_LEN, old % CHUNK_LEN);
            let (new_chunk, to) = (new / CHUNK_LEN, new % CHUNK_LEN);
            let count = (range.end - old).min(CHUNK_LEN - from).min(CHUNK_LEN - to);
            let count = if old_chunk == new_chunk {
                let count = count.min(from - to);
                let chunk = self.chunks[old_chunk].get_mut().expect("initialized chunk");
                let (left, right) = chunk.split_at_mut(from);
                left[to..to + count].swap_with_slice(&mut right[..count]);
                count
            } else {
                let (left, right) = self.chunks.split_at_mut(old_chunk);
                let dest = left[new_chunk].get_mut().expect("destination chunk");
                let source = right[0].get_mut().expect("source chunk");
                dest[to..to + count].swap_with_slice(&mut source[from..from + count]);
                count
            };
            old += count;
            new += count;
        }
    }

    fn truncate(
        &mut self,
        len: usize,
        interrupt: &impl Fn() -> Result<(), reuse::Discard>,
    ) -> Result<(), reuse::Discard> {
        let old = *self.len.get_mut();
        if len < old {
            for index in len / CHUNK_LEN..old.div_ceil(CHUNK_LEN) {
                interrupt()?;
                let start = index * CHUNK_LEN;
                let chunk = self.chunks[index].get_mut().expect("used chunk");
                chunk[len.saturating_sub(start)..(old - start).min(CHUNK_LEN)]
                    .fill_with(T::default);
            }
        }
        *self.len.get_mut() = len;
        Ok(())
    }

    fn clear(&mut self) {
        let _ = self.truncate(0, &|| Ok(()));
    }

    fn release(&mut self, keep: usize) {
        for chunk in &mut self.chunks[keep..*self.initialized.get_mut()] {
            *chunk = OnceLock::new();
        }
        *self.initialized.get_mut() = keep;
        *self.len.get_mut() = (*self.len.get_mut()).min(keep * CHUNK_LEN);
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
        let visits = self.visits.load(Relaxed);
        let sum = f64::from_bits(self.sum.load(Relaxed));
        // 別のワーカーが和を先に更新すると、訪問数より新しい統計が見える。
        (visits, sum.min(visits as f64))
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

    fn metadata_mut(&mut self) -> &mut Metadata {
        self.metadata.get_mut().unwrap_or_else(|error| error.into_inner())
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
}

pub(crate) fn limits(bytes: usize) -> (usize, usize) {
    let node_size =
        size_of::<SharedNode>() + size_of::<OnceLock<Vec<SharedNode>>>().div_ceil(CHUNK_LEN);
    let edge_size = size_of::<OnceLock<SharedEdge>>()
        + size_of::<OnceLock<Vec<OnceLock<SharedEdge>>>>().div_ceil(CHUNK_LEN);
    let nodes = bytes / 4 / node_size;
    (nodes, (bytes - nodes * node_size) / edge_size)
}

pub(crate) struct Tree {
    nodes: Arena<SharedNode>,
    edges: Arena<OnceLock<SharedEdge>>,
    available_edges: AtomicUsize,
    root: usize,
    unreachable_nodes: usize,
    game_repetition: AtomicBool,
    growth_history: [(usize, usize); 4],
    next_growth: usize,
    pub start_space: (usize, usize),
    pub start_compaction: Option<Duration>,
}

impl Tree {
    pub fn new(node_limit: usize, edge_limit: usize) -> Result<Self> {
        let tree = Self {
            nodes: Arena::new(node_limit)?,
            edges: Arena::new(edge_limit)?,
            available_edges: AtomicUsize::new(edge_limit),
            root: 0,
            unreachable_nodes: 0,
            game_repetition: Default::default(),
            growth_history: [(0, 0); 4],
            next_growth: 0,
            start_space: (node_limit - 1, edge_limit),
            start_compaction: None,
        };
        tree.nodes.prepare(1, &|| false).context("cannot allocate shared tree root")?;
        tree.add_node().ok().context("cannot reserve shared tree root")?;
        Ok(tree)
    }

    pub fn reset(&mut self) {
        self.nodes.clear();
        *self.nodes.len.get_mut() = 1;
        self.edges.clear();
        *self.available_edges.get_mut() = self.edges.limit;
        self.root = 0;
        self.unreachable_nodes = 0;
        *self.game_repetition.get_mut() = false;
    }

    pub fn release(&mut self) {
        self.nodes.release(1);
        self.edges.release(0);
        self.growth_history.fill((0, 0));
        self.next_growth = 0;
        self.reset();
    }

    pub fn set_terminal(&mut self, terminal: Terminal) {
        self.record_scope(terminal.scope);
        let root = self.nodes.get_mut(self.root);
        let mut state = root.state();
        let metadata = root.metadata_mut();
        metadata.scope = terminal.scope;
        if !terminal.leaf_value_only {
            metadata.declaration_move = terminal.declaration_move;
            state.outcome = terminal.outcome;
        }
        root.publish(state);
    }

    #[cfg(test)]
    pub fn from_search(search: &Search) -> Result<Self> {
        let mut tree = Self::new(search.node_limit, search.edge_limit)?;
        tree.nodes
            .prepare(search.nodes.len(), &|| false)
            .context("cannot allocate nodes")?;
        tree.edges
            .prepare(search.edges.len(), &|| false)
            .context("cannot allocate edges")?;
        *tree.nodes.len.get_mut() = search.nodes.len();
        *tree.edges.len.get_mut() = search.edges.len();
        *tree.available_edges.get_mut() = search.edge_limit - search.edges.len();
        for (id, &node) in search.nodes.iter().enumerate() {
            tree.record_scope(node.terminal_scope);
            let shared = tree.nodes.get_mut(id);
            *shared.metadata_mut() = Metadata {
                first: node.first_edge,
                count: node.edge_count,
                static_value: node.static_value,
                scope: node.terminal_scope,
                declaration_move: node.declaration_move,
                mate: search.leaf_mate.as_ref().map_or(mate::Record::Unsearched, |m| m.records[id]),
                selected_prior: search.selected_prior.as_ref().map_or(0.0, |p| p[id]),
            };
            shared.stats.store(node.visits, node.value_sum);
            if let Some(squares) = &search.centered_squares {
                *shared.squares.get_mut() = squares[id].to_bits();
            }
            shared.publish(State {
                stage: if node.expanded {
                    Stage::Expanded
                } else {
                    Stage::Fresh
                },
                outcome: node.outcome,
                proof: search.proofs.as_ref().map_or(Proof::UNKNOWN, |p| p[id]),
            });
        }
        for (id, &edge) in search.edges.iter().enumerate() {
            *tree.edges.get_mut(id) = OnceLock::from(SharedEdge::new(edge));
        }
        Ok(tree)
    }

    pub fn root(&self) -> usize {
        self.root
    }

    pub fn set_root(&mut self, root: usize, live_nodes: Option<usize>) {
        self.root = root;
        if let Some(live_nodes) = live_nodes {
            self.unreachable_nodes = self.node_count() - live_nodes;
        }
    }

    pub fn live_node_count(&self) -> usize {
        self.node_count() - self.unreachable_nodes
    }

    pub fn record_scope(&self, scope: TerminalScope) {
        if scope == TerminalScope::GameRepetition {
            self.game_repetition.store(true, Relaxed);
        }
    }

    pub fn may_have_game_repetition(&self) -> bool {
        self.game_repetition.load(Relaxed)
    }

    pub(super) fn node(&self, id: usize) -> &SharedNode {
        self.nodes.get(id)
    }

    pub(super) fn edge(&self, id: usize) -> &SharedEdge {
        self.edges.get(id).get().expect("published edge")
    }

    pub fn reuse_node(&mut self, id: usize) -> (std::ops::Range<usize>, TerminalScope) {
        let metadata = self.nodes.get_mut(id).metadata_mut();
        (metadata.edges(), metadata.scope)
    }

    pub fn edge_child(&self, id: usize) -> Option<usize> {
        self.edge(id).child()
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

    pub(super) fn add_node(&self) -> Result<usize, CapacityError> {
        self.nodes.allocate_prepared(1)
    }

    pub(super) fn node_refill_due(&self, child: usize) -> bool {
        self.nodes.crosses_refill_threshold(child, 1)
    }

    pub(super) fn node_capacity(&self) -> Result<(), CapacityError> {
        self.nodes.checked_end(self.node_count(), 1).map(|_| ())
    }

    pub(crate) fn prepared_bytes(&self) -> usize {
        self.nodes.prepared() * size_of::<SharedNode>()
            + self.edges.prepared() * size_of::<OnceLock<SharedEdge>>()
    }

    pub(super) fn prepare_search(&self, interrupted: &impl Fn() -> bool) {
        let (nodes, edges) = self.forecast_growth();
        self.nodes.prepare_search(self.node_count(), nodes, interrupted);
        self.edges.prepare_search(self.edge_count(), edges, interrupted);
    }

    pub(crate) fn prepare_next_search(&self, reuse: bool, interrupted: &impl Fn() -> bool) {
        let occupied = if reuse {
            (self.node_count(), self.edge_count())
        } else {
            (1, 0)
        };
        let _ = self.prepare_capacity(occupied, self.forecast_growth(), interrupted);
    }

    fn forecast_growth(&self) -> (usize, usize) {
        let forecast = |growth: usize| growth.saturating_add(growth.div_ceil(2));
        let (nodes, edges) = self
            .growth_history
            .iter()
            .fold((0, 0), |(nodes, edges), &(n, e)| (nodes.max(n), edges.max(e)));
        (forecast(nodes), forecast(edges))
    }

    fn prepare_capacity(
        &self,
        (nodes, edges): (usize, usize),
        (new_nodes, new_edges): (usize, usize),
        interrupted: &impl Fn() -> bool,
    ) -> Option<()> {
        self.nodes.prepare(nodes.saturating_add(new_nodes), interrupted)?;
        self.edges.prepare(edges.saturating_add(new_edges), interrupted)
    }

    pub(super) fn refill_needed(&self) -> bool {
        self.nodes.refill_needed(self.node_count())
            || self.edges.refill_needed(self.reserved_or_used_edges())
    }

    pub(super) fn refill(&self, batch_demand: usize, interrupted: &impl Fn() -> bool) {
        self.nodes.refill(self.node_count(), batch_demand, interrupted);
        self.edges.refill(
            self.reserved_or_used_edges(),
            batch_demand.saturating_mul(MAX_MOVES),
            interrupted,
        );
    }

    fn reserved_or_used_edges(&self) -> usize {
        self.edges.limit - self.available_edges.load(Relaxed)
    }

    pub fn free_space(&self) -> (usize, usize) {
        (self.nodes.limit - self.node_count(), self.edges.limit - self.edge_count())
    }

    #[cfg(test)]
    pub fn allocated_chunks(&self) -> (usize, usize) {
        (self.nodes.initialized.load(Relaxed), self.edges.initialized.load(Relaxed))
    }

    pub fn record_growth(&mut self) {
        let (nodes, edges) = self.free_space();
        self.growth_history[self.next_growth] =
            (self.start_space.0 - nodes, self.start_space.1 - edges);
        self.next_growth = (self.next_growth + 1) % self.growth_history.len();
    }

    pub fn needs_compaction(&self) -> bool {
        let (nodes, edges) = self.free_space();
        self.root != 0
            && self.growth_history.iter().any(|&(new_nodes, new_edges)| {
                nodes.saturating_mul(2) < new_nodes.saturating_mul(3)
                    || edges.saturating_mul(2) < new_edges.saturating_mul(3)
            })
    }

    pub fn node_count(&self) -> usize {
        self.nodes.len()
    }

    pub fn edge_count(&self) -> usize {
        self.edges.len()
    }

    pub(super) fn reserve_edges(&self, count: usize) -> Result<bool, CapacityError> {
        // 未反映のバッチも含め、公開済み容量の範囲内で枠を予約する。
        let left = update_capacity(&self.available_edges, |left| {
            let end = self.edges.checked_end(self.edges.limit - left, count)?;
            Ok(self.edges.limit - end)
        })?;
        Ok(self.edges.crosses_refill_threshold(self.edges.limit - left, count))
    }

    pub fn return_edges(&self, count: usize) {
        self.available_edges.fetch_add(count, Relaxed);
    }

    pub fn expand(&self, moves: &[Move], priors: &[f32]) -> usize {
        let first = self.edges.allocate_prepared(moves.len()).expect("reserved edge capacity");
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

    pub fn compact(
        &mut self,
        mut indices: Vec<usize>,
        interrupt: &impl Fn() -> Result<(), reuse::Discard>,
    ) -> Result<(), reuse::Discard> {
        use reuse::{Discard, check_interrupt, order_indices};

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
            self.edge_count(),
            |id| self.nodes.get_mut(id).metadata_mut().first,
            interrupt,
        )?;
        let mut dest = 0;
        let mut game_repetition = false;
        for (n, &old) in indices.iter().enumerate() {
            check_interrupt(n, interrupt)?;
            let metadata = self.nodes.get_mut(old).metadata_mut();
            game_repetition |= metadata.scope == TerminalScope::GameRepetition;
            self.edges.move_range_down(metadata.edges(), dest);
            metadata.first = dest;
            dest += metadata.count;
        }
        order_indices(&mut indices, &mut scratch, self.node_count(), |id| id, interrupt)?;
        // 子の旧添字を引けるよう、辺の開始位置を一時退避する。
        for (new, &old) in indices.iter().enumerate() {
            check_interrupt(new, interrupt)?;
            let metadata = self.nodes.get_mut(old).metadata_mut();
            scratch[new] = std::mem::replace(&mut metadata.first, new);
        }
        let mut remaining = dest;
        for chunk in &mut self.edges.chunks[..dest.div_ceil(CHUNK_LEN)] {
            interrupt()?;
            let chunk = chunk.get_mut().expect("initialized chunk");
            let count = remaining.min(chunk.len());
            for slot in &mut chunk[..count] {
                let child = slot.get_mut().expect("published edge").child.get_mut();
                if *child != NO_CHILD {
                    *child = self.nodes.get_mut(*child).metadata_mut().first;
                }
            }
            remaining -= count;
        }
        for (new, &old) in indices.iter().enumerate() {
            check_interrupt(new, interrupt)?;
            self.nodes.move_down(old, new);
            self.nodes.get_mut(new).metadata_mut().first = scratch[new];
        }
        self.edges.truncate(dest, interrupt)?;
        self.nodes.truncate(count, interrupt)?;
        *self.available_edges.get_mut() = self.edges.limit - dest;
        self.root = 0;
        self.unreachable_nodes = 0;
        *self.game_repetition.get_mut() = game_repetition;
        interrupt()
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Barrier;

    use super::*;

    #[cfg(debug_assertions)]
    #[test]
    #[should_panic(expected = "search worker must not prepare arena chunks")]
    fn arena_rejects_chunk_preparation_on_a_search_worker() {
        let arena = Arena::<usize>::new(CHUNK_LEN).unwrap();
        thread::spawn(move || {
            SEARCH_WORKER.set(true);
            arena.prepare(1, &|| false).unwrap();
        })
        .join()
        .unwrap_or_else(|panic| std::panic::resume_unwind(panic));
    }

    #[test]
    fn two_workers_allocate_distinct_nodes_at_chunk_boundary() -> Result<()> {
        let mut tree = Tree::new(CHUNK_LEN + 1, 1)?;
        let barrier = Barrier::new(2);
        for _ in 0..32 {
            tree.reset();
            tree.nodes.allocate_prepared(CHUNK_LEN - 2).unwrap();
            tree.nodes.prepare(CHUNK_LEN + 1, &|| false).unwrap();
            let mut ids = thread::scope(|scope| {
                let allocate = || {
                    barrier.wait();
                    tree.add_node()
                };
                let first = scope.spawn(allocate);
                let second = allocate();
                [first.join().unwrap().unwrap(), second.unwrap()]
            });
            ids.sort_unstable();
            assert_eq!(ids, [CHUNK_LEN - 1, CHUNK_LEN]);
            assert_eq!(tree.node_count(), CHUNK_LEN + 1);
            assert_eq!(tree.add_node(), Err(CapacityError::Full));
            tree.release();
        }
        Ok(())
    }

    #[test]
    fn arena_clear_keeps_chunks_and_defaults_reused_slots() -> Result<()> {
        let mut arena = Arena::<usize>::new(CHUNK_LEN * 2)?;
        let used = CHUNK_LEN + 3;
        assert_eq!(arena.allocate_prepared(used), Err(CapacityError::Unprepared));
        arena.prepare(used, &|| false).unwrap();
        arena.allocate_prepared(used).unwrap();
        let addresses = [0, 1].map(|i| arena.chunks[i].get().unwrap().as_ptr());
        for id in 0..used {
            *arena.get_mut(id) = id + 1;
        }

        arena.clear();
        assert_eq!(arena.len(), 0);
        arena.allocate_prepared(used + 1).unwrap();
        assert!((0..used + 1).all(|id| *arena.get(id) == 0));
        for (chunk, address) in arena.chunks.iter().zip(addresses) {
            assert_eq!(chunk.get().unwrap().as_ptr(), address);
        }
        Ok(())
    }

    #[test]
    fn arena_moves_overlapping_ranges_across_chunks() -> Result<()> {
        let mut arena = Arena::<usize>::new(CHUNK_LEN * 2)?;
        arena.prepare(CHUNK_LEN * 2, &|| false).unwrap();
        arena.allocate_prepared(CHUNK_LEN * 2).unwrap();
        for i in 0..arena.len() {
            *arena.get_mut(i) = i;
        }
        let first = CHUNK_LEN - 4;
        let dest = CHUNK_LEN - 8;
        arena.move_range_down(first..first + 17, dest);
        assert!((0..17).all(|i| *arena.get(dest + i) == first + i));
        Ok(())
    }

    #[test]
    fn post_search_preparation_uses_the_last_four_growth_samples() -> Result<()> {
        let mut tree = Tree::new(12 * CHUNK_LEN, 12 * CHUNK_LEN)?;
        for (nodes, edges) in [
            (7 * CHUNK_LEN, 7 * CHUNK_LEN),
            (2 * CHUNK_LEN, CHUNK_LEN),
            (CHUNK_LEN, 2 * CHUNK_LEN),
            (0, 0),
            (CHUNK_LEN, CHUNK_LEN),
        ] {
            let (free_nodes, free_edges) = tree.free_space();
            tree.start_space = (free_nodes + nodes, free_edges + edges);
            tree.record_growth();
        }
        *tree.nodes.len.get_mut() = CHUNK_LEN;
        tree.prepare_next_search(true, &|| false);
        assert_eq!(tree.allocated_chunks(), (4, 3));
        let before = tree.prepared_bytes();
        tree.prepare_search(&|| false);
        assert_eq!(tree.prepared_bytes(), before);
        Ok(())
    }

    #[test]
    fn post_search_preparation_can_stop_between_chunks() -> Result<()> {
        let mut tree = Tree::new(8 * CHUNK_LEN, 8 * CHUNK_LEN)?;
        tree.growth_history[0] = (3 * CHUNK_LEN, 3 * CHUNK_LEN);
        let chunks_initialized = std::cell::Cell::new(0);
        tree.prepare_next_search(false, &|| {
            let checked = chunks_initialized.get();
            chunks_initialized.set(checked + 1);
            checked != 0
        });
        assert_eq!(tree.allocated_chunks(), (2, 0));
        tree.prepare_search(&|| false);
        assert_eq!(tree.allocated_chunks(), (5, 4));
        Ok(())
    }

    #[test]
    fn compaction_keeps_proofs_and_statistics_across_chunk_boundaries() -> Result<()> {
        let old_root = CHUNK_LEN - 1;
        let old_child = CHUNK_LEN + 1;
        let old_leaf = CHUNK_LEN + 2;
        let mut serial = Search::new(Config {
            tree_memory_mb: 4,
            outcome_bounds: true,
            fpu_mode: FpuMode::Cumulative,
            stdev_scale: 0.5,
            leaf_mate_plies: 1,
            ..Config::default()
        })?;
        for _ in 0..=old_leaf {
            serial.push_node();
        }
        let first = Move::from_usi("G*1b").unwrap();
        serial.nodes[old_root].visits = 37;
        serial.nodes[old_root].value_sum = 21.5;
        serial.nodes[old_root].first_edge = CHUNK_LEN;
        serial.nodes[old_child].first_edge = CHUNK_LEN - 1;
        for id in [old_root, old_child] {
            serial.nodes[id].expanded = true;
            serial.nodes[id].edge_count = 1;
        }
        serial.nodes[old_leaf].outcome = Some(Outcome::Win);
        serial.proofs.as_mut().unwrap()[old_leaf].distance = 1;
        serial.leaf_mate.as_mut().unwrap().records[old_leaf] =
            mate::Record::Mate { first, distance: 1 };
        serial.centered_squares.as_mut().unwrap()[old_root] = 3.5;
        serial.selected_prior.as_mut().unwrap()[old_root] = 2.5;
        serial.edges.resize(
            CHUNK_LEN + 1,
            Edge {
                mv: first,
                prior: 0.25,
                visits: 13,
                value_sum: 7.0,
                child: None,
            },
        );
        serial.edges[CHUNK_LEN - 1].child = Some(old_leaf);
        serial.edges[CHUNK_LEN].child = Some(old_child);

        let mut tree = Tree::from_search(&serial)?;
        let initialized =
            (tree.nodes.initialized.load(Relaxed), tree.edges.initialized.load(Relaxed));
        tree.compact(vec![old_root, old_child, old_leaf], &|| Ok(())).unwrap();
        assert_eq!((tree.node_count(), tree.edge_count()), (3, 2));
        assert_eq!(
            (tree.nodes.initialized.load(Relaxed), tree.edges.initialized.load(Relaxed)),
            initialized
        );
        assert_eq!((tree.node(0).stats.read(), tree.node(0).squares()), ((37, 21.5), 3.5));
        assert_eq!(tree.node(0).lock(&LockWait::default()).selected_prior, 2.5);
        assert_eq!(tree.snapshot_node(0).first_edge, 1);
        assert_eq!(tree.snapshot_node(1).first_edge, 0);
        assert_eq!(tree.edge(1).child(), Some(1));
        assert_eq!(tree.edge(0).child(), Some(2));
        assert_eq!(tree.edge(1).stats.read(), (13, 7.0));
        assert_eq!(tree.result(2).0, Some(Outcome::Win));
        assert_eq!(tree.result(2).1.distance, 1);
        assert_eq!(tree.mate_move(2), Some(first));
        let new = tree.add_node().unwrap();
        assert_eq!(new, 3);
        assert_eq!(tree.node(new).stats.read(), (0, 0.0));
        tree.reserve_edges(1).unwrap();
        assert_eq!(tree.expand(&[first], &[1.0]), 2);
        assert_eq!(tree.edge(2).child(), None);
        tree.assert_no_reservations();
        Ok(())
    }
}
