use std::sync::atomic::{
    AtomicBool, AtomicU32, AtomicU64, AtomicUsize,
    Ordering::{AcqRel, Acquire, Relaxed, Release},
};
use std::sync::{Mutex, MutexGuard, OnceLock, TryLockError};

use anyhow::Context;
use rshogi_core::types::{Piece, PieceType};

use super::*;

const CHUNK_LEN: usize = 2048;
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

const _: () = assert!(MAX_MOVES < CHUNK_LEN);
const NO_CHILD: u32 = u32::MAX;

fn chunk_start(first: usize, count: usize) -> usize {
    debug_assert!(count <= CHUNK_LEN);
    if count <= CHUNK_LEN - first % CHUNK_LEN {
        first
    } else {
        first.next_multiple_of(CHUNK_LEN)
    }
}

fn edge_reservation(count: usize) -> usize {
    // 予約時に収まる区画でも先に別の予約が反映されると末尾を飛ばす。
    // 予約ごとに最大 count - 1 本の余りを見込み、反映後に使わなかった分を返す。
    count + count.saturating_sub(1)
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

    fn slice(&self, first: usize, count: usize) -> &[T] {
        if count == 0 {
            return &[];
        }
        let offset = first % CHUNK_LEN;
        &self.chunks[first / CHUNK_LEN].get().expect("published chunk")[offset..offset + count]
    }

    fn slice_mut(&mut self, first: usize, count: usize) -> &mut [T] {
        if count == 0 {
            return &mut [];
        }
        let offset = first % CHUNK_LEN;
        &mut self.chunks[first / CHUNK_LEN].get_mut().expect("initialized chunk")
            [offset..offset + count]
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
    #[cfg(test)]
    fn store(&self, visits: u64, sum: f64) {
        self.visits.store(visits, Relaxed);
        self.sum.store(sum.to_bits(), Relaxed);
    }

    pub fn read(&self) -> (u64, f64) {
        let visits = self.visits();
        // 別のワーカーが和を先に更新すると、訪問数より新しい統計が見える。
        (visits, self.sum().min(visits as f64))
    }

    pub fn visits(&self) -> u64 {
        self.visits.load(Relaxed)
    }

    pub fn sum(&self) -> f64 {
        f64::from_bits(self.sum.load(Relaxed))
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
    pub touched_end: u16,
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
            touched_end: 0,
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
            touched_end: metadata.touched_end,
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
    sum: AtomicU64,
    visits: AtomicU64,
    pub pending: AtomicU32,
    move_and_outcome: AtomicU32,
    prior: AtomicU32,
    child: AtomicU32,
}

const _: () = assert!(size_of::<SharedEdge>() == 32);

impl Default for SharedEdge {
    fn default() -> Self {
        Self {
            sum: AtomicU64::new(0),
            visits: AtomicU64::new(0),
            pending: AtomicU32::new(0),
            move_and_outcome: AtomicU32::new(0),
            prior: AtomicU32::new(0),
            child: AtomicU32::new(NO_CHILD),
        }
    }
}

impl SharedEdge {
    const WIN: u32 = 1 << 24;
    const LOSS: u32 = 2 << 24;

    pub fn child(&self) -> Option<usize> {
        let id = self.child.load(Acquire);
        (id != NO_CHILD).then_some(id as usize)
    }

    pub fn set_child(&self, id: usize) {
        debug_assert!(id < NO_CHILD as usize);
        self.child.store(id as u32, Release);
    }

    pub fn mv(&self) -> Move {
        let bits = self.move_and_outcome.load(Relaxed);
        let mv = Move::from_u16(bits as u16);
        let piece = (bits >> 16) as u8;
        match PieceType::from_u8(piece & 15) {
            Some(kind) => {
                let color = if piece & 16 == 0 {
                    Color::Black
                } else {
                    Color::White
                };
                mv.with_piece(Piece::new(color, kind))
            }
            None => mv,
        }
    }

    pub fn prior(&self) -> f32 {
        f32::from_bits(self.prior.load(Relaxed))
    }

    pub fn outcome(&self) -> Option<Outcome> {
        match self.move_and_outcome.load(Acquire) >> 24 {
            1 => Some(Outcome::Win),
            2 => Some(Outcome::Loss),
            _ => None,
        }
    }

    pub fn set_outcome(&self, outcome: Option<Outcome>) {
        let flag = match outcome {
            Some(Outcome::Win) => Self::WIN,
            Some(Outcome::Loss) => Self::LOSS,
            _ => 0,
        };
        let mv = self.move_and_outcome.load(Relaxed) & 0x00ff_ffff;
        self.move_and_outcome.store(mv | flag, Release);
    }

    pub fn visits(&self) -> u64 {
        self.visits.load(Relaxed)
    }

    pub fn sum(&self) -> f64 {
        f64::from_bits(self.sum.load(Relaxed))
    }

    pub fn record(&self, value: f32) {
        add_float(&self.sum, f64::from(value));
        self.visits.fetch_add(1, Relaxed);
    }

    fn initialize(&self, edge: Edge) {
        // 展開範囲は一意に割り当て、節点の Release 公開まで他のワーカーから参照されない。
        debug_assert_eq!(edge.mv.raw32() >> 24, 0);
        self.move_and_outcome.store(edge.mv.raw32(), Relaxed);
        self.prior.store(edge.prior.to_bits(), Relaxed);
        self.child.store(edge.child.map_or(NO_CHILD, |id| id as u32), Relaxed);
        self.visits.store(edge.visits, Relaxed);
        self.sum.store(edge.value_sum.to_bits(), Relaxed);
        self.pending.store(0, Relaxed);
    }

    pub fn snapshot(&self) -> Edge {
        let visits = self.visits();
        Edge {
            mv: self.mv(),
            prior: self.prior(),
            child: self.child(),
            visits,
            value_sum: self.sum().min(visits as f64),
        }
    }
}

pub(crate) fn limits(bytes: usize) -> (usize, usize) {
    let node_size =
        size_of::<SharedNode>() + size_of::<OnceLock<Vec<SharedNode>>>().div_ceil(CHUNK_LEN);
    let edge_size =
        size_of::<SharedEdge>() + size_of::<OnceLock<Vec<SharedEdge>>>().div_ceil(CHUNK_LEN);
    let nodes = (bytes / 4 / node_size).min(NO_CHILD as usize);
    (nodes, (bytes - nodes * node_size) / edge_size)
}

pub(crate) struct Tree {
    nodes: Arena<SharedNode>,
    edges: Arena<SharedEdge>,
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
        ensure!(node_limit <= NO_CHILD as usize, "shared tree node limit exceeds u32");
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
        *tree.nodes.len.get_mut() = search.nodes.len();
        for (id, &node) in search.nodes.iter().enumerate() {
            tree.record_scope(node.terminal_scope);
            let shared = tree.nodes.get_mut(id);
            *shared.metadata_mut() = Metadata {
                first: node.first_edge,
                count: node.edge_count,
                touched_end: node.touched_end,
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
        let mut expanded: Vec<_> = search
            .nodes
            .iter()
            .enumerate()
            .filter(|(_, node)| node.edge_count != 0)
            .collect();
        expanded.sort_unstable_by_key(|(_, node)| node.first_edge);
        for (id, node) in expanded {
            let count = node.edge_count;
            let first = chunk_start(tree.edge_count(), count);
            let end = first + count;
            ensure!(end <= tree.edges.limit, "edge limit exceeded");
            tree.edges.prepare(end, &|| false).context("cannot allocate edges")?;
            *tree.edges.len.get_mut() = end;
            for (slot, &edge) in tree
                .edges
                .slice(first, count)
                .iter()
                .zip(&search.edges[node.first_edge..node.first_edge + count])
            {
                slot.initialize(edge);
                if let Some(child) = edge.child {
                    slot.set_outcome(search.nodes[child].outcome);
                }
            }
            tree.nodes.get_mut(id).metadata_mut().first = first;
        }
        *tree.available_edges.get_mut() = tree.edges.limit - tree.edge_count();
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
        self.edges.get(id)
    }

    pub(super) fn edges(&self, metadata: &Metadata) -> &[SharedEdge] {
        self.edges.slice(metadata.first, metadata.count)
    }

    pub fn reuse_node(
        &mut self,
        id: usize,
    ) -> (usize, TerminalScope, impl Iterator<Item = usize> + '_) {
        let metadata = *self.nodes.get_mut(id).metadata_mut();
        (
            metadata.count,
            metadata.scope,
            self.edges(&metadata).iter().filter_map(SharedEdge::child),
        )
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
            + self.edges.prepared() * size_of::<SharedEdge>()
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
            batch_demand.saturating_mul(edge_reservation(MAX_MOVES)),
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

    pub fn exceeds_reuse_budget(&self) -> bool {
        self.node_count() > self.nodes.limit / 2 || self.edge_count() > self.edges.limit / 2
    }

    pub fn node_count(&self) -> usize {
        self.nodes.len()
    }

    pub fn edge_count(&self) -> usize {
        self.edges.len()
    }

    pub(super) fn reserve_edges(&self, count: usize) -> Result<bool, CapacityError> {
        // 未反映のバッチと区画末尾の余りを含め、公開済み容量の範囲内で予約する。
        let count = edge_reservation(count);
        let left = update_capacity(&self.available_edges, |left| {
            let end = self.edges.checked_end(self.edges.limit - left, count)?;
            Ok(self.edges.limit - end)
        })?;
        Ok(self.edges.crosses_refill_threshold(self.edges.limit - left, count))
    }

    pub fn return_edges(&self, count: usize) {
        self.available_edges.fetch_add(edge_reservation(count), Relaxed);
    }

    fn allocate_edges(&self, count: usize) -> usize {
        let previous = update_capacity(&self.edges.len, |len| {
            let end = chunk_start(len, count) + count;
            // 反映順にかかわらず、全予約の合計が末尾の空きも含めて覆う。
            self.edges.checked_end(len, end - len)
        })
        .expect("reserved edge capacity");
        let first = chunk_start(previous, count);
        let refund = edge_reservation(count) - (first - previous + count);
        self.available_edges.fetch_add(refund, Relaxed);
        first
    }

    pub fn expand(&self, moves: &[Move], priors: &[f32], fpu_mode: FpuMode) -> usize {
        let first = self.allocate_edges(moves.len());
        let mut order = [0; MAX_MOVES];
        let order = &mut order[..moves.len()];
        if fpu_mode == FpuMode::Visited {
            for (index, slot) in order.iter_mut().enumerate() {
                *slot = index as u16;
            }
        } else {
            stable_prior_order(order, |i| priors[i]);
        }
        for (slot, &index) in self.edges.slice(first, moves.len()).iter().zip(order.iter()) {
            let index = usize::from(index);
            slot.initialize(Edge {
                mv: moves[index],
                prior: priors[index],
                child: None,
                visits: 0,
                value_sum: 0.0,
            });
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
                debug_assert_eq!(self.edge(id).pending.load(Relaxed), 0);
            }
            debug_assert_eq!(
                self.available_edges.load(Relaxed) + self.edge_count(),
                self.edges.limit
            );
        }
    }

    fn prune_for_reuse(
        &mut self,
        indices: &mut Vec<usize>,
        interrupt: &impl Fn() -> Result<(), reuse::Discard>,
    ) -> Result<(), reuse::Discard> {
        let direct = 1 + self.reuse_node(indices[0]).2.count();
        let node_budget = self.nodes.limit / 2;
        let edge_budget = self.edges.limit / 2;
        let mut keep = Vec::new();
        keep.try_reserve_exact(indices.len()).map_err(|_| reuse::Discard::Allocation)?;
        while keep.len() < indices.len() {
            interrupt()?;
            keep.resize((keep.len() + 4096).min(indices.len()), false);
        }

        let mut next_child = indices.len();
        // 幅優先順なので、逆順にたどれば証明に必要な子から祖先まで印を伝えられる。
        for (n, &id) in indices.iter().enumerate().rev() {
            reuse::check_interrupt(n, interrupt)?;
            let node = self.nodes.get_mut(id);
            let state = node.state();
            let metadata = *node.metadata_mut();
            let proof = state.proof;
            let mut required = keep[n]
                || n < direct
                || state.outcome.is_some()
                || proof.lower != Proof::UNKNOWN.lower
                || proof.upper != Proof::UNKNOWN.upper
                || proof.distance != Proof::UNKNOWN.distance;
            for edge in self
                .edges
                .slice(metadata.first, metadata.count)
                .iter()
                .rev()
                .filter(|edge| edge.child().is_some())
            {
                next_child -= 1;
                keep[next_child] |= edge.outcome().is_some();
                required |= keep[next_child];
            }
            keep[n] = required;
        }
        debug_assert_eq!(next_child, 1);

        let (mut nodes, mut edges, mut largest) = (0, 0, 1);
        for (n, &id) in indices.iter().enumerate() {
            reuse::check_interrupt(n, interrupt)?;
            if keep[n] {
                let count = self.nodes.get_mut(id).metadata_mut().count;
                nodes += 1;
                edges += count;
                largest = largest.max(count);
            }
        }
        let fits = |nodes, edges, largest| {
            // 展開順に詰めると、使い切った区画ごとに最大 largest - 1 本の隙間が残る。
            let padding = (edges / (CHUNK_LEN - largest + 1)) * (largest - 1);
            nodes <= node_budget && edges + padding <= edge_budget
        };
        if !fits(nodes, edges, largest) {
            return Ok(());
        }
        for (n, &id) in indices.iter().enumerate() {
            reuse::check_interrupt(n, interrupt)?;
            if keep[n] {
                continue;
            }
            let count = self.nodes.get_mut(id).metadata_mut().count;
            if !fits(nodes + 1, edges + count, largest.max(count)) {
                break;
            }
            keep[n] = true;
            nodes += 1;
            edges += count;
            largest = largest.max(count);
        }

        let mut dest = 0;
        for (n, required) in keep.into_iter().enumerate() {
            reuse::check_interrupt(n, interrupt)?;
            if required {
                indices[dest] = indices[n];
                dest += 1;
            }
        }
        indices.truncate(dest);
        Ok(())
    }

    pub fn compact(
        &mut self,
        mut indices: Vec<usize>,
        edge_limit: usize,
        trim: bool,
        interrupt: &impl Fn() -> Result<(), reuse::Discard>,
    ) -> Result<(), reuse::Discard> {
        use reuse::{Discard, check_interrupt, order_indices};

        let original_count = indices.len();
        if trim {
            self.prune_for_reuse(&mut indices, interrupt)?;
        }
        let count = indices.len();
        let pruned = count < original_count;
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
        let changed = std::cell::Cell::new(false);
        let interrupt = &|| match interrupt() {
            Err(Discard::Stop) if changed.get() => Err(Discard::CompactionInterrupted),
            result => result,
        };
        let mut dest = 0;
        let mut game_repetition = false;
        for (n, &old) in indices.iter().enumerate() {
            check_interrupt(n, interrupt)?;
            let metadata = self.nodes.get_mut(old).metadata_mut();
            game_repetition |= metadata.scope == TerminalScope::GameRepetition;
            if metadata.count != 0 {
                let first = chunk_start(dest, metadata.count);
                dest = first + metadata.count;
                if dest > edge_limit {
                    return Err(Discard::Capacity);
                }
                if metadata.first != first {
                    if !changed.get() {
                        interrupt()?;
                        changed.set(true);
                    }
                    self.edges.move_range_down(metadata.edges(), first);
                    metadata.first = first;
                }
            }
        }
        order_indices(&mut indices, &mut scratch, self.node_count(), |id| id, interrupt)?;
        // 子の旧添字を引けるよう、辺の開始位置を一時退避する。
        for (new, &old) in indices.iter().enumerate() {
            check_interrupt(new, interrupt)?;
            let metadata = self.nodes.get_mut(old).metadata_mut();
            if !changed.get() {
                interrupt()?;
                changed.set(true);
            }
            scratch[new] = std::mem::replace(&mut metadata.first, new);
        }
        for (new, &old) in indices.iter().enumerate() {
            check_interrupt(new, interrupt)?;
            let count = self.nodes.get_mut(old).metadata_mut().count;
            for edge in self.edges.slice_mut(scratch[new], count) {
                let child = edge.child.get_mut();
                if *child != NO_CHILD {
                    let old_child = *child as usize;
                    let new_child = self.nodes.get_mut(old_child).metadata_mut().first;
                    // 範囲外の子は旧辺の添字を持つため、節点の対応表で照合する。
                    if pruned && indices.get(new_child) != Some(&old_child) {
                        *child = NO_CHILD;
                        debug_assert!(edge.outcome().is_none());
                    } else {
                        *child = new_child as u32;
                    }
                }
            }
        }
        for (new, &old) in indices.iter().enumerate() {
            check_interrupt(new, interrupt)?;
            self.nodes.move_down(old, new);
            self.nodes.get_mut(new).metadata_mut().first = scratch[new];
        }
        self.edges.truncate(dest, interrupt)?;
        self.nodes.truncate(count, interrupt)?;
        interrupt()?;
        *self.available_edges.get_mut() = self.edges.limit - dest;
        self.root = 0;
        self.unreachable_nodes = 0;
        *self.game_repetition.get_mut() = game_repetition;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Barrier;

    use super::*;

    #[test]
    fn edge_snapshot_bounds_sum_when_a_visit_is_partially_recorded() {
        let edge = SharedEdge::default();
        for (visits, sum, expected) in [(0, 0.75, 0.0), (1, 1.75, 1.0), (2, 1.75, 1.75)] {
            edge.visits.store(visits, Relaxed);
            edge.sum.store(f64::to_bits(sum), Relaxed);
            let snapshot = edge.snapshot();
            assert_eq!(snapshot.visits, visits);
            assert_eq!(snapshot.value_sum, expected);
        }
    }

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
    fn edge_reservations_charge_chunk_padding_and_refund_cancellation() -> Result<()> {
        let mut tree = Tree::new(1, CHUNK_LEN + 8)?;
        tree.edges.prepare(CHUNK_LEN, &|| false).unwrap();
        let moves = [Move::NONE; 512];
        let priors = [0.25; 512];
        for count in [512, 512, 512, 256, 128, 64, 32, 16, 8, 4, 2] {
            let first = tree.edge_count();
            tree.reserve_edges(count).unwrap();
            assert_eq!(tree.expand(&moves[..count], &priors[..count], FpuMode::Fixed), first);
        }
        assert_eq!(tree.edge_count(), CHUNK_LEN - 2);
        tree.reserve_edges(1).unwrap();
        assert_eq!(tree.reserve_edges(5), Err(CapacityError::Unprepared));
        tree.refill(1, &|| false);
        tree.reserve_edges(5).unwrap();
        assert_eq!(tree.reserve_edges(3), Err(CapacityError::Full));
        tree.return_edges(5);
        tree.reserve_edges(5).unwrap();
        assert_eq!(tree.expand(&moves[..5], &priors[..5], FpuMode::Fixed), CHUNK_LEN);
        assert_eq!(tree.edges.slice(CHUNK_LEN, 5).len(), 5);
        assert_eq!(tree.expand(&moves[..1], &priors[..1], FpuMode::Fixed), CHUNK_LEN + 5);
        assert_eq!(tree.available_edges.load(Relaxed), 2);
        assert_eq!(tree.edge_count(), CHUNK_LEN + 6);
        tree.assert_no_reservations();
        let chunks = tree.allocated_chunks();
        tree.edge(CHUNK_LEN).set_child(0);
        tree.edge(CHUNK_LEN).set_outcome(Some(Outcome::Win));
        tree.reset();
        assert_eq!(tree.allocated_chunks(), chunks);
        assert_eq!(tree.edge(CHUNK_LEN).child(), None);
        assert_eq!(tree.edge(CHUNK_LEN).outcome(), None);
        assert_eq!(tree.free_space().1, CHUNK_LEN + 8);
        Ok(())
    }

    fn tree_for_compaction_with_chunk_padding() -> Result<Tree> {
        let mut serial = Search::new(Config {
            tree_memory_mb: 4,
            ..Config::default()
        })?;
        let counts = [4, 512, 512, 512, 509, 4];
        for (id, count) in counts.into_iter().enumerate() {
            serial.push_node();
            let node = &mut serial.nodes[id];
            node.expanded = true;
            node.first_edge = serial.edges.len();
            node.edge_count = count;
            let child = (id > 0 && id + 1 < counts.len()).then_some(id + 1);
            node.touched_end = u16::from(child.is_some());
            for offset in 0..count {
                serial.edges.push(Edge {
                    mv: Move::NONE,
                    prior: 0.25,
                    visits: 1,
                    value_sum: offset as f64 / count as f64,
                    child: if offset == 0 { child } else { None },
                });
            }
        }
        let mut tree = Tree::from_search(&serial)?;
        tree.root = 1;
        Ok(tree)
    }

    #[test]
    fn compact_moves_edge_range_to_next_chunk_when_tail_is_too_short() -> Result<()> {
        let mut tree = tree_for_compaction_with_chunk_padding()?;
        let old_first = tree.snapshot_node(5).first_edge;
        assert!(old_first > CHUNK_LEN);
        tree.compact((1..=5).collect(), CHUNK_LEN + 4, false, &|| Ok(())).unwrap();
        assert_eq!((tree.root(), tree.node_count(), tree.edge_count()), (0, 5, CHUNK_LEN + 4));
        let previous = tree.snapshot_node(3);
        assert_eq!(previous.first_edge + previous.edge_count, CHUNK_LEN - 3);
        assert_eq!(tree.edge(previous.first_edge).child(), Some(4));
        let last = tree.snapshot_node(4);
        assert_eq!((last.first_edge, last.edge_count), (CHUNK_LEN, 4));
        for (offset, edge) in tree.edges.slice(last.first_edge, last.edge_count).iter().enumerate()
        {
            assert_eq!((edge.visits(), edge.sum()), (1, offset as f64 / 4.0));
        }
        tree.assert_no_reservations();
        Ok(())
    }

    #[test]
    fn compact_rejects_edge_limit_that_cannot_include_chunk_padding() -> Result<()> {
        let mut tree = tree_for_compaction_with_chunk_padding()?;
        assert_eq!(
            tree.compact((1..=5).collect(), CHUNK_LEN + 3, false, &|| Ok(())),
            Err(reuse::Discard::Capacity)
        );
        Ok(())
    }

    #[test]
    #[ignore = "measure post-move compaction with a large synthetic tree"]
    fn measure_post_move_shared_tree_compaction() -> Result<()> {
        for tree_memory_mb in [128, 256, 512] {
            for _ in 0..3 {
                let mut position = Position::new();
                position.set_sfen(rshogi_core::position::SFEN_HIRATE)?;
                let mut history = History::new(&position);
                let played = position.to_move(Move::from_usi("7g7f").unwrap()).unwrap();
                let mut search = Search::new(Config {
                    threads: 2,
                    batch_size: 2,
                    tree_memory_mb,
                    move_path_subtree_reuse: true,
                    ..Config::default()
                })?;
                search.previous_root = Some((1, history.clone()));
                let tree = search.shared_tree.as_mut().unwrap();
                let nodes = tree.nodes.limit * 94 / 100;
                let target_edges = tree.edges.limit * 94 / 100;
                tree.nodes.prepare(nodes, &|| false).context("cannot allocate nodes")?;
                tree.edges
                    .prepare(tree.edges.limit, &|| false)
                    .context("cannot allocate edges")?;
                *tree.nodes.len.get_mut() = nodes;
                let mut end = 0;
                // 節点の確保順と展開順をずらし、詰め直しで両方の順序を処理する。
                for id in (0..nodes).rev() {
                    let count = if id == 0 {
                        1
                    } else {
                        target_edges / nodes + usize::from(id < target_edges % nodes)
                    };
                    let first = chunk_start(end, count);
                    end = first + count;
                    let node = tree.nodes.get_mut(id);
                    node.metadata_mut().first = first;
                    node.metadata_mut().count = count;
                    node.publish(State {
                        stage: Stage::Expanded,
                        ..node.state()
                    });
                    let children = if id == 0 {
                        1..2
                    } else {
                        id * 2..(id * 2 + 2).min(nodes)
                    };
                    for (edge, child) in tree.edges.slice(first, count).iter().zip(children) {
                        edge.set_child(child);
                    }
                }
                tree.edges.get_mut(tree.nodes.get_mut(0).metadata_mut().first).initialize(Edge {
                    mv: played,
                    prior: 1.0,
                    visits: 1,
                    value_sum: 0.5,
                    child: Some(1),
                });
                *tree.edges.len.get_mut() = end;
                *tree.available_edges.get_mut() = tree.edges.limit - end;
                let used = nodes * size_of::<SharedNode>() + end * size_of::<SharedEdge>();

                position.do_move(played, position.gives_check(played));
                history.push(&position);
                let start = Instant::now();
                search.compact_shared_tree_after_move_until(&history, 1, || false);
                let elapsed = start.elapsed();
                let tree = search.shared_tree.as_ref().unwrap();
                assert!(!tree.exceeds_reuse_budget());
                assert!(tree.node_count() > 1 && tree.node_count() < nodes);
                assert!(tree.edge_count() < end);
                println!(
                    "capacity_mib={tree_memory_mb} used_bytes={used} nodes={nodes} edges={end} retained_nodes={} retained_edges={} elapsed_ms={:.3}",
                    tree.node_count(),
                    tree.edge_count(),
                    elapsed.as_secs_f64() * 1000.0
                );
            }
        }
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
        for (id, count) in [512, 512, 512, 511].into_iter().enumerate() {
            serial.nodes[id].expanded = true;
            serial.nodes[id].first_edge = id * 512;
            serial.nodes[id].edge_count = count;
        }
        serial.nodes[old_root].first_edge = CHUNK_LEN;
        serial.nodes[old_child].first_edge = CHUNK_LEN - 1;
        for id in [old_root, old_child] {
            serial.nodes[id].expanded = true;
            serial.nodes[id].edge_count = 1;
            serial.nodes[id].touched_end = 1;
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
        tree.compact(vec![old_root, old_child, old_leaf], 2, false, &|| Ok(())).unwrap();
        assert_eq!((tree.node_count(), tree.edge_count()), (3, 2));
        assert_eq!(
            (tree.nodes.initialized.load(Relaxed), tree.edges.initialized.load(Relaxed)),
            initialized
        );
        assert_eq!((tree.node(0).stats.read(), tree.node(0).squares()), ((37, 21.5), 3.5));
        assert_eq!(tree.node(0).lock(&LockWait::default()).selected_prior, 2.5);
        assert_eq!(tree.snapshot_node(0).first_edge, 1);
        assert_eq!(tree.snapshot_node(1).first_edge, 0);
        assert_eq!(tree.snapshot_node(0).touched_end, 1);
        assert_eq!(tree.snapshot_node(1).touched_end, 1);
        assert_eq!(tree.edge(1).child(), Some(1));
        assert_eq!(tree.edge(0).child(), Some(2));
        assert_eq!(tree.edge(0).outcome(), Some(Outcome::Win));
        assert_eq!((tree.edge(1).visits(), tree.edge(1).sum()), (13, 7.0));
        assert_eq!(tree.result(2).0, Some(Outcome::Win));
        assert_eq!(tree.result(2).1.distance, 1);
        assert_eq!(tree.mate_move(2), Some(first));
        let new = tree.add_node().unwrap();
        assert_eq!(new, 3);
        assert_eq!(tree.node(new).stats.read(), (0, 0.0));
        tree.reserve_edges(1).unwrap();
        assert_eq!(tree.expand(&[first], &[1.0], FpuMode::Fixed), 2);
        assert_eq!(tree.edge(2).child(), None);
        tree.assert_no_reservations();
        Ok(())
    }
}
