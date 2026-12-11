use std::collections::BTreeMap;
use std::mem::size_of_val;
use std::ptr;
use std::sync::atomic::{
    AtomicBool, AtomicPtr, AtomicU32, AtomicU64, AtomicUsize,
    Ordering::{Acquire, Relaxed, Release},
};
use std::sync::{Mutex, MutexGuard, OnceLock, TryLockError, mpsc};

use rshogi_core::types::{Piece, PieceType};

use super::*;

#[derive(Default)]
pub(crate) struct Stats {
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
pub(crate) struct Metadata {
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

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Stage {
    Fresh,
    Pending,
    Expanded,
}

#[derive(Clone, Copy)]
pub(crate) struct State {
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

pub(crate) struct SharedNode {
    metadata: Mutex<Metadata>,
    state: AtomicU32,
    pub stats: Stats,
    squares: AtomicU64,
    edges: OnceLock<Box<[SharedEdge]>>,
    children: OnceLock<Box<[OwnedChild]>>,
    game_repetition: AtomicBool,
}

impl Default for SharedNode {
    fn default() -> Self {
        Self {
            metadata: Mutex::default(),
            state: AtomicU32::new(State::FRESH.bits()),
            stats: Stats::default(),
            squares: AtomicU64::new(0),
            edges: OnceLock::new(),
            children: OnceLock::new(),
            game_repetition: AtomicBool::new(false),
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

    pub fn edges(&self) -> &[SharedEdge] {
        self.edges.get().map_or(&[], Box::as_ref)
    }

    pub fn child(&self, index: usize) -> Option<&SharedNode> {
        self.child_slots().get(index).and_then(OwnedChild::get)
    }

    pub fn child_slots(&self) -> &[OwnedChild] {
        self.children.get().map_or(&[], Box::as_ref)
    }

    pub fn mark_game_repetition(&self) -> bool {
        !self.game_repetition.swap(true, Relaxed)
    }

    pub fn has_game_repetition(&self) -> bool {
        self.game_repetition.load(Relaxed)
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

    /// 別スレッドの詰み探索で証明した勝ちを、勝敗の決まっていない節点にだけ書く。
    pub fn prove_win(&self, incoming: &SharedEdge, first: Move, distance: u16) -> bool {
        let mut metadata = self.metadata.lock().unwrap_or_else(|error| error.into_inner());
        let mut state = self.state();
        if state.outcome.is_some() {
            return false;
        }
        metadata.mate = mate::Record::Mate { first, distance };
        state.outcome = Some(Outcome::Win);
        state.proof.distance = distance;
        self.publish(state);
        // 子のロック内で辺へ公開し、探索ワーカーと同じ公開順にそろえる。
        incoming.set_outcome(state.outcome);
        true
    }

    /// 葉の詰み探索の記録を書く。別スレッドが先に詰みを書いていれば残し、true を返す。
    pub fn store_leaf_mate(&self, waits: &LockWait, record: mate::Record) -> bool {
        let mut metadata = self.lock(waits);
        if matches!(metadata.mate, mate::Record::Mate { .. }) {
            return true;
        }
        metadata.mate = record;
        false
    }

    /// 収集を取りやめた節点の段階だけを戻し、その間に書かれた勝敗は残す。
    pub fn restore_stage(&self, waits: &LockWait, stage: Stage) {
        let _guard = self.lock(waits);
        let mut state = self.state();
        state.stage = stage;
        self.publish(state);
    }

    /// 子の勝敗から節点の勝敗と証明を数え直す。
    pub fn settle(
        &self,
        config: &Config,
        track_proofs: bool,
        waits: &LockWait,
        incoming: Option<&SharedEdge>,
    ) {
        let metadata = self.lock(waits);
        let mut state = self.state();
        let edges = self.edges();
        if state.stage != Stage::Expanded || edges.is_empty() {
            return;
        }
        // 詰みを証明した節点は、子からの数え直しで証明の手数を上書きしない。
        if state.outcome == Some(Outcome::Win) && matches!(metadata.mate, mate::Record::Mate { .. })
        {
            return;
        }
        let slots = self.child_slots();
        let children = (0..edges.len()).map(|i| {
            slots
                .get(i)
                .and_then(|slot| slot.get())
                .map_or((None, Proof::UNKNOWN), |child| {
                    let state = child.state();
                    (state.outcome, state.proof)
                })
        });
        let (proof, outcome) = propagated_outcome(config, track_proofs, children);
        if track_proofs {
            state.proof = proof;
        }
        let changed = outcome.is_some_and(|outcome| state.outcome != outcome);
        if let Some(outcome) = outcome {
            state.outcome = outcome;
        }
        self.publish(state);
        // 節点のロック内で辺へ公開し、同じ辺への勝敗の公開順をそろえる。
        if changed && let Some(edge) = incoming {
            edge.set_outcome(state.outcome);
        }
    }

    fn metadata_mut(&mut self) -> &mut Metadata {
        self.metadata.get_mut().unwrap_or_else(|error| error.into_inner())
    }

    fn bytes_and_touched_children(&mut self) -> (usize, &mut [OwnedChild]) {
        let end = usize::from(self.metadata_mut().touched_end);
        let bytes = NODE_BYTES + size_of_val(self.edges());
        let children = self.children.get_mut().map_or(&mut [][..], Box::as_mut);
        let end = end.min(children.len());
        (bytes + size_of_val(children), &mut children[..end])
    }

    fn read_node(metadata: Metadata, state: State, visits: u64, value_sum: f64) -> Node {
        Node {
            first_edge: 0,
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
pub(crate) struct LockWait {
    pub count: AtomicU64,
    pub nanos: AtomicU64,
}

pub(crate) struct SharedEdge {
    sum: AtomicU64,
    visits: AtomicU64,
    pub pending: AtomicU32,
    move_and_outcome: AtomicU32,
    prior: f32,
}

impl SharedEdge {
    const WIN: u32 = 1 << 24;
    const LOSS: u32 = 2 << 24;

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
        self.prior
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

    fn new(edge: Edge) -> Self {
        debug_assert_eq!(edge.mv.raw32() >> 24, 0);
        Self {
            sum: AtomicU64::new(edge.value_sum.to_bits()),
            visits: AtomicU64::new(edge.visits),
            pending: AtomicU32::new(0),
            move_and_outcome: AtomicU32::new(edge.mv.raw32()),
            prior: edge.prior,
        }
    }

    pub fn snapshot(&self) -> Edge {
        let visits = self.visits();
        Edge {
            mv: self.mv(),
            prior: self.prior(),
            child: None,
            visits,
            value_sum: self.sum().min(visits as f64),
        }
    }
}

type OwnedNode = Box<[SharedNode; 1]>;

#[derive(Default)]
pub(crate) struct OwnedChild(AtomicPtr<[SharedNode; 1]>);

impl OwnedChild {
    pub fn get(&self) -> Option<&SharedNode> {
        let child = self.0.load(Acquire);
        // Release で公開した Box は、スロットの共有借用が終わるまで取り外せない。
        unsafe { child.as_ref().map(|node| &node[0]) }
    }

    fn get_mut(&mut self) -> Option<&mut SharedNode> {
        let child = *self.0.get_mut();
        // スロットの排他的な借用中は、子への参照もこのスロットからだけ得られる。
        unsafe { child.as_mut().map(|node| &mut node[0]) }
    }

    fn set(&self, child: OwnedNode) {
        let child = Box::into_raw(child);
        if self.0.compare_exchange(ptr::null_mut(), child, Release, Relaxed).is_err() {
            // 公開に失敗したポインタの所有権はこの呼び出しに残る。
            drop(unsafe { Box::from_raw(child) });
            panic!("fresh child slot");
        }
    }

    fn take(&mut self) -> Option<OwnedNode> {
        let child = std::mem::replace(self.0.get_mut(), ptr::null_mut());
        // 非 null の値は Box::into_raw 由来で、排他的な借用中に一度だけ回収する。
        (!child.is_null()).then(|| unsafe { Box::from_raw(child) })
    }
}

impl Drop for OwnedChild {
    fn drop(&mut self) {
        drop(self.take());
    }
}

const NODE_BYTES: usize = size_of::<SharedNode>();

fn boxed_slice<T>(items: impl ExactSizeIterator<Item = T>) -> Option<Box<[T]>> {
    let mut values = Vec::new();
    values.try_reserve_exact(items.len()).ok()?;
    values.extend(items);
    Some(values.into_boxed_slice())
}

fn allocate_node() -> Option<OwnedNode> {
    // 安定版の fallible な確保 API で単独所有の節点を作る。
    boxed_slice(std::iter::once_with(SharedNode::default))?.try_into().ok()
}

/// 共有木の現役・解放待ちを合わせた確保量。解放待ちに集計中の根があれば上界を併記する。
#[derive(Clone, Copy, Debug, Default)]
pub struct SharedTreeMemoryStats {
    /// 節点・辺と確保中の予約を合わせたバイト数。
    pub total_bytes: usize,
    /// サイズの確定した解放待ち（回収中を含む）のバイト数。
    pub retired_known_bytes: usize,
    /// サイズの集計中も含む解放待ちバイト数の上界。
    pub retired_upper_bytes: usize,
    /// 回収中を含む解放待ちの根の数。
    pub retired_roots: usize,
    /// 最古の根を退役させてからの経過時間。
    pub oldest_retired: Duration,
}

struct Retirement {
    start: Instant,
    bytes: Option<usize>,
}

#[derive(Default)]
struct Retirements {
    next: u64,
    by_id: BTreeMap<u64, Retirement>,
}

#[derive(Default)]
struct Accounting {
    bytes: AtomicUsize,
    retired: Mutex<Retirements>,
}

impl Accounting {
    fn reserve(&self, bytes: usize, limit: usize) -> Option<Reservation<'_>> {
        let mut used = self.bytes.load(Relaxed);
        loop {
            let new = used.checked_add(bytes).filter(|&new| new <= limit)?;
            match self.bytes.compare_exchange_weak(used, new, Relaxed, Relaxed) {
                Ok(_) => {
                    return Some(Reservation {
                        accounting: self,
                        bytes,
                    });
                }
                Err(observed) => used = observed,
            }
        }
    }

    fn retirement(&self) -> u64 {
        let mut retired = self.retired.lock().expect("shared tree retirements");
        let id = retired.next;
        retired.next += 1;
        retired.by_id.insert(
            id,
            Retirement {
                start: Instant::now(),
                bytes: None,
            },
        );
        id
    }

    fn diagnostics(&self) -> SharedTreeMemoryStats {
        let retired = self.retired.lock().expect("shared tree retirements");
        let total_bytes = self.bytes.load(Relaxed);
        let retired_known_bytes = retired.by_id.values().filter_map(|root| root.bytes).sum();
        SharedTreeMemoryStats {
            total_bytes,
            retired_known_bytes,
            retired_upper_bytes: if retired.by_id.values().any(|root| root.bytes.is_none()) {
                total_bytes
            } else {
                retired_known_bytes
            },
            retired_roots: retired.by_id.len(),
            oldest_retired: retired
                .by_id
                .first_key_value()
                .map_or(Duration::ZERO, |(_, root)| root.start.elapsed()),
        }
    }
}

struct Reservation<'a> {
    accounting: &'a Accounting,
    bytes: usize,
}

impl Reservation<'_> {
    fn publish(mut self) {
        self.bytes = 0;
    }
}

impl Drop for Reservation<'_> {
    fn drop(&mut self) {
        if self.bytes != 0 {
            self.accounting.bytes.fetch_sub(self.bytes, Relaxed);
        }
    }
}

struct Retired {
    accounting: Arc<Accounting>,
    root: Option<OwnedNode>,
    id: u64,
}

impl Drop for Retired {
    fn drop(&mut self) {
        let mut root = self.root.take().expect("retired root");
        let bytes = tree_bytes(&mut root[0]);
        self.accounting
            .retired
            .lock()
            .expect("shared tree retirements")
            .by_id
            .get_mut(&self.id)
            .expect("registered retirement")
            .bytes = Some(bytes);
        release(root);
        let mut retired = self.accounting.retired.lock().expect("shared tree retirements");
        self.accounting.bytes.fetch_sub(bytes, Relaxed);
        retired.by_id.remove(&self.id);
    }
}

fn tree_bytes(root: &mut SharedNode) -> usize {
    let (mut bytes, children) = root.bytes_and_touched_children();
    let mut stack = vec![children.iter_mut()];
    while let Some(children) = stack.last_mut() {
        match children.next() {
            Some(slot) => {
                if let Some(child) = slot.get_mut() {
                    let (node_bytes, children) = child.bytes_and_touched_children();
                    bytes += node_bytes;
                    if !children.is_empty() {
                        stack.push(children.iter_mut());
                    }
                }
            }
            None => {
                stack.pop();
            }
        }
    }
    bytes
}

fn release(mut root: OwnedNode) {
    let mut stack = Vec::new();
    let end = usize::from(root[0].metadata_mut().touched_end);
    if let Some(children) = root[0].children.take() {
        stack.push((children, 0..end));
    }
    drop(root);
    while let Some((children, remaining)) = stack.last_mut() {
        let Some(index) = remaining.next() else {
            stack.pop();
            continue;
        };
        if let Some(mut child) = children[index].take() {
            let end = usize::from(child[0].metadata_mut().touched_end);
            if let Some(children) = child[0].children.take()
                && end != 0
            {
                stack.push((children, 0..end));
            }
        }
    }
}

enum Collection {
    Tree(Retired),
    Drain(mpsc::Sender<()>),
    #[cfg(test)]
    Hold(mpsc::Receiver<()>),
}

struct Collector {
    sender: mpsc::Sender<Collection>,
    worker: thread::JoinHandle<()>,
}

impl Collector {
    fn start() -> Option<Self> {
        let (sender, receiver) = mpsc::channel();
        let worker = thread::Builder::new()
            .name("mcts-tree-gc".into())
            .spawn(move || {
                while let Ok(job) = receiver.recv() {
                    match job {
                        Collection::Tree(tree) => drop(tree),
                        Collection::Drain(done) => {
                            let _ = done.send(());
                        }
                        #[cfg(test)]
                        Collection::Hold(resume) => {
                            let _ = resume.recv();
                        }
                    }
                }
            })
            .ok()?;
        Some(Self { sender, worker })
    }
}

#[derive(Default)]
struct Memory {
    accounting: Arc<Accounting>,
    collector: OnceLock<Option<Collector>>,
}

/// 共有探索木の確保量と退役先。探索ランタイムを作り直しても同じ値を渡せる。
#[derive(Clone, Default)]
pub struct SharedTreeMemory(Arc<Memory>);

impl SharedTreeMemory {
    fn retire(&self, root: OwnedNode) {
        let tree = Retired {
            accounting: self.0.accounting.clone(),
            root: Some(root),
            id: self.0.accounting.retirement(),
        };
        if let Some(collector) = self.0.collector.get_or_init(Collector::start) {
            // 切断したキューが返した値も Retired の反復解放を通る。
            let _ = collector.sender.send(Collection::Tree(tree));
        }
    }

    /// 解放待ちを含む確保量の診断を取得する。
    #[must_use]
    pub fn diagnostics(&self) -> SharedTreeMemoryStats {
        self.0.accounting.diagnostics()
    }

    /// 呼び出し前に退役した根の解放完了を待つ。
    pub fn drain(&self) {
        if let Some(Some(collector)) = self.0.collector.get() {
            let (done, ready) = mpsc::channel();
            if collector.sender.send(Collection::Drain(done)).is_ok() {
                let _ = ready.recv();
            }
        }
    }

    /// 最後のハンドルであれば、解放キューを閉じて回収スレッドの終了を待つ。
    pub fn shutdown(self) {
        if let Ok(memory) = Arc::try_unwrap(self.0)
            && let Some(Some(Collector { sender, worker })) = memory.collector.into_inner()
        {
            drop(sender);
            let _ = worker.join();
        }
    }
}

pub(crate) fn automatic_tree_memory_bytes() -> usize {
    let mut system = sysinfo::System::new();
    system.refresh_memory();
    #[cfg(target_os = "linux")]
    let group = linux_cgroup_memory_bytes(std::path::Path::new("/proc/self"));
    #[cfg(not(target_os = "linux"))]
    let group = None;
    let host = system.total_memory();
    let bytes = Some(host).filter(|&limit| limit != 0).into_iter().chain(group).min();
    bytes
        .map_or(4096 * 1024 * 1024_u64, |bytes| bytes / 2)
        .try_into()
        .unwrap_or(usize::MAX)
}

#[cfg(target_os = "linux")]
fn linux_cgroup_memory_bytes(proc_dir: &std::path::Path) -> Option<u64> {
    use std::{
        ffi::OsStr,
        fs,
        os::unix::ffi::OsStrExt,
        path::{Component, Path},
    };

    let memberships = fs::read(proc_dir.join("cgroup")).ok()?;
    let mountinfo = fs::read(proc_dir.join("mountinfo")).ok()?;
    let mut limit = None;
    for mount in mountinfo.split(|&byte| byte == b'\n') {
        let mut fields = mount.split(|&byte| byte == b' ');
        let (Some(root), Some(mountpoint)) = (fields.nth(3), fields.next()) else {
            continue;
        };
        let mut filesystem = fields.skip_while(|&field| field != b"-").skip(1);
        let (Some(kind), Some(options)) = (filesystem.next(), filesystem.nth(1)) else {
            continue;
        };
        let file = match kind {
            b"cgroup2" => "memory.max",
            b"cgroup" if options.split(|&byte| byte == b',').any(|option| option == b"memory") => {
                "memory.limit_in_bytes"
            }
            _ => continue,
        };
        let root = mountinfo_path(root);
        let mountpoint = mountinfo_path(mountpoint);
        for membership in memberships.split(|&byte| byte == b'\n') {
            let mut fields = membership.splitn(3, |&byte| byte == b':');
            let (Some(hierarchy), Some(controllers), Some(path)) =
                (fields.next(), fields.next(), fields.next())
            else {
                continue;
            };
            let matches = if kind == b"cgroup2" {
                hierarchy == b"0" && controllers.is_empty()
            } else {
                controllers
                    .split(|&byte| byte == b',')
                    .any(|controller| controller == b"memory")
            };
            if !matches {
                continue;
            }
            let Ok(relative) = Path::new(OsStr::from_bytes(path)).strip_prefix(&root) else {
                continue;
            };
            if relative.components().any(|part| part == Component::ParentDir) {
                continue;
            }
            for level in relative.ancestors() {
                if let Ok(value) = fs::read_to_string(mountpoint.join(level).join(file))
                    && let Ok(bytes) = value.trim().parse::<u64>()
                {
                    limit = Some(limit.map_or(bytes, |current: u64| current.min(bytes)));
                }
            }
        }
    }
    limit
}

#[cfg(target_os = "linux")]
fn mountinfo_path(mut field: &[u8]) -> std::path::PathBuf {
    use std::{ffi::OsString, os::unix::ffi::OsStringExt};

    let mut path = Vec::with_capacity(field.len());
    while let Some((&byte, rest)) = field.split_first() {
        let escaped = match field.get(..4) {
            Some(b"\\040") => Some(b' '),
            Some(b"\\011") => Some(b'\t'),
            Some(b"\\012") => Some(b'\n'),
            Some(b"\\134") => Some(b'\\'),
            _ => None,
        };
        if let Some(decoded) = escaped {
            path.push(decoded);
            field = &field[4..];
        } else {
            path.push(byte);
            field = rest;
        }
    }
    OsString::from_vec(path).into()
}

pub(crate) struct SharedTree {
    root: Option<OwnedNode>,
    memory: SharedTreeMemory,
    limit: usize,
    live_nodes: Option<AtomicUsize>,
}

impl Drop for SharedTree {
    fn drop(&mut self) {
        self.retire();
    }
}

impl SharedTree {
    pub fn new(memory: SharedTreeMemory, limit: usize, count_nodes: bool) -> Self {
        Self {
            root: None,
            memory,
            limit,
            live_nodes: count_nodes.then(AtomicUsize::default),
        }
    }

    pub fn root(&self) -> Option<&SharedNode> {
        self.root.as_ref().map(|root| &root[0])
    }

    pub fn ensure_root(&mut self) -> bool {
        if self.root.is_some() {
            return true;
        }
        let Some(reservation) = self.memory.0.accounting.reserve(NODE_BYTES, self.limit) else {
            return false;
        };
        let Some(node) = allocate_node() else {
            return false;
        };
        self.root = Some(node);
        reservation.publish();
        if let Some(count) = &mut self.live_nodes {
            *count.get_mut() = 1;
        }
        true
    }

    pub fn retire(&mut self) {
        if let Some(root) = self.root.take() {
            self.memory.retire(root);
        }
        if let Some(count) = &mut self.live_nodes {
            *count.get_mut() = 0;
        }
    }

    pub fn promote(&mut self, indices: &[usize], count: usize) {
        if let Some((&last, ancestors)) = indices.split_last() {
            let mut node = &mut self.root.as_mut().expect("shared root")[0];
            for &index in ancestors {
                node = node.children.get_mut().expect("shared children")[index]
                    .get_mut()
                    .expect("shared child");
            }
            let promoted = node.children.get_mut().expect("shared children")[last]
                .take()
                .expect("shared child");
            let old = self.root.replace(promoted).expect("shared root");
            self.memory.retire(old);
        }
        if let Some(current) = &mut self.live_nodes {
            *current.get_mut() = count;
        }
    }

    pub fn live_node_count(&self) -> usize {
        self.live_nodes.as_ref().map_or(0, |count| count.load(Relaxed))
    }

    pub fn diagnostics(&self) -> SharedTreeMemoryStats {
        self.memory.diagnostics()
    }

    pub fn at_limit(&self) -> bool {
        self.memory.0.accounting.bytes.load(Relaxed) >= self.limit
    }

    #[cfg(test)]
    pub fn set_limit_for_test(&mut self, limit: usize) {
        self.limit = limit;
    }

    pub fn set_terminal(&mut self, terminal: Terminal) {
        let Some(root) = self.root.as_mut() else {
            return;
        };
        let root = &mut root[0];
        if terminal.scope == TerminalScope::GameRepetition {
            root.mark_game_repetition();
        }
        let mut state = root.state();
        let metadata = root.metadata_mut();
        metadata.scope = terminal.scope;
        if !terminal.leaf_value_only {
            metadata.declaration_move = terminal.declaration_move;
            state.outcome = terminal.outcome;
        }
        root.publish(state);
    }

    pub fn add_node<'a>(
        &self,
        parent: &'a SharedNode,
        index: usize,
        metadata: &mut Metadata,
    ) -> Option<&'a SharedNode> {
        let slots = parent.child_slots();
        let new_slots = if slots.is_empty() {
            parent.edges().len()
        } else {
            0
        };
        let slots_bytes = new_slots * size_of::<OwnedChild>();
        let reservation = self.memory.0.accounting.reserve(NODE_BYTES + slots_bytes, self.limit)?;
        let child = allocate_node()?;
        let slots = if new_slots != 0 {
            let children = boxed_slice((0..new_slots).map(|_| OwnedChild::default()))?;
            parent.children.set(children).ok().expect("fresh child array");
            parent.child_slots()
        } else {
            slots
        };
        let slot = &slots[index];
        // 解放時は、子を公開した可能性のある接頭区間だけをたどる。
        metadata.touched_end = metadata.touched_end.max((index + 1) as u16);
        slot.set(child);
        reservation.publish();
        if let Some(count) = &self.live_nodes {
            count.fetch_add(1, Relaxed);
        }
        slot.get()
    }

    pub fn expand(
        &self,
        node: &SharedNode,
        moves: &[Move],
        priors: &[f32],
        fpu_mode: FpuMode,
    ) -> bool {
        let mut order = [0; MAX_MOVES];
        let order = &mut order[..moves.len()];
        if fpu_mode == FpuMode::Visited {
            for (index, slot) in order.iter_mut().enumerate() {
                *slot = index as u16;
            }
        } else {
            stable_prior_order(order, |i| priors[i]);
        }
        self.publish_edges(
            node,
            order.iter().map(|&index| {
                let index = usize::from(index);
                SharedEdge::new(Edge {
                    mv: moves[index],
                    prior: priors[index],
                    child: None,
                    visits: 0,
                    value_sum: 0.0,
                })
            }),
        )
    }

    fn publish_edges(
        &self,
        node: &SharedNode,
        edges: impl ExactSizeIterator<Item = SharedEdge>,
    ) -> bool {
        let Some(reservation) = self
            .memory
            .0
            .accounting
            .reserve(edges.len() * size_of::<SharedEdge>(), self.limit)
        else {
            return false;
        };
        let Some(edges) = boxed_slice(edges) else {
            return false;
        };
        node.edges.set(edges).ok().expect("fresh edge array");
        reservation.publish();
        true
    }

    #[cfg(test)]
    pub fn from_search(search: &Search) -> Result<Self> {
        fn copy(
            tree: &SharedTree,
            search: &Search,
            id: usize,
            shared: &SharedNode,
        ) -> Result<bool> {
            let node = search.nodes[id];
            *shared.lock(&LockWait::default()) = Metadata {
                count: node.edge_count,
                touched_end: 0,
                static_value: node.static_value,
                scope: node.terminal_scope,
                declaration_move: node.declaration_move,
                mate: search.leaf_mate.as_ref().map_or(mate::Record::Unsearched, |m| m.records[id]),
                selected_prior: search.selected_prior.as_ref().map_or(0.0, |p| p[id]),
            };
            shared.stats.store(node.visits, node.value_sum);
            if let Some(squares) = &search.centered_squares {
                shared.squares.store(squares[id].to_bits(), Relaxed);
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
            let edges = &search.edges[node.first_edge..node.first_edge + node.edge_count];
            if node.expanded || !edges.is_empty() {
                ensure!(
                    tree.publish_edges(shared, edges.iter().copied().map(SharedEdge::new)),
                    "cannot allocate edges"
                );
                shared.lock(&LockWait::default()).touched_end = node.touched_end;
            }
            let mut repetition = node.terminal_scope == TerminalScope::GameRepetition;
            for (index, (edge, source)) in shared.edges().iter().zip(edges).enumerate() {
                if let Some(id) = source.child {
                    let child = tree
                        .add_node(shared, index, &mut shared.lock(&LockWait::default()))
                        .ok_or_else(|| anyhow::anyhow!("cannot allocate child"))?;
                    repetition |= copy(tree, search, id, child)?;
                    edge.set_outcome(search.nodes[id].outcome);
                }
            }
            if repetition {
                shared.mark_game_repetition();
            }
            Ok(repetition)
        }
        let mut tree = Self::new(SharedTreeMemory::default(), usize::MAX, true);
        ensure!(tree.ensure_root(), "cannot allocate root");
        if !search.nodes.is_empty() {
            copy(&tree, search, 0, tree.root().expect("shared root"))?;
        }
        Ok(tree)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_background_mate_survives_a_leaf_probe_and_a_cancelled_collection() {
        let waits = LockWait::default();
        let node = SharedNode::default();
        let edge = SharedEdge::new(Edge {
            mv: Move::from_usi("7g7f").unwrap(),
            prior: 1.0,
            child: None,
            visits: 0,
            value_sum: 0.0,
        });
        let fresh = node.state();
        node.publish(State {
            stage: Stage::Pending,
            ..fresh
        });
        let first = Move::from_usi("G*1b").unwrap();
        assert!(node.prove_win(&edge, first, 3));
        assert!(!node.prove_win(&edge, first, 5));
        assert!(node.store_leaf_mate(&waits, mate::Record::NoMate));
        node.restore_stage(&waits, fresh.stage);
        let state = node.state();
        assert!(state.stage == Stage::Fresh);
        assert_eq!(state.outcome, Some(Outcome::Win));
        assert_eq!(state.proof.distance, 3);
        assert_eq!(node.mate_move(), Some(first));
        assert_eq!(edge.outcome(), Some(Outcome::Win));

        let other = SharedNode::default();
        assert!(!other.store_leaf_mate(&waits, mate::Record::NoMate));
        assert!(matches!(other.lock(&waits).mate, mate::Record::NoMate));
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn cgroup_limits_follow_mount_roots_and_take_the_ancestor_minimum() -> std::io::Result<()> {
        use std::{fs, path::PathBuf};

        struct Fixture(PathBuf);
        impl Drop for Fixture {
            fn drop(&mut self) {
                let _ = fs::remove_dir_all(&self.0);
            }
        }

        let dir = std::env::temp_dir().join(format!("rshogi-cgroup-{}", rand::random::<u64>()));
        fs::create_dir(&dir)?;
        let fixture = Fixture(dir);
        let mountpoint = fixture.0.join("cg mount");
        let member = mountpoint.join("team/worker");
        fs::create_dir_all(&member)?;
        let escaped_mount =
            mountpoint.display().to_string().replace('\\', "\\134").replace(' ', "\\040");
        for (membership, filesystem, file, unbounded) in [
            ("0::", "cgroup2 cgroup2 rw,memory_recursiveprot", "memory.max", "max"),
            (
                "5:memory,io:",
                "cgroup cgroup rw,io,memory",
                "memory.limit_in_bytes",
                "9223372036854771712",
            ),
        ] {
            fs::write(fixture.0.join("cgroup"), format!("{membership}/jobs pool/team/worker\n"))?;
            fs::write(
                fixture.0.join("mountinfo"),
                format!("71 70 0:20 /jobs\\040pool {escaped_mount} rw shared:3 - {filesystem}\n"),
            )?;
            fs::write(member.join(file), "4096\n")?;
            fs::write(mountpoint.join("team").join(file), "2048\n")?;
            fs::write(mountpoint.join(file), "3072\n")?;
            fs::write(fixture.0.join(file), "1\n")?;
            assert_eq!(linux_cgroup_memory_bytes(&fixture.0), Some(2048));

            fs::write(member.join(file), "1024\n")?;
            assert_eq!(linux_cgroup_memory_bytes(&fixture.0), Some(1024));

            fs::write(member.join(file), unbounded)?;
            fs::remove_file(mountpoint.join("team").join(file))?;
            assert_eq!(linux_cgroup_memory_bytes(&fixture.0), Some(3072));

            fs::write(
                fixture.0.join("cgroup"),
                format!("{membership}/jobs pool-other/team/worker\n"),
            )?;
            assert_eq!(linux_cgroup_memory_bytes(&fixture.0), None);
        }
        Ok(())
    }

    const EDGE_BYTES: usize = size_of::<SharedEdge>();
    const CHILD_BYTES: usize = size_of::<OwnedChild>();

    fn add_child<'a>(tree: &SharedTree, parent: &'a SharedNode, index: usize) -> &'a SharedNode {
        tree.add_node(parent, index, &mut parent.lock(&LockWait::default())).unwrap()
    }

    #[test]
    fn parallel_reservations_share_the_remaining_bytes() {
        let accounting = Accounting::default();
        let barrier = std::sync::Barrier::new(2);
        let granted = thread::scope(|scope| {
            let allocate = || {
                let reservation = accounting.reserve(NODE_BYTES, NODE_BYTES);
                barrier.wait();
                reservation.is_some()
            };
            let first = scope.spawn(allocate);
            let second = allocate();
            [first.join().unwrap(), second]
        });
        assert_eq!(granted.into_iter().filter(|&granted| granted).count(), 1);
        assert_eq!(accounting.diagnostics().total_bytes, 0);
    }

    #[test]
    fn promotion_hands_off_one_old_root_and_keeps_the_child_address_and_statistics() {
        let memory = SharedTreeMemory::default();
        let (resume, paused) = mpsc::channel();
        memory
            .0
            .collector
            .get_or_init(Collector::start)
            .as_ref()
            .unwrap()
            .sender
            .send(Collection::Hold(paused))
            .unwrap();
        let mut tree = SharedTree::new(memory.clone(), usize::MAX, true);
        assert!(tree.ensure_root());
        let root = tree.root().unwrap();
        assert!(tree.expand(root, &[Move::NONE; 4], &[0.4, 0.3, 0.2, 0.1], FpuMode::Visited));
        let child = add_child(&tree, root, 0);
        let sibling = add_child(&tree, root, 2);
        sibling.mark_game_repetition();
        root.mark_game_repetition();
        assert!(tree.expand(child, &[Move::NONE], &[0.8], FpuMode::Visited));
        let grandchild = add_child(&tree, child, 0);
        grandchild.record(0.75, true);
        grandchild.publish(State {
            stage: Stage::Fresh,
            outcome: Some(Outcome::Win),
            proof: Proof {
                lower: 1,
                upper: 1,
                distance: 3,
            },
        });
        let address = std::ptr::from_ref(grandchild);
        let before = tree.diagnostics();
        assert_eq!(before.total_bytes, 4 * NODE_BYTES + 5 * (EDGE_BYTES + CHILD_BYTES));
        assert_eq!(tree.live_node_count(), 4);

        tree.promote(&[0, 0], 1);
        let promoted = tree.root().unwrap();
        assert_eq!(std::ptr::from_ref(promoted), address);
        assert_eq!(promoted.stats.read(), (1, 0.75));
        assert_eq!(promoted.squares(), 0.0625);
        assert_eq!(promoted.state().proof.distance, 3);
        assert_eq!(promoted.state().outcome, Some(Outcome::Win));
        assert!(!promoted.has_game_repetition());
        assert_eq!(tree.live_node_count(), 1);
        let waiting = tree.diagnostics();
        assert_eq!(waiting.total_bytes, before.total_bytes);
        assert_eq!(waiting.retired_roots, 1);
        assert_eq!(waiting.retired_known_bytes, 0);
        assert_eq!(waiting.retired_upper_bytes, waiting.total_bytes);

        resume.send(()).unwrap();
        memory.drain();
        assert_eq!(tree.diagnostics().total_bytes, NODE_BYTES);
        assert_eq!(tree.diagnostics().retired_roots, 0);
        drop(tree);
        memory.drain();
        assert_eq!(memory.diagnostics().total_bytes, 0);
        memory.shutdown();
    }

    #[test]
    fn pending_garbage_limits_a_new_tree_until_the_collector_has_freed_it() {
        let memory = SharedTreeMemory::default();
        let (resume, paused) = mpsc::channel();
        memory
            .0
            .collector
            .get_or_init(Collector::start)
            .as_ref()
            .unwrap()
            .sender
            .send(Collection::Hold(paused))
            .unwrap();
        let limit = NODE_BYTES + EDGE_BYTES;
        let mut tree = SharedTree::new(memory.clone(), limit, false);
        assert!(tree.ensure_root());
        assert!(tree.expand(tree.root().unwrap(), &[Move::NONE], &[1.0], FpuMode::Visited));
        assert!(tree.at_limit());
        drop(tree);

        let mut next = SharedTree::new(memory.clone(), limit, false);
        assert!(!next.ensure_root());
        assert!(next.root().is_none());
        assert_eq!(memory.diagnostics().total_bytes, limit);
        resume.send(()).unwrap();
        memory.drain();
        assert_eq!(memory.diagnostics().total_bytes, 0);
        assert!(next.ensure_root());
        assert!(!next.at_limit());
        drop(next);
        memory.drain();
        assert_eq!(memory.diagnostics().total_bytes, 0);
    }

    #[test]
    fn next_search_returns_legal_and_terminal_results_while_collection_is_paused() -> Result<()> {
        use super::super::tests::{Dummy, config, startpos};
        use rshogi_dl::inference::InferenceSlots;

        let memory = SharedTreeMemory::default();
        let (resume, paused) = mpsc::channel();
        memory
            .0
            .collector
            .get_or_init(Collector::start)
            .as_ref()
            .unwrap()
            .sender
            .send(Collection::Hold(paused))
            .unwrap();
        let mut search = Search::new_with_shared_tree_memory(config(), memory.clone())?;
        let tree = search.shared_tree.as_mut().unwrap();
        tree.limit = NODE_BYTES;
        assert!(tree.ensure_root());
        search.clear_shared_tree();

        let mut evaluator = InferenceSlots::new(2, || Ok(Dummy::default()))?;
        let (mut pos, mut history) = startpos()?;
        let stop = AtomicBool::new(false);
        let limits = Limits {
            visits: 4,
            time: None,
        };
        let result = search.run(&mut pos, &mut history, &mut evaluator, limits, &stop)?;
        assert!(pos.is_legal(result.best_move));
        assert!(result.shared_memory_limit);
        assert_eq!((result.visits, result.evaluations), (0, 0));

        pos.set_sfen("+B+N4R+Pl/KBG2g2l/P+P2P+N3/6p2/2p3s2/4S2L1/G8/7p+l/7+pk b G2S4Pr2n6p 1")?;
        history = History::new(&pos);
        let result = search.run(&mut pos, &mut history, &mut evaluator, limits, &stop)?;
        assert_eq!(result.outcome, Some(Outcome::Win));
        assert_eq!(result.best_move, Move::WIN);
        assert_eq!(memory.diagnostics().retired_roots, 1);

        resume.send(())?;
        memory.drain();
        assert_eq!(memory.diagnostics().total_bytes, 0);
        search.shared_tree.as_mut().unwrap().limit = 1024 * 1024;
        (pos, history) = startpos()?;
        let result = search.run(&mut pos, &mut history, &mut evaluator, limits, &stop)?;
        assert_eq!(result.visits, 4);
        assert!(!result.shared_memory_limit);
        drop(search);
        memory.drain();
        assert_eq!(memory.diagnostics().total_bytes, 0);
        Ok(())
    }

    #[test]
    fn disconnecting_the_queue_releases_queued_and_later_roots_once() {
        let memory = SharedTreeMemory::default();
        let (sender, receiver) = mpsc::channel();
        assert!(
            memory
                .0
                .collector
                .set(Some(Collector {
                    sender,
                    worker: thread::spawn(|| {}),
                }))
                .is_ok()
        );

        let mut tree = SharedTree::new(memory.clone(), usize::MAX, false);
        for _ in 0..2 {
            assert!(tree.ensure_root());
            tree.retire();
        }
        assert_eq!(memory.diagnostics().total_bytes, 2 * NODE_BYTES);
        assert_eq!(memory.diagnostics().retired_roots, 2);

        drop(receiver);
        assert_eq!(memory.diagnostics().retired_roots, 0);
        assert_eq!(memory.diagnostics().total_bytes, 0);
        assert!(tree.ensure_root());
        drop(tree);
        assert_eq!(memory.diagnostics().retired_roots, 0);
        assert_eq!(memory.diagnostics().total_bytes, 0);
        memory.shutdown();
    }

    #[test]
    fn deep_tree_is_reclaimed_on_a_small_stack_when_the_collector_is_unavailable() {
        for disconnected in [false, true] {
            thread::Builder::new()
                .stack_size(64 * 1024)
                .spawn(move || {
                    let memory = SharedTreeMemory::default();
                    let collector = disconnected.then(|| {
                        let (sender, receiver) = mpsc::channel();
                        drop(receiver);
                        Collector {
                            sender,
                            worker: thread::spawn(|| {}),
                        }
                    });
                    assert!(memory.0.collector.set(collector).is_ok());
                    let depth = 16_384;
                    let mut tree = SharedTree::new(memory.clone(), usize::MAX, false);
                    assert!(tree.ensure_root());
                    let mut node = tree.root().unwrap();
                    for _ in 0..depth {
                        assert!(tree.expand(node, &[Move::NONE], &[1.0], FpuMode::Visited));
                        node = add_child(&tree, node, 0);
                    }
                    assert_eq!(
                        memory.diagnostics().total_bytes,
                        NODE_BYTES + depth * (NODE_BYTES + EDGE_BYTES + CHILD_BYTES)
                    );
                    drop(tree);
                    assert_eq!(memory.diagnostics().total_bytes, 0);
                    assert_eq!(memory.diagnostics().retired_roots, 0);
                    memory.shutdown();
                })
                .unwrap()
                .join()
                .unwrap();
        }
    }
}
