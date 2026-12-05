use std::mem::size_of;

use rshogi_dl::inference::InferenceBatch;
use rshogi_dl::{InputFormat, LegalLabels};

use super::*;

mod overlap;
pub(super) use overlap::OverlapWorkspace;

#[derive(Clone, Copy)]
enum LeafValue {
    Neural(usize),
    Known(f32),
    Terminal(Outcome, Move),
    Discarded,
}

const _: () = assert!(MAX_MOVES <= u16::MAX as usize);

struct Pending {
    boosted_choice: bool,
    node: usize,
    depth: usize,
    legal_len: u16,
    value: LeafValue,
}

pub(super) struct Workspace {
    format: InputFormat,
    batch: Batch,
    reservations: ReservationState,
}

struct Batch {
    capacity: usize,
    depth: usize,
    pending: Vec<Pending>,
    paths: Vec<usize>,
    moves: Vec<Move>,
    labels: Vec<usize>,
    inference: Option<InferenceBatch>,
}

struct ReservationState {
    node_inflight: Vec<u32>,
    edge_inflight: Vec<u32>,
    node_blocked: Vec<bool>,
    blocked: Vec<usize>,
    reserved_edges: u32,
    discarded: u32,
    bytes: usize,
}

fn elements(rows: usize, columns: usize) -> Result<usize> {
    rows.checked_mul(columns)
        .ok_or_else(|| anyhow::anyhow!("batch workspace size overflow"))
}

fn filled<T: Clone>(len: usize, value: T) -> Result<Vec<T>> {
    ensure!(
        len.checked_mul(size_of::<T>())
            .is_some_and(|bytes| bytes <= isize::MAX as usize),
        "batch workspace size overflow"
    );
    let mut values = Vec::new();
    values.try_reserve_exact(len)?;
    values.resize(len, value);
    Ok(values)
}

#[cfg(feature = "lazy-batch-metadata")]
fn growth_target(required: usize, limit: usize) -> Result<usize> {
    ensure!(required > 0 && required <= limit, "batch metadata exceeds arena limit");
    Ok(required.checked_next_power_of_two().unwrap_or(limit).min(limit))
}

#[cfg(all(test, feature = "lazy-batch-metadata"))]
mod growth_fault {
    use std::cell::Cell;

    #[derive(Clone, Copy, PartialEq, Eq)]
    pub(super) enum Point {
        NodeInflight,
        NodeBlocked,
        EdgeInflight,
    }

    thread_local! {
        static POINT: Cell<Option<Point>> = const { Cell::new(None) };
    }

    pub(super) struct Guard;

    impl Guard {
        pub(super) fn arm(point: Point) -> Self {
            POINT.with(|slot| {
                assert!(slot.get().is_none());
                slot.set(Some(point));
            });
            Self
        }

        pub(super) fn is_armed(&self) -> bool {
            POINT.with(|slot| slot.get().is_some())
        }
    }

    impl Drop for Guard {
        fn drop(&mut self) {
            POINT.with(|slot| slot.set(None));
        }
    }

    pub(super) fn check(point: Point) -> Result<(), anyhow::Error> {
        anyhow::ensure!(POINT.with(|slot| slot.get()) != Some(point), "metadata allocation failed");
        Ok(())
    }
}

impl Workspace {
    pub(super) fn new(format: InputFormat, capacity: usize, search: &Search) -> Result<Self> {
        Ok(Self {
            format,
            batch: Batch::new(format, capacity, search.config.max_depth)?,
            reservations: ReservationState::new(search, capacity, 1)?,
        })
    }

    pub(super) fn matches(&self, format: InputFormat, capacity: usize) -> bool {
        self.format == format && self.batch.capacity == capacity
    }

    pub(super) fn allocated_bytes(&self) -> usize {
        self.measure_bytes().expect("allocated batch workspace fits usize")
    }

    fn measure_bytes(&self) -> Result<usize> {
        (size_of::<Self>() - size_of::<Batch>() - size_of::<ReservationState>())
            .checked_add(self.batch.allocated_bytes())
            .and_then(|bytes| bytes.checked_add(self.reservations.bytes))
            .ok_or_else(|| anyhow::anyhow!("batch workspace size overflow"))
    }

    #[cfg(test)]
    pub(super) fn is_idle(&self) -> bool {
        self.batch.is_idle() && self.reservations.is_idle()
    }
}

impl Batch {
    fn new(format: InputFormat, capacity: usize, depth: usize) -> Result<Self> {
        ensure!((2..=1024).contains(&capacity), "batch capacity must be 2..=1024");
        let mut pending = Vec::new();
        pending.try_reserve_exact(capacity)?;
        Ok(Self {
            capacity,
            depth,
            pending,
            paths: filled(elements(capacity, depth)?, 0)?,
            moves: filled(elements(capacity, MAX_MOVES)?, Move::NONE)?,
            labels: filled(elements(capacity, MAX_MOVES)?, 0)?,
            inference: Some(InferenceBatch::new(format, capacity)?),
        })
    }

    fn allocated_bytes(&self) -> usize {
        size_of::<Self>() - size_of::<InferenceBatch>()
            + self.pending.capacity() * size_of::<Pending>()
            + (self.paths.capacity() + self.labels.capacity()) * size_of::<usize>()
            + self.moves.capacity() * size_of::<Move>()
            + self.inference.as_ref().expect("idle inference buffer").allocated_bytes()
    }

    #[cfg(test)]
    fn is_idle(&self) -> bool {
        self.pending.is_empty()
            && self.inference.as_ref().is_some_and(|batch| batch.inputs.is_empty())
    }
}

impl ReservationState {
    fn new(search: &Search, capacity: usize, slots: usize) -> Result<Self> {
        let lazy = cfg!(feature = "lazy-batch-metadata") && slots == 1;
        let (node_count, edge_count) = if lazy {
            (search.nodes.len(), search.edges.len())
        } else {
            (search.node_limit, search.edge_limit)
        };
        let mut blocked = Vec::new();
        blocked.try_reserve_exact(elements(capacity * slots, search.config.max_depth + 1)?)?;
        let mut reservations = Self {
            node_inflight: filled(node_count, 0)?,
            edge_inflight: filled(edge_count, 0)?,
            node_blocked: filled(node_count, false)?,
            blocked,
            reserved_edges: 0,
            discarded: 0,
            bytes: 0,
        };
        reservations.bytes = reservations.measure_bytes()?;
        Ok(reservations)
    }

    #[cfg(feature = "lazy-batch-metadata")]
    fn ensure_nodes(&mut self, required: usize, limit: usize) -> Result<()> {
        if required <= self.node_inflight.len() {
            return Ok(());
        }
        let target = growth_target(required, limit)?;
        if self.node_inflight.capacity() < target {
            #[cfg(test)]
            growth_fault::check(growth_fault::Point::NodeInflight)?;
            self.node_inflight.try_reserve_exact(target - self.node_inflight.len())?;
        }
        if self.node_blocked.capacity() < target {
            #[cfg(test)]
            growth_fault::check(growth_fault::Point::NodeBlocked)?;
            self.node_blocked.try_reserve_exact(target - self.node_blocked.len())?;
        }
        self.node_inflight.resize(target, 0);
        self.node_blocked.resize(target, false);
        self.bytes = self.measure_bytes()?;
        Ok(())
    }

    #[cfg(feature = "lazy-batch-metadata")]
    fn ensure_edges(&mut self, required: usize, limit: usize) -> Result<()> {
        if required <= self.edge_inflight.len() {
            return Ok(());
        }
        let target = growth_target(required, limit)?;
        if self.edge_inflight.capacity() < target {
            #[cfg(test)]
            growth_fault::check(growth_fault::Point::EdgeInflight)?;
            self.edge_inflight.try_reserve_exact(target - self.edge_inflight.len())?;
        }
        self.edge_inflight.resize(target, 0);
        self.bytes = self.measure_bytes()?;
        Ok(())
    }

    fn measure_bytes(&self) -> Result<usize> {
        let mut bytes = size_of::<Self>();
        for (capacity, element) in [
            (self.blocked.capacity(), size_of::<usize>()),
            (self.node_inflight.capacity(), size_of::<u32>()),
            (self.edge_inflight.capacity(), size_of::<u32>()),
            (self.node_blocked.capacity(), size_of::<bool>()),
        ] {
            bytes = bytes
                .checked_add(elements(capacity, element)?)
                .ok_or_else(|| anyhow::anyhow!("batch workspace size overflow"))?;
        }
        ensure!(bytes <= isize::MAX as usize, "batch workspace size overflow");
        Ok(bytes)
    }

    #[cfg(test)]
    fn is_idle(&self) -> bool {
        self.reserved_edges == 0
            && self.discarded == 0
            && self.node_inflight.iter().all(|&count| count == 0)
            && self.edge_inflight.iter().all(|&count| count == 0)
            && self.node_blocked.iter().all(|&blocked| !blocked)
            && self.blocked.is_empty()
    }

    fn clear_blocks(&mut self) {
        if self.blocked.len() == self.blocked.capacity() {
            self.node_blocked.fill(false);
            self.blocked.clear();
        } else {
            for index in self.blocked.drain(..) {
                self.node_blocked[index] = false;
            }
        }
    }

    fn block(&mut self, index: usize) {
        if !self.node_blocked[index] {
            self.node_blocked[index] = true;
            if self.blocked.len() < self.blocked.capacity() {
                self.blocked.push(index);
            }
        }
    }

    fn pending_visits(&self) -> u64 {
        u64::from(self.node_inflight[0] - self.discarded)
    }

    fn path_nodes<'a>(search: &'a Search, path: &'a [usize]) -> impl Iterator<Item = usize> + 'a {
        // 親統計には葉で止まる予約を入れない。根の初回評価だけは重複投入を防ぐため根を押さえる。
        let count =
            path.len() + usize::from(path.is_empty() || !search.config.dlshogi_parent_stats);
        std::iter::once(0)
            .chain(path.iter().map(|&edge| search.edges[edge].child.expect("path has a child")))
            .take(count)
    }
}

impl Batch {
    fn reserve(
        &mut self,
        reservations: &mut ReservationState,
        search: &Search,
        node: usize,
        legal: &[Move],
        value: LeafValue,
    ) {
        let row = self.pending.len();
        self.paths[row * self.depth..row * self.depth + search.path.len()]
            .copy_from_slice(&search.path);
        self.moves[row * MAX_MOVES..row * MAX_MOVES + legal.len()].copy_from_slice(legal);
        for node in ReservationState::path_nodes(search, &search.path) {
            reservations.node_inflight[node] += 1;
        }
        for &index in &search.path {
            reservations.edge_inflight[index] += 1;
        }
        reservations.reserved_edges += legal.len() as u32;
        reservations.discarded += u32::from(matches!(value, LeafValue::Discarded));
        self.pending.push(Pending {
            boosted_choice: search
                .root_prior_boost
                .as_ref()
                .is_some_and(|boost| boost.changed_choice),
            node,
            depth: search.path.len(),
            legal_len: legal.len() as u16,
            value,
        });
    }

    fn release(&mut self, reservations: &mut ReservationState, search: &Search, row: usize) {
        let pending = &self.pending[row];
        let path = &self.paths[row * self.depth..row * self.depth + pending.depth];
        for node in ReservationState::path_nodes(search, path) {
            reservations.node_inflight[node] -= 1;
        }
        for &index in path {
            reservations.edge_inflight[index] -= 1;
        }
        reservations.reserved_edges -= u32::from(pending.legal_len);
        reservations.discarded -= u32::from(matches!(pending.value, LeafValue::Discarded));
    }

    fn clear(&mut self, reservations: &mut ReservationState) {
        reservations.clear_blocks();
        self.pending.clear();
        if let Some(inference) = &mut self.inference {
            inference.inputs.clear();
        }
    }

    fn cancel(&mut self, reservations: &mut ReservationState, search: &Search) {
        for row in 0..self.pending.len() {
            self.release(reservations, search, row);
        }
        self.clear(reservations);
    }
}

impl Reservations for ReservationState {
    fn node(&self, node: usize) -> u32 {
        self.node_inflight[node]
    }

    fn edge(&self, edge: usize) -> u32 {
        self.edge_inflight[edge]
    }

    fn blocked(&self, node: usize) -> bool {
        self.node_blocked[node]
    }
}

pub(super) struct Control<'a> {
    pub budget: ClockLimits,
    pub stop: &'a AtomicBool,
    pub start: Instant,
    pub history_len: usize,
}

#[cfg(test)]
mod expiry_poll {
    use std::cell::Cell;

    #[derive(Clone, Copy, PartialEq, Eq)]
    pub(super) enum Cause {
        Stop,
        Deadline,
    }

    thread_local! {
        static STATE: Cell<Option<(usize, usize, Cause)>> = const { Cell::new(None) };
    }

    pub(super) struct Guard;

    impl Guard {
        pub(super) fn arm(target: usize, cause: Cause) -> Self {
            STATE.with(|state| {
                assert!(state.get().is_none());
                state.set(Some((0, target, cause)));
            });
            Self
        }

        pub(super) fn polls(&self) -> usize {
            STATE.with(|state| state.get().expect("poll hook is armed").0)
        }
    }

    impl Drop for Guard {
        fn drop(&mut self) {
            STATE.with(|state| state.set(None));
        }
    }

    pub(super) fn poll() -> Option<Cause> {
        STATE.with(|state| {
            let (count, target, cause) = state.get()?;
            let count = count + 1;
            state.set(Some((count, target, cause)));
            (count >= target).then_some(cause)
        })
    }
}

impl Control<'_> {
    fn search_expired(&mut self, search: &mut Search, pos: &mut Position) -> bool {
        if self.budget.clock.is_some() {
            self.stop.load(Ordering::Relaxed) || self.budget.expired(search, pos, self.start)
        } else {
            self.expired()
        }
    }

    fn expired(&self) -> bool {
        #[cfg(test)]
        let injected = expiry_poll::poll();
        #[cfg(test)]
        if injected == Some(expiry_poll::Cause::Stop) {
            self.stop.store(true, Ordering::Relaxed);
        }
        self.stop.load(Ordering::Relaxed)
            || self.budget.polling_limit().is_some_and(|limit| {
                #[cfg(test)]
                if injected == Some(expiry_poll::Cause::Deadline) {
                    return true;
                }
                search_elapsed(self.start) >= limit
            })
    }
}

enum Collected {
    Neural,
    Known,
    Discarded,
    Blocked,
    MemoryFull,
    Stopped,
    ProbeInterrupted,
}

fn collect_from_root(
    search: &mut Search,
    batch: &mut Batch,
    reservations: &mut ReservationState,
    pos: &mut Position,
    history: &mut History,
    control: &Control<'_>,
) -> Result<Collected> {
    search.path.clear();
    let collected = collect(search, batch, reservations, pos, history, control);
    for &edge in search.path.iter().rev() {
        pos.undo_move(search.edges[edge].mv);
    }
    history.truncate(control.history_len);
    search.path.clear();
    collected
}

fn collect(
    search: &mut Search,
    workspace: &mut Batch,
    reservations: &mut ReservationState,
    pos: &mut Position,
    history: &mut History,
    control: &Control<'_>,
) -> Result<Collected> {
    let mut index = 0;
    loop {
        if control.expired() {
            return Ok(Collected::Stopped);
        }
        if let Some(outcome) = search.nodes[index].outcome {
            workspace.reserve(
                reservations,
                search,
                index,
                &[],
                LeafValue::Known(search.outcome_value(outcome, search.path.len())),
            );
            return Ok(Collected::Known);
        }
        if !search.nodes[index].expanded {
            let pending = if search.config.dlshogi_parent_stats {
                search.path.last().map_or(reservations.node(0), |&edge| reservations.edge(edge))
            } else {
                reservations.node(index)
            };
            if pending > 0 {
                if search.config.discard_pending_leaf_collisions && index != 0 {
                    workspace.reserve(reservations, search, index, &[], LeafValue::Discarded);
                    return Ok(Collected::Discarded);
                }
                return Ok(Collected::Blocked);
            }
            let mut legal = MoveList::new();
            search.generate_moves(pos, &mut legal);
            let probe = mate::ProbeControl {
                stop: control.stop,
                clock: Some((control.start, &control.budget)),
            };
            let Ok(value) = search.leaf_value(index, pos, history, legal.is_empty(), probe) else {
                return Ok(Collected::ProbeInterrupted);
            };
            if let Some(value) = value {
                let Some(outcome) = search.nodes[index].outcome.take() else {
                    workspace.reserve(reservations, search, index, &[], LeafValue::Known(value));
                    return Ok(Collected::Known);
                };
                let declaration = search.nodes[index].declaration_move;
                search.nodes[index].declaration_move = Move::NONE;
                workspace.reserve(
                    reservations,
                    search,
                    index,
                    &[],
                    LeafValue::Terminal(outcome, declaration),
                );
                return Ok(Collected::Known);
            }
            let future_edges = search
                .edges
                .len()
                .checked_add(reservations.reserved_edges as usize)
                .and_then(|len| len.checked_add(legal.len()))
                .ok_or_else(|| anyhow::anyhow!("edge reservation overflow"))?;
            if future_edges > search.edge_limit {
                return Ok(Collected::MemoryFull);
            }
            #[cfg(feature = "lazy-batch-metadata")]
            reservations.ensure_edges(future_edges, search.edge_limit)?;
            let inputs = &mut workspace.inference.as_mut().expect("collecting batch").inputs;
            let input = inputs.len();
            let labels = &mut workspace.labels[input * MAX_MOVES..(input + 1) * MAX_MOVES];
            for (label, &mv) in labels.iter_mut().zip(legal.iter()) {
                *label = make_move_label(mv, pos.side_to_move());
            }
            if let Some(end) = labels.get_mut(legal.len()) {
                *end = LegalLabels::END;
            }
            inputs.push(pos)?;
            workspace.reserve(
                reservations,
                search,
                index,
                legal.as_slice(),
                LeafValue::Neural(input),
            );
            return Ok(Collected::Neural);
        }
        if search.path.len() == search.config.max_depth {
            workspace.reserve(
                reservations,
                search,
                index,
                &[],
                LeafValue::Known(search.nodes[index].static_value),
            );
            return Ok(Collected::Known);
        }
        let selected = search.select_edge(index, reservations).or_else(|| {
            search
                .config
                .discard_pending_leaf_collisions
                .then_some(search.nodes[index].first_edge)
        });
        let Some(edge_index) = selected else {
            reservations.block(index);
            let Some(edge_index) = search.path.pop() else {
                return Ok(Collected::Blocked);
            };
            pos.undo_move(search.edges[edge_index].mv);
            history.truncate(history.len() - 1);
            index = search
                .path
                .last()
                .map_or(0, |&edge| search.edges[edge].child.expect("path has a child"));
            continue;
        };
        if search.edges[edge_index].child.is_none() {
            if search.nodes.len() == search.node_limit {
                return Ok(Collected::MemoryFull);
            }
            #[cfg(feature = "lazy-batch-metadata")]
            reservations.ensure_nodes(
                search
                    .nodes
                    .len()
                    .checked_add(1)
                    .ok_or_else(|| anyhow::anyhow!("node reservation overflow"))?,
                search.node_limit,
            )?;
            search.edges[edge_index].child = Some(search.nodes.len());
            search.push_node();
        }
        let mv = search.edges[edge_index].mv;
        pos.do_move(mv, pos.gives_check(mv));
        history.push(pos);
        search.path.push(edge_index);
        index = search.edges[edge_index].child.expect("child was initialized");
    }
}

fn commit_row(
    search: &mut Search,
    workspace: &mut Batch,
    reservations: &mut ReservationState,
    row: usize,
) {
    workspace.release(reservations, search, row);
    let pending = &workspace.pending[row];
    let index = pending.node;
    let value = match pending.value {
        LeafValue::Discarded => return,
        LeafValue::Known(value) => value,
        LeafValue::Terminal(outcome, declaration) => {
            search.nodes[index].outcome = Some(outcome);
            search.nodes[index].declaration_move = declaration;
            search.outcome_value(outcome, pending.depth)
        }
        LeafValue::Neural(input) => {
            let inference = workspace.inference.as_ref().expect("completed batch");
            let mut priors = [0.0f32; MAX_MOVES];
            let priors = &mut priors[..usize::from(pending.legal_len)];
            for (column, prior) in priors.iter_mut().enumerate() {
                *prior = inference.logits
                    [input * MAX_MOVE_LABEL_NUM + workspace.labels[input * MAX_MOVES + column]];
            }
            let max = priors.iter().copied().fold(f32::NEG_INFINITY, f32::max);
            let mut sum = 0.0;
            for prior in priors.iter_mut() {
                *prior = ((*prior - max) / search.config.temperature).exp();
                sum += *prior;
            }
            let first = search.edges.len();
            for (column, &prior) in priors.iter().enumerate() {
                search.edges.push(Edge {
                    mv: workspace.moves[row * MAX_MOVES + column],
                    prior: prior / sum,
                    child: None,
                    visits: 0,
                    value_sum: 0.0,
                });
            }
            let node = &mut search.nodes[index];
            node.first_edge = first;
            node.edge_count = usize::from(pending.legal_len);
            node.static_value = inference.values[input];
            node.expanded = true;
            if index == 0 {
                search.mix_root_dirichlet_noise();
            }
            inference.values[input]
        }
    };
    search.record_leaf_value(index, value);
    let mut correction = ValueCorrection::default();
    let mut value = value;
    let path = &workspace.paths[row * workspace.depth..row * workspace.depth + pending.depth];
    if pending.boosted_choice
        && let Some(&edge) = path.first()
        && let Some(boost) = &mut search.root_prior_boost
    {
        boost.extra_visits[edge - search.nodes[0].first_edge] += 1;
    }
    for path_index in (0..path.len()).rev() {
        value = 1.0 - value;
        let edge_index = path[path_index];
        let parent = if path_index == 0 {
            0
        } else {
            search.edges[path[path_index - 1]].child.expect("path has a child")
        };
        search.back_up_edge(parent, edge_index, path_index, value, &mut correction);
    }
}

fn commit(search: &mut Search, workspace: &mut Batch, reservations: &mut ReservationState) {
    for row in 0..workspace.pending.len() {
        commit_row(search, workspace, reservations, row);
    }
    workspace.clear(reservations);
}

fn read_cached_row(workspace: &mut Batch, evaluator: &mut impl Evaluator) -> Result<bool> {
    let pending = workspace.pending.last().expect("collected neural leaf");
    let inference = workspace.inference.as_mut().expect("collecting batch");
    let input = inference.inputs.len() - 1;
    let labels =
        &workspace.labels[input * MAX_MOVES..input * MAX_MOVES + usize::from(pending.legal_len)];
    let logits =
        &mut inference.logits[input * MAX_MOVE_LABEL_NUM..(input + 1) * MAX_MOVE_LABEL_NUM];
    let encoded = inference.inputs.view().row(input).expect("collected neural input");
    let Some(value) = evaluator.lookup_cached_legal(encoded, labels, logits)? else {
        return Ok(false);
    };
    ensure!(
        value.is_finite() && (0.0..=1.0).contains(&value),
        "invalid batch value probability"
    );
    ensure!(
        labels.iter().all(|&label| logits[label].is_finite()),
        "non-finite batch policy logit"
    );
    inference.values[input] = value;
    inference.inputs.truncate(input);
    Ok(true)
}

fn batch_limit(search: &Search, capacity: usize) -> usize {
    match search.config.batch_tree_percent {
        0 => capacity,
        percent => {
            (search.nodes.len().saturating_mul(usize::from(percent)) / 100).clamp(1, capacity)
        }
    }
}

fn validate_outputs(values: &[f32], logits: &[f32]) -> Result<()> {
    ensure!(
        values.iter().all(|value| value.is_finite() && (0.0..=1.0).contains(value)),
        "invalid batch value probability"
    );
    ensure!(logits.iter().all(|value| value.is_finite()), "non-finite batch policy logit");
    Ok(())
}

pub(super) fn run(
    search: &mut Search,
    pos: &mut Position,
    history: &mut History,
    evaluator: &mut impl Evaluator,
    workspace: &mut Workspace,
    mut control: Control<'_>,
    progress: &mut impl FnMut(&Search),
) -> Result<bool> {
    let Workspace {
        batch: workspace,
        reservations,
        ..
    } = workspace;
    let count_attempts = search.config.discard_pending_leaf_collisions;
    let result = (|| {
        let mut memory_full = false;
        'search: while search.nodes[0].visits < control.budget.limits.visits
            && search.nodes[0].outcome.is_none()
            && !control.search_expired(search, pos)
        {
            let limit = batch_limit(search, workspace.capacity);
            let mut immediate = 0;
            let mut known = 0;
            while workspace.pending.len() + immediate < limit
                && reservations.pending_visits()
                    < control.budget.limits.visits.saturating_sub(search.nodes[0].visits)
            {
                let root_expanded = search.nodes[0].expanded;
                let collected =
                    collect_from_root(search, workspace, reservations, pos, history, &control);
                match collected? {
                    Collected::Neural
                        if (count_attempts || search.config.immediate_cache_hits)
                            && read_cached_row(workspace, evaluator)? =>
                    {
                        immediate += 1;
                        search.evaluations += 1;
                    }
                    Collected::Known if count_attempts || search.config.immediate_known_leaves => {
                        known += 1;
                        immediate += usize::from(count_attempts);
                    }
                    Collected::Neural => {
                        if !search.nodes[0].expanded {
                            break;
                        }
                        continue;
                    }
                    Collected::Discarded => continue,
                    Collected::ProbeInterrupted => {
                        workspace.cancel(reservations, search);
                        continue 'search;
                    }
                    Collected::MemoryFull => {
                        memory_full = true;
                        break;
                    }
                    Collected::Known | Collected::Blocked | Collected::Stopped => break,
                }
                commit_row(search, workspace, reservations, workspace.pending.len() - 1);
                workspace.pending.pop();
                if search.nodes[0].outcome.is_some() {
                    break 'search;
                }
                if known == limit
                    || !root_expanded && (count_attempts || search.config.dlshogi_parent_stats)
                {
                    break;
                }
            }
            if (workspace.pending.is_empty() && immediate + known == 0)
                || control.expired()
                || (control.budget.clock.is_some()
                    && control.budget.expired(search, pos, control.start))
            {
                break;
            }
            let inference = workspace.inference.as_mut().expect("synchronous batch");
            if !inference.inputs.is_empty() {
                let count = inference.inputs.len();
                let values = &mut inference.values[..count];
                let logits = &mut inference.logits[..count * MAX_MOVE_LABEL_NUM];
                let labels = LegalLabels::new(&workspace.labels[..count * MAX_MOVES], MAX_MOVES)?;
                evaluator.evaluate_encoded_batch_legal(
                    inference.inputs.view(),
                    labels,
                    values,
                    logits,
                )?;
                validate_outputs(values, logits)?;
                search.evaluations += count as u64;
            }
            commit(search, workspace, reservations);
            progress(search);
            if memory_full {
                break;
            }
        }
        Ok(memory_full)
    })();
    workspace.cancel(reservations, search);
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Default)]
    struct Recorder {
        cached: Option<[u8; rshogi_dl::tokens::TOKEN_COUNT]>,
        scalar_calls: usize,
        batches: Vec<Vec<[u8; rshogi_dl::tokens::TOKEN_COUNT]>>,
    }

    impl Evaluator for Recorder {
        fn lookup_cached_legal(
            &mut self,
            input: rshogi_dl::EncodedInput<'_>,
            _: &[usize],
            logits: &mut [f32],
        ) -> Result<Option<f32>> {
            Ok(self.cached.as_ref().filter(|key| Some(*key) == input.tokens()).map(|_| {
                logits.fill(0.0);
                0.3
            }))
        }

        fn input_format(&self) -> Option<InputFormat> {
            Some(InputFormat::StmTokensV1)
        }

        fn encoded_batch_capacity(&self) -> Option<usize> {
            Some(4)
        }

        fn evaluate(&mut self, _: &Position, _: &mut [f32]) -> Result<f32> {
            self.scalar_calls += 1;
            anyhow::bail!("must not evaluate scalar")
        }

        fn evaluate_encoded_batch(
            &mut self,
            input: rshogi_dl::EncodedBatch<'_>,
            values: &mut [f32],
            logits: &mut [f32],
        ) -> Result<()> {
            self.batches.push(
                (0..input.len()).map(|row| *input.row(row).unwrap().tokens().unwrap()).collect(),
            );
            values.fill(0.3);
            logits.fill(0.0);
            Ok(())
        }
    }

    #[test]
    fn known_leaf_can_be_committed_between_two_pending_neural_rows() -> Result<()> {
        for immediate_known_leaves in [false, true] {
            for immediate_cache_hits in [false, true] {
                let mut pos = Position::new();
                pos.set_hirate();
                let mut history = History::new(&pos);
                let mut search = Search::new(Config {
                    immediate_known_leaves,
                    immediate_cache_hits,
                    cpuct: 100.0,
                    batch_size: 4,
                    tree_memory_mb: 1,
                    ..Config::default()
                })?;
                search.nodes.resize_with(4, Node::new);
                search.nodes[2].outcome = Some(Outcome::Draw);
                for (i, mv) in ["7g7f", "2g2f", "4g4f"].into_iter().enumerate() {
                    search.edges.push(edge(resolved(&pos, mv), 1.0 / 3.0, i + 1));
                }
                expand(&mut search, 0, 0, 3);
                let mut workspace = Workspace::new(InputFormat::StmTokensV1, 4, &search)?;
                let mut evaluator = Recorder::default();
                let stop = AtomicBool::new(false);
                let control = Control {
                    budget: Limits {
                        visits: 3,
                        time: None,
                    }
                    .into(),
                    stop: &stop,
                    start: Instant::now(),
                    history_len: 1,
                };
                run(
                    &mut search,
                    &mut pos,
                    &mut history,
                    &mut evaluator,
                    &mut workspace,
                    control,
                    &mut |_| {},
                )?;
                let widths: Vec<_> = evaluator.batches.iter().map(Vec::len).collect();
                assert_eq!(
                    widths,
                    if immediate_known_leaves {
                        vec![2]
                    } else {
                        vec![1, 1]
                    }
                );
                assert_eq!(search.nodes[0].visits, 3);
                assert!(search.edges[..3].iter().all(|edge| edge.visits == 1));
                assert!(workspace.is_idle());
                assert!(history.matches(&pos));
            }
        }
        Ok(())
    }

    fn resolved(pos: &Position, usi: &str) -> Move {
        let mv = pos.to_move(Move::from_usi(usi).unwrap()).unwrap();
        let mut legal = MoveList::new();
        generate_legal_all(pos, &mut legal);
        assert!(legal.contains(mv));
        mv
    }

    #[test]
    fn immediate_draws_are_limited_per_collection_and_by_the_visit_budget() -> Result<()> {
        let mut pos = Position::new();
        pos.set_hirate();
        let mut history = History::new(&pos);
        let mut search = Search::new(Config {
            immediate_known_leaves: true,
            max_game_ply: 1,
            batch_size: 4,
            tree_memory_mb: 1,
            ..Config::default()
        })?;
        search.push_node();
        let mut workspace = Workspace::new(InputFormat::StmTokensV1, 4, &search)?;
        let mut evaluator = Recorder::default();
        let mut visits = Vec::new();
        run(
            &mut search,
            &mut pos,
            &mut history,
            &mut evaluator,
            &mut workspace,
            Control {
                budget: Limits {
                    visits: 10,
                    time: None,
                }
                .into(),
                stop: &AtomicBool::new(false),
                start: Instant::now(),
                history_len: 1,
            },
            &mut |search| visits.push(search.nodes[0].visits),
        )?;
        assert_eq!(visits, [1, 5, 9, 10]);
        assert_eq!(evaluator.batches.iter().map(Vec::len).collect::<Vec<_>>(), [1]);
        assert!(workspace.is_idle());
        Ok(())
    }

    #[test]
    fn tree_limited_collection_counts_cache_hits_alongside_pending_virtual_losses() -> Result<()> {
        for count_attempts in [false, true] {
            check_collection_with_known_and_cached_leaves(count_attempts)?;
        }
        Ok(())
    }

    fn check_collection_with_known_and_cached_leaves(count_attempts: bool) -> Result<()> {
        let mut pos = Position::new();
        pos.set_hirate();
        let mut history = History::new(&pos);
        let mut search = Search::new(Config {
            immediate_known_leaves: !count_attempts,
            immediate_cache_hits: !count_attempts,
            discard_pending_leaf_collisions: count_attempts,
            virtual_loss: true,
            batch_tree_percent: if count_attempts { 0 } else { 50 },
            cpuct: 100.0,
            batch_size: 4,
            tree_memory_mb: 1,
            ..Config::default()
        })?;
        search.nodes.resize_with(6, Node::new);
        for (i, mv) in ["7g7f", "2g2f", "4g4f", "6g6f", "5g5f"].into_iter().enumerate() {
            search.edges.push(edge(resolved(&pos, mv), 0.2, i + 1));
        }
        expand(&mut search, 0, 0, 5);
        search.nodes[2].outcome = Some(Outcome::Draw);
        let mv = search.edges[2].mv;
        pos.do_move(mv, pos.gives_check(mv));
        let cached = Some(rshogi_dl::tokens::encode(&pos)?);
        pos.undo_move(mv);
        let mut evaluator = Recorder {
            cached,
            ..Recorder::default()
        };
        let mut workspace = Workspace::new(InputFormat::StmTokensV1, 4, &search)?;
        let mut visits = Vec::new();
        run(
            &mut search,
            &mut pos,
            &mut history,
            &mut evaluator,
            &mut workspace,
            Control {
                budget: Limits {
                    visits: 5,
                    time: None,
                }
                .into(),
                stop: &AtomicBool::new(false),
                start: Instant::now(),
                history_len: 1,
            },
            &mut |search| visits.push(search.nodes[0].visits),
        )?;
        assert_eq!(visits, [4, 5]);
        assert_eq!(evaluator.batches.iter().map(Vec::len).collect::<Vec<_>>(), [2, 1]);
        assert_eq!(search.evaluations, 4);
        assert!(search.edges[..5].iter().all(|edge| edge.visits == 1));
        assert!(workspace.is_idle());
        assert!(history.matches(&pos));
        Ok(())
    }

    fn edge(mv: Move, prior: f32, child: usize) -> Edge {
        Edge {
            mv,
            prior,
            child: Some(child),
            visits: 0,
            value_sum: 0.0,
        }
    }

    fn expand(search: &mut Search, index: usize, first: usize, count: usize) {
        let node = &mut search.nodes[index];
        node.expanded = true;
        node.first_edge = first;
        node.edge_count = count;
    }

    fn restore_root(search: &mut Search, pos: &mut Position, history: &mut History, len: usize) {
        for &index in search.path.iter().rev() {
            pos.undo_move(search.edges[index].mv);
        }
        history.truncate(len);
        search.path.clear();
    }

    fn edge_with(prior: f32, child: Option<usize>, visits: u64, value_sum: f64) -> Edge {
        Edge {
            mv: Move::NONE,
            prior,
            child,
            visits,
            value_sum,
        }
    }

    #[test]
    fn pending_row_layout() {
        #[cfg(target_pointer_width = "64")]
        assert_eq!(size_of::<Pending>(), 40);
        assert_eq!(size_of::<Pending>(), 3 * size_of::<usize>() + size_of::<LeafValue>());
    }

    #[cfg(all(target_pointer_width = "64", not(feature = "lazy-batch-metadata")))]
    #[test]
    fn default_batch_workspace_diagnostic_counts_the_allocated_bytes() -> Result<()> {
        let search = Search::new(Config {
            tree_memory_mb: 1,
            ..Config::default()
        })?;
        assert_eq!(Workspace::new(InputFormat::Basic, 4, &search)?.allocated_bytes(), 332_709);
        Ok(())
    }

    #[test]
    fn forced_root_visits_stop_at_target_and_pruning_preserves_the_leader() -> Result<()> {
        let mut search = Search::new(Config {
            root_forced_visits_coeff: 1.0,
            ..Config::default()
        })?;
        search.push_node();
        expand(&mut search, 0, 0, 2);
        search.nodes[0].visits = 16;
        search.edges.extend([
            edge_with(0.75, None, 14, 14.0),
            edge_with(0.25, None, 1, 0.0),
        ]);
        assert_eq!(search.select_edge(0, &NoReservations), Some(1));
        search.nodes[0].visits += 1;
        search.edges[1].visits += 1;
        assert_eq!(search.select_edge(0, &NoReservations), Some(0));
        assert_eq!(search.root_policy_visits(), [(Move::NONE, 14), (Move::NONE, 1)]);
        search.edges[1].prior = 0.01;
        assert_eq!(search.root_policy_visits(), [(Move::NONE, 14)]);
        assert_eq!(search.root_move_visits().count(), 2);
        Ok(())
    }

    #[test]
    fn forced_quota_counts_reserved_replies_and_skips_unselected_moves() -> Result<()> {
        let mut search = Search::new(Config {
            tree_memory_mb: 1,
            batch_size: 4,
            cpuct: 0.1,
            root_forced_visits_coeff: 2.0,
            ..Config::default()
        })?;
        let mut pos = Position::new();
        pos.set_hirate();
        let mut history = History::new(&pos);
        search.run(
            &mut pos,
            &mut history,
            &mut Recorder::default(),
            Limits {
                visits: 1,
                time: None,
            },
            &AtomicBool::new(false),
        )?;
        let root = search.nodes[0];
        let first = root.first_edge;
        for edge in &mut search.edges[first..first + root.edge_count] {
            edge.prior = 0.0001;
        }
        let leader = first + 1;
        let candidate = first + 2;
        search.push_node();
        search.push_node();
        search.nodes[1].expanded = true;
        search.nodes[2].expanded = true;
        search.nodes[0].visits = 16;
        search.edges[leader].prior = 0.75;
        search.edges[leader].visits = 15;
        search.edges[leader].value_sum = 15.0;
        search.edges[leader].child = Some(1);
        search.edges[candidate].prior = 0.24;
        search.edges[candidate].child = Some(2);
        let mut workspace = Workspace::new(InputFormat::Basic, 4, &search)?;
        assert_eq!(search.select_edge(0, &workspace.reservations), Some(leader));
        search.path.push(candidate);
        workspace.batch.reserve(
            &mut workspace.reservations,
            &search,
            2,
            &[],
            LeafValue::Known(0.0),
        );
        assert_eq!(search.select_edge(0, &workspace.reservations), Some(candidate));
        Ok(())
    }

    #[test]
    fn pruning_uses_the_visit_leader_and_empty_boost_votes_revert_to_raw() -> Result<()> {
        let mut search = Search::new(Config {
            root_forced_visits_coeff: 1.0,
            root_prior_boost_permille: 1,
            best_move_mode: BestMoveMode::Ceres,
            best_q_strict_floor_milli: 0,
            best_q_floor_milli: 0,
            ..Config::default()
        })?;
        search.push_node();
        expand(&mut search, 0, 0, 2);
        search.nodes[0].visits = 31;
        search.edges.extend([
            edge_with(0.01, None, 20, 0.),
            edge_with(0.99, None, 10, 10.),
        ]);
        assert_eq!(search.best_edge(0), Some(1));
        let raw = search.root_move_visits().collect::<Vec<_>>();
        assert_eq!(search.root_policy_visits(), raw);
        search.root_prior_boost.as_mut().unwrap().extra_visits[..2].copy_from_slice(&[20, 10]);
        assert_eq!(search.root_policy_visits(), raw);
        Ok(())
    }

    #[test]
    fn batch_prior_boost_only_deducts_completed_changed_choices() -> Result<()> {
        let mut search = Search::new(Config {
            root_prior_boost_permille: 150,
            batch_size: 4,
            ..Config::default()
        })?;
        let mut pos = Position::new();
        pos.set_hirate();
        let mut history = History::new(&pos);
        search.run(
            &mut pos,
            &mut history,
            &mut Recorder::default(),
            Limits {
                visits: 64,
                time: None,
            },
            &AtomicBool::new(false),
        )?;
        let raw = search.root_move_visits().map(|(_, n)| n).sum::<u64>();
        let corrected = search.root_policy_visits().iter().map(|(_, n)| n).sum::<u64>();
        let deductions = &search.root_prior_boost.as_ref().unwrap().extra_visits;
        assert!(corrected < raw);
        assert_eq!(raw - corrected, deductions.iter().sum::<u64>());
        for ((_, _, n, _), &extra) in search.root_move_diagnostics().zip(deductions) {
            assert!(extra <= n);
        }
        Ok(())
    }

    #[test]
    fn visited_fpu_uses_separate_root_and_internal_reductions() -> Result<()> {
        let mut search = Search::new(Config {
            fpu_mode: FpuMode::Visited,
            root_fpu_reduction: 0.25,
            fpu_reduction: 0.5,
            ..Config::default()
        })?;
        for index in 0..2 {
            search.push_node();
            expand(&mut search, index, index, 1);
            search.edges.push(edge_with(0.25, None, 1, 0.75));
            search.record_value(index, 0.75);
        }
        assert_eq!(search.unvisited_value(0, search.nodes[0].visits), 0.625);
        assert_eq!(search.unvisited_value(1, search.nodes[1].visits), 0.5);
        Ok(())
    }

    #[test]
    fn cumulative_root_mean_uses_only_completed_visits() -> Result<()> {
        let mut search = Search::new(Config {
            fpu_mode: FpuMode::Cumulative,
            root_fpu_reduction: 0.0,
            ..Config::default()
        })?;
        search.push_node();
        search.push_node();
        expand(&mut search, 0, 0, 2);
        expand(&mut search, 1, 2, 0);
        search.record_value(0, 0.625);
        search.record_value(0, 0.875);
        search.edges.push(edge_with(0.7, Some(1), 1, 0.875));
        search.edges.push(edge_with(0.3, None, 0, 0.0));
        let mut workspace = Workspace::new(InputFormat::StmTokensV1, 2, &search)?;
        search.path.push(0);
        workspace.batch.reserve(
            &mut workspace.reservations,
            &search,
            1,
            &[],
            LeafValue::Known(0.5),
        );
        assert_eq!(workspace.reservations.node(0), 1);
        assert_eq!(search.unvisited_value(0, search.nodes[0].visits), 0.75);
        assert_eq!(search.select_edge(0, &workspace.reservations), Some(1));
        Ok(())
    }

    #[test]
    fn dlshogi_fpu_uses_only_outgoing_results_and_counts_pending_visits() -> Result<()> {
        let mut search = Search::new(Config {
            dlshogi_parent_stats: true,
            fpu_mode: FpuMode::Cumulative,
            ..Config::default()
        })?;
        for _ in 0..3 {
            search.push_node();
        }
        search.edges.extend([
            edge_with(0.25, Some(1), 0, 0.0),
            edge_with(0.25, Some(2), 0, 0.0),
        ]);
        for index in 0..2 {
            expand(&mut search, index, index, 1);
            search.nodes[index].static_value = 0.8;
            search.record_leaf_value(index, 0.8);
            assert_eq!((search.nodes[index].visits, search.nodes[index].value_sum), (0, 0.0));
            assert_eq!(search.unvisited_value(index, 0), 0.0);
            search.record_value(index, 0.2);
            search.selected_prior.as_mut().unwrap()[index] = 0.25;
        }
        let mut workspace = Workspace::new(InputFormat::StmTokensV1, 2, &search)?;
        search.path.extend([0, 1]);
        for _ in 0..2 {
            workspace.batch.reserve(
                &mut workspace.reservations,
                &search,
                2,
                &[],
                LeafValue::Known(0.5),
            );
        }
        assert_eq!(
            (
                workspace.reservations.node(0),
                workspace.reservations.node(1),
                workspace.reservations.node(2)
            ),
            (2, 2, 0)
        );
        assert!((search.unvisited_value(0, 3) - 0.2 / 3.0).abs() <= f32::EPSILON);
        assert_eq!(search.unvisited_value(1, 3), 0.0);
        assert!((search.unvisited_value(1, 1) - 0.065).abs() <= f32::EPSILON);
        workspace.batch.cancel(&mut workspace.reservations, &search);
        assert!(workspace.is_idle());
        Ok(())
    }

    #[test]
    fn discarded_collisions_keep_the_path_reserved_until_batch_commit() -> Result<()> {
        let mut pos = Position::new();
        pos.set_hirate();
        let mut history = History::new(&pos);
        let mut search = Search::new(Config {
            discard_pending_leaf_collisions: true,
            dlshogi_parent_stats: true,
            fpu_mode: FpuMode::Cumulative,
            ..Config::default()
        })?;
        search.push_node();
        search.push_node();
        search.edges.push(edge(resolved(&pos, "7g7f"), 1.0, 1));
        expand(&mut search, 0, 0, 1);
        let mut workspace = Workspace::new(InputFormat::StmTokensV1, 4, &search)?;
        let control = Control {
            budget: Limits {
                visits: 10,
                time: None,
            }
            .into(),
            stop: &AtomicBool::new(false),
            start: Instant::now(),
            history_len: 1,
        };
        let batch = &mut workspace.batch;
        let reservations = &mut workspace.reservations;
        for row in 0..4 {
            let result = collect_from_root(
                &mut search,
                batch,
                reservations,
                &mut pos,
                &mut history,
                &control,
            )?;
            assert!(matches!(
                (row, result),
                (0, Collected::Neural) | (1..=3, Collected::Discarded)
            ));
            assert_eq!(reservations.edge(0), row + 1);
            assert_eq!(reservations.node(0), row + 1);
            assert_eq!(reservations.pending_visits(), 1);
        }
        assert_eq!(search.selected_prior.as_ref().unwrap()[0], 4.0);
        let inference = batch.inference.as_mut().unwrap();
        assert_eq!(inference.inputs.len(), 1);
        inference.values[0] = 0.25;
        commit(&mut search, batch, reservations);
        assert!(workspace.is_idle());
        assert!(history.matches(&pos));
        assert_eq!((search.nodes[0].visits, search.nodes[0].value_sum), (1, 0.75));
        assert_eq!((search.edges[0].visits, search.edges[0].value_sum), (1, 0.75));
        assert_eq!((search.nodes[1].visits, search.nodes[1].value_sum), (0, 0.0));
        Ok(())
    }

    fn select_between_visited_and_unvisited(config: Config) -> Result<Option<usize>> {
        let mut search = Search::new(config)?;
        search.push_node();
        expand(&mut search, 0, 0, 2);
        search.record_value(0, 0.0);
        search.record_value(0, 1.0);
        search.edges.push(edge_with(0.58, None, 1, 1.0));
        search.edges.push(edge_with(0.42, None, 0, 0.0));
        Ok(search.select_edge(0, &NoReservations))
    }

    #[test]
    fn cpuct_log_changes_selected_edge() -> Result<()> {
        assert_eq!(select_between_visited_and_unvisited(Config::default())?, Some(0));
        let config = Config {
            cpuct_log: CpuctLog {
                factor: 2.0,
                base: 1,
                add_one: false,
            },
            ..Config::default()
        };
        assert_eq!(select_between_visited_and_unvisited(config)?, Some(1));
        Ok(())
    }

    #[test]
    fn stdev_scale_changes_selected_edge() -> Result<()> {
        assert_eq!(select_between_visited_and_unvisited(Config::default())?, Some(0));
        let config = Config {
            stdev_scale: 1.0,
            ..Config::default()
        };
        assert_eq!(select_between_visited_and_unvisited(config)?, Some(1));
        Ok(())
    }

    #[test]
    fn fpu_counts_reselections_and_cancelled_reservations_by_mode() -> Result<()> {
        for mode in [FpuMode::Cumulative, FpuMode::Visited] {
            let mut search = Search::new(Config {
                fpu_mode: mode,
                root_fpu_reduction: 1.0,
                ..Config::default()
            })?;
            search.push_node();
            search.push_node();
            expand(&mut search, 0, 0, 2);
            search.record_value(0, 0.75);
            search.edges.push(edge_with(0.75, Some(1), 0, 0.0));
            search.edges.push(edge_with(0.25, None, 0, 0.0));
            let mut workspace = Workspace::new(InputFormat::StmTokensV1, 2, &search)?;
            assert_eq!(search.unvisited_value(0, search.nodes[0].visits), 0.75);
            assert_eq!(search.select_edge(0, &workspace.reservations), Some(0));
            search.path.push(0);
            workspace.batch.reserve(
                &mut workspace.reservations,
                &search,
                1,
                &[],
                LeafValue::Known(0.5),
            );
            if mode == FpuMode::Visited {
                assert_eq!(search.unvisited_value(0, search.nodes[0].visits), 0.75);
            }
            workspace.batch.cancel(&mut workspace.reservations, &search);
            assert!(workspace.is_idle());
            assert_eq!(search.select_edge(0, &workspace.reservations), Some(0));
            search.edges[0].visits = 3;
            if mode == FpuMode::Cumulative {
                assert_eq!(search.selected_prior.as_ref().unwrap()[0], 1.5);
                assert_eq!(search.unvisited_value(0, search.nodes[0].visits), 0.0);
            } else {
                assert_eq!(
                    search.unvisited_value(0, search.nodes[0].visits),
                    0.75 - 0.75_f32.sqrt()
                );
            }
            let expected = usize::from(mode == FpuMode::Cumulative);
            assert_eq!(search.select_edge(0, &workspace.reservations), Some(expected));
            search.nodes[1].outcome = Some(Outcome::Loss);
            assert_eq!(search.select_edge(0, &workspace.reservations), Some(0));
            search.nodes[1].outcome = Some(Outcome::Win);
            search.nodes[0].edge_count = 1;
            assert_eq!(search.select_edge(0, &workspace.reservations), None);
            if let Some(priors) = &search.selected_prior {
                assert_eq!(priors[0], 1.75);
            }
        }
        Ok(())
    }

    fn mean(edge: &Edge) -> f32 {
        if edge.visits == 0 {
            0.5
        } else {
            (edge.value_sum / edge.visits as f64) as f32
        }
    }

    /// 予約を見ない単一経路の選択式を、共通の関数を通さずに書いたもの。
    fn scalar_choice(search: &Search, index: usize) -> usize {
        let node = &search.nodes[index];
        let scale = search.config.cpuct * (node.visits.max(1) as f64).sqrt() as f32;
        let mut selected = node.first_edge;
        let mut maximum = f32::NEG_INFINITY;
        for edge_index in node.first_edge..node.first_edge + node.edge_count {
            let edge = &search.edges[edge_index];
            let outcome = edge.child.and_then(|child| search.nodes[child].outcome);
            if outcome == Some(Outcome::Loss) {
                return edge_index;
            }
            if outcome == Some(Outcome::Win) {
                continue;
            }
            let score = mean(edge) + scale * edge.prior / (1.0 + edge.visits as f32);
            if score > maximum {
                maximum = score;
                selected = edge_index;
            }
        }
        selected
    }

    /// 予約つきの選択式を、共通の関数を通さずに書いたもの。
    fn reserved_choice(search: &Search, workspace: &Workspace, index: usize) -> Option<usize> {
        let node = &search.nodes[index];
        let parent = node.visits + u64::from(workspace.reservations.node_inflight[index]);
        let scale = search.config.cpuct * (parent.max(1) as f64).sqrt() as f32;
        let mut selected = None;
        let mut maximum = f32::NEG_INFINITY;
        for edge_index in node.first_edge..node.first_edge + node.edge_count {
            let edge = &search.edges[edge_index];
            if let Some(child) = edge.child {
                let child_node = &search.nodes[child];
                let pending = !child_node.expanded
                    && child_node.outcome.is_none()
                    && workspace.reservations.node_inflight[child] > 0;
                if workspace.reservations.node_blocked[child] || pending {
                    continue;
                }
                match child_node.outcome {
                    Some(Outcome::Loss) => return Some(edge_index),
                    Some(Outcome::Win) => continue,
                    Some(Outcome::Draw) | None => {}
                }
            }
            let score = mean(edge)
                + scale * edge.prior
                    / (1.0
                        + edge.visits as f32
                        + workspace.reservations.edge_inflight[edge_index] as f32);
            if score > maximum {
                maximum = score;
                selected = Some(edge_index);
            }
        }
        selected
    }

    #[test]
    fn all_winning_children_leave_only_the_scalar_first_edge_fallback() -> Result<()> {
        let mut search = Search::new(Config {
            tree_memory_mb: 1,
            ..Config::default()
        })?;
        search.nodes.extend((0..4).map(|_| Node::new()));
        expand(&mut search, 0, 0, 1);
        expand(&mut search, 1, 1, 2);
        for child in 1..4 {
            search.edges.push(edge_with(1.0, Some(child), 0, 0.0));
        }
        search.nodes[2].outcome = Some(Outcome::Win);
        search.nodes[3].outcome = Some(Outcome::Win);
        let workspace = Workspace::new(InputFormat::StmTokensV1, 2, &search)?;
        assert_eq!(search.select(1), search.nodes[1].first_edge);
        assert_eq!(search.select_edge(1, &workspace.reservations), None);
        Ok(())
    }

    #[test]
    fn selection_matches_independently_written_scalar_and_reserved_formulas() -> Result<()> {
        let mut search = Search::new(Config {
            batch_size: 2,
            tree_memory_mb: 1,
            ..Config::default()
        })?;
        let mut state = 0x2545_f491_4f6c_dd1du64;
        let mut next = |bound: u64| {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            state % bound
        };
        let (mut forced, mut skipped_wins, mut empty, mut unavailable, mut differs) =
            (0, 0, 0, 0, 0);
        for _ in 0..2000 {
            search.nodes.clear();
            search.edges.clear();
            search.nodes.push(Node::new());
            let count = 1 + next(12) as usize;
            let mut parent_visits = 0;
            for _ in 0..count {
                let visits = next(4) * next(40);
                let value_sum = visits as f64 * next(1001) as f64 / 1000.0;
                let child = (visits > 0 || next(3) == 0).then(|| {
                    let mut node = Node::new();
                    node.expanded = visits > 0;
                    node.outcome = match next(12) {
                        0 => Some(Outcome::Win),
                        1 => Some(Outcome::Loss),
                        2 => Some(Outcome::Draw),
                        _ => None,
                    };
                    search.nodes.push(node);
                    search.nodes.len() - 1
                });
                search
                    .edges
                    .push(edge_with(next(1001) as f32 / 1000.0, child, visits, value_sum));
                parent_visits += visits;
            }
            search.nodes[0].visits = parent_visits + next(2);
            expand(&mut search, 0, 0, count);
            let has = |wanted: Outcome| {
                search.edges.iter().any(|edge| {
                    edge.child.and_then(|child| search.nodes[child].outcome) == Some(wanted)
                })
            };
            forced += usize::from(has(Outcome::Loss));
            skipped_wins += usize::from(has(Outcome::Win));

            let mut workspace = Workspace::new(InputFormat::StmTokensV1, 2, &search)?;
            let scalar = scalar_choice(&search, 0);
            assert_eq!(search.select(0), scalar);
            let unreserved = search.select_edge(0, &workspace.reservations);
            assert_eq!(unreserved, reserved_choice(&search, &workspace, 0));
            assert_eq!(unreserved.unwrap_or(0), scalar);
            empty += usize::from(unreserved.is_none());

            workspace.reservations.node_inflight[0] = next(4) as u32 * next(30) as u32;
            for edge_index in 0..count {
                workspace.reservations.edge_inflight[edge_index] = next(3) as u32 * next(8) as u32;
                if let Some(child) = search.edges[edge_index].child {
                    workspace.reservations.node_inflight[child] = next(4) as u32 / 3;
                    workspace.reservations.node_blocked[child] = next(6) == 0;
                }
            }
            let reserved = search.select_edge(0, &workspace.reservations);
            assert_eq!(reserved, reserved_choice(&search, &workspace, 0));
            unavailable += usize::from(reserved.is_none() && unreserved.is_some());
            differs += usize::from(reserved.is_some() && reserved != unreserved);
        }
        for covered in [forced, skipped_wins, empty, unavailable, differs] {
            assert!(covered > 0, "{forced} {skipped_wins} {empty} {unavailable} {differs}");
        }
        Ok(())
    }

    #[test]
    fn mover_draw_backup_stays_on_the_same_side_after_all_replies_are_known() -> Result<()> {
        let mut pos = Position::new();
        pos.set_sfen("4k4/9/9/9/9/9/9/9/4K4 b - 1")?;
        let mut history = History::new(&pos);
        let mut search = Search::new(Config {
            draw_value_mode: DrawValueMode::Mover,
            mover_draw_values: [0.6; 2],
            max_game_ply: 2,
            ..Config::default()
        })?;
        search.nodes.resize_with(4, Node::new);
        let first = resolved(&pos, "5i6i");
        pos.do_move(first, pos.gives_check(first));
        search.edges.extend([
            edge(first, 1.0, 1),
            edge(resolved(&pos, "5a6a"), 0.5, 2),
            edge(resolved(&pos, "5a4a"), 0.5, 3),
        ]);
        pos.undo_move(first);
        expand(&mut search, 0, 0, 1);
        expand(&mut search, 1, 1, 2);
        search.nodes[3].outcome = Some(Outcome::Win);
        for _ in 0..2 {
            let before = search.edges[0].value_sum;
            assert_eq!(
                search.simulate(
                    &mut pos,
                    &mut history,
                    &mut Recorder::default(),
                    Some(mate::ProbeControl {
                        stop: &AtomicBool::new(false),
                        clock: None
                    })
                )?,
                Simulation::Visited
            );
            assert_eq!(search.edges[0].value_sum - before, f64::from(1.0 - 0.6_f32));
            assert_eq!(search.nodes[2].outcome, Some(Outcome::Draw));
            assert_eq!(search.nodes[1].outcome, None);
        }
        Ok(())
    }

    #[test]
    fn virtual_loss_lowers_q_only_while_an_edge_is_reserved() -> Result<()> {
        let mut search = Search::new(Config::default())?;
        search.nodes.resize_with(3, Node::new);
        search.edges.extend([
            edge_with(0.5, Some(1), 2, 1.8),
            edge_with(0.5, None, 2, 1.5),
            edge_with(1.0, Some(2), 1, 0.5),
        ]);
        expand(&mut search, 0, 0, 2);
        expand(&mut search, 1, 2, 1);
        search.config.cpuct = 0.001;
        let mut workspace = Workspace::new(InputFormat::StmTokensV1, 2, &search)?;
        search.config.virtual_loss = true;
        assert_eq!(search.select_edge(0, &workspace.reservations), Some(0));
        search.path.extend([0, 2]);
        for cancel in [false, true] {
            workspace.batch.reserve(
                &mut workspace.reservations,
                &search,
                2,
                &[],
                LeafValue::Known(0.5),
            );
            search.config.virtual_loss = false;
            assert_eq!(search.select_edge(0, &workspace.reservations), Some(0));
            search.config.virtual_loss = true;
            assert_eq!(search.select_edge(0, &workspace.reservations), Some(1));
            if cancel {
                workspace.batch.cancel(&mut workspace.reservations, &search);
            } else {
                workspace.batch.release(&mut workspace.reservations, &search, 0);
                workspace.batch.clear(&mut workspace.reservations);
            }
            assert_eq!(search.select_edge(0, &workspace.reservations), Some(0));
            assert!(workspace.is_idle());
        }
        Ok(())
    }

    #[test]
    fn reservations_lower_exploration_and_skip_unavailable_children() -> Result<()> {
        let mut search = Search::new(Config {
            batch_size: 2,
            tree_memory_mb: 1,
            ..Config::default()
        })?;
        search.nodes.resize_with(4, Node::new);
        search.nodes[0].visits = 6;
        search.edges.extend([
            edge_with(0.4, Some(1), 3, 1.5),
            edge_with(0.3, Some(2), 3, 1.5),
            edge_with(0.3, Some(3), 0, 0.0),
        ]);
        expand(&mut search, 0, 0, 3);
        expand(&mut search, 1, 0, 0);
        expand(&mut search, 2, 0, 0);
        let mut workspace = Workspace::new(InputFormat::StmTokensV1, 2, &search)?;
        assert_eq!(search.select_edge(0, &workspace.reservations), Some(2));
        workspace.reservations.node_inflight[3] = 1;
        assert_eq!(search.select_edge(0, &workspace.reservations), Some(0));
        workspace.reservations.edge_inflight[0] = 2;
        assert_eq!(search.select_edge(0, &workspace.reservations), Some(1));
        workspace.reservations.node_blocked[2] = true;
        assert_eq!(search.select_edge(0, &workspace.reservations), Some(0));
        workspace.reservations.node_blocked[1] = true;
        assert_eq!(search.select_edge(0, &workspace.reservations), None);
        search.nodes[2].outcome = Some(Outcome::Loss);
        assert_eq!(search.select_edge(0, &workspace.reservations), None);
        workspace.reservations.node_blocked[2] = false;
        assert_eq!(search.select_edge(0, &workspace.reservations), Some(1));

        search.nodes.truncate(1);
        search.edges.clear();
        search.nodes[0].visits = 2;
        search
            .edges
            .extend([edge_with(0.1, None, 5, 3.0), edge_with(0.3, None, 5, 2.5)]);
        expand(&mut search, 0, 0, 2);
        let mut workspace = Workspace::new(InputFormat::StmTokensV1, 2, &search)?;
        assert_eq!(search.select_edge(0, &workspace.reservations), Some(0));
        workspace.reservations.node_inflight[0] = 7;
        assert_eq!(search.select_edge(0, &workspace.reservations), Some(1));
        Ok(())
    }

    #[test]
    fn expiry_poll_hook_clears_after_normal_drop_and_unwind() {
        {
            let guard = expiry_poll::Guard::arm(1, expiry_poll::Cause::Stop);
            assert!(matches!(expiry_poll::poll(), Some(expiry_poll::Cause::Stop)));
            assert_eq!(guard.polls(), 1);
        }
        assert!(expiry_poll::poll().is_none());
        let result = std::panic::catch_unwind(|| {
            let guard = expiry_poll::Guard::arm(1, expiry_poll::Cause::Deadline);
            assert!(matches!(expiry_poll::poll(), Some(expiry_poll::Cause::Deadline)));
            assert_eq!(guard.polls(), 1);
            panic!("exercise poll hook cleanup");
        });
        assert!(result.is_err());
        assert!(expiry_poll::poll().is_none());
    }

    #[test]
    fn expiry_during_collection_cancels_pending_at_the_dispatch_guard() -> Result<()> {
        for cause in [expiry_poll::Cause::Stop, expiry_poll::Cause::Deadline] {
            for immediate_cache_hits in [false, true] {
                let mut search = Search::new(Config {
                    immediate_cache_hits,
                    batch_size: 4,
                    tree_memory_mb: 1,
                    ..Config::default()
                })?;
                search.nodes.resize_with(3, Node::new);
                let mut pos = Position::new();
                pos.set_hirate();
                let original = pos.to_sfen();
                search.edges.push(edge(resolved(&pos, "7g7f"), 0.5, 1));
                search.edges.push(edge(resolved(&pos, "2g2f"), 0.5, 2));
                expand(&mut search, 0, 0, 2);
                let mut workspace = Workspace::new(InputFormat::StmTokensV1, 4, &search)?;
                let mut history = History::new(&pos);
                let stop = AtomicBool::new(false);
                let control = Control {
                    budget: Limits {
                        visits: 4,
                        time: (cause == expiry_poll::Cause::Deadline).then_some(Duration::MAX),
                    }
                    .into(),
                    stop: &stop,
                    start: Instant::now(),
                    history_len: history.len(),
                };
                let mv = search.edges[1].mv;
                pos.do_move(mv, pos.gives_check(mv));
                let cached = Some(rshogi_dl::tokens::encode(&pos)?);
                pos.undo_move(mv);
                let mut evaluator = Recorder {
                    cached,
                    ..Recorder::default()
                };
                // 外側で1回、各子の根と葉で2回ずつ確認し、2番目の葉（命中時は次の根）で停止する。
                let target = if immediate_cache_hits { 6 } else { 5 };
                let hook = expiry_poll::Guard::arm(target, cause);
                assert!(!run(
                    &mut search,
                    &mut pos,
                    &mut history,
                    &mut evaluator,
                    &mut workspace,
                    control,
                    &mut |_| {},
                )?);
                assert_eq!(hook.polls(), target + 1);
                assert_eq!(workspace.batch.paths[0], 0);
                assert_ne!(workspace.batch.moves[0], Move::NONE);
                assert!(evaluator.batches.is_empty());
                assert_eq!(evaluator.scalar_calls, 0);
                assert!(workspace.is_idle());
                let completed = u64::from(immediate_cache_hits);
                assert_eq!(search.nodes[0].visits, completed);
                assert_eq!(search.edges[0].visits, 0);
                assert_eq!(search.edges[1].visits, completed);
                assert_eq!(search.nodes[2].expanded, immediate_cache_hits);
                assert_eq!(search.evaluations, completed);
                assert_eq!(pos.to_sfen(), original);
                assert!(history.matches(&pos));
                assert_eq!(history.len(), 1);
                assert_eq!(history.outcome(), None);
                assert!(search.path.is_empty());
            }
        }
        Ok(())
    }

    #[test]
    fn nonroot_blocked_descendants_backtrack_to_a_root_sibling() -> Result<()> {
        let mut search = Search::new(Config {
            batch_size: 4,
            max_depth: 8,
            tree_memory_mb: 1,
            ..Config::default()
        })?;
        search.nodes.resize_with(6, Node::new);
        let mut pos = Position::new();
        pos.set_hirate();
        let original = pos.to_sfen();
        let first = resolved(&pos, "7g7f");
        let sibling = resolved(&pos, "2g2f");
        let mut reference = Position::new();
        reference.set_sfen(&original)?;
        reference.do_move(first, reference.gives_check(first));
        let reply = resolved(&reference, "7c7d");
        reference.do_move(reply, reference.gives_check(reply));
        let grandchild_moves = [resolved(&reference, "7f7e"), resolved(&reference, "2g2f")];
        search.edges.extend([
            edge(first, 1.0, 1),
            edge(sibling, 0.0, 2),
            edge(reply, 1.0, 3),
            edge(grandchild_moves[0], 0.5, 4),
            edge(grandchild_moves[1], 0.5, 5),
        ]);
        expand(&mut search, 0, 0, 2);
        expand(&mut search, 1, 2, 1);
        expand(&mut search, 3, 3, 2);
        let mut expected = Vec::new();
        let mut expected_sfen = Vec::new();
        for mv in grandchild_moves {
            reference.do_move(mv, reference.gives_check(mv));
            expected.push(rshogi_dl::tokens::encode(&reference)?);
            expected_sfen.push(reference.to_sfen());
            reference.undo_move(mv);
        }
        reference.set_sfen(&original)?;
        reference.do_move(sibling, reference.gives_check(sibling));
        expected.push(rshogi_dl::tokens::encode(&reference)?);
        expected_sfen.push(reference.to_sfen());
        let mut history = History::new(&pos);
        let stop = AtomicBool::new(false);
        let control = Control {
            budget: Limits {
                visits: 4,
                time: None,
            }
            .into(),
            stop: &stop,
            start: Instant::now(),
            history_len: history.len(),
        };
        let mut workspace = Workspace::new(InputFormat::StmTokensV1, 4, &search)?;
        for (row, path) in [&[0, 2, 3][..], &[0, 2, 4][..], &[1][..]].into_iter().enumerate() {
            assert!(matches!(
                collect(
                    &mut search,
                    &mut workspace.batch,
                    &mut workspace.reservations,
                    &mut pos,
                    &mut history,
                    &control
                )?,
                Collected::Neural
            ));
            assert_eq!(search.path, path);
            assert_eq!(pos.to_sfen(), expected_sfen[row]);
            assert_eq!(history.len(), control.history_len + path.len());
            assert!(history.matches(&pos));
            assert_eq!(
                workspace
                    .batch
                    .inference
                    .as_mut()
                    .unwrap()
                    .inputs
                    .view()
                    .row(row)
                    .unwrap()
                    .tokens(),
                Some(&expected[row])
            );
            restore_root(&mut search, &mut pos, &mut history, control.history_len);
            assert_eq!(pos.to_sfen(), original);
            assert_eq!(history.len(), control.history_len);
            assert!(history.matches(&pos));
            assert_eq!(history.outcome(), None);
        }
        assert_eq!(workspace.batch.pending.len(), 3);
        assert!(workspace.reservations.node_blocked[1]);
        assert!(workspace.reservations.node_blocked[3]);
        assert_eq!(workspace.reservations.blocked, [3, 1]);
        assert_eq!(&workspace.reservations.edge_inflight[..5], &[2, 1, 2, 1, 1]);
        assert_eq!(&workspace.reservations.node_inflight[..6], &[3, 2, 1, 2, 1, 1]);
        assert!(workspace.reservations.reserved_edges > 0);
        workspace.batch.cancel(&mut workspace.reservations, &search);
        assert!(workspace.is_idle());
        assert!(search.path.is_empty());
        assert!(search.nodes.iter().all(|node| node.visits == 0));
        assert!(search.edges.iter().all(|edge| edge.visits == 0));
        Ok(())
    }

    #[test]
    fn repetition_at_a_leaf_is_separate_from_the_same_fresh_neural_input() -> Result<()> {
        let mut pos = Position::new();
        pos.set_sfen("4k4/9/9/9/9/9/9/9/4K4 b - 1")?;
        let leaf_tokens = rshogi_dl::tokens::encode(&pos)?;
        let mut repeated = History::new(&pos);
        for _ in 0..2 {
            for text in ["5i6i", "5a6a", "6i5i", "6a5a"] {
                let mv = resolved(&pos, text);
                pos.do_move(mv, pos.gives_check(mv));
                repeated.push(&pos);
            }
        }
        for text in ["5i6i", "5a6a", "6i5i"] {
            let mv = resolved(&pos, text);
            pos.do_move(mv, pos.gives_check(mv));
            repeated.push(&pos);
        }
        let original = pos.to_sfen();
        assert_eq!(repeated.len(), 12);
        assert_eq!(repeated.outcome(), None);
        for has_repetition in [true, false] {
            let mut history = if has_repetition {
                repeated.clone()
            } else {
                History::new(&pos)
            };
            let history_len = history.len();
            let mut search = Search::new(Config {
                batch_size: 4,
                tree_memory_mb: 1,
                ..Config::default()
            })?;
            search.nodes.resize_with(2, Node::new);
            search.edges.push(edge(resolved(&pos, "6a5a"), 1.0, 1));
            expand(&mut search, 0, 0, 1);
            let mut workspace = Workspace::new(InputFormat::StmTokensV1, 4, &search)?;
            let stop = AtomicBool::new(false);
            let control = Control {
                budget: Limits {
                    visits: 1,
                    time: None,
                }
                .into(),
                stop: &stop,
                start: Instant::now(),
                history_len,
            };
            let mut evaluator = Recorder::default();
            assert!(!run(
                &mut search,
                &mut pos,
                &mut history,
                &mut evaluator,
                &mut workspace,
                control,
                &mut |_| {},
            )?);
            assert_eq!(
                search.nodes[1].outcome,
                if has_repetition {
                    Some(Outcome::Draw)
                } else {
                    None
                }
            );
            assert_eq!(search.nodes[0].visits, 1);
            assert_eq!(search.nodes[1].visits, 1);
            assert_eq!(search.evaluations, u64::from(!has_repetition));
            assert_eq!(evaluator.scalar_calls, 0);
            if has_repetition {
                assert!(evaluator.batches.is_empty());
            } else {
                assert_eq!(evaluator.batches, vec![vec![leaf_tokens]]);
            }
            assert!(workspace.is_idle());
            assert_eq!(pos.to_sfen(), original);
            assert!(history.matches(&pos));
            assert_eq!(history.len(), history_len);
            assert_eq!(history.outcome(), None);
            let mv = resolved(&pos, "6a5a");
            pos.do_move(mv, pos.gives_check(mv));
            history.push(&pos);
            assert_eq!(
                history.outcome(),
                if has_repetition {
                    Some(Outcome::Draw)
                } else {
                    None
                }
            );
            pos.undo_move(mv);
            history.truncate(history_len);
            assert_eq!(pos.to_sfen(), original);
            assert!(history.matches(&pos));
        }
        Ok(())
    }

    #[cfg(feature = "lazy-batch-metadata")]
    #[test]
    fn metadata_growth_is_bounded_and_preserves_live_reservations() -> Result<()> {
        let mut search = Search::new(Config {
            tree_memory_mb: 1,
            ..Config::default()
        })?;
        search.nodes.push(Node::new());
        let mut workspace = Workspace::new(InputFormat::StmTokensV1, 4, &search)?;
        assert_eq!(workspace.reservations.node_inflight.len(), 1);
        assert_eq!(workspace.reservations.node_blocked.len(), 1);
        assert!(workspace.reservations.edge_inflight.is_empty());
        workspace.reservations.node_inflight[0] = 2;
        workspace.reservations.block(0);
        for required in [2, 3, 7, 9, 33] {
            workspace.reservations.ensure_nodes(required, search.node_limit)?;
            assert!(workspace.reservations.node_inflight.len() >= required);
            assert!(workspace.reservations.node_inflight.len() <= required * 2);
            assert_eq!(
                workspace.reservations.node_inflight.len(),
                workspace.reservations.node_blocked.len()
            );
            assert_eq!(workspace.reservations.node_inflight[0], 2);
            assert!(workspace.reservations.node_blocked[0]);
            assert!(workspace.reservations.node_inflight[1..].iter().all(|&count| count == 0));
            assert!(workspace.reservations.node_blocked[1..].iter().all(|&value| !value));
            assert_eq!(workspace.allocated_bytes(), workspace.measure_bytes()?);
        }
        for required in [1, 3, 33, 65, 257] {
            workspace.reservations.ensure_edges(required, search.edge_limit)?;
            assert!(workspace.reservations.edge_inflight.len() >= required);
            assert!(workspace.reservations.edge_inflight.len() <= required * 2);
            assert_eq!(workspace.allocated_bytes(), workspace.measure_bytes()?);
            workspace.reservations.edge_inflight[0] = 3;
        }
        let bytes = workspace.allocated_bytes();
        workspace.reservations.ensure_nodes(1, search.node_limit)?;
        workspace.reservations.ensure_edges(1, search.edge_limit)?;
        assert_eq!(workspace.reservations.node_inflight[0], 2);
        assert_eq!(workspace.reservations.edge_inflight[0], 3);
        assert_eq!(workspace.allocated_bytes(), bytes);
        workspace.reservations.node_inflight[0] = 0;
        workspace.reservations.edge_inflight[0] = 0;
        workspace.batch.clear(&mut workspace.reservations);
        assert!(workspace.is_idle());
        assert_eq!(workspace.allocated_bytes(), bytes);
        assert_eq!(growth_target(33, 63)?, 63);
        assert!(growth_target(0, 63).is_err());
        assert!(growth_target(64, 63).is_err());
        assert!(workspace.reservations.ensure_nodes(usize::MAX, usize::MAX).is_err());
        Ok(())
    }

    #[cfg(feature = "lazy-batch-metadata")]
    #[test]
    fn growth_failure_cancels_pending_and_restores_a_nonroot_path() -> Result<()> {
        use growth_fault::Point;
        for point in [Point::NodeInflight, Point::NodeBlocked, Point::EdgeInflight] {
            let mut search = Search::new(Config {
                batch_size: 4,
                tree_memory_mb: 1,
                ..Config::default()
            })?;
            let mut pos = Position::new();
            pos.set_hirate();
            let original = pos.to_sfen();
            let first = resolved(&pos, "7g7f");
            let mut reference = Position::new();
            reference.set_sfen(&original)?;
            reference.do_move(first, reference.gives_check(first));
            let reply = resolved(&reference, "7c7d");
            search.nodes.resize_with(2, Node::new);
            search.edges.push(edge(first, 1.0, 1));
            search.edges.push(Edge {
                child: None,
                ..edge(reply, 1.0, 1)
            });
            expand(&mut search, 0, 0, 1);
            expand(&mut search, 1, 1, 1);
            let mut workspace = Workspace::new(InputFormat::StmTokensV1, 4, &search)?;
            workspace.batch.reserve(
                &mut workspace.reservations,
                &search,
                0,
                &[],
                LeafValue::Known(0.5),
            );
            let mut history = History::new(&pos);
            let mut evaluator = Recorder::default();
            let stop = AtomicBool::new(false);
            let hook = growth_fault::Guard::arm(point);
            let error = run(
                &mut search,
                &mut pos,
                &mut history,
                &mut evaluator,
                &mut workspace,
                Control {
                    budget: Limits {
                        visits: 8,
                        time: None,
                    }
                    .into(),
                    stop: &stop,
                    start: Instant::now(),
                    history_len: 1,
                },
                &mut |_| {},
            )
            .unwrap_err();
            assert_eq!(error.to_string(), "metadata allocation failed");
            assert_eq!(pos.to_sfen(), original);
            assert_eq!(history.len(), 1);
            assert!(history.matches(&pos));
            assert!(search.path.is_empty());
            assert!(workspace.is_idle());
            assert!(evaluator.batches.is_empty());
            assert_eq!(evaluator.scalar_calls, 0);
            assert_eq!(search.nodes[0].visits, 0);
            if point == Point::NodeBlocked {
                assert!(
                    workspace.reservations.node_inflight.capacity()
                        > workspace.reservations.node_inflight.len()
                );
                assert_eq!(workspace.reservations.node_inflight.len(), 2);
                assert_eq!(workspace.reservations.node_blocked.len(), 2);
            }
            if point == Point::EdgeInflight {
                assert_eq!(search.nodes.len(), 3);
                assert!(search.edges[1].child.is_some());
            } else {
                assert_eq!(search.nodes.len(), 2);
                assert!(search.edges[1].child.is_none());
            }
            drop(hook);
        }
        Ok(())
    }

    #[cfg(feature = "lazy-batch-metadata")]
    #[test]
    fn failed_growth_drops_the_public_workspace_and_allows_a_fresh_run() -> Result<()> {
        for point in [
            growth_fault::Point::NodeInflight,
            growth_fault::Point::NodeBlocked,
            growth_fault::Point::EdgeInflight,
        ] {
            let mut search = Search::new(Config {
                batch_size: 4,
                tree_memory_mb: 1,
                ..Config::default()
            })?;
            let mut pos = Position::new();
            pos.set_hirate();
            let original = pos.to_sfen();
            let mut history = History::new(&pos);
            let mut evaluator = Recorder::default();
            let stop = AtomicBool::new(false);
            let limits = Limits {
                visits: 16,
                time: None,
            };
            let hook = growth_fault::Guard::arm(point);
            let error =
                search.run(&mut pos, &mut history, &mut evaluator, limits, &stop).unwrap_err();
            assert_eq!(error.to_string(), "metadata allocation failed");
            assert!(search.batch.is_none());
            assert_eq!(search.batch_workspace_bytes(), 0);
            assert_eq!(pos.to_sfen(), original);
            assert_eq!(history.len(), 1);
            assert!(history.matches(&pos));
            assert_eq!(evaluator.scalar_calls, 0);
            assert_eq!(
                evaluator.batches.len(),
                usize::from(point != growth_fault::Point::EdgeInflight)
            );
            drop(hook);
            let result = search.run(&mut pos, &mut history, &mut evaluator, limits, &stop)?;
            assert_eq!(result.visits, 16);
            let bytes = search.batch_workspace_bytes();
            let retained = search.batch.as_ref().unwrap();
            assert!(retained.is_idle());
            assert_eq!(bytes, retained.measure_bytes()?);
            let result = search.run(
                &mut pos,
                &mut history,
                &mut evaluator,
                Limits {
                    visits: 1,
                    time: None,
                },
                &stop,
            )?;
            assert_eq!(result.visits, 1);
            assert_eq!(search.batch_workspace_bytes(), bytes);
        }
        Ok(())
    }

    #[cfg(feature = "lazy-batch-metadata")]
    #[test]
    fn allocation_fault_guard_clears_after_drop_and_unwind() {
        {
            let guard = growth_fault::Guard::arm(growth_fault::Point::EdgeInflight);
            assert!(growth_fault::check(growth_fault::Point::EdgeInflight).is_err());
            drop(guard);
        }
        assert!(growth_fault::check(growth_fault::Point::EdgeInflight).is_ok());
        let result = std::panic::catch_unwind(|| {
            let guard = growth_fault::Guard::arm(growth_fault::Point::NodeBlocked);
            assert!(guard.is_armed());
            assert!(growth_fault::check(growth_fault::Point::NodeBlocked).is_err());
            panic!("exercise allocation hook cleanup");
        });
        assert!(result.is_err());
        assert!(growth_fault::check(growth_fault::Point::NodeBlocked).is_ok());
    }

    #[test]
    fn workspace_size_products_are_checked_without_allocating() -> Result<()> {
        assert!(elements(usize::MAX, 2).is_err());
        assert!(filled(usize::MAX, 0u8).is_err());
        let search = Search::new(Config::default())?;
        for capacity in [0, 1, 1025, usize::MAX] {
            assert!(Workspace::new(InputFormat::StmTokensV1, capacity, &search).is_err());
        }
        Ok(())
    }
}
