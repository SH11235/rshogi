//! 入玉宣言探索
//!
//! 一方が、相手のどの応手に対しても宣言勝ちか詰みにできることを証明する。
//!
//! 根に近い木は評価関数の読みが出す攻めの候補と相手の全部の合法手で広げ、末端は証明数探索で
//! 解く。見つけた勝ち方は、記録した手と相手の全部の合法手だけを別にたどって確かめてから返す。
//! 局面の同一性は 64bit のハッシュキーで判定するので、衝突による誤りの可能性は確率的にのみ排除される。
//!
//! 対象は点数法の規則で、両方の玉がある局面。攻めの候補は絞っているので、証明できなくても
//! 勝ちが無いことにはならない。

mod dfpn;
mod estimate;
#[cfg(test)]
mod tests;
mod tree;
mod verify;

use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{RecvTimeoutError, channel};
use std::thread;
use std::time::Duration;

use dfpn::{KeyMap, Win};
use estimate::{Goal, legal_moves};
use tree::{Finish, Shared, Worker};
use verify::{Failure, Verifier};

use crate::mate::dfpn::HELPER_STACK_SIZE;
use crate::nnue::NNUENetwork;
use crate::position::{EffectsPaused, Position};
use crate::search::{Search, SearchTuneParams};
/// 宣言探索の期限の起点。
pub use crate::time::Instant;
use crate::types::{Color, EnteringKingRule, Move, PieceType};

const STOP_POLL: Duration = Duration::from_millis(2);
const PROGRESS_INTERVAL: Duration = Duration::from_secs(1);
/// 勝ちの記録 1 件に見込むメモリ (表の空きを含む)
const RECORD_BYTES: usize = 64;

/// 宣言探索の結果
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DeclarationResult {
    /// 証明できた。勝つ手と最も長引く応手を並べた手順で、宣言で終わるなら最後が [`Move::WIN`]。
    /// `plies` は、どの応手に対しても宣言か詰みまでに掛かる手数の上限。
    Win { line: Vec<Move>, plies: u16 },
    /// 攻めの候補を調べ尽くしても証明できなかった。勝ちが無いことの証明ではない。
    NotFound,
    /// 時間切れか停止
    Unknown,
    /// 扱えない規則か局面
    Unsupported,
}

/// 宣言探索の進捗
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DeclarationProgress {
    pub nodes: u64,
    pub elapsed_ms: u64,
}

/// 宣言探索の設定
#[derive(Clone)]
pub struct DeclarationOptions {
    pub threads: usize,
    /// 候補の読みの置換表と勝ちの記録を合わせた、全スレッドの合計の目安 (MB)
    pub hash_mb: usize,
    pub rule: EnteringKingRule,
    /// 引き分けになる手数。これを超える証明は採らない。0 以下なら制限しない。
    pub max_moves: i32,
    pub tune_params: SearchTuneParams,
    /// 候補の読みに使う評価関数。`None` なら探索部と同じ。
    pub network: Option<Arc<NNUENetwork>>,
}

struct Proof {
    goal: Goal,
    wins: KeyMap<Win>,
}

/// 証明した勝ち方と候補の読みの置換表を、次の探索に持ち越す。
#[derive(Default)]
pub struct DeclarationSearch {
    candidates: Vec<Search>,
    candidate_mb: usize,
    proof: Option<Proof>,
}

/// 呼び出し側の停止・期限と、進捗の通知。
struct Control<'a> {
    stop: &'a AtomicBool,
    start: Instant,
    deadline: Option<Instant>,
    nodes: &'a AtomicU64,
    next_progress: Duration,
    on_progress: &'a mut dyn FnMut(DeclarationProgress),
}

impl Control<'_> {
    fn interrupted(&self) -> bool {
        self.stop.load(Ordering::Acquire)
            || self.deadline.is_some_and(|deadline| Instant::now() >= deadline)
    }

    /// `finished` の送り手が全部いなくなるまで待つ。中断されたら `halt` を呼び、続けて待つ。
    fn supervise(&mut self, finished: std::sync::mpsc::Receiver<()>, halt: impl Fn()) {
        while finished.recv_timeout(STOP_POLL) == Err(RecvTimeoutError::Timeout) {
            if self.interrupted() {
                halt();
            }
            let elapsed = self.start.elapsed();
            if elapsed >= self.next_progress {
                self.next_progress = elapsed + PROGRESS_INTERVAL;
                (self.on_progress)(DeclarationProgress {
                    nodes: self.nodes.load(Ordering::Relaxed),
                    elapsed_ms: elapsed.as_millis() as u64,
                });
            }
        }
    }
}

/// スレッドが panic で抜けるときに残りのスレッドを止める。止めないと scope の終わりで待ち続ける。
struct FinishOnPanic<'a>(&'a Shared<'a>);

impl Drop for FinishOnPanic<'_> {
    fn drop(&mut self) {
        if thread::panicking() {
            self.0.finish(Finish::Interrupted);
        }
    }
}

/// 進捗の通知が panic したときに確かめるスレッドを止める。
struct HaltOnPanic<'a>(&'a AtomicBool);

impl Drop for HaltOnPanic<'_> {
    fn drop(&mut self) {
        if thread::panicking() {
            self.0.store(true, Ordering::Relaxed);
        }
    }
}

/// 根より前に 3 回現れた局面。もう一度現れると千日手になる。対局が既に終わっていれば `None`。
fn repeated_positions(pos: &Position) -> Option<Vec<u64>> {
    let mut counts = HashMap::new();
    for index in 0..=pos.state_index() {
        let count = counts.entry(pos.state_at(index).key()).or_insert(0u32);
        *count += 1;
        if *count >= 4 {
            return None;
        }
    }
    let root = pos.key();
    Some(
        counts
            .into_iter()
            .filter(|&(key, count)| count >= 3 && key != root)
            .map(|(key, _)| key)
            .collect(),
    )
}

/// `who` が宣言する証明を探せる局面か。
fn goal_for(pos: &Position, who: Color, rule: EnteringKingRule) -> Option<Goal> {
    let side = pos.side_to_move();
    let kings = [Color::Black, Color::White]
        .iter()
        .all(|&color| pos.pieces(color, PieceType::King).count() == 1);
    if pos.is_pass_rights_enabled()
        || !kings
        || !pos.attackers_to_c(pos.king_square(!side), side).is_empty()
    {
        return None;
    }
    Goal::new(pos, who, rule)
}

impl DeclarationSearch {
    pub fn new() -> Self {
        Self::default()
    }

    /// 前の探索から持ち越すものを全部捨てる。
    pub fn clear(&mut self) {
        *self = Self::default();
    }

    /// 前に証明した勝ち方が `pos` を含むか。
    pub(crate) fn has_proof_for(&self, pos: &Position) -> bool {
        self.proof.as_ref().is_some_and(|proof| {
            proof.goal.who == pos.side_to_move() && proof.wins.contains_key(&pos.key())
        })
    }

    /// `who` が宣言勝ちか詰みにできることを証明する。`who` は手番側でなくてもよい。
    ///
    /// `pos` が持つ対局の履歴は、千日手になる局面を避けるために使う。探索部の評価関数か
    /// `options.network` を読み込んでから呼ぶこと。
    pub fn search(
        &mut self,
        pos: &Position,
        who: Color,
        options: &DeclarationOptions,
        deadline: Option<Instant>,
        stop: &AtomicBool,
        on_progress: &mut dyn FnMut(DeclarationProgress),
    ) -> DeclarationResult {
        let Some(goal) = goal_for(pos, who, options.rule) else {
            return DeclarationResult::Unsupported;
        };
        let Some(banned) = repeated_positions(pos) else {
            return DeclarationResult::NotFound;
        };
        if options.max_moves > 0 && pos.game_ply() > options.max_moves {
            return DeclarationResult::NotFound;
        }
        let nodes = AtomicU64::new(0);
        let mut control = Control {
            stop,
            start: Instant::now(),
            deadline,
            nodes: &nodes,
            next_progress: PROGRESS_INTERVAL,
            on_progress,
        };
        if control.interrupted() {
            return DeclarationResult::Unknown;
        }
        self.search_with(pos, goal, &banned, options, &mut control)
    }

    fn search_with(
        &mut self,
        pos: &Position,
        goal: Goal,
        banned: &[u64],
        options: &DeclarationOptions,
        control: &mut Control,
    ) -> DeclarationResult {
        let mut root = Position::new();
        if root.set_sfen(&pos.to_sfen()).is_err() {
            return DeclarationResult::Unsupported;
        }
        let threads = options.threads.max(1);
        let check = Check {
            root: &root,
            banned,
            max_moves: options.max_moves,
            threads,
        };

        if let Some(proof) = self.proof.take_if(|proof| proof.goal != goal) {
            drop(proof);
        }
        if let Some(proof) = &self.proof
            && proof.wins.contains_key(&root.key())
        {
            match check.run(goal, &proof.wins, control) {
                Ok(result) => return result,
                Err(Failure::Interrupted) => return DeclarationResult::Unknown,
                Err(Failure::Broken) => {}
            }
        }
        self.proof = None;

        if !self.prepare_candidates(threads, options, control) {
            return DeclarationResult::Unknown;
        }
        // 全スレッドが同じ記録を持ち、確かめるときに同じ数まで増える表をもう 1 つ使う。
        let record_limit = (options.hash_mb << 20) / 2 / (RECORD_BYTES * (threads + 1));
        let mut round = 0;
        loop {
            let (finish, wins, next_round) =
                self.prove(&root, goal, banned, round, record_limit.max(1), control);
            match finish {
                Finish::Proven => {
                    let checked = check.run(goal, &wins, control);
                    // 確かめられない記録が混ざると後の証明も信用できないので、全部捨てて続ける。
                    if checked != Err(Failure::Broken) {
                        // 途中で止めた証明も残し、次の探索で確かめ直す。
                        self.proof = Some(Proof { goal, wins });
                        return checked.unwrap_or(DeclarationResult::Unknown);
                    }
                }
                Finish::DeadEnd => return DeclarationResult::NotFound,
                Finish::RecordsFull => {}
                Finish::Interrupted => return DeclarationResult::Unknown,
            }
            if control.interrupted() {
                return DeclarationResult::Unknown;
            }
            round = next_round;
        }
    }

    /// 候補の読みをスレッド数だけ用意する。確保の途中で中断されたら偽を返す。
    fn prepare_candidates(
        &mut self,
        threads: usize,
        options: &DeclarationOptions,
        control: &Control,
    ) -> bool {
        let megabytes = (options.hash_mb / 2 / threads).max(1);
        if self.candidate_mb != megabytes {
            self.candidates.clear();
            self.candidate_mb = megabytes;
        }
        self.candidates.truncate(threads);
        while self.candidates.len() < threads {
            if control.interrupted() {
                return false;
            }
            self.candidates.push(Search::new_with_eval_hash(megabytes, 0));
        }
        for search in &mut self.candidates {
            search.set_entering_king_rule(options.rule);
            search.set_max_moves_to_draw(options.max_moves);
            search.set_search_tune_params(options.tune_params);
            search.set_dedicated_network(options.network.clone());
        }
        !control.interrupted()
    }

    /// 根を証明するか、止まるまで全スレッドを走らせる。
    fn prove(
        &mut self,
        root: &Position,
        goal: Goal,
        banned: &[u64],
        first_round: u32,
        record_limit: usize,
        control: &mut Control,
    ) -> (Finish, KeyMap<Win>, u32) {
        let halt = AtomicBool::new(false);
        let shared = Shared::new(&self.candidates, first_round, record_limit, &halt, control.nodes);
        let mut proven = None;
        thread::scope(|scope| {
            let shared = &shared;
            // 進捗の通知が panic しても、scope の終わりで待ち続けないように全スレッドを止める。
            let _guard = FinishOnPanic(shared);
            let (alive, finished) = channel::<()>();
            let mut workers = Vec::new();
            for (index, search) in self.candidates.iter_mut().enumerate() {
                if control.interrupted() {
                    shared.finish(Finish::Interrupted);
                    break;
                }
                let alive = alive.clone();
                let spawned = thread::Builder::new()
                    .name("declaration".into())
                    .stack_size(HELPER_STACK_SIZE)
                    .spawn_scoped(scope, move || {
                        let _alive = alive;
                        let _guard = FinishOnPanic(shared);
                        let mut pos = root.clone();
                        let mut worker = Worker::new(index, goal, banned, shared, search);
                        worker.run(EffectsPaused::new(&mut pos, true).0);
                        let wins = worker.solver.wins;
                        wins.contains_key(&root.key()).then_some(wins)
                    });
                match spawned {
                    Ok(worker) => workers.push(worker),
                    Err(_) => shared.retire(index),
                }
            }
            drop(alive);
            if workers.is_empty() {
                shared.finish(Finish::Interrupted);
            }
            control.supervise(finished, || {
                shared.finish(Finish::Interrupted);
            });
            for worker in workers {
                match worker.join() {
                    Ok(wins) => proven = proven.take().or(wins),
                    Err(panic) => std::panic::resume_unwind(panic),
                }
            }
        });
        let next_round = shared.next_round();
        // 期限と同時に証明できていれば、それを使うかは確かめる段階で決める。
        let finish = shared.finished().unwrap_or(Finish::Interrupted);
        (finish, proven.unwrap_or_default(), next_round)
    }
}

struct Check<'a> {
    root: &'a Position,
    banned: &'a [u64],
    max_moves: i32,
    threads: usize,
}

impl Check<'_> {
    fn run(
        &self,
        goal: Goal,
        wins: &KeyMap<Win>,
        control: &mut Control,
    ) -> Result<DeclarationResult, Failure> {
        if control.interrupted() {
            return Err(Failure::Interrupted);
        }
        let halt = AtomicBool::new(false);
        let verifier = Verifier::new(goal, self.banned, wins, &halt);
        let (alive, finished) = channel::<()>();
        let result = thread::scope(|scope| {
            let _guard = HaltOnPanic(&halt);
            let worker = thread::Builder::new()
                .name("declaration-verify".into())
                .stack_size(HELPER_STACK_SIZE)
                .spawn_scoped(scope, || {
                    let _alive = alive;
                    let plies = verifier.run(self.root, self.threads)?;
                    let end = self.root.game_ply() + i32::from(plies);
                    if self.max_moves > 0 && end > self.max_moves {
                        return Err(Failure::Broken);
                    }
                    let line = verifier.line(self.root);
                    Ok(DeclarationResult::Win { line, plies })
                });
            let Ok(worker) = worker else {
                return Err(Failure::Interrupted);
            };
            control.supervise(finished, || halt.store(true, Ordering::Relaxed));
            worker.join().unwrap_or_else(|panic| std::panic::resume_unwind(panic))
        });
        if control.interrupted() {
            return Err(Failure::Interrupted);
        }
        result
    }
}

/// 対局中に、手番側の宣言探索を始める価値がある局面か。
///
/// `score_cp` は手番側から見た前の読みの値。玉が敵陣に入り、駒と点数がほぼ足りていて、
/// 大きく優勢なときだけ真にする。
pub(crate) fn worth_searching(pos: &Position, rule: EnteringKingRule, score_cp: i32) -> bool {
    let side = pos.side_to_move();
    let Some(required) = pos.declaration_points_required(rule, side) else {
        return false;
    };
    let info = pos.entering_king_point_info(side);
    score_cp >= 1_500
        && info.king_in_enemy
        && info.enemy_zone_pieces >= 8
        && info.points + 5 >= required
        && !legal_moves(pos).is_empty()
}
