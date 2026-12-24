//! 作品の検証: 詰将棋のルール ([`ShortestMode::Tsume`](super::ShortestMode::Tsume)) の正解手順のほかに、
//! 攻め方の別の詰まし方 (余詰など) と、受け方の同じ手数の応手 (変同) があるかを調べる
//!
//! 正解手順を i 手進めた局面を P_i、正解手順の手数を L、P_i の残りの手数を d = L − i と書く。
//!
//! 攻め方の局面 P_i では、手順の手以外の王手 m ごとに、P_0..P_i のどれにも戻らずに詰むかを調べる
//! (戻って手順を指し直すのは別の詰まし方ではない)。
//! - 先に P_0..P_i を区別しない普通の探索で読む。詰まなければ、戻る手を除いても詰まない。その不詰は i に
//!   依らないので、置換表ごと次の局面に持ち越せる。
//! - 詰む m だけを、手順から外れた局面の探索 ([`OffMainLine`]) で読む。P_0..P_i に戻ったら不詰とし、P_i より
//!   先の局面に着いたら手順の残りを指すだけにする (手順に合流した詰み)。普通の探索の結果のうち、P_0..P_i を
//!   通らないと分かるものはそのまま使う。
//!
//! 受け方の局面 P_i では、無駄合いでなく、詰み手数がちょうど d − 1 で、攻め方が最短のどの詰まし方を選んでも
//! 持駒が余らない応手 (そのような応手が無ければ、余らせずに詰ませることもできる応手) を変同とする。
//!
//! 変同があると、作意と違う応手の手順が正解手順として渡されうる。攻め方が駒を余らせられる応手を避けた手順を
//! 作意とみなし、それに余詰があれば、変同の応手を選んだ手順も調べて、余詰の無い手順があればそちらを作意とみなす。

use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;

use super::pv::{PvBuffer, extract_pv};
use super::search::{
    Abort, Budget, NO_LEN_LIMIT, NodeArgs, Scratch, Searcher, ShortestTables, splitmix64_finalize,
};
use super::shortest::{Walker, hand_count, shortest_pv, walk_line};
use super::state::{MateState, NoAttackerKing};
use super::table::{MateTable, TableKey};
use super::{
    DfpnSolver, EffectsPaused, Instant, MateLimits, MateMode, RootState, ShortestMode, configure,
    is_mate_line, is_supported,
};
use crate::bitboard::between_bb;
use crate::position::Position;
use crate::types::{Color, Hand, Move, PieceType, Square};

/// 正解手順の攻め方の手の代わりに指しても詰む王手 ([`DfpnSolver::check_work`])
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Alternative {
    /// 手順上の位置 (0 始まりの添字。攻め方の手)
    pub ply: usize,
    /// 手順の手の代わりに指す王手
    pub mv: Move,
    pub kind: AlternativeKind,
    /// `mv` から始まる詰み手順 (手順に合流する詰みは、合流した後の手順を含む)
    pub line: Vec<Move>,
    /// `line` が、この王手からの最短の詰み手順と確かめたものか。`false` なら、余詰・迂回・手順前後のどれなのかは
    /// 最短の手順では変わりうる
    pub shortest: bool,
}

/// 別の詰まし方の種類
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum AlternativeKind {
    /// 余詰: 手順に合流せずに詰む (手順と同じ手数のものと、長いものがある)
    Cook,
    /// 迂回: 手順より長い手数を掛けて、手順の先の局面に合流する
    Detour,
    /// 手順前後: 手順と同じ手数で、手順の先の局面に合流する
    Transposition,
    /// 打ち場所・移動先の非限定: 同じ駒の行き先だけが違い、以後は手順と同じ手で、同じ手数で詰む。遠くから
    /// 王手し、手数の延びが合駒を取る分だけのものもここに入れる
    Placement,
    /// 成・不成の非限定: 成と不成だけが違い、以後は手順と同じ手で詰むか、手順に合流する。手順の成の代わりの
    /// 歩・角・飛の不成 (成より利きが狭いだけの手) は、手数が延びてもここに入れる
    Promotion,
    /// 最終手余詰: 手順の最後の手の代わりの王手で詰む
    FinalMove,
}

impl AlternativeKind {
    /// 作意とみなせる手順には無い種類か (余詰・迂回・手順前後)。ほかの種類は作品のキズとされる
    pub fn is_cook(self) -> bool {
        matches!(self, Self::Cook | Self::Detour | Self::Transposition)
    }
}

/// 受け方の応手で、正解手順と同じ手数で駒余りなしに詰む変化 (変同)
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SameLenReply {
    /// 手順上の位置 (0 始まりの添字。受け方の手)
    pub ply: usize,
    /// 手順の応手の代わりに指す応手
    pub reply: Move,
    /// `reply` から始まる、手順と同じ手数で駒余りなしに詰む手順
    pub line: Vec<Move>,
}

/// [`DfpnSolver::check_work`] の結果
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkCheck {
    /// 作意とみなして調べた手順 (`pv` か、変同の応手を選んだ同じ手数の手順)
    pub pv: Vec<Move>,
    /// 別の詰まし方 (手順の先頭から)
    pub alternatives: Vec<Alternative>,
    /// 変同 (手順の先頭から)
    pub same_len_replies: Vec<SameLenReply>,
    /// 手順の詰上りで攻め方の持駒が余る
    pub leftover: bool,
    /// 1 手あたりの予算か探索深さの上限で、調べきれなかった手 (手順上の位置, 王手か応手)。詰むことは分かっても、
    /// 非限定か余詰かが決まらない王手を含む
    pub unchecked: Vec<(usize, Move)>,
    /// 作意とみなす手順が決まったか。`false` なら、`alternatives` に余詰・迂回・手順前後があっても、変同の応手を
    /// 選べば無い手順があるかもしれない (試す手順の数の上限か制限に達したか、変同か分からない応手がある)
    pub settled: bool,
    /// 全体の制限 (ノード数・時間・停止) に達せずに最後まで調べたか。`false` ならほかの欄は途中までの結果
    pub complete: bool,
    /// 探索したノード数
    pub nodes: u64,
}

impl DfpnSolver {
    /// 詰将棋のルールの正解手順 `pv` を調べ、別の詰まし方 (余詰・迂回・手順前後・非限定・最終手余詰) と変同を返す。
    /// `pv` が `pos` からの詰み手順でなければ `None`。
    ///
    /// `pv` は [`ShortestMode::Tsume`] で最短と証明した手順 ([`super::MateResult::Mate`]) であること
    /// (手順上の局面の詰み手数を残りの手数とみなすので、最短でない手順では結果に意味が無い)。
    /// - 別の詰まし方は攻め方の手ごとに、手順以外の王手をすべて調べる。王手ごとに、最短の詰み手順の種類だけを
    ///   返す (手順に合流する最短の詰みのほかに、合流しない長い詰みがあっても区別しない)。最短と確かめきれなければ
    ///   見つけた手順の種類を返す ([`Alternative::shortest`])。変化 (手順以外の応手) の中の別の詰まし方は調べない。
    /// - 変同は受け方の応手ごとに調べる。詰上りで持駒が余る手順では、変同は調べない (駒余りの手順と手数の同じ
    ///   駒余りなしの応手があれば、正解手順はそちらになっている)。
    /// - `pv` を作意と決めつけない。`pv` の応手に、攻め方が同じ手数で持駒を余らせても詰ませられるものがあり、
    ///   余らせられない変同があれば、変同を選んだ手順を作意とみなす。その手順に余詰・迂回・手順前後があれば、
    ///   変同を選んだ手順も 32 本まで調べ、どれも無い手順が見つかればそれを作意とみなす。返すのは作意とみなした
    ///   手順 ([`WorkCheck::pv`]) の結果。攻め方の手は選び直さない (同じ手数の詰まし方が 2 通りあれば、`pv` でない
    ///   ほうが別の詰まし方になる)。
    ///
    /// 王手・応手 1 つにつき、読む段階 (詰むかの判定・手順の復元など) ごとに `nodes_per_move` ノードで打ち切り
    /// (0 は無制限)、`unchecked` に入れる。全体は `limits` と `stop` で打ち切る。
    /// 直前に同じ局面を解いた置換表を使い、別の局面を解いた後なら置換表を空にする。
    /// 無駄合いの定義 ([`DfpnSolver::set_recapturable_futile`]) は `pv` を求めたときと同じにしておく。
    pub fn check_work(
        &mut self,
        pos: &mut Position,
        pv: &[Move],
        limits: &MateLimits,
        nodes_per_move: u64,
        stop: &AtomicBool,
    ) -> Option<WorkCheck> {
        let start = Instant::now();
        if !is_supported(pos) || !is_mate_line(pos, pv, true) {
            return None;
        }
        let kingless = pos.pieces(pos.side_to_move(), PieceType::King).is_empty();
        // 置換表の確定値は、持駒の総数が同じ局面どうしでしか流用できない (証明駒・反証駒の比較の前提)
        if self.table_root != Some(pos.key()) {
            self.table.clear();
            self.table_root = Some(pos.key());
        }
        self.helper_scratch.resize_with(self.threads - 1, Scratch::new);
        self.table.set_concurrent(self.threads > 1);
        let mut pass = Pass {
            table: &self.table,
            scratch: &mut self.scratch,
            helper_scratch: &mut self.helper_scratch,
            tables: &self.shortest_tables,
            mode: self.mode,
            recapturable_futile: self.recapturable_futile,
            parallel_start: self.parallel_start,
            limits: *limits,
            per_move: if nodes_per_move == 0 {
                u64::MAX
            } else {
                nodes_per_move
            },
            start,
            stop,
            nodes: 0,
        };
        let paused = EffectsPaused::new(pos);
        let check = if kingless {
            pass.check_in_mode(&mut NoAttackerKing::new(paused.0.clone()), pv)
        } else {
            pass.check_in_mode(paused.0, pv)
        };
        self.table.set_concurrent(false);
        Some(check)
    }
}

/// 検証の間に作る探索器の材料と制限
struct Pass<'s> {
    table: &'s MateTable,
    scratch: &'s mut Scratch<Move>,
    helper_scratch: &'s mut [Scratch<Move>],
    tables: &'s ShortestTables,
    mode: MateMode,
    recapturable_futile: bool,
    parallel_start: u64,
    limits: MateLimits,
    per_move: u64,
    start: Instant,
    stop: &'s AtomicBool,
    /// これまでの探索器のノード数の合計
    nodes: u64,
}

/// 王手 1 つを調べた結果
enum Checked {
    /// 別の詰まし方ではない
    No,
    /// 予算か深さの上限で分からない
    Unknown,
    Mate(Alternative),
}

impl Pass<'_> {
    /// 制限の残りの中で動く探索器を作って `f` に渡す
    fn run<S: MateState<Mv = Move>, const PIECES: bool, T>(
        &mut self,
        attacker: Color,
        f: impl for<'a> FnOnce(&mut Searcher<'a, S, PIECES>, &'a ShortestTables) -> Result<T, Abort>,
    ) -> Result<T, Abort> {
        let node_limit = match self.limits.nodes {
            0 => 0,
            n if n <= self.nodes => return Err(Abort),
            n => n - self.nodes,
        };
        let mut quiet = |_| {};
        let budget = Budget {
            stop: self.stop,
            halt: None,
            cancel: None,
            shared_nodes: None,
            node_limit,
            time_limit_ms: self.limits.time_ms,
            start: self.start,
            progress: &mut quiet,
        };
        let mut searcher =
            Searcher::<S, PIECES>::new(self.table, &mut *self.scratch, attacker, budget);
        configure(&mut searcher, self.mode);
        searcher.count_recapturable_as_futile(self.recapturable_futile);
        searcher.set_helpers(&mut *self.helper_scratch, self.parallel_start);
        let result = f(&mut searcher, self.tables);
        self.nodes += searcher.nodes();
        result
    }

    fn check_in_mode<S: RootState>(&mut self, st: &mut S, pv: &[Move]) -> WorkCheck {
        match self.mode {
            MateMode::Speed => self.check::<S, false>(st, pv),
            MateMode::Power => self.check::<S, true>(st, pv),
        }
    }

    fn check<S: RootState, const PIECES: bool>(&mut self, st: &mut S, pv: &[Move]) -> WorkCheck {
        let mut draft = Draft::new(MainLine::new(st, pv));
        let result = self.examine_with_same_len_lines::<S, PIECES>(st, &mut draft);
        let Draft {
            line,
            mut alternatives,
            mut same_len_replies,
            mut unchecked,
            settled,
            ..
        } = draft;
        alternatives.sort_by_key(|a| a.ply);
        same_len_replies.sort_by_key(|r| r.ply);
        unchecked.sort_by_key(|&(ply, _)| ply);
        WorkCheck {
            leftover: line.ends_with_leftover(),
            pv: line.moves.clone(),
            alternatives,
            same_len_replies,
            unchecked,
            settled,
            complete: result.is_ok(),
            nodes: self.nodes,
        }
    }

    /// `draft` の手順を調べる。余詰があれば変同の応手を選んだ手順も調べ、余詰の無い手順があれば `draft` を差し替える
    /// (調べきれなかった王手のない手順を優先する)
    fn examine_with_same_len_lines<S: RootState, const PIECES: bool>(
        &mut self,
        st: &mut S,
        draft: &mut Draft,
    ) -> Result<(), Abort> {
        self.settle_replies::<S, PIECES>(st, draft)?;
        self.find_alternatives::<S, PIECES>(st, draft, true)?;
        if !draft.is_cooked() {
            draft.settled = true;
            return Ok(());
        }
        let mut lines = draft.same_len_lines(st);
        let mut all_known = !draft.may_miss_same_len_lines();
        let mut uncooked = None;
        for _ in 0..MAX_SAME_LEN_LINES {
            let Some(mut other) = lines.pop() else {
                break;
            };
            self.settle_replies::<S, PIECES>(st, &mut other)?;
            self.find_alternatives::<S, PIECES>(st, &mut other, true)?;
            if other.is_cooked() {
                lines.extend(other.same_len_lines(st));
                all_known &= !other.may_miss_same_len_lines();
            } else if other.unchecked.iter().any(|&(ply, _)| ply % 2 == 0) {
                uncooked.get_or_insert(other);
            } else {
                uncooked = Some(other);
                break;
            }
        }
        if let Some(other) = uncooked {
            *draft = other;
            draft.settled = true;
            return Ok(());
        }
        draft.settled = all_known && lines.is_empty();
        self.find_alternatives::<S, PIECES>(st, draft, false)
    }

    /// `draft` の手順の変同を探す。攻め方が駒を余らせられる応手を手順が選んでいて、余らせられない応手もあれば、
    /// その応手を選んだ手順に差し替える
    fn settle_replies<S: RootState, const PIECES: bool>(
        &mut self,
        st: &mut S,
        draft: &mut Draft,
    ) -> Result<(), Abort> {
        loop {
            self.find_same_len_replies::<S, PIECES>(st, draft)?;
            let better = draft.same_len_replies.iter().find(|r| Some(r.ply) == draft.cleaner_at);
            let Some(reply) = better.cloned() else {
                return Ok(());
            };
            *draft = Draft {
                forked: draft.forked,
                ..draft.taking(st, &reply)
            };
        }
    }

    /// `draft` の手順の、まだ調べていない攻め方の局面から別の詰まし方を探す。`until_cooked` なら、作意でないと
    /// 分かる別の詰まし方のある局面までで止める
    fn find_alternatives<S: RootState, const PIECES: bool>(
        &mut self,
        st: &mut S,
        draft: &mut Draft,
        until_cooked: bool,
    ) -> Result<(), Abort> {
        let line = Arc::clone(&draft.line);
        let mut at = 0;
        let mut result = Ok(());
        for (i, mv) in std::mem::take(&mut draft.recheck) {
            if result.is_err() {
                break;
            }
            walk_line(st, &line.moves, &mut at, i);
            result = self.check_alternative(st, &line, i, mv).map(|c| draft.record(i, mv, c));
        }
        while draft.next < line.moves.len()
            && result.is_ok()
            && !(until_cooked && draft.is_cooked())
        {
            walk_line(st, &line.moves, &mut at, draft.next);
            result = self.find_alternatives_at::<S, PIECES>(st, draft);
            draft.next += 2;
        }
        walk_line(st, &line.moves, &mut at, 0);
        result
    }

    /// `draft.next` 手進めた局面 `st` の別の詰まし方を探す
    fn find_alternatives_at<S: RootState, const PIECES: bool>(
        &mut self,
        st: &mut S,
        draft: &mut Draft,
    ) -> Result<(), Abort> {
        let (i, line, per_move) = (draft.next, Arc::clone(&draft.line), self.per_move);
        let mut checks = Vec::with_capacity(crate::movegen::MAX_MOVES);
        st.generate(true, &mut checks);
        self.run::<S, PIECES, _>(line.attacker, |searcher, _| {
            let mut aborted = Ok(());
            checks.retain(|&mv| {
                if mv == line.moves[i] || aborted.is_err() {
                    return false;
                }
                st.do_move(mv);
                let after = searcher.within(per_move, |s| {
                    s.search_shared(st, NodeArgs::unbounded(0, false, NO_LEN_LIMIT))
                });
                st.undo_move(mv);
                match after {
                    Ok(r) => !r.is_some_and(|r| r.is_disproven() && !r.limited),
                    Err(abort) => {
                        aborted = Err(abort);
                        false
                    }
                }
            });
            aborted
        })?;
        for &mv in &checks {
            let checked = self.check_alternative(st, &line, i, mv)?;
            draft.record(i, mv, checked);
        }
        Ok(())
    }

    /// 手順を `i` 手進めた局面 `st` から、`mv` で手順を外れて (`st` 以前の手順の局面に戻らずに) 詰むか
    fn check_alternative<S: RootState>(
        &mut self,
        st: &S,
        line: &Arc<MainLine>,
        i: usize,
        mv: Move,
    ) -> Result<Checked, Abort> {
        let per_move = self.per_move;
        let mut off = OffMainLine::new(st.clone(), Arc::clone(line), i, mv);
        let root = NodeArgs::unbounded(0, true, NO_LEN_LIMIT);
        let mut last_line = None;
        let proof = self.run::<_, false, _>(line.attacker, |searcher, tables| {
            let Some(r) = searcher.within(per_move, |s| s.search_shared(&mut off, root))? else {
                return Ok(None);
            };
            if !r.is_proven() {
                return Ok((!r.limited).then_some((false, None)));
            }
            let shortest = searcher.within(per_move, |s| {
                shortest_pv(s, &mut off, tables, ShortestMode::Tsume, &mut |_, pv, _| {
                    last_line = Some(pv.to_vec());
                })
            })?;
            Ok(Some((true, shortest.flatten())))
        })?;
        let shortest_line = match proof {
            None => return Ok(Checked::Unknown),
            Some((false, _)) => return Ok(Checked::No),
            Some((true, shortest_line)) => shortest_line,
        };
        let shortest = shortest_line.is_some();
        let mut found = shortest_line.or(last_line);
        if found.is_none() {
            // 正解手順の途中の手順も無ければ、詰みの証明から手順を作る
            found = self.run::<_, false, _>(line.attacker, |searcher, _| {
                let extracted = searcher.within(per_move, |s| {
                    let r = s.search_shared(&mut off, root)?;
                    let mut buffer = PvBuffer::new(0, 0);
                    let ok = r.is_proven() && extract_pv(s, &mut off, r.mate_len, &mut buffer)?;
                    Ok(ok.then_some(buffer.line))
                })?;
                Ok(extracted.flatten())
            })?;
        }
        let Some(found) = found.filter(|l| is_mate_line(&mut st.position().clone(), l, true))
        else {
            return Ok(Checked::Unknown);
        };
        let joins = off.joins(&found);
        let kind = classify(st.position(), &line.moves, i, &found, shortest, joins);
        Ok(kind.map_or(Checked::Unknown, |kind| {
            Checked::Mate(Alternative {
                ply: i,
                mv,
                kind,
                line: found,
                shortest,
            })
        }))
    }

    /// `draft` の手順の、まだ調べていない受け方の局面の変同を探す
    fn find_same_len_replies<S: RootState, const PIECES: bool>(
        &mut self,
        st: &mut S,
        draft: &mut Draft,
    ) -> Result<(), Abort> {
        let line = Arc::clone(&draft.line);
        if line.ends_with_leftover() {
            return Ok(());
        }
        let per_move = self.per_move;
        let mut at = 0;
        let result = self.run::<S, PIECES, _>(line.attacker, |searcher, tables| {
            searcher.enable_shortest(true, tables);
            let mut finder = SameLenFinder {
                clean: AlwaysClean::default(),
                walker: Walker::new(true),
            };
            let mut replies = Vec::with_capacity(crate::movegen::MAX_MOVES);
            // 短く詰まないことは局面ごとに覚えるので、手順の先の局面から調べる
            for i in (draft.branch..line.moves.len()).filter(|i| i % 2 == 1).rev() {
                walk_line(st, &line.moves, &mut at, i);
                let d = (line.moves.len() - i) as u16;
                let main = line.moves[i];
                let main_clean = searcher
                    .within(per_move, |s| finder.clean.after_reply(s, st, main, d, 0))?
                    .flatten();
                if main_clean.is_none() {
                    draft.unchecked.push((i, main));
                }
                replies.clear();
                st.generate(false, &mut replies);
                replies.retain(|&r| r != main);
                let known = draft.same_len_replies.len();
                // 手順の応手でも攻め方が駒を余らせられるなら、余らせられない応手が手順より優先で、それが無ければ
                // 余らせずに詰ませることもできる応手が手順と同じ扱いになる
                for always in [true, false] {
                    if !always
                        && (main_clean != Some(false) || draft.same_len_replies.len() > known)
                    {
                        break;
                    }
                    for &reply in &replies {
                        if draft.unchecked.contains(&(i, reply)) {
                            continue;
                        }
                        let found = searcher
                            .within(per_move, |s| finder.line_after(s, st, reply, d, always))?;
                        match found.flatten() {
                            Some(Some(line)) => {
                                draft.same_len_replies.push(SameLenReply {
                                    ply: i,
                                    reply,
                                    line,
                                });
                            }
                            Some(None) => {}
                            None => draft.unchecked.push((i, reply)),
                        }
                    }
                    if always && main_clean == Some(false) && draft.same_len_replies.len() > known {
                        draft.cleaner_at = Some(i);
                    }
                }
            }
            Ok(())
        });
        walk_line(st, &line.moves, &mut at, 0);
        result
    }
}

/// 変同の応手を探す
struct SameLenFinder {
    clean: AlwaysClean,
    walker: Walker<Move>,
}

impl SameLenFinder {
    /// 詰み手数 `d` の受け方の局面 `st` で、応手 `reply` の後もちょうど `d` 手目に詰むなら、`reply` からの
    /// 駒余りの無い詰み手順。`always` なら、攻め方が駒を余らせて詰ませられる応手は除く。
    /// 確かめきれなければ `None`
    fn line_after<S: MateState<Mv = Move>, const PIECES: bool>(
        &mut self,
        searcher: &mut Searcher<'_, S, PIECES>,
        st: &mut S,
        reply: Move,
        d: u16,
        always: bool,
    ) -> Result<Option<Option<Vec<Move>>>, Abort> {
        let candidate = if always {
            self.clean.after_reply(searcher, st, reply, d, 0)?
        } else {
            AlwaysClean::is_longest(searcher, st, reply, d, 0)?
        };
        if candidate != Some(true) {
            return Ok(candidate.map(|_| None));
        }
        st.do_move(reply);
        let rest = self.walker.line(searcher, st, d - 1);
        st.undo_move(reply);
        // 最短と確かめた手順でなければ、手順と同じ手数か分からない
        let Some((mut line, true)) = rest? else {
            return Ok(None);
        };
        line.insert(0, reply);
        let mut at = 0;
        walk_line(st, &line, &mut at, line.len());
        let clean = st.table_key(searcher.attacker()).hand == Hand::EMPTY;
        walk_line(st, &line, &mut at, 0);
        Ok(Some(clean.then_some(line)))
    }
}

/// 余詰のある手順の代わりに調べる、変同の応手を選んだ手順の数の上限
const MAX_SAME_LEN_LINES: usize = 32;

/// 作意の候補の手順と、そこまでに調べた結果
struct Draft {
    line: Arc<MainLine>,
    /// この手数より前の結果は、同じ手順をここまで進む別の候補から引き継いだ
    branch: usize,
    /// この手数までの変同は、この候補を作った側で調べる
    forked: usize,
    /// 次に別の詰まし方を探す攻め方の局面の手数
    next: usize,
    /// `next` より前の別の詰まし方のうち、別の候補で見つけたもの。種類はその先の手順で変わるので調べ直す
    recheck: Vec<(usize, Move)>,
    alternatives: Vec<Alternative>,
    same_len_replies: Vec<SameLenReply>,
    /// 手順の応手では攻め方が駒を余らせられるが、`same_len_replies` の応手なら余らせられない最初の手数
    cleaner_at: Option<usize>,
    unchecked: Vec<(usize, Move)>,
    /// [`WorkCheck::settled`]
    settled: bool,
}

impl Draft {
    fn new(line: MainLine) -> Self {
        Self {
            line: Arc::new(line),
            branch: 0,
            forked: 0,
            next: 0,
            recheck: Vec::new(),
            alternatives: Vec::new(),
            same_len_replies: Vec::new(),
            cleaner_at: None,
            unchecked: Vec::new(),
            settled: false,
        }
    }

    fn record(&mut self, ply: usize, mv: Move, checked: Checked) {
        match checked {
            Checked::No => {}
            Checked::Unknown => self.unchecked.push((ply, mv)),
            Checked::Mate(alternative) => self.alternatives.push(alternative),
        }
    }

    /// 手順が作意でないと分かる別の詰まし方
    fn cooks(&self) -> impl Iterator<Item = &Alternative> {
        self.alternatives.iter().filter(|a| a.kind.is_cook())
    }

    fn is_cooked(&self) -> bool {
        self.cooks().next().is_some()
    }

    /// `ply` 手目の応手を変えた手順に、今の余詰の無いものがありうるか。応手より前の余詰は、その先の手順しだいで
    /// 非限定になるものだけが消えうる
    fn may_avoid_cooks(&self, ply: usize) -> bool {
        ply > self.forked
            && self
                .cooks()
                .all(|a| ply < a.ply || varies_one_choice(self.line.moves[a.ply], a.mv))
    }

    /// 余詰の無いことがありうる、変同の応手を選んだ手順。手順の先で分かれるものを後ろに置く。`st` は根の局面
    fn same_len_lines<S: RootState>(&self, st: &mut S) -> Vec<Draft> {
        let mut replies: Vec<&SameLenReply> =
            self.same_len_replies.iter().filter(|r| self.may_avoid_cooks(r.ply)).collect();
        replies.sort_by_key(|r| r.ply);
        replies.into_iter().map(|r| self.taking(st, r)).collect()
    }

    /// 変同か分からない応手があって、`same_len_lines` が足りないかもしれないか
    fn may_miss_same_len_lines(&self) -> bool {
        self.unchecked.iter().any(|&(ply, _)| ply % 2 == 1 && self.may_avoid_cooks(ply))
    }

    /// 変同の応手 `r` を選んだ手順。`r` より前の結果を引き継ぐ。`st` は根の局面
    fn taking<S: RootState>(&self, st: &mut S, r: &SameLenReply) -> Draft {
        let before = |ply: usize| ply < r.ply;
        let pv = [&self.line.moves[..r.ply], &r.line].concat();
        let found = self.alternatives.iter().map(|a| (a.ply, a.mv));
        Draft {
            branch: r.ply,
            forked: r.ply,
            next: self.next.min(r.ply + 1),
            recheck: self
                .recheck
                .iter()
                .copied()
                .chain(found)
                .filter(|&(ply, _)| before(ply))
                .collect(),
            same_len_replies: self
                .same_len_replies
                .iter()
                .filter(|r| before(r.ply))
                .cloned()
                .collect(),
            unchecked: self.unchecked.iter().filter(|&&(ply, _)| before(ply)).copied().collect(),
            ..Draft::new(MainLine::new(st, &pv))
        }
    }
}

/// 同じ駒を動かすか打つ手で、行き先と成・不成の片方だけが違うか
fn varies_one_choice(a: Move, b: Move) -> bool {
    let same_piece = if a.is_drop() {
        b.is_drop() && a.drop_piece_type() == b.drop_piece_type()
    } else {
        !b.is_drop() && a.from() == b.from()
    };
    same_piece && (a.to() == b.to() || a.is_promote() == b.is_promote())
}

/// 別の詰まし方の種類を決める。`pos` は正解手順 `pv` を `i` 手進めた局面、`line` はそこからの別の詰み手順、
/// `shortest` は `line` が最短と確かめたものか、`joins` は合流 ([`OffMainLine::joins`])。
/// 非限定かどうかが最短の手順でないと決まらず、`line` が最短か分からなければ `None`
fn classify(
    pos: &Position,
    pv: &[Move],
    i: usize,
    line: &[Move],
    shortest: bool,
    joins: Option<(usize, usize)>,
) -> Option<AlternativeKind> {
    let (main, mv) = (pv[i], line[0]);
    let d = pv.len() - i;
    if d == 1 {
        return Some(AlternativeKind::FinalMove);
    }
    let otherwise = match joins {
        Some((played, k)) if i + played > k => AlternativeKind::Detour,
        Some(_) => AlternativeKind::Transposition,
        None => AlternativeKind::Cook,
    };
    if !varies_one_choice(main, mv) {
        return Some(otherwise);
    }
    if main.to() == mv.to() {
        // 歩・角・飛の不成は成の利きに含まれる
        let narrower = main.is_promote()
            && matches!(
                pos.piece_on(mv.from()).piece_type(),
                PieceType::Pawn | PieceType::Bishop | PieceType::Rook
            );
        let same_len = shortest && line.len() == d;
        if narrower || same_len && (joins.is_some() || follows_main_line(pos, &pv[i..], mv)) {
            return Some(AlternativeKind::Promotion);
        }
    } else if shortest {
        let king = pos.king_square(!pos.side_to_move());
        // 遠くからの王手では、合駒を取った分だけ手数が延びうる
        let longest = d + 2 * captured_interpositions(line, king);
        let closes_in = joins.is_some_and(|(played, k)| {
            let len = played + (pv.len() - k);
            d < len && len <= longest
        });
        if closes_in || line.len() <= longest && follows_main_line(pos, &pv[i..], mv) {
            return Some(AlternativeKind::Placement);
        }
    }
    shortest.then_some(otherwise)
}

/// 詰み手順 `line` の最初の王手の後に、玉 `king` との間の合駒を王手した駒で取ることを続けた回数
fn captured_interpositions(line: &[Move], king: Square) -> usize {
    let mut at = line[0].to();
    line[1..]
        .as_chunks::<2>()
        .0
        .iter()
        .take_while(|&&[reply, capture]| {
            let taken = between_bb(king, at).contains(reply.to())
                && !capture.is_drop()
                && capture.from() == at
                && capture.to() == reply.to();
            at = capture.to();
            taken
        })
        .count()
}

/// 手順 `rest` (局面 `pos` から) の最初の手を、同じ駒を別の升に置く (か成・不成を変える) 手 `mv` に替えても、
/// 以後の手順をそのまま指して詰むか。`mv` で置いた駒を後で動かす手は、その升から動かす
fn follows_main_line(pos: &Position, rest: &[Move], mv: Move) -> bool {
    let (from, to) = (rest[0].to(), mv.to());
    let mut moves = Vec::with_capacity(rest.len());
    moves.push(mv);
    let mut placed = from != to;
    for (j, &m) in rest.iter().enumerate().skip(1) {
        if placed && !m.is_drop() && j % 2 == 0 && m.from() == from {
            moves.push(Move::new_move(to, m.to(), m.is_promote()));
            placed = false;
        } else {
            moves.push(m);
        }
        // どちらかの升の駒だけが取られるなら、同じ手を指しても違う局面になる
        if placed && (m.to() == from || m.to() == to) {
            return false;
        }
    }
    is_mate_line(&mut pos.clone(), &moves, true)
}

/// 攻め方がどの最短の王手を選んでも、受け方が最長の応手の中から選べば詰上りの持駒が余らないか。
/// 攻め方が駒を余らせる手順を選べる応手は駒余りの変化として割り切れるので、余らせられない応手があればそちらが作意になる
#[derive(Default)]
struct AlwaysClean {
    /// (局面のキー, 詰み手数) ごとの結果
    memo: HashMap<(u64, u16), bool>,
}

impl AlwaysClean {
    /// 詰み手数 `d` の受け方の局面 `st` で、応手 `reply` が無駄合いでなく、詰み手数がちょうど d − 1 で、その先で
    /// 持駒が余らないか。確かめきれなければ `None`。`ply` は調べ始めた局面からの手数
    fn after_reply<S: MateState<Mv = Move>, const PIECES: bool>(
        &mut self,
        searcher: &mut Searcher<'_, S, PIECES>,
        st: &mut S,
        reply: Move,
        d: u16,
        ply: usize,
    ) -> Result<Option<bool>, Abort> {
        if hand_count(st.table_key(searcher.attacker()).hand) > u32::from(d / 2) {
            return Ok(Some(false));
        }
        let longest = Self::is_longest(searcher, st, reply, d, ply)?;
        if longest == Some(false) {
            return Ok(longest);
        }
        st.do_move(reply);
        let clean = self.attack(searcher, st, d - 1, ply + 1);
        st.undo_move(reply);
        Ok(match clean? {
            Some(true) => longest,
            clean => clean,
        })
    }

    /// 詰み手数 `d` の受け方の局面 `st` で、応手 `reply` が無駄合いでなく、詰み手数がちょうど d − 1 か。
    /// 深さの上限で確かめきれなければ `None`
    fn is_longest<S: MateState<Mv = Move>, const PIECES: bool>(
        searcher: &mut Searcher<'_, S, PIECES>,
        st: &mut S,
        reply: Move,
        d: u16,
        ply: usize,
    ) -> Result<Option<bool>, Abort> {
        let mut exact = true;
        // 無駄合いの判定は別の局面を最短手数まで解くので、短く詰む応手を先に除く
        if d >= 4 {
            st.do_move(reply);
            let short = searcher.below_plies(ply + 1, |s| {
                s.search(st, NodeArgs::unbounded(0, true, d - 3), &mut 0)
            });
            st.undo_move(reply);
            let short = short?;
            if short.is_proven() {
                return Ok(Some(false));
            }
            exact &= !short.depth_limited;
        }
        if st.is_drop(reply) {
            let mut depth_limited = false;
            let futile = searcher.below_plies(ply + 1, |s| {
                s.classify_futile_drop(st, reply, d, &mut depth_limited)
            })?;
            if futile.is_some() {
                return Ok(Some(false));
            }
            exact &= !depth_limited;
        }
        Ok(exact.then_some(true))
    }

    /// 詰み手数 `d` の攻め方の局面で、どの最短の王手を選んでも持駒が余らないか
    fn attack<S: MateState<Mv = Move>, const PIECES: bool>(
        &mut self,
        searcher: &mut Searcher<'_, S, PIECES>,
        st: &mut S,
        d: u16,
        ply: usize,
    ) -> Result<Option<bool>, Abort> {
        // 攻め方は 1 手で持駒を高々 1 枚しか減らせない
        if hand_count(st.table_key(searcher.attacker()).hand) > u32::from(d.div_ceil(2)) {
            return Ok(Some(false));
        }
        let key = (st.key(), d);
        if let Some(&clean) = self.memo.get(&key) {
            return Ok(Some(clean));
        }
        let mut checks = Vec::new();
        st.generate(true, &mut checks);
        let mut result = Some(true);
        for mv in checks {
            st.do_move(mv);
            let clean = searcher
                .below_plies(ply + 1, |s| {
                    s.search(st, NodeArgs::unbounded(0, false, d - 1), &mut 0)
                })
                .and_then(|r| {
                    if r.is_proven() {
                        self.defense(searcher, st, d - 1, ply + 1)
                    } else {
                        Ok((!r.depth_limited).then_some(true))
                    }
                });
            st.undo_move(mv);
            match clean? {
                Some(true) => {}
                Some(false) => {
                    result = Some(false);
                    break;
                }
                None => result = None,
            }
        }
        if let Some(clean) = result {
            self.memo.insert(key, clean);
        }
        Ok(result)
    }

    /// 詰み手数 `d` の受け方の局面で、持駒が余らない最長の応手があるか
    fn defense<S: MateState<Mv = Move>, const PIECES: bool>(
        &mut self,
        searcher: &mut Searcher<'_, S, PIECES>,
        st: &mut S,
        d: u16,
        ply: usize,
    ) -> Result<Option<bool>, Abort> {
        let hand = st.table_key(searcher.attacker()).hand;
        if d == 0 {
            return Ok(Some(hand == Hand::EMPTY));
        }
        if hand_count(hand) > u32::from(d / 2) {
            return Ok(Some(false));
        }
        let key = (st.key(), d);
        if let Some(&clean) = self.memo.get(&key) {
            return Ok(Some(clean));
        }
        let mut replies = Vec::new();
        st.generate(false, &mut replies);
        let mut result = Some(false);
        for reply in replies {
            match self.after_reply(searcher, st, reply, d, ply)? {
                Some(true) => {
                    result = Some(true);
                    break;
                }
                Some(false) => {}
                None => result = None,
            }
        }
        if let Some(clean) = result {
            self.memo.insert(key, clean);
        }
        Ok(result)
    }
}

/// 正解手順と、手順上の局面 P_0..P_L
struct MainLine {
    moves: Vec<Move>,
    keys: Vec<TableKey>,
    /// 盤面のキーごとの手順上の手数 (小さい順)
    by_board: HashMap<u64, Vec<usize>>,
    attacker: Color,
}

impl MainLine {
    /// `pv` は局面 `st` (攻め方の手番) からの合法な手順
    fn new<S: RootState>(st: &mut S, pv: &[Move]) -> Self {
        let attacker = st.position().side_to_move();
        let mut keys = vec![st.table_key(attacker)];
        let mut moves = Vec::with_capacity(pv.len());
        for &mv in pv {
            // 生成した手と比べられるよう、駒情報を付けた形にそろえる
            let mv = st.position().to_move(mv).unwrap_or(mv);
            st.do_move(mv);
            moves.push(mv);
            keys.push(st.table_key(attacker));
        }
        for &mv in moves.iter().rev() {
            st.undo_move(mv);
        }
        let mut by_board = HashMap::new();
        for (k, key) in keys.iter().enumerate() {
            by_board.entry(key.board).or_insert_with(Vec::new).push(k);
        }
        Self {
            moves,
            keys,
            by_board,
            attacker,
        }
    }
}

impl MainLine {
    /// 詰上りで攻め方の持駒が余るか
    fn ends_with_leftover(&self) -> bool {
        self.keys.last().is_some_and(|end| end.hand != Hand::EMPTY)
    }

    /// 局面 `key` と同じ手順上の局面の手数
    fn find(&self, key: TableKey) -> Option<usize> {
        let plies = self.by_board.get(&key.board)?;
        plies.iter().copied().find(|&k| self.keys[k].hand == key.hand)
    }

    /// 局面 `key` と盤面が同じで、攻め方の持駒が `key` 以下の手順上の局面のうち、`from` 手目以降で最も先の手数
    fn find_dominated(&self, key: TableKey, from: usize) -> Option<usize> {
        let plies = self.by_board.get(&key.board)?;
        plies
            .iter()
            .rev()
            .copied()
            .find(|&k| k >= from && key.hand.is_superior_or_equal(self.keys[k].hand))
    }
}

/// 手順を `branch` 手進めた局面 P_i から、王手 `first` で手順を外れた局面。`MateState` として、次の規則の詰みを表す:
/// - 根 (P_i) で指せる手は `first` だけ。
/// - P_0..P_i に戻ったら攻め方の負け (手順を指し直すのは別の詰まし方ではない)。
/// - P_i より先の局面に着いたら、手順の残りだけを指す (その局面は残りの手数で詰むと分かっている)。
///
/// 値が通常の局面の値と混ざらないよう、鍵に手順と `branch` ごとの `salt` を混ぜる。証明駒・反証駒は、手順の局面への
/// 反復を負けとするこの規則では持駒違いの局面に流用できないので、`PIECES` でない探索でだけ使う。
/// 通常の局面の確定値のうち、この規則でも成り立つものは使う (`plain_after`)。
#[derive(Clone)]
struct OffMainLine<S> {
    st: S,
    line: Arc<MainLine>,
    branch: usize,
    first: Move,
    /// 根から指した手数
    played: usize,
    salt: u64,
}

impl<S: RootState> OffMainLine<S> {
    /// `st` は `line` を `branch` 手進めた局面
    fn new(st: S, line: Arc<MainLine>, branch: usize, first: Move) -> Self {
        let salt = line
            .keys
            .iter()
            .fold(splitmix64_finalize(branch as u64 + 1), |h, k| splitmix64_finalize(h ^ k.key));
        Self {
            st,
            line,
            branch,
            first,
            played: 0,
            salt,
        }
    }

    /// 現局面と同じ手順上の局面の手数
    fn on_line(&self) -> Option<usize> {
        self.line.find(self.st.table_key(self.line.attacker))
    }

    /// 根からの手順 `moves` が `branch` より先の手順の局面に合流するなら、(根からの手数, 合流した局面の手順上の手数)。
    /// 盤面が同じで攻め方の持駒が手順より多い局面も合流とする
    fn joins(&mut self, moves: &[Move]) -> Option<(usize, usize)> {
        let mut at = 0;
        let mut joined = None;
        while at < moves.len() && joined.is_none() {
            let next = at + 1;
            walk_line(self, moves, &mut at, next);
            let here = self.st.table_key(self.line.attacker);
            joined = self.line.find_dominated(here, self.branch + 1).map(|k| (at, k));
        }
        walk_line(self, moves, &mut at, 0);
        joined
    }

    /// 根の鍵に混ぜる値。根は `first` しか指せないので、P_i に戻った局面や `first` の違う根と区別する
    fn root_salt(&self) -> u64 {
        if self.played == 0 {
            splitmix64_finalize(u64::from(self.first.raw()) + 1)
        } else {
            0
        }
    }
}

impl<S: RootState> RootState for OffMainLine<S> {
    fn position(&self) -> &Position {
        self.st.position()
    }
}

impl<S: RootState> MateState for OffMainLine<S> {
    type Mv = Move;

    fn key(&self) -> u64 {
        self.st.key() ^ self.salt ^ self.root_salt()
    }

    fn table_key(&self, attacker: Color) -> TableKey {
        let key = self.st.table_key(attacker);
        TableKey {
            key: key.key ^ self.salt ^ self.root_salt(),
            ..key
        }
    }

    fn key_after(&self, m: Move) -> u64 {
        self.st.key_after(m) ^ self.salt
    }

    fn table_key_after(&self, m: Move, attacker: Color) -> TableKey {
        let key = self.st.table_key_after(m, attacker);
        TableKey {
            key: key.key ^ self.salt,
            ..key
        }
    }

    fn generate(&self, or_node: bool, out: &mut Vec<Move>) {
        if self.played == 0 {
            out.push(self.first);
            return;
        }
        let Some(k) = self.on_line() else {
            self.st.generate(or_node, out);
            return;
        };
        // 攻め方に手が無ければ不詰、受け方に手が無ければ詰み (手順の最後の局面)。P_i までの受け方の局面は、
        // 手順の応手で P_i までの攻め方の局面に進むので不詰になる
        if !(or_node && k <= self.branch) {
            out.extend(self.line.moves.get(k));
        }
    }

    fn delay_key(&self, m: Move, or_node: bool) -> Option<(u16, u8)> {
        self.st.delay_key(m, or_node)
    }

    fn hand_before(&self, m: Move, after: Hand) -> Hand {
        self.st.hand_before(m, after)
    }

    fn proof_hand_for_evasions(&self, proof: Hand, attacker: Color) -> Hand {
        self.st.proof_hand_for_evasions(proof, attacker)
    }

    fn disproof_hand_for_checks(&self, disproof: Hand, attacker: Color) -> Hand {
        self.st.disproof_hand_for_checks(disproof, attacker)
    }

    fn disproof_hand_for_escape(&self, m: Move, disproof: Hand, attacker: Color) -> Hand {
        self.st.disproof_hand_for_escape(m, disproof, attacker)
    }

    fn mate_1ply(&mut self) -> Option<Move> {
        if self.played == 0 || self.on_line().is_some() {
            return None;
        }
        self.st.mate_1ply()
    }

    fn initial_pn_dn(&self, m: Move, or_node: bool) -> (u32, u32) {
        self.st.initial_pn_dn(m, or_node)
    }

    fn mate_1ply_with_proof(&mut self) -> Option<(Move, Hand)> {
        if self.played == 0 || self.on_line().is_some() {
            return None;
        }
        self.st.mate_1ply_with_proof()
    }

    fn is_drop(&self, m: Move) -> bool {
        self.st.is_drop(m)
    }

    fn move_key(&self, m: Move) -> u64 {
        self.st.move_key(m)
    }

    fn interposition_captures(&self, drop: Move, out: &mut Vec<Move>) {
        self.st.interposition_captures(drop, out);
    }

    fn can_recapture(&self, drop: Move) -> bool {
        self.st.can_recapture(drop)
    }

    fn captured_piece_returned_into(&self, attacker: Color, out: &mut Option<Self>) -> bool {
        let mut inner = out.take().map(|o| o.st);
        let built = self.st.captured_piece_returned_into(attacker, &mut inner);
        *out = inner.map(|st| Self {
            st,
            line: Arc::clone(&self.line),
            ..*self
        });
        built
    }

    const HAS_PLAIN: bool = true;

    /// 詰み手数 l の局面から最短で詰ます手順は、詰み手数が l より小さい局面だけを通る。P_i から c 手目の局面が
    /// l 手以内に詰むとき、その詰みが P_k (k ≤ i、詰み手数 L − k ≥ d) を通るには、P_k に戻るまでの手数の分だけ
    /// l が d より大きくなければならない。同じ局面に戻るには 4 手以上かかるので、l ≤ d − 1 か、c < 4 で
    /// l + c ≤ d + 2 なら通らない
    fn plain_after(&self, m: Move, attacker: Color) -> Option<(TableKey, u16)> {
        let key = self.st.table_key_after(m, attacker);
        if self.line.find(key).is_some() {
            return None;
        }
        let d = self.line.moves.len() - self.branch;
        let c = self.played + 1;
        Some((key, (d + 2).saturating_sub(c).max(d - 1) as u16))
    }

    fn do_move(&mut self, m: Move) {
        self.st.do_move(m);
        self.played += 1;
    }

    fn undo_move(&mut self, m: Move) {
        self.st.undo_move(m);
        self.played -= 1;
    }
}
