//! 探索と並行して、読み筋上の局面と根の子を別スレッドの df-pn で調べる。
//!
//! 補助スレッドは木に触れない。木を持つスレッド (直列の探索スレッド、共有木では調停役) が
//! 調べる局面を選んで局面と履歴の複製を渡し、返ってきた証明を同じ探索の実行中に書く。
//! 1 回の探索の中では節点の位置が変わらないので、根からの辺の位置で節点を引き直せる。

use std::collections::HashSet;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::thread::{self, JoinHandle, Thread};
use std::time::{Duration, Instant};

use anyhow::{Result, ensure};
use rshogi_core::mate::dfpn::{GameMateProof, GameMateResult, GameMateSolver, MateLimits};
use rshogi_core::position::Position;
use rshogi_core::types::Move;

use super::{ROOT_PROOF_NODES, Record, proof_rules};
use crate::parallel::{LockWait, SharedEdge, SharedNode};
use crate::view::{EdgeRef, NodeRef, View};
use crate::{Config, History, Outcome, Search, TerminalRules};

/// 調べる局面が見つからなかった選び方を、次に辿り直すまでの間隔。
const RESCAN: Duration = Duration::from_millis(1);

#[derive(Clone, Copy, PartialEq, Eq)]
enum Selection {
    PrincipalVariation,
    RootChildren,
}

enum Found {
    Mate { first: Move, distance: u16 },
    Searched,
    Interrupted,
}

struct Job {
    run: u64,
    selection: Selection,
    key: usize,
    path: Vec<u16>,
    depth: usize,
    position: Position,
    history: History,
    rules: TerminalRules,
    owner: Thread,
}

struct Done {
    run: u64,
    selection: Selection,
    key: usize,
    path: Vec<u16>,
    found: Found,
}

#[derive(Default)]
struct Slot {
    job: Option<Job>,
    busy: bool,
    dead: bool,
}

struct Mailbox {
    slots: Vec<Slot>,
    done: Vec<Done>,
    shutdown: bool,
}

struct Shared {
    mailbox: Mutex<Mailbox>,
    wake: Condvar,
    idle: Condvar,
    cancel: AtomicBool,
    #[cfg(test)]
    interrupted: std::sync::atomic::AtomicUsize,
}

impl Shared {
    fn lock(&self) -> MutexGuard<'_, Mailbox> {
        self.mailbox.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// 別スレッドで証明した詰み。`path` は根から節点までの辺の位置。
pub(crate) struct Proven {
    key: usize,
    path: Vec<u16>,
    first: Move,
    distance: u16,
}

/// 探索が終わるときに補助スレッドの詰み探索を止める。
pub(crate) struct CancelOnDrop(Arc<Shared>);

impl Drop for CancelOnDrop {
    fn drop(&mut self) {
        self.0.cancel.store(true, Ordering::Relaxed);
    }
}

struct Root {
    position: Position,
    history: History,
    rules: TerminalRules,
    max_depth: usize,
}

/// 読み筋上の局面と根の子を調べる補助スレッドの組。
pub(crate) struct BackgroundMate {
    shared: Arc<Shared>,
    helpers: Vec<(Selection, Option<JoinHandle<()>>)>,
    run: u64,
    root: Option<Root>,
    /// 選び方ごとの調べた節点。ノード数上限が違うので、片方で調べた節点も他方は調べる。
    searched: [HashSet<usize>; 2],
    rescan: [Option<Instant>; 2],
}

impl BackgroundMate {
    /// 設定のスレッド数が両方 0 なら作らない。
    pub(crate) fn new(config: &Config) -> Result<Option<Self>> {
        let plan = [
            (Selection::PrincipalVariation, config.pv_mate_threads, config.pv_mate_nodes),
            (
                Selection::RootChildren,
                config.root_child_mate_threads,
                config.root_child_mate_nodes,
            ),
        ];
        let count: usize = plan.iter().map(|&(_, threads, _)| threads).sum();
        if count == 0 {
            return Ok(None);
        }
        ensure!(
            plan.iter().all(|&(_, threads, nodes)| threads == 0 || nodes != 0),
            "background mate search requires a positive node limit"
        );
        ensure!(
            !config.correct_proven_values,
            "background mate search is incompatible with CorrectProvenValues"
        );
        let mut this = Self {
            shared: Arc::new(Shared {
                mailbox: Mutex::new(Mailbox {
                    slots: (0..count).map(|_| Slot::default()).collect(),
                    done: Vec::new(),
                    shutdown: false,
                }),
                wake: Condvar::new(),
                idle: Condvar::new(),
                cancel: AtomicBool::new(true),
                #[cfg(test)]
                interrupted: Default::default(),
            }),
            helpers: Vec::with_capacity(count),
            run: 0,
            root: None,
            searched: Default::default(),
            rescan: [None; 2],
        };
        for (selection, threads, nodes) in plan {
            for _ in 0..threads {
                let index = this.helpers.len();
                let solver = GameMateSolver::new(hash_mib(nodes), Default::default())?;
                let shared = this.shared.clone();
                let handle = thread::Builder::new()
                    .name(format!("background-dfpn-{index}"))
                    .stack_size(8 * 1024 * 1024)
                    .spawn(move || serve(&shared, index, nodes, solver))?;
                this.helpers.push((selection, Some(handle)));
            }
        }
        Ok(Some(this))
    }

    /// 根を準備した後に呼び、前の探索の依頼と結果を捨てる。
    pub(crate) fn begin(&mut self, position: &Position, history: &History, config: &Config) {
        self.stop_helpers();
        self.shared.cancel.store(false, Ordering::Relaxed);
        self.run += 1;
        self.searched.iter_mut().for_each(HashSet::clear);
        self.rescan = [None; 2];
        self.root = Some(Root {
            position: position.clone(),
            history: history.clone(),
            rules: config.terminal_rules(),
            max_depth: config.max_depth,
        });
    }

    pub(crate) fn cancel_on_drop(&self) -> CancelOnDrop {
        CancelOnDrop(self.shared.clone())
    }

    /// 補助スレッドを止めて待ち、止まる前に証明できた詰みを返す。
    pub(crate) fn finish(&mut self) -> Vec<Proven> {
        let done = self.stop_helpers();
        self.root = None;
        self.proven(done)
    }

    /// 完了した詰み探索のうち、詰みを証明したものを取り出す。
    pub(crate) fn take_proven(&mut self) -> Vec<Proven> {
        let done = std::mem::take(&mut self.shared.lock().done);
        self.proven(done)
    }

    /// 空いている補助スレッドに、それぞれの選び方で次の局面を渡す。
    pub(crate) fn dispatch(&mut self, view: &View<'_>) {
        let Some(root) = &self.root else {
            return;
        };
        if self.shared.cancel.load(Ordering::Relaxed) {
            return;
        }
        let now = Instant::now();
        let mut mailbox = self.shared.lock();
        let mut assigned = false;
        for (index, &(selection, _)) in self.helpers.iter().enumerate() {
            let slot = &mailbox.slots[index];
            if slot.busy || slot.dead || slot.job.is_some() {
                continue;
            }
            let rescan = &mut self.rescan[selection as usize];
            if rescan.is_some_and(|at| now < at) {
                continue;
            }
            let searched = &mut self.searched[selection as usize];
            let target = match selection {
                Selection::PrincipalVariation => pv_target(view, searched, root.max_depth),
                Selection::RootChildren => root_child_target(view, searched),
            };
            let Some(Target { key, moves, path }) = target else {
                *rescan = Some(now + RESCAN);
                continue;
            };
            *rescan = None;
            searched.insert(key);
            let mut position = root.position.clone();
            let mut history = root.history.clone();
            for &mv in &moves {
                position.do_move(mv, position.gives_check(mv));
                history.push(&position);
            }
            mailbox.slots[index].job = Some(Job {
                run: self.run,
                selection,
                key,
                path,
                depth: moves.len(),
                position,
                history,
                rules: root.rules,
                owner: thread::current(),
            });
            assigned = true;
        }
        drop(mailbox);
        if assigned {
            self.shared.wake.notify_all();
        }
    }

    fn stop_helpers(&mut self) -> Vec<Done> {
        self.shared.cancel.store(true, Ordering::Relaxed);
        let mut mailbox = self.shared.lock();
        for slot in &mut mailbox.slots {
            slot.job = None;
        }
        while mailbox.slots.iter().any(|slot| slot.busy) {
            mailbox = self.shared.idle.wait(mailbox).unwrap_or_else(PoisonError::into_inner);
        }
        std::mem::take(&mut mailbox.done)
    }

    fn proven(&mut self, done: Vec<Done>) -> Vec<Proven> {
        let mut proven = Vec::new();
        for Done {
            run,
            selection,
            key,
            path,
            found,
        } in done
        {
            if run != self.run {
                continue;
            }
            match found {
                Found::Mate { first, distance } => proven.push(Proven {
                    key,
                    path,
                    first,
                    distance,
                }),
                // 打ち切った局面は、同じ探索の中でまた調べられるようにする。
                Found::Interrupted => {
                    self.searched[selection as usize].remove(&key);
                }
                Found::Searched => (),
            }
        }
        proven
    }
}

impl Drop for BackgroundMate {
    fn drop(&mut self) {
        self.shared.cancel.store(true, Ordering::Relaxed);
        self.shared.lock().shutdown = true;
        self.shared.wake.notify_all();
        for (_, handle) in &mut self.helpers {
            if let Some(handle) = handle.take() {
                let _ = handle.join();
            }
        }
    }
}

/// 置換表をノード数上限に比例させ、1 MiB から 1 GiB に収める。
fn hash_mib(nodes: u64) -> usize {
    (nodes.saturating_mul(64) >> 20).clamp(1, 1024) as usize
}

fn serve(shared: &Shared, index: usize, nodes: u64, mut solver: GameMateSolver) {
    let mut proof = GameMateProof::new(ROOT_PROOF_NODES);
    loop {
        let job = {
            let mut mailbox = shared.lock();
            loop {
                if mailbox.shutdown {
                    return;
                }
                if let Some(job) = mailbox.slots[index].job.take() {
                    mailbox.slots[index].busy = true;
                    break job;
                }
                mailbox = shared.wake.wait(mailbox).unwrap_or_else(PoisonError::into_inner);
            }
        };
        let owner = job.owner.clone();
        let result = catch_unwind(AssertUnwindSafe(|| {
            probe(&mut solver, &mut proof, job, nodes, &shared.cancel)
        }));
        let panicked = result.is_err();
        {
            let mut mailbox = shared.lock();
            let slot = &mut mailbox.slots[index];
            slot.busy = false;
            slot.dead = panicked;
            if let Ok(done) = result {
                #[cfg(test)]
                if matches!(done.found, Found::Interrupted) {
                    shared.interrupted.fetch_add(1, Ordering::Relaxed);
                }
                mailbox.done.push(done);
            }
        }
        shared.idle.notify_all();
        owner.unpark();
        if panicked {
            return;
        }
    }
}

fn probe(
    solver: &mut GameMateSolver,
    proof: &mut GameMateProof,
    job: Job,
    nodes: u64,
    cancel: &AtomicBool,
) -> Done {
    let Job {
        run,
        selection,
        key,
        path,
        depth,
        mut position,
        mut history,
        rules,
        ..
    } = job;
    let reserved = position.try_reserve_move_history(GameMateSolver::MAX_LINE_PLY).is_ok()
        && history.reserve(GameMateSolver::MAX_LINE_PLY).is_ok();
    let found = if !reserved || !history.matches(&position) {
        Found::Searched
    } else {
        let limits = MateLimits { nodes, time_ms: 0 };
        let result = solver.solve_verified_from(
            &mut position,
            &limits,
            cancel,
            rshogi_core::mate::dfpn::Instant::now(),
            proof,
            proof_rules(&mut history, depth, rules, || cancel.load(Ordering::Relaxed)),
        );
        match result {
            _ if cancel.load(Ordering::Relaxed) => Found::Interrupted,
            GameMateResult::Mate(line) => Found::Mate {
                first: line[0],
                distance: line.len() as u16,
            },
            GameMateResult::Interrupted => Found::Interrupted,
            GameMateResult::NoMate | GameMateResult::Unknown => Found::Searched,
        }
    };
    Done {
        run,
        selection,
        key,
        path,
        found,
    }
}

struct Target {
    key: usize,
    moves: Vec<Move>,
    path: Vec<u16>,
}

fn key(node: NodeRef<'_>) -> usize {
    match node {
        NodeRef::Serial(index) => index,
        NodeRef::Shared(node) => node.map_or(0, |node| std::ptr::from_ref(node) as usize),
    }
}

fn most_visited<'a>(view: &View<'a>, node: NodeRef<'a>) -> Option<(usize, EdgeRef<'a>)> {
    let mut best: Option<(usize, EdgeRef<'a>, u64)> = None;
    for (position, edge) in view.edge_ids(node).enumerate() {
        let visits = view.edge(edge).visits;
        if best.is_none_or(|(_, _, most)| visits > most) {
            best = Some((position, edge, visits));
        }
    }
    best.filter(|&(_, _, visits)| visits > 0)
        .map(|(position, edge, _)| (position, edge))
}

/// 根から訪問数最大の手をたどり、まだ調べていない最初の局面を選ぶ。根は別の詰み探索が調べる。
fn pv_target(view: &View<'_>, searched: &HashSet<usize>, max_depth: usize) -> Option<Target> {
    let mut node = view.root();
    let mut moves = Vec::new();
    let mut path = Vec::new();
    while path.len() < max_depth {
        let (position, edge) = most_visited(view, node)?;
        let child = view.child(edge)?;
        let state = view.node_opt(child)?;
        if state.outcome.is_some() {
            return None;
        }
        moves.push(view.edge(edge).mv);
        path.push(u16::try_from(position).ok()?);
        let id = key(child);
        if !searched.contains(&id) {
            return Some(Target {
                key: id,
                moves,
                path,
            });
        }
        if !state.expanded {
            return None;
        }
        node = child;
    }
    None
}

/// 根の子のうち、まだ調べていないものを訪問数の多い順に選ぶ。
fn root_child_target(view: &View<'_>, searched: &HashSet<usize>) -> Option<Target> {
    let root = view.root();
    let mut best: Option<(u64, usize, usize, Move)> = None;
    for (position, edge) in view.edge_ids(root).enumerate() {
        let Some(child) = view.child(edge) else {
            continue;
        };
        let id = key(child);
        if searched.contains(&id) || view.node_opt(child).is_none_or(|node| node.outcome.is_some())
        {
            continue;
        }
        let edge = view.edge(edge);
        if best.is_none_or(|(most, ..)| edge.visits > most) {
            best = Some((edge.visits, position, id, edge.mv));
        }
    }
    let (_, position, key, mv) = best?;
    Some(Target {
        key,
        moves: vec![mv],
        path: vec![u16::try_from(position).ok()?],
    })
}

impl Search {
    /// 直列の木の探索ループから呼び、証明を書いてから次の局面を渡す。
    pub(crate) fn poll_background_mate(&mut self) {
        let Some(mut mate) = self.background_mate.take() else {
            return;
        };
        let proven = mate.take_proven();
        self.write_background_mates(&proven);
        mate.dispatch(&self.view());
        self.background_mate = Some(mate);
    }

    /// 別スレッドの証明を節点に書き、祖先の勝敗を数え直す。
    pub(crate) fn write_background_mates(&mut self, proven: &[Proven]) {
        if self.shared_tree.is_some() {
            write_shared_mates(self, proven);
            return;
        }
        for mate in proven {
            if let Some(nodes) = self.serial_path(&mate.path)
                && nodes.last() == Some(&mate.key)
            {
                self.write_serial(&nodes, mate);
            }
        }
    }

    /// 根から辺の位置をたどった節点の番号。根を含む。
    fn serial_path(&self, path: &[u16]) -> Option<Vec<usize>> {
        let mut nodes = Vec::with_capacity(path.len() + 1);
        nodes.push(0);
        for &position in path {
            let node = self.nodes.get(*nodes.last()?)?;
            let position = usize::from(position);
            if position >= node.edge_count {
                return None;
            }
            nodes.push(self.edges[node.first_edge + position].child?);
        }
        Some(nodes)
    }

    fn write_serial(&mut self, nodes: &[usize], mate: &Proven) {
        let (&target, ancestors) = nodes.split_last().expect("root");
        if self.nodes[target].outcome.is_some() {
            return;
        }
        self.nodes[target].outcome = Some(Outcome::Win);
        if let Some(records) = &mut self.leaf_mate {
            records.records[target] = Record::Mate {
                first: mate.first,
                distance: mate.distance,
            };
        }
        if let Some(proofs) = &mut self.proofs {
            proofs[target].distance = mate.distance;
        }
        // 勝ちの子の辺は選ばれないので、逆伝播を待たずに祖先へ反映する。
        for &ancestor in ancestors.iter().rev() {
            self.propagate_outcome(ancestor);
        }
    }
}

/// 根から辺の位置をたどった、親・辺・子の組。
fn shared_path<'a>(
    root: &'a SharedNode,
    path: &[u16],
) -> Option<Vec<(&'a SharedNode, &'a SharedEdge, &'a SharedNode)>> {
    let mut steps = Vec::with_capacity(path.len());
    let mut node = root;
    for &position in path {
        let position = usize::from(position);
        let edge = node.edges().get(position)?;
        let child = node.child(position)?;
        steps.push((node, edge, child));
        node = child;
    }
    Some(steps)
}

/// 共有木の調停役から呼び、証明を書いて祖先の勝敗を数え直す。
pub(crate) fn write_shared_mates(search: &Search, proven: &[Proven]) {
    let Some(root) = search.shared_tree.as_ref().and_then(|tree| tree.root()) else {
        return;
    };
    let track_proofs = search.proofs.is_some();
    let waits = LockWait::default();
    for mate in proven {
        let Some(steps) = shared_path(root, &mate.path) else {
            continue;
        };
        let Some(&(_, edge, target)) = steps.last() else {
            continue;
        };
        if std::ptr::from_ref(target) as usize != mate.key
            || !target.prove_win(edge, mate.first, mate.distance)
        {
            continue;
        }
        // 勝ちの子の辺は選ばれないので、逆伝播を待たずに祖先へ反映する。
        for (depth, &(parent, ..)) in steps.iter().enumerate().rev() {
            let incoming = depth.checked_sub(1).map(|i| steps[i].1);
            parent.settle(&search.config, track_proofs, &waits, incoming);
        }
    }
}

#[cfg(test)]
mod tests {
    use rshogi_dl::Evaluator;

    use super::*;
    use crate::parallel::tests::{Dummy, config as shared_config};
    use crate::{Limits, SearchResult};

    struct Slow(Duration);

    impl Evaluator for Slow {
        fn input_format(&self) -> Option<rshogi_dl::InputFormat> {
            Some(rshogi_dl::InputFormat::Basic)
        }

        fn evaluate(&mut self, _: &Position, logits: &mut [f32]) -> Result<f32> {
            thread::sleep(self.0);
            logits.fill(0.0);
            Ok(0.5)
        }
    }

    fn position(sfen: &str) -> Result<(Position, History)> {
        let mut pos = Position::new();
        pos.set_sfen(sfen)?;
        let history = History::new(&pos);
        Ok((pos, history))
    }

    /// 王手の後の局面で、白のどの応手にも 7 手以内の詰みがある。
    fn checked_root() -> Result<(Position, History)> {
        let (mut pos, mut history) = position("K8/9/9/9/2+R6/9/3k5/2s1g1R2/9 b B 1")?;
        crate::tests::play(&mut pos, &mut history, "B*1b");
        Ok((pos, history))
    }

    fn assert_replies_mated(search: &Search, result: &SearchResult) {
        assert_eq!(result.outcome, Some(Outcome::Loss));
        let view = search.view();
        let mut background = 0;
        for edge in view.edge_ids(view.root()) {
            let child = view.child(edge).expect("every reply is proven");
            assert_eq!(view.node(child).outcome, Some(Outcome::Win));
            background += usize::from(view.mate_move(child).is_some());
        }
        // 葉の詰み探索は無効なので、初手の記録は別スレッドの証明だけが書く。
        assert!(background > 0);
        assert!(result.evaluations < 1000, "evaluations {}", result.evaluations);
    }

    #[test]
    fn disabled_threads_create_no_helpers() -> Result<()> {
        let search = Search::new(Config::default())?;
        assert!(search.background_mate.is_none() && search.leaf_mate.is_none());
        assert!(
            Search::new(Config {
                pv_mate_threads: 1,
                correct_proven_values: true,
                ..Config::default()
            })
            .is_err()
        );
        Ok(())
    }

    #[test]
    fn serial_search_writes_background_mates_and_proves_the_root() -> Result<()> {
        let mut dummy = Dummy::default();
        dummy.delay = Duration::from_millis(20);
        for (pv_mate_threads, root_child_mate_threads) in [(1, 0), (0, 1)] {
            // 1 局面ずつの推論、同期の batch、推論スロットの重ね合わせの 3 経路。
            for path in 0..3 {
                let mut search = Search::new(Config {
                    tree_memory_mb: 1,
                    batch_size: if path == 0 { 1 } else { 8 },
                    pv_mate_threads,
                    root_child_mate_threads,
                    ..Config::default()
                })?;
                let (mut pos, mut history) = checked_root()?;
                let limits = Limits {
                    visits: 10_000,
                    time: Some(Duration::from_secs(60)),
                };
                let stop = AtomicBool::new(false);
                let result = match path {
                    0 => search.run(
                        &mut pos,
                        &mut history,
                        &mut Slow(Duration::from_millis(20)),
                        limits,
                        &stop,
                    )?,
                    1 => search.run(&mut pos, &mut history, &mut dummy.clone(), limits, &stop)?,
                    _ => {
                        let dummy = dummy.clone();
                        let mut slots =
                            rshogi_dl::inference::InferenceSlots::new(
                                2,
                                move || Ok(dummy.clone()),
                            )?;
                        search.run(&mut pos, &mut history, &mut slots, limits, &stop)?
                    }
                };
                assert_replies_mated(&search, &result);
            }
        }
        Ok(())
    }

    #[test]
    fn shared_search_writes_background_mates_and_proves_the_root() -> Result<()> {
        for (pv_mate_threads, root_child_mate_threads) in [(1, 0), (0, 1)] {
            let mut search = Search::new(Config {
                pv_mate_threads,
                root_child_mate_threads,
                ..shared_config()
            })?;
            let (mut pos, mut history) = checked_root()?;
            let mut dummy = Dummy::default();
            dummy.delay = Duration::from_millis(20);
            let mut slots =
                rshogi_dl::inference::InferenceSlots::new(2, move || Ok(dummy.clone()))?;
            let result = search.run(
                &mut pos,
                &mut history,
                &mut slots,
                Limits {
                    visits: 100_000,
                    time: Some(Duration::from_secs(60)),
                },
                &AtomicBool::new(false),
            )?;
            assert_replies_mated(&search, &result);
        }
        Ok(())
    }

    /// 探索の後に、補助スレッドが調べる局面を尽くすまで調べて書く。
    fn drain(search: &mut Search, pos: &Position, history: &History) {
        let mut mate = search.background_mate.take().unwrap();
        mate.begin(pos, history, &search.config);
        let deadline = Instant::now() + Duration::from_secs(60);
        loop {
            let proven = mate.take_proven();
            search.write_background_mates(&proven);
            mate.dispatch(&search.view());
            let mailbox = mate.shared.lock();
            if mailbox.done.is_empty()
                && mailbox.slots.iter().all(|slot| !slot.busy && slot.job.is_none())
            {
                break;
            }
            drop(mailbox);
            assert!(Instant::now() < deadline);
            thread::sleep(Duration::from_millis(1));
        }
        let proven = mate.finish();
        search.write_background_mates(&proven);
        search.background_mate = Some(mate);
    }

    #[test]
    fn stale_and_mismatched_results_are_discarded() -> Result<()> {
        let mut search = Search::new(Config {
            tree_memory_mb: 1,
            root_child_mate_threads: 1,
            root_child_mate_nodes: 1,
            ..Config::default()
        })?;
        let (mut pos, mut history) = checked_root()?;
        search.run(
            &mut pos,
            &mut history,
            &mut Slow(Duration::ZERO),
            Limits {
                visits: 8,
                time: None,
            },
            &AtomicBool::new(false),
        )?;
        let path = vec![0];
        let nodes = search.serial_path(&path).unwrap();
        let (child, sibling) = (nodes[1], search.serial_path(&[1]).unwrap()[1]);
        assert_eq!(search.nodes[child].outcome, None);
        let mut mate = search.background_mate.take().unwrap();
        let done = |run, key| Done {
            run,
            selection: Selection::RootChildren,
            key,
            path: path.clone(),
            found: Found::Mate {
                first: Move::from_usi("7e5e").unwrap(),
                distance: 7,
            },
        };
        mate.shared
            .lock()
            .done
            .extend([done(mate.run - 1, child), done(mate.run, sibling)]);
        let proven = mate.take_proven();
        assert_eq!(proven.len(), 1);
        search.write_background_mates(&proven);
        assert_eq!(search.nodes[child].outcome, None);
        assert_eq!(search.nodes[sibling].outcome, None);
        mate.shared.lock().done.push(done(mate.run, child));
        let proven = mate.take_proven();
        search.write_background_mates(&proven);
        assert_eq!(search.nodes[child].outcome, Some(Outcome::Win));
        assert_eq!(search.mate_move(child).map(|mv| mv.to_usi()).as_deref(), Some("7e5e"));
        search.background_mate = Some(mate);
        Ok(())
    }

    #[test]
    fn mates_blocked_by_the_draw_ply_are_not_written() -> Result<()> {
        // 白の唯一の手 1b1a の後に黒の 1 手詰みがあるが、手数上限 11 では詰めた局面が上限を超える。
        for (max_game_ply, written) in [(11, false), (12, true)] {
            let mut search = Search::new(Config {
                tree_memory_mb: 1,
                max_game_ply,
                history_window_repetition: true,
                root_child_mate_threads: 1,
                ..Config::default()
            })?;
            let (mut pos, mut history) = position("9/6R1k/6N2/7G1/9/9/9/9/4K4 w G 10")?;
            search.run(
                &mut pos,
                &mut history,
                &mut Slow(Duration::ZERO),
                Limits {
                    visits: 2,
                    time: None,
                },
                &AtomicBool::new(false),
            )?;
            drain(&mut search, &pos, &history);
            let view = search.view();
            let edge = view.edge_ids(view.root()).next().unwrap();
            assert_eq!(view.edge(edge).mv.to_usi(), "1b1a");
            let child = view.child(edge).unwrap();
            assert_eq!(view.mate_move(child).is_some(), written, "{max_game_ply}");
        }
        Ok(())
    }

    #[test]
    fn background_probe_rejects_a_mate_through_a_game_repetition() -> Result<()> {
        let (mut pos, mut history) = position("7k1/9/7G1/9/5g1+R1/9/9/9/4K4 b - 1")?;
        for mv in ["2c2d", "2a1b", "2d2c", "1b2a"].into_iter().cycle().take(10) {
            crate::tests::play(&mut pos, &mut history, mv);
        }
        let config = Config {
            max_game_ply: 13,
            ..Config::default()
        };
        let mut solver = GameMateSolver::new(1, Default::default())?;
        let mut proof = GameMateProof::new(ROOT_PROOF_NODES);
        // 2d2c 1b1a 2c2b の詰みは、2d2c で同じ局面が 4 回目になる。
        for (history, mate) in [(history.clone(), false), (History::new(&pos), true)] {
            let job = Job {
                run: 1,
                selection: Selection::PrincipalVariation,
                key: 0,
                path: vec![0],
                depth: 1,
                position: pos.clone(),
                history,
                rules: config.terminal_rules(),
                owner: thread::current(),
            };
            let done = probe(&mut solver, &mut proof, job, 10_000, &AtomicBool::new(false));
            assert_eq!(matches!(done.found, Found::Mate { distance: 3, .. }), mate);
        }
        Ok(())
    }

    #[test]
    fn shared_leaf_mates_and_background_mates_keep_their_first_moves() -> Result<()> {
        for leaf_dfpn_nodes_limit in [100, 10_000] {
            let mut search = Search::new(Config {
                pv_mate_threads: 1,
                root_child_mate_threads: 1,
                leaf_dfpn_nodes_limit,
                ..shared_config()
            })?;
            let (mut pos, mut history) = checked_root()?;
            let mut dummy = Dummy::default();
            dummy.delay = Duration::from_millis(2);
            let mut slots =
                rshogi_dl::inference::InferenceSlots::new(2, move || Ok(dummy.clone()))?;
            let result = search.run(
                &mut pos,
                &mut history,
                &mut slots,
                Limits {
                    visits: 100_000,
                    time: Some(Duration::from_secs(60)),
                },
                &AtomicBool::new(false),
            )?;
            assert_eq!(result.outcome, Some(Outcome::Loss));
            // 展開前に勝ちが決まった節点は、どれも詰みの初手を持つ。
            let view = search.view();
            let mut stack = vec![view.root()];
            while let Some(node) = stack.pop() {
                let state = view.node(node);
                if !state.expanded && state.outcome == Some(Outcome::Win) {
                    assert!(view.mate_move(node).is_some());
                }
                stack.extend(view.edge_ids(node).filter_map(|edge| view.child(edge)));
            }
        }
        Ok(())
    }

    #[test]
    fn stop_interrupts_a_running_background_probe() -> Result<()> {
        let mut search = Search::new(Config {
            tree_memory_mb: 1,
            root_child_mate_threads: 1,
            root_child_mate_nodes: 2_000_000,
            ..Config::default()
        })?;
        // 黒の飛角だけでは詰みも不詰も 200 万ノード以内に決まらない。
        let (mut pos, mut history) = position("4k4/9/9/9/9/9/9/9/4K4 w RB 1")?;
        let stop = AtomicBool::new(false);
        let start = Instant::now();
        thread::scope(|scope| {
            scope.spawn(|| {
                thread::sleep(Duration::from_millis(300));
                stop.store(true, Ordering::Relaxed);
            });
            search.run(
                &mut pos,
                &mut history,
                &mut Slow(Duration::from_millis(5)),
                Limits {
                    visits: 1_000_000,
                    time: None,
                },
                &stop,
            )
        })?;
        assert!(start.elapsed() < Duration::from_secs(5));
        let mate = search.background_mate.as_ref().unwrap();
        assert!(mate.shared.interrupted.load(Ordering::Relaxed) > 0);
        assert!(mate.shared.lock().slots.iter().all(|slot| !slot.busy && slot.job.is_none()));
        Ok(())
    }
}
