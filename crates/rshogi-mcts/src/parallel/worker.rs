use std::sync::atomic::Ordering::*;
use std::sync::mpsc::Receiver;
use std::thread;

use anyhow::Context;
use rshogi_dl::{InputFormat, LegalLabels};

use super::arena::{CapacityError, LockWait, Metadata, SharedEdge, SharedNode, Stage, State};
use super::{DirectSlots, Packet, Reply, Request, Run, Transport, Tree};
use crate::*;

#[derive(Clone, Copy)]
struct Step {
    parent: usize,
    edge: usize,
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
struct Row {
    node: usize,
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
    path: Vec<Step>,
    blocked: Vec<usize>,
    waits: LockWait,
    collisions: u64,
    arena_waits: u64,
    arena_wait: Duration,
    queue_delay: Duration,
    completion_delay: Duration,
    batches: u64,
    #[cfg(feature = "inference-diagnostics")]
    batch_timings: ParallelBatchTimings,
}

pub(super) struct Batch {
    packet: Option<Packet>,
    paths: Vec<Step>,
    rows: Vec<Row>,
    moves: Vec<Move>,
}

impl Batch {
    pub(super) fn new(format: InputFormat, capacity: usize, max_depth: usize) -> Result<Self> {
        Ok(Self {
            packet: Some(Packet::new(format, capacity)?),
            paths: Vec::with_capacity(capacity * max_depth),
            rows: Vec::with_capacity(capacity),
            moves: Vec::with_capacity(capacity * MAX_MOVES),
        })
    }

    pub(super) fn allocated_bytes(&self) -> usize {
        let packet = self.packet.as_ref().expect("prepared batch");
        packet.batch().allocated_bytes()
            + packet.labels.capacity() * size_of::<usize>()
            + self.paths.capacity() * size_of::<Step>()
            + self.rows.capacity() * size_of::<Row>()
            + self.moves.capacity() * size_of::<Move>()
    }
}

enum Collected {
    Row(Row),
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
            path: Vec::with_capacity(config.max_depth),
            blocked: Vec::with_capacity(capacity * config.max_depth),
            waits: LockWait::default(),
            collisions: 0,
            arena_waits: 0,
            arena_wait: Duration::ZERO,
            queue_delay: Duration::ZERO,
            completion_delay: Duration::ZERO,
            batches: 0,
            #[cfg(feature = "inference-diagnostics")]
            batch_timings: ParallelBatchTimings::default(),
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
        *self.waits.count.get_mut() = 0;
        *self.waits.nanos.get_mut() = 0;
        self.collisions = 0;
        self.arena_waits = 0;
        self.arena_wait = Duration::ZERO;
        self.queue_delay = Duration::ZERO;
        self.completion_delay = Duration::ZERO;
        self.batches = 0;
        #[cfg(feature = "inference-diagnostics")]
        {
            self.batch_timings = ParallelBatchTimings::default();
        }
        Ok(())
    }

    pub fn allocated_bytes(&self) -> usize {
        self.batch.allocated_bytes()
            + self.path.capacity() * size_of::<Step>()
            + self.blocked.capacity() * size_of::<usize>()
    }

    pub fn run(
        &mut self,
        run: &Run<'_, '_>,
        transport: Transport<'_, '_>,
        mut spare: Option<&mut Batch>,
    ) -> (Result<()>, ParallelStats) {
        #[cfg(debug_assertions)]
        super::arena::SEARCH_WORKER.set(true);
        let result = if run.turn_start.is_some() {
            self.search::<true>(run, transport, spare.as_deref_mut())
        } else {
            self.search::<false>(run, transport, spare.as_deref_mut())
        };
        if result.is_err() {
            run.cancel();
        }
        self.finish::<false>(run, false);
        if let Some(spare) = spare {
            std::mem::swap(&mut self.batch, spare);
            self.finish::<false>(run, false);
        }
        (
            result,
            ParallelStats {
                collisions: self.collisions,
                lock_waits: *self.waits.count.get_mut(),
                lock_wait: Duration::from_nanos(*self.waits.nanos.get_mut()),
                arena_waits: self.arena_waits,
                arena_wait: self.arena_wait,
                queue_delay: self.queue_delay,
                completion_delay: self.completion_delay,
                batches: self.batches,
                #[cfg(feature = "inference-diagnostics")]
                batch_timings: self.batch_timings,
                ..ParallelStats::default()
            },
        )
    }

    fn search<const TRACE: bool>(
        &mut self,
        run: &Run<'_, '_>,
        transport: Transport<'_, '_>,
        mut spare: Option<&mut Batch>,
    ) -> Result<()> {
        let c = run.config;
        let count_attempts = c.discard_pending_leaf_collisions;
        let mut current = 0;
        let mut first_leaf = run.turn_start;
        while !run.stop_collecting() {
            #[cfg(feature = "inference-diagnostics")]
            let collecting = Instant::now();
            // 収集中に別ワーカーが葉を反映した場合は、その通知を見落とさずに取り直す。
            let generation = run.leaf_progress.as_ref().map(super::LeafProgress::generation);
            let packet = self.batch.packet.as_ref().expect("idle worker");
            let capacity = packet.batch().inputs.capacity();
            let limit = match c.batch_tree_percent {
                0 => capacity,
                percent => (run.tree.live_node_count().saturating_mul(usize::from(percent)) / 100)
                    .clamp(1, capacity),
            };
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
                    self.pos.undo_move(run.tree.edge(step.edge).mv());
                }
                self.history.truncate(run.history_len);
                let collected = match collected {
                    Ok(collected) => collected,
                    Err(error) => {
                        self.release_path(run);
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
                                let packet = self.batch.packet.as_mut().expect("collected batch");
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
                            let moves_start = self.batch.moves.len() - legal_count;
                            self.commit::<TRACE>(
                                run,
                                row,
                                &self.path,
                                &self.batch.moves[moves_start..],
                            );
                            self.batch.moves.truncate(moves_start);
                            immediate += 1;
                            immediate_claimed |= row.claimed;
                            attempts += usize::from(count_attempts);
                            if immediate == limit || row.node == run.tree.root() && row.claimed {
                                break;
                            }
                            continue;
                        }
                        self.batch.paths.extend_from_slice(&self.path);
                        self.batch.rows.push(row);
                        attempts += 1;
                        if row.node == run.tree.root() && row.claimed {
                            break;
                        }
                    }
                    Collected::Blocked | Collected::Interrupted | Collected::Full => {
                        self.release_path(run);
                        run.return_visit();
                        if matches!(collected, Collected::Full) {
                            run.memory_full.store(true, Relaxed);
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
            let pending = spare.as_ref().is_some_and(|batch| batch.packet.is_none());
            if !run.expired() && collected {
                if self.batch.packet.as_ref().expect("collected batch").batch().inputs.is_empty() {
                    self.finish::<TRACE>(run, true);
                } else {
                    let packet = self.batch.packet.take().expect("collected batch");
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
            if self.batch.packet.is_none() {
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
        if self.batch.packet.is_none() && !self.batch.rows.is_empty() {
            self.receive::<TRACE>(run, &responses[current])?;
        }
        if let Some(spare) = spare
            && spare.packet.is_none()
            && !spare.rows.is_empty()
        {
            std::mem::swap(&mut self.batch, spare);
            self.receive::<TRACE>(run, &responses[1 - current])?;
            std::mem::swap(&mut self.batch, spare);
        }
        Ok(())
    }

    fn wait_for_capacity(
        &mut self,
        run: &Run<'_, '_>,
        mut reserve: impl FnMut() -> Result<(), CapacityError>,
    ) -> Result<(), Collected> {
        match reserve() {
            Ok(()) => return Ok(()),
            Err(CapacityError::Full) => return Err(Collected::Full),
            Err(CapacityError::Unprepared) => {}
        }
        let start = Instant::now();
        self.arena_waits += 1;
        run.coordinator.unpark();
        let result = loop {
            if run.stop_collecting() {
                break Err(Collected::Interrupted);
            }
            match reserve() {
                Ok(()) => break Ok(()),
                Err(CapacityError::Full) => break Err(Collected::Full),
                // 停止・異常終了でも、補充の通知を待ち続けない。
                Err(CapacityError::Unprepared) => thread::park_timeout(super::WORKER_RETRY),
            }
        };
        self.arena_wait += start.elapsed();
        result
    }

    fn evaluate<const TRACE: bool>(
        &mut self,
        run: &Run<'_, '_>,
        slots: &DirectSlots<'_>,
        mut packet: Packet,
        queued: Instant,
    ) -> Result<()> {
        let mut lease = slots.acquire();
        if run.expired() {
            drop(lease);
            self.apply::<TRACE>(run, packet, false);
            return Ok(());
        }
        let batch = packet.batch.take().expect("collected inference batch");
        run.cache.record(batch.inputs.view());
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
        run: &Run<'_, '_>,
        response: &Receiver<Reply>,
    ) -> Result<bool> {
        let (packet, received) =
            response.recv().context("inference coordinator disconnected")??;
        self.apply::<TRACE>(run, packet, received);
        Ok(received)
    }

    fn apply<const TRACE: bool>(&mut self, run: &Run<'_, '_>, packet: Packet, received: bool) {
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
        self.batch.packet = Some(packet);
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

    fn release_path(&self, run: &Run<'_, '_>) {
        release_steps(&run.tree, &self.path);
    }

    fn collect(&mut self, run: &Run<'_, '_>) -> Result<Collected> {
        self.path.clear();
        self.blocked.clear();
        let mut id = run.tree.root();
        let mut clock_poll = 0;
        loop {
            if run.cancelled.load(Relaxed)
                || run.stop.load(Relaxed)
                || (clock_poll == 0 && run.expired())
            {
                return Ok(Collected::Interrupted);
            }
            clock_poll = (clock_poll + 1) % 16;
            let node = run.tree.node(id);
            let mut metadata = node.lock(&self.waits);
            let state = node.state();
            let mut row = Row {
                node: id,
                leaf: Leaf::Known(0.5),
                path: self.batch.paths.len(),
                claimed: false,
                token: true,
            };
            if let Some(outcome) = state.outcome {
                if id == run.tree.root() {
                    return Ok(Collected::Blocked);
                }
                row.leaf =
                    Leaf::Known(outcome_value(run.config, run.side, outcome, self.path.len()));
                reserve_leaf(run, id);
                return Ok(Collected::Row(row));
            }
            match state.stage {
                Stage::Fresh => {
                    node.publish(arena_state_pending(state));
                    let previous_mate = metadata.mate;
                    drop(metadata);
                    let prepared = self.prepare_leaf(run, row, previous_mate);
                    if !matches!(&prepared, Ok(Collected::Row(_))) {
                        let _guard = node.lock(&self.waits);
                        node.publish(state);
                    }
                    return prepared;
                }
                Stage::Pending => {
                    self.collisions += 1;
                    if run.config.discard_pending_leaf_collisions && id != run.tree.root() {
                        row.leaf = Leaf::Collision;
                        row.token = false;
                        return Ok(Collected::Row(row));
                    }
                }
                Stage::Expanded if self.path.len() == run.config.max_depth => {
                    row.leaf = Leaf::Known(metadata.static_value);
                    reserve_leaf(run, id);
                    return Ok(Collected::Row(row));
                }
                Stage::Expanded => {
                    let edges = run.tree.edges(&metadata);
                    let selected = select(run, id, node, &metadata, edges, &self.blocked)
                        .or_else(|| run.config.discard_pending_leaf_collisions.then_some(0));
                    if let Some(index) = selected {
                        let edge = &edges[index];
                        let edge_id = metadata.first + index;
                        let (child, refill_due) = match edge.child() {
                            Some(child) => (child, false),
                            None => {
                                let Ok(child) = run.tree.add_node() else {
                                    drop(metadata);
                                    // 別ワーカーが最後の空きに、この辺の子を公開した可能性がある。
                                    if let Err(collected) = self.wait_for_capacity(run, || {
                                        let capacity = run.tree.node_capacity();
                                        if edge.child().is_some() {
                                            Ok(())
                                        } else {
                                            capacity
                                        }
                                    }) {
                                        return Ok(collected);
                                    }
                                    continue;
                                };
                                edge.set_child(child);
                                (child, run.tree.node_refill_due(child))
                            }
                        };
                        metadata.touched_end = metadata.touched_end.max((index + 1) as u16);
                        if run.config.fpu_mode == FpuMode::Cumulative {
                            metadata.selected_prior += edge.prior();
                        }
                        node.stats.pending.fetch_add(1, Relaxed);
                        edge.pending.fetch_add(1, Relaxed);
                        drop(metadata);
                        if refill_due {
                            run.coordinator.unpark();
                        }
                        let mv = edge.mv();
                        self.pos.do_move(mv, self.pos.gives_check(mv));
                        self.history.push(&self.pos);
                        self.path.push(Step {
                            parent: id,
                            edge: edge_id,
                        });
                        id = child;
                        continue;
                    }
                }
            }
            drop(metadata);
            if self.path.is_empty() || self.blocked.len() == self.blocked.capacity() {
                return Ok(Collected::Blocked);
            }
            self.blocked.push(id);
            let step = self.path.pop().expect("non-root path");
            release_steps(&run.tree, std::slice::from_ref(&step));
            self.pos.undo_move(run.tree.edge(step.edge).mv());
            self.history.truncate(self.history.len() - 1);
            id = step.parent;
        }
    }

    fn prepare_leaf(
        &mut self,
        run: &Run<'_, '_>,
        mut row: Row,
        previous_mate: mate::Record,
    ) -> Result<Collected> {
        let mut legal = MoveList::new();
        if run.config.generate_all_legal_moves {
            generate_legal_all(&self.pos, &mut legal);
        } else {
            generate_legal(&self.pos, &mut legal);
        }
        let depth = self.path.len();
        let Ok(mut terminal) =
            terminal_outcome(run.rules, &self.pos, &self.history, depth, legal.is_empty(), &|| {
                run.expired()
            })
        else {
            return Ok(Collected::Interrupted);
        };
        if terminal.outcome.is_none()
            && depth != 0
            && let Some(mate) = &mut self.mate
        {
            mate.records[0] = previous_mate;
            let interrupted = || run.expired();
            let control = leaf_probe_control(run, &interrupted);
            let result =
                mate.probe(0, &mut self.pos, &mut self.history, run.config, depth, control);
            run.tree.node(row.node).lock(&self.waits).mate = mate.records[0];
            let Ok(distance) = result else {
                return Ok(Collected::Interrupted);
            };
            if distance.is_some() {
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
            if let Err(collected) = self.wait_for_capacity(run, || {
                if run.tree.reserve_edges(count)? {
                    run.coordinator.unpark();
                }
                Ok(())
            }) {
                return Ok(collected);
            }
            let packet = self.batch.packet.as_mut().expect("collecting batch");
            let input = packet.batch().inputs.len();
            let labels = &mut packet.labels[input * MAX_MOVES..(input + 1) * MAX_MOVES];
            for (label, &mv) in labels.iter_mut().zip(legal.iter()) {
                *label = make_move_label(mv, self.pos.side_to_move());
            }
            if let Some(end) = labels.get_mut(count) {
                *end = LegalLabels::END;
            }
            let batch = packet.batch.as_mut().expect("worker inference buffer");
            let prepared = (|| {
                batch.inputs.push(&self.pos)?;
                let encoded = batch.inputs.view().row(input).expect("collected input");
                let logits = &mut batch.logits[input * MAX_MOVE_LABEL_NUM..][..MAX_MOVE_LABEL_NUM];
                if let Some(value) = run.cache.lookup(encoded, &labels[..count], logits)? {
                    ensure!(
                        value.is_finite() && (0.0..=1.0).contains(&value),
                        "invalid cached value"
                    );
                    ensure!(
                        labels[..count].iter().all(|&label| logits[label].is_finite()),
                        "non-finite cached policy logit"
                    );
                    batch.values[input] = value;
                    batch.inputs.truncate(input);
                    return Ok(true);
                }
                Ok(false)
            })();
            let cached = match prepared {
                Ok(cached) => cached,
                Err(error) => {
                    run.tree.return_edges(count);
                    return Err(error);
                }
            };
            if !cached && let Some(pending) = &run.pending_leaves {
                pending.add();
            }
            self.batch.moves.extend_from_slice(legal.as_slice());
            Leaf::Neural {
                row: input,
                count,
                cached,
            }
        };
        reserve_leaf(run, row.node);
        Ok(Collected::Row(row))
    }

    fn finish<const TRACE: bool>(&mut self, run: &Run<'_, '_>, commit: bool) {
        let mut moves = self.batch.moves.as_slice();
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
                if row.claimed {
                    let node = run.tree.node(row.node);
                    let _guard = node.lock(&self.waits);
                    let mut state = node.state();
                    state.stage = Stage::Fresh;
                    node.publish(state);
                    if let Leaf::Neural { count, .. } = row.leaf {
                        run.tree.return_edges(count);
                    }
                }
                if row.token {
                    run.return_visit();
                }
                release_row(run, row, path);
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
        self.batch.moves.clear();
        if let Some(packet) = &mut self.batch.packet {
            packet.batch_mut().inputs.clear();
        }
    }

    fn commit<const TRACE: bool>(
        &self,
        run: &Run<'_, '_>,
        row: Row,
        path: &[Step],
        moves: &[Move],
    ) {
        let node = run.tree.node(row.node);
        let mut value = match row.leaf {
            Leaf::Collision => {
                release_steps(&run.tree, path);
                return;
            }
            Leaf::Known(value) => value,
            Leaf::Terminal(terminal) => {
                let mut metadata = node.lock(&self.waits);
                let mut state = node.state();
                run.tree.record_scope(terminal.scope);
                metadata.scope = terminal.scope;
                if !terminal.leaf_value_only {
                    state.outcome = terminal.outcome;
                    metadata.declaration_move = terminal.declaration_move;
                }
                if let mate::Record::Mate { distance, .. } = metadata.mate {
                    state.proof.distance = distance;
                }
                state.stage = Stage::Fresh;
                publish_result(&run.tree, node, state, path.last());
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
                let packet = self.batch.packet.as_ref().expect("evaluated batch");
                let mut priors = [0.0; MAX_MOVES];
                let priors = &mut priors[..count];
                let logits =
                    &packet.batch().logits[index * MAX_MOVE_LABEL_NUM..][..MAX_MOVE_LABEL_NUM];
                for (prior, &label) in priors.iter_mut().zip(&packet.labels[index * MAX_MOVES..]) {
                    *prior = logits[label];
                }
                let max = priors.iter().copied().fold(f32::NEG_INFINITY, f32::max);
                let mut sum = 0.0;
                for prior in &mut *priors {
                    *prior = ((*prior - max) / run.config.temperature).exp();
                    sum += *prior;
                }
                for prior in &mut *priors {
                    *prior /= sum;
                }
                let first = run.tree.expand(moves, priors, run.config.fpu_mode);
                let mut metadata = node.lock(&self.waits);
                let mut state = node.state();
                metadata.first = first;
                metadata.count = count;
                metadata.static_value = packet.batch().values[index];
                state.stage = Stage::Expanded;
                node.publish(state);
                run.evaluations.fetch_add(1, Relaxed);
                packet.batch().values[index]
            }
        };
        let variance = run.config.stdev_scale > 0.0;
        if !run.config.outgoing_visit_stats {
            node.record(value, variance);
        }
        let mut child = row.node;
        for (index, step) in path.iter().enumerate().rev() {
            value = 1.0 - value;
            let edge = run.tree.edge(step.edge);
            let parent = run.tree.node(step.parent);
            edge.record(value);
            parent.record(value, variance);
            let state = run.tree.node(child).state();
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

fn arena_state_pending(mut state: super::arena::State) -> super::arena::State {
    state.stage = Stage::Pending;
    state
}

fn reserve_leaf(run: &Run<'_, '_>, id: usize) {
    if id == run.tree.root() || !run.config.outgoing_visit_stats {
        run.tree.node(id).stats.pending.fetch_add(1, Relaxed);
    }
}

fn release_row(run: &Run<'_, '_>, row: Row, path: &[Step]) {
    if !matches!(row.leaf, Leaf::Collision)
        && (row.node == run.tree.root() || !run.config.outgoing_visit_stats)
    {
        run.tree.node(row.node).stats.pending.fetch_sub(1, Relaxed);
    }
    release_steps(&run.tree, path);
}

fn release_steps(tree: &Tree, path: &[Step]) {
    for step in path.iter().rev() {
        tree.edge(step.edge).pending.fetch_sub(1, Relaxed);
        tree.node(step.parent).stats.pending.fetch_sub(1, Relaxed);
    }
}

fn select(
    run: &Run<'_, '_>,
    id: usize,
    node: &SharedNode,
    metadata: &Metadata,
    edges: &[SharedEdge],
    blocked: &[usize],
) -> Option<usize> {
    let config = run.config;
    debug_assert!(
        config.fpu_mode == FpuMode::Visited
            || edges.windows(2).all(|pair| pair[0].prior().total_cmp(&pair[1].prior()).is_ge()),
        "PUCT requires descending priors"
    );
    let (visits, sum) = node.stats.read();
    let parent_visits = visits + u64::from(node.stats.pending.load(Relaxed));
    let non_root = usize::from(id != run.tree.root());
    let scale = config.puct_scale(
        non_root,
        parent_visits,
        visits,
        sum,
        (config.stdev_scale > 0.0).then(|| node.squares()),
    );
    let mass = match config.fpu_mode {
        FpuMode::Fixed => 0.0,
        FpuMode::Cumulative => metadata.selected_prior,
        FpuMode::Visited => {
            edges.iter().filter(|edge| edge.visits() > 0).map(SharedEdge::prior).sum()
        }
    };
    let fpu = config.fpu_value(non_root, visits, parent_visits, sum, metadata.static_value, mass);
    let virtual_loss = config.uses_virtual_loss();
    let mut best = None;
    let mut maximum = f32::NEG_INFINITY;
    let scan = if config.fpu_mode == FpuMode::Visited || !scale.is_finite() {
        edges.len()
    } else {
        puct_scan_len(edges.len(), metadata.touched_end)
    };
    for (index, edge) in edges[..scan].iter().enumerate() {
        let outcome = if config.discard_pending_leaf_collisions {
            edge.outcome()
        } else if let Some(child) = edge.child() {
            let state = run.tree.node(child).state();
            if state.stage == Stage::Pending || blocked.contains(&child) {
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
        let pending = edge.pending.load(Relaxed);
        let visits = edge.visits();
        let q = if visits == 0 {
            if virtual_loss && pending != 0 {
                0.0
            } else {
                fpu
            }
        } else {
            let visits = visits as f64;
            let sum = edge.sum().min(visits);
            let count = visits
                + if virtual_loss {
                    f64::from(pending)
                } else {
                    0.0
                };
            (sum / count) as f32
        };
        let score = puct_score(q.min(1.0), scale, edge.prior(), visits, pending);
        if score > maximum {
            maximum = score;
            best = Some(index);
        }
    }
    best
}

fn publish_result(tree: &Tree, node: &SharedNode, state: State, incoming: Option<&Step>) {
    node.publish(state);
    // 呼び出し元は子の節点ロックを保持し、同じ辺への勝敗の公開順をそろえる。
    if let Some(step) = incoming {
        tree.edge(step.edge).set_outcome(state.outcome);
    }
}

fn propagate(run: &Run<'_, '_>, node: &SharedNode, waits: &LockWait, incoming: Option<&Step>) {
    let metadata = node.lock(waits);
    let mut state = node.state();
    if state.stage != Stage::Expanded || metadata.count == 0 {
        return;
    }
    let children = run.tree.edges(&metadata).iter().map(|edge| {
        edge.child().map_or((None, Proof::UNKNOWN), |id| {
            let state = run.tree.node(id).state();
            (state.outcome, state.proof)
        })
    });
    let (proof, outcome) = propagated_outcome(run.config, run.track_proofs, children);
    if run.track_proofs {
        state.proof = proof;
    }
    if let Some(outcome) = outcome
        && state.outcome != outcome
    {
        state.outcome = outcome;
        publish_result(&run.tree, node, state, incoming);
    } else {
        node.publish(state);
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Barrier;
    use std::sync::atomic::AtomicU64;
    use std::sync::mpsc::sync_channel;
    use std::thread;

    use super::*;
    use crate::parallel::tests::{Dummy, config, startpos};
    use rshogi_dl::inference::InferenceSlots;

    fn test_run<'a, 'cache>(
        search: &'a Search,
        cache: &'a rshogi_dl::cache::ParallelCache<'cache>,
        stop: &'a AtomicBool,
    ) -> Run<'a, 'cache> {
        let tree = Tree::from_search(search).unwrap();
        tree.prepare_search(&|| false);
        Run {
            tree,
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
            completed: AtomicU64::new(0),
            evaluations: AtomicU64::new(0),
            cancelled: AtomicBool::new(false),
            memory_full: AtomicBool::new(false),
            leaf_progress: None,
            pending_leaves: None,
        }
    }

    #[test]
    fn worker_retries_a_reservation_after_the_coordinator_refills() -> Result<()> {
        let (pos, history) = startpos()?;
        let mut evaluator = InferenceSlots::new(2, || Ok(Dummy::default()))?;
        let inference = evaluator.parallel_inference().unwrap();
        let config = config();
        let search = Search::new(config.clone())?;
        let stop = AtomicBool::new(false);
        let mut run = test_run(&search, &inference.cache, &stop);
        run.tree = Tree::new(search.node_limit, search.edge_limit)?;
        let mut worker = Worker::new(&config, &pos, &history, InputFormat::StmTokensV1, 8)?;
        let (progress, observed) = sync_channel(1);
        let timeout = Duration::from_secs(10);
        thread::scope(|scope| -> Result<()> {
            let run = &run;
            let handle = scope.spawn(move || {
                let mut attempts = 0;
                let result = worker.wait_for_capacity(run, || {
                    let reservation = run.tree.reserve_edges(1).map(|_| ());
                    attempts += 1;
                    if attempts == 2 {
                        assert_eq!(reservation, Err(CapacityError::Unprepared));
                        progress.send(()).unwrap();
                    }
                    reservation
                });
                assert!(result.is_ok());
                assert_eq!(worker.arena_waits, 1);
                run.tree.return_edges(1);
                progress.send(()).unwrap();
            });
            let completed = (|| -> Result<()> {
                observed.recv_timeout(timeout)?;
                run.tree.refill(1, &|| false);
                handle.thread().unpark();
                observed.recv_timeout(timeout)?;
                Ok(())
            })();
            if completed.is_err() {
                stop.store(true, Relaxed);
                handle.thread().unpark();
            }
            completed
        })?;
        run.tree.assert_no_reservations();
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
                                blocked.push(child);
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
                    let run = test_run(&search, &inference.cache, &stop);
                    let root = run.tree.node(0);
                    let metadata = Metadata {
                        selected_prior: rng.random_range(0.0..=1.0),
                        ..*root.lock(&waits)
                    };
                    let edges = run.tree.edges(&metadata);
                    let mut total_pending = 0;
                    for edge in &edges[..touched] {
                        let pending = rng.random_range(0..4);
                        edge.pending.store(pending, Relaxed);
                        total_pending += pending;
                        if pending > 0 && edge.visits() == 0 && edge.outcome().is_none() {
                            let child = run.tree.node(edge.child().unwrap());
                            child.publish(arena_state_pending(child.state()));
                        }
                    }
                    root.stats.pending.store(total_pending, Relaxed);
                    let full = Metadata {
                        touched_end: count as u16,
                        ..metadata
                    };
                    assert_eq!(
                        select(&run, 0, root, &metadata, edges, &blocked),
                        select(&run, 0, root, &full, edges, &blocked),
                        "discard={discard} mode={mode:?} {touched}/{count}"
                    );
                }
            }
        }
        Ok(())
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
        let run = test_run(&search, &inference.cache, &stop);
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
        let mut run = test_run(&search, &inference.cache, &stop);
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
        let run = test_run(&search, &inference.cache, &stop);
        let root = run.tree.node(0);
        let waits = LockWait::default();
        for (id, distance) in [(2, 5), (1, 1)] {
            let child = run.tree.node(id);
            let lock = child.lock(&waits);
            let mut state = child.state();
            state.outcome = Some(Outcome::Win);
            state.proof.distance = distance;
            let incoming = Step {
                parent: 0,
                edge: id - 1,
            };
            publish_result(&run.tree, child, state, Some(&incoming));
            assert_eq!(run.tree.edge(incoming.edge).outcome(), Some(Outcome::Win));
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
        let run = test_run(&search, &inference.cache, &stop);
        let root = run.tree.node(0);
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
        let run = test_run(&search, &inference.cache, &stop);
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
        assert_eq!(replies[0].0, replies[1].0);
        assert_ne!(replies[0].1, replies[1].1);
        assert_eq!(run.tree.node_count(), 2);
        assert_eq!(run.remaining.load(Relaxed), 2);
        assert!(run.tree.node(1).state().stage == Stage::Fresh);
        assert!((0..run.tree.node_count()).all(|id| run.tree.node(id).stats.visits() == 0));
        assert_eq!(run.tree.edge_count(), 1);
        Ok(())
    }
}
