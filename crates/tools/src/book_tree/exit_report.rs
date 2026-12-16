//! 版ごとの出口の報告。walk の止まりと伝播の切れ目を分類し、出口から元データの一本道を辿る。

use super::audit::reject_same_file;
use super::master_index::MasterIndex;
use super::master_table::mean_eval;
use super::model::{child, side};
use super::queue_review::{TreeState, tree_states};
use super::reply_graph::HIRATE_KEY;
use super::schema::Schema;
use super::targets::{Line, MAX_DEPTH, MAX_PRIORITY, MAX_STOP_RUN, Opts};
use super::walk::{Excluded, check_tag, queue_id, queue_positions};
use crate::book_db::{child_position_after_move, position_from_sfen, strip_ply};
use crate::kif::usi_moves_to_short_kif;
use anyhow::{Context, Result, ensure};
use clap::Args;
use rshogi_core::movegen::{MoveList, generate_legal_all};
use rshogi_core::position::Position;
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;
use std::fs::File;
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};

#[derive(Args, Debug)]
pub(super) struct ExitReportArgs {
    /// 定跡の元データの表 (TSV)。RAMU の最後の手の値と出所を引き、出口の先を辿る
    #[arg(long)]
    master: PathBuf,
    /// 語彙と読み条件の表を置いたディレクトリ
    #[arg(long)]
    schema: Option<PathBuf>,
    /// `master walk --table` の表 (先手・後手の両方を含めてよい)
    #[arg(long)]
    walk: PathBuf,
    /// 自分が main だけを指す walk で、止まりの局面も含めて alt の手を報告する
    #[arg(long)]
    own_alts: bool,
    /// `master rejoin --table` の表
    #[arg(long)]
    rejoin: Option<PathBuf>,
    /// `master audit --bridge-replies --bridge-table` の表
    #[arg(long, requires = "bridge_audit")]
    bridge: Option<PathBuf>,
    /// 同じ audit の `--table` (main が 1 位から負ける差)
    #[arg(long, requires = "bridge")]
    bridge_audit: Option<PathBuf>,
    /// 台の受付と進みの写し (NAME=DIR、繰り返し可)。DONE の木を照合する
    #[arg(long = "box")]
    box_specs: Vec<String>,
    /// 受付管理から書き出した写し (NAME=DIR、繰り返し可)。貸し出し前の待ちも照合する
    #[arg(long = "queue-box")]
    queue_box_specs: Vec<String>,
    /// 出口 (walk の止まり) を載せる重みの下限
    #[arg(long, default_value_t = 0.008)]
    min_weight: f64,
    /// 伝播の切れ目と rejoin を載せる重みの下限
    #[arg(long, default_value_t = 0.001)]
    gap_min_weight: f64,
    /// main が 1 位から負ける差がこれ以上なら、補いで main が替わる局面とみなす
    #[arg(long, default_value_t = 40)]
    gap_line: i32,
    #[arg(long, default_value_t = 50, allow_hyphen_values = true)]
    target_black: i32,
    #[arg(long, default_value_t = 80, allow_hyphen_values = true)]
    target_white: i32,
    /// 一本道の末端を決着とみなす値の絶対値 (1〜30000)
    #[arg(long, default_value_t = 300, value_parser = clap::value_parser!(u32).range(1..=30000))]
    settle_cp: u32,
    /// 一本道の末尾で同じ符号のまま決着の条件を満たす連続局面数 (1〜10)
    #[arg(long, default_value_t = 1, value_parser = parse_run)]
    settle_run: usize,
    /// 出口の局面から一本道を辿る手数の上限
    #[arg(long, default_value_t = 400)]
    settle_max_plies: usize,
    /// 全部の行の表 (TSV)
    #[arg(long)]
    table: Option<PathBuf>,
    /// 報告 (Markdown)
    #[arg(long)]
    markdown: Option<PathBuf>,
    /// 未受付の出口を木の計画 (JSON Lines) に書く
    #[arg(long)]
    enqueue_out: Option<PathBuf>,
    /// 既に積んだ木のキュー (繰り返し可)
    #[arg(long, requires = "enqueue_out")]
    exclude_queue: Vec<PathBuf>,
    /// 指定局面を通る出口を積み荷から除く (1 行 1 局面キー、繰り返し可)
    #[arg(long, value_name = "PATH")]
    exclude_through: Vec<PathBuf>,
    /// 木の段数
    #[arg(long, default_value_t = 6, requires = "enqueue_out")]
    depth: usize,
    /// id に使う名前 ([A-Za-z0-9_-]、1〜40 文字)
    #[arg(long, default_value = "exit-report", requires = "enqueue_out")]
    tag: String,
    /// 相手の手の数 (1〜8)
    #[arg(long, requires = "enqueue_out")]
    opp_n: Option<usize>,
    /// 打ち切り値 (1〜30000)
    #[arg(long, requires = "enqueue_out")]
    stop: Option<i32>,
    /// 積む木で同じ符号のまま打ち切り値に達する連続局面数 (1〜10)
    #[arg(long, requires = "enqueue_out", value_parser = parse_run)]
    stop_run: Option<usize>,
    /// 読み直し回数 (0〜10)
    #[arg(long, requires = "enqueue_out")]
    rounds: Option<usize>,
    /// 先手番で循環に入る手の値
    #[arg(long, requires = "enqueue_out", allow_hyphen_values = true)]
    draw_black: Option<i32>,
    /// 後手番で循環に入る手の値
    #[arg(long, requires = "enqueue_out", allow_hyphen_values = true)]
    draw_white: Option<i32>,
    /// 重い出口の重みの下限
    #[arg(long, default_value_t = 0.05, requires = "enqueue_out")]
    enqueue_heavy_weight: f64,
    /// 重い出口の priority
    #[arg(long, default_value_t = 1, requires = "enqueue_out")]
    enqueue_priority_heavy: u32,
    /// 目標に届かない出口と決着していない出口の priority
    #[arg(long, default_value_t = 4, requires = "enqueue_out")]
    enqueue_priority_miss: u32,
    /// その他の出口の priority
    #[arg(long, default_value_t = 7, requires = "enqueue_out")]
    enqueue_priority_other: u32,
    /// alt の手を伸ばす木の priority
    #[arg(long, default_value_t = 7, requires = "enqueue_out")]
    enqueue_priority_alt: u32,
    /// 報告の見出しに使う版の名前
    #[arg(long, default_value = "")]
    title: String,
}

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Class {
    Good,
    Unsettled,
    Bad,
    Gap,
    Rejoin,
    Shallow,
    Weak,
    Alt,
}
impl Class {
    fn name(self) -> &'static str {
        match self {
            Self::Good => "good",
            Self::Unsettled => "unsettled",
            Self::Bad => "bad",
            Self::Gap => "gap",
            Self::Rejoin => "rejoin",
            Self::Shallow => "shallow",
            Self::Weak => "weak",
            Self::Alt => "alt",
        }
    }
}

struct Item {
    class: Class,
    /// RAMU の側。局面の手番は `key` から取る (out・rare の止まりは相手の手番)。
    side: String,
    /// `key` の局面で次に指す手が何手目か (初期局面の手が 1)。先手番は奇数、後手番は偶数。
    /// 手順も入力の表の ply も無い行は `None`。
    move_number: Option<usize>,
    weight: f64,
    value_black: Option<i64>,
    kind: String,
    key: String,
    /// 初期局面から `key` の局面までの手順。入力から復元できなければ `None`。
    moves: Option<Vec<String>>,
    /// 分類ごとの追加の欄 (名前, 値)。
    extra: Vec<(&'static str, String)>,
    settle: Option<SettleLine>,
    alt_gap: Option<u64>,
    alt_mate: bool,
}

fn parse_run(s: &str) -> Result<usize> {
    let n = s.parse()?;
    ensure!((1..=MAX_STOP_RUN).contains(&n), "連続数は 1〜{MAX_STOP_RUN} にしてください");
    Ok(n)
}

fn settled_alt_value(value: Option<i64>, cp: u32) -> bool {
    value.is_some_and(|value| value.unsigned_abs() >= u64::from(cp))
}

fn alt_value_order(
    cp: u32,
    value: Option<i64>,
    gap: Option<u64>,
    kind: &str,
) -> (bool, u64, Option<i64>, &str) {
    (settled_alt_value(value, cp), gap.unwrap_or(u64::MAX), value, kind)
}

impl Item {
    fn report_order(&self, other: &Self) -> std::cmp::Ordering {
        self.class.cmp(&other.class).then_with(|| {
            if self.class == Class::Alt {
                self.move_number.cmp(&other.move_number).then_with(|| {
                    self.alt_gap.unwrap_or(u64::MAX).cmp(&other.alt_gap.unwrap_or(u64::MAX))
                })
            } else {
                other.weight.total_cmp(&self.weight)
            }
        })
    }

    fn settled_alt(&self, cp: u32) -> bool {
        self.class == Class::Alt && (self.alt_mate || settled_alt_value(self.value_black, cp))
    }

    fn continuation_root(&self, args: &ExitReportArgs) -> Option<&SettleLine> {
        self.settle.as_ref().filter(|line| {
            matches!(line.end, SettleEnd::Missing { has_rows: false })
                && !line.moves.is_empty()
                && !line.settled(args)
        })
    }
}

pub(super) fn read_tsv(
    path: &Path,
    mut visit: impl FnMut(&BTreeMap<&str, &str>) -> Result<()>,
) -> Result<()> {
    let mut lines = BufReader::new(
        File::open(path).with_context(|| format!("開けません: {}", path.display()))?,
    )
    .lines();
    let header = lines.next().with_context(|| format!("表が空です: {}", path.display()))??;
    let columns: Vec<String> = header.split('\t').map(str::to_owned).collect();
    for (n, text) in lines.enumerate() {
        let text = text?;
        if text.is_empty() {
            continue;
        }
        let cells: Vec<_> = text.split('\t').collect();
        ensure!(cells.len() == columns.len(), "{}:{}: 列数が不正です", path.display(), n + 2);
        let row: BTreeMap<&str, &str> =
            columns.iter().map(String::as_str).zip(cells.iter().copied()).collect();
        visit(&row).with_context(|| format!("{}:{}", path.display(), n + 2))?;
    }
    Ok(())
}

pub(super) fn column<'a>(row: &BTreeMap<&str, &'a str>, name: &str) -> Result<&'a str> {
    row.get(name).copied().with_context(|| format!("列がありません: {name}"))
}

impl ExitReportArgs {
    fn queue_opts(&self) -> Opts {
        Opts {
            opp_n: self.opp_n,
            stop: self.stop,
            stop_run: self.stop_run,
            rounds: self.rounds,
            draw_black: self.draw_black,
            draw_white: self.draw_white,
            ..Opts::default()
        }
    }

    fn meets(&self, value: Option<i64>, side: &str) -> Option<bool> {
        value.map(|v| {
            if side == "b" {
                v >= i64::from(self.target_black)
            } else {
                v < i64::from(self.target_white)
            }
        })
    }

    fn check(&self) -> Result<()> {
        ensure!(
            self.table.is_some() || self.markdown.is_some() || self.enqueue_out.is_some(),
            "--table か --markdown か --enqueue-out の出力先が必要です"
        );
        for w in [self.min_weight, self.gap_min_weight] {
            ensure!(w.is_finite() && w >= 0.0, "重みの下限は有限の非負数にしてください: {w}");
        }
        if self.enqueue_out.is_some() {
            check_tag(&self.tag)?;
            ensure!(self.depth <= MAX_DEPTH, "--depth は {MAX_DEPTH} 以下にしてください");
            self.queue_opts().check()?;
            ensure!(
                self.enqueue_heavy_weight.is_finite() && self.enqueue_heavy_weight >= 0.0,
                "--enqueue-heavy-weight は有限の非負数にしてください"
            );
            for priority in [
                self.enqueue_priority_heavy,
                self.enqueue_priority_miss,
                self.enqueue_priority_other,
                self.enqueue_priority_alt,
            ] {
                ensure!(priority <= MAX_PRIORITY, "priority は {MAX_PRIORITY} 以下にしてください");
            }
        }
        let mut inputs = vec![
            ("--master", self.master.as_path()),
            ("--walk", self.walk.as_path()),
        ];
        for (name, path) in [
            ("--rejoin", &self.rejoin),
            ("--bridge", &self.bridge),
            ("--bridge-audit", &self.bridge_audit),
        ] {
            if let Some(path) = path {
                inputs.push((name, path.as_path()));
            }
        }
        for path in &self.exclude_queue {
            inputs.push(("--exclude-queue", path.as_path()));
        }
        for path in &self.exclude_through {
            inputs.push(("--exclude-through", path.as_path()));
        }
        let schema_paths: Vec<_> =
            self.schema.iter().flat_map(|dir| super::schema::paths(dir)).collect();
        for path in &schema_paths {
            inputs.push(("--schema", path.as_path()));
        }
        let outputs = [
            ("--table", &self.table),
            ("--markdown", &self.markdown),
            ("--enqueue-out", &self.enqueue_out),
        ];
        for (name, output) in outputs {
            if let Some(output) = output {
                reject_same_file(output, &inputs)?;
                inputs.push((name, output.as_path()));
            }
        }
        Ok(())
    }
}

const EXCLUDED_THROUGH: &str = "excluded-through";

fn excluded_through_keys(paths: &[PathBuf]) -> Result<BTreeSet<String>> {
    let mut keys = BTreeSet::new();
    for path in paths {
        let file = File::open(path).with_context(|| format!("開けません: {}", path.display()))?;
        for (n, line) in BufReader::new(file).lines().enumerate() {
            let at = || format!("{}:{}", path.display(), n + 1);
            let line = line.with_context(at)?;
            let key = line.trim();
            if key.is_empty() || key.starts_with('#') {
                continue;
            }
            ensure!(
                key.split_whitespace().count() == 3,
                "{}: 局面キーは盤・手番・持ち駒の 3 フィールドです: {key}",
                at()
            );
            let position = position_from_sfen(key).with_context(at)?;
            keys.insert(strip_ply(&position.to_sfen()).to_owned());
        }
    }
    Ok(keys)
}

fn passes_excluded_key(item: &Item, excluded_keys: &BTreeSet<String>) -> Result<bool> {
    if item.class == Class::Good {
        return Ok(false);
    }
    if excluded_keys.contains(&item.key) {
        return Ok(true);
    }
    let Some(moves) = &item.moves else {
        return Ok(false);
    };
    let (keys, _) = walk_keys(moves)?;
    Ok(keys.iter().any(|key| excluded_keys.contains(key)))
}

/// 手順を辿り、指す前の各局面のキーと最後の局面のキーを返す。
fn walk_keys(moves: &[String]) -> Result<(Vec<String>, String)> {
    let mut key = HIRATE_KEY.to_owned();
    let mut keys = Vec::with_capacity(moves.len());
    for mv in moves {
        let next = child(&key, mv).with_context(|| format!("手順の手が不正です: {mv}"))?;
        keys.push(std::mem::replace(&mut key, next));
    }
    Ok((keys, key))
}

/// 手順の中で、`own` の側が最後に指した定跡の手の値 (先手から見た値) と出所。
fn last_own_value(
    index: &mut MasterIndex,
    moves: &[String],
    keys: &[String],
    own: &str,
) -> Result<(Option<i64>, String)> {
    let mut last = (None, String::new());
    for (key, mv) in keys.iter().zip(moves) {
        if side(key) != own {
            continue;
        }
        if let Some(row) = index.rows(key)?.into_iter().find(|r| r.get("move") == mv) {
            let sign = if own == "b" { 1 } else { -1 };
            last = (
                mean_eval(row.get("evals"))?.map(|v| i64::from(v) * sign),
                row.get("value_kind").to_owned(),
            );
        }
    }
    Ok(last)
}

struct OwnAltPosition {
    main_move: Option<String>,
    has_included_path: bool,
}

#[derive(Default)]
struct OwnAlts {
    settle_cp: u32,
    positions: BTreeMap<String, OwnAltPosition>,
    roots: BTreeMap<String, (usize, bool)>,
}

impl OwnAlts {
    fn collect<'a>(
        &mut self,
        index: &mut MasterIndex,
        moves: &[String],
        keys: impl Iterator<Item = &'a String>,
        own: &str,
        excluded_keys: &BTreeSet<String>,
        items: &mut Vec<Item>,
    ) -> Result<()> {
        let sign = if own == "b" { 1 } else { -1 };
        let mut excluded = false;
        for (i, key) in keys.enumerate() {
            excluded = excluded || excluded_keys.contains(key);
            if side(key) != own {
                continue;
            }
            // 除外された経路しか見ていない局面は、除外されない経路で初めて着いたときに拾い直す。
            let (position, first_visit) = match self.positions.entry(key.clone()) {
                std::collections::btree_map::Entry::Occupied(entry) => (entry.into_mut(), false),
                std::collections::btree_map::Entry::Vacant(entry) => (
                    entry.insert(OwnAltPosition {
                        main_move: None,
                        has_included_path: false,
                    }),
                    true,
                ),
            };
            if first_visit || (!excluded && !position.has_included_path) {
                position.has_included_path = !excluded;
                let rows = index.rows(key)?;
                let main = rows.iter().find(|row| row.get("role") == "main");
                position.main_move = main.map(|row| row.get("move").to_owned());
                if let Some(main) = main {
                    let mut alts = rows.iter().filter(|row| row.get("role") == "alt").peekable();
                    if alts.peek().is_some() {
                        let main_value = mean_eval(main.get("evals"))?.map(i64::from);
                        for alt in alts {
                            let mv = alt.get("move");
                            let child = child_position_after_move(&format!("{key} 1"), mv)?;
                            let root = strip_ply(&child.to_sfen()).to_owned();
                            let excluded = excluded || excluded_keys.contains(&root);
                            let value = mean_eval(alt.get("evals"))?.map(i64::from);
                            let value_black = value.map(|v| v * sign);
                            let kind = alt.get("value_kind");
                            let alt_gap = value.zip(main_value).map(|(a, m)| a.abs_diff(m));
                            let slot = match self.roots.entry(root.clone()) {
                                std::collections::btree_map::Entry::Occupied(mut entry) => {
                                    let (slot, was_excluded) = entry.get_mut();
                                    if *was_excluded == excluded {
                                        // 積むかどうかが最初に見た経路の値に左右されないようにする。
                                        let item = &mut items[*slot];
                                        if alt_value_order(
                                            self.settle_cp,
                                            value_black,
                                            alt_gap,
                                            kind,
                                        ) < alt_value_order(
                                            self.settle_cp,
                                            item.value_black,
                                            item.alt_gap,
                                            &item.kind,
                                        ) {
                                            item.value_black = value_black;
                                            item.kind = kind.to_owned();
                                            item.alt_gap = alt_gap;
                                        }
                                        continue;
                                    }
                                    if excluded {
                                        continue;
                                    }
                                    *was_excluded = false;
                                    *slot
                                }
                                std::collections::btree_map::Entry::Vacant(entry) => {
                                    entry.insert((items.len(), excluded));
                                    items.len()
                                }
                            };
                            let mut path = moves[..i].to_vec();
                            path.push(mv.to_owned());
                            let item = Item {
                                class: Class::Alt,
                                side: own.to_owned(),
                                move_number: Some(path.len() + 1),
                                weight: 0.0,
                                value_black,
                                kind: kind.to_owned(),
                                key: root,
                                moves: Some(path),
                                extra: vec![
                                    ("alt", mv.to_owned()),
                                    ("main", main.get("move").to_owned()),
                                ],
                                settle: None,
                                alt_gap,
                                alt_mate: has_no_legal_moves(&child),
                            };
                            if slot == items.len() {
                                items.push(item);
                            } else {
                                items[slot] = item;
                            }
                        }
                    }
                }
            }
            if let Some(mv) = moves.get(i)
                && position.main_move.as_ref().is_some_and(|main| main != mv)
            {
                break;
            }
        }
        Ok(())
    }
}

enum SettleEnd {
    Missing { has_rows: bool },
    Repetition,
    Mate,
    Max,
}

impl SettleEnd {
    fn name(&self) -> &'static str {
        match self {
            Self::Missing { .. } => "missing",
            Self::Repetition => "repetition",
            Self::Mate => "mate",
            Self::Max => "max",
        }
    }

    fn settled(&self, value: Option<i64>, cp: u32) -> bool {
        match self {
            Self::Missing { .. } => value.is_some_and(|v| v.unsigned_abs() >= u64::from(cp)),
            Self::Repetition | Self::Mate => true,
            Self::Max => false,
        }
    }
}

struct SettleLine {
    key: String,
    moves: Vec<String>,
    value_black: Option<i64>,
    end: SettleEnd,
    previous: [i64; MAX_STOP_RUN - 1],
}

impl SettleLine {
    fn settled(&self, args: &ExitReportArgs) -> bool {
        if !self.end.settled(self.value_black, args.settle_cp) {
            return false;
        }
        if !matches!(self.end, SettleEnd::Missing { .. }) {
            return true;
        }
        self.previous[..args.settle_run - 1].iter().all(|&v| {
            v.unsigned_abs() >= u64::from(args.settle_cp)
                && self.value_black.is_some_and(|last| last.signum() == v.signum())
        })
    }
}

fn has_no_legal_moves(position: &Position) -> bool {
    let mut legal = MoveList::new();
    generate_legal_all(position, &mut legal);
    legal.is_empty()
}

fn settle_line(
    index: &mut MasterIndex,
    mut key: String,
    fallback: Option<i64>,
    max_plies: usize,
) -> Result<SettleLine> {
    let mut seen = BTreeSet::new();
    let mut value_black = None;
    // しきい値は正なので、未到達の局面と値のない局面はどちらも 0 で連続が切れる。
    let mut previous = [0; MAX_STOP_RUN - 1];
    let mut moves = Vec::new();
    for _ in 0..max_plies {
        let rows = index.rows(&key)?;
        if rows.is_empty() {
            return Ok(SettleLine {
                key,
                value_black: if moves.is_empty() {
                    fallback
                } else {
                    value_black
                },
                moves,
                previous,
                end: SettleEnd::Missing { has_rows: false },
            });
        }
        let next = if let Some(main) = rows.iter().find(|r| r.get("role") == "main") {
            Some((main, mean_eval(main.get("evals"))?))
        } else {
            let mut best = None;
            for row in rows.iter().filter(|r| r.get("role") == "alt") {
                let value = mean_eval(row.get("evals"))?;
                if best.is_none_or(|(_, best_value)| value > best_value) {
                    best = Some((row, value));
                }
            }
            best
        };
        let Some((row, value)) = next else {
            return Ok(SettleLine {
                key,
                moves,
                value_black,
                previous,
                end: SettleEnd::Missing { has_rows: true },
            });
        };
        let sign = if side(&key) == "b" { 1 } else { -1 };
        previous.rotate_right(1);
        previous[0] = value_black.unwrap_or_default();
        value_black = value.map(|v| i64::from(v) * sign);
        let child = child_position_after_move(&format!("{key} 1"), row.get("move"))?;
        let next_key = strip_ply(&child.to_sfen()).to_owned();
        moves.push(row.get("move").to_owned());
        seen.insert(key);
        if seen.contains(&next_key) {
            return Ok(SettleLine {
                key: next_key,
                moves,
                value_black,
                previous,
                end: SettleEnd::Repetition,
            });
        }
        if has_no_legal_moves(&child) {
            return Ok(SettleLine {
                key: next_key,
                moves,
                value_black,
                previous,
                end: SettleEnd::Mate,
            });
        }
        key = next_key;
    }
    Ok(SettleLine {
        key,
        moves,
        value_black,
        previous,
        end: SettleEnd::Max,
    })
}

/// 何手目が 1 以上で、局面の手番と偶奇が合う (先手番は奇数、後手番は偶数) ことを確かめる。
fn check_parity(key: &str, number: usize) -> Result<()> {
    let turn = side(key);
    ensure!(matches!(turn, "b" | "w"), "局面の手番が b / w ではありません: {key}");
    ensure!(
        number >= 1 && (number % 2 == 1) == (turn == "b"),
        "{}番の局面なのに {number} 手目です (1 以上で、先手番は奇数、後手番は偶数): {key}",
        side_name(turn)
    );
    Ok(())
}

/// 局面の手番と何手目の偶奇と、手順の長さとの一致を確かめる。
/// 数え方の違う列が混ざった表は読む人が手番を取り違えるので、合わない行は出力せずに止める。
fn check_move_number(item: &Item) -> Result<()> {
    let class = item.class.name();
    let expected = item.moves.as_ref().map(|moves| moves.len() + 1);
    if let Some(number) = item.move_number {
        check_parity(&item.key, number).with_context(|| format!("{class} の行"))?;
    }
    ensure!(
        expected.is_none() || expected == item.move_number,
        "{class} の行: 手順からは {expected:?} 手目なのに {:?} 手目です: {}",
        item.move_number,
        item.key
    );
    Ok(())
}

/// 表の ply (その局面で次に指す手の番号) を読み、局面の手番と偶奇が合うことを確かめる。
/// 元データの ply は空欄を許し、rejoin・bridge の表はそれをそのまま持つので、空は `None`。
fn table_move_number(row: &BTreeMap<&str, &str>, key: &str) -> Result<Option<usize>> {
    let text = column(row, "ply")?;
    if text.is_empty() {
        return Ok(None);
    }
    let ply: usize = text.parse().context("ply が不正です")?;
    check_parity(key, ply).context("ply")?;
    Ok(Some(ply))
}

struct RejoinRow {
    item: Item,
    /// 表の ply (空欄なら `None`)。手順を復元できないときの何手目に使う。
    table_number: Option<usize>,
}

/// rejoin の表から、戻った先の値が目標を割り、来る割合が下限以上の行を取る。
fn rejoin_rows(args: &ExitReportArgs, path: &Path) -> Result<Vec<RejoinRow>> {
    let mut rows = Vec::new();
    read_tsv(path, |row| {
        let own = column(row, "side")?;
        ensure!(matches!(own, "b" | "w"), "side は b / w です: {own}");
        let value: i64 = column(row, "rejoin_value_black")?
            .parse()
            .context("rejoin_value_black が不正です")?;
        if args.meets(Some(value), own) != Some(false) {
            return Ok(());
        }
        // 重みの欄は --opp-freq なしの rejoin では空になる。0 とみなすと行が黙って消える。
        let number = |name: &str| -> Result<f64> {
            column(row, name)?.parse().with_context(|| {
                format!("{name} が数ではありません (rejoin は --opp-freq を付けた表が必要です)")
            })
        };
        let (weight, games, dig) =
            (number("weight")?, number("rejoin_games")?, number("dig_games")?);
        // 表の weight は局面の重みなので、その手で戻る割合に直す。
        let effective = weight * games / dig.max(1.0);
        if effective < args.gap_min_weight {
            return Ok(());
        }
        let key = column(row, "key")?;
        ensure!(side(key) == own, "rejoin の局面は side の手番のはずです: side={own} {key}");
        let table_number = table_move_number(row, key)?;
        rows.push(RejoinRow {
            item: Item {
                class: Class::Rejoin,
                side: own.to_owned(),
                move_number: table_number,
                weight: effective,
                value_black: Some(value),
                kind: String::new(),
                key: key.to_owned(),
                moves: None,
                settle: None,
                alt_gap: None,
                alt_mate: false,
                extra: vec![
                    ("move", column(row, "move")?.to_owned()),
                    ("expected_black", column(row, "expected_black")?.to_owned()),
                    ("rejoin_move", column(row, "rejoin_move")?.to_owned()),
                    ("rejoin_main", column(row, "rejoin_main")?.to_owned()),
                    ("rejoin", column(row, "rejoin")?.to_owned()),
                ],
            },
            table_number,
        });
        Ok(())
    })?;
    Ok(rows)
}

pub(super) fn run(args: ExitReportArgs) -> Result<()> {
    run_to(args, &mut std::io::stdout().lock())
}

fn run_to(args: ExitReportArgs, stdout: &mut impl Write) -> Result<()> {
    let excluded_keys = excluded_through_keys(&args.exclude_through)?;
    args.check()?;
    let (states, box_inputs) = tree_states(&args.box_specs, &args.queue_box_specs)?;
    for output in [&args.table, &args.markdown, &args.enqueue_out].into_iter().flatten() {
        let inputs: Vec<_> =
            box_inputs.iter().map(|p| ("--box / --queue-box", p.as_path())).collect();
        reject_same_file(output, &inputs)?;
    }
    let (excluded, held) = queue_positions(&args.exclude_queue)?;
    let schema = Schema::load(args.schema.as_deref())?;
    let (mut index, master_sha256) = if args.enqueue_out.is_some() {
        let (index, sha256) = MasterIndex::open_hashed(&args.master, &schema)?;
        (index, sha256)
    } else {
        (MasterIndex::open(&args.master, &schema)?, String::new())
    };
    let mut items = Vec::new();
    // bridge の値は局面の手番側を RAMU としたグラフの値なので、同じ側の walk の重みと手順だけを使う。
    // 手順は bridge の表の局面の分だけ持つ (walk の全局面の手順は持たない)。
    let mut bridge_keys = BTreeSet::new();
    if let Some(bridge) = &args.bridge {
        read_tsv(bridge, |row| {
            bridge_keys.insert(column(row, "key")?.to_owned());
            Ok(())
        })?;
    }
    let mut through: BTreeMap<(String, String), (f64, Vec<String>)> = BTreeMap::new();
    let rejoins = match &args.rejoin {
        Some(path) => rejoin_rows(&args, path)?,
        None => Vec::new(),
    };
    // rejoin の表は手順を持たないので、walk がその局面を通った手順を借りる。
    // 値は (RAMU の側の walk の行か, 手順)。相手の側の行は RAMU の定跡の手順ではないので、RAMU の側の行を優先する。
    let mut rejoin_paths: BTreeMap<String, Option<(bool, Vec<String>)>> =
        rejoins.iter().map(|r| (r.item.key.clone(), None)).collect();
    let mut walk_rows = Vec::new();
    let mut own_alts = OwnAlts {
        settle_cp: args.settle_cp,
        ..OwnAlts::default()
    };
    read_tsv(&args.walk, |row| {
        let side = column(row, "side")?;
        ensure!(matches!(side, "b" | "w"), "side は b / w です: {side}");
        let weight: f64 = column(row, "weight")?.parse().context("weight が不正です")?;
        ensure!(weight.is_finite() && weight >= 0.0, "weight が不正です: {weight}");
        let moves: Vec<String> =
            column(row, "moves")?.split_whitespace().map(str::to_owned).collect();
        let ply: usize = column(row, "ply")?.parse().context("ply が不正です")?;
        ensure!(ply == moves.len(), "ply {ply} が手順の手数 {} と合いません", moves.len());
        let (keys, end_key) = walk_keys(&moves)?;
        if args.own_alts {
            own_alts.collect(
                &mut index,
                &moves,
                keys.iter().chain(std::iter::once(&end_key)),
                side,
                &excluded_keys,
                &mut items,
            )?;
        }
        let last = column(row, "key")?.to_owned();
        for (i, key) in keys.iter().chain(std::iter::once(&last)).enumerate() {
            let Some(found) = rejoin_paths.get_mut(key) else {
                continue;
            };
            let own_row = super::model::side(key) == side;
            if found.as_ref().is_none_or(|(own, _)| !own && own_row) {
                *found = Some((own_row, moves[..i].to_vec()));
            }
        }
        let mut seen = BTreeSet::new();
        // 止まりの局面にも行の重みで着くので、手順の途中の局面と同じく数える。
        for (i, key) in keys.iter().chain(std::iter::once(&last)).enumerate() {
            if super::model::side(key) == side && bridge_keys.contains(key) && seen.insert(key) {
                let entry = through
                    .entry((key.clone(), side.to_owned()))
                    .or_insert_with(|| (0.0, moves[..i].to_vec()));
                entry.0 += weight;
            }
        }
        let stop = column(row, "stop")?;
        if weight >= args.min_weight && matches!(stop, "own" | "out" | "rare" | "max") {
            walk_rows.push((side.to_owned(), stop.to_owned(), weight, last, moves, keys, end_key));
        }
        Ok(())
    })?;
    for (side, stop, weight, key, moves, keys, end_key) in walk_rows {
        let (value, kind) = last_own_value(&mut index, &moves, &keys, &side)?;
        let settle = if stop == "own" {
            None
        } else {
            ensure!(key == end_key, "walk の key が手順の末尾の局面と合いません: {key}");
            Some(settle_line(&mut index, end_key, value, args.settle_max_plies)?)
        };
        let class = if let Some(line) = &settle {
            if !kind.starts_with("tree") {
                Class::Weak
            } else if args.meets(value, &side) != Some(true) {
                Class::Bad
            } else if line.settled(&args) {
                Class::Good
            } else {
                Class::Unsettled
            }
        } else {
            Class::Shallow
        };
        items.push(Item {
            class,
            side,
            move_number: Some(moves.len() + 1),
            weight,
            value_black: value,
            kind,
            key,
            moves: Some(moves),
            extra: vec![("stop", stop)],
            settle,
            alt_gap: None,
            alt_mate: false,
        });
    }
    if let (Some(bridge), Some(audit)) = (&args.bridge, &args.bridge_audit) {
        let mut gaps = BTreeMap::new();
        // audit の表は元データ全体の局面を持ちうるので、報告に載りうる局面 (重みの下限以上) で gap の大きい行だけを持つ。
        read_tsv(audit, |row| {
            let gap: i32 = column(row, "gap")?.parse().context("gap が不正です")?;
            let key = column(row, "key")?;
            if gap < args.gap_line
                || through
                    .get(&(key.to_owned(), side(key).to_owned()))
                    .is_none_or(|(weight, _)| *weight < args.gap_min_weight)
            {
                return Ok(());
            }
            gaps.insert(
                column(row, "key")?.to_owned(),
                (
                    gap,
                    column(row, "best")?.to_owned(),
                    column(row, "best_value_black")?.to_owned(),
                ),
            );
            Ok(())
        })?;
        read_tsv(bridge, |row| {
            let key = column(row, "key")?;
            let side = column(row, "side")?;
            ensure!(matches!(side, "b" | "w"), "side は b / w です: {side}");
            ensure!(
                super::model::side(key) == side,
                "bridge の局面は side の手番のはずです: side={side} {key}"
            );
            table_move_number(row, key)?;
            let bridged: i64 =
                column(row, "bridged_black")?.parse().context("bridged_black が不正です")?;
            let Some((weight, path)) = through.get(&(key.to_owned(), side.to_owned())) else {
                return Ok(());
            };
            if *weight < args.gap_min_weight {
                return Ok(());
            }
            let replaced = gaps.get(key);
            if replaced.is_none() && args.meets(Some(bridged), side) != Some(false) {
                return Ok(());
            }
            let mut extra = vec![
                ("main", column(row, "main")?.to_owned()),
                ("plain_black", column(row, "plain_black")?.to_owned()),
            ];
            if let Some((_, best, best_value)) = replaced {
                extra.push(("best", best.clone()));
                extra.push(("best_value_black", best_value.clone()));
            }
            items.push(Item {
                class: Class::Gap,
                side: side.to_owned(),
                move_number: Some(path.len() + 1),
                weight: *weight,
                value_black: Some(bridged),
                kind: String::new(),
                key: key.to_owned(),
                moves: Some(path.clone()),
                extra,
                settle: None,
                alt_gap: None,
                alt_mate: false,
            });
            Ok(())
        })?;
    }
    for RejoinRow {
        mut item,
        table_number,
    } in rejoins
    {
        // 同じ局面に別の手数で着く手順もあるので、手順があればその長さで数える (偶奇は表の ply と同じ)。
        item.moves = rejoin_paths.get(&item.key).cloned().flatten().map(|(_, moves)| moves);
        item.move_number = item.moves.as_ref().map(|moves| moves.len() + 1).or(table_number);
        items.push(item);
    }
    for item in &items {
        check_move_number(item)?;
    }
    // 同じ重みは入力の表の順のまま (安定な並べ替え)。
    items.sort_by(Item::report_order);
    let excluded_through = if excluded_keys.is_empty() {
        Vec::new()
    } else {
        items
            .iter()
            .map(|item| passes_excluded_key(item, &excluded_keys))
            .collect::<Result<Vec<_>>>()?
    };
    let queued = |item: &Item| -> Result<String> {
        let rejoin = item.extra.iter().find(|(k, v)| *k == "rejoin" && !v.is_empty());
        let dig = (item.class == Class::Rejoin).then(|| dig_root(item)).transpose()?;
        let roots: Vec<&str> = std::iter::once(item.key.as_str())
            .chain(rejoin.map(|(_, v)| v.as_str()))
            .chain(dig.as_deref())
            .collect();
        let mut entries = queued_entries(&states, &excluded, &roots, &item.side, "");
        if let Some(line) = item.continuation_root(&args) {
            entries.extend(queued_entries(
                &states,
                &excluded,
                &[&line.key],
                &item.side,
                " (続きの先)",
            ));
        }
        Ok(if entries.is_empty() {
            "なし".into()
        } else {
            entries.join("; ")
        })
    };
    let paths = if args.table.is_some() || args.enqueue_out.is_some() {
        items
            .iter()
            .map(|item| check_path(&mut index, item, &args))
            .collect::<Result<Vec<_>>>()?
    } else {
        Vec::new()
    };
    let enqueue = args
        .enqueue_out
        .as_ref()
        .map(|_| queue_lines(&items, &paths, &args, &states, &excluded, &held, &excluded_through))
        .transpose()?;
    let disposition = |i: usize, item: &Item| match &enqueue {
        Some(plan) => plan.dispositions[i].as_str(),
        None if item.class == Class::Good => "good",
        None if excluded_through.get(i) == Some(&true) => EXCLUDED_THROUGH,
        None if item.settled_alt(args.settle_cp) => "settled",
        None => "not-requested",
    };
    let excluded_through_count = (!args.exclude_through.is_empty()).then(|| {
        items
            .iter()
            .enumerate()
            .filter(|(i, item)| disposition(*i, item) == EXCLUDED_THROUGH)
            .count()
    });
    let mut counts = BTreeMap::new();
    for item in &items {
        *counts.entry(item.class).or_insert(0usize) += 1;
    }
    writeln!(
        stdout,
        "{}",
        [
            Class::Good,
            Class::Unsettled,
            Class::Bad,
            Class::Gap,
            Class::Rejoin,
            Class::Shallow,
            Class::Weak,
            Class::Alt,
        ]
        .iter()
        .filter(|&&class| class != Class::Alt || args.own_alts)
        .map(|c| format!("{}={}", c.name(), counts.get(c).unwrap_or(&0)))
        .collect::<Vec<_>>()
        .join(" ")
    )?;
    if let Some(path) = &args.table {
        let mut bytes =
            b"class\tside\tturn\tmove_number\tweight\tvalue_black\tkind\ttarget\tqueued\tkey\tmoves\textra\tpath\tenqueue\n"
                .to_vec();
        for (i, (item, path)) in items.iter().zip(&paths).enumerate() {
            let mut extra =
                item.extra.iter().map(|(k, v)| format!("{k}={v}")).collect::<Vec<_>>().join(";");
            if let Some(line) = &item.settle {
                write!(
                    extra,
                    ";settle_plies={};settle_black={};settle_end={}",
                    line.moves.len(),
                    fmt_value(line.value_black),
                    line.end.name()
                )?;
            }
            writeln!(
                bytes,
                "{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}",
                item.class.name(),
                item.side,
                side(&item.key),
                item.move_number.map_or_else(|| UNKNOWN.to_owned(), |n| n.to_string()),
                item.weight,
                fmt_value(item.value_black),
                item.kind,
                target_text(args.meets(item.value_black, &item.side)),
                queued(item)?,
                item.key,
                item.moves.as_ref().map_or_else(|| UNKNOWN.to_owned(), |m| m.join(" ")),
                extra,
                path,
                disposition(i, item),
            )?;
        }
        write_atomic(path, &bytes)?;
    }
    if let Some(path) = &args.markdown {
        let enqueue_column = excluded_through_count.map(|count| {
            let cells = items.iter().enumerate().map(|(i, item)| disposition(i, item)).collect();
            (cells, count)
        });
        let bytes = markdown(&args, &items, &queued, enqueue_column)?;
        write_atomic(path, &bytes)?;
    }
    if let (Some(path), Some(plan)) = (&args.enqueue_out, enqueue) {
        let bytes = super::refutation::format_queue(&plan.lines)?;
        let enqueue_sha256 = Sha256::digest(bytes.as_bytes());
        crate::common::io::write_atomic(path, &bytes)?;
        let counts = plan.counts;
        let through_summary = excluded_through_count
            .map_or_else(String::new, |count| format!(" excluded_through={count}"));
        writeln!(
            stdout,
            "積み荷: 出力={} 照合除外={} 手数なし={} まとめた行={} 続きへ移した行={} path_not_ok={} master_sha256={} enqueue_sha256={:x}{through_summary}",
            plan.lines.len(),
            counts.excluded,
            counts.no_number,
            counts.merged,
            counts.shifted,
            counts.path_not_ok,
            master_sha256,
            enqueue_sha256,
        )?;
    } else if let Some(count) = excluded_through_count {
        writeln!(stdout, "excluded_through={count}")?;
    }
    Ok(())
}

fn extra<'a>(item: &'a Item, name: &str) -> Result<&'a str> {
    item.extra
        .iter()
        .find(|(k, _)| *k == name)
        .map(|(_, v)| v.as_str())
        .filter(|v| !v.is_empty())
        .with_context(|| format!("{} の {name} がありません", item.class.name()))
}

fn dig_root(item: &Item) -> Result<String> {
    child(&item.key, extra(item, "move")?)
}

fn check_path(index: &mut MasterIndex, item: &Item, args: &ExitReportArgs) -> Result<String> {
    let Some(moves) = &item.moves else {
        return Ok(UNKNOWN.to_owned());
    };
    let continuation = item.continuation_root(args);
    let dig = (item.class == Class::Rejoin).then(|| extra(item, "move")).transpose()?;
    let moves = moves
        .iter()
        .map(String::as_str)
        .chain(continuation.into_iter().flat_map(|line| line.moves.iter().map(String::as_str)))
        .chain(dig);
    let mut key = HIRATE_KEY.to_owned();
    let mut missing = Vec::new();
    for (i, mv) in moves.enumerate() {
        let rows = index.rows(&key)?;
        let number = i + 1;
        if rows.is_empty() {
            missing.push(format!("pos:{number}"));
        }
        if side(&key) == item.side
            && !rows
                .iter()
                .any(|r| r.get("move") == mv && matches!(r.get("role"), "main" | "alt"))
        {
            missing.push(format!("move:{number}"));
        }
        key = child(&key, mv).with_context(|| format!("{number} 手目が不正です: {mv}"))?;
    }
    let root = if let Some(line) = continuation {
        &line.key
    } else if dig.is_some() {
        &dig_root(item)?
    } else {
        &item.key
    };
    ensure!(&key == root, "手順の末尾が積み荷の根と合いません: {root}");
    Ok(if missing.is_empty() {
        "ok".into()
    } else {
        missing.join(",")
    })
}

fn tree_matches(tree: &TreeState, roots: &[&str], own: &str) -> bool {
    tree.depth >= 1 && tree.own == own && roots.iter().any(|key| tree.roots.contains(*key))
}

#[derive(Default)]
struct EnqueueCounts {
    excluded: usize,
    no_number: usize,
    merged: usize,
    shifted: usize,
    path_not_ok: usize,
}

struct EnqueuePlan {
    lines: Vec<Line>,
    counts: EnqueueCounts,
    dispositions: Vec<String>,
}

fn covering_tree(
    states: &[TreeState],
    excluded: &Excluded,
    held: &BTreeSet<String>,
    key: &str,
    own: &str,
    include_done: bool,
) -> Option<String> {
    if let Some(tree) = states
        .iter()
        .find(|t| t.covers && (include_done || t.state != "DONE") && tree_matches(t, &[key], own))
    {
        return Some(format!("covered:{}({},{})", tree.id, tree.box_name, tree.state));
    }
    let id = excluded
        .get(&(key.to_owned(), own.to_owned()))?
        .iter()
        .find(|id| !held.contains(*id))?;
    Some(format!("covered:{id}(exclude-queue,listed)"))
}

fn queue_lines(
    items: &[Item],
    paths: &[String],
    args: &ExitReportArgs,
    states: &[TreeState],
    excluded: &Excluded,
    held: &BTreeSet<String>,
    excluded_through: &[bool],
) -> Result<EnqueuePlan> {
    let mut picked: Vec<_> =
        items.iter().enumerate().filter(|(_, i)| i.class != Class::Good).collect();
    picked.sort_by(|(_, a), (_, b)| a.report_order(b));
    let mut counts = EnqueueCounts::default();
    let mut dispositions = vec!["good".to_owned(); items.len()];
    // 手数の分からない行も同じ根の行の game に足せるよう、先に根ごとにまとめてから手数を決める。
    let mut positions = BTreeMap::new();
    let mut groups: Vec<(String, Vec<usize>)> = Vec::new();
    for (i, item) in picked {
        let own = &item.side;
        let key = if let Some(line) = item.continuation_root(args) {
            counts.shifted += 1;
            // 出口が読み終わっていても、続きの根は別の局面なので積める。
            if let Some(reason) = covering_tree(states, excluded, held, &item.key, own, false) {
                counts.excluded += 1;
                dispositions[i] = reason;
                continue;
            }
            line.key.clone()
        } else if item.class == Class::Rejoin {
            dig_root(item)?
        } else {
            item.key.clone()
        };
        if let Some(reason) = covering_tree(states, excluded, held, &key, own, true) {
            counts.excluded += 1;
            dispositions[i] = reason;
            continue;
        }
        if excluded_through.get(i) == Some(&true) {
            dispositions[i] = EXCLUDED_THROUGH.into();
            continue;
        }
        if item.settled_alt(args.settle_cp) {
            dispositions[i] = "settled".into();
            continue;
        }
        match positions.get(&(key.clone(), own.clone())) {
            Some(&position) => {
                let group: &mut (String, Vec<usize>) = &mut groups[position];
                group.1.push(i);
            }
            None => {
                positions.insert((key.clone(), own.clone()), groups.len());
                groups.push((key, vec![i]));
            }
        }
    }
    let mut lines: Vec<Line> = Vec::new();
    for (key, members) in groups {
        let first = &items[members[0]];
        let own = &first.side;
        // 同じ局面に違う手数で着く行は、walk の積み荷と同じく小さい手数を根の手数にする。
        let Some((number, root_number)) = members
            .iter()
            .map(|&i| &items[i])
            .filter_map(|item| {
                item.move_number.map(|n| {
                    let offset = item
                        .continuation_root(args)
                        .map_or(usize::from(item.class == Class::Rejoin), |line| line.moves.len());
                    n.checked_add(offset).context("根の手数が大きすぎます").map(|root| (n, root))
                })
            })
            .collect::<Result<Vec<_>>>()?
            .into_iter()
            .min_by_key(|&(_, root)| root)
        else {
            counts.no_number += members.len();
            for i in members {
                dispositions[i] = "no-move-number".into();
            }
            continue;
        };
        let mut game: Vec<Vec<String>> = Vec::new();
        let mut priority = u32::MAX;
        for &i in &members {
            let item = &items[i];
            let moves = match item.class {
                Class::Gap => Some(vec![extra(item, "main")?.to_owned()]),
                Class::Rejoin => Some(vec![extra(item, "rejoin_move")?.to_owned()]),
                _ => None,
            };
            if let Some(moves) = moves.filter(|m| !game.contains(m)) {
                game.push(moves);
            }
            let p = if item.class == Class::Alt {
                args.enqueue_priority_alt
            } else if item.weight >= args.enqueue_heavy_weight {
                args.enqueue_priority_heavy
            } else if matches!(item.class, Class::Unsettled | Class::Rejoin)
                || args.meets(item.value_black, own) == Some(false)
            {
                args.enqueue_priority_miss
            } else {
                args.enqueue_priority_other
            };
            priority = priority.min(p);
        }
        counts.merged += members.len() - 1;
        let number = first.move_number.unwrap_or(number);
        let continuation = members
            .iter()
            .find_map(|&i| {
                let item = &items[i];
                let line = item.continuation_root(args)?;
                Some((line.moves.len(), item.move_number?))
            })
            .map_or_else(String::new, |(plies, exit_number)| {
                format!("、元データの続き {plies} 手の先 ({exit_number} 手目の出口から)")
            });
        let id = queue_id(&args.tag, root_number, &key, own);
        let size = if members.len() > 1 {
            format!(" ({}件)", members.len())
        } else {
            String::new()
        };
        let mut path_memo = Vec::new();
        counts.path_not_ok += usize::from(members.iter().any(|&i| paths[i] != "ok"));
        for i in members {
            dispositions[i] = id.clone();
            let item = &items[i];
            path_memo.push(format!(
                "{}@{}={}",
                item.class.name(),
                item.move_number.map_or_else(|| UNKNOWN.to_owned(), |n| n.to_string()),
                paths[i]
            ));
        }
        let path_memo = path_memo.join("; ");
        let line = Line {
            group: None,
            id,
            root: format!("sfen {key} {root_number}"),
            roots: Vec::new(),
            own: own.clone(),
            depth: args.depth,
            priority,
            hold: false,
            game,
            opts: args.queue_opts(),
            memo: Some(format!(
                "{} {}手目 先手値={} 出所={} 重み={:.5}{continuation}{size} path=[{path_memo}]",
                first.class.name(),
                number,
                first.value_black.map_or_else(|| "不明".to_owned(), |v| fmt_value(Some(v))),
                if first.kind.is_empty() {
                    match first.class {
                        Class::Gap => "補ったmain",
                        Class::Rejoin => "戻った先のmain",
                        _ => "不明",
                    }
                } else {
                    &first.kind
                },
                first.weight
            )),
        };
        line.check().with_context(|| format!("キューの行の検査: {}", line.id))?;
        lines.push(line);
    }
    Ok(EnqueuePlan {
        lines,
        counts,
        dispositions,
    })
}

pub(super) fn fmt_value(value: Option<i64>) -> String {
    match value {
        Some(v) if v > 0 => format!("+{v}"),
        Some(v) => v.to_string(),
        None => String::new(),
    }
}

fn target_text(meets: Option<bool>) -> &'static str {
    match meets {
        Some(true) => "届く",
        Some(false) => "届かない",
        None => "",
    }
}

/// 表の move_number・moves の欄で、入力から分からなかった行の印 (moves の空は初期局面)。
const UNKNOWN: &str = "-";

/// 報告で、手順を復元できなかった行の手順の欄に書く文言。
const NO_MOVES_TEXT: &str = "手順なし";

/// 手順の欄。初期局面は手順が空なので、復元できなかった行と区別して書く。
fn moves_text(item: &Item) -> Result<String> {
    match &item.moves {
        Some(moves) if moves.is_empty() => Ok("初期局面".to_owned()),
        Some(moves) => kif(moves),
        None => Ok(NO_MOVES_TEXT.to_owned()),
    }
}

/// 局面の手番と何手目 (`後手 14 手目`)。何手目が分からない行は `後手 ? 手目`。
fn position_text(item: &Item) -> String {
    let number = item.move_number.map_or_else(|| "?".to_owned(), |n| n.to_string());
    format!("{} {number} 手目", side_name(side(&item.key)))
}

fn queued_entries(
    states: &[TreeState],
    excluded: &Excluded,
    roots: &[&str],
    own: &str,
    suffix: &str,
) -> Vec<String> {
    let found: BTreeSet<_> = states
        .iter()
        .filter(|tree| tree_matches(tree, roots, own))
        .map(|t| format!("{} ({}, {}){suffix}", t.id, t.box_name, t.state))
        .collect();
    let ids: BTreeSet<_> = roots
        .iter()
        .filter_map(|key| excluded.get(&(key.to_string(), own.to_owned())))
        .flatten()
        .collect();
    found
        .into_iter()
        .chain(ids.into_iter().map(|id| format!("{id} (exclude-queue){suffix}")))
        .collect()
}

pub(super) fn kif(moves: &[String]) -> Result<String> {
    usi_moves_to_short_kif(&moves.iter().map(String::as_str).collect::<Vec<_>>())
}

/// 手順の後に 1 手を足した最後の手の表記。
pub(super) fn kif_last(moves: &[String], mv: &str) -> Result<String> {
    let mut all = moves.to_vec();
    all.push(mv.to_owned());
    Ok(kif(&all)?.rsplit(' ').next().unwrap_or_default().to_owned())
}

pub(super) fn side_name(side: &str) -> &'static str {
    if side == "b" { "先手" } else { "後手" }
}

fn markdown(
    args: &ExitReportArgs,
    items: &[Item],
    queued: &dyn Fn(&Item) -> Result<String>,
    enqueue_column: Option<(Vec<&str>, usize)>,
) -> Result<Vec<u8>> {
    let mut out = Vec::new();
    let title = if args.title.is_empty() {
        "出口の報告".to_owned()
    } else {
        format!("{} の出口の報告", args.title)
    };
    writeln!(out, "# {title}\n")?;
    writeln!(
        out,
        "重み = その出口に来る割合。何手目 = その局面で次に指す手の番号 (先手は奇数、後手は偶数)。出口の局面 = 止まった局面の手番と何手目で、かっこの中は手番が RAMU か相手か (own の止まりは RAMU の手番、out・rare は相手の手番、max は辿りの上限の手数による)。値 = RAMU が最後に指した定跡の手の値 (プラス = 先手良し)、出所 = 元データの value_kind。目標: 先手 {:+} 以上・後手 {:+} 未満。受付 = 同じ根・同じ側の段 1 以上の木 (id、台、状態)。根を移す行は出口と続きの先の両方を照合し、続きの先の一致には「(続きの先)」を添えます。\n",
        args.target_black, args.target_white
    )?;
    let (heading, separator) = if let Some((_, count)) = &enqueue_column {
        writeln!(out, "通過局面で除外した行 (excluded-through) は {count} 件です。\n")?;
        (" enqueue |", "---|")
    } else {
        ("", "")
    };
    let write_enqueue = |out: &mut Vec<u8>, i: usize| -> Result<()> {
        if let Some((cells, _)) = &enqueue_column {
            write!(out, " {} |", cells[i])?;
        }
        Ok(())
    };
    let exits = |out: &mut Vec<u8>, title: &str, note: &str, class: Class| -> Result<()> {
        writeln!(out, "## {title}\n")?;
        if !note.is_empty() {
            writeln!(out, "{note}\n")?;
        }
        for side in ["b", "w"] {
            let rows: Vec<_> = items
                .iter()
                .enumerate()
                .filter(|(_, i)| i.class == class && i.side == side)
                .collect();
            if rows.is_empty() {
                continue;
            }
            writeln!(out, "### RAMU が{}\n", side_name(side))?;
            let (settle_heading, settle_separator) = if class == Class::Shallow {
                ("", "")
            } else {
                (" 元データの続き (手数 / 末端の先手値 / 理由) |", "---|")
            };
            writeln!(
                out,
                "| 出口の局面 | 重み | 値 | 出所 | 目標 | 受付 | 手順 |{settle_heading}{heading}\n|---|---:|---:|---|---|---|---|{settle_separator}{separator}"
            )?;
            for (i, r) in rows {
                write!(
                    out,
                    "| {} ({}) | {:.3} | {} | {} | {} | {} | {} |",
                    position_text(r),
                    if super::model::side(&r.key) == side {
                        "RAMU"
                    } else {
                        "相手"
                    },
                    r.weight,
                    fmt_value(r.value_black),
                    r.kind,
                    target_text(args.meets(r.value_black, side)),
                    queued(r)?,
                    moves_text(r)?
                )?;
                if let Some(line) = &r.settle {
                    let value =
                        line.value_black.map_or_else(|| "不明".to_owned(), |v| fmt_value(Some(v)));
                    write!(out, " {} 手 / {value} / {} |", line.moves.len(), line.end.name())?;
                }
                write_enqueue(out, i)?;
                writeln!(out)?;
            }
            writeln!(out)?;
        }
        Ok(())
    };
    let min = args.min_weight;
    let cp = args.settle_cp;
    let run = args.settle_run;
    let (condition, requirement, alt_note) = if run == 1 {
        (format!("末端の値が ±{cp} に達する"), String::new(), "値は alt の先手値です。")
    } else {
        (
            format!("末尾 {run} 局面で評価値がすべて +{cp} 以上かすべて -{cp} 以下になる"),
            format!("（同じ符号で末尾 {run} 局面連続が必要）"),
            "alt は連続数を使いません。",
        )
    };
    exits(
        &mut out,
        "1. 有望な出口 (目標に届き、一本道が決着している)",
        &format!(
            "止まりが out・rare・max で、RAMU の最後の手の値が木の伝播のもの。重み {min} 以上。一本道の{condition}か、千日手の筋・詰みに着く出口。"
        ),
        Class::Good,
    )?;
    exits(
        &mut out,
        "1b. 決着していない出口",
        &format!("目標に届くが、一本道が ±{cp} まで通っていない{requirement}。有望に数えない。"),
        Class::Unsettled,
    )?;
    exits(&mut out, "2a. 塞ぎたい出口: 計算済みで目標に届かない", "", Class::Bad)?;
    if args.bridge.is_some() {
        writeln!(out, "## 2b. 塞ぎたい出口: 伝播の切れ目 (`master audit --bridge-replies`)\n")?;
        writeln!(
            out,
            "補って伝播すると目標を割るか、main が 1 位から {} 以上負ける局面 (辿りの重み {} 以上)。目標と重みは RAMU の側ごとに判定し、main はその局面で手番の側が指す手。値は main の値 (補わない → 補う)。\n",
            args.gap_line, args.gap_min_weight
        )?;
        writeln!(
            out,
            "| RAMU の側 / 局面 | 重み | main | 補わない → 補う | 1 位 (補ったとき) | 受付 | その局面までの手順 |{heading}\n|---|---:|---|---|---|---|---|{separator}"
        )?;
        for (i, r) in items.iter().enumerate().filter(|(_, r)| r.class == Class::Gap) {
            let get =
                |name: &str| r.extra.iter().find(|(k, _)| *k == name).map(|(_, v)| v.as_str());
            let path = r.moves.as_deref().unwrap_or_default();
            let best = match (get("best"), get("best_value_black")) {
                (Some(best), Some(value)) => {
                    format!("{} {}", kif_last(path, best)?, fmt_value(value.parse().ok()))
                }
                _ => String::new(),
            };
            write!(
                out,
                "| RAMU が{} / {} | {:.3} | {} | {} → {} | {best} | {} | {} |",
                side_name(&r.side),
                position_text(r),
                r.weight,
                kif_last(path, get("main").unwrap_or_default())?,
                fmt_value(get("plain_black").and_then(|v| v.parse().ok())),
                fmt_value(r.value_black),
                queued(r)?,
                moves_text(r)?
            )?;
            write_enqueue(&mut out, i)?;
            writeln!(out)?;
        }
        writeln!(out)?;
    }
    if args.rejoin.is_some() {
        writeln!(
            out,
            "## 2c. 塞ぎたい出口: 相手が定跡に無い手で定跡の局面に戻る (`master rejoin`)\n"
        )?;
        writeln!(
            out,
            "戻った先の main の値が目標を割る所。局面は RAMU の手番で、RAMU の手 (期待の値) の後に相手が定跡に無い手を指し、戻った先で RAMU が main を指す。来る割合 = 局面の重み × その手の局数 / 局面の局数 ({} 以上)。手順は walk の表でその局面を通る行から取り、通る行が無ければ「{NO_MOVES_TEXT}」と書いて手を USI のまま載せる (何手目は rejoin の表の ply、それも空なら「?」)。受付は局面・RAMU の手の後の dig・戻った先を根にした木。\n",
            args.gap_min_weight
        )?;
        writeln!(
            out,
            "| 局面 (RAMU の手番) | 来る割合 | RAMU の手 (期待) | 相手の手 → 戻った先の main (値) | 受付 | その局面までの手順 |{heading}\n|---|---:|---|---|---|---|{separator}"
        )?;
        for (i, r) in items.iter().enumerate().filter(|(_, r)| r.class == Class::Rejoin) {
            let get = |name: &str| {
                r.extra
                    .iter()
                    .find(|(k, _)| *k == name)
                    .map(|(_, v)| v.as_str())
                    .unwrap_or_default()
            };
            let usi: Vec<&str> = [get("move"), get("rejoin_move"), get("rejoin_main")]
                .into_iter()
                .filter(|mv| !mv.is_empty())
                .collect();
            let shown: Vec<String> = match &r.moves {
                Some(path) => {
                    let mut all = path.clone();
                    all.extend(usi.iter().map(|mv| (*mv).to_owned()));
                    let text = kif(&all)?;
                    text.split(' ').skip(path.len()).map(str::to_owned).collect()
                }
                None => usi.iter().map(|mv| format!("`{mv}`")).collect(),
            };
            let at = |i: usize| shown.get(i).map(String::as_str).unwrap_or_default();
            write!(
                out,
                "| {} | {:.4} | {} ({}) | {} → {} ({}) | {} | {} |",
                position_text(r),
                r.weight,
                at(0),
                fmt_value(get("expected_black").parse().ok()),
                at(1),
                at(2),
                fmt_value(r.value_black),
                queued(r)?,
                moves_text(r)?
            )?;
            write_enqueue(&mut out, i)?;
            writeln!(out)?;
        }
        writeln!(out)?;
    }
    exits(
        &mut out,
        "3. 浅い出口 (相手のよくある応手が定跡に無い、own の止まり)",
        &format!(
            "直前の RAMU の手の値は出口の値ではない (応手の後の局面は読んでいない)。重み {min} 以上。"
        ),
        Class::Shallow,
    )?;
    exits(
        &mut out,
        "4. 値の出所が弱い重い出口 (木の伝播でない値)",
        &format!("重み {min} 以上。"),
        Class::Weak,
    )?;
    if args.own_alts {
        writeln!(out, "## 5. main の線にある代替手 (alt)\n")?;
        writeln!(
            out,
            "{alt_note}同じ根に合流する場合は、除外されない経路の未決着の値を優先します。着手後に合法手が無いか、対象の値がすべて絶対値 {cp} 以上の根は決着です。\n"
        )?;
        writeln!(
            out,
            "| alt の直後 (相手の手番) | alt | main | 値 | 出所 | 受付 | alt を含む手順 |{heading}\n|---|---|---|---:|---|---|---|{separator}"
        )?;
        for (i, r) in items.iter().enumerate().filter(|(_, r)| r.class == Class::Alt) {
            let path = r
                .moves
                .as_deref()
                .and_then(|moves| moves.split_last().map(|(_, prefix)| prefix))
                .context("alt の手順がありません")?;
            write!(
                out,
                "| {} | {} | {} | {} | {} | {} | {} |",
                position_text(r),
                kif_last(path, extra(r, "alt")?)?,
                kif_last(path, extra(r, "main")?)?,
                fmt_value(r.value_black),
                r.kind,
                queued(r)?,
                moves_text(r)?
            )?;
            write_enqueue(&mut out, i)?;
            writeln!(out)?;
        }
        writeln!(out)?;
    }
    Ok(out)
}

fn write_atomic(path: &Path, bytes: &[u8]) -> Result<()> {
    crate::common::io::write_atomic(path, std::str::from_utf8(bytes)?)
}

#[cfg(test)]
mod tests;
