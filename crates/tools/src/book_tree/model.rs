use super::journal::{Reading, Readings, Settings, Skipped, digest};
use super::memo::{Decision, Memo, decide};
use crate::book_db::{child_position_after_move, position_from_sfen, strip_ply};
use anyhow::{Context, Result, bail};
use serde::Deserialize;
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::path::{Path, PathBuf};

/// `Tree::negamax` が循環の中の局面を手順ごとに厳密に数える呼び出しの上限 (超えると近似に切り替える)。
pub(super) const NEGAMAX_EXACT_CALLS: usize = 2_000_000;

pub(super) type Edges = BTreeMap<String, BTreeSet<String>>;
pub(super) type Values = BTreeMap<String, BTreeMap<String, i32>>;
pub(super) type Pending = BTreeMap<String, Vec<(i32, String)>>;
/// 局面ごとの、木の中でその局面へ伸ばした手を持つ親の局面。
pub(super) type Parents = BTreeMap<String, BTreeSet<String>>;

#[derive(Debug)]
struct WorkLimit;
impl std::fmt::Display for WorkLimit {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("影の処理上限")
    }
}
impl std::error::Error for WorkLimit {}

struct Work {
    remaining: Option<usize>,
}
impl Work {
    fn tick(&mut self) -> Result<()> {
        if let Some(left) = &mut self.remaining {
            if *left == 0 {
                return Err(WorkLimit.into());
            }
            *left -= 1;
        }
        Ok(())
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct PrefetchCandidate {
    pub key: String,
    pub level: usize,
    pub ply: u32,
}

#[derive(Default)]
pub(super) struct PredictionReport {
    pub candidates: Vec<PrefetchCandidate>,
    pub limited: bool,
    pub work: usize,
    pub unread: BTreeSet<String>,
    pub cyclic: BTreeSet<String>,
}

// 読みかけの局面の子の先読みで、1 本の木が 1 回に辿る局面の上限。読みかけは worker の数ほどで、
// 1 局面から辿るのは MultiPV と opp_n の手なので、通常はこれより十分少ない。
pub(super) const SPECULATE_WORK: usize = 5_000;

// 5,000 局面を複数回辿る構築・依存解析・展開を同じ予算で扱う。
pub(super) const PREFETCH_WORK: usize = 500_000;

#[derive(Debug, Clone, Copy, serde::Serialize, Deserialize, PartialEq, Eq)]
pub(super) struct Skip {
    pub gap: i32,
    pub nodes: u64,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Definition {
    #[serde(default)]
    pub skip: Option<Skip>,
    #[serde(skip)]
    pub source: Option<PathBuf>,
    pub paths: PathBuf,
    pub paths_sha256: Option<String>,
    pub out: PathBuf,
    pub depth: usize,
    #[serde(default)]
    pub extend: usize,
    #[serde(default = "super::targets::default_extend_rounds")]
    pub extend_rounds: usize,
    #[serde(default)]
    pub settle_rounds: usize,
    /// 既存の局面への合流だけで終わった settle の回を `settle_rounds` に数えない
    #[serde(default)]
    pub settle_ignore_merged: bool,
    pub opp_n: usize,
    pub stop: i32,
    #[serde(default = "super::targets::default_stop_run")]
    pub stop_run: usize,
    pub own: String,
    pub rounds: usize,
    #[serde(default)]
    pub extra: Vec<String>,
    /// 省略時も台帳の条件を使用する。
    pub fingerprint: Option<String>,
    #[serde(default)]
    pub draw: i32,
    /// 先手番の局面で循環に入る手の値 (先手から見た値)。省くと `draw`
    #[serde(default)]
    pub draw_black: Option<i32>,
    /// 後手番の局面で循環に入る手の値 (後手から見た値)。省くと `draw`
    #[serde(default)]
    pub draw_white: Option<i32>,
}
impl Definition {
    pub fn params(&self) -> TreeParams {
        TreeParams {
            skip: self.skip,
            out: self.out.clone(),
            multipv: None,
            nodes: None,
            require_condition: false,
            preferred_fingerprint: self.fingerprint.clone(),
            depth: self.depth,
            extend: self.extend,
            extend_rounds: self.extend_rounds,
            settle_rounds: self.settle_rounds,
            settle_ignore_merged: self.settle_ignore_merged,
            opp_n: self.opp_n,
            stop: self.stop,
            stop_run: self.stop_run,
            own: self.own.clone(),
            rounds: self.rounds,
            extra: self.extra.clone(),
            draw: self.draw,
            draw_black: self.draw_black,
            draw_white: self.draw_white,
        }
    }

    pub fn load(path: &Path) -> Result<Self> {
        super::paths::reject_symlink(path)?;
        let mut definition: Self = toml::from_str(&std::fs::read_to_string(path)?)?;
        definition.source = Some(std::fs::canonicalize(path)?);
        let parent = path.parent().unwrap_or(Path::new("."));
        if definition.paths.is_relative() {
            definition.paths = parent.join(&definition.paths);
        }
        if definition.out.is_relative() {
            definition.out = parent.join(&definition.out);
        }
        Ok(definition)
    }
}

/// 木の伸ばし方と出力先。定義の入力 (TOML と paths.tsv、キューの行) によらない。
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub(super) struct TreeParams {
    pub skip: Option<Skip>,
    pub multipv: Option<usize>,
    pub nodes: Option<u64>,
    pub require_condition: bool,
    pub preferred_fingerprint: Option<String>,
    pub out: PathBuf,
    pub depth: usize,
    pub extend: usize,
    pub extend_rounds: usize,
    pub settle_rounds: usize,
    /// 既存の局面への合流だけで終わった settle の回を `settle_rounds` に数えない。
    pub settle_ignore_merged: bool,
    pub opp_n: usize,
    pub stop: i32,
    /// 同じ符号で `stop` 以上の局面がこの数だけ続いたら止める。
    pub stop_run: usize,
    pub own: String,
    pub rounds: usize,
    pub extra: Vec<String>,
    pub draw: i32,
    pub draw_black: Option<i32>,
    pub draw_white: Option<i32>,
}

impl TreeParams {
    /// 延長を含む根からの段数の上限。
    pub fn max_depth(&self) -> usize {
        self.depth.saturating_add(self.extend)
    }

    /// 手番の側が循環に入る手に付ける値 (手番の側から見た値)。
    fn draw_for(&self, turn: &str) -> i32 {
        let own = if turn == "b" {
            self.draw_black
        } else {
            self.draw_white
        };
        own.unwrap_or(self.draw)
    }
}

/// 根の局面 key・手数と、根からの実戦の手順。
pub(super) type GameLine = (String, u32, Vec<String>);

pub(super) fn child(key: &str, mv: &str) -> Result<String> {
    Ok(strip_ply(&child_position_after_move(&format!("{key} 1"), mv)?.to_sfen()).to_owned())
}
pub(super) fn single_legal_move(key: &str) -> Result<Option<String>> {
    use rshogi_core::movegen::{MoveList, generate_legal_all};
    let pos = position_from_sfen(&format!("{key} 1"))?;
    let mut legal = MoveList::new();
    generate_legal_all(&pos, &mut legal);
    if legal.len() != 1 {
        return Ok(None);
    }
    if declaration_possible(key)? {
        return Ok(None);
    }
    let mv = legal.as_slice()[0].to_usi();
    let next = child_position_after_move(&format!("{key} 1"), &mv)?;
    let mut legal = MoveList::new();
    generate_legal_all(&next, &mut legal);
    // 終局の読みは PV を持たないことがあるため、詰みの値は親の探索で求める。
    if legal.is_empty() {
        return Ok(None);
    }
    Ok(Some(mv))
}

fn declaration_possible(key: &str) -> Result<bool> {
    use rshogi_core::types::{EnteringKingRule, Move};
    let pos = position_from_sfen(&format!("{key} 1"))?;
    Ok([
        EnteringKingRule::Point24,
        EnteringKingRule::Point24H,
        EnteringKingRule::Point27,
        EnteringKingRule::Point27H,
        EnteringKingRule::TryRule,
    ]
    .iter()
    .any(|rule| pos.declaration_win(*rule) != Move::NONE))
}

pub(super) fn side(key: &str) -> &str {
    key.split_whitespace().nth(1).unwrap_or("")
}

#[derive(Debug)]
pub(super) struct Tree {
    pub skip_condition: Option<Settings>,
    rejected_skips: BTreeSet<String>,
    pub def: TreeParams,
    pub roots: BTreeMap<String, u32>,
    pub root_order: Vec<String>,
    pub game: Edges,
    pub nodes: BTreeMap<String, Reading>,
    pub reading_conditions: BTreeSet<Option<String>>,
    pub level: BTreeMap<String, usize>,
    pub ply: BTreeMap<String, u32>,
    pub edge: Edges,
    /// `edge` の逆引き。`stop_run` が 2 以上のときだけ持つ。
    pub parents: Parents,
    /// `stop_run` の規則で止めた根以外の局面。親が増えると止まらなくなることがある。
    run_stopped: BTreeSet<String>,
    pub rule: Edges,
    pub force: Edges,
    pub candidates: BTreeMap<String, Vec<String>>,
    pub compare: BTreeMap<String, Option<String>>,
    pub round: usize,
    /// 上限 `settle_rounds` に数えた settle の回数 (読み途中の回を含む)。
    pub settle_rounds_used: usize,
    /// 合流だけで終わった settle の回数。`settle_ignore_merged` の木では `settle_rounds_used` に
    /// 含まない。
    pub settle_rounds_merged: usize,
    /// 読み途中の settle の回で木に入った局面。
    settle_added: Option<BTreeSet<String>>,
    // 補助読みで生じた不足を、通常区間の登録条件に追加しない。
    pub normal_unresolved: Option<Edges>,
    pub game_lines: Vec<GameLine>,
    pub round_reports: Vec<(usize, usize)>,
    pub finished: bool,
    pub ready: bool,
    pub failed: bool,
    expanded: BTreeMap<String, (usize, u32)>,
    structural_nodes: usize,
    legal_cache: std::sync::Arc<std::sync::Mutex<BTreeMap<String, Option<String>>>>,
    /// 前回の `advance` が返した不足 (読みの無い局面)。
    waiting: Vec<(String, usize)>,
}
impl Tree {
    /// TOML の定義と paths.tsv から木を作る。出力先には触れない。
    pub fn load(def: Definition, settings: Option<&Settings>) -> Result<Self> {
        if let Some(expected) = &def.paths_sha256
            && &digest(&def.paths)? != expected
        {
            bail!("paths の sha256 が違います");
        }
        let mut lines = Vec::new();
        for line in std::fs::read_to_string(&def.paths)?.lines().filter(|l| !l.trim().is_empty()) {
            let cols: Vec<_> = line.split('\t').collect();
            if cols.len() < 3 {
                bail!("paths は key / ply / 手順 が必要です");
            }
            let ply: u32 = cols[1].parse()?;
            lines.push((
                cols[0].to_owned(),
                ply,
                cols[2].split_whitespace().map(str::to_owned).collect(),
            ));
        }
        let mut tree = Self::build(def.params(), &lines)?;
        if let Some(settings) = settings {
            tree.def.multipv = Some(settings.multipv);
            tree.def.nodes =
                (settings.stop == super::journal::Stop::Nodes).then_some(settings.nodes);
            tree.configure_skip(settings)?;
        }
        Ok(tree)
    }

    /// 木で優先する読み条件を設定する。
    pub fn set_condition(&mut self, settings: &Settings) {
        self.def.preferred_fingerprint = Some(settings.fingerprint.clone());
        self.def.multipv = Some(settings.multipv);
        self.def.nodes = (settings.stop == super::journal::Stop::Nodes).then_some(settings.nodes);
    }

    fn reading<'a>(&self, cache: &'a impl Readings, key: &str) -> Option<&'a Reading> {
        let preferred = self.def.preferred_fingerprint.as_deref();
        if self.def.require_condition && preferred.is_some_and(|fp| !cache.has_exact(key, fp)) {
            return None;
        }
        cache.get_preferred(key, preferred)
    }

    /// 本読みの条件から短い読みの条件を作る。
    pub fn configure_skip(&mut self, settings: &Settings) -> Result<()> {
        self.skip_condition = self
            .def
            .skip
            .as_ref()
            .map(|skip| settings.for_shallow(skip.nodes))
            .transpose()?;
        Ok(())
    }

    fn can_probe(&self, key: &str) -> bool {
        self.def.skip.is_some()
            && !self.roots.contains_key(key)
            && !declaration_possible(key).unwrap_or(true)
    }

    /// 不足する短い読みを先に要求し、判定済みなら本読みの条件を返す。
    pub fn requested_fingerprint(&self, cache: &impl Readings, key: &str) -> Option<String> {
        if self.reading(cache, key).is_none()
            && self.can_probe(key)
            && let Some(cond) = &self.skip_condition
            && cache.shallow(key, &cond.fingerprint).is_none()
        {
            return Some(cond.fingerprint.clone());
        }
        self.def.preferred_fingerprint.clone()
    }

    fn shallow<'a>(&self, cache: &'a impl Readings, key: &str) -> Option<&'a Reading> {
        let cond = self.skip_condition.as_ref()?;
        cache.shallow(key, &cond.fingerprint)
    }

    /// 短い読みだけで接続できる局面の構造行を返す。
    pub fn skipped(&self, cache: &impl Readings, key: &str) -> Option<Reading> {
        let skip = self.def.skip.as_ref()?;
        let reading = self.shallow(cache, key)?;
        if !self.can_probe(key)
            || self.rejected_skips.contains(key)
            || self.reading(cache, key).is_some()
        {
            return None;
        }
        if reading.tag == "serve:shallow:mate" {
            return None;
        }
        let [first, second] = reading.lines() else {
            return None;
        };
        // 保存形式は mate を cp に写すため、同じ値域の cp も安全側に除く。
        if [first, second]
            .iter()
            .any(|pv| pv.cp.unsigned_abs() >= 30000 - rshogi_core::types::MAX_PLY as u32)
            || i64::from(first.cp).abs() >= i64::from(self.def.stop)
        {
            return None;
        }
        let gap = i64::from(first.cp) - i64::from(second.cp);
        if gap < i64::from(skip.gap) {
            return None;
        }
        let mut node = reading.clone();
        node.skipped = Some(Box::new(Skipped {
            multipv: [first.clone(), second.clone()],
            gap,
        }));
        node.multipv.clear();
        node.nodes_limit = Some(0);
        node.nodes = None;
        node.sec = 0.0;
        Some(node)
    }

    /// 根と実戦の手順から木を作る。出力先には触れない。
    pub fn build(def: TreeParams, lines: &[GameLine]) -> Result<Self> {
        Self::build_with_work(def, lines, &mut Work { remaining: None })
    }

    fn build_with_work(def: TreeParams, lines: &[GameLine], work: &mut Work) -> Result<Self> {
        Self::build_borrowed(
            def,
            lines.iter().map(|(key, ply, moves)| (key.as_str(), *ply, moves.as_slice())),
            work,
        )
    }

    fn build_borrowed<'a>(
        def: TreeParams,
        lines: impl IntoIterator<Item = (&'a str, u32, &'a [String])>,
        work: &mut Work,
    ) -> Result<Self> {
        if !matches!(def.own.as_str(), "b" | "w") || def.opp_n == 0 || def.stop < 0 {
            bail!("own / opp_n / stop の指定が不正です");
        }
        if let Some(skip) = def.skip
            && (skip.gap < 0 || skip.nodes == 0)
        {
            bail!("skip.gap は非負、skip.nodes は正数が必要です");
        }
        if def.extend_rounds > 10 {
            bail!("extend_rounds は 0〜10 が必要です");
        }
        if !(1..=super::targets::MAX_STOP_RUN).contains(&def.stop_run) {
            bail!("stop_run は 1〜{} が必要です", super::targets::MAX_STOP_RUN);
        }
        if def.settle_rounds > super::targets::MAX_SETTLE_ROUNDS {
            bail!("settle_rounds は 0〜{} が必要です", super::targets::MAX_SETTLE_ROUNDS);
        }
        let mut game_lines = Vec::new();
        let mut roots = BTreeMap::new();
        let mut root_order = Vec::new();
        let mut game: Edges = BTreeMap::new();
        for (root, ply, moves) in lines {
            if def.settle_rounds > 0 {
                game_lines.push((root.to_owned(), ply, moves.to_vec()));
            }
            work.tick()?;
            if ply == 0 {
                bail!("ply は正数が必要です");
            }
            let pos = position_from_sfen(&format!("{root} {ply}"))?;
            let mut key = strip_ply(&pos.to_sfen()).to_owned();
            if key != root {
                bail!("根の key は正規形が必要です");
            }
            if !roots.contains_key(&key) {
                root_order.push(key.clone());
            }
            roots.entry(key.clone()).or_insert(ply);
            for (index, mv) in moves.iter().enumerate() {
                // depth+1 手より先は settle だけが辿るので、既定 0 では検査しない。
                if index > def.depth && def.settle_rounds == 0 {
                    break;
                }
                work.tick()?;
                let next = child(&key, mv)?;
                if index <= def.depth {
                    game.entry(key).or_default().insert(mv.to_owned());
                }
                key = next;
            }
        }
        if roots.is_empty() || roots.keys().map(|k| side(k)).collect::<BTreeSet<_>>().len() != 1 {
            bail!("根が空か、手番がそろっていません");
        }
        let level = roots.keys().map(|k| (k.clone(), 0)).collect();
        Ok(Self {
            def,
            ply: roots.clone(),
            roots,
            root_order,
            game,
            nodes: BTreeMap::new(),
            reading_conditions: BTreeSet::new(),
            level,
            edge: BTreeMap::new(),
            parents: BTreeMap::new(),
            run_stopped: BTreeSet::new(),
            rule: BTreeMap::new(),
            force: BTreeMap::new(),
            candidates: BTreeMap::new(),
            compare: BTreeMap::new(),
            round: 0,
            settle_rounds_used: 0,
            settle_rounds_merged: 0,
            settle_added: None,
            normal_unresolved: None,
            skip_condition: None,
            rejected_skips: BTreeSet::new(),
            game_lines,
            round_reports: Vec::new(),
            finished: false,
            ready: false,
            failed: false,
            expanded: BTreeMap::new(),
            structural_nodes: 0,
            legal_cache: Default::default(),
            waiting: Vec::new(),
        })
    }

    fn cached_single_legal_move(&self, key: &str) -> Result<Option<String>> {
        let mut cache =
            self.legal_cache.lock().map_err(|e| anyhow::anyhow!("合法手キャッシュ: {e}"))?;
        if let Some(mv) = cache.get(key) {
            return Ok(mv.clone());
        }
        let mv = single_legal_move(key)?;
        cache.insert(key.to_owned(), mv.clone());
        Ok(mv)
    }

    fn root_candidates(&mut self, key: &str) -> Result<()> {
        if self.candidates.contains_key(key) {
            return Ok(());
        }
        let node = &self.nodes[key];
        if let Some(mv) = node.structural_move() {
            self.candidates.insert(key.into(), vec![mv.to_owned()]);
            self.compare.insert(key.into(), None);
            return Ok(());
        }
        let mut cands = Vec::new();
        let game = self.game.get(key).cloned().unwrap_or_default();
        if side(key) != self.def.own {
            for pv in node.lines().iter().take(self.def.opp_n) {
                push_unique(&mut cands, &pv.mv);
            }
            for mv in &self.def.extra {
                if child(key, mv).is_ok() {
                    push_unique(&mut cands, mv);
                }
            }
            for mv in &game {
                push_unique(&mut cands, mv);
            }
            self.compare.insert(key.into(), None);
        } else {
            if let Some(first) = node.lines().first() {
                push_unique(&mut cands, &first.mv);
            }
            for mv in &game {
                push_unique(&mut cands, mv);
            }
            if cands.len() == 1
                && let Some(second) = node.lines().get(1)
            {
                push_unique(&mut cands, &second.mv);
            }
            for mv in &self.def.extra {
                if node.lines().iter().any(|p| &p.mv == mv) {
                    push_unique(&mut cands, mv);
                }
            }
            self.compare.insert(
                key.into(),
                node.lines().iter().find(|p| !game.contains(&p.mv)).map(|p| p.mv.clone()),
            );
        }
        self.candidates.insert(key.into(), cands);
        Ok(())
    }

    fn settle_started(&self) -> bool {
        self.settle_rounds_used + self.settle_rounds_merged > 0
    }

    /// settle の 1 回で入った局面 `added` から 1 位の手を辿ると、全部がその回の前からあった局面
    /// (辿った線の祖先を含む) に着くか。止まり・段の上限・終局で終わる線や、`added` の中だけで
    /// 循環する線があれば偽。
    fn only_merges(&self, added: &BTreeSet<String>) -> Result<bool> {
        let mut merged = BTreeSet::new();
        for start in added {
            let mut path = BTreeSet::new();
            let mut key = start.clone();
            while added.contains(&key) && !merged.contains(&key) {
                let Some(mv) = self.rule.get(&key).and_then(|moves| moves.first()) else {
                    return Ok(false);
                };
                let next = child(&key, mv)?;
                if !path.insert(key) {
                    return Ok(false);
                }
                key = next;
            }
            merged.extend(path);
        }
        Ok(true)
    }

    fn picks(&self, key: &str) -> (BTreeSet<String>, BTreeSet<String>) {
        if let Some(mv) = self.nodes[key].structural_move() {
            let mut extra = self.force.get(key).cloned().unwrap_or_default();
            if self.level[key] < self.def.depth && !self.settle_started() {
                extra.extend(self.game.get(key).into_iter().flatten().cloned());
            }
            return (BTreeSet::from([mv.to_owned()]), extra);
        }
        let mp = self.nodes[key].lines();
        let level = self.level[key];
        if level >= self.def.depth || self.settle_started() {
            let pick = mp
                .first()
                .filter(|_| {
                    level < self.def.max_depth()
                        && (self.roots.contains_key(key) || !self.stops(key))
                })
                .map(|pv| pv.mv.clone())
                .into_iter()
                .collect();
            return (pick, self.force.get(key).cloned().unwrap_or_default());
        }
        let mut pick = BTreeSet::new();
        let mut extra = BTreeSet::new();
        if !mp.is_empty() {
            if self.roots.contains_key(key) {
                pick.extend(self.candidates[key].iter().cloned());
            } else if !self.stops(key) {
                let n = if side(key) == self.def.own {
                    1
                } else {
                    self.def.opp_n
                };
                pick.extend(mp.iter().take(n).map(|p| p.mv.clone()));
                extra.extend(self.game.get(key).into_iter().flatten().cloned());
            }
        }
        extra.extend(self.force.get(key).into_iter().flatten().cloned());
        (pick, extra)
    }

    /// 止まりの判定 (根の例外は含まない)。
    pub(super) fn stop_rule(&self) -> StopRule<'_> {
        StopRule {
            stop: self.def.stop,
            run: self.def.stop_run,
            readings: &self.nodes,
            parents: &self.parents,
            level: &self.level,
        }
    }

    /// 局面の 1 位の値と木の中の親から、その局面の先を伸ばさないか (根の例外は含まない)。
    pub fn stops(&self, key: &str) -> bool {
        self.stop_rule().stops(key)
    }

    pub fn reading_counts(&self) -> (usize, usize) {
        (
            self.nodes.len() - self.structural_nodes,
            self.level.len() - self.structural_nodes,
        )
    }

    pub fn waiting(&self) -> &[(String, usize)] {
        &self.waiting
    }

    /// 台帳から要求済みの読みだけを取り込み、展開と段の緩和が止まるまで進める。
    pub fn advance(&mut self, cache: &impl Readings) -> Result<Vec<(String, usize)>> {
        self.advance_with_memo(cache, None)
    }

    pub(super) fn advance_with_memo(
        &mut self,
        cache: &impl Readings,
        memo: Option<&mut Memo>,
    ) -> Result<Vec<(String, usize)>> {
        self.advance_with_work(cache, &mut Work { remaining: None }, memo)
    }

    fn pending_moves(&self, memo: Option<&mut Memo>) -> Result<Pending> {
        decide(memo, self, Decision::Unresolved, || {
            let values = self.negamax(&self.reach(&self.edge))?;
            Ok(self.unresolved(&values))
        })
    }

    fn restart_expansion(&self, budget: &mut Work) -> Result<Self> {
        let mut rebuilt = Self::build_borrowed(
            self.def.clone(),
            self.root_order.iter().map(|key| (key.as_str(), self.roots[key], &[][..])),
            budget,
        )?;
        rebuilt.game = self.game.clone();
        rebuilt.game_lines = self.game_lines.clone();
        rebuilt.skip_condition = self.skip_condition.clone();
        rebuilt.rejected_skips = self.rejected_skips.clone();
        rebuilt.legal_cache = self.legal_cache.clone();
        Ok(rebuilt)
    }

    fn advance_with_work(
        &mut self,
        cache: &impl Readings,
        budget: &mut Work,
        mut memo: Option<&mut Memo>,
    ) -> Result<Vec<(String, usize)>> {
        if self.def.skip.is_some()
            && self.nodes.iter().any(|(key, node)| {
                node.skipped.is_some()
                    && self
                        .reading(cache, key)
                        .is_some_and(|reading| reading.structural_move().is_none())
            })
        {
            *self = self.restart_expansion(budget)?;
        }
        if self.finished || self.failed {
            return Ok(Vec::new());
        }
        // 不足の局面のどれにも読みが来ていなければ、全局面を辿り直しても同じ不足になる
        // (状態が変わるのは不足の局面の読みを取り込んだときだけ)。毎周の処理を不足の数に比例させる。
        if !self.waiting.is_empty()
            && self
                .waiting
                .iter()
                .all(|(k, _)| self.reading(cache, k).is_none() && self.skipped(cache, k).is_none())
        {
            return Ok(self.waiting.clone());
        }
        self.waiting.clear();
        loop {
            let mut work: VecDeque<_> = self.level.keys().cloned().collect();
            while let Some(key) = work.pop_front() {
                budget.tick()?;
                if !self.nodes.contains_key(&key) {
                    if let Some(mv) = self.cached_single_legal_move(&key)? {
                        self.structural_nodes += 1;
                        self.nodes.insert(
                            key.clone(),
                            Reading {
                                skipped: None,
                                forced_move: Some(mv.clone()),
                                tag: String::new(),
                                ply: self.ply[&key],
                                key: key.clone(),
                                time_limit_ms: None,
                                nodes_limit: Some(0),
                                nodes: None,
                                sec: 0.0,
                                threads: 0,
                                hash: 0,
                                draw: BTreeMap::new().into(),
                                multipv: Vec::new(),
                                bestmove: mv,
                                milestones: Default::default(),
                            },
                        );
                    } else {
                        let reading = if let Some(reading) = self.reading(cache, &key) {
                            reading.clone()
                        } else if let Some(reading) = self.skipped(cache, &key) {
                            reading
                        } else {
                            continue;
                        };
                        if reading.structural_move().is_some() {
                            self.structural_nodes += 1;
                        } else {
                            self.reading_conditions.insert(
                                cache
                                    .condition(&key, self.def.preferred_fingerprint.as_deref())
                                    .map(str::to_owned),
                            );
                        }
                        self.nodes.insert(key.clone(), reading.clone());
                    }
                    if let Some(added) = &mut self.settle_added {
                        added.insert(key.clone());
                    }
                }
                if self.roots.contains_key(&key) {
                    self.root_candidates(&key)?;
                }
                let level = self.level[&key];
                let ply = self.ply[&key];
                if self.expanded.get(&key) == Some(&(level, ply)) {
                    continue;
                }
                self.expanded.insert(key.clone(), (level, ply));
                if level >= self.def.max_depth() && self.nodes[&key].structural_move().is_none() {
                    continue;
                }
                let (pick, extra) = self.picks(&key);
                if self.def.stop_run > 1 {
                    if !self.roots.contains_key(&key) && self.stops(&key) {
                        self.run_stopped.insert(key.clone());
                    } else {
                        self.run_stopped.remove(&key);
                    }
                }
                self.rule.entry(key.clone()).or_default().extend(pick.iter().cloned());
                self.edge.entry(key.clone()).or_default().extend(pick.into_iter().chain(extra));
                // 既存の辺も辿り直し、浅い再発見を子孫と手数の両方へ伝える。
                for mv in self.edge.get(&key).into_iter().flatten() {
                    budget.tick()?;
                    let c = child(&key, mv)?;
                    if self.def.stop_run > 1 {
                        self.parents.entry(c.clone()).or_default().insert(key.clone());
                    }
                    let next_ply = ply.checked_add(1).context("手数の上限")?;
                    let changed = self.level.get(&c).is_none_or(|d| level + 1 < *d)
                        || self.ply.get(&c).is_none_or(|p| next_ply < *p);
                    self.level
                        .entry(c.clone())
                        .and_modify(|d| *d = (*d).min(level + 1))
                        .or_insert(level + 1);
                    self.ply
                        .entry(c.clone())
                        .and_modify(|p| *p = (*p).min(next_ply))
                        .or_insert(next_ply);
                    if changed {
                        work.push_back(c);
                    }
                }
            }
            // 親が増えて連続数を満たさなくなった局面を伸ばし直す。止まりは親が増えると外れる向きに
            // しか変わらないので、繰り返しは読みの順によらない同じ木で終わる。
            let revived: Vec<_> =
                self.run_stopped.iter().filter(|key| !self.stops(key)).cloned().collect();
            if !revived.is_empty() {
                for key in revived {
                    self.run_stopped.remove(&key);
                    self.expanded.remove(&key);
                }
                continue;
            }
            let missing: Vec<_> = self
                .level
                .iter()
                .filter(|(k, _)| !self.nodes.contains_key(*k))
                .map(|(k, d)| (k.clone(), *d))
                .collect();
            if !missing.is_empty() {
                self.waiting.clone_from(&missing);
                return Ok(missing);
            }
            if self.def.skip.is_some() && self.nodes.values().any(|node| node.skipped.is_some()) {
                let rejected: Vec<String> =
                    decide(memo.as_deref_mut(), self, Decision::Rejected, || {
                        let values = self.negamax(&self.reach(&self.edge))?;
                        Ok(self
                            .nodes
                            .iter()
                            .filter_map(|(key, node)| {
                                let skipped = node.skipped.as_ref()?;
                                let value = values.get(key)?.get(&skipped.multipv[0].mv)?;
                                (*value < skipped.multipv[1].cp).then(|| key.clone())
                            })
                            .collect())
                    })?;
                if !rejected.is_empty() {
                    let mut rebuilt = self.restart_expansion(budget)?;
                    rebuilt.rejected_skips.extend(rejected);
                    *self = rebuilt;
                    continue;
                }
            }
            if !self.settle_started()
                && (self.round < self.def.rounds
                    || (self.def.extend > 0 && self.round < self.def.extend_rounds))
            {
                let pending = self.pending_moves(memo.as_deref_mut())?;
                let mut added = 0;
                for (key, rows) in pending {
                    let rounds = if self.level[&key] < self.def.depth {
                        self.def.rounds
                    } else {
                        self.def.extend_rounds
                    };
                    if self.round >= rounds {
                        continue;
                    }
                    self.force
                        .entry(key.clone())
                        .or_default()
                        .extend(rows.into_iter().map(|(_, m)| m));
                    self.expanded.remove(&key);
                    added += 1;
                }
                self.round_reports.push((self.round + 2, added));
                if added > 0 {
                    self.round += 1;
                    continue;
                }
            }
            if let Some(added) = self.settle_added.take()
                && self.only_merges(&added)?
            {
                self.settle_rounds_merged += 1;
                if self.def.settle_ignore_merged {
                    self.settle_rounds_used -= 1;
                }
            }
            let uncounted = if self.def.settle_ignore_merged {
                self.settle_rounds_merged
            } else {
                0
            };
            if self.settle_rounds_used < self.def.settle_rounds
                && self.settle_rounds_used + uncounted < super::targets::MAX_SETTLE_ROUNDS
            {
                let pending: Vec<_> =
                    decide(memo.as_deref_mut(), self, Decision::Unsettled, || {
                        Ok(super::lines::unsettled(self)?
                            .into_iter()
                            .map(|line| (line.end_key, line.end_move))
                            .collect())
                    })?;
                if !pending.is_empty() {
                    if self.normal_unresolved.is_none() {
                        self.normal_unresolved = Some(
                            self.pending_moves(memo.as_deref_mut())?
                                .into_iter()
                                .filter(|(key, _)| self.level[key] < self.def.depth)
                                .map(|(key, rows)| {
                                    (key, rows.into_iter().map(|(_, mv)| mv).collect())
                                })
                                .collect(),
                        );
                    }
                    for (key, mv) in pending {
                        self.force.entry(key.clone()).or_default().insert(mv);
                        self.expanded.remove(&key);
                    }
                    self.settle_rounds_used += 1;
                    self.settle_added = Some(BTreeSet::new());
                    continue;
                }
            }
            self.finished = true;
            return Ok(Vec::new());
        }
    }

    /// 終わった木の読みと辺を手放す (状態の旗と出力先だけを残す)。
    pub fn shrink(&mut self) {
        self.roots.clear();
        self.root_order.clear();
        self.game.clear();
        self.game_lines.clear();
        self.normal_unresolved = None;
        self.nodes.clear();
        self.structural_nodes = 0;
        self.legal_cache = Default::default();
        self.level.clear();
        self.ply.clear();
        self.edge.clear();
        self.parents.clear();
        self.run_stopped.clear();
        self.rule.clear();
        self.force.clear();
        self.candidates.clear();
        self.compare.clear();
        self.expanded.clear();
        self.waiting.clear();
        self.settle_added = None;
    }

    pub fn reach(&self, edges: &Edges) -> BTreeSet<String> {
        self.reach_from(self.roots.keys().cloned().collect(), edges)
    }
    pub fn reach_from(&self, mut stack: Vec<String>, edges: &Edges) -> BTreeSet<String> {
        let mut seen = BTreeSet::new();
        while let Some(key) = stack.pop() {
            if !self.nodes.contains_key(&key) || !seen.insert(key.clone()) {
                continue;
            }
            stack.extend(edges.get(&key).into_iter().flatten().filter_map(|m| child(&key, m).ok()));
        }
        seen
    }

    pub fn raw_rows(&self, key: &str) -> BTreeMap<String, i32> {
        raw_rows(&self.nodes[key])
    }

    pub fn negamax(&self, nodes: &BTreeSet<String>) -> Result<Values> {
        self.negamax_within(nodes, NEGAMAX_EXACT_CALLS)
    }

    /// `negamax` の本体。`exact_calls` は循環の中を手順ごとに数える呼び出しの上限。
    pub(super) fn negamax_within(
        &self,
        nodes: &BTreeSet<String>,
        exact_calls: usize,
    ) -> Result<Values> {
        Ok(Self::values(&self.propagation(nodes)?, nodes, exact_calls))
    }

    /// 展開した辺で `nodes` の局面を伝播する準備。
    pub(super) fn propagation<'a>(&'a self, nodes: &BTreeSet<String>) -> Result<Propagation<'a>> {
        Propagation::new(
            &self.nodes,
            &self.edge,
            nodes,
            [self.def.draw_for("b"), self.def.draw_for("w")],
        )
    }

    /// 祖先を持たない伝播後の、局面ごとの手の値。
    pub(super) fn values(
        propagation: &Propagation<'_>,
        nodes: &BTreeSet<String>,
        exact_calls: usize,
    ) -> Values {
        let mut evaluator = propagation.evaluator(exact_calls);
        nodes
            .iter()
            .map(|key| {
                let (_, rows) = evaluator.evaluate(key, &mut BTreeSet::new());
                (key.clone(), rows)
            })
            .collect()
    }

    pub fn unresolved(&self, values: &Values) -> Pending {
        let mut pending = BTreeMap::new();
        for (key, rows) in values {
            let Some(edges) = self.edge.get(key).filter(|e| !e.is_empty()) else {
                continue;
            };
            if self.level[key] >= self.def.max_depth()
                || (self.level[key] < self.def.depth && side(key) != self.def.own)
            {
                continue;
            }
            let best = edges
                .iter()
                .map(|m| rows.get(m).copied().unwrap_or(-99999))
                .max()
                .unwrap_or(-99999);
            let un: Vec<_> = self.nodes[key]
                .lines()
                .iter()
                .filter(|p| !edges.contains(&p.mv) && p.cp > best)
                .map(|p| (p.cp, p.mv.clone()))
                .collect();
            if !un.is_empty() {
                pending.insert(key.clone(), un);
            }
        }
        pending
    }

    pub fn rank(
        &self,
        key: &str,
        rows: &BTreeMap<String, i32>,
        moves: impl IntoIterator<Item = String>,
    ) -> Vec<String> {
        rank_moves(&self.nodes[key], rows, moves)
    }
}

/// 局面の先を伸ばさない規則。1 位の値 の絶対値が `stop` 以上の局面を、
/// 木の中のどの手順で辿っても同じ符号で `run` 局面続いた所で止める。根の例外は呼び出し側で扱う。
pub(super) struct StopRule<'a> {
    pub stop: i32,
    pub run: usize,
    pub readings: &'a BTreeMap<String, Reading>,
    pub parents: &'a Parents,
    /// 段 0 の局面 (根) は手順の起点として扱う。
    pub level: &'a BTreeMap<String, usize>,
}

impl StopRule<'_> {
    /// 手番側の `cp` は後手番で符号を反転し、手番をまたいで連続を判定する。
    pub fn over(&self, key: &str, cp: i32) -> Option<bool> {
        let cp = i64::from(cp);
        (cp.abs() >= i64::from(self.stop))
            .then(|| if side(key) == "w" { -cp >= 0 } else { cp >= 0 })
    }

    // 1 位の値を持たない局面 (唯一手・短い読みで飛ばした局面・宣言勝ち) は、止める値に達していないとして連続を切る。
    fn first_over(&self, key: &str) -> Option<bool> {
        self.readings.get(key)?.lines().first().and_then(|pv| self.over(key, pv.cp))
    }

    pub fn stops(&self, key: &str) -> bool {
        self.first_over(key).is_some_and(|positive| self.reaches_run(key, positive))
    }

    /// `key` で値が `cp` (手番側の値) の手を指した先の局面が止まるか。先の局面の 1 位の値を
    /// 手の値とみなし、`key` までの連続に続けて数える。
    pub fn stops_after(&self, key: &str, cp: i32) -> bool {
        let Some(positive) = self.over(key, cp) else {
            return false;
        };
        if self.run <= 1 {
            return true;
        }
        let before = if self.first_over(key) == Some(positive) {
            1 + self.parents_run(key, positive, self.run - 2, &mut BTreeMap::new())
        } else {
            0
        };
        before + 1 >= self.run
    }

    fn reaches_run(&self, key: &str, positive: bool) -> bool {
        self.run <= 1
            || self.parents_run(key, positive, self.run - 1, &mut BTreeMap::new()) + 1 >= self.run
    }

    /// `key` に入る木の中の手順で、`key` の手前に `positive` の向きのしきい値超えが続く局面数の
    /// 最小 (`cap` で打ち切る)。根は手順の起点なので 0。
    pub fn parents_run(
        &self,
        key: &str,
        positive: bool,
        cap: usize,
        memo: &mut BTreeMap<(String, usize), usize>,
    ) -> usize {
        if cap == 0 || self.level.get(key).is_none_or(|level| *level == 0) {
            return 0;
        }
        let Some(parents) = self.parents.get(key).filter(|parents| !parents.is_empty()) else {
            return 0;
        };
        if let Some(&run) = memo.get(&(key.to_owned(), cap)) {
            return run;
        }
        let mut least = cap;
        for parent in parents {
            let run = if self.first_over(parent) == Some(positive) {
                1 + self.parents_run(parent, positive, cap - 1, memo)
            } else {
                0
            };
            least = least.min(run);
            if least == 0 {
                break;
            }
        }
        memo.insert((key.to_owned(), cap), least);
        least
    }
}

/// `edges` の逆引き。
pub(super) fn parents_of(edges: &Edges) -> Result<Parents> {
    let mut parents = Parents::new();
    for (key, moves) in edges {
        for mv in moves {
            parents.entry(child(key, mv)?).or_default().insert(key.clone());
        }
    }
    Ok(parents)
}

fn raw_rows(reading: &Reading) -> BTreeMap<String, i32> {
    reading.lines().iter().map(|p| (p.mv.clone(), p.cp)).collect()
}

fn rank_moves(
    reading: &Reading,
    rows: &BTreeMap<String, i32>,
    moves: impl IntoIterator<Item = String>,
) -> Vec<String> {
    let mp = reading.lines();
    let mut moves: Vec<_> = moves.into_iter().collect();
    moves.sort_by(|a, b| {
        rows.get(b)
            .unwrap_or(&-99999)
            .cmp(rows.get(a).unwrap_or(&-99999))
            .then_with(|| {
                mp.iter()
                    .position(|p| &p.mv == a)
                    .unwrap_or(usize::MAX)
                    .cmp(&mp.iter().position(|p| &p.mv == b).unwrap_or(usize::MAX))
            })
            .then_with(|| a.cmp(b))
    });
    moves
}

pub(super) struct Propagation<'a> {
    readings: &'a BTreeMap<String, Reading>,
    ids: BTreeMap<String, usize>,
    nodes: Vec<PropagationNode>,
}

struct PropagationNode {
    children: Vec<(String, usize)>,
    parents: Vec<usize>,
    cyclic: bool,
    draw: i32,
    outside: Option<i32>,
}

pub(super) struct PropagatedPosition {
    pub value: i32,
    pub best: Option<String>,
    pub rows: BTreeMap<String, i32>,
}

impl<'a> Propagation<'a> {
    /// 展開した辺と、読みの候補手から同じ木に合流する依存を集める。
    pub fn new(
        readings: &'a BTreeMap<String, Reading>,
        edges: &Edges,
        nodes: &BTreeSet<String>,
        draw: [i32; 2],
    ) -> Result<Self> {
        let mut children: BTreeMap<String, Vec<(String, String)>> = BTreeMap::new();
        for key in nodes {
            let moves: BTreeSet<_> = readings[key]
                .lines()
                .iter()
                .map(|p| &p.mv)
                .chain(edges.get(key).into_iter().flatten())
                .collect();
            for mv in moves {
                let c = child(key, mv)?;
                if nodes.contains(&c) {
                    children.entry(key.clone()).or_default().push((mv.clone(), c));
                }
            }
        }
        let ids: BTreeMap<_, _> = nodes.iter().cloned().enumerate().map(|(i, k)| (k, i)).collect();
        let cyclic = cyclic_nodes(&children);
        let mut indexed = Vec::with_capacity(nodes.len());
        for key in nodes {
            let reading = &readings[key];
            let mut rows = raw_rows(reading);
            let links: Vec<_> = children
                .remove(key)
                .unwrap_or_default()
                .into_iter()
                .map(|(mv, k)| {
                    rows.remove(&mv);
                    (mv, ids[&k])
                })
                .collect();
            // 木の外に出る手は、祖先や循環の打ち切りによらず同じ値を返す。
            let mut outside = rows.values().copied().max();
            if outside.is_none() && links.is_empty() && reading.bestmove == "win" {
                outside = reading.multipv.first().map(|p| p.cp);
            }
            indexed.push(PropagationNode {
                children: links,
                parents: Vec::new(),
                cyclic: cyclic.contains(key),
                draw: draw[usize::from(side(key) == "w")],
                outside,
            });
        }
        for parent in 0..indexed.len() {
            for edge in 0..indexed[parent].children.len() {
                let child = indexed[parent].children[edge].1;
                indexed[child].parents.push(parent);
            }
        }
        Ok(Self {
            readings,
            ids,
            nodes: indexed,
        })
    }

    pub(super) fn evaluator(&self, exact_calls: usize) -> Evaluator<'_> {
        let n = self.nodes.len();
        Evaluator {
            propagation: self,
            memo: vec![None; n],
            call_memo: vec![None; n],
            local_entries: Vec::new(),
            path: vec![false; n],
            dependent: vec![false; n],
            ancestors: BTreeSet::new(),
            calls: 0,
            exact_calls,
        }
    }
}

pub(super) struct Evaluator<'a> {
    propagation: &'a Propagation<'a>,
    memo: Vec<Option<i32>>,
    call_memo: Vec<Option<i32>>,
    local_entries: Vec<usize>,
    path: Vec<bool>,
    dependent: Vec<bool>,
    ancestors: BTreeSet<String>,
    calls: usize,
    exact_calls: usize,
}
impl Evaluator<'_> {
    #[cfg(test)]
    pub(super) fn calls(&self) -> usize {
        self.calls
    }

    /// 祖先を含む手順上で、伝播後の値と次に辿る最善手を求める。
    pub fn position(
        &mut self,
        key: &str,
        ancestors: &mut BTreeSet<String>,
    ) -> Option<PropagatedPosition> {
        for i in self.local_entries.drain(..) {
            self.call_memo[i] = None;
        }
        let reading = self.propagation.readings.get(key)?;
        // 祖先が増える間は逆到達集合も増えるだけなので、既知の辺を辿り直さない。
        if !self.ancestors.is_subset(ancestors) {
            self.dependent.fill(false);
        }
        self.ancestors.clone_from(ancestors);
        let mut pending: Vec<_> =
            ancestors.iter().filter_map(|k| self.propagation.ids.get(k).copied()).collect();
        while let Some(i) = pending.pop() {
            if !self.dependent[i] {
                self.dependent[i] = true;
                pending.extend_from_slice(&self.propagation.nodes[i].parents);
            }
        }
        let (value, rows) = self.evaluate(key, ancestors);
        let best = rank_moves(reading, &rows, rows.keys().cloned()).into_iter().next();
        Some(PropagatedPosition { value, best, rows })
    }

    fn evaluate(&mut self, key: &str, path: &mut BTreeSet<String>) -> (i32, BTreeMap<String, i32>) {
        let graph = self.propagation;
        let reading = &graph.readings[key];
        let mut rows = raw_rows(reading);
        let Some(&root) = graph.ids.get(key) else {
            self.calls += 1;
            path.remove(key);
            let value = rows
                .values()
                .copied()
                .max()
                .or_else(|| {
                    reading.multipv.first().filter(|_| reading.bestmove == "win").map(|p| p.cp)
                })
                .unwrap_or(0);
            return (value, rows);
        };
        for k in path.iter() {
            if let Some(&i) = graph.ids.get(k) {
                self.path[i] = true;
            }
        }
        let value = self.visit(root, Some(&mut rows));
        path.remove(key);
        for k in path.iter() {
            if let Some(&i) = graph.ids.get(k) {
                self.path[i] = false;
            }
        }
        (value, rows)
    }

    fn visit(&mut self, i: usize, mut rows: Option<&mut BTreeMap<String, i32>>) -> i32 {
        self.calls += 1;
        self.path[i] = true;
        let node = &self.propagation.nodes[i];
        let mut best = node.outside;
        for (mv, child) in &node.children {
            let child = *child;
            let value = if self.path[child] {
                node.draw
            } else if let Some(v) = if self.dependent[child] {
                self.call_memo[child]
            } else {
                self.memo[child]
            } {
                -v
            } else {
                -self.visit(child, None)
            };
            best = Some(best.map_or(value, |v| v.max(value)));
            if let Some(out) = rows.as_deref_mut() {
                out.insert(mv.clone(), value);
            }
        }
        self.path[i] = false;
        let value = best.unwrap_or(0);
        // 循環内は子を辿り終えた時点の呼び出し数で近似への切り替えを決める。
        if !node.cyclic || self.calls > self.exact_calls {
            if self.dependent[i] {
                if self.call_memo[i].replace(value).is_none() {
                    self.local_entries.push(i);
                }
            } else {
                self.memo[i] = Some(value);
            }
        }
        value
    }
}

impl Tree {
    /// 未読の依存と循環の祖先を除き、残った局面を子から順に一度だけ評価する。
    #[cfg(test)]
    fn prediction_values(&self, work: &mut Work) -> Result<Values> {
        self.prediction_values_report(work, &mut PredictionReport::default())
    }

    fn prediction_values_report(
        &self,
        work: &mut Work,
        report: &mut PredictionReport,
    ) -> Result<Values> {
        let mut keys = Vec::new();
        let mut index = BTreeMap::new();
        for key in self.level.keys() {
            work.tick()?;
            index.insert(key.as_str(), keys.len());
            keys.push(key);
        }
        let n = keys.len();
        let mut edges = vec![Vec::new(); n];
        let mut reverse = vec![Vec::new(); n];
        for (i, key) in keys.iter().enumerate() {
            work.tick()?;
            let Some(reading) = self.nodes.get(*key) else {
                continue;
            };
            let mut moves = BTreeSet::new();
            for mv in reading
                .lines()
                .iter()
                .map(|p| &p.mv)
                .chain(self.edge.get(*key).into_iter().flatten())
            {
                work.tick()?;
                moves.insert(mv);
            }
            for mv in moves {
                work.tick()?;
                let c = child(key, mv)?;
                if let Some(&j) = index.get(c.as_str()) {
                    edges[i].push((mv.clone(), j));
                    reverse[j].push(i);
                }
            }
        }
        let mut seen = vec![false; n];
        let mut order = Vec::new();
        for root in 0..n {
            work.tick()?;
            if seen[root] {
                continue;
            }
            seen[root] = true;
            let mut stack = vec![(root, 0)];
            while let Some((i, next)) = stack.last_mut() {
                work.tick()?;
                if let Some((_, j)) = edges[*i].get(*next) {
                    *next += 1;
                    if !seen[*j] {
                        seen[*j] = true;
                        stack.push((*j, 0));
                    }
                } else {
                    order.push(*i);
                    stack.pop();
                }
            }
        }
        let mut component = vec![usize::MAX; n];
        let mut sizes = Vec::new();
        for &root in order.iter().rev() {
            work.tick()?;
            if component[root] != usize::MAX {
                continue;
            }
            let id = sizes.len();
            let mut size = 0;
            component[root] = id;
            let mut stack = vec![root];
            while let Some(i) = stack.pop() {
                work.tick()?;
                size += 1;
                for &j in &reverse[i] {
                    work.tick()?;
                    if component[j] == usize::MAX {
                        component[j] = id;
                        stack.push(j);
                    }
                }
            }
            sizes.push(size);
        }
        let mut invalid = vec![0u8; n];
        let mut stack = Vec::new();
        for i in 0..n {
            work.tick()?;
            let mut self_loop = false;
            for (_, j) in &edges[i] {
                work.tick()?;
                self_loop |= *j == i;
            }
            invalid[i] = u8::from(!self.nodes.contains_key(keys[i]))
                | (u8::from(sizes[component[i]] > 1 || self_loop) << 1);
            if invalid[i] != 0 {
                stack.push(i);
            }
        }
        while let Some(i) = stack.pop() {
            work.tick()?;
            for &j in &reverse[i] {
                work.tick()?;
                if invalid[j] | invalid[i] != invalid[j] {
                    invalid[j] |= invalid[i];
                    stack.push(j);
                }
            }
        }
        let mut values = Values::new();
        let mut best = vec![0; n];
        for i in order {
            work.tick()?;
            if invalid[i] != 0 {
                if side(keys[i]) == self.def.own
                    && self.level[keys[i]] < self.def.depth
                    && self.edge.get(keys[i]).is_some_and(|e| !e.is_empty())
                {
                    if invalid[i] & 1 != 0 {
                        report.unread.insert(keys[i].clone());
                    }
                    if invalid[i] & 2 != 0 {
                        report.cyclic.insert(keys[i].clone());
                    }
                }
                continue;
            }
            let reading = &self.nodes[keys[i]];
            let mut rows = BTreeMap::new();
            for pv in reading.lines() {
                work.tick()?;
                rows.insert(pv.mv.clone(), pv.cp);
            }
            for (mv, j) in &edges[i] {
                work.tick()?;
                rows.insert(mv.clone(), -best[*j]);
            }
            let mut maximum = None::<i32>;
            for value in rows.values() {
                work.tick()?;
                maximum = Some(maximum.map_or(*value, |old| old.max(*value)));
            }
            best[i] = maximum.unwrap_or_else(|| {
                if reading.bestmove == "win" {
                    reading.multipv.first().map_or(0, |p| p.cp)
                } else {
                    0
                }
            });
            values.insert(keys[i].clone(), rows);
        }
        Ok(values)
    }

    #[cfg(test)]
    fn predict(&self, work: &mut Work) -> Result<Edges> {
        self.predict_report(work, &mut PredictionReport::default())
    }

    fn predict_report(&self, work: &mut Work, report: &mut PredictionReport) -> Result<Edges> {
        let values = self.prediction_values_report(work, report)?;
        let mut predicted = Edges::new();
        for (key, rows) in values {
            work.tick()?;
            if side(&key) != self.def.own || self.level[&key] >= self.def.depth {
                continue;
            }
            let Some(edges) = self.edge.get(&key).filter(|e| !e.is_empty()) else {
                continue;
            };
            let mut best = i32::MIN;
            for mv in edges {
                work.tick()?;
                best = best.max(rows.get(mv).copied().unwrap_or(-99999));
            }
            for pv in self.nodes[&key].lines() {
                work.tick()?;
                if !edges.contains(&pv.mv) && pv.cp > best {
                    predicted.entry(key.clone()).or_default().insert(pv.mv.clone());
                }
            }
        }
        Ok(predicted)
    }

    #[cfg(test)]
    fn shadow(
        &self,
        lines: &[GameLine],
        predicted: Edges,
        cache: &impl Readings,
        work: &mut Work,
    ) -> Result<Self> {
        self.shadow_borrowed(
            lines.iter().map(|(key, ply, moves)| (key.as_str(), *ply, moves.as_slice())),
            predicted,
            cache,
            work,
        )
    }

    fn shadow_borrowed<'a>(
        &self,
        lines: impl IntoIterator<Item = (&'a str, u32, &'a [String])>,
        predicted: Edges,
        cache: &impl Readings,
        work: &mut Work,
    ) -> Result<Self> {
        let mut def = self.def.clone();
        def.rounds = 0;
        def.extend_rounds = 0;
        def.settle_rounds = 0;
        let mut shadow = Self::build_borrowed(def, lines, work)?;
        shadow.legal_cache = self.legal_cache.clone();
        shadow.skip_condition = self.skip_condition.clone();
        shadow.rejected_skips = self.rejected_skips.clone();
        for (key, moves) in self.force.iter().chain(predicted.iter()) {
            work.tick()?;
            for mv in moves {
                work.tick()?;
                shadow.force.entry(key.clone()).or_default().insert(mv.clone());
            }
        }
        shadow.advance_with_work(cache, work, None)?;
        Ok(shadow)
    }

    /// 同じ定義と台帳から影を作る。上限に達した試行の候補は全て捨てる。
    /// 呼び出し側は候補から本体の不足・実行中・失敗上限のキーを除く。
    #[cfg(test)]
    pub fn prefetch(
        &self,
        lines: &[GameLine],
        cache: &impl Readings,
        hold: bool,
        limit: usize,
    ) -> Result<Vec<PrefetchCandidate>> {
        let report = self.prefetch_report_borrowed(
            lines.iter().map(|(key, ply, moves)| (key.as_str(), *ply, moves.as_slice())),
            cache,
            hold,
            limit,
        )?;
        Ok(report.candidates)
    }

    /// 読み終えていない局面の途中の上位の手 (`tops`: 手と 1 位の値) から、親の読みを待たずに
    /// 読み始める子を挙げる。挙げた子も、途中の上位の手があればその全部の手で、台帳の読みが
    /// あれば木と同じ規則で辿る。延長区間ではどちらも 1 位だけを使う。木にある局面と
    /// 読み済みの局面は挙げない。辿る局面が `limit` に達したら浅い段から打ち切る。
    pub fn speculate(
        &self,
        tops: &BTreeMap<String, (Vec<String>, i32, usize)>,
        cache: &impl Readings,
        limit: usize,
    ) -> Vec<PrefetchCandidate> {
        if self.finished || self.failed || self.settle_started() {
            return Vec::new();
        }
        // 合流した局面を浅い段で辿り直せるよう、段の小さい順に処理する。
        let mut pending = BTreeSet::new();
        for (key, (_, _, multipv)) in tops {
            if self.def.multipv.is_none_or(|own| own == *multipv)
                && let Some(&level) = self.level.get(key)
                && level < self.def.max_depth()
                && !self.nodes.contains_key(key)
                && self.reading(cache, key).is_none()
            {
                pending.insert((level, key.clone(), self.ply[key]));
            }
        }
        let mut found: BTreeMap<String, (usize, u32)> = BTreeMap::new();
        // 木の外の局面は親を 1 つ (見つけた手順) だけ持つとみなし、その手順の連続数を引き継ぐ。
        let mut inherited: BTreeMap<String, (bool, usize)> = BTreeMap::new();
        let rule = self.stop_rule();
        let mut visited = 0;
        while let Some((level, key, ply)) = pending.pop_first() {
            if visited >= limit {
                break;
            }
            visited += 1;
            let forced = self.cached_single_legal_move(&key).ok().flatten();
            if level >= self.def.max_depth() && forced.is_none() {
                continue;
            }
            let in_tree = self.level.contains_key(&key);
            let run_at = |cp: i32| {
                let positive = rule.over(&key, cp)?;
                let before = if in_tree {
                    rule.parents_run(&key, positive, self.def.stop_run - 1, &mut BTreeMap::new())
                } else {
                    inherited.get(&key).filter(|(sign, _)| *sign == positive).map_or(0, |r| r.1)
                };
                Some((positive, (before + 1).min(self.def.stop_run)))
            };
            let mut here = None;
            let mut moves: Vec<&str> = Vec::new();
            if let Some(mv) = &forced {
                moves.push(mv);
            } else if !in_tree && let Some(reading) = self.reading(cache, &key) {
                let lines = reading.lines();
                here = lines.first().and_then(|pv| run_at(pv.cp));
                if !lines.is_empty() && here.is_none_or(|(_, run)| run < self.def.stop_run) {
                    let n = if level >= self.def.depth || side(&key) == self.def.own {
                        1
                    } else {
                        self.def.opp_n
                    };
                    moves.extend(lines.iter().take(n).map(|pv| pv.mv.as_str()));
                    if level < self.def.depth {
                        moves.extend(self.game.get(&key).into_iter().flatten().map(String::as_str));
                    }
                }
            } else if let Some((top, best, multipv)) = tops.get(&key)
                && self.def.multipv.is_none_or(|own| own == *multipv)
                && {
                    here = run_at(*best);
                    self.roots.contains_key(&key)
                        || here.is_none_or(|(_, run)| run < self.def.stop_run)
                }
            {
                let n = if level >= self.def.depth {
                    1
                } else {
                    top.len()
                };
                moves.extend(top.iter().take(n).map(String::as_str));
                if level < self.def.depth {
                    moves.extend(self.game.get(&key).into_iter().flatten().map(String::as_str));
                }
            }
            for mv in moves {
                let Ok(next) = child(&key, mv) else {
                    continue;
                };
                let next_level = level + 1;
                if self.level.contains_key(&next)
                    || found.get(&next).is_some_and(|(l, _)| *l <= next_level)
                {
                    continue;
                }
                let next_ply = ply.saturating_add(1);
                match here {
                    Some(run) => inherited.insert(next.clone(), run),
                    None => inherited.remove(&next),
                };
                if let Some(old) = found.insert(next.clone(), (next_level, next_ply)) {
                    pending.remove(&(old.0, next.clone(), old.1));
                }
                pending.insert((next_level, next, next_ply));
            }
        }
        found
            .into_iter()
            .filter(|(key, _)| {
                self.reading(cache, key).is_none()
                    && self.skipped(cache, key).is_none()
                    && self.cached_single_legal_move(key).ok().flatten().is_none()
            })
            .map(|(key, (level, ply))| PrefetchCandidate { key, level, ply })
            .collect()
    }

    /// 入力を複製せず、予算の範囲で影の手順を辿る。
    pub fn prefetch_report_borrowed<'a>(
        &self,
        lines: impl IntoIterator<Item = (&'a str, u32, &'a [String])>,
        cache: &impl Readings,
        hold: bool,
        limit: usize,
    ) -> Result<PredictionReport> {
        let mut report = PredictionReport::default();
        if self.settle_started()
            || hold
            || self.finished
            || self.failed
            || self.def.depth == 0
            || self.round >= self.def.rounds
        {
            return Ok(report);
        }
        let mut work = Work {
            remaining: Some(limit),
        };
        let attempt: Result<Vec<PrefetchCandidate>> = (|| {
            let predicted = self.predict_report(&mut work, &mut report)?;
            let shadow = self.shadow_borrowed(lines, predicted, cache, &mut work)?;
            let mut candidates = Vec::new();
            for (key, level) in shadow.waiting {
                work.tick()?;
                candidates.push(PrefetchCandidate {
                    ply: shadow.ply[&key],
                    key,
                    level,
                });
            }
            Ok(candidates)
        })();
        report.work = limit - work.remaining.unwrap_or(0);
        match attempt {
            Err(err) if err.is::<WorkLimit>() => {
                report.limited = true;
                report.unread.clear();
                report.cyclic.clear();
            }
            result => report.candidates = result?,
        }
        Ok(report)
    }
}

pub(super) fn remove_candidates(out: &Path) -> Result<()> {
    for name in ["own_nodes.tsv", super::output::NODE_MOVES] {
        match std::fs::remove_file(out.join(name)) {
            Ok(()) => {}
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
            Err(err) => return Err(err.into()),
        }
    }
    Ok(())
}
fn push_unique(moves: &mut Vec<String>, mv: &str) {
    if !moves.iter().any(|m| m == mv) {
        moves.push(mv.into());
    }
}

/// 強連結成分の大きさが 2 以上か自己ループを持つ局面 (循環に入る局面) を返す。
fn cyclic_nodes(children: &BTreeMap<String, Vec<(String, String)>>) -> BTreeSet<String> {
    let mut keys: Vec<&str> = Vec::new();
    let mut index = BTreeMap::new();
    for (key, list) in children {
        for name in std::iter::once(key).chain(list.iter().map(|(_, c)| c)) {
            index.entry(name.as_str()).or_insert_with(|| {
                keys.push(name.as_str());
                keys.len() - 1
            });
        }
    }
    let n = keys.len();
    let mut edges = vec![Vec::new(); n];
    let mut reverse = vec![Vec::new(); n];
    let mut self_loop = vec![false; n];
    for (key, list) in children {
        let i = index[key.as_str()];
        for (_, c) in list {
            let j = index[c.as_str()];
            edges[i].push(j);
            reverse[j].push(i);
            self_loop[i] |= i == j;
        }
    }
    let mut seen = vec![false; n];
    let mut order = Vec::with_capacity(n);
    for root in 0..n {
        if seen[root] {
            continue;
        }
        seen[root] = true;
        let mut stack = vec![(root, 0)];
        while let Some((i, next)) = stack.last_mut() {
            if let Some(&j) = edges[*i].get(*next) {
                *next += 1;
                if !seen[j] {
                    seen[j] = true;
                    stack.push((j, 0));
                }
            } else {
                order.push(*i);
                stack.pop();
            }
        }
    }
    let mut component = vec![usize::MAX; n];
    let mut cyclic = BTreeSet::new();
    for &root in order.iter().rev() {
        if component[root] != usize::MAX {
            continue;
        }
        component[root] = root;
        let mut group = Vec::new();
        let mut stack = vec![root];
        while let Some(i) = stack.pop() {
            group.push(i);
            for &j in &reverse[i] {
                if component[j] == usize::MAX {
                    component[j] = root;
                    stack.push(j);
                }
            }
        }
        if group.len() > 1 || self_loop[root] {
            cyclic.extend(group.into_iter().map(|i| keys[i].to_owned()));
        }
    }
    cyclic
}

#[cfg(test)]
pub(super) mod prefetch_tests {
    use super::super::journal::Pv;
    use super::*;
    const ROOT: &str = "4k4/9/9/9/9/9/9/9/4K4 b -";

    fn reading(key: &str, rows: &[(&str, i32)]) -> Reading {
        Reading {
            skipped: None,
            forced_move: None,
            tag: "test".into(),
            key: key.into(),
            ply: 1,
            time_limit_ms: None,
            nodes_limit: Some(1),
            nodes: Some(1),
            sec: 1.0,
            threads: 1,
            hash: 1,
            draw: BTreeMap::new().into(),
            bestmove: rows.first().map_or("resign", |r| r.0).into(),
            multipv: rows
                .iter()
                .map(|(mv, cp)| Pv {
                    mv: (*mv).into(),
                    cp: *cp,
                    depth: 1,
                })
                .collect(),
            milestones: Default::default(),
        }
    }
    fn params() -> TreeParams {
        TreeParams {
            skip: None,
            out: "unused".into(),
            multipv: None,
            nodes: None,
            require_condition: false,
            preferred_fingerprint: None,
            depth: 3,
            opp_n: 1,
            stop: 300,
            stop_run: 1,
            own: "b".into(),
            rounds: 1,
            extend: 0,
            extend_rounds: 1,
            settle_rounds: 0,
            settle_ignore_merged: false,
            extra: vec![],
            draw: 17,
            draw_black: None,
            draw_white: None,
        }
    }
    pub(in crate::book_tree) fn extended_fixture(
        stop_value: i32,
    ) -> (Tree, BTreeMap<String, Reading>, Vec<String>) {
        let mut def = params();
        def.depth = 1;
        def.extend = 3;
        def.opp_n = 3;
        def.extra = vec!["5i6i".into()];
        let moves = ["5i4i", "5a4a", "4i3i", "4a3a"];
        let mut keys = vec![ROOT.to_owned()];
        for mv in moves {
            keys.push(child(keys.last().unwrap(), mv).unwrap());
        }
        let cache = BTreeMap::from([
            (keys[0].clone(), reading(&keys[0], &[("5i4i", 10)])),
            (keys[1].clone(), reading(&keys[1], &[("5a4a", 10), ("5a6a", 0), ("5a5b", -10)])),
            (keys[2].clone(), reading(&keys[2], &[("4i3i", stop_value), ("4i4h", 0)])),
            (keys[3].clone(), reading(&keys[3], &[("4a3a", 10), ("4a4b", 0)])),
            (keys[4].clone(), reading(&keys[4], &[("3i2i", 10)])),
        ]);
        let lines = vec![(ROOT.into(), 1, vec!["5i4i".into(), "5a6a".into()])];
        (Tree::build(def, &lines).unwrap(), cache, keys)
    }

    pub(in crate::book_tree) fn settle_fixture(
        rounds: usize,
    ) -> (Tree, BTreeMap<String, Reading>, Vec<String>) {
        let (base, mut cache, keys) = extended_fixture(10);
        for key in &keys[2..] {
            cache.get_mut(key).unwrap().multipv.truncate(1);
        }
        cache.get_mut(&keys[1]).unwrap().multipv.truncate(2);
        let mut def = base.def;
        def.rounds = 0;
        def.extend_rounds = 0;
        def.settle_rounds = rounds;
        let tree =
            Tree::build(def, &[(ROOT.into(), 1, vec!["5i4i".into(), "5a6a".into()])]).unwrap();
        (tree, cache, keys)
    }

    #[test]
    fn settle_expands_propagated_second_and_resumes_from_cached_reads() {
        for stop in [true, false] {
            let (mut tree, mut cache, keys) = settle_fixture(3);
            let next = child(&keys[1], "5a6a").unwrap();
            assert_eq!(tree.advance(&cache).unwrap(), vec![(next.clone(), 2)]);
            assert_eq!(tree.settle_rounds_used, 1);
            assert_eq!(tree.round, 0);
            assert_eq!(tree.advance(&cache).unwrap(), vec![(next.clone(), 2)]);
            cache.insert(next.clone(), reading(&next, &[("4i3i", if stop { -300 } else { -10 })]));
            if !stop {
                let last = child(&next, "4i3i").unwrap();
                assert_eq!(tree.advance(&cache).unwrap(), vec![(last.clone(), 3)]);
                cache.insert(last.clone(), reading(&last, &[("6a7a", 10)]));
                let cap = child(&last, "6a7a").unwrap();
                assert_eq!(tree.advance(&cache).unwrap(), vec![(cap.clone(), 4)]);
                cache.insert(cap.clone(), reading(&cap, &[("3i2i", -10)]));
            }
            assert!(tree.advance(&cache).unwrap().is_empty());
            assert!(tree.finished);
            assert!(super::super::lines::unsettled(&tree).unwrap().is_empty());
            let mut resumed = Tree::build(tree.def.clone(), &tree.game_lines).unwrap();
            assert!(resumed.advance(&cache).unwrap().is_empty());
            assert_eq!(resumed.edge, tree.edge);
            assert_eq!(resumed.level, tree.level);
            assert_eq!(resumed.settle_rounds_used, tree.settle_rounds_used);
            assert_eq!(resumed.round_reports, tree.round_reports);
        }
    }

    #[test]
    fn settle_ignores_rounds_that_only_merge() {
        for ignore in [false, true] {
            let (base, mut cache, keys) = settle_fixture(1);
            let mut def = base.def;
            def.extend = 20;
            def.settle_ignore_merged = ignore;
            cache.insert(keys[4].clone(), reading(&keys[4], &[("3i2i", 300)]));
            cache.insert(
                keys[1].clone(),
                reading(&keys[1], &[("5a4a", 10), ("5a6a", 0), ("5a5b", -10)]),
            );
            let mut key = child(&keys[1], "5a6a").unwrap();
            for mv in ["4i3i", "6a5a", "3i3h", "5a4a", "3h3i"] {
                assert!(!keys.contains(&key));
                cache.insert(key.clone(), reading(&key, &[(mv, 0)]));
                key = child(&key, mv).unwrap();
            }
            assert_eq!(key, keys[3]);
            let stopped = child(&keys[1], "5a5b").unwrap();
            let mut tree = Tree::build(def, &base.game_lines).unwrap();
            if ignore {
                assert_eq!(tree.advance(&cache).unwrap(), vec![(stopped.clone(), 2)]);
                assert_eq!((tree.settle_rounds_used, tree.settle_rounds_merged), (1, 1));
                cache.insert(stopped.clone(), reading(&stopped, &[("4i3i", 300)]));
            }
            assert!(tree.advance(&cache).unwrap().is_empty());
            assert!(tree.finished);
            assert_eq!(tree.settle_rounds_used, 1);
            assert_eq!(tree.settle_rounds_merged, 1);
            let left = super::super::lines::unsettled(&tree).unwrap();
            assert_eq!(left.is_empty(), ignore);
            let mut resumed = Tree::build(tree.def.clone(), &tree.game_lines).unwrap();
            assert!(resumed.advance(&cache).unwrap().is_empty());
            assert_eq!(resumed.edge, tree.edge);
            assert_eq!(resumed.settle_rounds_used, tree.settle_rounds_used);
            assert_eq!(resumed.settle_rounds_merged, tree.settle_rounds_merged);
        }
    }

    #[test]
    fn only_lines_reaching_older_positions_are_merges() {
        let (base, _, _) = settle_fixture(1);
        let mut tree = Tree::build(base.def, &base.game_lines).unwrap();
        let mut keys = vec![ROOT.to_owned()];
        for mv in ["5i4i", "5a4a", "4i5i", "4a5a"] {
            let key = keys.last().unwrap();
            tree.rule.insert(key.clone(), BTreeSet::from([mv.to_owned()]));
            keys.push(child(key, mv).unwrap());
        }
        assert_eq!(keys.pop().unwrap(), keys[0]);
        let added = |range: std::ops::Range<usize>| keys[range].iter().cloned().collect();
        assert!(tree.only_merges(&added(0..0)).unwrap());
        assert!(tree.only_merges(&added(1..4)).unwrap());
        assert!(!tree.only_merges(&added(0..4)).unwrap(), "その回の局面だけの循環");
        tree.rule.insert(keys[3].clone(), BTreeSet::new());
        assert!(!tree.only_merges(&added(1..4)).unwrap(), "STOP");
        tree.rule.remove(&keys[3]);
        assert!(!tree.only_merges(&added(1..4)).unwrap(), "段の上限");
        tree.rule.insert(keys[1].clone(), BTreeSet::from(["5a5b".to_owned()]));
        assert!(!tree.only_merges(&added(1..4)).unwrap(), "合流と段の上限");
    }

    #[test]
    fn settle_rounds_including_merges_stop_at_the_hard_limit() {
        let limit = super::super::targets::MAX_SETTLE_ROUNDS;
        for (merged, settled) in [(limit - 2, true), (limit - 1, false)] {
            let (base, mut cache, keys) = settle_fixture(3);
            let mut def = base.def;
            def.extend = 20;
            def.settle_ignore_merged = true;
            cache.insert(keys[4].clone(), reading(&keys[4], &[("3i2i", 300)]));
            cache.insert(
                keys[1].clone(),
                reading(&keys[1], &[("5a4a", 10), ("5a6a", 0), ("5a5b", -1)]),
            );
            let first = child(&keys[1], "5a6a").unwrap();
            let second = child(&keys[1], "5a5b").unwrap();
            let mut tree = Tree::build(def, &base.game_lines).unwrap();
            assert_eq!(tree.advance(&cache).unwrap(), vec![(first.clone(), 2)]);
            tree.settle_rounds_merged = merged;
            for key in [&first, &second] {
                cache.insert(key.clone(), reading(key, &[("4i3i", 300)]));
            }
            assert!(tree.advance(&cache).unwrap().is_empty());
            assert!(tree.finished);
            assert_eq!(tree.settle_rounds_used, if settled { 2 } else { 1 });
            assert_eq!(super::super::lines::unsettled(&tree).unwrap().is_empty(), settled);
        }
    }

    #[test]
    fn settle_traces_game_moves_beyond_normal_depth_and_cycles() {
        let (base, mut cache, keys) = settle_fixture(3);
        let mut def = base.def;
        def.draw_black = Some(-30);
        def.draw_white = Some(70);
        let back = child(&keys[2], "4i5i").unwrap();
        cache.insert(keys[2].clone(), reading(&keys[2], &[("4i5i", 10)]));
        cache.insert(keys[1].clone(), reading(&keys[1], &[("5a4a", 10)]));
        cache.insert(back.clone(), reading(&back, &[("4a5a", 10), ("4a3a", 40)]));
        let moves = ["5i4i", "5a4a", "4i5i", "4a5a"].map(str::to_owned).to_vec();
        let mut tree = Tree::build(def.clone(), &[(ROOT.into(), 1, moves.clone())]).unwrap();
        assert!(tree.advance(&cache).unwrap().is_empty());
        assert_eq!(tree.settle_rounds_used, 0);
        assert!(super::super::lines::unsettled(&tree).unwrap().is_empty());
        let mut moves = moves;
        moves[3] = "4a3a".into();
        let mut tree = Tree::build(def, &[(ROOT.into(), 1, moves)]).unwrap();
        let next = child(&back, "4a3a").unwrap();
        assert_eq!(tree.advance(&cache).unwrap(), vec![(next.clone(), 4)]);
        assert_eq!(tree.settle_rounds_used, 1);
        cache.insert(next.clone(), reading(&next, &[("5i6i", 10)]));
        assert!(tree.advance(&cache).unwrap().is_empty());
        assert!(super::super::lines::unsettled(&tree).unwrap().is_empty());
    }

    #[test]
    fn extension_follows_only_first_move_without_rounds() {
        let (mut tree, cache, keys) = extended_fixture(10);
        tree.def.rounds = 0;
        tree.def.extend_rounds = 0;
        assert!(tree.advance(&cache).unwrap().is_empty());
        assert!(tree.finished);
        assert_eq!(tree.level.len(), 5);
        assert_eq!(tree.level[&keys[4]], 4);
        for key in &keys[..4] {
            assert_eq!(tree.edge[key].len(), 1);
        }
        assert!(!tree.edge.contains_key(&keys[4]));
        let values = BTreeMap::from([(
            keys[2].clone(),
            BTreeMap::from([("4i3i".into(), -500), ("4i4h".into(), 0)]),
        )]);
        assert_eq!(tree.unresolved(&values)[&keys[2]], vec![(0, "4i4h".into())]);
        assert!(tree.force.is_empty());
        assert_eq!(tree.round, 0);
    }

    #[test]
    fn extension_force_propagates_deep_values_for_both_sides() {
        for own in ["b", "w"] {
            let (mut tree, mut cache, keys) = extended_fixture(10);
            tree.def.own = own.into();
            tree.def.rounds = 0;
            tree.def.extra.clear();
            for key in &keys {
                cache.get_mut(key).unwrap().multipv.truncate(1);
            }
            cache.get_mut(&keys[1]).unwrap().multipv =
                reading(&keys[1], &[("5a4a", 10), ("5a6a", 0)]).multipv;
            cache.get_mut(&keys[4]).unwrap().multipv[0].cp = 290;
            let alternative = child(&keys[1], "5a6a").unwrap();
            cache.insert(alternative.clone(), reading(&alternative, &[("4i3i", 350)]));
            assert!(tree.advance(&cache).unwrap().is_empty());
            assert_eq!(tree.force[&keys[1]], BTreeSet::from(["5a6a".into()]));
            assert_eq!(tree.level[&alternative], 2);
            assert!(tree.edge[&alternative].is_empty());
            let values = tree.negamax(&tree.reach(&tree.edge)).unwrap();
            assert_eq!(values[ROOT]["5i4i"], 290);
            assert!(tree.unresolved(&values).is_empty());
        }
    }

    #[test]
    fn extension_unresolved_does_not_block_registration() {
        let (mut tree, cache, keys) = extended_fixture(10);
        let out = tempfile::tempdir().unwrap();
        tree.def.out = out.path().into();
        tree.def.rounds = 0;
        tree.def.extend_rounds = 0;
        assert!(tree.advance(&cache).unwrap().is_empty());
        assert!(tree.write_outputs().unwrap());
        let status: serde_json::Value = serde_json::from_slice(
            &std::fs::read(out.path().join("registration_status.json")).unwrap(),
        )
        .unwrap();
        assert_eq!(status["ready"], true);
        assert!(status["unresolved"].get(&keys[3]).is_some());
        let text = std::fs::read_to_string(out.path().join("node_moves.tsv")).unwrap();
        let extended = super::super::register::parse_node_moves(&text, 0, None).unwrap();
        assert_eq!(extended[ROOT].remaining, 1);
        assert_eq!(extended[&keys[1]].remaining, 0);
        assert_eq!(extended[&keys[1]].moves[0].value_kind, "tree:1");
        let mut broad = extended.clone();
        broad.get_mut(ROOT).unwrap().remaining = 8;
        broad.get_mut(ROOT).unwrap().tree = 1;
        super::super::register::merge(&mut broad, extended);
        assert_eq!(broad[ROOT].tree, 1);
    }

    /// `values` は根の次から段の上限までの各局面の 1 位の値。
    fn run_line(stop_run: usize, values: &[i32]) -> (Tree, BTreeMap<String, Reading>, Vec<String>) {
        let mut def = params();
        def.depth = values.len();
        def.rounds = 0;
        def.stop_run = stop_run;
        let moves = ["5i4i", "5a4a", "4i3i", "4a3a", "3i2i", "3a2a", "2i1i"];
        let mut keys = vec![ROOT.to_owned()];
        let mut cache = BTreeMap::new();
        for (i, mv) in moves.iter().enumerate().take(values.len() + 1) {
            let key = keys[i].clone();
            let black = if i == 0 { 0 } else { values[i - 1] };
            let cp = if side(&key) == "w" { -black } else { black };
            cache.insert(key.clone(), reading(&key, &[(mv, cp)]));
            keys.push(child(&key, mv).unwrap());
        }
        (Tree::build(def, &[(ROOT.into(), 1, vec![])]).unwrap(), cache, keys)
    }

    #[test]
    fn stop_run_counts_consecutive_positions_of_the_same_sign() {
        let (mut tree, cache, keys) = run_line(1, &[400, 400, 0]);
        assert!(tree.advance(&cache).unwrap().is_empty());
        assert_eq!(tree.level.len(), 2);
        assert!(tree.stops(&keys[1]));

        let (mut tree, cache, keys) = run_line(2, &[400, 400, 0]);
        assert!(tree.advance(&cache).unwrap().is_empty());
        assert_eq!(tree.level.len(), 3);
        assert!(!tree.stops(&keys[1]));
        assert!(tree.stops(&keys[2]));
        assert!(tree.edge[&keys[2]].is_empty());

        let (mut tree, cache, keys) = run_line(2, &[400, -400, -400, 0]);
        assert!(tree.advance(&cache).unwrap().is_empty());
        assert_eq!(tree.level.len(), 4);
        assert!(!tree.stops(&keys[2]));
        assert!(tree.stops(&keys[3]));

        let (mut tree, cache, _) = run_line(2, &[400, 0, 400, 0, 400, 0]);
        assert!(tree.advance(&cache).unwrap().is_empty());
        assert_eq!(tree.level.len(), 7);

        let (mut tree, mut cache, keys) = run_line(2, &[400, 0]);
        cache.get_mut(ROOT).unwrap().multipv[0].cp = 400;
        assert!(tree.advance(&cache).unwrap().is_empty());
        assert_eq!(tree.level.len(), 2);
        assert!(tree.stops(&keys[1]));
    }

    /// 根から 2 通りの手順で合流する局面 (`keys[5]`) と、その先の 2 局面。
    pub(in crate::book_tree) fn merge_tree(
        stop_run: usize,
        a: [i32; 2],
        b: [i32; 2],
        tail: [i32; 3],
    ) -> (Tree, BTreeMap<String, Reading>, Vec<String>) {
        let mut def = params();
        def.depth = 5;
        def.rounds = 0;
        def.stop_run = stop_run;
        let a1 = child(ROOT, "5i4i").unwrap();
        let a2 = child(&a1, "5a4a").unwrap();
        let b1 = child(ROOT, "5i4h").unwrap();
        let b2 = child(&b1, "5a4a").unwrap();
        let merged = child(&a2, "4i3h").unwrap();
        assert_eq!(merged, child(&b2, "4h3h").unwrap());
        let next = child(&merged, "4a3a").unwrap();
        let last = child(&next, "3h2h").unwrap();
        let keys = vec![ROOT.to_owned(), a1, a2, b1, b2, merged, next, last];
        let signed = |key: &str, black: i32| if side(key) == "w" { -black } else { black };
        let rows: [(&str, &str, i32); 7] = [
            (&keys[1], "5a4a", a[0]),
            (&keys[2], "4i3h", a[1]),
            (&keys[3], "5a4a", b[0]),
            (&keys[4], "4h3h", b[1]),
            (&keys[5], "4a3a", tail[0]),
            (&keys[6], "3h2h", tail[1]),
            (&keys[7], "2h1h", tail[2]),
        ];
        let mut cache =
            BTreeMap::from([(ROOT.to_owned(), reading(ROOT, &[("5i4i", 0), ("5i4h", 0)]))]);
        for (key, mv, black) in rows {
            cache.insert(key.to_owned(), reading(key, &[(mv, signed(key, black))]));
        }
        (Tree::build(def, &[(ROOT.into(), 1, vec![])]).unwrap(), cache, keys)
    }

    #[test]
    fn stop_run_stops_a_merge_only_when_every_parent_continues_the_run() {
        let (mut tree, cache, keys) = merge_tree(2, [0, 400], [0, 0], [400, 0, 0]);
        assert!(tree.advance(&cache).unwrap().is_empty());
        assert_eq!(tree.parents[&keys[5]], BTreeSet::from([keys[2].clone(), keys[4].clone()]));
        assert!(!tree.stops(&keys[5]));
        assert!(tree.level.contains_key(&keys[6]));

        let (mut tree, cache, keys) = merge_tree(2, [0, 400], [0, 400], [400, 0, 0]);
        assert!(tree.advance(&cache).unwrap().is_empty());
        assert!(tree.stops(&keys[5]));
        assert!(!tree.level.contains_key(&keys[6]));
    }

    /// `late` の読みだけを後から渡して木を組み、全部を一度に渡した木と比べる。
    fn assert_same_tree_when_read_late(
        build: impl Fn() -> (Tree, BTreeMap<String, Reading>, Vec<String>),
        late: usize,
        revived: usize,
    ) {
        let (mut whole, cache, keys) = build();
        assert!(whole.advance(&cache).unwrap().is_empty());
        assert!(whole.level.contains_key(&keys[revived + 1]));

        let (mut tree, cache, keys) = build();
        let mut early = cache.clone();
        early.remove(&keys[late]);
        let missing = tree.advance(&early).unwrap();
        assert!(missing.iter().any(|(key, _)| key == &keys[late]));
        assert!(tree.stops(&keys[revived]));
        assert!(!tree.level.contains_key(&keys[revived + 1]));
        assert!(tree.advance(&cache).unwrap().is_empty());
        assert!(!tree.stops(&keys[revived]));
        assert_eq!(
            (&tree.level, &tree.edge, &tree.parents),
            (&whole.level, &whole.edge, &whole.parents)
        );
    }

    #[test]
    fn stop_run_revives_a_grandchild_when_an_ancestor_gains_a_breaking_parent() {
        assert_same_tree_when_read_late(|| merge_tree(3, [0, 400], [0, 0], [400, 400, 0]), 4, 6);
    }

    fn fixture() -> (Tree, Vec<GameLine>, BTreeMap<String, Reading>) {
        let a = child(ROOT, "5i4i").unwrap();
        let c = child(ROOT, "5i5h").unwrap();
        let second = child(&a, "5a4a").unwrap();
        let lines = vec![(ROOT.into(), 11, vec![]), (second, 7, vec![])];
        let cache = BTreeMap::from([
            (ROOT.into(), reading(ROOT, &[("5i4i", 100), ("5i5h", 80), ("5i6i", 60)])),
            (a.clone(), reading(&a, &[("5a5b", 500)])),
            (c.clone(), reading(&c, &[("5a5b", 500)])),
        ]);
        let mut tree = Tree::build(params(), &lines).unwrap();
        tree.advance(&cache).unwrap();
        (tree, lines, cache)
    }
    fn unlimited() -> Work {
        Work { remaining: None }
    }
    fn normalized(edges: &Edges) -> Edges {
        edges
            .iter()
            .filter(|(_, e)| !e.is_empty())
            .map(|(k, e)| (k.clone(), e.clone()))
            .collect()
    }
    fn assert_shadow(tree: &Tree, shadow: &Tree) {
        assert_eq!(tree.nodes.keys().collect::<Vec<_>>(), shadow.nodes.keys().collect::<Vec<_>>());
        assert_eq!(tree.level, shadow.level);
        assert_eq!(tree.ply, shadow.ply);
        assert_eq!(normalized(&tree.edge), normalized(&shadow.edge));
        assert_eq!(normalized(&tree.rule), normalized(&shadow.rule));
        assert_eq!(tree.candidates, shadow.candidates);
        assert_eq!(tree.compare, shadow.compare);
    }

    #[test]
    fn prediction_uses_raw_unexpanded_move_and_does_not_mutate_tree() {
        let (tree, lines, cache) = fixture();
        let before = format!("{tree:?}");
        let before_cache = tree.legal_cache.lock().unwrap().clone();
        let predicted = tree.predict(&mut unlimited()).unwrap();
        assert_eq!(predicted[ROOT], BTreeSet::from(["5i6i".into()]));
        let shadow = tree.shadow(&lines, predicted, &cache, &mut unlimited()).unwrap();
        assert!(tree.nodes.keys().all(|k| shadow.nodes.contains_key(k)));
        let candidates = tree.prefetch(&lines, &cache, false, PREFETCH_WORK).unwrap();
        let b = child(ROOT, "5i6i").unwrap();
        assert!(candidates.contains(&PrefetchCandidate {
            key: b.clone(),
            level: 1,
            ply: 12
        }));
        // 判定キャッシュの追加は、木の展開状態の変更とは区別する。
        let cached = std::mem::replace(&mut *tree.legal_cache.lock().unwrap(), before_cache);
        assert_eq!(cached.get(&b), Some(&None));
        assert_eq!(format!("{tree:?}"), before);
        *tree.legal_cache.lock().unwrap() = cached;
        assert_shadow(&tree, &tree.shadow(&lines, Edges::new(), &cache, &mut unlimited()).unwrap());
    }

    pub(in crate::book_tree) fn external_ancestor_fixture()
    -> (BTreeMap<String, Reading>, Vec<String>) {
        let moves = ["5i4i", "5a4a", "4i4h", "4a4b", "4h5i", "4b5a"];
        let mut keys = vec![ROOT.to_owned()];
        for mv in moves {
            keys.push(child(keys.last().unwrap(), mv).unwrap());
        }
        assert_eq!(keys[6], keys[0]);
        keys.pop();
        let mut readings: BTreeMap<_, _> = keys
            .iter()
            .zip(moves)
            .map(|(key, mv)| (key.clone(), reading(key, &[(mv, 0)])))
            .collect();
        readings.insert(keys[1].clone(), reading(&keys[1], &[("5a6a", 100)]));
        readings.insert(keys[5].clone(), reading(&keys[5], &[("4b5a", 0), ("4b3b", 40)]));
        (readings, keys)
    }

    pub(in crate::book_tree) fn branching_cycle_fixture() -> BTreeMap<String, Reading> {
        let black = [
            "5i4i", "4i3i", "3i3h", "3h3g", "3g4g", "4g5g", "5g5h", "5h5i",
        ];
        let white = [
            "5a4a", "4a3a", "3a3b", "3b3c", "3c4c", "4c5c", "5c5b", "5b5a",
        ];
        let mut readings = BTreeMap::new();
        let mut pending = vec![(ROOT.to_owned(), 0, 0)];
        while let Some((key, b, w)) = pending.pop() {
            if readings.contains_key(&key) {
                continue;
            }
            let (moves, index) = if side(&key) == "b" {
                (&black, b)
            } else {
                (&white, w)
            };
            let forward = moves[index];
            let previous = moves[(index + 7) % 8];
            let backward = format!("{}{}", &previous[2..], &previous[..2]);
            for (mv, next) in [
                (forward, (index + 1) % 8),
                (backward.as_str(), (index + 7) % 8),
            ] {
                let (b, w) = if side(&key) == "b" {
                    (next, w)
                } else {
                    (b, next)
                };
                pending.push((child(&key, mv).unwrap(), b, w));
            }
            readings.insert(key.clone(), reading(&key, &[(forward, 0), (&backward, 0)]));
        }
        readings
    }

    #[test]
    fn propagation_overwrites_internal_moves_and_keeps_negative_exits() {
        let next = child(ROOT, "5i4i").unwrap();
        let last = child(&next, "5a4a").unwrap();
        let readings = BTreeMap::from([
            (ROOT.into(), reading(ROOT, &[("5i4i", 900), ("5i6i", -40)])),
            (next.clone(), reading(&next, &[("5a4a", 800), ("5a6a", 30)])),
            (last.clone(), reading(&last, &[("4i3i", 20)])),
        ]);
        let nodes = readings.keys().cloned().collect();
        let graph = Propagation::new(&readings, &Edges::new(), &nodes, [-25, 65]).unwrap();
        let mut evaluator = graph.evaluator(0);
        let root = evaluator.position(ROOT, &mut BTreeSet::new()).unwrap();
        assert_eq!(root.value, -30);
        assert_eq!(root.best.as_deref(), Some("5i4i"));
        let repeated = evaluator.position(ROOT, &mut BTreeSet::from([last])).unwrap();
        assert_eq!(repeated.rows["5i4i"], -65);
        assert_eq!(repeated.value, -40);
        assert_eq!(evaluator.position(ROOT, &mut BTreeSet::new()).unwrap().rows, root.rows);
    }

    #[test]
    fn shared_memo_respects_ancestors_outside_evaluation_edges() {
        let (readings, keys) = external_ancestor_fixture();
        let graph =
            Propagation::new(&readings, &Edges::new(), &keys.iter().cloned().collect(), [-30, 70])
                .unwrap();
        assert!(graph.nodes.iter().all(|node| !node.cyclic));
        for limit in [0, usize::MAX] {
            let mut shared = graph.evaluator(limit);
            for key in [&keys[0], &keys[2]] {
                shared.position(key, &mut BTreeSet::new()).unwrap();
            }
            let ancestors: BTreeSet<_> = keys[..3].iter().cloned().collect();
            let expected =
                graph.evaluator(limit).position(&keys[3], &mut ancestors.clone()).unwrap();
            assert_eq!(expected.value, 70);
            let actual = shared.position(&keys[3], &mut ancestors.clone()).unwrap();
            assert_eq!(actual.value, expected.value);
            assert_eq!(actual.rows, expected.rows);
            assert_eq!(actual.best, expected.best);
            let empty = graph.evaluator(limit).position(&keys[3], &mut BTreeSet::new()).unwrap();
            let actual = shared.position(&keys[3], &mut BTreeSet::new()).unwrap();
            assert_eq!(actual.rows, empty.rows);
            let mut fresh = graph.evaluator(limit);
            fresh.position(&keys[3], &mut ancestors.clone()).unwrap();
            assert_eq!(fresh.position(&keys[3], &mut BTreeSet::new()).unwrap().rows, empty.rows);
            for indices in [
                vec![0],
                vec![0, 1],
                vec![0, 1],
                vec![0, 1, 2],
                vec![2],
                vec![],
            ] {
                let ancestors: BTreeSet<_> = indices.into_iter().map(|i| keys[i].clone()).collect();
                let expected =
                    graph.evaluator(limit).position(&keys[3], &mut ancestors.clone()).unwrap();
                let actual = shared.position(&keys[3], &mut ancestors.clone()).unwrap();
                assert_eq!(actual.rows, expected.rows);
            }
        }
    }

    #[test]
    fn cyclic_nodes_are_members_of_cycles_and_self_loops() {
        let edge = |a: &str, b: &str| (format!("{a}{b}"), b.to_owned());
        let children = BTreeMap::from([
            ("a".to_owned(), vec![edge("a", "b")]),
            ("b".to_owned(), vec![edge("b", "c"), edge("b", "d")]),
            ("c".to_owned(), vec![edge("c", "a")]),
            ("d".to_owned(), vec![edge("d", "e")]),
            ("e".to_owned(), vec![edge("e", "e")]),
        ]);
        assert_eq!(cyclic_nodes(&children), BTreeSet::from(["a", "b", "c", "e"].map(String::from)));
    }

    #[test]
    fn memoized_values_equal_negamax_on_acyclic_dependencies() {
        let (tree, _, _) = fixture();
        let nodes = tree.nodes.keys().cloned().collect();
        assert_eq!(
            tree.prediction_values(&mut unlimited()).unwrap(),
            tree.negamax(&nodes).unwrap()
        );
    }

    #[test]
    fn budget_stops_build_graph_and_expansion_without_partial_candidates() {
        let (tree, lines, cache) = fixture();
        for limit in 0..30 {
            assert!(tree.prefetch(&lines, &cache, false, limit).unwrap().is_empty());
        }
        let mut work = Work { remaining: Some(2) };
        let long = vec![(ROOT.into(), 1, vec!["5i4i".into(), "5a4a".into(), "4i5i".into()])];
        assert!(Tree::build_with_work(params(), &long, &mut work).unwrap_err().is::<WorkLimit>());
        assert_eq!(work.remaining, Some(0));
        let mut shadow = Tree::build(params(), &lines).unwrap();
        let mut work = Work { remaining: Some(2) };
        assert!(shadow.advance_with_work(&cache, &mut work, None).unwrap_err().is::<WorkLimit>());
        assert_eq!(work.remaining, Some(0));
        let mut work = Work { remaining: Some(2) };
        assert!(tree.prediction_values(&mut work).unwrap_err().is::<WorkLimit>());
        assert_eq!(work.remaining, Some(0));
    }

    #[test]
    fn shadow_matches_each_partial_layer_with_force_stop_and_multiple_roots() {
        let (original, mut lines, mut full) = fixture();
        lines[0].2 = vec!["5i4i".into(), "5a4a".into(), "4i5i".into()];
        let second = lines[1].0.clone();
        full.insert(second.clone(), reading(&second, &[("4i5i", 500)]));
        let mut tree = Tree::build(original.def, &lines).unwrap();
        tree.def.rounds = 0;
        tree.def.extend_rounds = 0;
        tree.force.insert(second, BTreeSet::from(["4i5i".into()]));
        let mut cache = BTreeMap::new();
        for _ in 0..5 {
            let missing = tree.advance(&cache).unwrap();
            assert_shadow(
                &tree,
                &tree.shadow(&lines, Edges::new(), &cache, &mut unlimited()).unwrap(),
            );
            for (key, _) in missing {
                cache.insert(
                    key.clone(),
                    full.get(&key).cloned().unwrap_or_else(|| reading(&key, &[])),
                );
            }
        }
    }

    #[test]
    fn tree_prefers_its_condition_and_waits_for_exact_when_required() {
        struct Cache {
            old: Reading,
            own: Option<Reading>,
        }
        impl Readings for Cache {
            fn get(&self, key: &str) -> Option<&Reading> {
                (key == ROOT).then_some(self.own.as_ref().unwrap_or(&self.old))
            }
            fn get_preferred(&self, key: &str, preferred: Option<&str>) -> Option<&Reading> {
                if key != ROOT {
                    return None;
                }
                if preferred == Some("old") {
                    Some(&self.old)
                } else {
                    self.get(key)
                }
            }
            fn condition(&self, key: &str, preferred: Option<&str>) -> Option<&str> {
                self.get_preferred(key, preferred)?;
                Some(if preferred == Some("old") || self.own.is_none() {
                    "old"
                } else {
                    "own"
                })
            }
            fn has_exact(&self, key: &str, fp: &str) -> bool {
                key == ROOT && (fp == "old" || fp == "own" && self.own.is_some())
            }
        }
        let mut cache = Cache {
            old: reading(ROOT, &[("5i4i", 100)]),
            own: None,
        };
        let mut def = params();
        def.depth = 0;
        def.preferred_fingerprint = Some("own".into());
        let lines = vec![(ROOT.into(), 1, vec![])];
        let mut fallback = Tree::build(def.clone(), &lines).unwrap();
        assert!(fallback.advance(&cache).unwrap().is_empty());
        assert_eq!(fallback.reading_conditions, BTreeSet::from([Some("old".into())]));
        def.require_condition = true;
        let mut exact = Tree::build(def.clone(), &lines).unwrap();
        assert_eq!(exact.advance(&cache).unwrap(), vec![(ROOT.into(), 0)]);
        assert_eq!(exact.advance(&cache).unwrap(), vec![(ROOT.into(), 0)]);
        cache.own = Some(reading(ROOT, &[("5i5h", 200)]));
        assert!(exact.advance(&cache).unwrap().is_empty());
        assert_eq!(exact.nodes[ROOT].bestmove, "5i5h");
        assert_eq!(exact.reading_conditions, BTreeSet::from([Some("own".into())]));
        def.require_condition = false;
        def.preferred_fingerprint = Some("old".into());
        let mut preferred = Tree::build(def, &lines).unwrap();
        preferred.advance(&cache).unwrap();
        assert_eq!(preferred.nodes[ROOT].bestmove, "5i4i");
        assert_eq!(preferred.reading_conditions, BTreeSet::from([Some("old".into())]));
    }
}
