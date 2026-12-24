//! 最短手順モード: 詰将棋のルールでの正解手順 ([`ShortestMode::Tsume`]) と、すべての応手を数える最短手順
//! ([`ShortestMode::All`]。下の 1・2 だけを使い、無駄合いの判定をせず駒余りも比べない)
//!
//! 正解手順の定義:
//! 1. 攻め方は王手を続け、最短の手数で詰ます。
//! 2. 受け方は最も長く逃れる応手を選ぶ。
//! 3. 無駄合いは受け方の手として数えない。無駄合いは、合駒を取った駒を受け方が取り返せず、取った駒を
//!    受け方に戻した局面の詰み手数が駒打ち以外の応手で逃れたときの詰み手数以下の合駒
//!    (`Searcher::futile_drop`。取り返せないことを条件にしない定義も選べる)。
//!    無駄合いは受け方の局面の詰み手数を決めないので、手順の受け方の手は無駄合いでない応手から選べる。
//! 4. 受け方の応手で手数が同じなら、詰上りで攻め方に持駒が余らない方を選ぶ。
//!
//! 局面の最短の詰み手数 (Tsume では無駄合いを数えない) を「詰み手数」と呼ぶ。
//! - 根の詰み手数: 判定で証明した手数 L から、上限を L − 2 にして証明し直すことを、証明できなくなるまで
//!   繰り返す。上限付きの探索は無駄合いを手数に数えず、上限だけに依存する不詰を覚えておく
//!   (`Searcher::enable_shortest`)。置換表の詰みの手数は証明の長さ (詰み手数の上限) なので、
//!   上限付きの探索は上限を超える詰みを使わない。Tsume では作意推定の手順の長さを先に上限にする
//!   (`tsume_len`)。
//! - 手順: 詰み手数 d の局面で、攻め方は d − 1 手以内に詰む王手 (詰み手数はちょうど d − 1)、受け方は
//!   無駄合い (上限 d で判定) でない応手のうち d − 3 手以内に詰まないもの (ちょうど d − 1) から選ぶ。
//!
//! 4 の「持駒が余らない」は、攻め方も受け方も上の候補から選ぶ手順のうち、詰上りで攻め方の持駒が
//! 空になるものがあるかで決める (攻め方も余らない手順を選ぶ)。この探索の制限の中で、余らない手順が
//! 無いと分かるまで候補を調べる (攻め方の持駒が残りの攻め方の手数より多ければ必ず余るので調べない)。
//!
//! 「詰まない」「無駄合いでない」の結論が探索深さの上限で打ち切ったものなら、短い詰みや無駄合いを
//! 見落としうる。そうした結論に頼った手順は正解手順と確かめたことにせず、根から詰むことだけを知らせる。

use std::collections::HashMap;

use super::search::{Abort, NO_LEN_LIMIT, NodeArgs, Searcher, ShortestTables};
use super::state::MateState;
use super::{MateLineKind, ShortestMode, estimate};
use crate::types::{Color, Hand, PieceType};

// テストの局面は小さいので、予算を小さくして打ち切った後の道も通す

/// 詰将棋のルールの手数を求める前に、すべての応手を数える手数を縮める証明 1 回あたりのノード数の予算。
/// 縮められる証明の多くはこの予算に収まり、探索量は縮められないことの確認に偏りやすいので予算を抑え、
/// 残りは推定と後の段で縮める
const ALL_STEP_BUDGET: u64 = if cfg!(test) { 30 } else { 2_000_000 };

/// 推定した手数 − 2 では詰まないことを、根で直接読み切る予算。
/// 根で読み切れる局面の多くは数千ノードで済み、読み切れない局面では根の試行に使ったノードの多くが無駄になる
const ROOT_DISPROOF_BUDGET: u64 = if cfg!(test) { 1 } else { 1_000_000 };

/// 途中で分かった手順の受け口。手順の種類・手順・`searcher` のそこまでのノード数を渡す
type OnLine<'f, M> = dyn FnMut(MateLineKind, &[M], u64) + 'f;

/// 根 (攻め方の手番、詰みを証明して置換表に残っている) の正解手順を求める。
/// 探索の結果が食い違って手順を作れなければ `None`。手順を作れても、深さの上限で打ち切った読みに頼って
/// 正解手順と確かめられなければ、手順を `MateLineKind::Bounded` で知らせて `None`。
/// 局面は呼び出し前の状態に戻して返る。
pub(super) fn shortest_pv<'a, S: MateState + Clone + Send, const PIECES: bool>(
    searcher: &mut Searcher<'a, S, PIECES>,
    st: &mut S,
    tables: &'a ShortestTables,
    mode: ShortestMode,
    on_line: &mut OnLine<'_, S::Mv>,
) -> Result<Option<Vec<S::Mv>>, Abort> {
    // 無駄合いを数えない手数は、すべての応手を数える手数以下。先に無駄合いの判定の要らない数え方で
    // 縮めておくと、無駄合いの判定 (別の局面を解く) をする上限付きの探索が減る
    searcher.enable_shortest(false, tables);
    // 証明は置換表に残っているので、読み直すと証明した手数が分かる
    let root = searcher.search(st, NodeArgs::unbounded(0, true, NO_LEN_LIMIT), &mut 0)?;
    if !root.is_proven() {
        return Ok(None);
    }
    let tsume = mode == ShortestMode::Tsume;
    let shortest = if tsume {
        tsume_len(searcher, st, tables, root.mate_len, on_line)?
    } else {
        descend(searcher, st, root.mate_len)?
    };
    let len = shortest.len;

    let Some((pv, exact)) = Walker::new(tsume).line(searcher, st, len)? else {
        return Ok(None);
    };
    if shortest.exact && exact {
        Ok(Some(pv))
    } else {
        on_line(MateLineKind::Bounded, &pv, searcher.nodes());
        Ok(None)
    }
}

/// 詰将棋のルールでの根の詰み手数を求める (`len` は根を証明した手数)。
///
/// 上限を 2 手ずつ縮める証明は、最後の「縮めると詰まない」の証明が長編では探索のほとんどを占める。
/// そこで先に作意推定 ([`super::estimate`]) で短い手順を求め、その長さ L で詰むことと L − 2 手では詰まない
/// ことを証明する。推定の探索で置換表に残った局面が多いので、多くの場合どちらも安く済む。
/// - 詰むことの証明: 手順の局面を末端から根へ、残りの手数を上限にして証明する。根だけを証明すると、
///   攻め方の局面で手順以外の王手を先に読みに行き、長編では桁違いに重くなることがある。
/// - 詰まないことの証明: 根で予算内に読み切れなければ、手順上の局面の「残りの手数 − 2 では詰まない」を互いに
///   仮定して読み切る (`disprove_by_hypotheses`)。手順の途中に最短でない所があれば仮定は確かめられないので、
///   手順上の攻め方の局面を末端から根へ、仮定なしで読み切る (上限付きの不詰は局面ごとに覚えているので、
///   根の探索が手順の先で使う)。
fn tsume_len<'a, S: MateState + Clone + Send, const PIECES: bool>(
    searcher: &mut Searcher<'a, S, PIECES>,
    st: &mut S,
    tables: &'a ShortestTables,
    len: u16,
    on_line: &mut OnLine<'_, S::Mv>,
) -> Result<Shortest, Abort> {
    // すべての応手を数える手数は詰将棋のルールの手数以上なので、縮めた手数も上限に使える。最後の縮められない
    // 証明は長編で重いので、1 回ごとの予算で打ち切る
    let mut len = len;
    while len >= 3 {
        let r = searcher.within(ALL_STEP_BUDGET, |s| {
            s.search_shared(st, NodeArgs::unbounded(0, true, len - 2))
        })?;
        match r {
            Some(r) if r.is_proven() => len = r.mate_len,
            _ => break,
        }
    }
    // 推定は詰将棋のルールの数え方に切り替えてから読む
    let estimated = estimate::estimate_pv(searcher, st, tables, estimate::SHORTEST_EFFORT)?;
    if let Some(pv) = &estimated {
        on_line(MateLineKind::Estimated, pv, searcher.nodes());
    }
    // 推定した手順の証明は予算で打ち切らない。打ち切ると、すべての応手を数える手数から 2 手ずつ縮める証明に戻り、長編ではそちらが
    // 大幅に重くなることがある。推定が受け方の応手を選び損ねていれば、その局面の証明が詰まないと分かって縮める証明に戻る
    if let Some(pv) = estimated.filter(|pv| pv.len() <= usize::from(len))
        && prove_backward(searcher, st, &pv)?
    {
        on_line(MateLineKind::Bounded, &pv, searcher.nodes());
        len = pv.len() as u16;
        if len >= 3 {
            let r = searcher.within(ROOT_DISPROOF_BUDGET, |s| {
                s.search_shared(st, NodeArgs::unbounded(0, true, len - 2))
            })?;
            if r.is_none() && !disprove_by_hypotheses(searcher, st, tables, &pv)? {
                disprove_backward(searcher, st, &pv)?;
            }
        }
    }
    descend(searcher, st, len)
}

/// 手順の局面を末端から根へ、残りの手数を上限にして証明する。すべて証明できれば `true`
/// 受け方の局面が予算内に証明できなければ、先に重い応手の先を証明しておく (`prove_heavy_replies`)
fn prove_backward<S: MateState + Clone + Send, const PIECES: bool>(
    searcher: &mut Searcher<'_, S, PIECES>,
    st: &mut S,
    pv: &[S::Mv],
) -> Result<bool, Abort> {
    for &mv in pv {
        st.do_move(mv);
    }
    let mut proven = true;
    for (i, &mv) in pv.iter().enumerate().rev() {
        st.undo_move(mv);
        if proven {
            let remaining = (pv.len() - i) as u16;
            if i % 2 == 1
                && remaining >= 4
                && let Err(abort) = prove_heavy_replies(searcher, st, mv, remaining)
            {
                for &mv in pv[..i].iter().rev() {
                    st.undo_move(mv);
                }
                return Err(abort);
            }
            let r = searcher.search_shared(st, NodeArgs::unbounded(0, i % 2 == 0, remaining));
            match r {
                Ok(r) => proven = r.is_proven(),
                Err(abort) => {
                    for &mv in pv[..i].iter().rev() {
                        st.undo_move(mv);
                    }
                    return Err(abort);
                }
            }
        }
    }
    Ok(proven)
}

/// 受け方の局面を手順の詰み手数で直接読むときのノード予算。ほとんどの局面はこれで決まり、
/// 決まらない局面だけを応手ごとの推定・証明に回す
const HEAVY_NODE_BUDGET: u64 = if cfg!(test) { 30 } else { 2_000_000 };
/// 手順外の応手 1 つを直接読むノード予算。超えた応手は手順を推定して末端から証明する
const HEAVY_REPLY_BUDGET: u64 = if cfg!(test) { 30 } else { 1_000_000 };

/// 手順上の受け方の局面 `st` (詰み手数 `remaining`、手順の応手 `pv_reply`) が予算内に証明できなければ、
/// 予算内に証明できない応手ごとに、その先の手順を推定して末端から証明しておく
fn prove_heavy_replies<S: MateState + Clone + Send, const PIECES: bool>(
    searcher: &mut Searcher<'_, S, PIECES>,
    st: &mut S,
    pv_reply: S::Mv,
    remaining: u16,
) -> Result<(), Abort> {
    let quick = searcher.within(HEAVY_NODE_BUDGET, |s| {
        s.search(st, NodeArgs::unbounded(0, false, remaining), &mut 0)
    })?;
    if quick.is_some() {
        return Ok(());
    }
    let mut replies = Vec::new();
    st.generate(false, &mut replies);
    for reply in replies {
        if reply == pv_reply || st.is_drop(reply) {
            continue;
        }
        st.do_move(reply);
        let result = (|| {
            let r = searcher.within(HEAVY_REPLY_BUDGET, |s| {
                s.search(st, NodeArgs::unbounded(0, true, remaining - 1), &mut 0)
            })?;
            if r.is_some() {
                return Ok(());
            }
            // 証明に失敗しても表に残った結果が後の証明を軽くするので、成否は使わない
            let est = estimate::estimate_in_place(searcher, st, estimate::SHORTEST_EFFORT)?;
            if let Some(sub) = est.filter(|p| p.len() < usize::from(remaining)) {
                prove_backward(searcher, st, &sub)?;
            }
            Ok(())
        })();
        st.undo_move(reply);
        result?;
    }
    Ok(())
}

/// 仮説 1 件を確かめる最初のノード予算。決まらない局面は後に回し、ほかを一巡してから予算を広げる
const HYPOTHESIS_BUDGET: u64 = if cfg!(test) { 30 } else { 1_000_000 };

/// 仮説の全件を確かめるのに使うノード数の上限。ここまでに使ったノード数の何倍かで決め、仮説が崩れるまでの
/// 無駄を解くのに要した量に比例する範囲に収める。全件を確かめられる長編では 2 倍を超えることがある
const HYPOTHESES_EFFORT_RATIO: u64 = 4;

#[cfg(test)]
thread_local! {
    /// このスレッドで `disprove_by_hypotheses` が全件を確かめた回数、崩れて捨てた回数、上限に達して捨てた回数
    pub(super) static HYPOTHESIS_OUTCOMES: std::cell::Cell<(usize, usize, usize)> =
        const { std::cell::Cell::new((0, 0, 0)) };
}

/// 手順上のすべての局面 (受け方の局面も) について、残りの手数 − 2 では詰まないことを、互いに仮定して読み切る。
/// 長編では手順外の王手が手数を掛けて手順の前の局面に戻ることが多く、末端から順に読むと、まだ読んでいない
/// その局面の不詰を王手ごとに読み直す。
///
/// `true` ならすべて確かめた (`ShortestTables::pin`) ので、仮説は証明した下界として表に残る。
/// 1 件でも成り立たないか、ノード数の上限までに全件を確かめられなければ、仮説の下で得た値をすべて捨てて `false`
pub(super) fn disprove_by_hypotheses<S: MateState + Clone + Send, const PIECES: bool>(
    searcher: &mut Searcher<'_, S, PIECES>,
    st: &mut S,
    tables: &ShortestTables,
    pv: &[S::Mv],
) -> Result<bool, Abort> {
    tables.begin_hypotheses();
    let mut at = 0;
    let end = searcher.nodes().saturating_mul(1 + HYPOTHESES_EFFORT_RATIO);
    let result = verify_hypotheses(searcher, st, tables, pv, &mut at, end);
    walk_line(st, pv, &mut at, 0);
    if !matches!(result, Ok(true)) {
        tables.discard_hypotheses();
    }
    #[cfg(test)]
    HYPOTHESIS_OUTCOMES.with(|outcomes| {
        let (held, refuted, exhausted) = outcomes.get();
        match result {
            Ok(true) => outcomes.set((held + 1, refuted, exhausted)),
            Ok(false) if searcher.nodes() >= end => outcomes.set((held, refuted, exhausted + 1)),
            Ok(false) => outcomes.set((held, refuted + 1, exhausted)),
            Err(_) => {}
        }
    });
    result
}

/// 探索器のノード数が `end` に達するまでに、手順上の全局面の仮説を確かめる
fn verify_hypotheses<S: MateState + Clone + Send, const PIECES: bool>(
    searcher: &mut Searcher<'_, S, PIECES>,
    st: &mut S,
    tables: &ShortestTables,
    pv: &[S::Mv],
    at: &mut usize,
    end: u64,
) -> Result<bool, Abort> {
    let bound = |i: usize| (pv.len() - i - 2) as u16;
    // 仮説に置いた局面のうち、まだ確かめていないもの
    let mut pending: Vec<usize> = (0..pv.len().saturating_sub(2)).collect();
    for &i in &pending {
        walk_line(st, pv, at, i);
        if !tables.pin(searcher.position_key(st), bound(i)) {
            return Ok(false);
        }
    }
    let mut budget = HYPOTHESIS_BUDGET;
    while !pending.is_empty() {
        let mut undecided = Vec::new();
        for &i in pending.iter().rev() {
            let rest = end.saturating_sub(searcher.nodes());
            if rest == 0 {
                return Ok(false);
            }
            walk_line(st, pv, at, i);
            let args = NodeArgs::unbounded(0, i % 2 == 0, bound(i));
            match searcher.within(budget.min(rest), |s| s.search_shared(st, args))? {
                Some(r) if r.is_disproven() && !r.depth_limited => {}
                Some(_) => return Ok(false),
                None => undecided.push(i),
            }
        }
        undecided.reverse();
        pending = undecided;
        budget = budget.saturating_mul(10);
    }
    Ok(true)
}

/// 手順 `pv` を `at` 手進めた局面 `st` を、`to` 手進めた局面にする
pub(super) fn walk_line<S: MateState>(st: &mut S, pv: &[S::Mv], at: &mut usize, to: usize) {
    while *at < to {
        st.do_move(pv[*at]);
        *at += 1;
    }
    while *at > to {
        *at -= 1;
        st.undo_move(pv[*at]);
    }
}

/// 手順上の攻め方の局面を末端から根へ、残りの手数 − 2 を上限にして読む
fn disprove_backward<S: MateState + Clone + Send, const PIECES: bool>(
    searcher: &mut Searcher<'_, S, PIECES>,
    st: &mut S,
    pv: &[S::Mv],
) -> Result<(), Abort> {
    for &mv in pv {
        st.do_move(mv);
    }
    for (i, &mv) in pv.iter().enumerate().rev() {
        st.undo_move(mv);
        let remaining = pv.len() - i;
        if i % 2 == 1 || remaining < 3 {
            continue;
        }
        let r = searcher.search_shared(st, NodeArgs::unbounded(0, true, (remaining - 2) as u16));
        if let Err(abort) = r {
            for &mv in pv[..i].iter().rev() {
                st.undo_move(mv);
            }
            return Err(abort);
        }
    }
    Ok(())
}

/// 縮めた詰み手数
#[derive(Clone, Copy)]
pub(super) struct Shortest {
    /// 証明できた最短の手数 (この手数以内に詰む)
    pub len: u16,
    /// `len` − 2 手以内に詰まないことを確かめた。深さの上限で打ち切った読みでは確かめたことにしない
    pub exact: bool,
}

/// `len` 手以内に詰む根から、上限を 2 手ずつ減らして証明できる最短の手数を求める
pub(super) fn descend<S: MateState + Clone + Send, const PIECES: bool>(
    searcher: &mut Searcher<'_, S, PIECES>,
    st: &mut S,
    mut len: u16,
) -> Result<Shortest, Abort> {
    while len >= 3 {
        let r = searcher.search_shared(st, NodeArgs::unbounded(0, true, len - 2))?;
        if !r.is_proven() {
            return Ok(Shortest {
                len,
                exact: !r.depth_limited,
            });
        }
        len = r.mate_len;
    }
    Ok(Shortest { len, exact: true })
}

/// 局面で選んだ手 (受け方の詰上りは `None`) と、選んだ結果
#[derive(Clone, Copy)]
struct Choice<M> {
    mv: Option<M>,
    walked: Walked,
}

/// 局面から選んだ手順について分かったこと
#[derive(Clone, Copy)]
struct Walked {
    /// 持駒が余らない手順がある
    clean: bool,
    /// 選ぶのに使った「詰まない」「無駄合いでない」の結論に、深さの上限で打ち切ったものが無い。
    /// 打ち切った結論に頼ると、短く詰む応手や無駄合いを手順に選んでいることがある
    exact: bool,
}

/// `Walker` の再帰 1 段 (`choose` と `choose_attack` / `choose_defense`) を、探索の深さの上限の何手分と数えるか。
/// 2 段の呼び出しだが、使うスタックは探索の 1 手 (`search` と `search_node`) より小さいので 1 手と数える
const WALK_PLIES_PER_MOVE: usize = 1;

pub(super) struct Walker<M> {
    /// (局面のキー, 詰み手数) ごとの選んだ手
    memo: HashMap<(u64, u16), Choice<M>>,
    /// 指し手の作業領域。手順の深さごとに 2 本使い、局面ごとに確保し直さない
    buffers: Vec<Vec<M>>,
    /// 持駒が余らない手順を探す。探さなければ最初の候補を選ぶ
    tie_break: bool,
}

impl<M: Copy + Eq> Walker<M> {
    /// `tie_break` なら持駒が余らない手順を探す (詰将棋のルール)
    pub fn new(tie_break: bool) -> Self {
        Self {
            memo: HashMap::new(),
            buffers: Vec::new(),
            tie_break,
        }
    }

    /// 詰み手数 `len` の攻め方の局面 `st` の正解手順と、深さの上限で打ち切った読みに頼らずに確かめたか。
    /// 探索の結果が食い違って手順を作れなければ `None`
    pub fn line<S: MateState<Mv = M>, const PIECES: bool>(
        &mut self,
        searcher: &mut Searcher<'_, S, PIECES>,
        st: &mut S,
        len: u16,
    ) -> Result<Option<(Vec<M>, bool)>, Abort> {
        let Some(walked) = self.choose(searcher, st, len, true, 0)? else {
            return Ok(None);
        };
        let mut pv = Vec::with_capacity(usize::from(len));
        let mut d = len;
        let mut complete = false;
        while let Some(choice) = self.memo.get(&(st.key(), d)) {
            let Some(mv) = choice.mv else {
                complete = d == 0;
                break;
            };
            st.do_move(mv);
            pv.push(mv);
            d -= 1;
        }
        for &mv in pv.iter().rev() {
            st.undo_move(mv);
        }
        Ok(complete.then_some((pv, walked.exact)))
    }

    fn take_buffer(&mut self) -> Vec<M> {
        self.buffers
            .pop()
            .unwrap_or_else(|| Vec::with_capacity(crate::movegen::MAX_MOVES))
    }

    fn return_buffer(&mut self, mut buffer: Vec<M>) {
        buffer.clear();
        self.buffers.push(buffer);
    }

    /// 詰み手数 `d` の局面 `st` の手を選んで覚え、選んだ結果を返す。探索の結果が食い違ったら `None`。
    /// `ply` は手順の復元を始めた局面からの手数で、局面ごとの探索の深さの上限をその分下げる。
    fn choose<S: MateState<Mv = M>, const PIECES: bool>(
        &mut self,
        searcher: &mut Searcher<'_, S, PIECES>,
        st: &mut S,
        d: u16,
        or_node: bool,
        ply: usize,
    ) -> Result<Option<Walked>, Abort> {
        let key = (st.key(), d);
        if let Some(c) = self.memo.get(&key) {
            return Ok(Some(c.walked));
        }
        let mut first = self.take_buffer();
        let mut second = self.take_buffer();
        let choice = if or_node {
            self.choose_attack(searcher, st, d, ply, &mut first, &mut second)
        } else {
            self.choose_defense(searcher, st, d, ply, &mut first)
        };
        self.return_buffer(first);
        self.return_buffer(second);
        let choice = choice?;
        let Some(choice) = choice else {
            return Ok(None);
        };
        self.memo.insert(key, choice);
        Ok(Some(choice.walked))
    }

    /// 持駒が余らない手順を、最初の候補以外も調べて探すか。
    /// 攻め方は 1 手で持駒を高々 1 枚しか減らせないので、残りの攻め方の手数より多く持っていれば必ず余る
    fn may_search_alternatives<S: MateState>(
        &self,
        st: &S,
        attacker: Color,
        d: u16,
        or_node: bool,
    ) -> bool {
        let attacker_moves = if or_node { d.div_ceil(2) } else { d / 2 };
        self.tie_break && hand_count(st.table_key(attacker).hand) <= u32::from(attacker_moves)
    }

    /// `tried` と `checks` は空の作業領域
    fn choose_attack<S: MateState<Mv = M>, const PIECES: bool>(
        &mut self,
        searcher: &mut Searcher<'_, S, PIECES>,
        st: &mut S,
        d: u16,
        ply: usize,
        tried: &mut Vec<M>,
        checks: &mut Vec<M>,
    ) -> Result<Option<Choice<M>>, Abort> {
        let reserved = ply * WALK_PLIES_PER_MOVE;
        // 詰み手数 d − 1 で詰む王手を 1 つ (置換表に残っていればいくつか) 探索で見つける
        searcher.capture_proven(0);
        let r = searcher
            .below_plies(reserved, |s| s.search(st, NodeArgs::unbounded(0, true, d), &mut 0))?;
        if !r.is_proven() || r.mate_len != d {
            return Ok(None);
        }
        tried.extend(
            searcher
                .proven_children()
                .iter()
                .filter(|&&(_, len)| len < d)
                .map(|&(mv, _)| mv),
        );
        if tried.is_empty() {
            // 1 手詰めの近道で証明された局面は子を展開していない
            match st.mate_1ply() {
                Some(mv) if d == 1 => tried.push(mv),
                _ => return Ok(None),
            }
        }
        let first = tried[0];
        // 持駒が余らない手順を選べば、その手順の結論だけに頼る (先に調べた手が打ち切りで余るように見えていても、
        // 選んだ手順も最短で余らないので正解手順の一つ)。選べなければ、余らない手順が無いという結論は
        // 調べたすべての手の結論に頼り、手順を作れなかった手は余らない手順を見落としうる
        let mut exact = true;
        for &mv in tried.iter() {
            st.do_move(mv);
            let walked = self.choose(searcher, st, d - 1, false, ply + 1);
            st.undo_move(mv);
            match walked? {
                Some(w) if w.clean => {
                    return Ok(Some(Choice {
                        mv: Some(mv),
                        walked: w,
                    }));
                }
                Some(w) => exact &= w.exact,
                None if mv == first => return Ok(None),
                None => exact = false,
            }
            if !self.may_search_alternatives(st, searcher.attacker(), d, true) {
                return Ok(Some(Choice {
                    mv: Some(first),
                    walked: Walked {
                        clean: false,
                        exact,
                    },
                }));
            }
        }
        // 探索で見つけていない王手も、詰み手数 d − 1 で詰むものを調べる
        st.generate(true, checks);
        for &mv in checks.iter() {
            if tried.contains(&mv)
                || !self.may_search_alternatives(st, searcher.attacker(), d, true)
            {
                continue;
            }
            st.do_move(mv);
            let walked = match searcher.below_plies(reserved + 1, |s| {
                s.search(st, NodeArgs::unbounded(0, false, d - 1), &mut 0)
            }) {
                Ok(r) if r.is_proven() => self.choose(searcher, st, d - 1, false, ply + 1),
                Ok(r) => Ok(Some(Walked {
                    clean: false,
                    exact: !r.depth_limited,
                })),
                Err(abort) => Err(abort),
            };
            st.undo_move(mv);
            match walked? {
                Some(w) if w.clean => {
                    return Ok(Some(Choice {
                        mv: Some(mv),
                        walked: w,
                    }));
                }
                Some(w) => exact &= w.exact,
                None => exact = false,
            }
        }
        Ok(Some(Choice {
            mv: Some(first),
            walked: Walked {
                clean: false,
                exact,
            },
        }))
    }

    /// `replies` は空の作業領域。
    /// 応手は生成順に、選ぶのに要る分だけ調べる (合駒は生成の最後なので、無駄合いの判定の多くを省ける)
    fn choose_defense<S: MateState<Mv = M>, const PIECES: bool>(
        &mut self,
        searcher: &mut Searcher<'_, S, PIECES>,
        st: &mut S,
        d: u16,
        ply: usize,
        replies: &mut Vec<M>,
    ) -> Result<Option<Choice<M>>, Abort> {
        if d == 0 {
            return Ok(Some(Choice {
                mv: None,
                walked: Walked {
                    clean: st.table_key(searcher.attacker()).hand == Hand::EMPTY,
                    exact: true,
                },
            }));
        }
        let reserved = ply * WALK_PLIES_PER_MOVE;
        st.generate(false, replies);
        let alternatives = self.may_search_alternatives(st, searcher.attacker(), d, false);
        let mut first = None;
        // 持駒が余らない候補を選べば、その候補の結論だけに頼る。選べなければ、最初の候補と余らない候補が無い
        // という結論は、調べた候補すべての結論に頼る
        let mut exact = true;
        // 詰み手数がちょうど d − 1 の応手 (無駄合いを除く)
        for &mv in replies.iter() {
            if first.is_some() && !alternatives {
                break;
            }
            // 候補とした結論 (短く詰まない、無駄合いでない) が深さの上限で打ち切られていないか
            let mut own = true;
            // 短く詰む応手を先に除く。無駄合いの判定は別の局面を最短手数まで解くので重く、短く詰む合駒には要らない
            if d >= 4 {
                st.do_move(mv);
                let r = searcher.below_plies(reserved + 1, |s| {
                    s.search(st, NodeArgs::unbounded(0, true, d - 3), &mut 0)
                });
                st.undo_move(mv);
                let r = r?;
                if r.is_proven() {
                    continue;
                }
                own &= !r.depth_limited;
            }
            if st.is_drop(mv) {
                let mut depth_limited = false;
                // 探索の中の局面と同じく、今の局面の分も経路に数える
                let futile = searcher.below_plies(reserved + 1, |s| {
                    s.classify_futile_drop(st, mv, d, &mut depth_limited)
                })?;
                // 無駄合いと判定できたなら、打ち切った読みは取った後の詰み手数を長めに見ただけで、判定は成り立つ
                if futile.is_some() {
                    continue;
                }
                own &= !depth_limited;
            }
            first.get_or_insert(mv);
            st.do_move(mv);
            let walked = self.choose(searcher, st, d - 1, true, ply + 1);
            st.undo_move(mv);
            let Some(w) = walked? else {
                return Ok(None);
            };
            own &= w.exact;
            exact &= own;
            if w.clean {
                return Ok(Some(Choice {
                    mv: Some(mv),
                    walked: Walked {
                        clean: true,
                        exact: own,
                    },
                }));
            }
        }
        Ok(first.map(|mv| Choice {
            mv: Some(mv),
            walked: Walked {
                clean: false,
                exact,
            },
        }))
    }
}

pub(super) fn hand_count(hand: Hand) -> u32 {
    PieceType::HAND_PIECES.iter().map(|&pt| hand.count(pt)).sum()
}

/// 変長駒余りの候補を探した結果
pub(super) struct Leftovers<M> {
    /// (手順の添字, 応手, 手順全体の手数)
    pub found: Vec<(usize, M, u16)>,
    /// 応手ごとの予算で調べきれなかった応手と、深さの上限で打ち切った読みに頼って確かめきれなかった応手の数
    pub unchecked: usize,
    /// 探索全体の制限に達せずに手順の終わりまで調べたか
    pub complete: bool,
}

/// 変長駒余りの候補 ([`super::DfpnSolver::leftover_variations`]): 手順 `pv` (根から、詰将棋のルールの正解手順)
/// 上の受け方の局面で、手順の応手より短く詰むが、そこからの正解手順が駒余りなしで終わる応手。応手ごとに
/// 予算 `per_reply` で打ち切り、探索全体の制限に達したらそこまでの候補を返す
pub(super) fn leftover_variations<'a, S: MateState + Clone + Send, const PIECES: bool>(
    searcher: &mut Searcher<'a, S, PIECES>,
    st: &mut S,
    tables: &'a ShortestTables,
    pv: &[S::Mv],
    per_reply: u64,
) -> Leftovers<S::Mv> {
    searcher.enable_shortest(true, tables);
    let mut walker = Walker::new(true);
    let mut out = Leftovers {
        found: Vec::new(),
        unchecked: 0,
        complete: false,
    };
    let mut replies = Vec::with_capacity(crate::movegen::MAX_MOVES);
    let mut done = 0;
    let result: Result<(), Abort> = (|| {
        for (i, &mv) in pv.iter().enumerate() {
            let d = (pv.len() - i) as u16;
            // 手順の応手は詰み手数 d − 1。それより 2 手以上短く詰む応手だけが変長の候補
            if i % 2 == 1 && d >= 4 {
                replies.clear();
                st.generate(false, &mut replies);
                for &reply in &replies {
                    if reply == mv {
                        continue;
                    }
                    let checked = searcher
                        .within(per_reply, |s| shorter_clean_line(s, &mut walker, st, reply, d))?;
                    match checked {
                        Some(Shorter::Clean(len)) => {
                            out.found.push((i, reply, i as u16 + 1 + len));
                        }
                        Some(Shorter::No) => {}
                        Some(Shorter::Unconfirmed) | None => out.unchecked += 1,
                    }
                }
            }
            st.do_move(mv);
            done += 1;
        }
        Ok(())
    })();
    for &mv in pv[..done].iter().rev() {
        st.undo_move(mv);
    }
    out.complete = result.is_ok();
    out
}

/// [`shorter_clean_line`] の結果
enum Shorter {
    /// 変長駒余りの候補。応手の後の詰み手数
    Clean(u16),
    /// 候補でない
    No,
    /// 深さの上限で打ち切った読みに頼ったか、正解手順を作れなかったので、候補か確かめきれなかった
    Unconfirmed,
}

/// 詰み手数 `d` の受け方の局面 `st` で、無駄合いでない応手 `reply` が d − 3 手以内に詰み、その正解手順が
/// 駒余りなしで終わるか
fn shorter_clean_line<S: MateState + Clone + Send, const PIECES: bool>(
    searcher: &mut Searcher<'_, S, PIECES>,
    walker: &mut Walker<S::Mv>,
    st: &mut S,
    reply: S::Mv,
    d: u16,
) -> Result<Shorter, Abort> {
    // 短く詰むかを先に調べる。無駄合いの判定は別の局面を最短手数まで解くので重い
    st.do_move(reply);
    let short = searcher.search(st, NodeArgs::unbounded(0, true, d - 3), &mut 0);
    st.undo_move(reply);
    let short = short?;
    if !short.is_proven() {
        return Ok(if short.depth_limited {
            Shorter::Unconfirmed
        } else {
            Shorter::No
        });
    }
    if st.is_drop(reply) {
        let mut depth_limited = false;
        if searcher.classify_futile_drop(st, reply, d, &mut depth_limited)?.is_some() {
            return Ok(Shorter::No);
        }
        if depth_limited {
            return Ok(Shorter::Unconfirmed);
        }
    }
    st.do_move(reply);
    let result = (|| {
        let shortest = descend(searcher, st, short.mate_len)?;
        Ok(match walker.choose(searcher, st, shortest.len, true, 0)? {
            Some(w) if shortest.exact && w.exact => {
                if w.clean {
                    Shorter::Clean(shortest.len)
                } else {
                    Shorter::No
                }
            }
            _ => Shorter::Unconfirmed,
        })
    })();
    st.undo_move(reply);
    result
}
