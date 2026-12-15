use std::ptr;
use std::sync::atomic::Ordering::*;
use std::sync::mpsc::Receiver;
use std::thread;

use anyhow::Context;
use rshogi_dl::{InputFormat, LegalLabels};

use super::tree::{LockWait, Metadata, SharedEdge, SharedNode, Stage, State};
use super::{DirectSlots, Packet, Reply, Request, Run, Transport};
use crate::*;

mod prefetch;
use prefetch::Candidate;

#[derive(Clone, Copy)]
struct Step<'tree> {
    parent: &'tree SharedNode,
    edge: &'tree SharedEdge,
}

#[derive(Clone, Copy)]
enum Leaf {
    Collision,
    Known(f32),
    Terminal(Terminal),
    Neural {
        row: usize,
        count: usize,
        cached: bool,
    },
}

#[derive(Clone, Copy)]
struct Row<'tree> {
    node: &'tree SharedNode,
    path: usize,
    leaf: Leaf,
    claimed: bool,
    token: bool,
}

pub(super) struct Worker {
    pos: Position,
    history: History,
    mate: Option<LeafMateSearch>,
    batch: Batch,
    prefetch: Vec<Candidate>,
}

struct WorkerRun<'tree, 'workspace> {
    pos: &'workspace mut Position,
    history: &'workspace mut History,
    mate: &'workspace mut Option<LeafMateSearch>,
    batch: ScopedBatch<'tree, 'workspace>,
    prefetch: &'workspace mut Vec<Candidate>,
    prefetched_rows: u64,
    path: Vec<Step<'tree>>,
    blocked: Vec<&'tree SharedNode>,
    waits: LockWait,
    collisions: u64,
    queue_delay: Duration,
    completion_delay: Duration,
    batches: u64,
    #[cfg(feature = "inference-diagnostics")]
    batch_timings: ParallelBatchTimings,
}

pub(super) struct Batch {
    packet: Option<Packet>,
    moves: Vec<Move>,
    capacity: usize,
    max_depth: usize,
}

struct ScopedBatch<'tree, 'workspace> {
    workspace: &'workspace mut Batch,
    paths: Vec<Step<'tree>>,
    rows: Vec<Row<'tree>>,
}

impl Batch {
    pub(super) fn new(format: InputFormat, capacity: usize, max_depth: usize) -> Result<Self> {
        Ok(Self {
            packet: Some(Packet::new(format, capacity)?),
            moves: Vec::with_capacity(capacity * MAX_MOVES),
            capacity,
            max_depth,
        })
    }

    pub(super) fn allocated_bytes(&self) -> usize {
        let packet = self.packet.as_ref().expect("prepared batch");
        packet.batch().allocated_bytes()
            + packet.labels.capacity() * size_of::<usize>()
            + self.capacity * self.max_depth * size_of::<Step<'_>>()
            + self.capacity * size_of::<Row<'_>>()
            + self.moves.capacity() * size_of::<Move>()
    }
}

impl<'workspace> ScopedBatch<'_, 'workspace> {
    fn new(workspace: &'workspace mut Batch) -> Self {
        Self {
            paths: Vec::with_capacity(workspace.capacity * workspace.max_depth),
            rows: Vec::with_capacity(workspace.capacity),
            workspace,
        }
    }
}

enum Collected<'tree> {
    Row(Row<'tree>),
    Blocked,
    Interrupted,
    Full,
}

impl Worker {
    pub fn new(
        config: &Config,
        pos: &Position,
        history: &History,
        format: InputFormat,
        capacity: usize,
    ) -> Result<Self> {
        let mut mate = LeafMateSearch::with_refutations(
            config.leaf_dfpn_nodes_limit,
            config.leaf_mate_plies,
            1,
            None,
        )?;
        if let Some(mate) = &mut mate {
            mate.records.push(mate::Record::Unsearched);
        }
        Ok(Self {
            pos: pos.clone(),
            history: history.clone(),
            mate,
            batch: Batch::new(format, capacity, config.max_depth)?,
            prefetch: Vec::new(),
        })
    }

    #[cfg(test)]
    pub(super) fn refutations(&self) -> Option<&mate::RefutationCache> {
        self.mate.as_ref()?.refutations.as_ref()
    }

    pub fn prepare_search(
        &mut self,
        pos: &Position,
        history: &History,
        config: &Config,
        refutations: Option<&mate::RefutationCache>,
    ) -> Result<()> {
        if let Some(mate) = &mut self.mate {
            mate.refutations = refutations.cloned();
        }
        self.pos.clone_from(pos);
        self.history.clone_from(history);
        let depth = config.max_depth
            + if config.leaf_dfpn_nodes_limit != 0 {
                rshogi_core::mate::dfpn::GameMateSolver::MAX_LINE_PLY
            } else {
                usize::from(config.leaf_mate_plies)
            };
        self.pos.try_reserve_move_history(depth)?;
        self.history.reserve(depth)?;
        if config.prefetch_rows > 0 {
            self.prefetch.try_reserve(prefetch::INITIAL_CANDIDATES)?;
        }
        Ok(())
    }

    pub fn allocated_bytes(&self) -> usize {
        self.batch.allocated_bytes()
            + self.batch.max_depth * size_of::<Step<'_>>()
            + self.batch.capacity * self.batch.max_depth * size_of::<&SharedNode>()
    }

    fn begin<'tree>(&mut self) -> WorkerRun<'tree, '_> {
        let capacity = self.batch.capacity;
        let max_depth = self.batch.max_depth;
        WorkerRun {
            pos: &mut self.pos,
            history: &mut self.history,
            mate: &mut self.mate,
            batch: ScopedBatch::new(&mut self.batch),
            prefetch: &mut self.prefetch,
            prefetched_rows: 0,
            path: Vec::with_capacity(max_depth),
            blocked: Vec::with_capacity(capacity * max_depth),
            waits: LockWait::default(),
            collisions: 0,
            queue_delay: Duration::ZERO,
            completion_delay: Duration::ZERO,
            batches: 0,
            #[cfg(feature = "inference-diagnostics")]
            batch_timings: ParallelBatchTimings::default(),
        }
    }

    pub fn run(
        &mut self,
        run: &Run<'_, '_>,
        transport: Transport<'_, '_>,
        spare: Option<&mut Batch>,
    ) -> (Result<()>, ParallelStats) {
        self.begin().run(run, transport, spare.map(ScopedBatch::new))
    }
}

impl<'tree, 'workspace> WorkerRun<'tree, 'workspace> {
    fn run(
        mut self,
        run: &Run<'tree, '_>,
        transport: Transport<'_, '_>,
        mut spare: Option<ScopedBatch<'tree, 'workspace>>,
    ) -> (Result<()>, ParallelStats) {
        let result = if run.turn_start.is_some() {
            self.search::<true>(run, transport, spare.as_mut())
        } else {
            self.search::<false>(run, transport, spare.as_mut())
        };
        if result.is_err() {
            run.cancel();
        }
        self.finish::<false>(run, false);
        if let Some(mut spare) = spare {
            std::mem::swap(&mut self.batch, &mut spare);
            self.finish::<false>(run, false);
        }
        (
            result,
            ParallelStats {
                collisions: self.collisions,
                lock_waits: *self.waits.count.get_mut(),
                lock_wait: Duration::from_nanos(*self.waits.nanos.get_mut()),
                queue_delay: self.queue_delay,
                completion_delay: self.completion_delay,
                batches: self.batches,
                prefetched_rows: self.prefetched_rows,
                #[cfg(feature = "inference-diagnostics")]
                batch_timings: self.batch_timings,
                ..ParallelStats::default()
            },
        )
    }

    fn search<const TRACE: bool>(
        &mut self,
        run: &Run<'tree, '_>,
        transport: Transport<'_, '_>,
        mut spare: Option<&mut ScopedBatch<'tree, 'workspace>>,
    ) -> Result<()> {
        let c = run.config;
        let count_attempts = c.discard_pending_leaf_collisions;
        // 先読みの結果を受け取る場所が無ければ、葉の収集幅も減らさない。
        let prefetch_rows = if run.cache.is_enabled() {
            c.prefetch_rows
        } else {
            0
        };
        let mut current = 0;
        let mut first_leaf = run.turn_start;
        while !run.stop_collecting() {
            #[cfg(feature = "inference-diagnostics")]
            let collecting = Instant::now();
            // 収集中に別ワーカーが葉を反映した場合は、その通知を見落とさずに取り直す。
            let generation = run.leaf_progress.as_ref().map(super::LeafProgress::generation);
            let packet = self.batch.workspace.packet.as_ref().expect("idle worker");
            let capacity = packet.batch().inputs.capacity();
            let limit = match c.batch_tree_percent {
                0 => capacity,
                percent => (run.tree.live_node_count().saturating_mul(usize::from(percent)) / 100)
                    .clamp(1, capacity),
            }
            .min(capacity.saturating_sub(prefetch_rows).max(1));
            let mut attempts = 0;
            let mut immediate = 0;
            let mut immediate_claimed = false;
            let mut deferred_hits = 0;
            while attempts < limit && !run.stop_collecting() && run.reserve_visit() {
                if TRACE && let Some(trace) = first_leaf.take() {
                    trace.selecting();
                }
                let collected = self.collect(run);
                for step in self.path.iter().rev() {
                    self.pos.undo_move(step.edge.mv());
                }
                self.history.truncate(run.history_len);
                let collected = match collected {
                    Ok(collected) => collected,
                    Err(error) => {
                        release_steps(&self.path);
                        run.return_visit();
                        return Err(error);
                    }
                };
                match collected {
                    Collected::Row(row) => {
                        // 衝突は完了訪問枠を返し、経路の仮訪問はバッチの反映まで残す。
                        if !row.token {
                            run.return_visit();
                        }
                        let mut row = row;
                        let mut commit_now =
                            matches!(row.leaf, Leaf::Known(_) | Leaf::Terminal(..))
                                && (count_attempts || c.immediate_known_leaves);
                        let mut legal_count = 0;
                        if let Leaf::Neural {
                            row: input,
                            count,
                            cached: true,
                        } = row.leaf
                        {
                            commit_now = count_attempts || c.immediate_cache_hits;
                            legal_count = count;
                            if !commit_now {
                                deferred_hits += 1;
                                let packet =
                                    self.batch.workspace.packet.as_mut().expect("collected batch");
                                let to = capacity - deferred_hits;
                                let batch = packet.batch.as_mut().expect("worker inference buffer");
                                batch.values[to] = batch.values[input];
                                let labels =
                                    &packet.labels[input * MAX_MOVES..input * MAX_MOVES + count];
                                for &label in labels {
                                    batch.logits[to * MAX_MOVE_LABEL_NUM + label] =
                                        batch.logits[input * MAX_MOVE_LABEL_NUM + label];
                                }
                                packet.labels.copy_within(
                                    input * MAX_MOVES..input * MAX_MOVES + count,
                                    to * MAX_MOVES,
                                );
                                row.leaf = Leaf::Neural {
                                    row: to,
                                    count,
                                    cached: true,
                                };
                            }
                        }
                        if commit_now {
                            let moves_start = self.batch.workspace.moves.len() - legal_count;
                            self.commit::<TRACE>(
                                run,
                                row,
                                &self.path,
                                &self.batch.workspace.moves[moves_start..],
                            );
                            self.batch.workspace.moves.truncate(moves_start);
                            immediate += 1;
                            immediate_claimed |= row.claimed;
                            attempts += usize::from(count_attempts);
                            if immediate == limit || ptr::eq(row.node, run.root) && row.claimed {
                                break;
                            }
                            continue;
                        }
                        self.batch.paths.extend_from_slice(&self.path);
                        self.batch.rows.push(row);
                        attempts += 1;
                        if ptr::eq(row.node, run.root) && row.claimed {
                            break;
                        }
                    }
                    Collected::Blocked | Collected::Interrupted | Collected::Full => {
                        release_steps(&self.path);
                        run.return_visit();
                        if matches!(collected, Collected::Full) {
                            run.memory_limit.store(true, Relaxed);
                        }
                        break;
                    }
                }
            }
            if immediate_claimed && let Some(progress) = &run.leaf_progress {
                progress.notify();
            }
            let collected = !self.batch.rows.is_empty();
            let collisions_only = collected
                && immediate == 0
                && self.batch.rows.iter().all(|row| matches!(row.leaf, Leaf::Collision));
            let pending = spare.as_ref().is_some_and(|batch| batch.workspace.packet.is_none());
            if !run.expired() && !run.memory_limit.load(Relaxed) && collected {
                if self
                    .batch
                    .workspace
                    .packet
                    .as_ref()
                    .expect("collected batch")
                    .batch()
                    .inputs
                    .is_empty()
                {
                    self.finish::<TRACE>(run, true);
                } else {
                    if prefetch_rows > 0 {
                        self.prefetch(run, capacity - deferred_hits)?;
                    }
                    let packet = self.batch.workspace.packet.take().expect("collected batch");
                    let queued = Instant::now();
                    #[cfg(feature = "inference-diagnostics")]
                    let packet = {
                        let mut packet = packet;
                        packet.timing = super::BatchTiming {
                            collect: queued - collecting,
                            queued: Some(queued),
                            ..super::BatchTiming::default()
                        };
                        packet
                    };
                    match transport {
                        Transport::Direct(slots) => {
                            self.evaluate::<TRACE>(run, slots, packet, queued)?
                        }
                        Transport::Coordinated {
                            id,
                            request,
                            responses,
                        } => {
                            request
                                .send(Request {
                                    id: responses.len() * id + current,
                                    packet,
                                    queued,
                                })
                                .map_err(|_| {
                                    anyhow::anyhow!("inference coordinator disconnected")
                                })?;
                            run.coordinator.unpark();
                        }
                    }
                }
            }
            if pending && let Transport::Coordinated { responses, .. } = transport {
                let spare = spare.as_deref_mut().expect("pending spare batch");
                std::mem::swap(&mut self.batch, spare);
                let received = self.receive::<TRACE>(run, &responses[1 - current])?;
                std::mem::swap(&mut self.batch, spare);
                if !received {
                    break;
                }
            }
            if self.batch.workspace.packet.is_none() {
                let spare = spare.as_deref_mut().expect("double batch workspace");
                std::mem::swap(&mut self.batch, spare);
                current = 1 - current;
            } else if collisions_only
                && !pending
                && let Some((progress, generation)) = run.leaf_progress.as_ref().zip(generation)
            {
                progress.wait(generation, run);
            } else if !collected && !pending && immediate == 0 {
                thread::park_timeout(super::WORKER_RETRY);
            }
        }
        let Transport::Coordinated { responses, .. } = transport else {
            return Ok(());
        };
        if self.batch.workspace.packet.is_none() && !self.batch.rows.is_empty() {
            self.receive::<TRACE>(run, &responses[current])?;
        }
        if let Some(spare) = spare
            && spare.workspace.packet.is_none()
            && !spare.rows.is_empty()
        {
            std::mem::swap(&mut self.batch, spare);
            self.receive::<TRACE>(run, &responses[1 - current])?;
            std::mem::swap(&mut self.batch, spare);
        }
        Ok(())
    }

    fn evaluate<const TRACE: bool>(
        &mut self,
        run: &Run<'tree, '_>,
        slots: &DirectSlots<'_>,
        mut packet: Packet,
        queued: Instant,
    ) -> Result<()> {
        let mut lease = slots.acquire();
        if run.expired() || run.memory_limit.load(Relaxed) {
            drop(lease);
            self.apply::<TRACE>(run, packet, false);
            return Ok(());
        }
        let batch = packet.batch.take().expect("collected inference batch");
        run.cache.record(batch.inputs.view());
        run.cache.record_prefetch(packet.prefetched);
        self.queue_delay += queued.elapsed();
        self.batches += 1;
        let slot = lease.slot.as_mut().expect("borrowed inference slot");
        let result = if TRACE && let Some(trace) = run.turn_start {
            let submitted = Instant::now();
            let result = slot.evaluate(batch);
            trace.inference().record_slot(submitted, result.as_ref().ok());
            result
        } else {
            slot.evaluate(batch)
        };
        drop(lease);
        let ((batch, result), timing) = result?;
        if let Some(ready) = timing.ready {
            self.completion_delay += ready.elapsed();
        }
        result?;
        #[cfg(feature = "inference-diagnostics")]
        {
            packet.timing.started = timing.received;
            packet.timing.ready = timing.ready;
        }
        packet.complete(run.cache, batch)?;
        self.apply::<TRACE>(run, packet, true);
        Ok(())
    }

    fn receive<const TRACE: bool>(
        &mut self,
        run: &Run<'tree, '_>,
        response: &Receiver<Reply>,
    ) -> Result<bool> {
        let (packet, received) =
            response.recv().context("inference coordinator disconnected")??;
        self.apply::<TRACE>(run, packet, received);
        Ok(received)
    }

    fn apply<const TRACE: bool>(&mut self, run: &Run<'tree, '_>, packet: Packet, received: bool) {
        #[cfg(feature = "inference-diagnostics")]
        let measurement = received
            .then(|| {
                let timing = &packet.timing;
                Some((
                    packet.batch().inputs.len() as u64,
                    timing.collect,
                    timing.queued?,
                    timing.started?,
                    timing.ready?,
                ))
            })
            .flatten();
        self.batch.workspace.packet = Some(packet);
        self.finish::<TRACE>(run, received);
        #[cfg(feature = "inference-diagnostics")]
        if let Some((rows, collect, queued, started, ready)) = measurement {
            self.batch_timings += ParallelBatchTimings {
                batches: 1,
                rows,
                collect,
                queue: started - queued,
                inference: ready - started,
                apply: ready.elapsed(),
            };
        }
    }

    fn collect(&mut self, run: &Run<'tree, '_>) -> Result<Collected<'tree>> {
        self.path.clear();
        self.blocked.clear();
        let mut node = run.root;
        let mut clock_poll = 0;
        loop {
            if run.cancelled.load(Relaxed)
                || run.stop.load(Relaxed)
                || (clock_poll == 0 && (run.expired() || run.memory_limit.load(Relaxed)))
            {
                return Ok(Collected::Interrupted);
            }
            clock_poll = (clock_poll + 1) % 16;
            let mut metadata = node.lock(&self.waits);
            let state = node.state();
            let mut row = Row {
                node,
                leaf: Leaf::Known(0.5),
                path: self.batch.paths.len(),
                claimed: false,
                token: true,
            };
            if let Some(outcome) = state.outcome {
                if ptr::eq(node, run.root) {
                    return Ok(Collected::Blocked);
                }
                row.leaf =
                    Leaf::Known(outcome_value(run.config, run.side, outcome, self.path.len()));
                reserve_leaf(run, node);
                return Ok(Collected::Row(row));
            }
            match state.stage {
                Stage::Fresh => {
                    node.publish(pending_state(state));
                    let previous_mate = metadata.mate;
                    drop(metadata);
                    let prepared = self.prepare_leaf(run, row, previous_mate);
                    if !matches!(&prepared, Ok(Collected::Row(_))) {
                        node.restore_stage(&self.waits, state.stage);
                    }
                    return prepared;
                }
                Stage::Pending => {
                    self.collisions += 1;
                    if run.config.discard_pending_leaf_collisions && !ptr::eq(node, run.root) {
                        row.leaf = Leaf::Collision;
                        row.token = false;
                        return Ok(Collected::Row(row));
                    }
                }
                Stage::Expanded if self.path.len() == run.config.max_depth => {
                    row.leaf = Leaf::Known(metadata.static_value);
                    reserve_leaf(run, node);
                    return Ok(Collected::Row(row));
                }
                Stage::Expanded => {
                    let edges = node.edges();
                    let selected = select(run, node, &metadata, edges, &self.blocked)
                        .or_else(|| run.config.discard_pending_leaf_collisions.then_some(0));
                    if let Some(index) = selected {
                        let edge = &edges[index];
                        let child = match node.child(index) {
                            Some(child) => child,
                            None => {
                                let Some(child) = run.tree.add_node(node, index, &mut metadata)
                                else {
                                    return Ok(Collected::Full);
                                };
                                if run.tree.at_limit() {
                                    return Ok(Collected::Full);
                                }
                                child
                            }
                        };
                        if run.config.fpu_mode == FpuMode::Cumulative {
                            metadata.selected_prior += edge.prior();
                        }
                        node.stats.pending.fetch_add(1, Relaxed);
                        edge.pending.fetch_add(1, Relaxed);
                        drop(metadata);
                        let mv = edge.mv();
                        self.pos.do_move(mv, self.pos.gives_check(mv));
                        self.history.push(self.pos);
                        self.path.push(Step { parent: node, edge });
                        node = child;
                        continue;
                    }
                }
            }
            drop(metadata);
            if self.path.is_empty() || self.blocked.len() == self.blocked.capacity() {
                return Ok(Collected::Blocked);
            }
            self.blocked.push(node);
            let step = self.path.pop().expect("non-root path");
            release_steps(std::slice::from_ref(&step));
            self.pos.undo_move(step.edge.mv());
            self.history.truncate(self.history.len() - 1);
            node = step.parent;
        }
    }

    fn prepare_leaf(
        &mut self,
        run: &Run<'tree, '_>,
        mut row: Row<'tree>,
        previous_mate: mate::Record,
    ) -> Result<Collected<'tree>> {
        let mut legal = MoveList::new();
        if run.config.generate_all_legal_moves {
            generate_legal_all(self.pos, &mut legal);
        } else {
            generate_legal(self.pos, &mut legal);
        }
        let depth = self.path.len();
        let interrupted = || run.expired() || run.memory_limit.load(Relaxed);
        let Ok(mut terminal) = terminal_outcome(
            run.rules,
            self.pos,
            self.history,
            depth,
            legal.is_empty(),
            &interrupted,
        ) else {
            return Ok(Collected::Interrupted);
        };
        if terminal.outcome.is_none()
            && depth != 0
            && let Some(mate) = self.mate.as_mut()
        {
            mate.records[0] = previous_mate;
            let control = leaf_probe_control(run, &interrupted);
            let result = mate.probe(0, self.pos, self.history, run.config, depth, control);
            // 探索中に別スレッドが詰みを書いていれば、それを採る。
            let proven = row.node.store_leaf_mate(&self.waits, mate.records[0]);
            if !proven && result.is_err() {
                return Ok(Collected::Interrupted);
            }
            if proven || matches!(result, Ok(Some(_))) {
                terminal.outcome = Some(Outcome::Win);
                terminal.leaf_value_only = false;
            }
        }
        row.claimed = true;
        row.token = depth != 0 || !run.config.outgoing_visit_stats;
        row.leaf = if terminal.outcome.is_some() {
            Leaf::Terminal(terminal)
        } else {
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
            // 照合キーだけで命中を調べ、外れた行だけ残りの入力を作る。
            batch.inputs.push_key(self.pos)?;
            let encoded = batch.inputs.view().row(input).expect("collected input");
            let logits = &mut batch.logits[input * MAX_MOVE_LABEL_NUM..][..MAX_MOVE_LABEL_NUM];
            let cached = if let Some(value) = run.cache.lookup(encoded, &labels[..count], logits)? {
                ensure!(value.is_finite() && (0.0..=1.0).contains(&value), "invalid cached value");
                ensure!(
                    labels[..count].iter().all(|&label| logits[label].is_finite()),
                    "non-finite cached policy logit"
                );
                batch.values[input] = value;
                batch.inputs.truncate(input);
                true
            } else {
                batch.inputs.complete(input, self.pos)?;
                false
            };
            if !cached && let Some(pending) = &run.pending_leaves {
                pending.add();
            }
            self.batch.workspace.moves.extend_from_slice(legal.as_slice());
            Leaf::Neural {
                row: input,
                count,
                cached,
            }
        };
        reserve_leaf(run, row.node);
        Ok(Collected::Row(row))
    }

    fn finish<const TRACE: bool>(&mut self, run: &Run<'tree, '_>, commit: bool) {
        let mut moves = self.batch.workspace.moves.as_slice();
        let mut claimed = false;
        for (i, &row) in self.batch.rows.iter().enumerate() {
            claimed |= row.claimed;
            let end = self.batch.rows.get(i + 1).map_or(self.batch.paths.len(), |next| next.path);
            let path = &self.batch.paths[row.path..end];
            let legal = match row.leaf {
                Leaf::Neural { count, .. } => {
                    let (legal, rest) = moves.split_at(count);
                    moves = rest;
                    legal
                }
                _ => &[],
            };
            if commit {
                self.commit::<TRACE>(run, row, path, legal);
            } else {
                self.cancel_row(run, row, path);
            }
            if let Some(pending) = &run.pending_leaves
                && matches!(row.leaf, Leaf::Neural { cached: false, .. })
            {
                pending.remove();
            }
        }
        if claimed && let Some(progress) = &run.leaf_progress {
            progress.notify();
        }
        self.batch.rows.clear();
        self.batch.paths.clear();
        self.batch.workspace.moves.clear();
        if let Some(packet) = &mut self.batch.workspace.packet {
            packet.batch_mut().inputs.clear();
            packet.prefetched = 0;
        }
    }

    fn cancel_row(&self, run: &Run<'tree, '_>, row: Row<'tree>, path: &[Step<'tree>]) {
        if row.claimed {
            let _guard = row.node.lock(&self.waits);
            let mut state = row.node.state();
            state.stage = Stage::Fresh;
            row.node.publish(state);
        }
        if row.token {
            run.return_visit();
        }
        release_row(run, row, path);
    }

    fn commit<const TRACE: bool>(
        &self,
        run: &Run<'tree, '_>,
        row: Row<'tree>,
        path: &[Step<'tree>],
        moves: &[Move],
    ) {
        let node = row.node;
        let mut value = match row.leaf {
            Leaf::Collision => {
                release_steps(path);
                return;
            }
            Leaf::Known(value) => value,
            Leaf::Terminal(terminal) => {
                let mut metadata = node.lock(&self.waits);
                let mut state = node.state();
                if terminal.scope == TerminalScope::GameRepetition && node.mark_game_repetition() {
                    for step in path {
                        step.parent.mark_game_repetition();
                    }
                }
                metadata.scope = terminal.scope;
                if !terminal.leaf_value_only {
                    state.outcome = terminal.outcome;
                    metadata.declaration_move = terminal.declaration_move;
                }
                if let mate::Record::Mate { distance, .. } = metadata.mate {
                    state.proof.distance = distance;
                }
                state.stage = Stage::Fresh;
                publish_result(node, state, path.last());
                outcome_value(
                    run.config,
                    run.side,
                    terminal.outcome.expect("terminal outcome"),
                    path.len(),
                )
            }
            Leaf::Neural {
                row: index, count, ..
            } => {
                debug_assert_eq!(moves.len(), count);
                let packet = self.batch.workspace.packet.as_ref().expect("evaluated batch");
                let mut priors = [0.0; MAX_MOVES];
                let priors = &mut priors[..count];
                let logits =
                    &packet.batch().logits[index * MAX_MOVE_LABEL_NUM..][..MAX_MOVE_LABEL_NUM];
                for (prior, &label) in priors.iter_mut().zip(&packet.labels[index * MAX_MOVES..]) {
                    *prior = logits[label];
                }
                legal_softmax(priors, run.config.temperature);
                if run.memory_limit.load(Relaxed)
                    || !run.tree.expand(node, moves, priors, run.config.fpu_mode)
                {
                    run.memory_limit.store(true, Relaxed);
                    self.cancel_row(run, row, path);
                    return;
                }
                if run.tree.at_limit() {
                    run.memory_limit.store(true, Relaxed);
                }
                let mut metadata = node.lock(&self.waits);
                let mut state = node.state();
                metadata.count = count;
                metadata.static_value = packet.batch().values[index];
                state.stage = Stage::Expanded;
                node.publish(state);
                run.evaluations.fetch_add(1, Relaxed);
                packet.batch().values[index]
            }
        };
        let variance = run.config.tracks_value_squares();
        if !run.config.outgoing_visit_stats {
            node.record(value, variance);
        }
        let mut child = row.node;
        for (index, step) in path.iter().enumerate().rev() {
            value = 1.0 - value;
            let edge = step.edge;
            let parent = step.parent;
            edge.record(value);
            parent.record(value, variance);
            let state = child.state();
            if state.outcome.is_some() || state.proof.lower != -1 || state.proof.upper != 1 {
                propagate(run, parent, &self.waits, path[..index].last());
            }
            child = step.parent;
        }
        if TRACE && let Some(trace) = run.turn_start {
            trace.applied();
        }
        release_row(run, row, path);
        if row.token {
            run.completed.fetch_add(1, Relaxed);
        }
    }
}

fn leaf_probe_control<'a>(
    run: &'a Run<'_, '_>,
    interrupt: &'a dyn Fn() -> bool,
) -> mate::ProbeControl<'a> {
    mate::ProbeControl {
        interrupt: Some(interrupt),
        stop: run.stop,
        cancel: Some(&run.cancelled),
        clock: Some((run.start, &run.probe_budget)),
    }
}

fn pending_state(mut state: State) -> State {
    state.stage = Stage::Pending;
    state
}

fn reserve_leaf(run: &Run<'_, '_>, node: &SharedNode) {
    if ptr::eq(node, run.root) || !run.config.outgoing_visit_stats {
        node.stats.pending.fetch_add(1, Relaxed);
    }
}

fn release_row(run: &Run<'_, '_>, row: Row<'_>, path: &[Step<'_>]) {
    if !matches!(row.leaf, Leaf::Collision)
        && (ptr::eq(row.node, run.root) || !run.config.outgoing_visit_stats)
    {
        row.node.stats.pending.fetch_sub(1, Relaxed);
    }
    release_steps(path);
}

fn release_steps(path: &[Step<'_>]) {
    for step in path.iter().rev() {
        step.edge.pending.fetch_sub(1, Relaxed);
        step.parent.stats.pending.fetch_sub(1, Relaxed);
    }
}

/// 1 つの節点の辺に付ける選択の点数。選択と先読みが同じ式を使う。
struct EdgeScores {
    scale: f32,
    fpu: f32,
    virtual_loss: bool,
    power: f32,
    tempered: TemperedPriors,
}

/// 辺 1 本の点数と、その内訳。
#[derive(Clone, Copy)]
struct EdgeScore {
    score: f32,
    /// 上限 1 に丸めた価値の項。
    q: f32,
    /// 根の温度を反映した事前確率。
    prior: f32,
    /// 完了訪問と評価待ちの合計。
    started: u64,
}

impl EdgeScores {
    #[inline]
    fn new(
        run: &Run<'_, '_>,
        node: &SharedNode,
        metadata: &Metadata,
        edges: &[SharedEdge],
    ) -> Self {
        let config = run.config;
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
        let touched_end = usize::from(metadata.touched_end);
        let mass = match config.fpu_mode {
            FpuMode::Fixed => 0.0,
            FpuMode::Cumulative => metadata.selected_prior,
            FpuMode::Visited => edges[..touched_end]
                .iter()
                .filter(|edge| edge.visits() > 0)
                .map(SharedEdge::prior)
                .sum(),
        };
        let fpu =
            config.fpu_value(non_root, visits, parent_visits, sum, metadata.static_value, mass);
        let power = config.root_policy_power(non_root == 0, || {
            if visits > 0 {
                (sum / visits as f64) as f32
            } else {
                metadata.static_value
            }
        });
        let tempered = TemperedPriors::new(
            !config.staged_expansion,
            power,
            edges.iter().map(SharedEdge::prior),
        );
        Self {
            scale,
            fpu,
            virtual_loss: config.uses_virtual_loss(),
            power,
            tempered,
        }
    }

    /// 選択済みの範囲の辺。完了訪問と評価待ちを数える。
    fn touched(&self, edge: &SharedEdge) -> EdgeScore {
        let pending = edge.pending.load(Relaxed);
        let visits = edge.visits();
        let q = if visits == 0 {
            if self.virtual_loss && pending != 0 {
                0.0
            } else {
                self.fpu
            }
        } else {
            let visits = visits as f64;
            let sum = edge.sum().min(visits);
            let count = visits
                + if self.virtual_loss {
                    f64::from(pending)
                } else {
                    0.0
                };
            (sum / count) as f32
        };
        self.score(q, edge.prior(), visits, pending)
    }

    /// まだ選択されていない辺。訪問も評価待ちも無い。
    fn untouched(&self, edge: &SharedEdge) -> EdgeScore {
        self.score(self.fpu, edge.prior(), 0, 0)
    }

    fn score(&self, q: f32, prior: f32, visits: u64, pending: u32) -> EdgeScore {
        let q = q.min(1.0);
        let prior = self.tempered.prior(prior);
        EdgeScore {
            score: puct_score(q, self.scale, prior, visits, pending),
            q,
            prior,
            started: visits + u64::from(pending),
        }
    }
}

fn select(
    run: &Run<'_, '_>,
    node: &SharedNode,
    metadata: &Metadata,
    edges: &[SharedEdge],
    blocked: &[&SharedNode],
) -> Option<usize> {
    let config = run.config;
    debug_assert!(
        config.fpu_mode == FpuMode::Visited
            || edges.windows(2).all(|pair| pair[0].prior().total_cmp(&pair[1].prior()).is_ge()),
        "PUCT requires descending priors"
    );
    let scores = EdgeScores::new(run, node, metadata, edges);
    let touched_end = usize::from(metadata.touched_end);
    let mut best = None;
    let mut maximum = f32::NEG_INFINITY;
    let scan = if config.staged_expansion {
        edges.len().min(touched_end)
    } else if config.fpu_mode == FpuMode::Visited || !scores.scale.is_finite() {
        edges.len()
    } else {
        puct_scan_len(edges.len(), metadata.touched_end)
    };
    let mut seats = config.staged_expansion.then(|| {
        let next = edges.get(scan).map_or(0.0, SharedEdge::prior);
        StagedSeats::new(next, scores.power)
    });
    let futile = (config.futile_visits_threshold_milli > 0 && ptr::eq(node, run.root)).then(|| {
        // 処理中の訪問も完了すれば数に入るので、予約済みでも完了前なら残りに含める。
        let unfinished = run.visits.saturating_sub(run.completed.load(Relaxed));
        let left = run.futile_time_visits.load(Relaxed).min(unfinished);
        let max_visits = edges.iter().map(SharedEdge::visits).max().unwrap_or(0);
        (left, max_visits, config.futile_visits_threshold_milli)
    });
    let is_futile = |visits| {
        futile.is_some_and(|(left, max_visits, threshold)| {
            futile_visits(visits, max_visits, left, threshold)
        })
    };
    let mut pruned = None;
    let mut pruned_max = f32::NEG_INFINITY;
    let mut selections = 0;
    let mut waiting = false;
    let (touched, untouched) = edges[..scan].split_at(scan.min(touched_end));
    let children = if config.discard_pending_leaf_collisions {
        &[]
    } else {
        node.child_slots()
    };
    for (index, edge) in touched.iter().enumerate() {
        if let Some(seats) = &mut seats {
            seats.add(edge.prior());
            selections += edge.visits() + u64::from(edge.pending.load(Relaxed));
        }
        let outcome = if config.discard_pending_leaf_collisions {
            edge.outcome()
        } else if let Some(child) = children.get(index).and_then(|slot| slot.get()) {
            let state = child.state();
            if state.stage == Stage::Pending
                || blocked.iter().any(|&blocked| ptr::eq(child, blocked))
            {
                waiting = true;
                continue;
            }
            state.outcome
        } else {
            None
        };
        match outcome {
            Some(Outcome::Loss) => return Some(index),
            Some(Outcome::Win) => continue,
            _ => (),
        }
        let score = scores.touched(edge).score;
        if is_futile(edge.visits()) {
            if score > pruned_max {
                pruned_max = score;
                pruned = Some(index);
            }
            continue;
        }
        if score > maximum {
            maximum = score;
            best = Some(index);
        }
    }
    for (index, edge) in untouched.iter().enumerate() {
        let score = scores.untouched(edge).score;
        if is_futile(edge.visits()) {
            if score > pruned_max {
                pruned_max = score;
                pruned = Some(touched.len() + index);
            }
            continue;
        }
        if score > maximum {
            maximum = score;
            best = Some(touched.len() + index);
        }
    }
    if let Some(seats) = &seats
        && scan < edges.len()
        && ((seats.due(selections) && !is_futile(0))
            || (best.is_none() && pruned.is_none() && !waiting))
    {
        best = Some(scan);
    }
    best.or(pruned)
}

fn publish_result(node: &SharedNode, state: State, incoming: Option<&Step<'_>>) {
    node.publish(state);
    // 呼び出し元は子の節点ロックを保持し、同じ辺への勝敗の公開順をそろえる。
    if let Some(step) = incoming {
        step.edge.set_outcome(state.outcome);
    }
}

fn propagate(run: &Run<'_, '_>, node: &SharedNode, waits: &LockWait, incoming: Option<&Step<'_>>) {
    node.settle(run.config, run.track_proofs, waits, incoming.map(|step| step.edge));
}

#[cfg(test)]
mod tests {
    use std::sync::Barrier;
    use std::sync::atomic::AtomicU64;
    use std::sync::mpsc::sync_channel;
    use std::thread;

    use super::*;
    use crate::parallel::Tree;
    use crate::parallel::tests::{Dummy, config, startpos};
    use rshogi_dl::inference::InferenceSlots;

    fn test_run<'a, 'cache>(
        tree: &'a Tree,
        search: &'a Search,
        cache: &'a rshogi_dl::cache::ParallelCache<'cache>,
        stop: &'a AtomicBool,
    ) -> Run<'a, 'cache> {
        Run {
            tree,
            root: tree.root().expect("test root"),
            coordinator: thread::current(),
            cache,
            config: &search.config,
            rules: search.config.terminal_rules(),
            side: search.root_side,
            track_proofs: true,
            start: Instant::now(),
            history_len: 1,
            stop,
            deadline: None,
            probe_budget: Limits {
                visits: 2,
                time: None,
            }
            .into(),
            turn_start: None,
            visits: 2,
            remaining: AtomicU64::new(2),
            futile_time_visits: AtomicU64::new(u64::MAX),
            completed: AtomicU64::new(0),
            evaluations: AtomicU64::new(0),
            cancelled: AtomicBool::new(false),
            memory_limit: AtomicBool::new(false),
            leaf_progress: None,
            pending_leaves: None,
        }
    }

    #[test]
    fn futile_root_moves_are_skipped_and_fall_back_when_nothing_else_is_selectable() -> Result<()> {
        let mut evaluator = InferenceSlots::new(2, || Ok(Dummy::default()))?;
        let inference = evaluator.parallel_inference().unwrap();
        let stop = AtomicBool::new(false);
        let waits = LockWait::default();
        // 500‰ なら 50 訪問が要る。次点は 10 訪問なので、残り 40 訪問から選べる。
        for (threshold, unfinished, time_left, win_leader, expected) in [
            (0, 0, u64::MAX, false, 1),
            (500, 39, u64::MAX, false, 0),
            (500, 40, u64::MAX, false, 1),
            (500, 100, 39, false, 0),
            (500, 39, u64::MAX, true, 1),
        ] {
            let mut search = Search::new(Config {
                futile_visits_threshold_milli: threshold,
                tree_memory_mb: 1,
                ..config()
            })?;
            search.push_node();
            for (visits, mean) in [(100, 0.5), (10, 0.9)] {
                let child = search.nodes.len();
                search.push_node();
                search.edges.push(Edge {
                    mv: Move::NONE,
                    prior: 0.0,
                    child: Some(child),
                    visits,
                    value_sum: visits as f64 * mean,
                });
            }
            if win_leader {
                search.nodes[1].outcome = Some(Outcome::Win);
            }
            search.nodes[0].visits = 110;
            search.nodes[0].expanded = true;
            search.nodes[0].edge_count = 2;
            search.nodes[0].touched_end = 2;
            let tree = Tree::from_search(&search)?;
            let mut run = test_run(&tree, &search, &inference.cache, &stop);
            run.visits = unfinished + 5;
            run.completed.store(5, Relaxed);
            run.remaining.store(0, Relaxed);
            run.futile_time_visits.store(time_left, Relaxed);
            let root = run.root;
            let metadata = *root.lock(&waits);
            assert_eq!(
                select(&run, root, &metadata, root.edges(), &[]),
                Some(expected),
                "{threshold} {unfinished} {time_left} {win_leader}"
            );
        }
        Ok(())
    }

    #[test]
    fn bounded_selection_matches_full_scan_with_proofs_and_reservations() -> Result<()> {
        let mut evaluator = InferenceSlots::new(2, || Ok(Dummy::default()))?;
        let inference = evaluator.parallel_inference().unwrap();
        let stop = AtomicBool::new(false);
        let waits = LockWait::default();
        let mut rng = ChaCha8Rng::seed_from_u64(15449);
        for discard in [false, true] {
            for mode in [FpuMode::Fixed, FpuMode::Cumulative, FpuMode::Visited] {
                let mut search = Search::new(Config {
                    discard_pending_leaf_collisions: discard,
                    fpu_mode: mode,
                    tree_memory_mb: 1,
                    ..config()
                })?;
                for _ in 0..300 {
                    search.edges.clear();
                    if let Some(priors) = &mut search.selected_prior {
                        priors.clear();
                    }
                    search.nodes.clear();
                    if let Some(proofs) = &mut search.proofs {
                        proofs.clear();
                    }
                    search.push_node();
                    let count = rng.random_range(1..=100);
                    let touched = rng.random_range(0..=count);
                    let mut priors: Vec<_> = (0..count).map(|_| rng.random_range(0..32)).collect();
                    priors.sort_unstable_by(|a, b| b.cmp(a));
                    let mut blocked = Vec::new();
                    for (i, prior) in priors.into_iter().enumerate() {
                        let mut visits = 0;
                        let child = (i < touched).then(|| {
                            let child = search.nodes.len();
                            search.push_node();
                            let node = &mut search.nodes[child];
                            node.outcome = match rng.random_range(0..16) {
                                0 => Some(Outcome::Win),
                                1 => Some(Outcome::Loss),
                                2 => Some(Outcome::Draw),
                                _ => None,
                            };
                            visits = rng.random_range(0..32) * rng.random_range(0..2);
                            if rng.random_ratio(1, 8) {
                                blocked.push(i);
                            }
                            child
                        });
                        let value_sum = visits as f64 * rng.random_range(0.0..=1.0);
                        search.edges.push(Edge {
                            mv: Move::NONE,
                            prior: prior as f32 / 32.0,
                            child,
                            visits,
                            value_sum,
                        });
                        search.nodes[0].visits += visits;
                        search.nodes[0].value_sum += value_sum;
                    }
                    search.nodes[0].expanded = true;
                    search.nodes[0].edge_count = count;
                    search.nodes[0].touched_end = touched as u16;
                    let tree = Tree::from_search(&search)?;
                    let run = test_run(&tree, &search, &inference.cache, &stop);
                    let root = run.root;
                    let metadata = Metadata {
                        selected_prior: rng.random_range(0.0..=1.0),
                        ..*root.lock(&waits)
                    };
                    let edges = root.edges();
                    let blocked: Vec<_> =
                        blocked.into_iter().map(|i| root.child(i).unwrap()).collect();
                    let mut total_pending = 0;
                    for (i, edge) in edges[..touched].iter().enumerate() {
                        let pending = rng.random_range(0..4);
                        edge.pending.store(pending, Relaxed);
                        total_pending += pending;
                        if pending > 0 && edge.visits() == 0 && edge.outcome().is_none() {
                            let child = root.child(i).unwrap();
                            child.publish(pending_state(child.state()));
                        }
                    }
                    root.stats.pending.store(total_pending, Relaxed);
                    let full = Metadata {
                        touched_end: count as u16,
                        ..metadata
                    };
                    assert_eq!(
                        select(&run, root, &metadata, edges, &blocked),
                        select(&run, root, &full, edges, &blocked),
                        "discard={discard} mode={mode:?} {touched}/{count}"
                    );
                }
            }
        }
        Ok(())
    }

    #[test]
    fn staged_selection_matches_the_serial_search_with_reservations() -> Result<()> {
        let mut evaluator = InferenceSlots::new(2, || Ok(Dummy::default()))?;
        let inference = evaluator.parallel_inference().unwrap();
        let stop = AtomicBool::new(false);
        let waits = LockWait::default();
        let mut rng = ChaCha8Rng::seed_from_u64(7331);
        let variants = [
            (true, true, 1.0),
            (true, true, 3.0),
            (true, false, 1.0),
            (true, false, 3.0),
            (false, false, 3.0),
            (false, true, 0.5),
        ];
        for (staged_expansion, discard, temperature) in variants {
            let mut search = Search::new(Config {
                staged_expansion,
                discard_pending_leaf_collisions: discard,
                root_expansion_temperature: temperature,
                ..config()
            })?;
            let mut forced = 0;
            for _ in 0..300 {
                search.edges.clear();
                search.nodes.clear();
                if let Some(proofs) = &mut search.proofs {
                    proofs.clear();
                }
                search.push_node();
                let count = rng.random_range(1..=40);
                let touched = rng.random_range(0..=count);
                let mut priors: Vec<_> = (0..count).map(|_| rng.random_range(0..64)).collect();
                priors.sort_unstable_by(|a, b| b.cmp(a));
                let mut pending = vec![0; count];
                for (i, prior) in priors.into_iter().enumerate() {
                    let mut visits = 0;
                    let child = (i < touched).then(|| {
                        let child = search.nodes.len();
                        search.push_node();
                        search.nodes[child].outcome = match rng.random_range(0..8) {
                            0 => Some(Outcome::Win),
                            1 => Some(Outcome::Loss),
                            _ => None,
                        };
                        visits = rng.random_range(0..6);
                        pending[i] = rng.random_range(0..2);
                        child
                    });
                    let value_sum = visits as f64 * rng.random_range(0.0..=1.0);
                    search.edges.push(Edge {
                        mv: Move::NONE,
                        prior: prior as f32 / 64.0,
                        child,
                        visits,
                        value_sum,
                    });
                    search.nodes[0].visits += visits;
                    search.nodes[0].value_sum += value_sum;
                }
                search.nodes[0].expanded = true;
                search.nodes[0].edge_count = count;
                search.nodes[0].touched_end = touched as u16;
                let reservations = EdgePending(&pending);
                let pending_children: Vec<_> = (0..touched)
                    .filter(|&i| pending[i] > 0 && search.nodes[i + 1].outcome.is_none())
                    .collect();
                let serial = search.select_edge(0, &reservations);
                let tree = Tree::from_search(&search)?;
                let run = test_run(&tree, &search, &inference.cache, &stop);
                let root = run.root;
                let metadata = *root.lock(&waits);
                let edges = root.edges();
                for (edge, &pending) in edges.iter().zip(&pending) {
                    edge.pending.store(pending, Relaxed);
                }
                for &i in &pending_children {
                    let child = root.child(i).unwrap();
                    child.publish(pending_state(child.state()));
                }
                root.stats.pending.store(pending.iter().sum(), Relaxed);
                let shared = select(&run, root, &metadata, edges, &[]);
                assert_eq!(
                    serial, shared,
                    "staged={staged_expansion} discard={discard} T={temperature} {touched}/{count}"
                );
                forced += usize::from(shared == Some(touched) && touched < count);
            }
            assert!(forced > 0);
        }
        Ok(())
    }

    struct EdgePending<'a>(&'a [u32]);

    /// 根の子は `push_node` の順に節点 1.. に並ぶ。
    impl crate::Reservations for EdgePending<'_> {
        fn node(&self, node: usize) -> u32 {
            match node {
                0 => self.0.iter().sum(),
                child => self.0[child - 1],
            }
        }

        fn edge(&self, index: usize) -> u32 {
            self.0[index]
        }

        fn blocked(&self, _: usize) -> bool {
            false
        }
    }

    #[test]
    fn workers_keep_their_inference_buffers_and_mate_probe_across_searches() -> Result<()> {
        let (mut pos, mut history) = startpos()?;
        let mut search = Search::new(Config {
            leaf_mate_plies: 5,
            leaf_dfpn_nodes_limit: 1,
            ..config()
        })?;
        let mut evaluator = InferenceSlots::new(2, || Ok(Dummy::default()))?;
        let stop = AtomicBool::new(false);
        let buffers = |search: &Search| {
            search
                .parallel_workspace
                .as_ref()
                .unwrap()
                .workers
                .iter()
                .map(|(worker, spare)| {
                    let first = worker.batch.packet.as_ref().unwrap().batch().logits.as_ptr();
                    let second =
                        spare.as_ref().unwrap().packet.as_ref().unwrap().batch().logits.as_ptr();
                    let mut logits = [first, second];
                    logits.sort_unstable();
                    (logits, worker.mate.as_ref().unwrap().records.as_ptr())
                })
                .collect::<Vec<_>>()
        };
        let limits = Limits {
            visits: 32,
            time: None,
        };
        let first = search.run(&mut pos, &mut history, &mut evaluator, limits, &stop)?;
        let before = buffers(&search);
        pos.do_move(first.best_move, pos.gives_check(first.best_move));
        history.push(&pos);
        search.run(&mut pos, &mut history, &mut evaluator, limits, &stop)?;
        assert_eq!(buffers(&search), before);
        Ok(())
    }

    #[test]
    fn leaf_dfpn_observes_run_cancellation_without_external_stop() -> Result<()> {
        let search = Search::new(Config {
            leaf_dfpn_nodes_limit: 1000,
            ..config()
        })?;
        let mut pos = Position::new();
        pos.set_sfen("7Pk/6R2/9/9/9/9/9/9/4K4 b G 1")?;
        let mut history = History::new(&pos);
        let mut evaluator = InferenceSlots::new(2, || Ok(Dummy::default()))?;
        let inference = evaluator.parallel_inference().unwrap();
        let stop = AtomicBool::new(false);
        let tree = Tree::from_search(&search)?;
        let run = test_run(&tree, &search, &inference.cache, &stop);
        let mut mate = LeafMateSearch::new(run.config.leaf_dfpn_nodes_limit, 0, 1)?.unwrap();
        mate.records.push(mate::Record::Unsearched);
        // 期限ポーリングを止め、df-pn に渡したキャンセルフラグだけを検査する。
        let control = leaf_probe_control(&run, &|| false);
        run.cancel();
        assert_eq!(
            mate.probe(0, &mut pos, &mut history, run.config, 1, control),
            Err(mate::Interrupted)
        );
        assert!(!stop.load(Relaxed));
        assert!(matches!(mate.records[0], mate::Record::Unsearched));
        assert!(history.matches(&pos));
        run.cancelled.store(false, Relaxed);
        assert_eq!(mate.probe(0, &mut pos, &mut history, run.config, 1, control), Ok(Some(1)));
        Ok(())
    }

    #[test]
    fn cancellation_notifies_workers_waiting_for_leaf_progress() -> Result<()> {
        let search = Search::new(config())?;
        let mut evaluator = InferenceSlots::new(2, || Ok(Dummy::default()))?;
        let inference = evaluator.parallel_inference().unwrap();
        let stop = AtomicBool::new(false);
        let tree = Tree::from_search(&search)?;
        let mut run = test_run(&tree, &search, &inference.cache, &stop);
        run.leaf_progress = Some(super::super::LeafProgress::default());
        let progress = run.leaf_progress.as_ref().unwrap();
        let observed = progress.generation();
        let (waiting, ready) = sync_channel(1);
        let (finished, done) = sync_channel(1);
        thread::scope(|scope| -> Result<()> {
            scope.spawn(|| {
                waiting.send(()).unwrap();
                progress.wait(observed, &run);
                finished.send(()).unwrap();
            });
            let timeout = Duration::from_secs(2);
            let ready = ready.recv_timeout(timeout);
            run.cancel();
            ready?;
            done.recv_timeout(timeout)?;
            assert_ne!(progress.generation(), observed);
            assert!(!stop.load(Relaxed));
            Ok(())
        })
    }

    #[test]
    fn proof_bounds_recompute_when_siblings_finish_in_reverse_order() -> Result<()> {
        let mut search = Search::new(config())?;
        for _ in 0..3 {
            search.push_node();
        }
        search.nodes[0].expanded = true;
        search.nodes[0].edge_count = 2;
        search.edges.extend((1..=2).map(|child| Edge {
            mv: Move::NONE,
            child: Some(child),
            visits: 0,
            value_sum: 0.0,
            prior: 0.5,
        }));
        let mut evaluator = InferenceSlots::new(2, || Ok(Dummy::default()))?;
        let inference = evaluator.parallel_inference().unwrap();
        let stop = AtomicBool::new(false);
        let tree = Tree::from_search(&search)?;
        let run = test_run(&tree, &search, &inference.cache, &stop);
        let root = run.root;
        let waits = LockWait::default();
        for (id, distance) in [(2, 5), (1, 1)] {
            let edge = &root.edges()[id - 1];
            let child = root.child(id - 1).unwrap();
            let lock = child.lock(&waits);
            let mut state = child.state();
            state.outcome = Some(Outcome::Win);
            state.proof.distance = distance;
            let incoming = Step { parent: root, edge };
            publish_result(child, state, Some(&incoming));
            assert_eq!(edge.outcome(), Some(Outcome::Win));
            drop(lock);
            propagate(&run, root, &waits, None);
            assert_eq!(root.state().proof.lower, -1);
            assert_eq!(root.state().proof.upper, if id == 2 { 1 } else { -1 });
        }
        assert_eq!(root.state().outcome, Some(Outcome::Loss));
        assert_eq!(root.state().proof.distance, 6);
        Ok(())
    }

    #[test]
    fn mover_draw_without_bounds_leaves_the_prior_outcome_alone() -> Result<()> {
        let mut search = Search::new(Config {
            outcome_bounds: false,
            draw_value_mode: DrawValueMode::Mover,
            ..config()
        })?;
        for _ in 0..3 {
            search.push_node();
        }
        search.nodes[0].expanded = true;
        search.nodes[0].edge_count = 2;
        search.nodes[0].outcome = Some(Outcome::Draw);
        search.nodes[1].outcome = Some(Outcome::Draw);
        search.nodes[2].outcome = Some(Outcome::Win);
        search.edges.extend((1..=2).map(|child| Edge {
            mv: Move::NONE,
            child: Some(child),
            visits: 0,
            value_sum: 0.0,
            prior: 0.5,
        }));
        let mut evaluator = InferenceSlots::new(2, || Ok(Dummy::default()))?;
        let inference = evaluator.parallel_inference().unwrap();
        let stop = AtomicBool::new(false);
        let tree = Tree::from_search(&search)?;
        let run = test_run(&tree, &search, &inference.cache, &stop);
        let root = run.root;
        propagate(&run, root, &LockWait::default(), None);
        assert_eq!(root.state().outcome, Some(Outcome::Draw));
        Ok(())
    }

    #[test]
    fn a_barrier_forces_two_workers_to_contend_for_the_same_leaf() -> Result<()> {
        let (pos, history) = startpos()?;
        let mut evaluator = InferenceSlots::new(2, || Ok(Dummy::default()))?;
        let inference = evaluator.parallel_inference().unwrap();
        let config = config();
        let mut search = Search::new(config.clone())?;
        search.push_node();
        search.nodes[0].expanded = true;
        search.nodes[0].edge_count = 1;
        let mut legal = MoveList::new();
        generate_legal(&pos, &mut legal);
        search.edges.push(Edge {
            mv: legal.as_slice()[0],
            child: None,
            visits: 0,
            value_sum: 0.0,
            prior: 1.0,
        });
        let stop = AtomicBool::new(false);
        let tree = Tree::from_search(&search)?;
        let run = test_run(&tree, &search, &inference.cache, &stop);
        let barrier = Barrier::new(2);
        let workers = [
            Worker::new(run.config, &pos, &history, InputFormat::StmTokensV1, 8)?,
            Worker::new(run.config, &pos, &history, InputFormat::StmTokensV1, 8)?,
        ];
        let replies = thread::scope(|scope| {
            let [a, b] = workers.map(|mut worker| {
                let run = &run;
                let barrier = &barrier;
                scope.spawn(move || {
                    let mut worker = worker.begin();
                    assert!(run.reserve_visit());
                    barrier.wait();
                    let Collected::Row(row) = worker.collect(run).unwrap() else {
                        panic!("expected a reserved row")
                    };
                    worker.batch.paths.extend_from_slice(&worker.path);
                    worker.batch.rows.push(row);
                    if !row.token {
                        run.return_visit();
                    }
                    barrier.wait();
                    worker.finish::<false>(run, false);
                    (row.node, row.claimed)
                })
            });
            [a.join().unwrap(), b.join().unwrap()]
        });
        assert!(ptr::eq(replies[0].0, replies[1].0));
        assert_ne!(replies[0].1, replies[1].1);
        let child = run.root.child(0).unwrap();
        assert_eq!(run.remaining.load(Relaxed), 2);
        assert!(child.state().stage == Stage::Fresh);
        assert_eq!(child.stats.visits(), 0);
        assert_eq!(child.stats.pending.load(Relaxed), 0);
        assert_eq!(run.root.stats.visits(), 0);
        assert_eq!(run.root.stats.pending.load(Relaxed), 0);
        assert!(child.edges().is_empty());
        assert_eq!(tree.live_node_count(), 2);
        Ok(())
    }

    #[test]
    fn denied_expansion_keeps_the_child_and_releases_the_visit() -> Result<()> {
        let (pos, history) = startpos()?;
        let mut search = Search::new(config())?;
        search.push_node();
        search.nodes[0].expanded = true;
        search.nodes[0].edge_count = 1;
        let mut legal = MoveList::new();
        generate_legal(&pos, &mut legal);
        search.edges.push(Edge {
            mv: legal.as_slice()[0],
            child: None,
            visits: 0,
            value_sum: 0.0,
            prior: 1.0,
        });
        let mut tree = Tree::from_search(&search)?;
        let child_total = tree.diagnostics().total_bytes
            + size_of::<SharedNode>()
            + size_of::<crate::parallel::tree::OwnedChild>();
        tree.set_limit_for_test(child_total + size_of::<SharedEdge>() - 1);
        let mut evaluator = InferenceSlots::new(2, || Ok(Dummy::default()))?;
        let inference = evaluator.parallel_inference().unwrap();
        let stop = AtomicBool::new(false);
        let run = test_run(&tree, &search, &inference.cache, &stop);
        let mut worker = Worker::new(run.config, &pos, &history, InputFormat::StmTokensV1, 8)?;
        let mut worker = worker.begin();
        assert!(run.reserve_visit());
        let Collected::Row(row) = worker.collect(&run)? else {
            panic!("expected a reserved row");
        };
        assert!(matches!(row.leaf, Leaf::Neural { .. }));
        worker.batch.paths.extend_from_slice(&worker.path);
        worker.batch.rows.push(row);
        worker.finish::<false>(&run, true);

        assert!(run.memory_limit.load(Relaxed));
        assert_eq!(run.remaining.load(Relaxed), 2);
        assert_eq!(run.completed.load(Relaxed), 0);
        assert_eq!(run.evaluations.load(Relaxed), 0);
        assert_eq!(tree.diagnostics().total_bytes, child_total);
        assert_eq!(tree.live_node_count(), 2);
        assert!(row.node.state().stage == Stage::Fresh);
        assert_eq!(row.node.stats.pending.load(Relaxed), 0);
        assert_eq!(run.root.stats.pending.load(Relaxed), 0);
        assert_eq!(run.root.edges()[0].pending.load(Relaxed), 0);
        assert!(row.node.edges().is_empty());
        Ok(())
    }

    #[test]
    fn repetition_marks_ancestors_and_leaves_siblings_unmarked() -> Result<()> {
        let (pos, history) = startpos()?;
        let mut search = Search::new(config())?;
        for _ in 0..4 {
            search.push_node();
        }
        search.nodes[0].expanded = true;
        search.nodes[0].edge_count = 2;
        search.nodes[1].expanded = true;
        search.nodes[1].first_edge = 2;
        search.nodes[1].edge_count = 1;
        search.edges.extend((1..=3).map(|child| Edge {
            mv: Move::NONE,
            child: Some(child),
            visits: 0,
            value_sum: 0.0,
            prior: 0.5,
        }));
        let tree = Tree::from_search(&search)?;
        let mut evaluator = InferenceSlots::new(2, || Ok(Dummy::default()))?;
        let inference = evaluator.parallel_inference().unwrap();
        let stop = AtomicBool::new(false);
        let run = test_run(&tree, &search, &inference.cache, &stop);
        let mut worker = Worker::new(run.config, &pos, &history, InputFormat::StmTokensV1, 8)?;
        let worker = worker.begin();
        let root_edge = &run.root.edges()[0];
        let parent = run.root.child(0).unwrap();
        let sibling = run.root.child(1).unwrap();
        let leaf_edge = &parent.edges()[0];
        let leaf = parent.child(0).unwrap();
        let path = [
            Step {
                parent: run.root,
                edge: root_edge,
            },
            Step {
                parent,
                edge: leaf_edge,
            },
        ];
        for step in &path {
            step.parent.stats.pending.fetch_add(1, Relaxed);
            step.edge.pending.fetch_add(1, Relaxed);
        }
        reserve_leaf(&run, leaf);
        assert!(run.reserve_visit());
        worker.commit::<false>(
            &run,
            Row {
                node: leaf,
                path: 0,
                leaf: Leaf::Terminal(Terminal {
                    outcome: Some(Outcome::Draw),
                    declaration_move: Move::NONE,
                    scope: TerminalScope::GameRepetition,
                    leaf_value_only: true,
                }),
                claimed: true,
                token: true,
            },
            &path,
            &[],
        );

        assert!(leaf.has_game_repetition());
        assert!(parent.has_game_repetition());
        assert!(run.root.has_game_repetition());
        assert!(!sibling.has_game_repetition());
        assert!(leaf.state().outcome.is_none());
        Ok(())
    }

    #[test]
    fn prefetch_skips_pending_and_decided_children() -> Result<()> {
        let (pos, history) = startpos()?;
        let mut evaluator = InferenceSlots::new(2, || Ok(Dummy::default()))?;
        let inference = evaluator.parallel_inference().unwrap();
        let config = Config {
            prefetch_rows: 4,
            ..config()
        };
        let mut search = Search::new(config.clone())?;
        search.push_node();
        let mut legal = MoveList::new();
        generate_legal(&pos, &mut legal);
        let moves = &legal.as_slice()[..4];
        for (i, &mv) in moves.iter().enumerate() {
            let child = (i < 3).then(|| {
                let child = search.nodes.len();
                search.push_node();
                child
            });
            search.edges.push(Edge {
                mv,
                child,
                visits: u64::from(i < 3),
                value_sum: 0.5 * f64::from(u8::from(i < 3)),
                prior: 0.25,
            });
        }
        search.nodes[1].expanded = true;
        search.nodes[2].outcome = Some(Outcome::Win);
        search.nodes[0].expanded = true;
        search.nodes[0].edge_count = 4;
        search.nodes[0].touched_end = 3;
        search.nodes[0].visits = 3;
        search.nodes[0].value_sum = 1.5;
        let stop = AtomicBool::new(false);
        let tree = Tree::from_search(&search)?;
        let run = test_run(&tree, &search, &inference.cache, &stop);
        // 1 本目の子は評価待ち、2 本目は勝敗が確定、3 本目は未評価、4 本目は節点が無い。
        let pending = run.root.child(0).unwrap();
        pending.publish(pending_state(pending.state()));
        let mut worker = Worker::new(run.config, &pos, &history, InputFormat::StmTokensV1, 8)?;
        let mut worker = worker.begin();
        worker.prefetch(&run, 8)?;
        let packet = worker.batch.workspace.packet.as_ref().unwrap();
        let mut expected = rshogi_dl::inference::InferenceBatch::new(InputFormat::StmTokensV1, 8)?;
        for &mv in &moves[2..] {
            let mut child = pos.clone();
            child.do_move(mv, child.gives_check(mv));
            expected.inputs.push(&child)?;
        }
        let rows = |batch: &rshogi_dl::inference::InferenceBatch| {
            let view = batch.inputs.view();
            let mut rows: Vec<_> =
                (0..view.len()).map(|row| *view.row(row).unwrap().tokens().unwrap()).collect();
            rows.sort_unstable();
            rows
        };
        assert_eq!(rows(packet.batch()), rows(&expected));
        assert_eq!(packet.prefetched, 2);
        assert_eq!(tree.live_node_count(), 4);
        assert!(run.root.child(3).is_none());
        assert_eq!(run.root.stats.pending.load(Relaxed), 0);
        assert!(run.root.edges().iter().all(|edge| edge.pending.load(Relaxed) == 0));
        worker.finish::<false>(&run, false);
        Ok(())
    }
}
