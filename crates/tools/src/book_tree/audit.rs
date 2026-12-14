//! 定跡の元データの読みの値を `book_backprop` の後退解析で伝播し、main が伝播後の 1 位から
//! どれだけ負けるかを点検し、指定時には main を置き換える。

use super::deep::{Continuation, DeepArgs, ReplyFrequency};
use super::exits::disk::{Record, Sorter, read_record};
use super::master_table::{
    self, BookMove, MasterPosition, Row, format_master, parse_master, positions_from_rows,
};
use super::refutation::{self, RefutationOutputs, SideWeights};
use super::rejoin::WeightArgs;
use super::reply_graph::{BookIndex, apply_usi};
use super::schema::Schema;
use super::switch::{self, SingleQueueArgs, SingleRead, SwitchRule, from_child};
use super::targets::{
    DEFAULT_PRIORITY, Line, MAX_DEPTH, MAX_PRIORITY, Opts, parse_root, read_checked_lines,
};
use super::unpromotion;
#[cfg(test)]
use crate::book_backprop::evaluate_edges;
use crate::book_backprop::{
    BackpropOptions, DrawValues, EdgeEvaluator, Graph, KeyLookup, MergeMode, MoveCache, MoveValue,
    PositionKey, PropagationStats, delta_buckets, graph_from_entries, parse_row, percentile,
    propagate_for_side, propagate_values, retain_known, write_book_atomic,
};
use crate::book_db::{position_from_sfen, static_position_from_sfen, strip_ply};
use crate::common::io::write_atomic;
use anyhow::{Context, Result, ensure};
use clap::Args;
use rayon::prelude::*;
use rshogi_core::movegen::{MoveList, generate_legal_all};
use rshogi_core::position::Position;
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fmt::Write as _;
use std::io::{BufRead, Write as _};
use std::path::{Path, PathBuf};

#[derive(Args, Debug)]
pub(super) struct AuditArgs {
    /// 定跡の元データの表 (TSV)
    #[arg(long)]
    master: PathBuf,
    /// 伝播後の 1 位を main にして元データを保存する
    #[arg(long, requires = "since")]
    apply: bool,
    /// curated の行がある局面でも main の置換・alt の降格を行う
    #[arg(long)]
    replace_curated: bool,
    /// 悪い alt を bench (控え) にする (--apply なしでは件数だけ確認)
    #[arg(long)]
    demote_alts: bool,
    /// 値が戻った bench (控え) を alt に戻す。main・alt の無い局面では、値のある bench の 1 位を値によらず main に、
    /// 残りを alt にしてから伝播する (--apply なしでは件数だけ確認)
    #[arg(long, conflicts_with = "fill_replies")]
    revive_bench: bool,
    /// alt を降格する値の上限 (手番側からの値)
    #[arg(long, default_value_t = -150, allow_hyphen_values = true)]
    bad_eval: i32,
    /// 置換の note に付けるタグ (--apply 時は必須)
    #[arg(long)]
    since: Option<String>,
    /// 語彙と読み条件の表を置いたディレクトリ
    #[arg(long)]
    schema: Option<PathBuf>,
    /// 点検の表 (TSV) の出力先
    #[arg(long)]
    table: PathBuf,
    /// 点検の線。main が伝播後の 1 位からこの値以上負ける局面を表に出す。--deep-plies 指定時は線未満も対象にする。
    /// --switch-rule propagated では要約の区切りと --bridge-table の線だけに使う
    #[arg(long, default_value_t = 40)]
    line: i32,
    /// main を替える局面の決め方。propagated は 1 位の値が手の先の局面から来ていれば、main の値の出所によらず
    /// 差が 1 でも替え、1 位が 直接の読みなら替えない (--single-enqueue-out でその手を伸ばす木を出す)
    #[arg(long, value_enum, default_value_t = SwitchRule::Line)]
    switch_rule: SwitchRule,
    #[command(flatten)]
    single: SingleQueueArgs,
    /// 両方の手の先で元データの main が N 手以上続けば、正の差が --line 未満でも対象にする (--switch-rule line だけ)
    #[arg(long, value_parser = clap::builder::RangedU64ValueParser::<usize>::new().range(1..))]
    deep_plies: Option<usize>,
    #[command(flatten)]
    deep: DeepArgs,
    /// alt の降格・bench の復帰を判定する基準値との差
    #[arg(long, default_value_t = 100)]
    demote_line: i32,
    /// 先手を自分として解くときの千日手の値 (対局の DrawValueBlack に揃える)
    #[arg(long, default_value_t = -70, allow_hyphen_values = true)]
    draw_value_black: i32,
    /// 後手を自分として解くときの千日手の値 (対局の DrawValueWhite に揃える)
    #[arg(long, default_value_t = 70, allow_hyphen_values = true)]
    draw_value_white: i32,
    /// 値の分かる手だけを載せた、伝播後の値つき .db の出力先。手の行の depth の列は値の出所
    /// (1 は手の読みの値、2 は行き先の局面から伝播した値)
    #[arg(long)]
    out_db: Option<PathBuf>,
    /// 反駁の表 (TSV) の出力先。伝播後の 1 位が伸ばしていない手で、伸ばした手の最善を
    /// --refutation-margin 以上上回る局面を書く
    #[arg(long)]
    refutation_table: Option<PathBuf>,
    /// 反駁の線。伸ばしていない手の最善が伸ばした手の最善をこの値以上上回る局面を出す
    #[arg(long, default_value_t = 1)]
    refutation_margin: i32,
    /// 反駁の局面ごとに、伸ばしていない手を指した後の局面を根にした `tree enqueue --from` の行 (JSON Lines) の出力先
    #[arg(long)]
    enqueue_out: Option<PathBuf>,
    /// キューの行の depth
    #[arg(
        long,
        default_value_t = 2,
        value_parser = clap::builder::RangedU64ValueParser::<usize>::new().range(0..=MAX_DEPTH as u64)
    )]
    refutation_depth: usize,
    /// キューの行の数の上限 (表の順で先から)
    #[arg(long)]
    refutation_max: Option<usize>,
    /// キューの行の priority の基準。表の順位 (0 始まり、99 で頭打ち) を足す
    #[arg(
        long,
        default_value_t = DEFAULT_PRIORITY,
        value_parser = clap::value_parser!(u32).range(0..=i64::from(MAX_PRIORITY - 99))
    )]
    priority: u32,
    /// 読みの値の無い手を指した後の、元データに無い相手の手番の局面を、応手が元データの局面に着く手だけで補って伝播する
    /// (補った局面の値は定跡に無い応手を見ない分だけ甘い)
    #[arg(long, conflicts_with = "apply")]
    fill_replies: bool,
    /// 読みの値のある手を指した後の、元データに無い相手の手番の局面を補う (--fill-replies とは同時に指定しない)。補った局面には、
    /// その手の読みの値を「定跡に無い応手」の値として残すので、手の値は読みの値と定跡の応手の先の値の悪い方になる
    #[arg(long, conflicts_with = "fill_replies")]
    bridge_replies: bool,
    /// 相手の手番では、読みの値のある record も伝播に使う。record だけの相手の手番の局面には、着く手の読みの値を
    /// --bridge-replies と同じ形で残すので、手の値は読みの値と record の先の値の悪い方になる
    #[arg(long)]
    opp_records: bool,
    /// 相手の手番では、読みの値のある bench (控え) も伝播に使う。規則は --opp-records の record と同じ
    #[arg(long)]
    opp_bench: bool,
    /// 相手の手番では、元データの局面へ直接合流する合法手のうち、伝播に入っていない手も使う
    #[arg(long)]
    opp_joins: bool,
    /// 先手番・後手番とも、bench (控え) と record (不要な不成を除く) も伝播に使い、両方の手番を 1 つのグラフで解く。
    /// 手の値は行き先の局面の最善値の符号を反転した値にそろう。--opp-records・--opp-bench・--opp-joins とは併用しない
    #[arg(long, conflicts_with_all = ["opp_records", "opp_bench", "opp_joins"])]
    with_bench: bool,
    /// 先手番・後手番とも、元データの局面へ直接合流する合法手も伝播に使い、両方の手番を 1 つのグラフで解く。
    /// --revive-bench と --apply を付けると、合流手を全部元データに足す (役割は値で alt か bench)。
    /// bench で足した手も次から伝播に使うよう、--with-bench と一緒に指定する
    #[arg(long, requires = "with_bench", conflicts_with_all = ["opp_records", "opp_bench", "opp_joins"])]
    with_joins: bool,
    /// --bridge-replies で main の値が補わないときより --line 以上悪くなった局面の表 (TSV) の出力先
    #[arg(long, requires = "bridge_replies")]
    bridge_table: Option<PathBuf>,
    /// bridge の局面を根にした tree enqueue --from の行 (JSON Lines)
    #[arg(long, requires = "bridge_replies")]
    bridge_enqueue_out: Option<PathBuf>,
    #[arg(long, default_value_t = 6, value_parser = clap::builder::RangedU64ValueParser::<usize>::new().range(0..=MAX_DEPTH as u64))]
    bridge_depth: usize,
    /// キューの行数の上限 (表の順で先から)
    #[arg(long)]
    bridge_max: Option<usize>,
    #[arg(long, default_value_t = DEFAULT_PRIORITY, value_parser = clap::value_parser!(u32).range(0..=i64::from(MAX_PRIORITY - 99)))]
    bridge_priority: u32,
    #[arg(long)]
    bridge_opp_n: Option<usize>,
    #[arg(long, allow_hyphen_values = true)]
    bridge_stop: Option<i32>,
    #[arg(long)]
    bridge_rounds: Option<usize>,
    #[arg(long, allow_hyphen_values = true)]
    bridge_draw_black: Option<i32>,
    #[arg(long, allow_hyphen_values = true)]
    bridge_draw_white: Option<i32>,
    /// 指定順に読み、id ごとの最後の行を使う
    #[arg(long)]
    bridge_exclude_queue: Vec<PathBuf>,
    #[arg(long, default_value_t = 6)]
    bridge_exclude_min_depth: usize,
    #[command(flatten)]
    weight: WeightArgs,
    /// スレッド数 (0 = 全コア)。結果はスレッド数によらない
    #[arg(long, default_value_t = 0)]
    threads: usize,
}

impl AuditArgs {
    fn bridge_opts(&self) -> Opts {
        Opts {
            opp_n: self.bridge_opp_n,
            stop: self.bridge_stop,
            rounds: self.bridge_rounds,
            draw_black: self.bridge_draw_black,
            draw_white: self.bridge_draw_white,
            ..Opts::default()
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Origin {
    /// 直接の読み (book 内に子局面が無い)。
    Eval,
    /// book 内の子局面から伝播した値。
    Propagated,
}

impl Origin {
    pub(super) fn as_str(self) -> &'static str {
        match self {
            Origin::Eval => "eval",
            Origin::Propagated => "propagated",
        }
    }
}

/// 伝播後の手。値の分かる手だけ。
#[derive(Debug, Clone, PartialEq)]
pub(super) struct AuditedMove {
    pub mv: String,
    pub value: i32,
    pub origin: Origin,
    pub eval: Option<i32>,
    /// 1 位と同値で選ばれず、`value` を -1 した手か (補正前の値は `value + 1`)。
    pub tie_lowered: bool,
}

/// 点検の表の 1 行。
#[derive(Debug, Clone, PartialEq)]
pub(super) struct Finding {
    pub key: String,
    pub ply: String,
    pub source: String,
    pub main: AuditedMove,
    pub best: AuditedMove,
    cycle_exit: bool,
    /// main の値が分からず、値の分かる手の 1 位を main にする行か。`main.value` は 1 位と同じ値を置く。
    unknown_main: bool,
}

impl Finding {
    pub fn gap(&self) -> i32 {
        self.best.value - self.main.value
    }
}

/// 手番ごと (0 = 先手番、1 = 後手番) の数。
type BySide = [usize; 2];

/// 元データに足した合流手の手番別の手数。
#[derive(Default)]
struct JoinRows {
    alt: BySide,
    bench: BySide,
}

#[derive(Debug, Default, PartialEq)]
pub(super) struct AuditSummary {
    pub positions: BySide,
    /// main・alt の手の数。
    pub moves: usize,
    pub records: usize,
    pub opponent_record_positions: Option<usize>,
    pub opponent_record_moves: usize,
    /// 相手の手として使った行の役割 (要約の見出し)。空なら record。
    pub opponent_roles: String,
    opponent_joins: JoinUsage,
    /// bench・合流手を両方の手番で使い、1 つのグラフで解いた。
    both_sides: bool,
    cycle_exits: usize,
    /// 値の分かる手の数。
    pub known_moves: usize,
    pub illegal_moves: usize,
    /// main・alt が 2 手以上の局面の数。
    pub multi_move_positions: BySide,
    /// 読みの値のある手のうち、伝播で値が変わった手の、差の絶対値ごとの数。
    pub abs_deltas: BTreeMap<i32, usize>,
    /// 読みの値が無く、伝播で値が付いた手の数。
    pub propagated_without_eval: usize,
    /// main が 1 位から線未満で負ける局面の数。
    pub below_line: BySide,
    /// main が 1 位から線以上負ける局面の数。
    pub at_or_above_line: BySide,
    /// 両方の先が指定手数以上続くため、線未満でも対象にした局面の数。
    pub deep_below_line: BySide,
    pub unknown_main: BySide,
    /// main の値が分からない局面のうち、main・alt が 2 手以上の局面の数。
    pub unknown_main_multi: BySide,
    /// main の値が分からず、値の分かる手の 1 位を main の置換候補にした局面。
    pub unknown_main_switched: BySide,
    pub nontrivial_sccs: usize,
    pub max_scc_size: usize,
    /// 補った局面のうち、着く手の読みの値を残した局面の数 (`--bridge-replies`)。
    pub bridged_positions: usize,
    /// 伝播のために補った、元データに無い相手の手番の局面の数。
    pub reply_positions: usize,
}

pub(super) fn run(args: AuditArgs) -> Result<()> {
    run_with_revivals(args).map(|_| ())
}

fn run_with_revivals(args: AuditArgs) -> Result<Revivals> {
    super::reply_graph::thread_pool(args.threads)?.install(|| run_in_pool(args))
}

fn run_in_pool(args: AuditArgs) -> Result<Revivals> {
    ensure!(!args.apply || args.since.is_some(), "--apply には --since が必要です");
    if let Some(since) = &args.since {
        ensure!(!since.trim().is_empty(), "--since を指定してください");
        ensure!(!since.contains(['\t', '\r', '\n']), "since にタブや改行は使えません");
    }
    let fill = if args.bridge_replies {
        Fill::Bridge
    } else if args.fill_replies {
        Fill::Unread
    } else {
        Fill::Off
    };
    ensure!(
        !(args.apply && fill == Fill::Unread),
        "--apply と --fill-replies は併用できません"
    );
    ensure!(
        !(args.demote_alts && fill == Fill::Unread),
        "--demote-alts と --fill-replies は併用できません"
    );
    ensure!(
        !(args.revive_bench && fill == Fill::Unread),
        "--revive-bench と --fill-replies は併用できません"
    );
    ensure!(
        (args.bridge_table.is_none() && args.bridge_enqueue_out.is_none()) || args.bridge_replies,
        "--bridge-table / --bridge-enqueue-out は --bridge-replies と一緒に使います"
    );
    let propagated_rule = args.switch_rule == SwitchRule::Propagated;
    ensure!(
        !propagated_rule || args.deep_plies.is_none(),
        "--deep-plies は --switch-rule line と一緒に使います"
    );
    ensure!(
        propagated_rule || args.single.single_enqueue_out.is_none(),
        "--single-enqueue-out は --switch-rule propagated と一緒に使います"
    );
    if args.single.single_enqueue_out.is_some() {
        args.single.check()?;
    }
    let schema = Schema::load(args.schema.as_deref())?;
    ensure!(args.demote_line > 0, "--demote-line は 1 以上にしてください");
    ensure!(args.line > 0, "--line は 1 以上にしてください");
    ensure!(args.refutation_margin > 0, "--refutation-margin は 1 以上にしてください");
    let refutation = args.refutation_table.is_some() || args.enqueue_out.is_some();
    let bridge_output = args.bridge_table.is_some() || args.bridge_enqueue_out.is_some();
    let single_output = args.single.single_enqueue_out.is_some();
    ensure!(
        refutation || bridge_output || single_output || args.weight.opp_freq.is_none(),
        "--opp-freq は --refutation-table / --enqueue-out / --bridge-table / --bridge-enqueue-out / --single-enqueue-out と一緒に使います"
    );
    args.bridge_opts().check()?;
    ensure!(
        args.deep_plies.is_some() || args.deep.deep_opp_freq.is_none(),
        "--deep-opp-freq は --deep-plies と一緒に使います"
    );
    args.weight.check()?;
    let mut inputs = vec![("--master", args.master.as_path())];
    for path in &args.bridge_exclude_queue {
        if args.apply {
            reject_same_file(&args.master, &[("--bridge-exclude-queue", path.as_path())])?;
        }
        inputs.push(("--bridge-exclude-queue", path.as_path()));
    }
    for path in &args.single.exclude_queue {
        if args.apply {
            reject_same_file(&args.master, &[("--exclude-queue", path.as_path())])?;
        }
        inputs.push(("--exclude-queue", path.as_path()));
    }
    for path in &args.single.walk_table {
        if args.apply {
            reject_same_file(&args.master, &[("--walk-table", path.as_path())])?;
        }
        inputs.push(("--walk-table", path.as_path()));
    }
    inputs.extend(args.weight.inputs());
    if let Some(freq) = &args.deep.deep_opp_freq {
        inputs.push(("--deep-opp-freq", freq.as_path()));
        if args.apply {
            reject_same_file(&args.master, &[("--deep-opp-freq", freq.as_path())])?;
        }
    }
    let deep_freq = args
        .deep
        .deep_opp_freq
        .as_deref()
        .map(|path| ReplyFrequency::read(path, args.deep.deep_min_games))
        .transpose()?;
    let schema_paths = args.schema.as_deref().map(super::schema::paths);
    inputs.extend(schema_paths.iter().flatten().map(|p| ("--schema", p.as_path())));
    let outputs: Vec<(&str, &Path)> = [
        ("--table", Some(args.table.as_path())),
        ("--out-db", args.out_db.as_deref()),
        ("--refutation-table", args.refutation_table.as_deref()),
        ("--enqueue-out", args.enqueue_out.as_deref()),
        ("--bridge-table", args.bridge_table.as_deref()),
        ("--bridge-enqueue-out", args.bridge_enqueue_out.as_deref()),
        ("--single-enqueue-out", args.single.single_enqueue_out.as_deref()),
    ]
    .into_iter()
    .filter_map(|(name, path)| Some((name, path?)))
    .collect();
    for (i, (name, path)) in outputs.iter().enumerate() {
        let mut others = inputs.clone();
        others.extend(outputs[..i].iter().copied());
        reject_same_file(path, &others).with_context(|| format!("{name} の出力先"))?;
    }
    let opponent_roles: Vec<&str> = [
        (args.opp_records || args.with_bench, "record"),
        (args.opp_bench || args.with_bench, "bench"),
    ]
    .into_iter()
    .filter_map(|(on, role)| on.then_some(role))
    .collect();
    let mut unplayed = BTreeMap::new();
    let mut unplayed_moves = UnplayedMoves::new();
    let full_rows = args.apply || args.demote_alts || args.revive_bench;
    let mut promoted = BySide::default();
    let (original, mut rows, positions, curated_records) = if full_rows {
        let original = std::fs::read(&args.master)?;
        let rows = parse_master(std::str::from_utf8(&original)?)?;
        master_table::validate(&rows)?;
        for row in &rows {
            schema.validate_row(row)?;
        }
        let positions =
            positions_from_rows(rows.iter().enumerate().map(|(i, row)| Ok((i + 2, row))))?;
        (original, rows, positions, BTreeSet::new())
    } else {
        let reader = std::io::BufReader::new(std::fs::File::open(&args.master)?);
        let mut rows = Vec::new();
        let mut curated_records = BTreeSet::new();
        let mut seen = BTreeSet::new();
        let positions = positions_from_rows(master_table::read_rows(reader)?.map(|entry| {
            let (at, row) = entry?;
            schema.validate_row(&row)?;
            ensure!(
                seen.insert((row.get("key").to_owned(), row.get("move").to_owned())),
                "同じ手の行が重なっています: {} {}",
                row.get("key"),
                row.get("move")
            );
            let is_unplayed = master_table::is_unplayed(row.get("role"));
            if !is_unplayed || opponent_roles.contains(&row.get("role")) {
                rows.push(row.clone());
            } else if row.get("tier") == "curated" {
                curated_records.insert(row.get("key").to_owned());
            }
            if (args.opp_joins || args.with_joins) && is_unplayed {
                remember_unplayed(&mut unplayed, &row);
            }
            if args.with_joins && is_unplayed {
                remember_row_move(&mut unplayed_moves, &row);
            }
            Ok((at, row))
        }))?;
        drop(seen);
        curated_records.retain(|key| positions.0.contains_key(key));
        master_table::validate(&rows)?;
        (Vec::new(), rows, positions, curated_records)
    };
    let unpromoted = unpromotion::demote_rows(&mut rows, args.since.as_deref().unwrap_or("確認"))?;
    let positions = if unpromoted.total() > 0 {
        master_table::validate(&rows)?;
        let (mut changed, records) = positions;
        for key in &unpromoted.keys {
            changed.remove(key);
        }
        let rebuilt = positions_from_rows(
            rows.iter()
                .enumerate()
                .filter(|(_, row)| unpromoted.keys.contains(row.get("key")))
                .map(|(i, row)| Ok((i + 2, row))),
        )?;
        changed.extend(rebuilt.0);
        (changed, records + unpromoted.total())
    } else {
        positions
    };
    // 1 つのグラフでは循環を伝播の保証の検査で扱うので、循環を塞ぐための record は要らない。値で役割を決めるよう
    // bench にしてから戻す判定にかける (不要な不成の record はそのまま)。
    let records_to_bench = if args.with_bench && args.revive_bench {
        bench_from_records(&mut rows, &schema, &args)?
    } else {
        BySide::default()
    };
    // 不要な不成を record にした後で判定し、それで main・alt が無くなった局面も同じ実行でつなぐ。
    let positions = if args.revive_bench {
        let (counts, keys) = promote_bench_only(&mut rows, &schema, &args)?;
        promoted = counts;
        if keys.is_empty() {
            positions
        } else {
            master_table::validate(&rows)?;
            let (mut changed, records) = positions;
            let rebuilt = positions_from_rows(
                rows.iter()
                    .enumerate()
                    .filter(|(_, row)| keys.contains(row.get("key")))
                    .map(|(i, row)| Ok((i + 2, row))),
            )?;
            changed.extend(rebuilt.0);
            (changed, records - promoted.iter().sum::<usize>())
        }
    } else {
        positions
    };
    eprintln!("{}", unpromoted.format());
    let draws = DrawValues {
        black: args.draw_value_black,
        white: args.draw_value_white,
    };
    ensure!(
        !args.with_joins || args.with_bench,
        "--with-joins は --with-bench と一緒に指定してください (bench で足した合流手も伝播に使うため)"
    );
    let both_sides = args.with_bench || args.with_joins;
    let records = if args.with_bench {
        Some(bench_and_record_moves(&rows)?)
    } else {
        (!opponent_roles.is_empty())
            .then(|| opponent_replies(&rows, &opponent_roles))
            .transpose()?
    };
    let joins = if args.opp_joins || args.with_joins {
        if full_rows {
            for row in rows.iter().filter(|row| master_table::is_unplayed(row.get("role"))) {
                remember_unplayed(&mut unplayed, row);
                if args.with_joins {
                    remember_row_move(&mut unplayed_moves, row);
                }
            }
        }
        let mut joins =
            find_opponent_joins(&positions.0, records.as_ref(), &unplayed, &unplayed_moves)?;
        if args.with_joins {
            // 元データに足さない手を伝播にだけ残すと、局面の値を決める手を書き出しで指せない。
            for (key, joined) in joins.iter_mut() {
                let mut kept = Vec::with_capacity(joined.moves.len());
                for m in joined.moves.drain(..) {
                    if !unpromotion::is_needless(key, &m.mv)? {
                        kept.push(m);
                    }
                }
                joined.moves = kept;
            }
            joins.retain(|_, joined| !joined.moves.is_empty());
        }
        joins
    } else {
        BTreeMap::new()
    };
    drop(unplayed);
    drop(unplayed_moves);
    let opponent = Opponent {
        records: records.as_ref(),
        joins: (!joins.is_empty()).then_some(&joins),
        both_sides,
    };
    let (findings, mut summary, book) = audit_select(
        &positions,
        draws,
        Select {
            line: args.line,
            rule: args.switch_rule,
            deep_plies: args.deep_plies,
            deep_freq: deep_freq.as_ref(),
        },
        fill,
        opponent,
    )?;
    summary.opponent_roles = opponent_roles.join("・");
    let (changes, replacements) = plan_replacements_with(
        &rows,
        &curated_records,
        &findings,
        &schema,
        args.since.as_deref().unwrap_or("確認"),
        args.replace_curated,
        args.switch_rule,
    )?;
    let weights = refutation::side_weights(&positions.0, &args.weight)?;
    let single = if single_output {
        let mut reads = single_reads(&findings);
        args.single.rank(&mut reads, weights.as_ref(), args.weight.min_weight)?;
        let (lines, excluded) = switch::queue(&reads, &args.single)?;
        Some((refutation::format_queue(&lines)?, lines.len(), excluded))
    } else {
        None
    };
    // 除外キューの読み込みや行の検査で失敗したときに表だけが更新されないよう、bridge の出力は書く前に全部作る。
    let bridge = if bridge_output {
        // 補う前に合流手の値が分からなくても、補った側と同じ解法で循環を残す。
        let comparison = Opponent {
            joins: opponent.joins.filter(|_| summary.opponent_joins.positions > 0),
            ..opponent
        };
        let mut worse = bridge_findings(&positions.0, draws, &book, args.line, comparison)?;
        weight_bridge_findings(&mut worse, weights.as_ref(), args.weight.min_weight);
        let table = args.bridge_table.as_ref().map(|_| format_bridge_table(&worse));
        let queue = match &args.bridge_enqueue_out {
            Some(_) => {
                let (lines, excluded) = bridge_queue(&worse, &args)?;
                Some((refutation::format_queue(&lines)?, lines.len(), excluded))
            }
            None => None,
        };
        Some((worse.len(), table, queue))
    } else {
        None
    };
    write_atomic(&args.table, &format_table(&findings))?;
    if let (Some(path), Some((text, queued, excluded))) = (&args.single.single_enqueue_out, single)
    {
        write_atomic(path, &text)?;
        println!(
            "直接の読みの手を伸ばす木のキューの行: {queued} (既存の木で除いた局面 {excluded})"
        );
    }
    if let Some((found, table, queue)) = bridge {
        if let (Some(path), Some(text)) = (&args.bridge_table, table) {
            write_atomic(path, &text)?;
        }
        if let (Some(path), Some((text, queued, excluded))) = (&args.bridge_enqueue_out, queue) {
            write_atomic(path, &text)?;
            println!("補った切れ目のキューの行: {queued} (除外 {excluded})");
        }
        println!("補って main の値が {} 以上悪くなった局面: {found}", args.line);
    }
    if let Some(out) = &args.out_db {
        let unread = if unread_bench_enters_graph(&args, fill) {
            if full_rows {
                unread_bench_values(rows.iter().cloned().map(Ok), &book)?
            } else {
                // 行を全部は持たない読み方では bench の行を読み捨てているので、元データを流し読みし直す。
                // 伝播の前に役割を変えるのは行を全部持つ読み方だけなので、ここで読む役割は伝播した時点と同じ。
                let reader = std::io::BufReader::new(std::fs::File::open(&args.master)?);
                unread_bench_values(master_table::read_rows(reader)?.map(|row| Ok(row?.1)), &book)?
            }
        } else {
            unread_bench_values(std::iter::empty(), &book)?
        };
        write_audited_db(out, &positions.0, &book, unread)?;
    }
    print!("{}", format_summary(&summary, args.line, draws, args.deep_plies));
    if let Some(path) = &args.deep.deep_opp_freq {
        println!("継続判定の相手頻度定跡: {}", path.display());
    }
    if refutation {
        let outputs = RefutationOutputs {
            table: args.refutation_table.as_deref(),
            enqueue_out: args.enqueue_out.as_deref(),
            margin: args.refutation_margin,
            depth: args.refutation_depth,
            max: args.refutation_max,
            priority: args.priority,
            weights: weights.as_ref(),
            min_weight: args.weight.min_weight,
        };
        print!("{}", refutation::write_outputs(&rows, &positions.0, &book, &outputs)?);
    }
    drop(weights);
    rewrite_rows(&mut rows, &changes);
    let mut edge_values = AuditedEdgeValues::new(&book, draws);
    let fallback =
        if args.revive_bench && args.with_bench && args.switch_rule == SwitchRule::Propagated {
            unknown_references(&rows, &joins, &positions.0, &mut edge_values, &schema, &args)?
        } else {
            BTreeMap::new()
        };
    let revivals = if args.revive_bench {
        revive_bench(&mut rows, &positions.0, &mut edge_values, &fallback, &schema, &args)?
    } else {
        Revivals::default()
    };
    let joined = if args.revive_bench && args.with_joins {
        add_joins(&mut rows, &joins, &mut edge_values, &positions.0, &fallback, &schema, &args)?
    } else {
        JoinRows::default()
    };
    drop(edge_values);
    drop(findings);
    drop(joins);
    drop(records);
    // 1 つのグラフでは bench と合流手が初めから伝播に入っているので、同じ実行で alt にした手も main の候補になる。
    // 足した後の行で解き直して main を選び直さないと、その手が main になるのが次の実行に遅れる。
    // 降格は main を選び直した後の役割と基準で判定する。選び直す前に判定すると、main から外れた手や、
    // 同じ実行で alt にした手より大きく悪くなった alt の降格が次の実行に遅れる。
    let needs_repick = both_sides && revivals.revived.iter().chain(&joined.alt).sum::<usize>() > 0;
    let (repicked, demotions) = if needs_repick {
        // 1 回目の伝播の結果を捨ててから解き直すので、グラフが 2 つ同時に載ることはない。
        drop(book);
        drop(positions);
        master_table::validate(&rows)?;
        let positions =
            positions_from_rows(rows.iter().enumerate().map(|(i, row)| Ok((i + 2, row))))?;
        let bench = bench_and_record_moves(&rows)?;
        let (mut findings, _, book) = audit_select(
            &positions,
            draws,
            Select {
                line: args.line,
                rule: args.switch_rule,
                deep_plies: args.deep_plies,
                deep_freq: deep_freq.as_ref(),
            },
            fill,
            Opponent {
                records: Some(&bench),
                joins: None,
                both_sides: true,
            },
        )?;
        drop(bench);
        // 1 回目で値の無い main を値の分かる alt に替えた局面は、戻した bench・合流手が直接の読みで上回っても
        // 替える。替えないと、局面の値を決めた手でない手を書き出しで指す。
        for f in &mut findings {
            if fallback.contains_key(&f.key) {
                f.unknown_main = true;
            }
        }
        let (changes, summary) = plan_replacements_with(
            &rows,
            &curated_records,
            &findings,
            &schema,
            args.since.as_deref().unwrap_or("確認"),
            args.replace_curated,
            args.switch_rule,
        )?;
        rewrite_rows(&mut rows, &changes);
        drop(findings);
        let demotions = args
            .demote_alts
            .then(|| demote_alts(&mut rows, &positions.0, &book, &schema, &args))
            .transpose()?;
        drop(book);
        (Some(summary.replaced), demotions)
    } else {
        let demotions = args
            .demote_alts
            .then(|| demote_alts(&mut rows, &positions.0, &book, &schema, &args))
            .transpose()?;
        drop(book);
        (None, demotions)
    };
    master_table::validate(&rows)?;
    if args.apply
        && (!changes.is_empty()
            || repicked.is_some_and(|r| r.iter().sum::<usize>() > 0)
            || unpromoted.total() > 0
            || demotions.as_ref().is_some_and(|d| d.total() > 0)
            || revivals.revived.iter().sum::<usize>() > 0
            || promoted.iter().sum::<usize>() > 0
            || joined.alt.iter().chain(&joined.bench).sum::<usize>() > 0
            || records_to_bench.iter().sum::<usize>() > 0)
    {
        write_master(&args.master, &original, &rows)?;
    }
    if args.demote_alts || args.revive_bench {
        println!("控えの判定: demote-line {} / bad-eval {}", args.demote_line, args.bad_eval);
    }
    if args.revive_bench {
        println!(
            "main・alt の無い局面で控えから main・alt に戻した手: 先手番 {}・後手番 {}",
            promoted[0], promoted[1]
        );
        println!(
            "bench から alt に戻す手: 先手番 {}・後手番 {} / curated の main が無い控え {}",
            revivals.revived[0], revivals.revived[1], revivals.curated_without_main
        );
        if args.with_joins {
            println!(
                "元データに足す合流手: alt 先手番 {}・後手番 {} / bench 先手番 {}・後手番 {}",
                joined.alt[0], joined.alt[1], joined.bench[0], joined.bench[1]
            );
        }
        if args.with_bench {
            println!(
                "record から bench にした手: 先手番 {}・後手番 {}",
                records_to_bench[0], records_to_bench[1]
            );
        }
        if let Some(replaced) = repicked {
            println!(
                "alt にした手を含めて main を選び直した局面: 先手番 {}・後手番 {}",
                replaced[0], replaced[1]
            );
        }
    }
    if let Some(demotions) = demotions {
        println!("{}", demotions.format());
    }
    println!(
        "{}: {}",
        if args.apply {
            "元データに反映"
        } else {
            "確認だけ (--apply なし)"
        },
        replacements.format()
    );
    Ok(revivals)
}

#[derive(Debug, Default, PartialEq)]
struct ReplacementSummary {
    replaced: BySide,
    curated: usize,
    skipped_curated: usize,
    protected: usize,
    eval: usize,
    /// --switch-rule propagated なら真。1 位の値の出所で替えなかった局面の書き方を分ける。
    propagated: bool,
    missing: usize,
}

impl ReplacementSummary {
    fn format(&self) -> String {
        let eval = if self.propagated {
            format!("1 位の値が 1 段なので替えなかった局面 {}", self.eval)
        } else {
            format!("1 位が伸ばしていない手なので替えなかった局面 {}", self.eval)
        };
        format!(
            "置換する局面: 先手番 {}・後手番 {} (うち curated {}), curated なので替えなかった局面 {}, source が置換対象でない局面 {}, {eval}, 対象行が無いか main・alt でない局面 {}",
            self.replaced[0],
            self.replaced[1],
            self.curated,
            self.skipped_curated,
            self.protected,
            self.missing
        )
    }
}

type Changes = BTreeMap<(String, String), Row>;

/// 点検の表のうち、1 位の値が 1 段の局面 (--switch-rule propagated では替えない局面)。
fn single_reads(findings: &[Finding]) -> Vec<SingleRead> {
    findings
        .iter()
        // 1 位の値が伝播した値なら main を替えるので、読み足すのは 1 位の値が 1 段の局面だけ。
        .filter(|f| !f.cycle_exit && !f.unknown_main && f.best.origin == Origin::Eval)
        .filter_map(|f| {
            let moves: Vec<String> = [&f.main, &f.best]
                .into_iter()
                .filter(|m| m.origin == Origin::Eval)
                .map(|m| m.mv.clone())
                .collect();
            (!moves.is_empty()).then(|| SingleRead {
                key: f.key.clone(),
                ply: f.ply.clone(),
                main: f.main.mv.clone(),
                main_value: f.main.value,
                best: f.best.mv.clone(),
                best_value: f.best.value,
                moves,
                weight: None,
            })
        })
        .collect()
}

#[cfg(test)]
fn plan_replacements(
    rows: &[Row],
    curated_records: &BTreeSet<String>,
    findings: &[Finding],
    schema: &Schema,
    since: &str,
    replace_curated: bool,
) -> Result<(Changes, ReplacementSummary)> {
    plan_replacements_with(
        rows,
        curated_records,
        findings,
        schema,
        since,
        replace_curated,
        SwitchRule::Line,
    )
}

fn plan_replacements_with(
    rows: &[Row],
    curated_records: &BTreeSet<String>,
    findings: &[Finding],
    schema: &Schema,
    since: &str,
    replace_curated: bool,
    rule: SwitchRule,
) -> Result<(Changes, ReplacementSummary)> {
    let selected: BTreeMap<_, _> =
        rows.iter().map(|row| ((row.get("key"), row.get("move")), row)).collect();
    let curated_keys: BTreeSet<_> = rows
        .iter()
        .filter(|row| row.get("tier") == "curated")
        .map(|row| row.get("key"))
        .collect();
    let mut changes = BTreeMap::new();
    let mut summary = ReplacementSummary {
        propagated: rule == SwitchRule::Propagated,
        ..ReplacementSummary::default()
    };
    for f in findings {
        if !f.cycle_exit && !f.unknown_main && f.best.origin == Origin::Eval {
            summary.eval += 1;
            continue;
        }
        let main = selected.get(&(f.key.as_str(), f.main.mv.as_str()));
        let best = selected.get(&(f.key.as_str(), f.best.mv.as_str()));
        let (Some(&main), Some(&best)) = (main, best) else {
            summary.missing += 1;
            continue;
        };
        if main.get("role") != "main" || best.get("role") != "alt" {
            summary.missing += 1;
            continue;
        }
        if !schema.replaceable(main.get("source")) {
            summary.protected += 1;
            continue;
        }
        if !replace_curated
            && (curated_keys.contains(f.key.as_str()) || curated_records.contains(&f.key))
        {
            summary.skipped_curated += 1;
            continue;
        }
        let tier = main.get("tier");
        let curated = tier == "curated";
        let mut old = main.clone();
        let mut new = best.clone();
        old.set("role", "alt".into());
        old.set("tier", "wide".into());
        new.set("role", "main".into());
        new.set("tier", tier.into());
        for (row, reason) in [
            (
                &mut old,
                format!(
                    "{}ので main から alt{}",
                    if f.unknown_main {
                        "値が分からない"
                    } else {
                        "伝播後の 1 位でない"
                    },
                    if curated {
                        " (curated から wide)"
                    } else {
                        ""
                    }
                ),
            ),
            (
                &mut new,
                if f.unknown_main {
                    "main の値が分からず値の分かる手の 1 位なので alt から main"
                } else {
                    "伝播後の 1 位なので alt から main"
                }
                .into(),
            ),
        ] {
            let note = row.get("note");
            row.set(
                "note",
                format!("{note}{}{since}: {reason}", if note.is_empty() { "" } else { "。" }),
            );
            schema.validate_row(row)?;
        }
        changes.insert((f.key.clone(), f.main.mv.clone()), old);
        changes.insert((f.key.clone(), f.best.mv.clone()), new);
        summary.replaced[usize::from(f.key.split_whitespace().nth(1) == Some("w"))] += 1;
        summary.curated += usize::from(curated);
    }
    Ok((changes, summary))
}

fn rewrite_rows(rows: &mut [Row], changes: &Changes) {
    for row in rows {
        if let Some(updated) = changes.get(&(row.get("key").into(), row.get("move").into())) {
            *row = updated.clone();
        }
    }
}

fn write_master(path: &Path, original: &[u8], rows: &[Row]) -> Result<()> {
    master_table::validate(rows)?;
    let text = format_master(rows);
    ensure!(std::fs::read(path)? == original, "元データが点検中に変更されたため保存しません");
    write_atomic(path, &text)
}

#[derive(Debug, Default, PartialEq)]
struct DemotionSummary {
    bad: BySide,
    gap: BySide,
    unknown: usize,
    protected: usize,
    skipped_curated: usize,
}

impl DemotionSummary {
    fn total(&self) -> usize {
        self.bad.iter().chain(&self.gap).sum()
    }

    fn format(&self) -> String {
        format!(
            "bench (控え) に降格する alt: 先手番 {}・後手番 {} / 理由 (a) 値: 先手番 {}・後手番 {} / 理由 (b) 差: 先手番 {}・後手番 {} / 値が不明 {} / source が保護対象 {} / curated なので降格しなかった局面 {}",
            self.bad[0] + self.gap[0],
            self.bad[1] + self.gap[1],
            self.bad[0],
            self.bad[1],
            self.gap[0],
            self.gap[1],
            self.unknown,
            self.protected,
            self.skipped_curated
        )
    }
}

fn demote_alts(
    rows: &mut [Row],
    positions: &BTreeMap<String, MasterPosition>,
    book: &AuditedBook,
    schema: &Schema,
    args: &AuditArgs,
) -> Result<DemotionSummary> {
    let mut indices: BTreeMap<&str, Vec<usize>> = BTreeMap::new();
    for (i, row) in rows.iter().enumerate() {
        indices.entry(row.get("key")).or_default().push(i);
    }
    let groups: Vec<_> = positions
        .iter()
        .map(|(key, position)| {
            (key, position, indices.get(key.as_str()).cloned().unwrap_or_default())
        })
        .collect();
    drop(indices);
    let mut summary = DemotionSummary::default();
    for ((key, position, indices), known) in groups.into_iter().zip(&book.known) {
        if !args.replace_curated && indices.iter().any(|&i| rows[i].get("tier") == "curated") {
            summary.skipped_curated += 1;
            continue;
        }
        let moves = audited_moves(book.graph_for(key), key, position, known)?;
        let values: BTreeMap<_, _> = moves
            .iter()
            .flatten()
            .map(|m| (m.mv.as_str(), i64::from(m.value) + i64::from(m.tie_lowered)))
            .collect();
        // main はこの実行で置き換えた後の行の役割で見る (次の実行の伝播では、その手が main になるため)。
        let main = indices
            .iter()
            .map(|&i| &rows[i])
            .find(|row| row.get("role") == "main")
            .map_or(position.moves[0].mv.as_str(), |row| row.get("move"));
        let best = reference_best(&moves, main);
        let side = usize::from(key.split_whitespace().nth(1) == Some("w"));
        for i in indices {
            let row = &mut rows[i];
            if row.get("role") != "alt" {
                continue;
            }
            // 伝播の後に alt に戻した手は、そのグラフに入っていない (`--with-bench` の無い実行) ので判定しない。
            if !position.moves.iter().any(|m| m.mv == row.get("move")) {
                continue;
            }
            let Some(&value) = values.get(row.get("move")) else {
                summary.unknown += 1;
                continue;
            };
            let Some(best) = best else {
                continue;
            };
            let gap = best - value;
            let by_gap = gap >= i64::from(args.demote_line);
            let by_bad = value <= i64::from(args.bad_eval) && value < best;
            if !by_gap && !by_bad {
                continue;
            }
            if !schema.replaceable(row.get("source")) {
                summary.protected += 1;
                continue;
            }
            row.set("role", "bench".into());
            let note = row.get("note");
            let since = args.since.as_deref().unwrap_or("確認");
            row.set("note", format!("{note}{}{since}: 伝播後の値が悪いので alt から bench (控え) (基準との差 {gap} / 値 {value} / demote-line {} / bad-eval {})",
                if note.is_empty() { "" } else { "。" }, args.demote_line, args.bad_eval));
            schema.validate_row(row)?;
            if by_gap {
                summary.gap[side] += 1;
            } else {
                summary.bad[side] += 1;
            }
        }
    }
    Ok(summary)
}

fn reference_best(moves: &[Option<AuditedMove>], main: &str) -> Option<i64> {
    moves
        .iter()
        .flatten()
        .filter(|m| m.origin == Origin::Propagated || m.mv == main)
        .map(|m| i64::from(m.value) + i64::from(m.tie_lowered))
        .max()
}

/// 行の手が局面で指せる手か。指し手の文字列は全体を検証する (末尾の余分な文字を許さない)。
fn playable(key: &str, usi: &str) -> Result<bool> {
    if rshogi_core::types::Move::from_usi_strict(usi).is_none() {
        return Ok(false);
    }
    let mut pos = position_from_sfen(&format!("{key} 1"))?;
    Ok(apply_usi(&mut pos, usi).is_ok())
}

/// 不要な不成でない record の行を bench にし、手番別の数を返す。source の保護と curated の扱いは控えを戻すのと
/// 同じにする。
fn bench_from_records(rows: &mut [Row], schema: &Schema, args: &AuditArgs) -> Result<BySide> {
    let since = args.since.as_deref().unwrap_or("確認");
    let curated: BTreeSet<String> = rows
        .iter()
        .filter(|row| row.get("tier") == "curated")
        .map(|row| row.get("key").to_owned())
        .collect();
    let mut counts = BySide::default();
    for row in rows.iter_mut() {
        if row.get("role") != "record"
            || !schema.replaceable(row.get("source"))
            || (!args.replace_curated && curated.contains(row.get("key")))
            || unpromotion::is_needless(row.get("key"), row.get("move"))?
        {
            continue;
        }
        let note = row.get("note");
        let note = format!(
            "{note}{}{since}: 循環は伝播で扱うので record から bench",
            if note.is_empty() { "" } else { "。" }
        );
        row.set("role", "bench".into());
        row.set("note", note);
        schema.validate_row(row)?;
        counts[usize::from(super::model::side(row.get("key")) == "w")] += 1;
    }
    Ok(counts)
}

/// main・alt の無い局面の控えのうち値のある手を、読みの値の 1 位を main に、残りを alt に戻す。伝播は
/// main・alt だけを辿るので、控えだけの局面は行き止まりになり、手前の手に読んだ時点の値が残る。控えの値は
/// 読んだ時点のもので、先を読み足した後の順位とは限らないため、ここでは差で振り分けない。同じ実行の伝播で
/// 局面の値は伝播後の 1 位になり、`--demote-alts`・`--switch-rule` が伝播後の値で役割を選び直す。
fn promote_bench_only(
    rows: &mut [Row],
    schema: &Schema,
    args: &AuditArgs,
) -> Result<(BySide, BTreeSet<String>)> {
    let mut by_key: BTreeMap<&str, Vec<usize>> = BTreeMap::new();
    for (i, row) in rows.iter().enumerate() {
        by_key.entry(row.get("key")).or_default().push(i);
    }
    let mut changes = Vec::new();
    for (key, indices) in by_key {
        if indices.iter().any(|&i| !master_table::is_unplayed(rows[i].get("role")))
            || (!args.replace_curated && indices.iter().any(|&i| rows[i].get("tier") == "curated"))
        {
            continue;
        }
        let mut candidates = Vec::new();
        for &i in &indices {
            let row = &rows[i];
            if row.get("role") != "bench"
                || !schema.replaceable(row.get("source"))
                || row.get("tier") == "curated"
                || unpromotion::is_needless(key, row.get("move"))?
            {
                continue;
            }
            // 指せない手を main・alt にしない (伝播は値の分からない手として飛ばすので、置換の判定から漏れる)。
            if !playable(key, row.get("move"))? {
                continue;
            }
            if let Some(value) = master_table::mean_eval(row.get("evals"))? {
                candidates.push((i, i64::from(value)));
            }
        }
        // 同じ値なら元データで先の行。
        let Some(&(_, best)) =
            candidates.iter().max_by_key(|&&(i, value)| (value, std::cmp::Reverse(i)))
        else {
            continue;
        };
        let mut main_taken = false;
        for (i, value) in candidates {
            let role = if !main_taken && value == best {
                main_taken = true;
                "main"
            } else {
                "alt"
            };
            changes.push((i, role));
        }
    }
    let since = args.since.as_deref().unwrap_or("確認");
    let mut promoted = BySide::default();
    let mut keys = BTreeSet::new();
    for (i, role) in changes {
        let row = &mut rows[i];
        row.set("role", role.into());
        let note = row.get("note");
        row.set(
            "note",
            format!(
                "{note}{}{since}: main・alt の無い局面なので bench から {role}",
                if note.is_empty() { "" } else { "。" }
            ),
        );
        schema.validate_row(row)?;
        promoted[usize::from(row.get("key").split_whitespace().nth(1) == Some("w"))] += 1;
        keys.insert(row.get("key").to_owned());
    }
    Ok((promoted, keys))
}

#[derive(Default, Debug)]
struct Revivals {
    revived: BySide,
    curated_without_main: usize,
}

fn revive_bench(
    rows: &mut [Row],
    positions: &BTreeMap<String, MasterPosition>,
    edge_values: &mut AuditedEdgeValues<'_>,
    fallback: &BTreeMap<String, i64>,
    schema: &Schema,
    args: &AuditArgs,
) -> Result<Revivals> {
    let book = edge_values.book;
    let curated: BTreeSet<String> = rows
        .iter()
        .filter(|r| r.get("tier") == "curated")
        .map(|r| r.get("key").to_owned())
        .collect();
    let references = references(positions, book)?;
    let curated_mains: BTreeSet<_> = rows
        .iter()
        .filter(|r| r.get("tier") == "curated" && r.get("role") == "main")
        .map(|r| r.get("key").to_owned())
        .collect();
    let mut values = vec![None; rows.len()];
    for side in ["b", "w"] {
        let graph = if side == "b" {
            &book.graph
        } else {
            book.white_graph.as_ref().unwrap_or(&book.graph)
        };
        let mut indices = Vec::new();
        let mut edges = Vec::new();
        for (i, row) in rows.iter().enumerate() {
            if row.get("role") == "bench"
                && row.get("key").split_whitespace().nth(1) == Some(side)
                && let Some(target) = bench_target(row, graph)?
            {
                indices.push(i);
                edges.push(target);
            }
        }
        for (i, value) in indices.into_iter().zip(edge_values.evaluate(side, &edges)?) {
            values[i] = Some(value);
        }
    }
    let mut summary = Revivals::default();
    for (row, propagated) in rows.iter_mut().zip(values) {
        if row.get("role") != "bench"
            || !schema.replaceable(row.get("source"))
            || (!args.replace_curated && curated.contains(row.get("key")))
        {
            continue;
        }
        if row.get("tier") == "curated" && !curated_mains.contains(row.get("key")) {
            summary.curated_without_main += 1;
            continue;
        }
        // 開始時に指せた手は復帰対象にしない。降格と復帰を同じ実行で往復させない。
        if positions
            .get(row.get("key"))
            .is_some_and(|p| p.moves.iter().any(|m| m.mv == row.get("move")))
        {
            continue;
        }
        let (best, unknown) = match references.get(row.get("key")) {
            Some(&best) => (best, false),
            None => match fallback.get(row.get("key")) {
                Some(&best) => (best, true),
                None => continue,
            },
        };
        let Some(value) = propagated
            .map(i64::from)
            .or(master_table::mean_eval(row.get("evals"))?.map(i64::from))
        else {
            continue;
        };
        if !(revivable(value, best, args) || unknown && value >= best) {
            continue;
        }
        if unpromotion::is_needless(row.get("key"), row.get("move"))? {
            continue;
        }
        if !playable(row.get("key"), row.get("move"))? {
            continue;
        }
        row.set("role", "alt".into());
        let note = row.get("note");
        let since = args.since.as_deref().unwrap_or("確認");
        row.set(
            "note",
            format!(
                "{note}{}{since}: 値が戻ったので bench から alt (基準との差 {} / 値 {value} / demote-line {} / bad-eval {})",
                if note.is_empty() { "" } else { "。" }, best - value, args.demote_line, args.bad_eval
            ),
        );
        schema.validate_row(row)?;
        summary.revived[usize::from(row.get("key").split_whitespace().nth(1) == Some("w"))] += 1;
    }
    Ok(summary)
}

/// 局面ごとの、控えを戻すときの基準の値 ([`reference_best`])。
fn references<'a>(
    positions: &'a BTreeMap<String, MasterPosition>,
    book: &AuditedBook,
) -> Result<BTreeMap<&'a str, i64>> {
    let mut references = BTreeMap::new();
    for ((key, position), known) in positions.iter().zip(&book.known) {
        let moves = audited_moves(book.graph_for(key), key, position, known)?;
        if let Some(best) = reference_best(&moves, &position.moves[0].mv) {
            references.insert(key.as_str(), best);
        }
    }
    Ok(references)
}

/// main・alt に基準の値 ([`reference_best`]) が無い局面の、値の分かる手 (main・alt・bench・合流手) の最善。
/// 1 つのグラフではこれらの手が局面の値を決めるので、最善の手を alt に戻して main の候補にしないと、
/// 書き出しで局面の値を決めた手を指さず、値の無い main で定跡を出る。
fn unknown_references(
    rows: &[Row],
    joins: &Joins,
    positions: &BTreeMap<String, MasterPosition>,
    edge_values: &mut AuditedEdgeValues<'_>,
    schema: &Schema,
    args: &AuditArgs,
) -> Result<BTreeMap<String, i64>> {
    let book = edge_values.book;
    let references = references(positions, book)?;
    let curated: BTreeSet<&str> = rows
        .iter()
        .filter(|r| r.get("tier") == "curated")
        .map(|r| r.get("key"))
        .collect();
    let mut best: BTreeMap<String, i64> = BTreeMap::new();
    let mut raise = |key: &str, value: i64| {
        best.entry(key.to_owned()).and_modify(|b| *b = (*b).max(value)).or_insert(value);
    };
    for ((key, position), known) in positions.iter().zip(&book.known) {
        if references.contains_key(key.as_str()) {
            continue;
        }
        for m in audited_moves(book.graph_for(key), key, position, known)?.iter().flatten() {
            raise(key, i64::from(m.value) + i64::from(m.tie_lowered));
        }
    }
    let mut keys = Vec::new();
    let mut edges = Vec::new();
    for row in rows.iter().filter(|r| r.get("role") == "bench") {
        let key = row.get("key");
        if references.contains_key(key) || !positions.contains_key(key) {
            continue;
        }
        // 戻せない手で基準を上げると、戻せる手が基準に届かず値の無い main が残る。
        if !schema.replaceable(row.get("source"))
            || (!args.replace_curated && curated.contains(key))
            || row.get("tier") == "curated"
            || unpromotion::is_needless(key, row.get("move"))?
            || !playable(key, row.get("move"))?
        {
            continue;
        }
        match bench_target(row, book.graph_for(key))? {
            Some(target) => {
                keys.push(key.to_owned());
                edges.push(target);
            }
            None => {
                if let Some(eval) = master_table::mean_eval(row.get("evals"))? {
                    raise(key, i64::from(eval));
                }
            }
        }
    }
    for (key, joined) in joins {
        if references.contains_key(key.as_str())
            || !positions.contains_key(key.as_str())
            || (!args.replace_curated && curated.contains(key.as_str()))
        {
            continue;
        }
        for m in &joined.moves {
            if unpromotion::is_needless(key, &m.mv)? {
                continue;
            }
            if let Some(target) = move_target(key, &m.mv, book.graph_for(key))? {
                keys.push(key.clone());
                edges.push(target);
            }
        }
    }
    for (key, value) in keys.iter().zip(edge_values.primary.evaluate(&edges)?) {
        raise(key, i64::from(value));
    }
    Ok(best)
}

/// 指さない手を alt に戻すか。main・alt の最善より良い手は、値が悪くても戻す。伝播はその手も辿るので、
/// 戻さないと局面の値を決める手を書き出しで指せない。
fn revivable(value: i64, best: i64, args: &AuditArgs) -> bool {
    value > best || (value > i64::from(args.bad_eval) && best - value < i64::from(args.demote_line))
}

/// 合流手を全部、元データに行として足し、手番別に alt と bench の手数を返す。役割は値で決め、控えを alt に戻すのと
/// 同じ基準を満たす手を alt、それ以外を bench にする。main・alt の値が分からない局面は [`unknown_references`] を
/// 基準にする。curated の局面 (`--replace-curated` が無いとき)、行き先の値が分からない手は bench にする。
/// 成れる角・飛・歩の不成は足さない。
fn add_joins(
    rows: &mut Vec<Row>,
    joins: &Joins,
    edge_values: &mut AuditedEdgeValues<'_>,
    positions: &BTreeMap<String, MasterPosition>,
    fallback: &BTreeMap<String, i64>,
    schema: &Schema,
    args: &AuditArgs,
) -> Result<JoinRows> {
    let book = edge_values.book;
    let references = references(positions, book)?;
    let curated: BTreeSet<&str> = rows
        .iter()
        .filter(|r| r.get("tier") == "curated")
        .map(|r| r.get("key"))
        .collect();
    let mut candidates = Vec::new();
    let mut edges = Vec::new();
    for (key, joined) in joins {
        let best = references
            .get(key.as_str())
            .map(|&best| (best, false))
            .or_else(|| fallback.get(key.as_str()).map(|&best| (best, true)))
            .filter(|_| args.replace_curated || !curated.contains(key.as_str()));
        for m in &joined.moves {
            if unpromotion::is_needless(key, &m.mv)? {
                continue;
            }
            let target = move_target(key, &m.mv, book.graph_for(key))?;
            candidates.push((key, &joined.ply, &m.mv, best, target.is_some()));
            edges.extend(target);
        }
    }
    let mut values = edge_values.primary.evaluate(&edges)?.into_iter();
    let since = args.since.as_deref().unwrap_or("確認");
    let mut added: BTreeMap<&str, Vec<Row>> = BTreeMap::new();
    let mut counts = JoinRows::default();
    for (key, ply, mv, best, valued) in candidates {
        let value = if valued {
            Some(i64::from(values.next().context("内部エラー: 合流手の値が足りません")?))
        } else {
            None
        };
        let alt = value.zip(best).is_some_and(|(value, (best, unknown))| {
            revivable(value, best, args) || unknown && value >= best
        });
        let side = usize::from(super::model::side(key) == "w");
        let detail = match (value, best.map(|(best, _)| best)) {
            (Some(value), Some(best)) => format!(
                "基準との差 {} / 値 {value} / demote-line {} / bad-eval {}",
                best - value,
                args.demote_line,
                args.bad_eval
            ),
            (Some(value), None) => format!("値 {value} / 比べる main・alt が無い"),
            (None, _) => "値が分からない".to_owned(),
        };
        let role = if alt { "alt" } else { "bench" };
        let row = Row::from_fields(&[
            ("key", key.clone()),
            ("ply", ply.clone()),
            ("move", mv.clone()),
            ("role", role.into()),
            ("source", "read".into()),
            ("tier", "wide".into()),
            ("since", since.into()),
            ("note", format!("{since}: 定跡の局面に合流する手なので {role} ({detail})")),
        ]);
        schema.validate_row(&row)?;
        if alt {
            counts.alt[side] += 1;
        } else {
            counts.bench[side] += 1;
        }
        added.entry(key.as_str()).or_default().push(row);
    }
    if added.is_empty() {
        return Ok(counts);
    }
    // 元データは局面ごとに行がまとまっているので、同じ局面の最後の行の後ろに足す。
    let mut merged = Vec::with_capacity(rows.len() + added.values().map(Vec::len).sum::<usize>());
    let mut pending: Option<(String, Vec<Row>)> = None;
    for row in rows.drain(..) {
        if pending.as_ref().is_some_and(|(key, _)| key != row.get("key"))
            && let Some((_, new)) = pending.take()
        {
            merged.extend(new);
        }
        if pending.is_none()
            && let Some(new) = added.remove(row.get("key"))
        {
            pending = Some((row.get("key").to_owned(), new));
        }
        merged.push(row);
    }
    merged.extend(pending.into_iter().flat_map(|(_, new)| new));
    ensure!(added.is_empty(), "内部エラー: 合流手を足す局面の行がありません");
    *rows = merged;
    Ok(counts)
}

fn bench_target(row: &Row, graph: &Graph) -> Result<Option<(usize, bool)>> {
    move_target(row.get("key"), row.get("move"), graph)
}

/// 手の行き先の局面と、手を指す側が先手か。行き先がグラフに無いか、値の分かる手が無ければ `None`。
fn move_target(key: &str, mv: &str, graph: &Graph) -> Result<Option<(usize, bool)>> {
    let mut pos = position_from_sfen(&format!("{key} 1"))?;
    if apply_usi(&mut pos, mv).is_err() {
        return Ok(None);
    }
    let child = pos.to_sfen();
    // 反転の辺を張らないグラフ (--bridge-replies) では、伝播と同じく反転した局面を使わない。
    let node = graph.find(strip_ply(&child)).or_else(|| {
        if graph.options.skip_flipped_children {
            return None;
        }
        rshogi_book::flipped_key(&child).and_then(|key| graph.find(strip_ply(&key)))
    });
    Ok(node
        .filter(|&node| graph.moves(node).any(|m| m.usable))
        .map(|node| (node, key.split_whitespace().nth(1) == Some("b"))))
}

/// 出力先が入力のどれかと同じファイルなら止める (出力の書き出しで入力を壊さないため)。
pub(super) fn reject_same_file(output: &Path, inputs: &[(&str, &Path)]) -> Result<()> {
    let resolved = resolve_output(output)?;
    for (name, input) in inputs {
        ensure!(resolved != resolve(input), "出力先 {} が {name} と同じです", output.display());
    }
    Ok(())
}

/// 出力先の親ディレクトリを作ってから [`resolve`] する。親が無いと同じファイルを指す別の書き方を見分けられない。
pub(super) fn resolve_output(path: &Path) -> Result<PathBuf> {
    if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
        std::fs::create_dir_all(parent)
            .with_context(|| format!("{} を作れません", parent.display()))?;
    }
    Ok(resolve(path))
}

/// 同じファイルかを比べるためのパス。まだ無いファイルは親ディレクトリを解決して名前を付ける。
pub(super) fn resolve(path: &Path) -> PathBuf {
    if let Ok(path) = path.canonicalize() {
        return path;
    }
    let parent = match path.parent() {
        Some(p) if !p.as_os_str().is_empty() => p,
        _ => Path::new("."),
    };
    match (parent.canonicalize(), path.file_name()) {
        (Ok(parent), Some(name)) => parent.join(name),
        _ => path.to_path_buf(),
    }
}

/// 点検後のグラフと、元データの手との対応。
pub(super) struct AuditedBook {
    pub graph: Graph,
    pub known: Vec<Vec<bool>>,
    white_graph: Option<Graph>,
    /// 元データに無く、着く手の読みの値を最後の手として残した局面 ([`super::switch::from_child`])。
    pub capped: BTreeSet<String>,
}

impl AuditedBook {
    pub(super) fn graph_for(&self, key: &str) -> &Graph {
        if key.split_whitespace().nth(1) == Some("w") {
            self.white_graph.as_ref().unwrap_or(&self.graph)
        } else {
            &self.graph
        }
    }

    /// 先手番・後手番の局面の値を持つグラフ。
    pub(super) fn graphs(&self) -> [&Graph; 2] {
        [
            &self.graph,
            self.white_graph.as_ref().unwrap_or(&self.graph),
        ]
    }
}

struct AuditedEdgeValues<'a> {
    book: &'a AuditedBook,
    primary: EdgeEvaluator<'a>,
    white: Option<EdgeEvaluator<'a>>,
}

impl<'a> AuditedEdgeValues<'a> {
    fn new(book: &'a AuditedBook, draws: DrawValues) -> Self {
        Self {
            book,
            primary: EdgeEvaluator::new(&book.graph, draws),
            white: book.white_graph.as_ref().map(|graph| EdgeEvaluator::new(graph, draws)),
        }
    }

    fn evaluate(&mut self, side: &str, edges: &[(usize, bool)]) -> Result<Vec<i32>> {
        if side == "w"
            && let Some(white) = &mut self.white
        {
            white.evaluate(edges)
        } else {
            self.primary.evaluate(edges)
        }
    }
}

/// 読みの値の無い bench の手が伝播のグラフに入り得るか。入るのは bench を足すか局面を補う伝播だけで、ほかでは
/// `--out-db` のために元データを読み直さない。
fn unread_bench_enters_graph(args: &AuditArgs, fill: Fill) -> bool {
    args.with_bench || fill != Fill::Off
}

/// 読みの値の無い bench の行 (合流手など) のうち、伝播のグラフで値の付いた手の (値, depth の列) を、局面キーと手の順に
/// 並べた外部ソートの結果。元データの並びによらず局面キーの順で書けるよう、判定した手だけをディスクで並べる。
fn unread_bench_values(
    rows: impl Iterator<Item = Result<Row>>,
    book: &AuditedBook,
) -> Result<std::io::BufReader<std::fs::File>> {
    let mut sorted = Sorter::new();
    for row in rows {
        let row = row?;
        if row.get("role") != "bench" || !row.get("evals").is_empty() {
            continue;
        }
        let (key, mv) = (row.get("key"), row.get("move"));
        if let Some((value, depth)) = unread_bench_value(book, key, mv)? {
            sorted.push(vec![key.to_owned(), mv.to_owned()], format!("{value} {depth}"))?;
        }
    }
    sorted.finish()
}

/// 読みの値の無い手の (値, depth の列)。グラフの手は着手を持たないので、行き先の局面への直接の辺で手を特定する。
/// 読みの値の無い手は行き先に値の分かる手があるときだけグラフに入るので、辺が無ければ値が分からない。
fn unread_bench_value(book: &AuditedBook, key: &str, mv: &str) -> Result<Option<(i32, u8)>> {
    // 末尾に余分な文字のある手は、行き先の計算では正しい手と同じに読めて、その手の辺に一致してしまう。
    if rshogi_core::types::Move::from_usi_strict(mv).is_none() {
        return Ok(None);
    }
    let graph = book.graph_for(key);
    let Some(node) = graph.find(key) else {
        return Ok(None);
    };
    let Ok(child) = super::model::child(key, mv) else {
        return Ok(None);
    };
    let Some(to) = graph.find(&child) else {
        return Ok(None);
    };
    let Some(value) = graph
        .moves(node)
        .find(|m| m.edge.is_some_and(|edge| edge.to == to && !edge.via_flip))
    else {
        return Ok(None);
    };
    let propagated = super::switch::from_child(graph, |key| book.capped.contains(key), &value);
    Ok(Some((value.new, 1 + u8::from(propagated))))
}

/// 伝播後の値の表を書く。main・alt の手に加え、[`unread_bench_values`] の手も載せる。
/// 読みの値のある bench は表に載せない (表を使う側は、表に無い手を伝播の対象外と読む)。
fn write_audited_db(
    path: &Path,
    positions: &BTreeMap<String, MasterPosition>,
    book: &AuditedBook,
    mut unread: impl BufRead,
) -> Result<()> {
    write_book_atomic(path, |mut writer| {
        writeln!(writer, "{}", crate::book_backprop::BOOK_HEADER)?;
        // 表を使う側は元データと表を局面キーの順に並べて読むので、2 つの局面の列をキーの順に合わせて書く。
        let mut listed = positions.iter().zip(&book.known).peekable();
        let mut pending = read_record(&mut unread)?;
        // 1 局面分の足す手だけを持つ。
        let mut extra = Vec::new();
        loop {
            let order = match (listed.peek(), &pending) {
                (Some(((a, _), _)), Some(b)) => a.as_str().cmp(&b.key[0]),
                (Some(_), None) => std::cmp::Ordering::Less,
                _ => std::cmp::Ordering::Greater,
            };
            let entry = if order.is_le() { listed.next() } else { None };
            extra.clear();
            if order.is_ge() {
                while let Some(record) = pending.take_if(|r| {
                    extra.first().is_none_or(|first: &Record| first.key[0] == r.key[0])
                }) {
                    extra.push(record);
                    pending = read_record(&mut unread)?;
                }
            }
            let Some(key) = entry
                .map(|((key, _), _)| key.as_str())
                .or(extra.first().map(|r| r.key[0].as_str()))
            else {
                break;
            };
            let graph = book.graph_for(key);
            let Some(node) = graph.find(key) else {
                continue;
            };
            let mut rows = Vec::new();
            if let Some(((_, position), known)) = entry {
                let mut values = graph.moves(node);
                for (i, m) in position.moves.iter().enumerate().filter(|(i, _)| known[*i]) {
                    let value = values.next().context("内部エラー: 手の数が合いません")?;
                    // depth の列に値の出所を書く。1 は手の読みの値 (補った局面に残した読みの値が選ばれた手を含む)、
                    // 2 は行き先の局面から伝播した値。depth 0 は book_backprop が未探索の手と読むので使わない。
                    let propagated =
                        super::switch::from_child(graph, |key| book.capped.contains(key), &value);
                    let source = format!(
                        "{} none {} {} {}",
                        m.mv,
                        m.eval.unwrap_or(0),
                        1 + u8::from(propagated),
                        if i == 0 { 2 } else { 1 }
                    );
                    rows.push((source, value.new));
                }
            }
            for record in &extra {
                let (value, depth) =
                    record.value.split_once(' ').context("内部エラー: 足す手の値がありません")?;
                rows.push((format!("{} none 0 {depth} 1", record.key[1]), value.parse()?));
            }
            if entry.is_none() && rows.is_empty() {
                continue;
            }
            writeln!(writer, "sfen {}", graph.sfen(node))?;
            rows.sort_by(|a, b| {
                let (a, b) = (parse_row(&a.0), parse_row(&b.0));
                b.count
                    .cmp(&a.count)
                    .then_with(|| a.move_usi.unwrap_or("none").cmp(b.move_usi.unwrap_or("none")))
            });
            for (source, value) in rows {
                let fields = parse_row(&source);
                writeln!(
                    writer,
                    "{} {} {value} {} {}",
                    fields.move_usi.unwrap_or("none"),
                    fields.ponder_usi.unwrap_or("none"),
                    fields.depth,
                    fields.count
                )?;
            }
        }
        writer.into_inner().map_err(|e| e.into_error())?;
        Ok(())
    })
}

/// 値の分かる手を求める。読みの値のある合法手と、book 内の子局面に値の分かる手がある手。
fn known_moves(
    positions: &[(&str, &MasterPosition)],
    graph: &Graph,
    retain_cycles: bool,
    deferred_caps: &BTreeMap<String, i32>,
) -> Result<Vec<Vec<bool>>> {
    let cyclic = retain_cycles.then(|| graph.cyclic_positions());
    let skip_flipped = graph.options.skip_flipped_children;
    let node_of: Vec<usize> = positions
        .iter()
        .map(|&(key, _)| {
            graph.find(key).with_context(|| format!("内部エラー: 局面がありません: {key}"))
        })
        .collect::<Result<_>>()?;
    let mut known: Vec<Vec<bool>> = Vec::with_capacity(positions.len());
    let mut node_known = vec![false; graph.len()];
    // (子局面, 親の局面の番号, 手の番号)。子局面の値が分かったら親の手も分かる。
    let mut waiting: Vec<(usize, usize, usize)> = Vec::new();
    for (index, &(key, position)) in positions.iter().enumerate() {
        let node = node_of[index];
        let moves: Vec<_> = graph.moves(node).collect();
        ensure!(moves.len() == position.moves.len(), "内部エラー: 手の数が合いません");
        let row: Vec<bool> = moves
            .iter()
            .zip(&position.moves)
            .map(|(m, b)| {
                m.usable
                    && (b.eval.is_some()
                        || m.edge
                            .is_some_and(|e| cyclic.as_ref().is_some_and(|cyclic| cyclic[e.to])))
            })
            .collect();
        for (i, m) in moves.iter().enumerate() {
            if let (false, true, Some(edge)) = (row[i], m.usable, m.edge) {
                waiting.push((edge.to, index, i));
                // 直接の子局面の値が分からなくても、反転した局面の値が分かれば、値の分かる手だけを
                // 書く 2 回目のグラフでは辺が反転した局面に張られる。
                if !skip_flipped
                    && !edge.via_flip
                    && let Some(flipped) = flipped_node(graph, edge.to)
                {
                    waiting.push((flipped, index, i));
                }
            }
        }
        // 上限を保留した局面にも、全応手の値か、不明な応手に置く上限の値が付く。
        node_known[node] = row.iter().any(|&k| k) || deferred_caps.contains_key(key);
        known.push(row);
    }
    waiting.sort_unstable();
    let mut stack: Vec<usize> = (0..graph.len()).filter(|&v| node_known[v]).collect();
    while let Some(child) = stack.pop() {
        let start = waiting.partition_point(|&(c, _, _)| c < child);
        for &(_, index, i) in waiting[start..].iter().take_while(|&&(c, _, _)| c == child) {
            if known[index][i] {
                continue;
            }
            known[index][i] = true;
            let parent = node_of[index];
            if !node_known[parent] {
                node_known[parent] = true;
                stack.push(parent);
            }
        }
    }
    Ok(known)
}

/// 局面の反転した局面。book に無ければ `None`。
fn flipped_node(graph: &Graph, node: usize) -> Option<usize> {
    let flipped = rshogi_book::flipped_key(graph.sfen(node))?;
    graph.find(strip_ply(&flipped)).filter(|&v| v != node)
}

/// 伝播での、先後反転した局面の扱い。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Flips {
    /// 直接の子局面が無ければ反転した局面へ辺を張り、局面の行が反転した向きの値も保つことを確かめる。
    Shared,
    /// 辺は張るが、定跡を直接の key だけで引く前提で、反転した向きの値の食い違いや保証の破れでは止めない。
    DirectLookup,
    /// 辺を張らない。
    Skip,
}

impl Flips {
    /// `--direct-lookup` の指定から。
    pub(super) fn joined(direct_lookup: bool) -> Self {
        if direct_lookup {
            Self::DirectLookup
        } else {
            Self::Shared
        }
    }

    /// 補う伝播では辺を張らない ([`propagate_with`])。
    fn for_fill(fill: Fill) -> Self {
        if fill == Fill::Bridge {
            Self::Skip
        } else {
            Self::Shared
        }
    }
}

/// 元データに無い相手の手番の局面を補うか。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Fill {
    /// 補わない。
    Off,
    /// 読みの値の無い手の行き先だけを補う (`--fill-replies`)。
    Unread,
    /// 読みの値のある手の行き先も補う (`--bridge-replies`)。
    Bridge,
}

/// [`propagate_with`] の結果。
struct Propagated {
    graph: Graph,
    /// 元データの局面ごと (key 順)・手ごとの値の分かる手。補った局面は含まない。
    known: Vec<Vec<bool>>,
    illegal_moves: usize,
    stats: PropagationStats,
    /// 補った相手の手番の局面の数。
    reply_positions: usize,
    /// 補った局面のうち、読みの値を「定跡に無い応手」の値として残した局面の数。
    bridged_positions: usize,
    /// 元データに無く、着く手の読みの値を最後の手として残した局面。
    capped: BTreeSet<String>,
}

/// 元データの手を指した後の局面のうち、元データに無いもの。
enum Leaf {
    /// 補わない局面 (読みの値のある手の行き先と、行き先を反転した局面)。
    Blocked(PositionKey),
    /// 補う候補と、そこへ着く手の読みの値。
    Candidate(PositionKey, Option<i32>),
}

/// 局面の手の行き先のうち元データに無いものを `visit` に渡す。
fn visit_leaves(
    lookup: &KeyLookup,
    key: &str,
    position: &MasterPosition,
    fill: Fill,
    fixed_leaf: Option<usize>,
    mut visit: impl FnMut(Leaf),
) -> Result<()> {
    let mut pos = position_from_sfen(&format!("{key} 1"))?;
    for (i, m) in position.moves.iter().enumerate() {
        if fixed_leaf == Some(i) {
            continue;
        }
        // 非合法手は book_backprop が数えて除外する。
        let Ok(mv) = apply_usi(&mut pos, &m.mv) else {
            continue;
        };
        let [child, flipped] = PositionKey::pair(&pos);
        let flipped = (flipped != child).then_some(flipped);
        if lookup.find(&child).is_none() && !flipped.is_some_and(|f| lookup.find(&f).is_some()) {
            // book_backprop は直接の子局面が無いと反転した局面に辺を張るので、反転した局面も補わない。
            if let Some(flipped) = flipped {
                visit(Leaf::Blocked(flipped));
            }
            match (m.eval, fill) {
                (Some(_), Fill::Unread) => visit(Leaf::Blocked(child)),
                // 読みの値の無い手の行き先は上限を付けられず甘くなるので、Bridge では補わない。
                (None, Fill::Bridge) => {}
                (eval, _) => visit(Leaf::Candidate(child, eval)),
            }
        }
        pos.undo_move(mv);
    }
    Ok(())
}

/// 手を指した後の、元データに無い局面 (反転した局面も無いもの) を、相手の合法手のうち元データの局面に着く手だけを
/// 持つ局面として補う。元データは自分の手番の局面にしか行を持たないことが多く、補わないと先の読みの値が相手の手番の
/// 局面で途切れる。反転した局面が元データにある局面へは応手を張らない (千日手の値が先後で違うと、反転で合流した循環を
/// 解けない)。
///
/// 補った値は定跡に無い応手を見ない分だけ甘い。`Fill::Unread` では読みの値のある手が着く局面は補わない。
/// `Fill::Bridge` では補い、着く手の読みの値 (相手の全部の応手を見た値) を、元データの局面に着かない合法手 1 つの
/// 値として残す。相手は手を指した側に悪い方を選ぶので、手の値は読みの値と定跡の応手の先の値の悪い方になり、
/// 読みの値より甘くならない。読みの値のある手が複数の局面から着くときは、手を指した側に一番悪い読みの値を残す
/// (同じ局面に読みの値の無い手からも着けば、その手にも効く。読みの値の無い手だけが着く局面は補わない)。残す先の合法手が無い局面 (全部の応手が元データの
/// 局面か、反転した局面か、補う候補の局面に着く) は補わない。
fn reply_positions(
    positions: &BTreeMap<String, MasterPosition>,
    fill: Fill,
    fixed_leaves: &FixedLeaves,
) -> Result<BTreeMap<String, MasterPosition>> {
    // 一度に持つ行き先を塊の局面の分に抑える。
    const CHUNK: usize = 1 << 14;
    let entries: Vec<(&String, &MasterPosition)> = positions.iter().collect();
    let keys: Vec<&str> = entries.iter().map(|(key, _)| key.as_str()).collect();
    let lookup = KeyLookup::new(&keys);
    let in_master = |key: &PositionKey| lookup.find(key).is_some();
    // 元データに反転した局面がある (反転して自分自身になる局面は除く)。
    let flipped_in_master =
        |[direct, flipped]: &[PositionKey; 2]| flipped != direct && in_master(flipped);
    let mut blocked: Vec<PositionKey> = Vec::new();
    // 別の局面から同じ局面に来たら、手数の小さい方を残す (並列の順によらず決める)。
    // (手数の最小, 着く手の読みの値の最小 (手を指した側から))。
    let mut candidates: HashMap<PositionKey, (u32, Option<i32>)> = HashMap::new();
    for chunk in entries.chunks(CHUNK) {
        type Part = (Vec<PositionKey>, Vec<(PositionKey, u32, Option<i32>)>);
        let parts: Vec<Part> = chunk
            .par_iter()
            .map(|&(key, position)| -> Result<Part> {
                let ply = position.ply.parse::<u32>().map_or(1, |n| n.saturating_add(1));
                let mut blocked = Vec::new();
                let mut found = Vec::new();
                visit_leaves(
                    &lookup,
                    key,
                    position,
                    fill,
                    fixed_leaves.get(key).copied(),
                    |leaf| match leaf {
                        Leaf::Blocked(k) => blocked.push(k),
                        Leaf::Candidate(k, eval) => found.push((k, ply, eval)),
                    },
                )?;
                Ok((blocked, found))
            })
            .collect::<Result<_>>()?;
        for (part_blocked, found) in parts {
            blocked.extend(part_blocked);
            for (key, ply, eval) in found {
                let entry = candidates.entry(key).or_insert((ply, eval));
                entry.0 = entry.0.min(ply);
                entry.1 = match (entry.1, eval) {
                    (Some(a), Some(b)) => Some(a.min(b)),
                    (a, b) => a.or(b),
                };
            }
        }
    }
    blocked.sort_unstable();
    blocked.dedup();
    candidates.retain(|key, _| blocked.binary_search(key).is_err());
    // 読みの値を残す手は、補う候補の局面 (とその反転) にも着かせない。着くと book_backprop がその手に辺を張り、
    // 残した値が補った局面の値で置き換わる。
    let in_pending = |[direct, flipped]: &[PositionKey; 2]| {
        candidates.contains_key(direct) || candidates.contains_key(flipped)
    };
    let replies: Vec<Option<(String, MasterPosition)>> = candidates
        .par_iter()
        .map_init(Position::new, |pos, (key, &(ply, cap))| {
            key.set_position(pos)?;
            let mut legal = MoveList::new();
            generate_legal_all(pos, &mut legal);
            let mut moves = Vec::new();
            // 読みの値を残す、元データの局面にも反転した局面にも着かない合法手 (生成順の最初)。
            let mut outside = None;
            for &reply in legal.iter() {
                // 元データに着かない手は、上限を残す手を探している間だけ調べればよい。
                if (cap.is_none() || outside.is_some()) && !lookup.may_contain_after(pos, reply) {
                    continue;
                }
                pos.do_move(reply, pos.gives_check(reply));
                let to = PositionKey::pair(pos);
                if in_master(&to[0]) {
                    if !flipped_in_master(&to) {
                        moves.push(BookMove {
                            mv: reply.to_usi(),
                            eval: None,
                        });
                    }
                } else if cap.is_some()
                    && outside.is_none()
                    && !flipped_in_master(&to)
                    && !in_pending(&to)
                {
                    outside = Some(reply.to_usi());
                }
                pos.undo_move(reply);
            }
            if let Some(eval) = cap {
                let Some(mv) = outside else {
                    return Ok(None);
                };
                if moves.is_empty() {
                    return Ok(None);
                }
                moves.push(BookMove {
                    mv,
                    eval: Some(-eval),
                });
            }
            Ok((!moves.is_empty()).then(|| {
                let position = MasterPosition {
                    ply: ply.to_string(),
                    source: String::new(),
                    moves,
                };
                (strip_ply(&pos.to_sfen()).to_owned(), position)
            }))
        })
        .collect::<Result<_>>()?;
    Ok(replies.into_iter().flatten().collect())
}

enum RecordCap {
    Fixed(BookMove),
    IfUnknownReply(i32),
}

/// main・alt の無い相手の局面に着く手のうち、手を指す側に最も悪い読みの値を残す。
/// 読みの値が無ければキーを返さず、合法手に上限を割り当てられなければ `None` を返す。
fn record_caps(
    positions: &BTreeMap<String, MasterPosition>,
    records: &BTreeMap<String, MasterPosition>,
    joins: Option<&Joins>,
    opponent: &str,
) -> Result<BTreeMap<String, Option<RecordCap>>> {
    let added = |key: &str| {
        key.split_whitespace().nth(1) == Some(opponent)
            && (records.contains_key(key) || joins.is_some_and(|j| j.contains_key(key)))
            && !positions.contains_key(key)
    };
    let mut worst: BTreeMap<String, i32> = BTreeMap::new();
    for (key, position) in positions {
        if key.split_whitespace().nth(1) == Some(opponent) {
            continue;
        }
        let mut pos = position_from_sfen(&format!("{key} 1"))?;
        for m in &position.moves {
            let Some(eval) = m.eval else {
                continue;
            };
            let Ok(mv) = apply_usi(&mut pos, &m.mv) else {
                continue;
            };
            let child = strip_ply(&pos.to_sfen()).to_owned();
            pos.undo_move(mv);
            if added(&child) {
                let entry = worst.entry(child).or_insert(eval);
                *entry = (*entry).min(eval);
            }
        }
    }
    let mut caps = BTreeMap::new();
    for (key, eval) in worst {
        let mut pos = position_from_sfen(&format!("{key} 1"))?;
        let mut legal = MoveList::new();
        generate_legal_all(&pos, &mut legal);
        let recorded = records.get(&key).into_iter().flat_map(|p| &p.moves);
        let joined = joins.and_then(|j| j.get(&key));
        let mut cap = None;
        for &reply in legal.iter() {
            let usi = reply.to_usi();
            if recorded.clone().any(|r| r.mv == usi)
                || joined.is_some_and(|j| j.moves.iter().any(|m| m.mv == usi))
            {
                continue;
            }
            // 合流手の局面では上限を固定の葉にするので、補完の行き先に着く手も使える。
            if joined.is_some() {
                cap = Some(RecordCap::Fixed(BookMove {
                    mv: usi,
                    eval: Some(-eval),
                }));
                break;
            }
            pos.do_move(reply, pos.gives_check(reply));
            let to = strip_ply(&pos.to_sfen()).to_owned();
            // --bridge-replies は、読みの値のある手の行き先で、応手が伝播の局面に着く局面を補う。補われると上限の手に
            // 辺が張られて値が置き換わるので、行き先からどの応手も伝播の局面に着かない手を選ぶ。
            let leaf = !positions.contains_key(&to) && !added(&to) && {
                let mut next = MoveList::new();
                generate_legal_all(&pos, &mut next);
                !next.iter().any(|&m| {
                    pos.do_move(m, pos.gives_check(m));
                    let k = strip_ply(&pos.to_sfen()).to_owned();
                    pos.undo_move(m);
                    positions.contains_key(&k) || added(&k)
                })
            };
            pos.undo_move(reply);
            if leaf {
                cap = Some(RecordCap::Fixed(BookMove {
                    mv: usi,
                    eval: Some(-eval),
                }));
                break;
            }
        }
        caps.insert(key, cap.or_else(|| joined.map(|_| RecordCap::IfUnknownReply(eval))));
    }
    Ok(caps)
}

/// 相手の手として伝播に足す、`roles` の役割 (record・bench) の読みの値のある手。
pub(super) fn opponent_replies(
    rows: &[Row],
    roles: &[&str],
) -> Result<BTreeMap<String, MasterPosition>> {
    let mut records = BTreeMap::<String, MasterPosition>::new();
    for row in rows {
        add_opponent_reply(&mut records, row, roles)?;
    }
    Ok(records)
}

/// 読みの値のある対象役割の行だけを、伝播に必要な列に集約する。
pub(super) fn add_opponent_reply(
    records: &mut BTreeMap<String, MasterPosition>,
    row: &Row,
    roles: &[&str],
) -> Result<()> {
    if !roles.contains(&row.get("role")) {
        return Ok(());
    }
    let Some(eval) = master_table::mean_eval(row.get("evals"))? else {
        return Ok(());
    };
    records
        .entry(row.get("key").to_owned())
        .or_insert_with(|| MasterPosition {
            ply: row.get("ply").to_owned(),
            source: String::new(),
            moves: Vec::new(),
        })
        .moves
        .push(BookMove {
            mv: row.get("move").to_owned(),
            eval: Some(eval),
        });
    Ok(())
}

/// 両方の手番で伝播に足す、bench と record の行の手。読みの値の無い手も、行き先の局面の値で値が付くので
/// 入れる。record も対局では相手が指せるので、指せる手の循環を伝播の保証の検査に入れるために足す。成れる角・飛・歩の不成の record は、成る手より良くならないので足さない。
pub(super) fn bench_and_record_moves(rows: &[Row]) -> Result<BTreeMap<String, MasterPosition>> {
    let mut bench = BTreeMap::<String, MasterPosition>::new();
    for row in rows {
        let role = row.get("role");
        if role != "bench"
            && (role != "record" || unpromotion::is_needless(row.get("key"), row.get("move"))?)
        {
            continue;
        }
        bench
            .entry(row.get("key").to_owned())
            .or_insert_with(|| MasterPosition {
                ply: row.get("ply").to_owned(),
                source: String::new(),
                moves: Vec::new(),
            })
            .moves
            .push(BookMove {
                mv: row.get("move").to_owned(),
                eval: master_table::mean_eval(row.get("evals"))?,
            });
    }
    Ok(bench)
}

type Joins = BTreeMap<String, MasterPosition>;
type FixedLeaves = BTreeMap<String, usize>;

#[derive(Default)]
struct JoinCaps {
    fixed: FixedLeaves,
    deferred: BTreeMap<String, i32>,
}

fn remember_unplayed(unplayed: &mut BTreeMap<String, String>, row: &Row) {
    if !unplayed.contains_key(row.get("key")) {
        unplayed.insert(row.get("key").to_owned(), row.get("ply").to_owned());
    }
}

/// 局面ごとの bench・record の行の手。両方の手番で合流手を使うときは、行のある手を合流手にしない。
type UnplayedMoves = BTreeMap<String, BTreeSet<String>>;

fn remember_row_move(moves: &mut UnplayedMoves, row: &Row) {
    moves
        .entry(row.get("key").to_owned())
        .or_default()
        .insert(row.get("move").to_owned());
}

fn find_opponent_joins(
    positions: &BTreeMap<String, MasterPosition>,
    records: Option<&BTreeMap<String, MasterPosition>>,
    unplayed: &BTreeMap<String, String>,
    unplayed_moves: &UnplayedMoves,
) -> Result<Joins> {
    let index = BookIndex::new(positions)?;
    let sources: Vec<_> = positions
        .iter()
        .map(|(key, position)| (key, &position.ply, Some(position)))
        .chain(
            unplayed
                .iter()
                .filter(|(key, _)| !positions.contains_key(*key))
                .map(|(key, ply)| (key, ply, None)),
        )
        .collect();
    let mut joins = Joins::new();
    for chunk in sources.chunks(1 << 14) {
        let part: Vec<Result<_>> = chunk
            .par_iter()
            .map(|&(key, ply, position)| -> Result<_> {
                let mut pos = position_from_sfen(&format!("{key} 1"))?;
                let records = records.and_then(|r| r.get(key));
                let rows = unplayed_moves.get(key.as_str());
                let mut moves = Vec::new();
                index.visit_joins(&mut pos, |mv| {
                    let mv = mv.to_usi();
                    if !position.is_some_and(|p| p.moves.iter().any(|m| m.mv == mv))
                        && !records.is_some_and(|p| p.moves.iter().any(|m| m.mv == mv))
                        && !rows.is_some_and(|rows| rows.contains(&mv))
                    {
                        moves.push(BookMove { mv, eval: None });
                    }
                });
                Ok((key, ply, moves))
            })
            .collect();
        for entry in part {
            let (key, ply, moves) = entry?;
            if !moves.is_empty() {
                joins.insert(
                    key.clone(),
                    MasterPosition {
                        ply: ply.clone(),
                        source: String::new(),
                        moves,
                    },
                );
            }
        }
    }
    Ok(joins)
}

#[derive(Clone, Copy, Default)]
struct Opponent<'a> {
    records: Option<&'a BTreeMap<String, MasterPosition>>,
    joins: Option<&'a Joins>,
    /// `records`・`joins` の手を両方の手番で使い、1 つのグラフで解く。
    both_sides: bool,
}

#[derive(Debug, Default, PartialEq)]
struct JoinUsage {
    moves: BySide,
    positions: usize,
    best: usize,
}

#[derive(Default)]
struct OpponentUsage {
    record_positions: usize,
    record_moves: usize,
    joins: JoinUsage,
    cycle_mains: BTreeMap<String, bool>,
}

/// `opponent` の手番の局面だけで `replies` の手を足して解く。`None` なら両方の手番で足し、1 つのグラフで解く。
fn propagate_opponent(
    positions: &BTreeMap<String, MasterPosition>,
    replies: Opponent<'_>,
    draws: DrawValues,
    fill: Fill,
    opponent: Option<&str>,
    mut visit: impl FnMut(&str, &MasterPosition, &[bool]),
) -> Result<(Propagated, OpponentUsage)> {
    let empty = BTreeMap::new();
    let records = replies.records.unwrap_or(&empty);
    let mut expanded = positions.clone();
    let applies = |key: &str| opponent.is_none_or(|o| super::model::side(key) == o);
    // 上限は、相手の手番で元データに無い応手を相手が選べることを表す。両方の手番を 1 つのグラフで解くときは、
    // 手番の側が指す手と相手が指す手を区別しないので置かない。
    let caps = match opponent {
        Some(opponent)
            if records
                .keys()
                .chain(replies.joins.into_iter().flat_map(|j| j.keys()))
                .any(|key| super::model::side(key) == opponent && !positions.contains_key(key)) =>
        {
            record_caps(positions, records, replies.joins, opponent)?
        }
        _ => BTreeMap::new(),
    };
    let joins = |key: &str| replies.joins.filter(|_| applies(key)).and_then(|j| j.get(key));
    let mut capped = BTreeSet::new();
    for (key, record) in records {
        if !applies(key) {
            continue;
        }
        let joined = joins(key).is_some();
        if !joined && matches!(caps.get(key), Some(None)) {
            // 上限を置けない record だけの局面には、着く手の読みの値をそのまま使う。
            continue;
        }
        let position = expanded.entry(key.clone()).or_insert_with(|| MasterPosition {
            ply: record.ply.clone(),
            source: String::new(),
            moves: Vec::new(),
        });
        position.moves.extend(record.moves.iter().cloned());
        if !joined && let Some(Some(RecordCap::Fixed(cap))) = caps.get(key) {
            position.moves.push(cap.clone());
            capped.insert(key.clone());
        }
    }
    let mut join_caps = JoinCaps::default();
    for (key, joined) in replies.joins.into_iter().flatten() {
        if !applies(key) {
            continue;
        }
        let position = expanded.entry(key.clone()).or_insert_with(|| MasterPosition {
            ply: joined.ply.clone(),
            source: String::new(),
            moves: Vec::new(),
        });
        position.moves.extend(joined.moves.iter().cloned());
        match caps.get(key) {
            Some(Some(RecordCap::Fixed(cap))) => {
                join_caps.fixed.insert(key.clone(), position.moves.len());
                position.moves.push(cap.clone());
            }
            Some(Some(RecordCap::IfUnknownReply(eval))) => {
                join_caps.deferred.insert(key.clone(), *eval);
            }
            _ => {}
        }
    }
    // 反転先の相手専用の手を自分の手として使わないよう、直接の辺だけを張る。
    let mut result = propagate_with_side(
        &expanded,
        draws,
        fill,
        Flips::Skip,
        None,
        opponent.and(replies.joins).map(|_| opponent == Some("w")),
        &mut join_caps,
    )?;
    result.capped.extend(capped);
    result.capped.extend(join_caps.fixed.keys().cloned());
    let mut usage = OpponentUsage::default();
    let mut illegal_records = 0;
    let mut known = Vec::with_capacity(positions.len());
    let mut joined_components = BTreeSet::new();
    let component = |node| result.graph.cycle_component(node);
    for ((key, position), mask) in expanded.iter().zip(&result.known) {
        visit(key, position, mask);
        let playable = positions.get(key).map_or(0, |p| p.moves.len());
        let added = records.get(key).filter(|_| applies(key)).map_or(0, |r| r.moves.len());
        let record_mask = || mask.iter().skip(playable).take(added);
        // 両方の手番で足す bench には読みの値の無い手もあり、値が分からない手と非合法手を区別できないので、
        // 要約の非合法手は bench を含めたグラフ全体の数のままにする。
        if opponent.is_some() {
            illegal_records += record_mask().filter(|&&k| !k).count();
        }
        let used = record_mask().filter(|&&k| k).count();
        usage.record_moves += used;
        usage.record_positions += usize::from(used > 0);
        if let Some(joins) = joins(key) {
            let first = playable + added;
            let range = first..first + joins.moves.len();
            let cap_index = join_caps.fixed.get(key).copied();
            let is_join = |i| range.contains(&i) && cap_index != Some(i);
            let used = range.clone().filter(|&i| mask[i] && is_join(i)).count();
            usage.joins.moves[usize::from(super::model::side(key) == "w")] += used;
            if used > 0 {
                usage.joins.positions += 1;
                let node =
                    result.graph.find(key).context("内部エラー: 合流手の局面がありません")?;
                let indices = mask
                    .iter()
                    .enumerate()
                    .filter_map(|(i, &k)| (k && cap_index != Some(i)).then_some(i))
                    .chain(cap_index.filter(|&i| mask[i]));
                let mut listed_best = None;
                let mut join_best = None;
                for (i, m) in indices.zip(result.graph.moves(node)) {
                    if !is_join(i) {
                        listed_best = listed_best.max(Some(m.new));
                        continue;
                    }
                    join_best = join_best.max(Some(m.new));
                    if let Some(c) = component(node)
                        && m.edge.is_some_and(|edge| component(edge.to) == Some(c))
                    {
                        joined_components.insert(c);
                    }
                }
                usage.joins.best += usize::from(join_best >= listed_best);
            }
        }
        if positions.contains_key(key) {
            known.push(mask[..playable].to_vec());
        }
    }
    if !joined_components.is_empty() {
        let in_join_cycle = |node| component(node).is_some_and(|c| joined_components.contains(&c));
        // 自分の側ごとに、自分の手番の main を選んだときの連続王手の循環を調べる。
        let own_sides: &[&str] = match opponent {
            Some("w") => &["b"],
            Some(_) => &["w"],
            // 1 つのグラフでは循環の中の手も伝播の保証の検査で選ぶので、置換候補を足さない。
            None => &[],
        };
        for &own in own_sides {
            let mut mains = BTreeMap::new();
            for ((key, _), mask) in positions.iter().zip(&known) {
                if super::model::side(key) != own || !mask[0] {
                    continue;
                }
                let node = result.graph.find(key).context("内部エラー: main の局面がありません")?;
                if in_join_cycle(node)
                    && let Some(edge) = result.graph.moves(node).next().and_then(|m| m.edge)
                    && component(edge.to) == component(node)
                {
                    mains.insert(node, (key, edge.to));
                }
            }
            let checking =
                result.graph.checking_components(own == "b", in_join_cycle, |node, to| {
                    mains.get(&node).is_some_and(|&(_, child)| child == to)
                });
            for (node, (key, child)) in mains {
                let perpetual = result.graph.checked(child) && checking[child] == checking[node];
                usage.cycle_mains.insert(key.clone(), perpetual);
            }
        }
    }
    result.known = known;
    result.illegal_moves -= illegal_records;
    Ok((result, usage))
}

fn propagate_for_sides(
    positions: &BTreeMap<String, MasterPosition>,
    opponent_replies: Opponent<'_>,
    draws: DrawValues,
    fill: Fill,
    flips: Flips,
) -> Result<(Propagated, Option<Graph>, OpponentUsage)> {
    if !opponent_replies.both_sides
        && opponent_replies.records.is_none()
        && opponent_replies.joins.is_none()
    {
        return Ok((
            propagate_with(positions, draws, fill, flips, None)?,
            None,
            OpponentUsage::default(),
        ));
    };
    if opponent_replies.both_sides {
        let (result, usage) =
            propagate_opponent(positions, opponent_replies, draws, fill, None, |_, _, _| {})?;
        return Ok((result, None, usage));
    }
    let (mut black, black_usage) =
        propagate_opponent(positions, opponent_replies, draws, fill, Some("w"), |_, _, _| {})?;
    let (white, white_usage) =
        propagate_opponent(positions, opponent_replies, draws, fill, Some("b"), |_, _, _| {})?;
    for ((key, _), (b, w)) in positions.iter().zip(black.known.iter_mut().zip(white.known)) {
        if key.split_whitespace().nth(1) == Some("w") {
            *b = w;
        }
    }
    black.stats.nontrivial_sccs += white.stats.nontrivial_sccs;
    black.stats.max_scc_size = black.stats.max_scc_size.max(white.stats.max_scc_size);
    // 同じ補完局面が両方の伝播に現れても、要約では一局面と数える。
    let mut replies = BTreeSet::new();
    let mut bridged = BTreeSet::new();
    for (graph, opponent) in [(&black.graph, "w"), (&white.graph, "b")] {
        for node in 0..graph.len() {
            let key = graph.key(node);
            if !positions.contains_key(key)
                && !opponent_replies
                    .records
                    .is_some_and(|r| r.contains_key(key) && super::model::side(key) == opponent)
                && !opponent_replies
                    .joins
                    .is_some_and(|j| j.contains_key(key) && super::model::side(key) == opponent)
            {
                replies.insert(key.to_owned());
                if graph.moves(node).any(|m| m.edge.is_none()) {
                    bridged.insert(key.to_owned());
                }
            }
        }
    }
    black.reply_positions = replies.len();
    black.bridged_positions = bridged.len();
    if opponent_replies.joins.is_some() {
        // 値の由来判定で辿る子局面は、直接の辺の先にある相手の手番の局面。
        black.capped.retain(|key| super::model::side(key) == "w");
        black
            .capped
            .extend(white.capped.into_iter().filter(|key| super::model::side(key) == "b"));
    } else {
        black.capped.extend(white.capped);
    }
    Ok((
        black,
        Some(white.graph),
        OpponentUsage {
            record_positions: black_usage.record_positions + white_usage.record_positions,
            record_moves: black_usage.record_moves + white_usage.record_moves,
            joins: JoinUsage {
                moves: [white_usage.joins.moves[0], black_usage.joins.moves[1]],
                positions: black_usage.joins.positions + white_usage.joins.positions,
                best: black_usage.joins.best + white_usage.joins.best,
            },
            cycle_mains: black_usage
                .cycle_mains
                .into_iter()
                .chain(white_usage.cycle_mains)
                .collect(),
        },
    ))
}

/// 局面の値の分かる手だけを伝播する。(伝播後のグラフ, 局面ごと・手ごとの値の分かる手, 非合法手の数, 伝播の集計)。
fn propagate_entries(
    all: &[(&str, &MasterPosition)],
    draws: DrawValues,
    flips: Flips,
    cache: Option<&MoveCache>,
    own_black: Option<bool>,
    join_caps: &mut JoinCaps,
) -> Result<(Graph, Vec<Vec<bool>>, usize, PropagationStats)> {
    let options = BackpropOptions {
        skip_flipped_children: flips == Flips::Skip,
        direct_lookup_only: flips == Flips::DirectLookup,
        ..BackpropOptions::default()
    };
    let mut graph = graph_from_entries(
        all.iter().map(|&(key, p)| {
            (key, p.ply.as_str(), p.moves.iter().map(|m| (m.mv.as_str(), m.eval)))
        }),
        options,
        cache,
    )?;
    let illegal_moves = graph.illegal_moves;
    for (key, &index) in &join_caps.fixed {
        graph.fix_leaf(key, index, None)?;
    }
    let mut known = known_moves(all, &graph, own_black.is_some(), &join_caps.deferred)?;
    let mut moved_caps = Vec::new();
    for (key, &eval) in &join_caps.deferred {
        let node = graph.find(key).context("内部エラー: 上限の局面がありません")?;
        // 全合法手を列挙できても、行き先の値が分からない応手は伝播から落ちる。
        let unknown = graph.moves(node).zip(&known[node]).position(|(m, &k)| m.usable && !k);
        if let Some(index) = unknown {
            let cap = eval.checked_neg().context("上限の値が i32 の範囲を超えています")?;
            graph.fix_leaf(key, index, Some(cap))?;
            join_caps.fixed.insert(key.clone(), index);
            known[node][index] = true;
            known[node][index..].rotate_left(1);
            moved_caps.push((node, index));
        }
    }
    retain_known(&mut graph, &known)?;
    for (node, index) in moved_caps {
        known[node][index..].rotate_right(1);
    }
    let stats = match own_black {
        Some(black) => propagate_for_side(&mut graph, draws, black)?,
        None => propagate_values(&mut graph, draws, MergeMode::Replace)?,
    };
    Ok((graph, known, illegal_moves, stats))
}

/// 元データの値の分かる手だけを伝播する。`Flips::Skip` なら反転した局面へ辺を張らない。
/// `Fill::Bridge` は補った辺が反転で合流する局面を千日手の値の違う循環に入れると止まるので、反転の辺を張らずに解く。
fn propagate_with(
    positions: &BTreeMap<String, MasterPosition>,
    draws: DrawValues,
    fill: Fill,
    flips: Flips,
    cache: Option<&MoveCache>,
) -> Result<Propagated> {
    propagate_with_side(positions, draws, fill, flips, cache, None, &mut JoinCaps::default())
}

fn propagate_with_side(
    positions: &BTreeMap<String, MasterPosition>,
    draws: DrawValues,
    fill: Fill,
    flips: Flips,
    cache: Option<&MoveCache>,
    own_black: Option<bool>,
    join_caps: &mut JoinCaps,
) -> Result<Propagated> {
    let keys: Vec<&String> = positions.keys().collect();
    // 並べて調べ、エラーは key の順で最初のものを返す (並べた順で選ぶと実行ごとに変わり得る)。
    let checks: Vec<Result<()>> = keys
        .par_iter()
        .map(|key| -> Result<()> {
            if cache.is_some_and(|cache| cache.is_canonical(key)) {
                return Ok(());
            }
            let position = static_position_from_sfen(&format!("{key} 1"))
                .with_context(|| format!("key を局面として読めません: {key}"))?;
            // 正規の表記でない key の局面には book_backprop が子局面の辺を張らず、値が黙って途切れる。
            ensure!(
                strip_ply(&position.to_sfen()) == key.as_str(),
                "key が正規の SFEN (持ち駒の並びなど) ではありません: {key}"
            );
            Ok(())
        })
        .collect();
    checks.into_iter().collect::<Result<()>>()?;
    let replies = if fill == Fill::Off {
        BTreeMap::new()
    } else {
        reply_positions(positions, fill, &join_caps.fixed)?
    };
    // 読みの値を残した局面は、元データの局面に着かない手 (値のある行) を持つ。
    let capped: BTreeSet<String> = replies
        .iter()
        .filter(|(_, p)| p.moves.iter().any(|m| m.eval.is_some()))
        .map(|(key, _)| key.clone())
        .collect();
    let bridged_count = capped.len();
    let mut all: Vec<(&str, &MasterPosition)> =
        positions.iter().chain(&replies).map(|(key, p)| (key.as_str(), p)).collect();
    // 補った局面は元データと key が重ならないので、key 順に並べれば元データの局面の順は保たれる。
    all.sort_unstable_by(|a, b| a.0.cmp(b.0));
    let (graph, known_all, illegal_moves, stats) =
        propagate_entries(&all, draws, flips, cache, own_black, join_caps)?;
    let known = all
        .iter()
        .zip(known_all)
        .filter(|((key, _), _)| positions.contains_key(*key))
        .map(|(_, known)| known)
        .collect();
    let reply_count = replies.len();
    Ok(Propagated {
        graph,
        known,
        illegal_moves,
        stats,
        reply_positions: reply_count,
        bridged_positions: bridged_count,
        capped,
    })
}

/// 元データの局面の伝播後の値 (手番の側から)。値の分からない手は入れない。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct MasterValue {
    /// main の値。
    pub main: Option<i32>,
    /// 値の分かる手のうち最大の値。
    pub best: Option<i32>,
}

/// 元データを `audit` と同じ規則で伝播し、局面ごとの main と 1 位の値を返す。
pub(super) fn master_values(
    book: &(BTreeMap<String, MasterPosition>, usize),
    draws: DrawValues,
) -> Result<BTreeMap<String, MasterValue>> {
    master_values_with_flips(book, draws, Flips::Shared)
}

/// [`master_values`] の反転した局面の扱いを指定する。
pub(super) fn master_values_with_flips(
    (positions, _): &(BTreeMap<String, MasterPosition>, usize),
    draws: DrawValues,
    flips: Flips,
) -> Result<BTreeMap<String, MasterValue>> {
    let Propagated { graph, known, .. } = propagate_with(positions, draws, Fill::Off, flips, None)?;
    let mut values = BTreeMap::new();
    for ((key, _), known) in positions.iter().zip(&known) {
        let Some(node) = graph.find(key) else {
            values.insert(
                key.clone(),
                MasterValue {
                    main: None,
                    best: None,
                },
            );
            continue;
        };
        // グラフには値の分かる手だけが元データの順 (main が先頭) で入っている。
        let moves: Vec<i32> = graph.moves(node).map(|m| m.new).collect();
        values.insert(
            key.clone(),
            MasterValue {
                main: known[0].then(|| moves[0]),
                best: moves.iter().copied().max(),
            },
        );
    }
    Ok(values)
}

/// 伝播後のグラフから、局面の手ごとの伝播後の値を元データの手の順 (main が先頭) で取り出す。値の分からない
/// 手は `None`。
pub(super) fn audited_moves(
    graph: &Graph,
    key: &str,
    position: &MasterPosition,
    known: &[bool],
) -> Result<Vec<Option<AuditedMove>>> {
    let Some(node) = graph.find(key) else {
        return Ok(vec![None; position.moves.len()]);
    };
    let mut values = graph.moves(node);
    position
        .moves
        .iter()
        .zip(known)
        .map(|(m, &k)| -> Result<_> {
            if !k {
                return Ok(None);
            }
            let value = values.next().context("内部エラー: 手の数が合いません")?;
            let origin = if value.edge.is_some() {
                Origin::Propagated
            } else {
                ensure!(m.eval.is_some(), "内部エラー: 値の無い手です: {key} {}", m.mv);
                Origin::Eval
            };
            Ok(Some(AuditedMove {
                mv: m.mv.clone(),
                value: value.new,
                origin,
                eval: m.eval,
                tie_lowered: value.tie_lowered,
            }))
        })
        .collect()
}

/// 元データを `audit` と同じ規則で伝播し、手ごとの伝播後の値 (手番の側から) を返す。`[i][j]` は元データの
/// i 番目 (key 順) の局面の j 番目の手 (main が先頭) で、値の分からない手は `None`。
pub(super) fn evaluate(
    positions: &BTreeMap<String, MasterPosition>,
    draws: DrawValues,
) -> Result<Vec<Vec<Option<i32>>>> {
    Ok(evaluate_with(positions, draws, Flips::Shared, None)?.0)
}

/// [`evaluate`] と同じ値と、伝播の集計を返す。`cache` にある局面と手は、局面を作り直さずにグラフにする。
pub(super) fn evaluate_with(
    positions: &BTreeMap<String, MasterPosition>,
    draws: DrawValues,
    flips: Flips,
    cache: Option<&MoveCache>,
) -> Result<(Vec<Vec<Option<i32>>>, PropagationStats)> {
    let Propagated {
        graph,
        known,
        stats,
        ..
    } = propagate_with(positions, draws, Fill::Off, flips, cache)?;
    Ok((evaluated_values(positions, &graph, &known)?, stats))
}

fn evaluated_values(
    positions: &BTreeMap<String, MasterPosition>,
    graph: &Graph,
    known: &[Vec<bool>],
) -> Result<Vec<Vec<Option<i32>>>> {
    let values = positions
        .iter()
        .zip(known)
        .map(|((key, position), known)| {
            let Some(node) = graph.find(key) else {
                return Ok(vec![None; position.moves.len()]);
            };
            // グラフには値の分かる手だけが元データの順で入っている。
            let mut values = graph.moves(node);
            known
                .iter()
                .map(|&k| {
                    if !k {
                        return Ok(None);
                    }
                    let value = values.next().context("内部エラー: 手の数が合いません")?;
                    Ok(Some(value.new))
                })
                .collect()
        })
        .collect::<Result<_>>()?;
    Ok(values)
}

pub(super) struct ReplyEvaluation {
    pub values: Vec<Vec<Option<i32>>>,
    pub replies: BTreeMap<String, BTreeSet<String>>,
}

/// 相手の record・bench と補完を含め、自分の側を固定して点検と同じ値を求める。
pub(super) fn evaluate_for_side(
    positions: &BTreeMap<String, MasterPosition>,
    records: &BTreeMap<String, MasterPosition>,
    draws: DrawValues,
    fill: Fill,
    own: &str,
) -> Result<ReplyEvaluation> {
    let opponent = if own == "b" { "w" } else { "b" };
    let mut replies = BTreeMap::new();
    let (propagated, _) = propagate_opponent(
        positions,
        Opponent {
            records: Some(records),
            joins: None,
            both_sides: false,
        },
        draws,
        fill,
        Some(opponent),
        |key, position, known| {
            if super::model::side(key) == opponent {
                replies.insert(
                    key.to_owned(),
                    position
                        .moves
                        .iter()
                        .zip(known)
                        .filter(|(_, k)| **k)
                        .map(|(m, _)| m.mv.clone())
                        .collect(),
                );
            }
        },
    )?;
    Ok(ReplyEvaluation {
        values: evaluated_values(positions, &propagated.graph, &propagated.known)?,
        replies,
    })
}

/// `--direct-lookup` で解いたときの集計を標準エラーに出し、`table` があれば確かめなかった局面の一覧 (TSV) を
/// 書く。`--direct-lookup` を付けない伝播では何もしない。
pub(super) fn report_direct_lookup(stats: &PropagationStats, table: Option<&Path>) -> Result<()> {
    let Some(report) = &stats.direct_lookup else {
        return Ok(());
    };
    eprintln!(
        "反転した局面へ着く手 {} (その手を持つ局面 {} / 値の一番高い手がどれも反転した局面へ着く局面 {}) / 確かめずに保存されている向きの値を使った局面: 値の一番高い手が反転した向きの値を保たない {} / 反転した向きの保証が破れる {}",
        report.flip_moves,
        report.flip_positions,
        report.flip_best_positions,
        report.disagreements.len(),
        report.broken_guarantees.len()
    );
    if let Some(path) = table {
        let mut text = String::from("kind\tkey\tstored\tflipped\n");
        for d in &report.disagreements {
            writeln!(text, "value\t{}\t{}\t{}", d.key, d.stored, d.flipped)?;
        }
        for key in &report.broken_guarantees {
            writeln!(text, "guarantee\t{key}\t\t")?;
        }
        write_atomic(path, &text)?;
    }
    Ok(())
}

fn main_continues_after(
    positions: &BTreeMap<String, MasterPosition>,
    key: &str,
    mv: &str,
    limit: usize,
) -> Result<bool> {
    let mut pos = position_from_sfen(&format!("{key} 1"))?;
    if apply_usi(&mut pos, mv).is_err() {
        return Ok(false);
    }
    let mut visited = BTreeSet::from([key.to_owned()]);
    for _ in 0..limit {
        let mut sfen = pos.to_sfen();
        if !positions.contains_key(strip_ply(&sfen)) {
            let Some(flipped) = rshogi_book::flipped_key(&sfen)
                .filter(|flipped| positions.contains_key(strip_ply(flipped)))
            else {
                return Ok(false);
            };
            pos = position_from_sfen(&flipped)?;
            sfen = flipped;
        }
        let key = strip_ply(&sfen);
        if !visited.insert(key.to_owned()) {
            return Ok(false);
        }
        let Some(main) = positions.get(key).and_then(|p| p.moves.first()) else {
            return Ok(false);
        };
        if apply_usi(&mut pos, &main.mv).is_err() {
            return Ok(false);
        }
    }
    Ok(true)
}

/// `--bridge-table` の 1 行。値は手番の側から。
#[derive(Debug, Clone, PartialEq)]
struct BridgeFinding {
    key: String,
    ply: String,
    main: String,
    /// 補わないときの main の値。
    plain: i32,
    /// 補ったときの main の値。
    bridged: i32,
    /// 補ったときの 1 位の手と値。
    best: String,
    best_value: i32,
    weight: Option<f64>,
}

/// 補ったとき (`book`) の main の値が、補わないときより `line` 以上悪くなった局面。
fn bridge_findings(
    positions: &BTreeMap<String, MasterPosition>,
    draws: DrawValues,
    book: &AuditedBook,
    line: i32,
    opponent: Opponent<'_>,
) -> Result<Vec<BridgeFinding>> {
    // 補った伝播と同じく反転の辺を張らずに比べ、補ったことによる差だけを出す。
    let (plain, white_graph, _) =
        propagate_for_sides(positions, opponent, draws, Fill::Off, Flips::Skip)?;
    let plain = AuditedBook {
        graph: plain.graph,
        known: plain.known,
        white_graph,
        capped: plain.capped,
    };
    let mut out = Vec::new();
    for (((key, position), known), plain_known) in
        positions.iter().zip(&book.known).zip(&plain.known)
    {
        let Some(old) = audited_moves(plain.graph_for(key), key, position, plain_known)?
            .first()
            .cloned()
            .flatten()
            .map(|m| m.value)
        else {
            continue;
        };
        let moves = audited_moves(book.graph_for(key), key, position, known)?;
        let Some(main) = moves.first().cloned().flatten() else {
            continue;
        };
        if old - main.value < line {
            continue;
        }
        let best = moves
            .iter()
            .flatten()
            .max_by_key(|m| m.value)
            .context("内部エラー: 値の分かる手がありません")?;
        out.push(BridgeFinding {
            key: key.clone(),
            ply: position.ply.clone(),
            main: main.mv.clone(),
            plain: old,
            bridged: main.value,
            best: best.mv.clone(),
            best_value: best.value,
            weight: None,
        });
    }
    Ok(out)
}

fn weight_bridge_findings(rows: &mut Vec<BridgeFinding>, weights: Option<&SideWeights>, min: f64) {
    for row in rows.iter_mut() {
        let side = usize::from(super::model::side(&row.key) == "w");
        row.weight = weights.map(|w| w[side].get(&row.key).copied().unwrap_or(0.0));
    }
    rows.retain(|r| r.weight.is_none_or(|w| w >= min));
    rows.sort_by(|a, b| {
        b.weight
            .unwrap_or(0.0)
            .total_cmp(&a.weight.unwrap_or(0.0))
            .then_with(|| (b.plain - b.bridged).cmp(&(a.plain - a.bridged)))
            .then_with(|| a.key.cmp(&b.key))
    });
}

fn bridge_queue_line(row: &BridgeFinding, rank: usize, args: &AuditArgs) -> Result<Line> {
    let ply: u32 = row.ply.trim().parse().ok().filter(|&p| p > 0).with_context(|| {
        format!("キューの行には 1 以上の手数が要ります: {} {:?}", row.key, row.ply)
    })?;
    let side = super::model::side(&row.key);
    let digest = format!("{:x}", Sha256::digest(format!("{} {}", row.key, row.main)));
    let line = Line {
        group: None,
        id: format!("{}_bridge_{side}", &digest[..16]),
        root: format!("sfen {} {ply}", row.key),
        roots: Vec::new(),
        own: side.to_owned(),
        depth: args.bridge_depth,
        priority: args.bridge_priority + rank.min(99) as u32,
        hold: false,
        game: vec![vec![row.main.clone()]],
        opts: args.bridge_opts(),
        memo: Some(format!(
            "bridge main={} plain={} bridged={} best={} best_value={}",
            row.main, row.plain, row.bridged, row.best, row.best_value
        )),
    };
    line.check().with_context(|| format!("キューの行の検査: {}", row.key))?;
    Ok(line)
}

fn bridge_queue(rows: &[BridgeFinding], args: &AuditArgs) -> Result<(Vec<Line>, usize)> {
    let mut latest = BTreeMap::new();
    for path in &args.bridge_exclude_queue {
        read_checked_lines(path, |line, _, _| {
            latest.insert(line.id.clone(), line);
            Ok(())
        })?;
    }
    let mut covered = BTreeSet::new();
    for line in latest.into_values() {
        if line.hold || line.depth < args.bridge_exclude_min_depth {
            continue;
        }
        for root in std::iter::once(&line.root).chain(&line.roots) {
            let key = parse_root(root)?.key;
            if line.own.contains(super::model::side(&key)) {
                covered.insert(key);
            }
        }
    }
    let excluded = rows.iter().filter(|r| covered.contains(&r.key)).count();
    let lines = rows
        .iter()
        .filter(|r| !covered.contains(&r.key))
        .take(args.bridge_max.unwrap_or(usize::MAX))
        .enumerate()
        .map(|(rank, row)| bridge_queue_line(row, rank, args))
        .collect::<Result<Vec<_>>>()?;
    Ok((lines, excluded))
}

/// `--bridge-table` の TSV。値は手番の側からと、先手から見た値の両方。
fn format_bridge_table(rows: &[BridgeFinding]) -> String {
    let mut text = String::from(
        "key\tply\tside\tmain\tplain\tbridged\tdrop\tbest\tbest_value\tplain_black\tbridged_black\tweight\n",
    );
    for r in rows {
        let white = r.key.split(' ').nth(1) == Some("w");
        let black = |v: i32| if white { -v } else { v };
        let _ = writeln!(
            text,
            "{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}",
            r.key,
            r.ply,
            if white { "w" } else { "b" },
            r.main,
            r.plain,
            r.bridged,
            r.plain - r.bridged,
            r.best,
            r.best_value,
            black(r.plain),
            black(r.bridged),
            r.weight.map_or_else(String::new, |w| format!("{w:.6}"))
        );
    }
    text
}

/// 元データを伝播して main を点検する。点検の表 (差の大きい順)・要約・伝播後のグラフを返す。
pub(super) fn audit(
    book: &(BTreeMap<String, MasterPosition>, usize),
    draws: DrawValues,
    line: i32,
    fill: Fill,
    deep_plies: Option<usize>,
) -> Result<(Vec<Finding>, AuditSummary, AuditedBook)> {
    audit_with_deep(book, draws, line, fill, deep_plies, None)
}

/// [`audit`] に加えて、相手の手番の局面で `replies` ([`opponent_replies`]) の手も伝播に使う。
pub(super) fn audit_with_replies(
    book: &(BTreeMap<String, MasterPosition>, usize),
    draws: DrawValues,
    line: i32,
    fill: Fill,
    replies: Option<&BTreeMap<String, MasterPosition>>,
) -> Result<(Vec<Finding>, AuditSummary, AuditedBook)> {
    audit_with_records(book, draws, line, fill, None, None, replies)
}

/// bench を両方の手番で使い、1 つのグラフで解いて点検する (`--with-bench`)。
pub(super) fn audit_with_bench(
    book: &(BTreeMap<String, MasterPosition>, usize),
    draws: DrawValues,
    line: i32,
    fill: Fill,
    bench: &BTreeMap<String, MasterPosition>,
) -> Result<(Vec<Finding>, AuditSummary, AuditedBook)> {
    let select = Select {
        line,
        rule: SwitchRule::Line,
        deep_plies: None,
        deep_freq: None,
    };
    let opponent = Opponent {
        records: Some(bench),
        joins: None,
        both_sides: true,
    };
    audit_select(book, draws, select, fill, opponent)
}

fn audit_with_deep(
    book: &(BTreeMap<String, MasterPosition>, usize),
    draws: DrawValues,
    line: i32,
    fill: Fill,
    deep_plies: Option<usize>,
    deep_freq: Option<&ReplyFrequency>,
) -> Result<(Vec<Finding>, AuditSummary, AuditedBook)> {
    audit_with_records(book, draws, line, fill, deep_plies, deep_freq, None)
}

fn audit_with_records(
    book: &(BTreeMap<String, MasterPosition>, usize),
    draws: DrawValues,
    line: i32,
    fill: Fill,
    deep_plies: Option<usize>,
    deep_freq: Option<&ReplyFrequency>,
    opponent_records: Option<&BTreeMap<String, MasterPosition>>,
) -> Result<(Vec<Finding>, AuditSummary, AuditedBook)> {
    let select = Select {
        line,
        rule: SwitchRule::Line,
        deep_plies,
        deep_freq,
    };
    audit_select(
        book,
        draws,
        select,
        fill,
        Opponent {
            records: opponent_records,
            joins: None,
            both_sides: false,
        },
    )
}

/// 点検の表に出す局面の決め方。
#[derive(Clone, Copy)]
struct Select<'a> {
    line: i32,
    rule: SwitchRule,
    deep_plies: Option<usize>,
    deep_freq: Option<&'a ReplyFrequency>,
}

/// [`audit`] と同じ点検を、指定した反転局面の扱いで行う。
pub(super) fn audit_with_flips(
    book: &(BTreeMap<String, MasterPosition>, usize),
    draws: DrawValues,
    line: i32,
    flips: Flips,
) -> Result<(Vec<Finding>, AuditSummary, AuditedBook)> {
    audit_select_with_flips(
        book,
        draws,
        Select {
            line,
            rule: SwitchRule::Line,
            deep_plies: None,
            deep_freq: None,
        },
        Fill::Off,
        Opponent::default(),
        flips,
    )
}

fn audit_select(
    book: &(BTreeMap<String, MasterPosition>, usize),
    draws: DrawValues,
    select: Select,
    fill: Fill,
    opponent: Opponent<'_>,
) -> Result<(Vec<Finding>, AuditSummary, AuditedBook)> {
    audit_select_with_flips(book, draws, select, fill, opponent, Flips::for_fill(fill))
}

fn audit_select_with_flips(
    (positions, records): &(BTreeMap<String, MasterPosition>, usize),
    draws: DrawValues,
    Select {
        line,
        rule,
        deep_plies,
        deep_freq,
    }: Select,
    fill: Fill,
    opponent: Opponent<'_>,
    flips: Flips,
) -> Result<(Vec<Finding>, AuditSummary, AuditedBook)> {
    let mut summary = AuditSummary {
        records: *records,
        ..AuditSummary::default()
    };
    let mut result = propagate_for_sides(positions, opponent, draws, fill, flips)?;
    if opponent.joins.is_some() && result.2.joins.positions == 0 {
        drop(result);
        result = propagate_for_sides(
            positions,
            Opponent {
                joins: None,
                ..opponent
            },
            draws,
            fill,
            flips,
        )?;
    }
    let (propagated, white_graph, usage) = result;
    report_direct_lookup(&propagated.stats, None)?;
    summary.opponent_record_positions = opponent.records.map(|_| usage.record_positions);
    summary.opponent_record_moves = usage.record_moves;
    summary.records -= usage.record_moves;
    summary.opponent_joins = usage.joins;
    summary.both_sides = opponent.both_sides;
    let cycle_mains = usage.cycle_mains;
    let Propagated {
        graph,
        known,
        illegal_moves,
        stats,
        reply_positions,
        bridged_positions,
        capped,
    } = propagated;
    let book = AuditedBook {
        graph,
        known,
        white_graph,
        capped,
    };
    summary.illegal_moves = illegal_moves;
    summary.reply_positions = reply_positions;
    summary.bridged_positions = bridged_positions;
    summary.nontrivial_sccs = stats.nontrivial_sccs;
    summary.max_scc_size = stats.max_scc_size;
    let mut findings = Vec::new();
    for ((key, position), known) in positions.iter().zip(&book.known) {
        let side = usize::from(key.split(' ').nth(1) == Some("w"));
        summary.positions[side] += 1;
        summary.moves += position.moves.len();
        if position.moves.len() >= 2 {
            summary.multi_move_positions[side] += 1;
        }
        let audited = audited_moves(book.graph_for(key), key, position, known)?;
        for m in audited.iter().flatten() {
            summary.known_moves += 1;
            match m.eval {
                Some(eval) if eval != m.value => {
                    *summary.abs_deltas.entry((m.value - eval).abs()).or_default() += 1;
                }
                None => summary.propagated_without_eval += 1,
                _ => {}
            }
        }
        let follow_policy = opponent.both_sides && rule == SwitchRule::Propagated;
        let Some(main) = &audited[0] else {
            summary.unknown_main[side] += 1;
            if position.moves.len() >= 2 {
                summary.unknown_main_multi[side] += 1;
            }
            // 1 つのグラフでは局面の値を値の分かる手が決めるので、値の無い main を残すと書き出しで値を決めた手を指さない。
            let best = audited.iter().flatten().reduce(|best, m| {
                let (v, bv) =
                    (m.value + i32::from(m.tie_lowered), best.value + i32::from(best.tie_lowered));
                if v > bv || (v == bv && best.tie_lowered && !m.tie_lowered) {
                    m
                } else {
                    best
                }
            });
            if follow_policy && let Some(best) = best {
                let best = AuditedMove {
                    value: best.value + i32::from(best.tie_lowered),
                    tie_lowered: false,
                    ..best.clone()
                };
                summary.unknown_main_switched[side] += 1;
                findings.push(Finding {
                    key: key.clone(),
                    ply: position.ply.clone(),
                    source: position.source.clone(),
                    main: AuditedMove {
                        mv: position.moves[0].mv.clone(),
                        value: best.value,
                        origin: Origin::Eval,
                        eval: None,
                        tie_lowered: false,
                    },
                    best,
                    cycle_exit: false,
                    unknown_main: true,
                });
            }
            continue;
        };
        // 伝播の書き出しは勝ち側の同値の手のうち出口まで短い手だけを残し、ほかを -1 する。補正後の値で
        // 比べると同値の局面で main が 1 位でなくなり、木ごとに main が行き来するので、補正を戻して比べる。
        // 同じ値なら main を 1 位とみなし、main 以外の同値は伝播が残した手を取る。
        // 1 つのグラフで --switch-rule propagated なら、同値でも伝播が残した手 (保証の検査を通った手) を 1 位にする。
        // -1 した同値の手は保証の外で、main に残すと相手に千日手へ逃げられる循環を指し得る。
        let raw = |m: &AuditedMove| m.value + i32::from(m.tie_lowered);
        let (_, best) = audited
            .iter()
            .enumerate()
            .filter_map(|(i, m)| m.as_ref().map(|m| (i, m)))
            .reduce(|(bi, best), (i, m)| {
                let (v, bv) = (raw(m), raw(best));
                if v > bv
                    || (v == bv && (bi != 0 || follow_policy) && best.tie_lowered && !m.tie_lowered)
                {
                    (i, m)
                } else {
                    (bi, best)
                }
            })
            .expect("main がある");
        // 合流でできた循環では、同値で main を維持すると出口を選ばずに千日手になり得る。
        let draw = if side == 0 { draws.black } else { draws.white };
        let preferred = if let Some(&perpetual) = cycle_mains.get(key) {
            audited
                .iter()
                .flatten()
                .max_by_key(|m| m.value)
                .filter(|m| (perpetual || m.value > draw) && m.value > main.value)
        } else {
            None
        };
        let cycle_exit = preferred.is_some();
        let best = preferred.unwrap_or(best);
        let restore = |m: &AuditedMove| AuditedMove {
            value: raw(m),
            tie_lowered: false,
            ..m.clone()
        };
        let tie_policy = follow_policy && main.tie_lowered && !best.tie_lowered;
        let (mut main, mut best) = (restore(main), restore(best));
        let gap = best.value - main.value;
        if cycle_exit {
            summary.cycle_exits += 1;
        } else if gap == 0 && !tie_policy {
            continue;
        } else if rule == SwitchRule::Propagated {
            // 補った相手の手番の局面で着いた手の読みの値が最善なら、辺があっても値は 直接の読みなので数え直す。
            let graph = book.graph_for(key);
            let capped = |k: &str| book.capped.contains(k);
            let node =
                graph.find(key).context("内部エラー: main のある局面がグラフにありません")?;
            let in_graph: Vec<MoveValue> = graph.moves(node).collect();
            for m in [&mut main, &mut best] {
                let j = position
                    .moves
                    .iter()
                    .position(|x| x.mv == m.mv)
                    .context("内部エラー: 手がありません")?;
                let g = known[..j].iter().filter(|&&k| k).count();
                if !from_child(graph, capped, &in_graph[g]) {
                    m.origin = Origin::Eval;
                }
            }
            if gap < line {
                summary.below_line[side] += 1;
            } else {
                summary.at_or_above_line[side] += 1;
            }
        } else if gap < line {
            summary.below_line[side] += 1;
            let Some(limit) = deep_plies else {
                continue;
            };
            let continues = |mv: &str| -> Result<bool> {
                if let Some(freq) = deep_freq {
                    let continuation = Continuation {
                        freq,
                        main: |key: &str| {
                            if let Some(p) = positions.get(key) {
                                return p.moves.first().map(|m| m.mv.clone());
                            }
                            let flipped = rshogi_book::flipped_key(key)?;
                            let m = positions.get(strip_ply(&flipped))?.moves.first()?;
                            rshogi_book::flip_usi_move(&m.mv)
                        },
                    };
                    Ok(continuation.after(key, mv, limit)? >= limit)
                } else {
                    main_continues_after(positions, key, mv, limit)
                }
            };
            if !continues(&main.mv)? || !continues(&best.mv)? {
                continue;
            }
            summary.deep_below_line[side] += 1;
        } else {
            summary.at_or_above_line[side] += 1;
        }
        findings.push(Finding {
            key: key.clone(),
            ply: position.ply.clone(),
            source: position.source.clone(),
            main,
            best,
            cycle_exit,
            unknown_main: false,
        });
    }
    findings.sort_by(|a, b| b.gap().cmp(&a.gap()).then_with(|| a.key.cmp(&b.key)));
    Ok((findings, summary, book))
}

pub(super) fn format_table(findings: &[Finding]) -> String {
    let mut text = String::from(
        "key\tply\tside\tsource\tmain\tmain_value\tmain_from\tmain_eval\tbest\tbest_value\tbest_from\tbest_eval\tgap\tmain_value_black\tbest_value_black\n",
    );
    for f in findings {
        let black = !f.key.split(' ').nth(1).is_some_and(|s| s == "w");
        let side = if black { "b" } else { "w" };
        let sente = |v: i32| if black { v } else { -v };
        let eval = |m: &AuditedMove| m.eval.map_or_else(String::new, |v| v.to_string());
        let known = |v: i32| {
            if f.unknown_main {
                String::new()
            } else {
                v.to_string()
            }
        };
        writeln!(
            text,
            "{}\t{}\t{side}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}",
            f.key,
            f.ply,
            f.source,
            f.main.mv,
            known(f.main.value),
            if f.unknown_main {
                ""
            } else {
                f.main.origin.as_str()
            },
            eval(&f.main),
            f.best.mv,
            f.best.value,
            f.best.origin.as_str(),
            eval(&f.best),
            known(f.gap()),
            known(sente(f.main.value)),
            sente(f.best.value),
        )
        .expect("String への書き込み");
    }
    text
}

pub(super) fn format_summary(
    summary: &AuditSummary,
    line: i32,
    draws: DrawValues,
    deep_plies: Option<usize>,
) -> String {
    let sides = |c: BySide| format!("{} (先手番 {} / 後手番 {})", c[0] + c[1], c[0], c[1]);
    let changed: usize = summary.abs_deltas.values().sum();
    let mut text = String::new();
    let mut out = |s: String| {
        text.push_str(&s);
        text.push('\n');
    };
    out(format!("千日手の値: 先手 {} / 後手 {}", draws.black, draws.white));
    out(format!("局面: {}", sides(summary.positions)));
    out(format!(
        "手 (main・alt): {} / 値の分かる手 {} / 非合法手 {} / bench・record (除外) {}",
        summary.moves, summary.known_moves, summary.illegal_moves, summary.records
    ));
    if let Some(count) = summary.opponent_record_positions {
        let roles = if summary.opponent_roles.is_empty() {
            "record"
        } else {
            &summary.opponent_roles
        };
        out(if summary.both_sides {
            format!("両方の手番で使った {roles} {} / 局面 {count}", summary.opponent_record_moves)
        } else {
            format!("相手の手として使った {roles} {} / 局面 {count}", summary.opponent_record_moves)
        });
    }
    if summary.opponent_joins.positions > 0 {
        out(format!(
            "{} {} / 合流手がある局面 {} / 合流手が伝播の 1 位の局面 {} (同率を含む)",
            if summary.both_sides {
                "合流手"
            } else {
                "相手の合流手"
            },
            sides(summary.opponent_joins.moves),
            summary.opponent_joins.positions,
            summary.opponent_joins.best,
        ));
        out(format!("千日手・連続王手を避ける main の置換候補: {}", summary.cycle_exits));
    }
    if changed > 0 {
        let buckets = delta_buckets(&summary.abs_deltas)
            .into_iter()
            .map(|(label, count)| format!("{label}: {count}"))
            .collect::<Vec<_>>()
            .join(" / ");
        out(format!(
            "読みの値から伝播で変わった手: {changed} (差の中央値 {} / 90% {} / 最大 {}) [{buckets}]",
            percentile(&summary.abs_deltas, changed, 50),
            percentile(&summary.abs_deltas, changed, 90),
            summary.abs_deltas.keys().next_back().copied().unwrap_or(0),
        ));
    } else {
        out("読みの値から伝播で変わった手: 0".into());
    }
    out(format!("読みの値が無く伝播で値が付いた手: {}", summary.propagated_without_eval));
    out(format!("main・alt が 2 手以上の局面: {}", sides(summary.multi_move_positions)));
    out(format!(
        "main が 1 位から 1〜{} 負ける局面: {}",
        line - 1,
        sides(summary.below_line)
    ));
    out(format!(
        "main が 1 位から {line} 以上負ける局面: {}",
        sides(summary.at_or_above_line)
    ));
    if let Some(limit) = deep_plies {
        out(format!(
            "両方の先が {limit} 手以上続くので線未満でも対象にした局面: 先手番 {}・後手番 {}",
            summary.deep_below_line[0], summary.deep_below_line[1]
        ));
    }
    out(format!(
        "main の値が分からない局面: {} / うち main・alt が 2 手以上: {} / 値の分かる手の 1 位を main の置換候補にした局面: {}",
        sides(summary.unknown_main),
        sides(summary.unknown_main_multi),
        sides(summary.unknown_main_switched)
    ));
    out(format!(
        "補った相手の手番の局面 (元データに無く、応手が元データの局面に着く): {} / うち読みの値を残した局面: {}",
        summary.reply_positions, summary.bridged_positions
    ));
    out(format!(
        "循環 (自明でない強連結成分): {} (最大 {} 局面)",
        summary.nontrivial_sccs, summary.max_scc_size
    ));
    text
}

#[cfg(test)]
mod tests {
    use super::super::master_table::{COLUMNS, mean_eval, parse_master_rows};
    use super::*;

    const ROOT: &str = "4k4/9/9/9/9/9/9/9/4K4 b -";
    /// ROOT から 5i4h。
    const A: &str = "4k4/9/9/9/9/9/9/5K3/9 w -";
    /// A から 5a5b。
    const B: &str = "9/4k4/9/9/9/9/9/5K3/9 b -";

    fn master(rows: &[(&str, &str, &str, &str)]) -> String {
        let mut text = COLUMNS.join("\t");
        text.push('\n');
        for (key, mv, role, evals) in rows {
            writeln!(
                text,
                "{}",
                crate::book_tree::master_table::test_line(&[
                    ("key", key.to_string()),
                    ("ply", "1".into()),
                    ("move", mv.to_string()),
                    ("role", role.to_string()),
                    ("source", "read".into()),
                    ("evals", evals.to_string()),
                    ("tier", "wide".into()),
                    ("since", "t".into())
                ])
            )
            .unwrap();
        }
        text
    }

    fn run_audit(text: &str, line: i32) -> (Vec<Finding>, AuditSummary) {
        run_audit_with(text, line, DrawValues::both(0)).unwrap()
    }

    fn run_audit_with(
        text: &str,
        line: i32,
        draws: DrawValues,
    ) -> Result<(Vec<Finding>, AuditSummary)> {
        let parsed = parse_master_rows(text.as_bytes())?;
        let (findings, summary, _) = audit(&parsed, draws, line, Fill::Off, None)?;
        Ok((findings, summary))
    }

    const JOIN_FROM: &str = "5k3/9/9/9/9/9/9/9/4K4 w -";
    const JOIN_MOVE: &str = "4a5a";

    fn join_cycle(exit: i32, defender_eval: &str, flip: bool) -> Vec<Row> {
        let exit_eval = (-exit).to_string();
        let mut rows = parse_master(&master(&[
            (ROOT, "5i4h", "main", ""),
            (ROOT, "5i6h", "alt", ""),
            (A, "5a4a", "main", ""),
            ("5k3/9/9/9/9/9/9/5K3/9 b -", "4h5i", "main", ""),
            (JOIN_FROM, "4a3a", "main", defender_eval),
            ("4k4/9/9/9/9/9/9/3K5/9 w -", "5a5b", "main", &exit_eval),
        ]))
        .unwrap();
        if flip {
            for row in &mut rows {
                let key = rshogi_book::flipped_key(&format!("{} 1", row.get("key"))).unwrap();
                row.set("key", strip_ply(&key).into());
                row.set("move", rshogi_book::flip_usi_move(row.get("move")).unwrap());
            }
        }
        rows
    }

    fn inspect_joins(
        rows: &[Row],
        draws: DrawValues,
        fill: Fill,
        roles: &[&str],
    ) -> (AuditSummary, AuditedBook) {
        let text = format_master(rows);
        let parsed = parse_master_rows(text.as_bytes()).unwrap();
        let records = (!roles.is_empty()).then(|| opponent_replies(rows, roles).unwrap());
        let mut unplayed = BTreeMap::new();
        for row in rows.iter().filter(|r| master_table::is_unplayed(r.get("role"))) {
            remember_unplayed(&mut unplayed, row);
        }
        let joins =
            find_opponent_joins(&parsed.0, records.as_ref(), &unplayed, &UnplayedMoves::new())
                .unwrap();
        let (_, summary, book) = audit_select(
            &parsed,
            draws,
            Select {
                line: 1,
                rule: SwitchRule::Line,
                deep_plies: None,
                deep_freq: None,
            },
            fill,
            Opponent {
                records: records.as_ref(),
                joins: (!joins.is_empty()).then_some(&joins),
                both_sides: false,
            },
        )
        .unwrap();
        (summary, book)
    }

    #[test]
    fn opponent_joins_cycle_uses_each_draw_value_and_switches_to_better_exit() {
        for (flip, draw, expected_counts) in [(false, -70, [0, 1]), (true, 70, [1, 0])] {
            for (exit, switch) in [(draw + 20, true), (draw - 20, false), (draw, false)] {
                let dir = tempfile::tempdir().unwrap();
                let mut args = test_args(dir.path());
                let rows = join_cycle(exit, "-200", flip);
                let root = rows[0].get("key");
                let opponent_key = rows[4].get("key");
                let draws = DrawValues {
                    black: -70,
                    white: 70,
                };
                let (summary, book) = inspect_joins(&rows, draws, Fill::Off, &[]);
                assert_eq!(
                    summary.opponent_joins,
                    JoinUsage {
                        moves: expected_counts,
                        positions: 1,
                        best: 1,
                    }
                );
                let own_graph = book.graph_for(root);
                let other_graph = book.graph_for(opponent_key);
                let values: Vec<_> = own_graph.moves(own_graph.find(root).unwrap()).collect();
                let cycle_value = values[0].new + i32::from(values[0].tie_lowered);
                // 出口が良ければ、合流後は次に出口を選べるので循環へ入る手も同じ値になる。
                assert_eq!(cycle_value, exit.max(draw));
                assert_eq!(own_graph.moves(own_graph.find(opponent_key).unwrap()).count(), 2);
                assert_eq!(other_graph.moves(other_graph.find(opponent_key).unwrap()).count(), 1);
                if switch {
                    assert!(values[0].tie_lowered);
                }
                assert_eq!(summary.cycle_exits, usize::from(switch));

                args.opp_joins = true;
                args.line = 40;
                args.draw_value_white = 70;
                args.apply = true;
                args.since = Some("確認".into());
                let db = dir.path().join("audit.db");
                args.out_db = Some(db.clone());
                let path = args.master.clone();
                std::fs::write(&path, format_master(&rows)).unwrap();
                run(args).unwrap();
                let actual = parse_master(&std::fs::read_to_string(path).unwrap()).unwrap();
                assert_eq!(actual.len(), rows.len());
                for (actual, expected) in actual.iter().zip(&rows) {
                    assert_eq!(
                        (actual.get("key"), actual.get("move")),
                        (expected.get("key"), expected.get("move"))
                    );
                }
                let main = actual
                    .iter()
                    .find(|r| r.get("key") == root && r.get("role") == "main")
                    .unwrap();
                assert_eq!(main.get("move"), rows[usize::from(switch)].get("move"));
                if !switch {
                    assert_eq!(actual, rows);
                }
                let join_move = if flip {
                    rshogi_book::flip_usi_move(JOIN_MOVE).unwrap()
                } else {
                    JOIN_MOVE.into()
                };
                assert!(
                    !std::fs::read_to_string(db).unwrap().contains(&format!("{join_move} none"))
                );
            }
        }
    }

    #[test]
    fn opponent_joins_keeps_a_cycle_without_reads_and_uses_bench_when_enabled() {
        let draws = DrawValues {
            black: -70,
            white: 15,
        };
        let pure_cycle = join_cycle(-100, "", false)
            .into_iter()
            .enumerate()
            .filter(|(i, _)| ![1, 5].contains(i))
            .map(|(_, row)| row)
            .collect::<Vec<_>>();
        let (_, book) = inspect_joins(&pure_cycle, draws, Fill::Off, &[]);
        let graph = book.graph_for(ROOT);
        assert_eq!(graph.moves(graph.find(ROOT).unwrap()).next().unwrap().new, -70);

        let mut rows = join_cycle(-100, "", false);
        let mut bench = rows[4].clone();
        bench.set("move", "4a3b".into());
        bench.set("role", "bench".into());
        bench.set("evals", "120".into());
        bench.set("cond", "unknown".into());
        bench.set("value_kind", "single".into());
        rows.push(bench);
        let (summary, book) = inspect_joins(&rows, draws, Fill::Off, &["bench"]);
        assert_eq!(summary.opponent_record_moves, 1);
        assert_eq!(
            summary.opponent_joins,
            JoinUsage {
                moves: [0, 1],
                positions: 1,
                best: 0
            }
        );
        let graph = book.graph_for(ROOT);
        let cycle = graph.moves(graph.find(ROOT).unwrap()).next().unwrap();
        assert_eq!(cycle.new + i32::from(cycle.tie_lowered), -120);
    }

    #[test]
    fn opponent_joins_propagates_inactive_record_and_bench_moves_in_a_cycle() {
        for role in ["record", "bench"] {
            for (enabled, eval) in [(false, "100"), (true, "")] {
                let mut rows = join_cycle(-100, "-200", false);
                let mut row = rows[4].clone();
                row.set("move", JOIN_MOVE.into());
                row.set("role", role.into());
                row.set("evals", eval.into());
                if eval.is_empty() {
                    row.set("cond", String::new());
                    row.set("value_kind", String::new());
                }
                rows.push(row);
                let roles: Vec<_> = enabled.then_some(role).into_iter().collect();
                let (summary, book) =
                    inspect_joins(&rows, DrawValues::both(-70), Fill::Off, &roles);
                assert_eq!(summary.opponent_record_moves, 0);
                assert_eq!(summary.opponent_joins.moves, [0, 1]);
                let graph = book.graph_for(ROOT);
                let root = graph.find(ROOT).unwrap();
                let main = graph.moves(root).next().unwrap();
                assert!(graph.cycle_component(root).is_some());
                assert_eq!(main.new + i32::from(main.tie_lowered), -70);
            }
        }
    }

    #[test]
    fn opponent_joins_caps_unplayed_only_positions_unless_all_replies_join() {
        let all_replies = &["5a5b", "5a4a", "5a6a", "5a4b", "5a6b"][..];
        for role in ["bench", "record"] {
            for (replies, unread, value, capped) in [
                (&["5a5b"][..], false, 50, true),
                (all_replies, false, 100, false),
                (all_replies, true, 50, true),
            ] {
                let mut rows = vec![(ROOT, "5i4h", "main", "50"), (A, "5a5b", role, "")];
                let children: Vec<_> =
                    replies.iter().map(|mv| super::super::model::child(A, mv).unwrap()).collect();
                rows.extend(children.iter().enumerate().map(|(i, key)| {
                    (key.as_str(), "4h3h", "main", if unread && i == 0 { "" } else { "100" })
                }));
                let text = master(&rows);
                for apply in [false, true] {
                    let dir = tempfile::tempdir().unwrap();
                    let mut args = test_args(dir.path());
                    args.opp_joins = true;
                    args.opp_bench = true;
                    args.opp_records = true;
                    args.bridge_replies = true;
                    args.apply = apply;
                    args.since = Some("確認".into());
                    let db = dir.path().join("audit.db");
                    args.out_db = Some(db.clone());
                    std::fs::write(&args.master, &text).unwrap();
                    run(args).unwrap();
                    assert!(std::fs::read_to_string(db).unwrap().contains(&format!(
                        "sfen {ROOT} 1\n5i4h none {value} {} 2\n",
                        if capped { 1 } else { 2 }
                    )));
                }
                let rows = parse_master(&text).unwrap();
                for fill in [Fill::Off, Fill::Bridge] {
                    let (summary, book) =
                        inspect_joins(&rows, DrawValues::both(0), fill, &["bench", "record"]);
                    let graph = book.graph_for(ROOT);
                    let joined = graph.find(A).unwrap();
                    let caps: Vec<_> = graph.moves(joined).filter(|m| m.edge.is_none()).collect();
                    assert_eq!(
                        summary.opponent_joins.moves,
                        [0, replies.len() - usize::from(unread)]
                    );
                    if fill == Fill::Off {
                        assert_eq!(summary.reply_positions, 0);
                    }
                    assert_eq!(book.capped.contains(A), capped);
                    let main = graph.moves(graph.find(ROOT).unwrap()).next().unwrap();
                    assert_eq!(from_child(graph, |key| book.capped.contains(key), &main), !capped);
                    assert_eq!(
                        caps.iter().map(|m| m.new).collect::<Vec<_>>(),
                        if capped { vec![-50] } else { vec![] }
                    );
                }
            }
        }
    }

    #[test]
    fn opponent_joins_can_use_a_reply_whose_value_depends_on_another_cap() {
        let other_parent = "9/4k4/9/9/9/9/9/7K1/9 b -";
        let other_opponent = super::super::model::child(other_parent, "2h3h").unwrap();
        let children: Vec<_> = ["5a4a", "5a6a", "5a4b", "5a6b"]
            .iter()
            .map(|mv| super::super::model::child(A, mv).unwrap())
            .collect();
        let other_children: Vec<_> = [
            "5b5a", "5b4a", "5b6a", "5b4b", "5b6b", "5b5c", "5b4c", "5b6c",
        ]
        .iter()
        .map(|mv| super::super::model::child(&other_opponent, mv).unwrap())
        .collect();
        let mut rows = vec![
            (ROOT, "5i4h", "main", "50"),
            (A, "5a5b", "record", ""),
            (B, "4h3h", "main", ""),
            (other_parent, "2h3h", "main", "70"),
            (&other_opponent, "5b5a", "record", ""),
        ];
        rows.extend(children.iter().map(|key| (key.as_str(), "4h3h", "main", "100")));
        rows.extend(other_children.iter().map(|key| (key.as_str(), "3h2h", "main", "")));
        let rows = parse_master(&master(&rows)).unwrap();
        let (summary, book) = inspect_joins(&rows, DrawValues::both(0), Fill::Off, &[]);
        assert_eq!(summary.opponent_joins.moves, [0, 5]);
        assert!(book.capped.contains(&other_opponent));
        assert!(!book.capped.contains(A));
        let graph = book.graph_for(ROOT);
        assert_eq!(graph.moves(graph.find(ROOT).unwrap()).next().unwrap().new, 70);
    }

    #[test]
    fn opponent_joins_cap_stays_a_leaf_when_another_move_bridges_its_child() {
        let other_parent = "6k2/9/9/9/9/9/9/5K3/9 w -";
        let cap_child = "5k3/9/9/9/9/9/9/5K3/9 b -";
        let cap_grandchild = "5k3/9/9/9/9/9/9/6K2/9 w -";
        let mut rows = vec![
            (ROOT, "5i4h", "main", "50"),
            (A, "5a5b", "record", ""),
            (other_parent, "3a4a", "main", "200"),
            (cap_grandchild, "4a3a", "main", "-100"),
        ];
        let children: Vec<_> = ["5a5b", "5a6a", "5a4b", "5a6b"]
            .iter()
            .map(|mv| super::super::model::child(A, mv).unwrap())
            .collect();
        rows.extend(children.iter().map(|key| (key.as_str(), "4h3h", "main", "100")));
        let rows = parse_master(&master(&rows)).unwrap();
        let (_, book) = inspect_joins(&rows, DrawValues::both(0), Fill::Bridge, &[]);
        let graph = book.graph_for(ROOT);
        assert!(graph.find(cap_child).is_some());
        let cap = graph.moves(graph.find(A).unwrap()).find(|m| m.edge.is_none()).unwrap();
        assert_eq!(cap.new, -50);
        assert_eq!(graph.moves(graph.find(ROOT).unwrap()).next().unwrap().new, 50);
    }

    #[test]
    fn opponent_joins_adds_record_position_when_its_records_and_join_cover_all_replies() {
        let text = master(&[
            (ROOT, "5i4h", "main", "50"),
            (A, "5a4a", "record", "-100"),
            (A, "5a6a", "record", "-100"),
            (A, "5a4b", "record", "-100"),
            (A, "5a6b", "record", "-100"),
            (B, "4h3h", "main", "-40"),
        ]);
        let rows = parse_master(&text).unwrap();
        let parsed = parse_master_rows(text.as_bytes()).unwrap();
        let roles = ["record", "bench"];
        let records = opponent_replies(&rows, &roles).unwrap();
        assert!(record_caps(&parsed.0, &records, None, "w").unwrap()[A].is_none());
        for fill in [Fill::Off, Fill::Bridge] {
            let (summary, book) = inspect_joins(&rows, DrawValues::both(0), fill, &roles);
            let graph = book.graph_for(ROOT);
            assert_eq!(graph.moves(graph.find(A).unwrap()).count(), 5);
            assert_eq!(graph.moves(graph.find(ROOT).unwrap()).next().unwrap().new, -40);
            assert!(!book.capped.contains(A));
            assert_eq!(summary.opponent_joins.moves, [0, 1]);
            assert_eq!(summary.opponent_record_moves, 4);
        }
    }

    #[test]
    fn opponent_joins_preserves_outputs_when_only_active_or_flipped_targets_exist() {
        let flipped = master(&[
            (ROOT, "5i6h", "main", "10"),
            (A_FLIPPED, "5i5h", "main", "30"),
        ]);
        let mut rows = join_cycle(-100, "-200", false);
        let mut record = rows[4].clone();
        record.set("move", JOIN_MOVE.into());
        record.set("role", "record".into());
        rows.push(record);
        for (text, opp_records) in [(flipped, false), (format_master(&rows), true)] {
            let run_fixture = |opp_joins, apply| {
                let dir = tempfile::tempdir().unwrap();
                let mut args = test_args(dir.path());
                let master = args.master.clone();
                let table = args.table.clone();
                let db = dir.path().join("audit.db");
                args.out_db = Some(db.clone());
                args.opp_joins = opp_joins;
                args.opp_records = opp_records;
                args.apply = apply;
                args.since = Some("確認".into());
                std::fs::write(&master, &text).unwrap();
                run(args).unwrap();
                [master, table, db].map(|path| std::fs::read(path).unwrap())
            };
            for apply in [false, true] {
                assert_eq!(run_fixture(false, apply), run_fixture(true, apply));
            }
        }
    }

    #[test]
    fn bridge_findings_keeps_readless_cycles_in_both_graphs_when_only_bridge_values_a_join() {
        let parent = "9/4k4/9/9/9/9/9/7K1/9 b -";
        let bridged_child = "9/9/4k4/9/9/9/9/6K2/9 b -";
        let cycle_parent = "4k4/9/9/9/9/9/9/6K2/9 b P";
        let mut rows = parse_master(&master(&[
            (ROOT, "5i4h", "main", "100"),
            (A, "5a6a", "main", "-200"),
            (B, "4h3h", "main", ""),
            (parent, "2h3h", "main", "80"),
            (bridged_child, "3h2h", "main", "20"),
            (cycle_parent, "3h4h", "main", "50"),
        ]))
        .unwrap();
        for mut row in join_cycle(-100, "", false)
            .into_iter()
            .take(5)
            .filter(|r| r.get("role") == "main")
        {
            row.set("key", row.get("key").replace(" -", " P"));
            if row.get("key").starts_with("5k3/")
                && super::super::model::side(row.get("key")) == "w"
            {
                row.set("move", JOIN_MOVE.into());
            }
            rows.push(row);
        }
        let draws = DrawValues::both(0);
        for (fill, positions) in [(Fill::Off, 0), (Fill::Bridge, 1)] {
            let (summary, _) = inspect_joins(&rows, draws, fill, &[]);
            assert_eq!(summary.opponent_joins.positions, positions);
        }
        let dir = tempfile::tempdir().unwrap();
        let mut args = test_args(dir.path());
        args.opp_joins = true;
        args.bridge_replies = true;
        args.draw_value_black = 0;
        args.draw_value_white = 0;
        let table = dir.path().join("bridge.tsv");
        args.bridge_table = Some(table.clone());
        std::fs::write(&args.master, format_master(&rows)).unwrap();
        run(args).unwrap();
        let report = std::fs::read_to_string(table).unwrap();
        assert!(report.lines().any(|line| line.starts_with(ROOT)), "{report}");
        assert!(!report.lines().any(|line| line.starts_with(cycle_parent)), "{report}");
    }

    #[test]
    fn opponent_joins_ignores_positions_created_by_fill_and_bridge() {
        for fill in [Fill::Unread, Fill::Bridge] {
            let mut rows = join_cycle(-100, "-200", false);
            rows.remove(4);
            if fill == Fill::Bridge {
                rows[3].set("evals", "-50".into());
                rows[3].set("cond", "unknown".into());
                rows[3].set("value_kind", "single".into());
            }
            let draws = DrawValues {
                black: -70,
                white: 70,
            };
            let (summary, book) = inspect_joins(&rows, draws, fill, &[]);
            assert_eq!(summary.reply_positions, 1);
            assert_eq!(summary.opponent_joins, JoinUsage::default());
            assert!(book.graph.find(JOIN_FROM).is_some());
        }
    }

    #[test]
    fn opponent_joins_apply_escapes_own_perpetual_check_at_draw_value() {
        let start = "4k4/9/5+R3/9/9/9/9/9/K8 b -";
        let mut pos = position_from_sfen(&format!("{start} 1")).unwrap();
        let mut keys = Vec::new();
        for mv in ["4c5c", "5a4a", "5c4c", JOIN_MOVE] {
            keys.push(strip_ply(&pos.to_sfen()).to_owned());
            apply_usi(&mut pos, mv).unwrap();
        }
        assert_eq!(strip_ply(&pos.to_sfen()), start);
        let cycle = [
            (keys[0].as_str(), "4c5c", "main", ""),
            (&keys[0], "9i8i", "alt", "-70"),
            (&keys[1], "5a4a", "main", ""),
            (&keys[2], "5c4c", "main", ""),
            (&keys[3], "4a3a", "main", "-200"),
        ];
        for continues_checking in [false, true] {
            let mut rows = cycle.to_vec();
            if !continues_checking {
                rows[3].2 = "alt";
                rows.push((&keys[2], "9i8i", "main", "-70"));
            }
            let dir = tempfile::tempdir().unwrap();
            let mut args = test_args(dir.path());
            args.opp_joins = true;
            args.apply = true;
            args.switch_rule = SwitchRule::Propagated;
            args.since = Some("確認".into());
            let path = args.master.clone();
            std::fs::write(&path, master(&rows)).unwrap();
            run(args).unwrap();
            let rows = parse_master(&std::fs::read_to_string(path).unwrap()).unwrap();
            assert_eq!(rows[1].get("role"), if continues_checking { "main" } else { "alt" });
        }
    }

    fn opponent_record_fixture(record_eval: &str) -> String {
        master(&[
            (A, "5a5b", "main", "200"),
            (A, "5a4a", "alt", "-100"),
            ("5k3/9/9/9/9/9/9/5K3/9 b -", "4h3h", "main", "100"),
            (B, "4h5h", "main", "-200"),
            (B, "4h3g", "record", record_eval),
            ("9/4k4/9/9/9/9/6K2/9/9 w -", "5b6b", "main", "-900"),
        ])
    }

    #[test]
    fn opponent_records_replace_white_main_and_preserve_record_role() {
        for full in [false, true] {
            let dir = tempfile::tempdir().unwrap();
            let mut args = test_args(dir.path());
            let text = opponent_record_fixture("400");
            std::fs::write(&args.master, &text).unwrap();
            args.opp_records = true;
            args.apply = full;
            args.since = Some("確認".into());
            args.out_db = Some(dir.path().join("audit.db"));
            let master_path = args.master.clone();
            let table_path = args.table.clone();
            let db_path = args.out_db.clone().unwrap();
            run(args).unwrap();
            let table = std::fs::read_to_string(table_path).unwrap();
            assert!(table.contains("5a4a"));
            assert!(table.contains("-900"));
            let db = std::fs::read_to_string(db_path).unwrap();
            assert!(db.contains("5a5b none -900"));
            assert!(!db.contains("4h3g"));
            let rows = parse_master(&std::fs::read_to_string(master_path).unwrap()).unwrap();
            assert_eq!(
                rows.iter().find(|r| r.get("role") == "record").unwrap().get("move"),
                "4h3g"
            );
            assert_eq!(
                rows.iter()
                    .find(|r| r.get("key") == A && r.get("role") == "main")
                    .unwrap()
                    .get("move"),
                if full { "5a4a" } else { "5a5b" }
            );
        }
    }

    /// out-db の局面ごとの (手, 値)。
    fn db_values(path: &Path) -> BTreeMap<String, Vec<(String, i32)>> {
        let mut values: BTreeMap<String, Vec<(String, i32)>> = BTreeMap::new();
        let mut key = String::new();
        for line in std::fs::read_to_string(path).unwrap().lines() {
            if let Some(sfen) = line.strip_prefix("sfen ") {
                key = strip_ply(sfen).to_owned();
            } else if !line.starts_with('#') {
                let fields: Vec<_> = line.split(' ').collect();
                values
                    .entry(key.clone())
                    .or_default()
                    .push((fields[0].to_owned(), fields[2].parse().unwrap()));
            }
        }
        values
    }

    /// ROOT の bench 5i6h と、bench だけの局面 W の 6i6h は X に合流する。A の bench 5a4a は Y に合流する。
    /// ROOT の 5i5h の行き先は元データに無く、5i6i は読みの値のある bench。
    fn unread_bench_fixture(x_eval: &str) -> String {
        const X: &str = "4k4/9/9/9/9/9/9/3K5/9 w -";
        const Y: &str = "5k3/9/9/9/9/9/9/5K3/9 b -";
        const W: &str = "4k4/9/9/9/9/9/9/9/3K5 b -";
        master(&[
            (ROOT, "5i4h", "main", ""),
            (ROOT, "5i6h", "bench", ""),
            (ROOT, "5i5h", "bench", ""),
            (ROOT, "5i6i", "bench", "50"),
            (A, "5a5b", "main", ""),
            (A, "5a4a", "bench", ""),
            (B, "4h3h", "main", "200"),
            (X, "5a5b", "main", x_eval),
            (Y, "4h3h", "main", "-300"),
            (W, "6i6h", "bench", ""),
        ])
    }

    /// out-db の表の局面キーの列。
    fn db_keys(path: &Path) -> Vec<String> {
        std::fs::read_to_string(path)
            .unwrap()
            .lines()
            .filter_map(|line| line.strip_prefix("sfen ").map(|sfen| strip_ply(sfen).to_owned()))
            .collect()
    }

    #[test]
    fn out_db_lists_unread_bench_moves_with_the_value_from_the_destination() {
        const W: &str = "4k4/9/9/9/9/9/9/9/3K5 b -";
        let dir = tempfile::tempdir().unwrap();
        let mut args = test_args(dir.path());
        let text = unread_bench_fixture("-500");
        std::fs::write(&args.master, &text).unwrap();
        (args.with_bench, args.with_joins) = (true, true);
        args.out_db = Some(dir.path().join("audit.db"));
        let db_path = args.out_db.clone().unwrap();
        run(args).unwrap();
        let values = db_values(&db_path);
        let value =
            |key: &str, mv: &str| values[key].iter().find(|(m, _)| m == mv).map(|(_, v)| *v);
        // 表の値は手を指す側から見た値で、行き先 (X は後手番で -500、Y は先手番で -300) の符号を反転した値。
        assert_eq!(value(ROOT, "5i6h"), Some(500));
        assert_eq!(value(W, "6i6h"), Some(500));
        assert_eq!(value(A, "5a4a"), Some(300));
        assert_eq!(value(A, "5a5b"), Some(-200));
        // 行き先に値の無い手と、読みの値のある bench は載せない。
        assert_eq!(value(ROOT, "5i5h"), None);
        assert_eq!(value(ROOT, "5i6i"), None);
        let db = std::fs::read_to_string(&db_path).unwrap();
        assert!(db.contains("\n5i6h none 500 2 1\n"), "{db}");
        let keys = db_keys(&db_path);
        assert!(keys.is_sorted() && keys.contains(&W.to_owned()), "{keys:?}");
        assert_eq!(std::fs::read_to_string(dir.path().join("moves.tsv")).unwrap(), text);

        // 行き先の値が変わると、やり直した表の値も変わる。
        let mut args = test_args(dir.path());
        std::fs::write(&args.master, unread_bench_fixture("-800")).unwrap();
        (args.with_bench, args.with_joins) = (true, true);
        args.out_db = Some(db_path.clone());
        run(args).unwrap();
        let values = db_values(&db_path);
        assert!(values[ROOT].contains(&("5i6h".to_owned(), 800)), "{:?}", values[ROOT]);
    }

    /// ROOT の main 5i4h の行き先 A は bench だけの局面。A の bench 5a4a は Y に合流する。
    fn bench_only_destination_fixture(root_eval: &str) -> String {
        const Y: &str = "5k3/9/9/9/9/9/9/5K3/9 b -";
        master(&[
            (ROOT, "5i4h", "main", root_eval),
            (A, "5a4a", "bench", ""),
            (Y, "4h3h", "main", "-300"),
        ])
    }

    #[test]
    fn out_db_lists_unread_bench_moves_that_enter_the_propagation_graph() {
        // (with_bench, bridge, opp_bench, opp_joins, A の 5a4a の値)。--with-bench なしでも、--bridge-replies で
        // A を補うと A の応手としてグラフに入るので載る。
        let cases = [
            (true, false, false, false, Some(300)),
            (true, true, false, false, Some(300)),
            (false, true, false, false, Some(300)),
            (false, true, true, false, Some(300)),
            (false, true, false, true, Some(300)),
            (false, false, false, false, None),
            (false, false, true, false, None),
            (false, false, false, true, None),
        ];
        for (with_bench, bridge, opp_bench, opp_joins, expected) in cases {
            let mut tables = Vec::new();
            for apply in [false, true] {
                let dir = tempfile::tempdir().unwrap();
                let mut args = test_args(dir.path());
                std::fs::write(&args.master, bench_only_destination_fixture("100")).unwrap();
                (args.with_bench, args.with_joins, args.bridge_replies) =
                    (with_bench, with_bench, bridge);
                (args.opp_bench, args.opp_joins, args.apply) = (opp_bench, opp_joins, apply);
                (args.draw_value_black, args.draw_value_white) = (-70, 70);
                args.since = Some("t".into());
                args.out_db = Some(dir.path().join("audit.db"));
                let db_path = args.out_db.clone().unwrap();
                run(args).unwrap();
                let values = db_values(&db_path);
                let value = values
                    .get(A)
                    .and_then(|moves| moves.iter().find(|(mv, _)| mv == "5a4a").map(|(_, v)| *v));
                let case = (with_bench, bridge, opp_bench, opp_joins, apply);
                assert_eq!(value, expected, "{case:?}");
                if expected.is_some() {
                    // 局面の値を決めた手として、ROOT の main の値は A の 5a4a の符号を反転した値。
                    assert!(values[ROOT].contains(&("5i4h".to_owned(), -300)), "{case:?}");
                }
                let keys = db_keys(&db_path);
                assert!(keys.is_sorted(), "{keys:?}");
                tables.push(std::fs::read_to_string(&db_path).unwrap());
            }
            assert_eq!(tables[0], tables[1], "{with_bench} {bridge} {opp_bench} {opp_joins}");
        }
    }

    #[test]
    fn out_db_lists_an_unread_bench_move_of_a_position_filled_by_fill_replies() {
        // ROOT の main 5i4h に読みの値が無いので、--fill-replies は行き先 A を補い、A の bench 5a4a が応手に当たる。
        let text = bench_only_destination_fixture("");
        let dir = tempfile::tempdir().unwrap();
        let mut args = test_args(dir.path());
        std::fs::write(&args.master, &text).unwrap();
        args.fill_replies = true;
        args.out_db = Some(dir.path().join("audit.db"));
        let db_path = args.out_db.clone().unwrap();
        run(args).unwrap();
        assert_eq!(db_values(&db_path)[A], [("5a4a".to_owned(), 300)]);
    }

    #[test]
    fn out_db_lists_a_bench_move_into_a_bridged_position() {
        // Q の bench 4i4h の行き先 A は元データに無く、ROOT の main 5i4h の行き先として補った局面。
        const Q: &str = "4k4/9/9/9/9/9/9/9/5K3 b -";
        const Y: &str = "5k3/9/9/9/9/9/9/5K3/9 b -";
        let text = master(&[
            (ROOT, "5i4h", "main", "100"),
            (Q, "4i4h", "bench", ""),
            (Y, "4h3h", "main", "-300"),
        ]);
        let dir = tempfile::tempdir().unwrap();
        let mut args = test_args(dir.path());
        std::fs::write(&args.master, &text).unwrap();
        (args.with_bench, args.with_joins, args.bridge_replies) = (true, true, true);
        (args.draw_value_black, args.draw_value_white) = (-70, 70);
        args.out_db = Some(dir.path().join("audit.db"));
        let db_path = args.out_db.clone().unwrap();
        run(args).unwrap();
        let values = db_values(&db_path);
        // 補った A の値 (A の 5a4a で Y に着く 300) の符号を反転した値。
        assert_eq!(values[Q], [("4i4h".to_owned(), -300)]);
    }

    #[test]
    fn out_db_lists_a_tied_bench_move_with_the_tie_correction() {
        // ROOT の main 5i4h と bench 5i6h は同じ値 200 で、bench の方が出口まで 1 手長い。
        const X: &str = "4k4/9/9/9/9/9/9/3K5/9 w -";
        const X2: &str = "9/4k4/9/9/9/9/9/3K5/9 b -";
        let text = master(&[
            (ROOT, "5i4h", "main", ""),
            (ROOT, "5i6h", "bench", ""),
            (A, "5a5b", "main", "-200"),
            (X, "5a5b", "main", ""),
            (X2, "6h5h", "main", "200"),
        ]);
        let dir = tempfile::tempdir().unwrap();
        let mut args = test_args(dir.path());
        std::fs::write(&args.master, &text).unwrap();
        (args.with_bench, args.with_joins) = (true, true);
        args.out_db = Some(dir.path().join("audit.db"));
        let db_path = args.out_db.clone().unwrap();
        run(args).unwrap();
        assert_eq!(db_values(&db_path)[ROOT], [("5i4h".to_owned(), 200), ("5i6h".to_owned(), 199)]);
    }

    #[test]
    fn out_db_lists_a_bench_move_that_closes_a_cycle_with_the_draw_value() {
        // B の bench 4h5i は C に合流し、C の main 5b5a で ROOT に戻る。千日手 (先手 -70) が B の main より良い。
        const C: &str = "9/4k4/9/9/9/9/9/9/4K4 w -";
        let text = master(&[
            (ROOT, "5i4h", "main", ""),
            (A, "5a5b", "main", ""),
            (B, "4h3h", "main", "-500"),
            (B, "4h5i", "bench", ""),
            (C, "5b5a", "main", ""),
        ]);
        let dir = tempfile::tempdir().unwrap();
        let mut args = test_args(dir.path());
        std::fs::write(&args.master, &text).unwrap();
        (args.with_bench, args.with_joins) = (true, true);
        (args.draw_value_black, args.draw_value_white) = (-70, 70);
        args.out_db = Some(dir.path().join("audit.db"));
        let db_path = args.out_db.clone().unwrap();
        run(args).unwrap();
        let values = db_values(&db_path);
        assert!(values[B].contains(&("4h5i".to_owned(), -70)), "{:?}", values[B]);
    }

    #[test]
    fn out_db_lists_two_unread_bench_moves_of_one_position_after_main() {
        const X: &str = "4k4/9/9/9/9/9/9/3K5/9 w -";
        const Z: &str = "4k4/9/9/9/9/9/9/9/5K3 w -";
        let text = master(&[
            (ROOT, "5i4h", "main", ""),
            (ROOT, "5i6h", "bench", ""),
            (ROOT, "5i4i", "bench", ""),
            (A, "5a5b", "main", "100"),
            (X, "5a5b", "main", "-500"),
            (Z, "5a5b", "main", "-100"),
        ]);
        let dir = tempfile::tempdir().unwrap();
        let mut args = test_args(dir.path());
        std::fs::write(&args.master, &text).unwrap();
        (args.with_bench, args.with_joins) = (true, true);
        args.out_db = Some(dir.path().join("audit.db"));
        let db_path = args.out_db.clone().unwrap();
        run(args).unwrap();
        let db = std::fs::read_to_string(&db_path).unwrap();
        let root: Vec<_> = db
            .split("sfen ")
            .find(|block| block.starts_with(ROOT))
            .unwrap()
            .lines()
            .skip(1)
            .collect();
        assert_eq!(
            root,
            [
                "5i4h none -100 2 2",
                "5i4i none 100 2 1",
                "5i6h none 500 2 1"
            ]
        );
    }

    #[test]
    fn out_db_keeps_applied_master_and_table_bytes_and_lists_added_joins_from_the_next_audit() {
        // ROOT の 5i6h は元データに無い合流手で、値が main より悪いので bench として足す。
        const X: &str = "4k4/9/9/9/9/9/9/3K5/9 w -";
        let text = master(&[
            (ROOT, "5i4h", "main", ""),
            (A, "5a5b", "main", "100"),
            (X, "5a5b", "main", "900"),
        ]);
        let mut outputs = Vec::new();
        for out_db in [false, true] {
            let dir = tempfile::tempdir().unwrap();
            let mut args = test_args(dir.path());
            std::fs::write(&args.master, &text).unwrap();
            (args.with_bench, args.with_joins, args.revive_bench, args.apply) =
                (true, true, true, true);
            args.since = Some("t".into());
            args.out_db = out_db.then(|| dir.path().join("audit.db"));
            let (master_path, table) = (args.master.clone(), args.table.clone());
            run(args).unwrap();
            let applied = std::fs::read_to_string(&master_path).unwrap();
            assert!(applied.contains("5i6h\tbench"), "{applied}");
            outputs.push((applied, std::fs::read(table).unwrap()));
            if out_db {
                let db_path = dir.path().join("audit.db");
                assert!(!db_values(&db_path)[ROOT].iter().any(|(mv, _)| mv == "5i6h"));
                let mut args = test_args(dir.path());
                (args.with_bench, args.with_joins) = (true, true);
                args.out_db = Some(db_path.clone());
                run(args).unwrap();
                assert!(db_values(&db_path)[ROOT].contains(&("5i6h".to_owned(), -900)));
            }
        }
        assert_eq!(outputs[0], outputs[1]);
    }

    /// `text` を元データにして audit を走らせ、`--out-db` の表の全文を返す。
    fn out_db_text(text: &str, set: impl FnOnce(&mut AuditArgs)) -> String {
        let dir = tempfile::tempdir().unwrap();
        let mut args = test_args(dir.path());
        std::fs::write(&args.master, text).unwrap();
        (args.with_bench, args.with_joins) = (true, true);
        args.since = Some("t".into());
        args.out_db = Some(dir.path().join("audit.db"));
        let db_path = args.out_db.clone().unwrap();
        set(&mut args);
        run(args).unwrap();
        std::fs::read_to_string(db_path).unwrap()
    }

    #[test]
    fn out_db_writes_the_expected_table_for_unread_bench_moves() {
        let db = out_db_text(&unread_bench_fixture("-500"), |_| {});
        // 既存の行 (depth・回数・並び) と足した行の全文。
        assert_eq!(
            db,
            concat!(
                "#YANEURAOU-DB2016 1.00\n",
                "sfen 4k4/9/9/9/9/9/9/3K5/9 w - 1\n",
                "5a5b none -500 1 2\n",
                "sfen 4k4/9/9/9/9/9/9/5K3/9 w - 1\n",
                "5a5b none -200 2 2\n",
                "5a4a none 300 2 1\n",
                "sfen 4k4/9/9/9/9/9/9/9/3K5 b - 1\n",
                "6i6h none 500 2 1\n",
                "sfen 4k4/9/9/9/9/9/9/9/4K4 b - 1\n",
                "5i4h none -300 2 2\n",
                "5i6h none 500 2 1\n",
                "sfen 5k3/9/9/9/9/9/9/5K3/9 b - 1\n",
                "4h3h none -300 1 2\n",
                "sfen 9/4k4/9/9/9/9/9/5K3/9 b - 1\n",
                "4h3h none 200 1 2\n",
            )
        );
        // 同じ入力では表全体が同じ。
        assert_eq!(out_db_text(&unread_bench_fixture("-500"), |_| {}), db);
    }

    #[test]
    fn unread_bench_is_read_only_when_it_can_enter_the_graph() {
        let dir = tempfile::tempdir().unwrap();
        for (with_bench, fill, expected) in [
            (false, Fill::Off, false),
            (true, Fill::Off, true),
            (false, Fill::Unread, true),
            (false, Fill::Bridge, true),
        ] {
            let mut args = test_args(dir.path());
            args.with_bench = with_bench;
            assert_eq!(unread_bench_enters_graph(&args, fill), expected, "{with_bench} {fill:?}");
        }
    }

    #[test]
    fn out_db_sorts_unread_bench_moves_of_a_master_out_of_key_order() {
        // 行の並びを逆にした元データでも、表は局面キーの順で同じになる。
        let text = unread_bench_fixture("-500");
        let mut lines: Vec<_> = text.lines().collect();
        lines[1..].reverse();
        let reversed = lines.join("\n") + "\n";
        for apply in [false, true] {
            let set = |args: &mut AuditArgs| args.apply = apply;
            assert_eq!(out_db_text(&reversed, set), out_db_text(&text, set), "{apply}");
        }
    }

    #[test]
    fn unread_bench_values_spill_many_moves_through_the_external_sort() {
        // 外部ソートが塊をディスクに書く数を超える手を渡しても、局面キーと手の順に全部出る。
        let text = unread_bench_fixture("-500");
        let rows = parse_master(&text).unwrap();
        let positions =
            positions_from_rows(rows.iter().enumerate().map(|(i, row)| Ok((i + 2, row)))).unwrap();
        let bench = bench_and_record_moves(&rows).unwrap();
        let (_, _, book) = audit_select(
            &positions,
            DrawValues::both(0),
            Select {
                line: 1,
                rule: SwitchRule::Line,
                deep_plies: None,
                deep_freq: None,
            },
            Fill::Off,
            Opponent {
                records: Some(&bench),
                joins: None,
                both_sides: true,
            },
        )
        .unwrap();
        let unread: Vec<_> = rows
            .iter()
            .filter(|r| r.get("role") == "bench" && r.get("evals").is_empty())
            .collect();
        let many = (0..3000).flat_map(|_| unread.iter().rev().map(|&r| Ok(r.clone())));
        let mut sorted = unread_bench_values(many, &book).unwrap();
        let mut keys = Vec::new();
        while let Some(record) = read_record(&mut sorted).unwrap() {
            keys.push(record.key);
        }
        assert_eq!(keys.len(), 3 * 3000);
        assert!(keys.is_sorted());
    }

    #[test]
    fn out_db_skips_unread_bench_moves_with_trailing_characters() {
        for bad in ["5i4hx", "5i4h ", "5i4h+"] {
            let text = master(&[
                (ROOT, "5i4h", "main", ""),
                (ROOT, bad, "bench", ""),
                (A, "5a5b", "main", "100"),
            ]);
            for with_bench in [false, true] {
                let db = out_db_text(&text, |args| {
                    (args.with_bench, args.with_joins) = (with_bench, with_bench);
                });
                assert_eq!(db_values_text(&db)[ROOT], [("5i4h".to_owned(), -100)], "{bad}");
            }
        }
    }

    /// [`db_values`] と同じ形を表の全文から作る。
    fn db_values_text(text: &str) -> BTreeMap<String, Vec<(String, i32)>> {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("audit.db");
        std::fs::write(&path, text).unwrap();
        db_values(&path)
    }

    #[test]
    fn out_db_skips_an_unread_bench_move_whose_value_is_only_at_the_flipped_position() {
        // ROOT の bench 5i6h の行き先 X は元データに無く、X を先後反転した局面にだけ値がある。
        const X: &str = "4k4/9/9/9/9/9/9/3K5/9 w -";
        let flipped = rshogi_book::flipped_key(&format!("{X} 1")).unwrap();
        let flipped = strip_ply(&flipped);
        let text = master(&[
            (ROOT, "5i4h", "main", ""),
            (ROOT, "5i6h", "bench", ""),
            (A, "5a5b", "main", "100"),
            (flipped, "5i4h", "main", "300"),
        ]);
        for fill in [false, true] {
            let db = out_db_text(&text, |args| args.fill_replies = fill);
            assert_eq!(db_values_text(&db)[ROOT], [("5i4h".to_owned(), -100)], "{fill}");
        }
    }

    #[test]
    fn out_db_gives_promotion_and_non_promotion_their_own_values() {
        const ROOT2: &str = "4k4/9/9/4S4/9/9/9/9/4K4 b -";
        const P1: &str = "4k4/9/4S4/9/9/9/9/9/4K4 w -";
        const P2: &str = "4k4/9/4+S4/9/9/9/9/9/4K4 w -";
        let text = master(&[
            (ROOT2, "5i4h", "main", "0"),
            (ROOT2, "5d5c", "bench", ""),
            (ROOT2, "5d5c+", "bench", ""),
            (P1, "5a4a", "main", "100"),
            (P2, "5a4a", "main", "-200"),
        ]);
        let db = out_db_text(&text, |_| {});
        let values = &db_values_text(&db)[ROOT2];
        assert!(values.contains(&("5d5c".to_owned(), -100)), "{values:?}");
        assert!(values.contains(&("5d5c+".to_owned(), 200)), "{values:?}");
    }

    #[test]
    fn out_db_gives_depth_1_when_the_kept_read_of_a_bridged_destination_is_best() {
        // 補った A では、着く main 5i4h の読みの値 (A からは -100) が応手 5a4a (-300) より良いので 1 位になる。
        const Q: &str = "4k4/9/9/9/9/9/9/9/5K3 b -";
        const Y: &str = "5k3/9/9/9/9/9/9/5K3/9 b -";
        let text = master(&[
            (ROOT, "5i4h", "main", "100"),
            (Q, "4i4h", "bench", ""),
            (Y, "4h3h", "main", "300"),
        ]);
        let db = out_db_text(&text, |args| args.bridge_replies = true);
        assert!(db.contains(&format!("sfen {Q} 1\n4i4h none 100 1 1\n")), "{db}");
    }

    #[test]
    fn out_db_follows_the_role_at_propagation_for_records_revived_as_bench() {
        const X: &str = "4k4/9/9/9/9/9/9/3K5/9 w -";
        let text = master(&[
            (ROOT, "5i4h", "main", ""),
            (ROOT, "5i6h", "record", ""),
            (A, "5a5b", "main", "100"),
            (X, "5a5b", "main", "900"),
        ]);
        for revive in [false, true] {
            let db = out_db_text(&text, |args| {
                (args.revive_bench, args.apply) = (revive, revive);
            });
            let listed = db_values_text(&db)[ROOT].iter().any(|(mv, _)| mv == "5i6h");
            // --revive-bench は伝播の前に record を bench にするので、その実行の表に載る。
            assert_eq!(listed, revive, "{db}");
        }
    }

    #[test]
    fn out_db_lists_each_move_once_with_demote_alts_and_revive_bench() {
        let db = out_db_text(&unread_bench_fixture("-500"), |args| {
            (args.demote_alts, args.revive_bench, args.apply) = (true, true, true);
        });
        for (key, moves) in db_values_text(&db) {
            let unique: BTreeSet<_> = moves.iter().map(|(mv, _)| mv).collect();
            assert_eq!(unique.len(), moves.len(), "{key}: {moves:?}");
        }
    }

    #[test]
    fn out_db_lists_unread_bench_with_with_bench_alone_but_not_empty_records_or_read_bench() {
        let db = out_db_text(&unread_bench_fixture("-500"), |args| args.with_joins = false);
        assert!(db_values_text(&db)[ROOT].contains(&("5i6h".to_owned(), 500)));
        // 空の record と読みの値のある bench はどちらもグラフに入るが、載せない。
        let text = unread_bench_fixture("-500").replace("5i6h\tbench", "5i6h\trecord");
        let values = db_values_text(&out_db_text(&text, |_| {}));
        assert!(!values[ROOT].iter().any(|(mv, _)| mv == "5i6h" || mv == "5i6i"), "{values:?}");
    }

    #[test]
    fn unread_bench_moves_only_add_rows_to_the_out_db() {
        let text = unread_bench_fixture("-500");
        let rows = parse_master(&text).unwrap();
        let positions =
            positions_from_rows(rows.iter().enumerate().map(|(i, row)| Ok((i + 2, row)))).unwrap();
        let bench = bench_and_record_moves(&rows).unwrap();
        let (_, _, book) = audit_select(
            &positions,
            DrawValues::both(0),
            Select {
                line: 1,
                rule: SwitchRule::Line,
                deep_plies: None,
                deep_freq: None,
            },
            Fill::Off,
            Opponent {
                records: Some(&bench),
                joins: None,
                both_sides: true,
            },
        )
        .unwrap();
        let dir = tempfile::tempdir().unwrap();
        let (with, without) = (dir.path().join("with.db"), dir.path().join("without.db"));
        let values = unread_bench_values(rows.iter().cloned().map(Ok), &book).unwrap();
        write_audited_db(&with, &positions.0, &book, values).unwrap();
        write_audited_db(&without, &positions.0, &book, std::io::empty()).unwrap();
        let mut unread = BTreeMap::<String, Vec<String>>::new();
        for row in rows.iter().filter(|r| r.get("role") == "bench" && r.get("evals").is_empty()) {
            unread
                .entry(row.get("key").to_owned())
                .or_default()
                .push(row.get("move").to_owned());
        }
        // 足した行と、足した行だけの局面を除くと、既存の行は全列・並びとも同じ。
        let (with, without) = (
            std::fs::read_to_string(with).unwrap(),
            std::fs::read_to_string(without).unwrap(),
        );
        let mut kept = String::new();
        let mut key = String::new();
        let mut added = 0;
        for line in with.lines() {
            if let Some(sfen) = line.strip_prefix("sfen ") {
                key = strip_ply(sfen).to_owned();
            }
            let unread_move = line.split(' ').next().is_some_and(|mv| {
                unread.get(&key).is_some_and(|moves| moves.iter().any(|m| m == mv))
            });
            added += usize::from(unread_move);
            if !positions.0.contains_key(&key) && !line.starts_with('#') || unread_move {
                continue;
            }
            kept.push_str(line);
            kept.push('\n');
        }
        assert_eq!(kept, without);
        assert_eq!(added, 3);
    }

    #[test]
    fn out_db_lists_an_alt_joining_move_once_and_keeps_master_and_table_bytes() {
        let dir = tempfile::tempdir().unwrap();
        let text = unread_bench_fixture("-500").replace("5i6h\tbench", "5i6h\talt");
        let mut outputs = Vec::new();
        for out_db in [false, true] {
            let mut args = test_args(dir.path());
            std::fs::write(&args.master, &text).unwrap();
            (args.with_bench, args.with_joins) = (true, true);
            args.out_db = out_db.then(|| dir.path().join("audit.db"));
            let table = args.table.clone();
            run(args).unwrap();
            outputs.push((
                std::fs::read(dir.path().join("moves.tsv")).unwrap(),
                std::fs::read(table).unwrap(),
            ));
        }
        assert_eq!(outputs[0], outputs[1]);
        assert_eq!(outputs[0].0, text.as_bytes());
        let values = db_values(&dir.path().join("audit.db"));
        let listed: Vec<_> = values[ROOT].iter().filter(|(mv, _)| mv == "5i6h").collect();
        assert_eq!(listed, [&("5i6h".to_owned(), 500)]);
    }

    #[test]
    fn with_bench_solves_one_graph_and_revives_the_better_bench() {
        let dir = tempfile::tempdir().unwrap();
        // B の bench 4h3g は先の局面から先手 900 で、main 4h5h (-200) より良い。
        let text = opponent_record_fixture("400").replace("\trecord\t", "\tbench\t");
        let mut args = test_args(dir.path());
        std::fs::write(&args.master, &text).unwrap();
        (args.with_bench, args.revive_bench, args.apply) = (true, true, true);
        args.since = Some("t".into());
        let master_path = args.master.clone();
        run(args).unwrap();
        let rows = parse_master(&std::fs::read_to_string(&master_path).unwrap()).unwrap();
        let bench = rows.iter().find(|r| r.get("key") == B && r.get("move") == "4h3g").unwrap();
        // 値が -150 (bad-eval) 以下の main より良いので、差や値によらず戻し、同じ実行で main に選び直す。
        assert_eq!(bench.get("role"), "main");

        let mut args = test_args(dir.path());
        args.with_bench = true;
        args.out_db = Some(dir.path().join("audit.db"));
        let db_path = args.out_db.clone().unwrap();
        run(args).unwrap();
        let values = db_values(&db_path);
        let parent = values[A].iter().find(|(mv, _)| mv == "5a5b").unwrap().1;
        let child_best = values[B].iter().map(|(_, v)| *v).max().unwrap();
        assert_eq!((parent, child_best), (-900, 900));
    }

    #[test]
    fn with_joins_adds_a_better_joining_move_and_makes_it_main() {
        // ROOT の 5i6h は元データに無いが、行き先 X は元データの局面 (先手 500)。5i4h の先は先手 -100。
        const X: &str = "4k4/9/9/9/9/9/9/3K5/9 w -";
        let text = master(&[
            (ROOT, "5i4h", "main", ""),
            (A, "5a5b", "main", "100"),
            (X, "5a5b", "main", "-500"),
        ]);
        for with_joins in [false, true] {
            let dir = tempfile::tempdir().unwrap();
            let mut args = test_args(dir.path());
            std::fs::write(&args.master, &text).unwrap();
            (args.with_bench, args.with_joins, args.revive_bench, args.apply) =
                (with_joins, with_joins, true, true);
            args.since = Some("t".into());
            args.out_db = Some(dir.path().join("audit.db"));
            let (master_path, db_path) = (args.master.clone(), args.out_db.clone().unwrap());
            run(args).unwrap();
            let rows = parse_master(&std::fs::read_to_string(&master_path).unwrap()).unwrap();
            let joined: Vec<_> = rows
                .iter()
                .filter(|r| r.get("key") == ROOT && r.get("move") == "5i6h")
                .map(|r| (r.get("role"), r.get("source")))
                .collect();
            let root: Vec<_> = rows.iter().filter(|r| r.get("key") == ROOT).collect();
            if with_joins {
                // main より良いので、足した同じ実行で main に選び直す。
                assert_eq!(joined, [("main", "read")]);
                assert!(root.last().unwrap().get("move") == "5i6h");
            } else {
                assert!(joined.is_empty());
            }
            let values = db_values(&db_path);
            assert_eq!(values[ROOT], [("5i4h".to_owned(), -100)]);
            if with_joins {
                // 足した行は次の点検で ROOT の手になり、値は行き先 X の最善の符号を反転した値。
                let mut args = test_args(dir.path());
                (args.with_bench, args.with_joins) = (true, true);
                args.out_db = Some(db_path.clone());
                run(args).unwrap();
                let values = db_values(&db_path);
                assert!(values[ROOT].contains(&("5i6h".to_owned(), 500)));
                assert_eq!(values[X], [("5a5b".to_owned(), -500)]);
            }
        }
    }

    #[test]
    fn with_joins_adds_a_worse_joining_move_as_bench() {
        // ROOT の 5i6h の行き先 X は先手 -900 で、main の 5i4h (先手 -100) より大きく悪い。
        const X: &str = "4k4/9/9/9/9/9/9/3K5/9 w -";
        let text = master(&[
            (ROOT, "5i4h", "main", ""),
            (A, "5a5b", "main", "100"),
            (X, "5a5b", "main", "900"),
        ]);
        let dir = tempfile::tempdir().unwrap();
        let mut args = test_args(dir.path());
        std::fs::write(&args.master, &text).unwrap();
        (args.with_bench, args.with_joins, args.revive_bench, args.apply) =
            (true, true, true, true);
        args.since = Some("t".into());
        let master_path = args.master.clone();
        run(args).unwrap();
        let rows = parse_master(&std::fs::read_to_string(&master_path).unwrap()).unwrap();
        let joined: Vec<_> = rows
            .iter()
            .filter(|r| r.get("key") == ROOT && r.get("move") == "5i6h")
            .map(|r| (r.get("role"), r.get("source")))
            .collect();
        assert_eq!(joined, [("bench", "read")]);
    }

    #[test]
    fn with_joins_adds_a_move_that_closes_a_cycle_with_the_draw_value() {
        // B の 4h5i は C に合流し、C の main 5b5a で ROOT に戻るので、ROOT・A・B・C の循環を作る。
        // B の main 4h3h (先手 -500) より、千日手 (先手 -70) で終わる循環の方が良い。
        const C: &str = "9/4k4/9/9/9/9/9/9/4K4 w -";
        let text = master(&[
            (ROOT, "5i4h", "main", ""),
            (A, "5a5b", "main", ""),
            (B, "4h3h", "main", "-500"),
            (C, "5b5a", "main", ""),
        ]);
        let dir = tempfile::tempdir().unwrap();
        let mut args = test_args(dir.path());
        std::fs::write(&args.master, &text).unwrap();
        (args.with_bench, args.with_joins, args.revive_bench, args.apply) =
            (true, true, true, true);
        (args.draw_value_black, args.draw_value_white) = (-70, 70);
        args.since = Some("t".into());
        args.out_db = Some(dir.path().join("audit.db"));
        let (master_path, db_path) = (args.master.clone(), args.out_db.clone().unwrap());
        run(args).unwrap();
        let rows = parse_master(&std::fs::read_to_string(&master_path).unwrap()).unwrap();
        let joined: Vec<_> = rows
            .iter()
            .filter(|r| r.get("key") == B && r.get("move") == "4h5i")
            .map(|r| r.get("role"))
            .collect();
        assert_eq!(joined, ["main"]);
        let mut args = test_args(dir.path());
        (args.with_bench, args.with_joins) = (true, true);
        (args.draw_value_black, args.draw_value_white) = (-70, 70);
        args.out_db = Some(db_path.clone());
        run(args).unwrap();
        let values = db_values(&db_path);
        assert!(values[B].contains(&("4h5i".to_owned(), -70)), "{:?}", values[B]);
    }

    #[test]
    fn with_bench_uses_a_record_that_closes_a_cycle() {
        // C の record 5b5a は ROOT に戻る。後手は C で main 5b4b (後手 -500) より千日手 (先手 -70) を選べるので、
        // B から C へ合流する 4h5i の値は千日手の値になる。
        const C: &str = "9/4k4/9/9/9/9/9/9/4K4 w -";
        let text = master(&[
            (ROOT, "5i4h", "main", ""),
            (A, "5a5b", "main", ""),
            (B, "4h3h", "main", "-500"),
            (C, "5b4b", "main", "-500"),
            (C, "5b5a", "record", ""),
        ]);
        let dir = tempfile::tempdir().unwrap();
        let mut args = test_args(dir.path());
        std::fs::write(&args.master, &text).unwrap();
        (args.with_bench, args.with_joins) = (true, true);
        (args.draw_value_black, args.draw_value_white) = (-70, 70);
        args.out_db = Some(dir.path().join("audit.db"));
        let db_path = args.out_db.clone().unwrap();
        run(args).unwrap();
        let values = db_values(&db_path);
        assert!(values[C].contains(&("5b4b".to_owned(), -500)), "{:?}", values[C]);
        assert!(values[B].contains(&("4h3h".to_owned(), -500)), "{:?}", values[B]);
        let mut args = test_args(dir.path());
        std::fs::write(&args.master, &text).unwrap();
        (args.with_bench, args.with_joins, args.revive_bench, args.apply) =
            (true, true, true, true);
        (args.draw_value_black, args.draw_value_white) = (-70, 70);
        args.since = Some("t".into());
        args.out_db = Some(db_path.clone());
        run(args).unwrap();
        let mut args = test_args(dir.path());
        (args.with_bench, args.with_joins) = (true, true);
        (args.draw_value_black, args.draw_value_white) = (-70, 70);
        args.out_db = Some(db_path.clone());
        run(args).unwrap();
        let values = db_values(&db_path);
        assert!(values[B].contains(&("4h5i".to_owned(), -70)), "{:?}", values[B]);
    }

    #[test]
    fn with_bench_revives_a_record_only_position_by_value() {
        // A は record だけの局面。1 つのグラフでは record を bench にしてから戻すので、値の 1 位が main になる。
        let text = master(&[
            (ROOT, "5i4h", "main", ""),
            (A, "5a5b", "record", "100"),
            (A, "5a4a", "record", "-200"),
        ]);
        let dir = tempfile::tempdir().unwrap();
        let mut args = test_args(dir.path());
        std::fs::write(&args.master, &text).unwrap();
        (args.with_bench, args.revive_bench, args.apply) = (true, true, true);
        args.since = Some("t".into());
        let master_path = args.master.clone();
        run(args).unwrap();
        let rows = parse_master(&std::fs::read_to_string(&master_path).unwrap()).unwrap();
        let role = |mv: &str| {
            rows.iter()
                .find(|r| r.get("key") == A && r.get("move") == mv)
                .unwrap()
                .get("role")
                .to_owned()
        };
        assert_eq!(role("5a5b"), "main");
        assert_ne!(role("5a4a"), "record");
    }

    #[test]
    fn with_bench_replaces_a_main_without_a_value_by_the_valued_move() {
        // ROOT の main 5i6h は読みの値が無く行き先も無い。1 つのグラフでは ROOT の値を値の分かる手が決めるので、
        // その手が alt でも bench でも main にする (値の無い main のままだと書き出しで定跡を出る)。
        for role in ["alt", "bench"] {
            let text = master(&[
                (ROOT, "5i6h", "main", ""),
                (ROOT, "5i4h", role, ""),
                (A, "5a5b", "main", "100"),
            ]);
            let dir = tempfile::tempdir().unwrap();
            let mut args = test_args(dir.path());
            std::fs::write(&args.master, &text).unwrap();
            (args.with_bench, args.revive_bench, args.apply) = (true, true, true);
            args.since = Some("t".into());
            args.switch_rule = SwitchRule::Propagated;
            let master_path = args.master.clone();
            run(args).unwrap();
            let rows = parse_master(&std::fs::read_to_string(&master_path).unwrap()).unwrap();
            let role_of = |mv: &str| {
                rows.iter()
                    .find(|r| r.get("key") == ROOT && r.get("move") == mv)
                    .unwrap()
                    .get("role")
                    .to_owned()
            };
            assert_eq!(role_of("5i4h"), "main", "{role}");
            assert_eq!(role_of("5i6h"), "alt", "{role}");
        }
    }

    #[test]
    fn with_bench_makes_a_better_direct_bench_main_when_main_has_no_value() {
        // ROOT の main 5i6h は値が無く、alt 5i4i と bench 5i5h はどちらも直接の読みで 5i5h が良い。局面の値は 5i5h が
        // 決めるので、1 回目で 5i4i を main にした後も、選び直しで 5i5h を main にする。
        let text = master(&[
            (ROOT, "5i6h", "main", ""),
            (ROOT, "5i4i", "alt", "100"),
            (ROOT, "5i5h", "bench", "500"),
        ]);
        let dir = tempfile::tempdir().unwrap();
        let mut args = test_args(dir.path());
        std::fs::write(&args.master, &text).unwrap();
        (args.with_bench, args.revive_bench, args.apply) = (true, true, true);
        args.since = Some("t".into());
        args.switch_rule = SwitchRule::Propagated;
        let master_path = args.master.clone();
        run(args).unwrap();
        let rows = parse_master(&std::fs::read_to_string(&master_path).unwrap()).unwrap();
        let main = rows.iter().find(|r| r.get("key") == ROOT && r.get("role") == "main").unwrap();
        assert_eq!(main.get("move"), "5i5h");
    }

    #[test]
    fn with_bench_and_line_rule_keeps_bench_at_a_main_without_a_value() {
        let text = master(&[
            (ROOT, "5i6h", "main", ""),
            (ROOT, "5i4h", "bench", ""),
            (A, "5a5b", "main", "100"),
        ]);
        let dir = tempfile::tempdir().unwrap();
        let mut args = test_args(dir.path());
        std::fs::write(&args.master, &text).unwrap();
        (args.with_bench, args.revive_bench, args.apply) = (true, true, true);
        args.since = Some("t".into());
        let master_path = args.master.clone();
        run(args).unwrap();
        let rows = parse_master(&std::fs::read_to_string(&master_path).unwrap()).unwrap();
        let role = rows
            .iter()
            .find(|r| r.get("key") == ROOT && r.get("move") == "5i4h")
            .unwrap()
            .get("role");
        assert_eq!(role, "bench");
    }

    #[test]
    fn without_bench_keeps_a_main_without_a_value() {
        let text = master(&[
            (ROOT, "5i6h", "main", ""),
            (ROOT, "5i4h", "alt", ""),
            (A, "5a5b", "main", "100"),
        ]);
        let dir = tempfile::tempdir().unwrap();
        let mut args = test_args(dir.path());
        std::fs::write(&args.master, &text).unwrap();
        (args.revive_bench, args.apply) = (true, true);
        args.since = Some("t".into());
        args.switch_rule = SwitchRule::Propagated;
        let master_path = args.master.clone();
        run(args).unwrap();
        let rows = parse_master(&std::fs::read_to_string(&master_path).unwrap()).unwrap();
        let main = rows.iter().find(|r| r.get("key") == ROOT && r.get("role") == "main").unwrap();
        assert_eq!(main.get("move"), "5i6h");
    }

    #[test]
    fn with_bench_switches_a_tie_to_the_move_the_propagation_keeps() {
        // ROOT の main 5i4h と alt 5i6h はどちらも先手 +100。5i6h の方が出口まで短いので、伝播は 5i6h を残して
        // 5i4h を -1 する。1 つのグラフでは同値でも伝播が残した手を main にする。
        const X: &str = "4k4/9/9/9/9/9/9/3K5/9 w -";
        let text = master(&[
            (ROOT, "5i4h", "main", ""),
            (ROOT, "5i6h", "alt", ""),
            (A, "5a5b", "main", ""),
            (B, "4h3h", "main", "100"),
            (X, "5a5b", "main", "-100"),
        ]);
        for with_bench in [false, true] {
            let dir = tempfile::tempdir().unwrap();
            let mut args = test_args(dir.path());
            std::fs::write(&args.master, &text).unwrap();
            (args.switch_rule, args.line, args.apply) = (SwitchRule::Propagated, 1, true);
            args.with_bench = with_bench;
            args.since = Some("t".into());
            let master_path = args.master.clone();
            run(args).unwrap();
            let rows = parse_master(&std::fs::read_to_string(&master_path).unwrap()).unwrap();
            let main = rows
                .iter()
                .find(|r| r.get("key") == ROOT && r.get("role") == "main")
                .unwrap()
                .get("move")
                .to_owned();
            assert_eq!(main, if with_bench { "5i6h" } else { "5i4h" }, "{with_bench}");
        }
    }

    /// `--apply` で 2 回点検し、1 回目と 2 回目の後の元データを返す。
    fn apply_twice(text: &str, set: impl Fn(&mut AuditArgs)) -> [String; 2] {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("moves.tsv");
        std::fs::write(&path, text).unwrap();
        [(); 2].map(|_| {
            let mut args = test_args(dir.path());
            args.apply = true;
            args.since = Some("t".into());
            set(&mut args);
            run(args).unwrap();
            std::fs::read_to_string(&path).unwrap()
        })
    }

    #[test]
    fn demote_alts_settles_a_main_replaced_by_a_joining_move_in_one_run() {
        // ROOT の合流手 5i6h (500) が main になり、元の main 5i4h (-100) との差 600 は demote-line 以上。
        const X: &str = "4k4/9/9/9/9/9/9/3K5/9 w -";
        let text = master(&[
            (ROOT, "5i4h", "main", ""),
            (A, "5a5b", "main", "100"),
            (X, "5a5b", "main", "-500"),
        ]);
        let [first, second] = apply_twice(&text, |args| {
            (args.with_bench, args.with_joins, args.revive_bench, args.demote_alts) =
                (true, true, true, true);
        });
        assert_eq!(first, second);
        let rows = parse_master(&first).unwrap();
        let role = |mv: &str| {
            rows.iter()
                .find(|r| r.get("key") == ROOT && r.get("move") == mv)
                .unwrap()
                .get("role")
        };
        assert_eq!((role("5i6h"), role("5i4h")), ("main", "bench"));
    }

    #[test]
    fn demote_alts_judges_joining_moves_against_the_main_chosen_after_them() {
        // 合流手 5i6h (500) と 5i5h (300) はどちらも元の main 5i4h (-100) より良いので alt で足すが、
        // 5i6h を main に選び直すと 5i5h との差 200 は demote-line 以上になる。
        const X: &str = "4k4/9/9/9/9/9/9/3K5/9 w -";
        const Y: &str = "4k4/9/9/9/9/9/9/4K4/9 w -";
        let text = master(&[
            (ROOT, "5i4h", "main", ""),
            (A, "5a5b", "main", "100"),
            (X, "5a5b", "main", "-500"),
            (Y, "5a5b", "main", "-300"),
        ]);
        let [first, second] = apply_twice(&text, |args| {
            (args.with_bench, args.with_joins, args.revive_bench, args.demote_alts) =
                (true, true, true, true);
        });
        assert_eq!(first, second);
        let roles: BTreeMap<_, _> = parse_master(&first)
            .unwrap()
            .iter()
            .filter(|r| r.get("key") == ROOT)
            .map(|r| (r.get("move").to_owned(), r.get("role").to_owned()))
            .collect();
        assert_eq!(roles["5i6h"], "main");
        assert_eq!((roles["5i5h"].as_str(), roles["5i4h"].as_str()), ("bench", "bench"));
    }

    #[test]
    fn demote_alts_uses_a_direct_main_chosen_in_the_same_run_as_the_reference() {
        // 値の無い main 5i6i を直接の読みの 1 位 5i5h (500) に替えると、alt 5i4i (100) との差 400 で降格する。
        let text = master(&[
            (ROOT, "5i6i", "main", ""),
            (ROOT, "5i4i", "alt", "100"),
            (ROOT, "5i5h", "alt", "500"),
        ]);
        let [first, second] = apply_twice(&text, |args| {
            (args.with_bench, args.demote_alts) = (true, true);
            args.switch_rule = SwitchRule::Propagated;
        });
        assert_eq!(first, second);
        let role = |mv: &str| {
            parse_master(&first)
                .unwrap()
                .iter()
                .find(|r| r.get("key") == ROOT && r.get("move") == mv)
                .unwrap()
                .get("role")
                .to_owned()
        };
        assert_eq!((role("5i5h"), role("5i4i")), ("main".to_owned(), "bench".to_owned()));
    }

    /// 書き出しの手順の switch の段と同じ指定。
    fn switch_stage_args(args: &mut AuditArgs) {
        args.switch_rule = SwitchRule::Propagated;
        (args.bridge_replies, args.replace_curated, args.demote_alts, args.revive_bench) =
            (true, true, true, true);
        (args.with_bench, args.with_joins, args.line) = (true, true, 1);
        (args.demote_line, args.bad_eval) = (100, -150);
        (args.draw_value_black, args.draw_value_white) = (-70, 70);
    }

    #[test]
    fn switch_stage_arguments_settle_in_one_run() {
        // 合流手 2 つ (500・300) が元の main (-100) を上回る。ROOT の bench 5i6i と A の alt 5a4a は直接の読み。
        const X: &str = "4k4/9/9/9/9/9/9/3K5/9 w -";
        const Y: &str = "4k4/9/9/9/9/9/9/4K4/9 w -";
        let text = master(&[
            (ROOT, "5i4h", "main", ""),
            (ROOT, "5i6i", "bench", "50"),
            (A, "5a5b", "main", ""),
            (A, "5a4a", "alt", "-300"),
            (B, "4h3h", "main", "100"),
            (X, "5a5b", "main", "-500"),
            (Y, "5a5b", "main", "-300"),
        ]);
        let [first, second] = apply_twice(&text, switch_stage_args);
        assert_ne!(first, text);
        assert_eq!(first, second);
    }

    #[test]
    fn switch_stage_arguments_settle_in_one_run_with_cycles_and_uneven_draw_values() {
        // B から C への合流手 4h5i と C の 5b5a (alt か record) で ROOT に戻る循環を作る。千日手の値が先後で違う場合も見る。
        const C: &str = "9/4k4/9/9/9/9/9/9/4K4 w -";
        for c_reply in ["alt", "record"] {
            let text = master(&[
                (ROOT, "5i4h", "main", ""),
                (A, "5a5b", "main", ""),
                (B, "4h3h", "main", "-500"),
                (B, "4h3i", "alt", "-90"),
                (C, "5b4b", "main", "-500"),
                (C, "5b5a", c_reply, ""),
            ]);
            for draw_white in [70, 0] {
                let [first, second] = apply_twice(&text, |args| {
                    switch_stage_args(args);
                    args.draw_value_white = draw_white;
                });
                assert_eq!(first, second, "{c_reply} {draw_white}");
            }
        }
    }

    #[test]
    fn a_bench_revived_and_demoted_in_one_run_keeps_both_notes_and_counts() {
        // bench 5i6h (500) と 5i5h (300) はどちらも main 5i4h (-100) より良いので戻すが、5i6h を main に選び直すと
        // 5i5h との差 200 は demote-line 以上になる。
        const X: &str = "4k4/9/9/9/9/9/9/3K5/9 w -";
        const Y: &str = "4k4/9/9/9/9/9/9/4K4/9 w -";
        let text = master(&[
            (ROOT, "5i4h", "main", ""),
            (ROOT, "5i6h", "bench", ""),
            (ROOT, "5i5h", "bench", ""),
            (A, "5a5b", "main", "100"),
            (X, "5a5b", "main", "-500"),
            (Y, "5a5b", "main", "-300"),
        ]);
        let dir = tempfile::tempdir().unwrap();
        let mut args = test_args(dir.path());
        std::fs::write(&args.master, &text).unwrap();
        (args.with_bench, args.revive_bench, args.demote_alts, args.apply) =
            (true, true, true, true);
        args.since = Some("t".into());
        let master_path = args.master.clone();
        let revivals = run_with_revivals(args).unwrap();
        assert_eq!(revivals.revived, [2, 0]);
        let rows = parse_master(&std::fs::read_to_string(&master_path).unwrap()).unwrap();
        let row =
            |mv: &str| rows.iter().find(|r| r.get("key") == ROOT && r.get("move") == mv).unwrap();
        assert_eq!(row("5i6h").get("role"), "main");
        assert_eq!(row("5i5h").get("role"), "bench");
        assert_eq!(
            row("5i5h").get("note"),
            "t: 値が戻ったので bench から alt (基準との差 -400 / 値 300 / demote-line 100 / bad-eval -150)。t: 伝播後の値が悪いので alt から bench (控え) (基準との差 200 / 値 300 / demote-line 100 / bad-eval -150)"
        );
        // 降格は元の main 5i4h と、戻した 5i5h の 2 手。
        let demoted = rows.iter().filter(|r| r.get("note").contains("alt から bench")).count();
        assert_eq!(demoted, 2);
    }

    #[test]
    fn with_joins_does_not_add_a_move_that_already_has_a_row() {
        const X: &str = "4k4/9/9/9/9/9/9/3K5/9 w -";
        for role in ["record", "bench"] {
            let text = master(&[
                (ROOT, "5i4h", "main", ""),
                (ROOT, "5i6h", role, ""),
                (A, "5a5b", "main", "100"),
                (X, "5a5b", "main", "-500"),
            ]);
            let dir = tempfile::tempdir().unwrap();
            let mut args = test_args(dir.path());
            std::fs::write(&args.master, &text).unwrap();
            (args.with_bench, args.with_joins, args.revive_bench, args.apply) =
                (true, true, true, true);
            args.since = Some("t".into());
            let master_path = args.master.clone();
            run(args).unwrap();
            let rows = parse_master(&std::fs::read_to_string(&master_path).unwrap()).unwrap();
            let roles: Vec<_> = rows
                .iter()
                .filter(|r| r.get("key") == ROOT && r.get("move") == "5i6h")
                .map(|r| r.get("role"))
                .collect();
            // record も 1 つのグラフでは bench にしてから値で戻し、main に選び直す。どちらも行は 1 つのまま。
            assert_eq!(roles, ["main"]);
        }
    }

    #[test]
    fn with_bench_keeps_a_bench_without_a_value_out_of_the_illegal_count() {
        let text = master(&[(A, "5a5b", "main", "100"), (A, "5a4b", "bench", "")]);
        let dir = tempfile::tempdir().unwrap();
        let mut args = test_args(dir.path());
        std::fs::write(&args.master, &text).unwrap();
        let rows = parse_master(&text).unwrap();
        let parsed = parse_master_rows(text.as_bytes()).unwrap();
        let bench = bench_and_record_moves(&rows).unwrap();
        let (_, summary, _) = audit_select(
            &parsed,
            DrawValues::default(),
            Select {
                line: 1,
                rule: SwitchRule::Line,
                deep_plies: None,
                deep_freq: None,
            },
            Fill::Off,
            Opponent {
                records: Some(&bench),
                joins: None,
                both_sides: true,
            },
        )
        .unwrap();
        assert_eq!(summary.illegal_moves, 0);
        args.with_bench = true;
        run(args).unwrap();
    }

    #[test]
    fn opponent_bench_is_propagated_only_with_the_option() {
        for (opp_bench, full) in [(false, true), (true, false), (true, true)] {
            let dir = tempfile::tempdir().unwrap();
            let mut args = test_args(dir.path());
            let text = opponent_record_fixture("400").replace("\trecord\t", "\tbench\t");
            std::fs::write(&args.master, &text).unwrap();
            args.opp_bench = opp_bench;
            args.apply = full;
            args.since = Some("確認".into());
            let master_path = args.master.clone();
            let table_path = args.table.clone();
            run(args).unwrap();
            let table = std::fs::read_to_string(table_path).unwrap();
            assert_eq!(table.contains("5a4a"), opp_bench);
            let rows = parse_master(&std::fs::read_to_string(master_path).unwrap()).unwrap();
            let bench: Vec<_> = rows
                .iter()
                .filter(|r| r.get("role") == "bench")
                .map(|r| r.get("move"))
                .collect();
            assert_eq!(bench, ["4h3g"]);
            let main = rows.iter().find(|r| r.get("key") == A && r.get("role") == "main").unwrap();
            assert_eq!(main.get("move"), if opp_bench && full { "5a4a" } else { "5a5b" });
        }
    }

    #[test]
    fn opponent_records_and_bench_are_used_together() {
        let text = master(&[
            (A, "5a5b", "main", "200"),
            (A, "5a4a", "alt", "-100"),
            (B, "4h5h", "main", "-200"),
            (B, "4h3g", "record", "400"),
            (B, "4h4g", "bench", "300"),
            ("9/4k4/9/9/9/9/6K2/9/9 w -", "5b6b", "main", "-900"),
        ]);
        let rows = parse_master(&text).unwrap();
        let positions = parse_master_rows(text.as_bytes()).unwrap();
        let index = positions.0.keys().position(|k| k == A).unwrap();
        // record 4h3g は先の局面から先手 900、bench 4h4g は読みの値の先手 300。
        let cases: [(&[&str], i32, usize); 3] = [
            (&["bench"], -300, 1),
            (&["record"], -900, 1),
            (&["record", "bench"], -900, 2),
        ];
        for (roles, value, used) in cases {
            let replies = opponent_replies(&rows, roles).unwrap();
            let (_, summary, book) = audit_with_records(
                &positions,
                DrawValues::both(0),
                1,
                Fill::Off,
                None,
                None,
                Some(&replies),
            )
            .unwrap();
            let moves =
                audited_moves(book.graph_for(A), A, &positions.0[A], &book.known[index]).unwrap();
            assert_eq!(moves[0].as_ref().unwrap().value, value, "{roles:?}");
            assert_eq!(
                (summary.opponent_record_moves, summary.opponent_record_positions),
                (used, Some(1)),
                "{roles:?}"
            );
        }
        let dir = tempfile::tempdir().unwrap();
        let mut args = test_args(dir.path());
        std::fs::write(&args.master, &text).unwrap();
        (args.opp_records, args.opp_bench) = (true, true);
        let table_path = args.table.clone();
        run(args).unwrap();
        let table = std::fs::read_to_string(table_path).unwrap();
        assert!(table.contains("5a4a") && table.contains("-900"));
    }

    #[test]
    fn expanded_bench_from_register_is_revived_below_the_demote_line_and_used_as_opponent_reply() {
        use crate::book_tree::register::{Node, NodeMove, Options, register};
        const P: &str = "4k4/9/9/9/9/9/9/9/4K4 w -";
        let node = Node {
            ply: "2".into(),
            remaining: 1,
            nodes: 1_000_000_000,
            moves: [("5a4a", -10), ("5a6a", -60), ("5a5b", -130)]
                .into_iter()
                .map(|(mv, value)| NodeMove {
                    app_human_ok: None,
                    mv: mv.into(),
                    value,
                    value_kind: "tree:1".into(),
                    cond: "unknown".into(),
                })
                .collect(),
            tree: 0,
        };
        let schema = Schema::default();
        let options = Options {
            since: "tag",
            note: "",
            alt_gap: 40,
            bench_expanded: true,
            bench_single: false,
            source: "read",
            lineage: "",
            schema: &schema,
            replace_curated: false,
            revive_bench: true,
            kept: None,
        };
        let (rows, _, _) =
            register(Vec::new(), &BTreeMap::from([(P.to_owned(), node)]), &options).unwrap();
        let roles = |rows: &[Row]| -> BTreeMap<String, String> {
            rows.iter()
                .map(|r| (r.get("move").to_owned(), r.get("role").to_owned()))
                .collect()
        };
        let pairs = |list: &[(&str, &str)]| -> BTreeMap<String, String> {
            list.iter().map(|(m, r)| ((*m).to_owned(), (*r).to_owned())).collect()
        };
        assert_eq!(roles(&rows), pairs(&[("5a4a", "main"), ("5a5b", "bench"), ("5a6a", "bench")]));

        let dir = tempfile::tempdir().unwrap();
        let mut args = test_args(dir.path());
        std::fs::write(&args.master, master_table::format_master(&rows)).unwrap();
        (args.demote_alts, args.revive_bench, args.opp_bench, args.apply) =
            (true, true, true, true);
        args.since = Some("確認".into());
        let path = args.master.clone();
        run(args).unwrap();
        // 差 50 の 5a6a は alt に戻り、差 120 の 5a5b は控えのまま相手 (先手) の伝播で後手の応手に使われる。
        let text = std::fs::read_to_string(path).unwrap();
        let rows = parse_master(&text).unwrap();
        assert_eq!(roles(&rows), pairs(&[("5a4a", "main"), ("5a6a", "alt"), ("5a5b", "bench")]));
        let positions = parse_master_rows(text.as_bytes()).unwrap();
        let replies = opponent_replies(&rows, &["bench"]).unwrap();
        let (_, summary, _) = audit_with_records(
            &positions,
            DrawValues::both(0),
            1,
            Fill::Off,
            None,
            None,
            Some(&replies),
        )
        .unwrap();
        assert_eq!(
            (summary.opponent_record_moves, summary.opponent_record_positions),
            (1, Some(1))
        );
    }

    #[test]
    fn summary_names_the_roles_used_as_opponent_replies() {
        let summary = AuditSummary {
            opponent_record_positions: Some(1),
            opponent_record_moves: 2,
            opponent_roles: "record・bench".into(),
            ..AuditSummary::default()
        };
        let text = format_summary(&summary, 40, DrawValues::both(0), None);
        assert!(text.contains("相手の手として使った record・bench 2 / 局面 1"));
    }

    #[test]
    fn opponent_records_do_not_use_own_records_or_unread_records() {
        for (role, eval) in [
            ("record", "400"),
            ("record", ""),
            ("bench", "400"),
            ("bench", ""),
        ] {
            let text = opponent_record_fixture(eval).replace("\trecord\t", &format!("\t{role}\t"));
            let rows = parse_master(&text).unwrap();
            let positions = parse_master_rows(text.as_bytes()).unwrap();
            let records = opponent_replies(&rows, &[role]).unwrap();
            let (findings, summary, book) = audit_with_records(
                &positions,
                DrawValues::both(0),
                1,
                Fill::Off,
                None,
                None,
                Some(&records),
            )
            .unwrap();
            let index = positions.0.keys().position(|k| k == B).unwrap();
            let moves =
                audited_moves(book.graph_for(B), B, &positions.0[B], &book.known[index]).unwrap();
            assert_eq!(moves.len(), 1);
            assert_eq!(moves[0].as_ref().unwrap().value, -200);
            assert_eq!(summary.opponent_record_positions, Some(usize::from(!eval.is_empty())));
            assert_eq!(findings.iter().any(|f| f.key == A), !eval.is_empty());
        }
    }

    #[test]
    fn opponent_records_demotion_and_revival_use_white_values() {
        for demote in [false, true] {
            for enabled in [false, true] {
                let dir = tempfile::tempdir().unwrap();
                let text = master(&[
                    (A, "5a4a", "main", "-100"),
                    (A, "5a5b", if demote { "alt" } else { "bench" }, "200"),
                    (B, "4h5h", "main", "-200"),
                    (B, "4h3g", "record", "900"),
                ]);
                let mut args = test_args(dir.path());
                std::fs::write(&args.master, text).unwrap();
                args.opp_records = enabled;
                args.demote_alts = demote;
                args.revive_bench = !demote;
                args.apply = true;
                args.line = 10000;
                args.since = Some("確認".into());
                let path = args.master.clone();
                run(args).unwrap();
                let rows = parse_master(&std::fs::read_to_string(path).unwrap()).unwrap();
                let candidate =
                    rows.iter().find(|r| r.get("key") == A && r.get("move") == "5a5b").unwrap();
                assert_eq!(candidate.get("role"), if enabled { "bench" } else { "alt" });
            }
        }
    }

    #[test]
    fn opponent_records_include_record_only_positions_and_both_sides() {
        let text = master(&[
            (ROOT, "5i4h", "main", "200"),
            (ROOT, "5i6h", "alt", "-100"),
            (A, "5a5b", "record", "900"),
            (A, "5a4a", "record", "800"),
            (B, "4h3g", "main", "-400"),
        ]);
        let positions = parse_master_rows(text.as_bytes()).unwrap();
        let records = opponent_replies(&parse_master(&text).unwrap(), &["record"]).unwrap();
        let (findings, summary, book) = audit_with_records(
            &positions,
            DrawValues::both(0),
            1,
            Fill::Off,
            None,
            None,
            Some(&records),
        )
        .unwrap();
        assert!(findings.iter().any(|f| f.key == ROOT && f.best.mv == "5i6h"));
        assert_eq!(summary.opponent_record_positions, Some(1));
        assert_eq!(book.known.len(), positions.0.len());
        assert!(!positions.0.contains_key(A));
    }

    #[test]
    fn opponent_records_skip_flipped_children_for_both_sides() {
        for flipped in [false, true] {
            for direct_record in [false, true] {
                let mut input = vec![
                    (ROOT, "5i4h", "main", "200"),
                    (A_FLIPPED, "5i5h", "main", "30"),
                    (A_FLIPPED, "5i6h", "record", "900"),
                    ("5k3/9/9/9/9/9/9/9/4K4 w -", "4a5a", "main", "100"),
                ];
                if direct_record {
                    input.push((A, "5a5b", "record", "800"));
                }
                let mut rows = parse_master(&master(&input)).unwrap();
                if flipped {
                    for row in &mut rows {
                        let key = rshogi_book::flipped_key(row.get("key")).unwrap();
                        row.set("key", strip_ply(&key).to_owned());
                        row.set("move", rshogi_book::flip_usi_move(row.get("move")).unwrap());
                    }
                }
                let key = rows[0].get("key");
                let positions = parse_master_rows(format_master(&rows).as_bytes()).unwrap();
                let records = opponent_replies(&rows, &["record"]).unwrap();
                let (_, _, book) = audit_with_records(
                    &positions,
                    DrawValues::both(0),
                    1,
                    Fill::Off,
                    None,
                    None,
                    Some(&records),
                )
                .unwrap();
                let graph = book.graph_for(key);
                assert!(graph.options.skip_flipped_children);
                let value = graph.moves(graph.find(key).unwrap()).next().unwrap();
                assert_eq!(value.new, if direct_record { -800 } else { 200 });
                assert_eq!(value.edge.is_some(), direct_record);
                let parent = rows[3].get("key");
                let graph = book.graph_for(parent);
                let value = graph.moves(graph.find(parent).unwrap()).next().unwrap();
                assert_eq!(value.new, -200);
                assert!(value.edge.is_some());
            }
        }
    }

    #[test]
    fn opponent_records_summary_separates_used_records_from_exclusions_and_illegal_moves() {
        let text = master(&[
            (ROOT, "1a1b", "main", "0"),
            (ROOT, "5i6h", "alt", "0"),
            (ROOT, "5i5h", "bench", "0"),
            (ROOT, "5i4h", "record", "10"),
            (ROOT, "5i6i", "record", "40"),
            (ROOT, "5i4i", "record", ""),
            (ROOT, "1b1c", "record", "20"),
            (A, "5a5b", "record", "900"),
            (A, "5a4a", "record", "800"),
            (A, "5a6a", "record", ""),
            (A, "1a1b", "record", "30"),
        ]);
        let positions = parse_master_rows(text.as_bytes()).unwrap();
        let records = opponent_replies(&parse_master(&text).unwrap(), &["record"]).unwrap();
        let (_, summary, _) = audit_with_records(
            &positions,
            DrawValues::both(0),
            1,
            Fill::Off,
            None,
            None,
            Some(&records),
        )
        .unwrap();
        assert_eq!(summary.moves, 2);
        assert_eq!(summary.illegal_moves, 1);
        assert_eq!(summary.records, 5);
        assert_eq!(summary.opponent_record_moves, 4);
        assert_eq!(summary.opponent_record_positions, Some(2));
        let text = format_summary(&summary, 1, DrawValues::both(0), None);
        assert!(text.contains("非合法手 1 / bench・record (除外) 5"));
        assert!(text.contains("相手の手として使った record 4 / 局面 2"));
    }

    #[test]
    fn audit_without_opponent_records_preserves_outputs() {
        const EXPECTED_SUMMARY: &str = "千日手の値: 先手 0 / 後手 0
局面: 4 (先手番 2 / 後手番 2)
手 (main・alt): 5 / 値の分かる手 5 / 非合法手 0 / bench・record (除外) 1
読みの値から伝播で変わった手: 0
読みの値が無く伝播で値が付いた手: 0
main・alt が 2 手以上の局面: 1 (先手番 0 / 後手番 1)
main が 1 位から 1〜0 負ける局面: 0 (先手番 0 / 後手番 0)
main が 1 位から 1 以上負ける局面: 0 (先手番 0 / 後手番 0)
main の値が分からない局面: 0 (先手番 0 / 後手番 0) / うち main・alt が 2 手以上: 0 (先手番 0 / 後手番 0) / 値の分かる手の 1 位を main の置換候補にした局面: 0 (先手番 0 / 後手番 0)
補った相手の手番の局面 (元データに無く、応手が元データの局面に着く): 0 / うち読みの値を残した局面: 0
循環 (自明でない強連結成分): 0 (最大 1 局面)
";
        const EXPECTED_TABLE: &str = "key\tply\tside\tsource\tmain\tmain_value\tmain_from\tmain_eval\tbest\tbest_value\tbest_from\tbest_eval\tgap\tmain_value_black\tbest_value_black\n";
        const EXPECTED_DB: &str = "#YANEURAOU-DB2016 1.00
sfen 4k4/9/9/9/9/9/9/5K3/9 w - 1
5a5b none 200 2 2
5a4a none -100 2 1
sfen 5k3/9/9/9/9/9/9/5K3/9 b - 1
4h3h none 100 1 2
sfen 9/4k4/9/9/9/9/6K2/9/9 w - 1
5b6b none -900 1 2
sfen 9/4k4/9/9/9/9/9/5K3/9 b - 1
4h5h none -200 1 2
";
        let text = opponent_record_fixture("400");
        let positions = parse_master_rows(text.as_bytes()).unwrap();
        let (findings, summary, _) =
            audit(&positions, DrawValues::both(0), 1, Fill::Off, None).unwrap();
        assert!(findings.is_empty());
        assert_eq!(format_summary(&summary, 1, DrawValues::both(0), None), EXPECTED_SUMMARY);
        for full in [false, true] {
            let dir = tempfile::tempdir().unwrap();
            let mut args = test_args(dir.path());
            std::fs::write(&args.master, &text).unwrap();
            args.apply = full;
            args.since = Some("確認".into());
            args.out_db = Some(dir.path().join("actual.db"));
            let table = args.table.clone();
            let db = args.out_db.clone().unwrap();
            let master = args.master.clone();
            run(args).unwrap();
            assert_eq!(std::fs::read_to_string(table).unwrap(), EXPECTED_TABLE);
            assert_eq!(std::fs::read_to_string(db).unwrap(), EXPECTED_DB);
            assert_eq!(std::fs::read_to_string(master).unwrap(), text);
        }
    }

    #[test]
    fn opponent_records_bridge_replies_and_bridge_table_use_same_side() {
        let text = master(&[
            (A, "5a5b", "main", "200"),
            (A, "5a4a", "alt", "-100"),
            ("5k3/9/9/9/9/9/9/5K3/9 b -", "4h3h", "main", "100"),
            (B, "4h5h", "main", "-200"),
            (B, "4h3g", "record", "900"),
            ("9/3k5/9/9/9/9/6K2/9/9 b -", "3g2f", "main", "400"),
        ]);
        let dir = tempfile::tempdir().unwrap();
        let mut args = test_args(dir.path());
        std::fs::write(&args.master, text).unwrap();
        args.opp_records = true;
        args.bridge_replies = true;
        args.apply = true;
        args.since = Some("確認".into());
        args.bridge_table = Some(dir.path().join("bridge.tsv"));
        let bridge_table = args.bridge_table.clone().unwrap();
        let master_path = args.master.clone();
        run(args).unwrap();
        let table = std::fs::read_to_string(bridge_table).unwrap();
        assert!(!table.contains(A));
        assert!(std::fs::read_to_string(dir.path().join("audit.tsv")).unwrap().contains("-400"));
        let rows = parse_master(&std::fs::read_to_string(master_path).unwrap()).unwrap();
        assert_eq!(
            rows.iter()
                .find(|r| r.get("key") == A && r.get("role") == "main")
                .unwrap()
                .get("move"),
            "5a4a"
        );
        assert_eq!(rows.iter().find(|r| r.get("move") == "4h3g").unwrap().get("role"), "record");
    }

    #[test]
    fn unknown_moves_and_records_do_not_compete() {
        // 値の分からない 5i5h (0) と record (9999) を数えると main が 1 位でなくなる。
        let text = master(&[
            (ROOT, "5i4h", "main", ""),
            (ROOT, "5i6h", "alt", "-60,-40"),
            (ROOT, "5i5h", "alt", ""),
            (A, "5a5b", "main", "30"),
            (A, "5a4b", "record", "9999"),
        ]);
        let (findings, summary) = run_audit(&text, 1);
        assert!(findings.is_empty());
        assert_eq!(summary.records, 1);
        assert_eq!(summary.known_moves, 3);
        assert_eq!(summary.below_line, [0, 0]);
        assert_eq!(summary.unknown_main, [0, 0]);
        assert_eq!(summary.propagated_without_eval, 1);
    }

    #[test]
    fn findings_respect_line_and_report_sente_values() {
        let text = master(&[
            (ROOT, "5i4h", "main", ""),
            (ROOT, "5i6h", "alt", "10"),
            (A, "5a5b", "main", "30"),
            (A, "5a6b", "alt", "80"),
        ]);
        let (findings, summary) = run_audit(&text, 50);
        assert_eq!(summary.at_or_above_line, [1, 1]);
        assert_eq!(findings.len(), 2);
        // 根: main 5i4h は A の 1 位 (80) の符号反転、1 位は 5i6h の読みの値。
        assert_eq!(findings[0].key, ROOT);
        assert_eq!(findings[0].gap(), 90);
        assert_eq!(findings[0].main.origin, Origin::Propagated);
        assert_eq!(findings[0].best.origin, Origin::Eval);
        let table = format_table(&findings);
        let a_row = table.lines().find(|l| l.starts_with(A)).unwrap();
        let cells: Vec<_> = a_row.split('\t').collect();
        assert_eq!(
            &cells[2..],
            [
                "w", "read", "5a5b", "30", "eval", "30", "5a6b", "80", "eval", "80", "50", "-30",
                "-80"
            ]
        );

        let (findings, summary) = run_audit(&text, 51);
        assert_eq!(findings.len(), 1);
        assert_eq!(summary.below_line, [0, 1]);
    }

    #[test]
    fn tied_main_stays_first_even_when_lowered_by_tie_break() {
        // 5i4h (A → B の 2 手先の読み) と 5i6h (1 手先の読み) が同値 10 で、出口まで短い 5i6h が残り
        // main の 5i4h が -1 される。
        let tied = |alt_reply: &str| {
            master(&[
                (ROOT, "5i4h", "main", ""),
                (ROOT, "5i6h", "alt", ""),
                (A, "5a5b", "main", ""),
                (B, "4h4g", "main", "10"),
                ("4k4/9/9/9/9/9/9/3K5/9 w -", "5a5b", "main", alt_reply),
            ])
        };
        let text = tied("-10");
        let parsed = parse_master_rows(text.as_bytes()).unwrap();
        let (findings, _, book) = audit(&parsed, DrawValues::both(0), 1, Fill::Off, None).unwrap();
        let index = parsed.0.keys().position(|k| k == ROOT).unwrap();
        let root =
            audited_moves(book.graph_for(ROOT), ROOT, &parsed.0[ROOT], &book.known[index]).unwrap();
        assert!(root[0].as_ref().is_some_and(|m| m.tie_lowered && m.value == 9));
        assert!(findings.is_empty());

        let (findings, _) = run_audit(&tied("-11"), 1);
        assert_eq!(findings.len(), 1);
        assert_eq!((findings[0].main.value, findings[0].best.mv.as_str()), (10, "5i6h"));
        assert_eq!(findings[0].gap(), 1);
    }

    #[test]
    fn propagated_switch_ignores_output_tie_penalties_in_a_cycle() {
        let c = "9/4k4/9/9/9/9/9/9/4K4 w -";
        let text = master(&[
            (ROOT, "5i4h", "main", ""),
            (ROOT, "5i6h", "alt", "10"),
            (A, "5a5b", "main", ""),
            (B, "4h5i", "main", ""),
            (c, "5b5a", "main", ""),
        ]);
        let parsed = parse_master_rows(text.as_bytes()).unwrap();
        let (findings, _, book) = audit_select(
            &parsed,
            DrawValues {
                black: -70,
                white: 70,
            },
            Select {
                line: 40,
                rule: SwitchRule::Propagated,
                deep_plies: None,
                deep_freq: None,
            },
            Fill::Off,
            Opponent::default(),
        )
        .unwrap();
        assert!(findings.is_empty());
        let graph = &book.graph;
        let root = graph.find(ROOT).unwrap();
        let moves: Vec<_> = graph.moves(root).collect();
        assert_eq!((moves[0].new, moves[0].tie_lowered, moves[1].new), (9, true, 10));
        for node in 0..graph.len() {
            for mv in graph.moves(node) {
                if let Some(edge) = mv.edge {
                    let child = graph
                        .moves(edge.to)
                        .map(|m| m.new + i32::from(m.tie_lowered))
                        .max()
                        .unwrap();
                    assert_eq!(mv.new + i32::from(mv.tie_lowered), -child);
                }
            }
        }
    }

    #[test]
    fn opponent_replies_require_the_same_own_side_for_parent_and_child() {
        let text = opponent_record_fixture("400");
        let rows = parse_master(&text).unwrap();
        let positions = parse_master_rows(text.as_bytes()).unwrap();
        let replies = opponent_replies(&rows, &["record"]).unwrap();
        let (_, _, book) = audit_with_records(
            &positions,
            DrawValues {
                black: -70,
                white: 70,
            },
            1,
            Fill::Off,
            None,
            None,
            Some(&replies),
        )
        .unwrap();
        let value = |key: &str| {
            let node = book.graph_for(key).find(key).unwrap();
            book.graph_for(key).moves(node).next().unwrap().new
        };
        let a = value(A);
        let b = value(B);
        assert_ne!(a, -b);
        let graph = book.graph_for(A);
        let edge = graph.moves(graph.find(A).unwrap()).next().unwrap().edge.unwrap();
        assert_eq!(
            a,
            -graph.moves(edge.to).map(|m| m.new + i32::from(m.tie_lowered)).max().unwrap()
        );
        let evaluated = evaluate_for_side(
            &positions.0,
            &replies,
            DrawValues {
                black: -70,
                white: 70,
            },
            Fill::Off,
            "w",
        )
        .unwrap();
        let ai = positions.0.keys().position(|k| k == A).unwrap();
        assert_eq!(evaluated.values[ai][0], Some(a));
        assert!(evaluated.replies[B].contains("4h3g"));
    }

    fn deep_fixture() -> String {
        master(&[
            (ROOT, "5i4h", "main", ""),
            (ROOT, "5i6h", "alt", ""),
            (A, "5a5b", "main", "-20"),
            (B, "4h4g", "main", "20"),
            ("4k4/9/9/9/9/9/9/3K5/9 w -", "5a5b", "main", "-40"),
            ("9/4k4/9/9/9/9/9/3K5/9 b -", "6h6g", "main", "40"),
        ])
    }

    #[test]
    fn deep_frequency_requires_coverage_of_frequent_replies() {
        for flipped in [false, true] {
            for (count, minimum, enabled, expected) in [
                (3, 3, true, 0),
                (2, 3, true, 1),
                (44, 45, true, 1),
                (44, 3, false, 1),
            ] {
                let parsed = parse_master_rows(deep_fixture().as_bytes()).unwrap();
                let (key, mv) = if flipped {
                    (rshogi_book::flipped_key(A).unwrap(), "5i6h")
                } else {
                    (format!("{A} 1"), "5a4b")
                };
                let freq = ReplyFrequency::from_reader(
                    format!("sfen {key}\n{mv} none 0 0 {count}\n").as_bytes(),
                    minimum,
                )
                .unwrap();
                let (findings, summary, _) = audit_with_deep(
                    &parsed,
                    DrawValues::both(0),
                    40,
                    Fill::Off,
                    Some(2),
                    enabled.then_some(&freq),
                )
                .unwrap();
                assert_eq!(findings.len(), expected);
                assert_eq!(summary.deep_below_line, [expected, 0]);
            }
        }
    }

    #[test]
    fn deep_plies_includes_below_line_when_both_continuations_are_long_enough() {
        let parsed = parse_master_rows(deep_fixture().as_bytes()).unwrap();
        let (findings, summary, _) =
            audit(&parsed, DrawValues::both(0), 40, Fill::Off, Some(2)).unwrap();
        assert_eq!(findings.len(), 1);
        assert_eq!(findings[0].key, ROOT);
        assert_eq!(findings[0].gap(), 20);
        assert_eq!(summary.below_line, [1, 0]);
        assert_eq!(summary.at_or_above_line, [0, 0]);
        assert_eq!(summary.deep_below_line, [1, 0]);
        assert!(
            format_summary(&summary, 40, DrawValues::both(0), Some(2)).contains(
                "両方の先が 2 手以上続くので線未満でも対象にした局面: 先手番 1・後手番 0"
            )
        );
    }

    #[test]
    fn deep_plies_follows_flipped_continuation() {
        let mut rows = parse_master(&deep_fixture()).unwrap();
        for row in &mut rows {
            if [A, B].contains(&row.get("key")) {
                let flipped = rshogi_book::flipped_key(row.get("key")).unwrap();
                row.set("key", strip_ply(&flipped).to_owned());
                row.set("move", rshogi_book::flip_usi_move(row.get("move")).unwrap());
            }
        }
        let parsed = parse_master_rows(format_master(&rows).as_bytes()).unwrap();
        let (findings, summary, _) =
            audit(&parsed, DrawValues::both(0), 40, Fill::Off, Some(2)).unwrap();
        assert_eq!(findings.len(), 1);
        assert_eq!(findings[0].key, ROOT);
        assert_eq!(findings[0].gap(), 20);
        assert_eq!(summary.deep_below_line, [1, 0]);
        let empty = ReplyFrequency::default();
        let (findings, _, _) =
            audit_with_deep(&parsed, DrawValues::both(0), 40, Fill::Off, Some(2), Some(&empty))
                .unwrap();
        assert_eq!(findings.len(), 1);
        let freq =
            ReplyFrequency::from_reader(format!("sfen {A} 1\n5a4b none 0 0 44\n").as_bytes(), 3)
                .unwrap();
        let (findings, _, _) =
            audit_with_deep(&parsed, DrawValues::both(0), 40, Fill::Off, Some(2), Some(&freq))
                .unwrap();
        assert!(findings.is_empty());
    }

    #[test]
    fn deep_plies_includes_below_line_for_white() {
        let mut rows = parse_master(&deep_fixture()).unwrap();
        for row in &mut rows {
            let flipped = rshogi_book::flipped_key(row.get("key")).unwrap();
            row.set("key", strip_ply(&flipped).to_owned());
            row.set("move", rshogi_book::flip_usi_move(row.get("move")).unwrap());
        }
        let parsed = parse_master_rows(format_master(&rows).as_bytes()).unwrap();
        let (findings, summary, _) =
            audit(&parsed, DrawValues::both(0), 40, Fill::Off, Some(2)).unwrap();
        assert_eq!(findings.len(), 1);
        let flipped_root = rshogi_book::flipped_key(ROOT).unwrap();
        assert_eq!(findings[0].key, strip_ply(&flipped_root));
        assert_eq!(findings[0].gap(), 20);
        assert_eq!(summary.below_line, [0, 1]);
        assert_eq!(summary.at_or_above_line, [0, 0]);
        assert_eq!(summary.deep_below_line, [0, 1]);
    }

    #[test]
    fn deep_plies_keeps_at_or_above_line_with_short_continuations() {
        let text = master(&[(ROOT, "5i4h", "main", "0"), (ROOT, "5i6h", "alt", "40")]);
        let parsed = parse_master_rows(text.as_bytes()).unwrap();
        let (findings, summary, _) =
            audit(&parsed, DrawValues::both(0), 40, Fill::Off, Some(2)).unwrap();
        assert_eq!(findings.len(), 1);
        assert_eq!(findings[0].key, ROOT);
        assert_eq!(findings[0].gap(), 40);
        assert_eq!(summary.at_or_above_line, [1, 0]);
        assert_eq!(summary.below_line, [0, 0]);
        assert_eq!(summary.deep_below_line, [0, 0]);
    }

    #[test]
    fn deep_plies_excludes_below_line_when_either_continuation_is_short() {
        for short_leaf in [B, "9/4k4/9/9/9/9/9/3K5/9 b -"] {
            let mut rows = parse_master(&deep_fixture()).unwrap();
            rows.retain(|row| row.get("key") != short_leaf);
            let parsed = parse_master_rows(format_master(&rows).as_bytes()).unwrap();
            let (findings, summary, _) =
                audit(&parsed, DrawValues::both(0), 40, Fill::Off, Some(2)).unwrap();
            assert!(findings.is_empty(), "{short_leaf}");
            assert_eq!(summary.below_line, [1, 0]);
            assert_eq!(summary.deep_below_line, [0, 0]);
        }
        let parsed = parse_master_rows(deep_fixture().as_bytes()).unwrap();
        let (findings, _, _) = audit(&parsed, DrawValues::both(0), 40, Fill::Off, Some(3)).unwrap();
        assert!(findings.is_empty());
    }

    #[test]
    fn without_deep_plies_long_continuations_still_respect_line() {
        let (findings, summary) = run_audit(&deep_fixture(), 40);
        assert!(findings.is_empty());
        assert_eq!(summary.below_line, [1, 0]);
        assert_eq!(summary.deep_below_line, [0, 0]);
        assert!(!format_summary(&summary, 40, DrawValues::both(0), None).contains("両方の先が"));
    }

    #[test]
    fn main_continuation_stops_at_repeated_position() {
        let text = master(&[
            (ROOT, "5i4h", "main", "0"),
            (A, "5a5b", "main", "0"),
            (B, "4h5i", "main", "0"),
            ("9/4k4/9/9/9/9/9/9/4K4 w -", "5b5a", "main", "0"),
        ]);
        let (positions, _) = parse_master_rows(text.as_bytes()).unwrap();
        assert!(main_continues_after(&positions, ROOT, "5i4h", 3).unwrap());
        assert!(!main_continues_after(&positions, ROOT, "5i4h", 4).unwrap());
        assert!(!main_continues_after(&positions, ROOT, "5i4h", usize::MAX).unwrap());
    }

    #[test]
    fn move_without_eval_is_known_through_grandchild() {
        let text = master(&[
            (ROOT, "5i4h", "main", ""),
            (ROOT, "5i6h", "alt", "10"),
            (A, "5a5b", "main", ""),
            (B, "4h4g", "main", "20"),
        ]);
        let (findings, summary) = run_audit(&text, 5);
        assert_eq!(summary.known_moves, 4);
        assert_eq!(summary.unknown_main, [0, 0]);
        // 根の 5i4h は B の 20 が A で -20、根で 20 になる。1 位なので表に出ない。
        assert!(findings.is_empty());
        assert_eq!(summary.below_line, [0, 0]);
    }

    #[test]
    fn main_without_value_is_counted_and_skipped() {
        let text = master(&[(ROOT, "5i5h", "main", ""), (ROOT, "5i6h", "alt", "10")]);
        let (findings, summary) = run_audit(&text, 1);
        assert!(findings.is_empty());
        assert_eq!(summary.unknown_main, [1, 0]);
        assert_eq!(summary.unknown_main_multi, [1, 0]);
        assert_eq!(summary.known_moves, 1);
    }

    #[test]
    fn mean_eval_rounds_half_to_even() {
        assert_eq!(mean_eval("").unwrap(), None);
        assert_eq!(mean_eval("1,2").unwrap(), Some(2));
        assert_eq!(mean_eval("2,3").unwrap(), Some(2));
        assert_eq!(mean_eval("-1,-2").unwrap(), Some(-2));
        assert!(mean_eval("1,x").is_err());
    }

    #[test]
    fn rejects_broken_masters() {
        let two_mains = master(&[(ROOT, "5i5h", "main", ""), (ROOT, "5i6h", "main", "")]);
        assert!(parse_master_rows(two_mains.as_bytes()).is_err());
        let no_main = master(&[(ROOT, "5i6h", "alt", "10")]);
        assert!(parse_master_rows(no_main.as_bytes()).is_err());
        let duplicate = master(&[(ROOT, "5i6h", "main", ""), (ROOT, "5i6h", "alt", "10")]);
        assert!(parse_master_rows(duplicate.as_bytes()).is_err());
    }

    /// A を先後反転した局面 (先手番)。
    const A_FLIPPED: &str = "9/3k5/9/9/9/9/9/9/4K4 b -";

    #[test]
    fn values_reach_through_flipped_positions() {
        // 子局面 A は元データに無く、反転した局面だけがある。
        let text = master(&[
            (ROOT, "5i4h", "main", ""),
            (ROOT, "5i6h", "alt", "10"),
            (A_FLIPPED, "5i5h", "main", "30"),
        ]);
        let (findings, summary) = run_audit(&text, 1);
        assert_eq!(summary.known_moves, 3);
        assert_eq!(findings.len(), 1);
        assert_eq!(findings[0].main.value, -30);
        assert_eq!(findings[0].main.origin, Origin::Propagated);

        // A があっても値の分かる手が無ければ、反転した局面の値で分かる手になる。
        let text = master(&[
            (ROOT, "5i4h", "main", ""),
            (ROOT, "5i6h", "alt", "10"),
            (A, "5a5b", "main", ""),
            (A_FLIPPED, "5i5h", "main", "30"),
        ]);
        let (findings, summary) = run_audit(&text, 1);
        assert_eq!(summary.unknown_main, [0, 1]);
        assert_eq!(findings.len(), 1);
        assert_eq!(findings[0].main.value, -30);
    }

    #[test]
    fn illegal_main_is_unknown() {
        let text = master(&[(ROOT, "1a1b", "main", "50"), (ROOT, "5i6h", "alt", "10")]);
        let (findings, summary) = run_audit(&text, 1);
        assert!(findings.is_empty());
        assert_eq!(summary.illegal_moves, 1);
        assert_eq!(summary.unknown_main, [1, 0]);
    }

    #[test]
    fn cycles_use_the_draw_value_of_each_side() {
        // ROOT → 5i4h → 5a4a → 4h5i → 4a5a で ROOT に戻る。先手は千日手 (-70) を出口 (-100) より好む。
        let c = "5k3/9/9/9/9/9/9/5K3/9 b -";
        let d = "5k3/9/9/9/9/9/9/9/4K4 w -";
        let text = master(&[
            (ROOT, "5i6h", "main", "-100"),
            (ROOT, "5i4h", "alt", ""),
            (A, "5a4a", "main", ""),
            (c, "4h5i", "main", ""),
            (d, "4a5a", "main", ""),
        ]);
        let draws = DrawValues {
            black: -70,
            white: 0,
        };
        let (findings, summary) = run_audit_with(&text, 1, draws).unwrap();
        assert_eq!(summary.nontrivial_sccs, 1);
        assert_eq!(summary.unknown_main, [0, 0]);
        assert_eq!(findings.len(), 1);
        assert_eq!(findings[0].key, ROOT);
        assert_eq!((findings[0].best.mv.as_str(), findings[0].best.value), ("5i4h", -70));
        assert_eq!(findings[0].gap(), 30);
    }

    #[test]
    fn in_memory_filter_matches_rebuilt_graph_for_known_move_combinations() {
        use crate::book_backprop::{BackpropOptions, read_graph, write_backprop_book};
        let dir = tempfile::tempdir().unwrap();
        let draws = DrawValues {
            black: -70,
            white: 0,
        };
        let c = "5k3/9/9/9/9/9/9/5K3/9 b -";
        let d = "5k3/9/9/9/9/9/9/9/4K4 w -";
        for mask in 0..256u32 {
            let candidates = [
                (ROOT, "5i4h", "main"),
                (ROOT, "5i6h", "alt"),
                (A, "5a5b", "main"),
                (A, "5a4a", "alt"),
                (B, "4h5i", "main"),
                (A_FLIPPED, "5i5h", "main"),
                (c, "4h5i", "main"),
                (d, "4a5a", "main"),
            ];
            let values: Vec<String> = (0..8)
                .map(|i| {
                    if mask & (1 << i) == 0 {
                        String::new()
                    } else {
                        (i * 10 - 30).to_string()
                    }
                })
                .collect();
            let mut rows: Vec<_> = candidates
                .iter()
                .zip(&values)
                .map(|(&(k, m, r), e)| (k, m, r, e.as_str()))
                .collect();
            rows.push((ROOT, "bad", "alt", "99"));
            rows.push((ROOT, "5i5h 5a5b", "alt", "99"));
            rows.push((ROOT, " 5i4i ", "alt", "12"));
            let (mut positions, _) = parse_master_rows(master(&rows).as_bytes()).unwrap();
            if mask % 2 == 0 {
                positions.get_mut(ROOT).unwrap().ply = "1 ".into();
            }
            let text_db = |known: Option<&[Vec<bool>]>| {
                let mut text = format!("{}\n", crate::book_backprop::BOOK_HEADER);
                for (v, (key, p)) in positions.iter().enumerate() {
                    let moves: Vec<_> = p
                        .moves
                        .iter()
                        .enumerate()
                        .filter(|(i, _)| known.is_none_or(|k| k[v][*i]))
                        .collect();
                    if moves.is_empty() {
                        continue;
                    }
                    writeln!(text, "sfen {key} {}", p.ply).unwrap();
                    for (i, m) in moves {
                        writeln!(
                            text,
                            "{} none {} {} {}",
                            m.mv,
                            m.eval.unwrap_or(0),
                            i32::from(m.eval.is_some() || known.is_some()),
                            if i == 0 { 2 } else { 1 }
                        )
                        .unwrap();
                    }
                }
                text
            };
            let all_path = dir.path().join("all.db");
            std::fs::write(&all_path, text_db(None)).unwrap();
            let all = read_graph(&all_path, BackpropOptions::default()).unwrap();
            let entries: Vec<(&str, &MasterPosition)> =
                positions.iter().map(|(key, p)| (key.as_str(), p)).collect();
            let known = known_moves(&entries, &all, false, &BTreeMap::new()).unwrap();
            let known_path = dir.path().join("known.db");
            std::fs::write(&known_path, text_db(Some(&known))).unwrap();
            let mut rebuilt = read_graph(
                &known_path,
                BackpropOptions {
                    skip_unusable_moves: true,
                    ..BackpropOptions::default()
                },
            )
            .unwrap();
            propagate_values(&mut rebuilt, draws, MergeMode::Replace).unwrap();
            let (memory, actual_known, illegal, _) = propagate_entries(
                &entries,
                draws,
                Flips::Shared,
                None,
                None,
                &mut JoinCaps::default(),
            )
            .unwrap();
            assert_eq!(known, actual_known, "mask {mask}");
            assert_eq!(all.illegal_moves, illegal, "mask {mask}");
            assert_eq!(rebuilt.len(), memory.len(), "mask {mask}");
            assert_eq!(rebuilt.flip_edges, memory.flip_edges, "mask {mask}");
            for v in 0..rebuilt.len() {
                assert_eq!(rebuilt.sfen(v), memory.sfen(v), "mask {mask}");
                let values = |g: &Graph| {
                    g.moves(v)
                        .map(|m| (m.old, m.new, m.usable, m.edge.map(|e| (e.to, e.via_flip))))
                        .collect::<Vec<_>>()
                };
                assert_eq!(values(&rebuilt), values(&memory), "mask {mask}");
            }
            let old_out = dir.path().join("old.db");
            let new_out = dir.path().join("new.db");
            write_backprop_book(&rebuilt, &old_out).unwrap();
            write_audited_db(
                &new_out,
                &positions,
                &AuditedBook {
                    graph: memory,
                    known,
                    white_graph: None,
                    capped: BTreeSet::new(),
                },
                std::io::empty(),
            )
            .unwrap();
            // `--out-db` は depth の列に値の出所を書くので、その列を除いて比べる。
            let without_depth = |path: &Path| {
                std::fs::read_to_string(path)
                    .unwrap()
                    .lines()
                    .map(|line| {
                        let fields: Vec<_> = line.split(' ').collect();
                        if line.starts_with("sfen ") || fields.len() != 5 {
                            line.to_owned()
                        } else {
                            format!("{} {} {} {}", fields[0], fields[1], fields[2], fields[4])
                        }
                    })
                    .collect::<Vec<_>>()
            };
            assert_eq!(without_depth(&old_out), without_depth(&new_out), "mask {mask}");
        }
    }

    /// `--fill-replies` で点検し、(要約, ROOT の main の伝播後の値) を返す。
    fn fill_audit(rows: &[(&str, &str, &str, &str)]) -> (AuditSummary, Option<i32>) {
        let parsed = parse_master_rows(master(rows).as_bytes()).unwrap();
        let (_, summary, book) =
            audit(&parsed, DrawValues::both(0), 1, Fill::Unread, None).unwrap();
        let index = parsed.0.keys().position(|k| k == ROOT).unwrap();
        let main = audited_moves(&book.graph, ROOT, &parsed.0[ROOT], &book.known[index]).unwrap()
            [0]
        .as_ref()
        .map(|m| m.value);
        (summary, main)
    }

    /// `--bridge-replies` で点検し、(要約, ROOT の main の伝播後の値) を返す。
    fn bridge_audit(rows: &[(&str, &str, &str, &str)]) -> (AuditSummary, Option<i32>) {
        let parsed = parse_master_rows(master(rows).as_bytes()).unwrap();
        let (_, summary, book) =
            audit(&parsed, DrawValues::both(0), 1, Fill::Bridge, None).unwrap();
        let index = parsed.0.keys().position(|k| k == ROOT).unwrap();
        let main = audited_moves(&book.graph, ROOT, &parsed.0[ROOT], &book.known[index]).unwrap()
            [0]
        .as_ref()
        .map(|m| m.value);
        (summary, main)
    }

    #[test]
    fn bridge_replies_takes_book_reply_when_worse_than_read() {
        // ROOT の 5i4h の読みは +50 だが、A の応手 5a5b で着く B の読みは -100 (先手から)。相手は悪い方を選ぶ。
        let (summary, main) =
            bridge_audit(&[(ROOT, "5i4h", "main", "50"), (B, "4h3h", "main", "-100")]);
        assert_eq!((summary.reply_positions, summary.bridged_positions, main), (1, 1, Some(-100)));
        // 補わなければ読みの値のまま。
        let (_, main) = fill_audit(&[(ROOT, "5i4h", "main", "50"), (B, "4h3h", "main", "-100")]);
        assert_eq!(main, Some(50));
    }

    #[test]
    fn opponent_records_keep_the_read_value_as_a_cap_on_record_only_positions() {
        // A は record だけの局面。record の 5a5b で着く B は先手 +200 だが、5i4h の読みの値 +50 が上限になる。
        let text = master(&[
            (ROOT, "5i4h", "main", "50"),
            (A, "5a5b", "record", "-200"),
            (B, "4h3h", "main", "200"),
        ]);
        let rows = parse_master(&text).unwrap();
        let parsed = parse_master_rows(text.as_bytes()).unwrap();
        let records = opponent_replies(&rows, &["record"]).unwrap();
        let main = |fill| {
            let (_, _, book) = audit_with_records(
                &parsed,
                DrawValues::both(0),
                1,
                fill,
                None,
                None,
                Some(&records),
            )
            .unwrap();
            let index = parsed.0.keys().position(|k| k == ROOT).unwrap();
            audited_moves(&book.graph, ROOT, &parsed.0[ROOT], &book.known[index]).unwrap()[0]
                .as_ref()
                .map(|m| m.value)
        };
        assert_eq!(main(Fill::Off), Some(50));
        assert_eq!(main(Fill::Bridge), Some(50));
        // record の先が読みの値より悪ければ、その値になる。
        let text = master(&[
            (ROOT, "5i4h", "main", "50"),
            (A, "5a5b", "record", "100"),
            (B, "4h3h", "main", "-100"),
        ]);
        let rows = parse_master(&text).unwrap();
        let parsed = parse_master_rows(text.as_bytes()).unwrap();
        let records = opponent_replies(&rows, &["record"]).unwrap();
        let (_, _, book) = audit_with_records(
            &parsed,
            DrawValues::both(0),
            1,
            Fill::Off,
            None,
            None,
            Some(&records),
        )
        .unwrap();
        let index = parsed.0.keys().position(|k| k == ROOT).unwrap();
        let value = audited_moves(&book.graph, ROOT, &parsed.0[ROOT], &book.known[index]).unwrap()
            [0]
        .as_ref()
        .map(|m| m.value);
        assert_eq!(value, Some(-100));
    }

    #[test]
    fn record_cap_avoids_destinations_that_bridge_replies_would_fill() {
        // 上限の手の最初の候補 X の行き先 D から、元データの局面 P に着く応手がある。D は --bridge-replies で
        // 補われて上限の値が置き換わるので、X は選ばない。
        let mut pos = position_from_sfen(&format!("{A} 1")).unwrap();
        let mut legal = MoveList::new();
        generate_legal_all(&pos, &mut legal);
        let x = legal.iter().map(|m| m.to_usi()).find(|m| m != "5a5b").unwrap();
        let d = crate::book_tree::model::child(A, &x).unwrap();
        pos = position_from_sfen(&format!("{d} 1")).unwrap();
        let mut replies = MoveList::new();
        generate_legal_all(&pos, &mut replies);
        let p =
            crate::book_tree::model::child(&d, &replies.iter().next().unwrap().to_usi()).unwrap();
        let text = master(&[
            (ROOT, "5i4h", "main", "50"),
            (A, "5a5b", "record", "-300"),
            (&p, "5a5b", "main", "-500"),
        ]);
        let parsed = parse_master_rows(text.as_bytes()).unwrap();
        let records = opponent_replies(&parse_master(&text).unwrap(), &["record"]).unwrap();
        let caps = record_caps(&parsed.0, &records, None, "w").unwrap();
        let Some(RecordCap::Fixed(cap)) = &caps[A] else {
            panic!("上限の手がありません");
        };
        assert_ne!(cap.mv, x);
        let (_, _, book) = audit_with_records(
            &parsed,
            DrawValues::both(0),
            1,
            Fill::Bridge,
            None,
            None,
            Some(&records),
        )
        .unwrap();
        let index = parsed.0.keys().position(|k| k == ROOT).unwrap();
        let value = audited_moves(&book.graph, ROOT, &parsed.0[ROOT], &book.known[index]).unwrap()
            [0]
        .as_ref()
        .map(|m| m.value);
        assert_eq!(value, Some(50));
    }

    #[test]
    fn record_only_positions_are_capped_even_when_no_reply_reaches_the_master() {
        // A の record はどれも元データの外へ行く (先の局面の値は record の evals)。record に無い合法手に
        // 読みの値 +50 を置くので、5i4h は +50 より良くならない。合法手を全部 record が持てば上限を置けないので、
        // record の局面を伝播に入れず、読みの値がそのまま効く。
        for recorded in [
            &["5a5b", "5a4a", "5a6a"][..],
            &["5a5b", "5a4a", "5a6a", "5a4b", "5a6b"],
        ] {
            let mut rows = vec![(ROOT, "5i4h", "main", "50")];
            for mv in recorded {
                rows.push((A, mv, "record", "-300"));
            }
            let text = master(&rows);
            let parsed = parse_master_rows(text.as_bytes()).unwrap();
            let records = opponent_replies(&parse_master(&text).unwrap(), &["record"]).unwrap();
            let caps = record_caps(&parsed.0, &records, None, "w").unwrap();
            match &caps[A] {
                Some(RecordCap::Fixed(cap)) => {
                    assert_eq!(recorded.len(), 3);
                    assert!(!records[A].moves.iter().any(|m| m.mv == cap.mv));
                    assert_eq!(cap.eval, Some(-50));
                }
                None => assert_eq!(recorded.len(), 5),
                Some(RecordCap::IfUnknownReply(_)) => {
                    panic!("合流手の無い局面に上限が保留されました")
                }
            }
            for fill in [Fill::Off, Fill::Bridge] {
                let (_, _, book) = audit_with_records(
                    &parsed,
                    DrawValues::both(0),
                    1,
                    fill,
                    None,
                    None,
                    Some(&records),
                )
                .unwrap();
                let index = parsed.0.keys().position(|k| k == ROOT).unwrap();
                let value = audited_moves(&book.graph, ROOT, &parsed.0[ROOT], &book.known[index])
                    .unwrap()[0]
                    .as_ref()
                    .map(|m| m.value);
                assert_eq!(value, Some(50), "{recorded:?} {fill:?}");
            }
        }
    }

    #[test]
    fn bridge_replies_keeps_read_when_book_reply_is_better() {
        // B が +200 でも、読みの値 +50 は定跡に無い応手も見た値なので、それより甘くしない。
        let (_, main) = bridge_audit(&[(ROOT, "5i4h", "main", "50"), (B, "4h3h", "main", "200")]);
        assert_eq!(main, Some(50));
    }

    #[test]
    fn bridge_replies_uses_worst_read_of_parents() {
        // ROOT (+50) と c (+10、どちらも先手から) の手が同じ A に着く。A に残すのは先手に悪い +10 で、ROOT の手にも効く。
        let c = "4k4/9/9/9/9/9/9/4K4/9 b -";
        let (_, main) = bridge_audit(&[
            (ROOT, "5i4h", "main", "50"),
            (c, "5h4h", "main", "10"),
            (B, "4h3h", "main", "200"),
        ]);
        assert_eq!(main, Some(10));
    }

    #[test]
    fn bridge_replies_keeps_cap_when_outside_move_reaches_another_filled_position() {
        // A に読みの値 +50 を残す手 5a4a の行き先は、c (後手番) の手の行き先として補う局面でもある。そこへ辺を
        // 張らせると残した値が補った局面の値で置き換わり、ROOT の手が +50 より甘くなる。
        let c = "6k2/9/9/9/9/9/9/5K3/9 w -";
        let d = "5k3/9/9/9/9/9/9/9/4K4 w -";
        let (_, main) = bridge_audit(&[
            (ROOT, "5i4h", "main", "50"),
            (B, "4h3h", "main", "200"),
            (c, "3a4a", "main", "-200"),
            (d, "4a3a", "main", "-200"),
        ]);
        assert!(main.is_some_and(|v| v <= 50), "{main:?}");
    }

    #[test]
    fn bridge_replies_flips_sign_for_white_mover() {
        // 後手の手 5a4b (読み +30、後手から) の後の先手番の局面 E は元データに無く、E の ▲5i4h で着く局面の読みが
        // 後手から -100。後手は悪い方を取られて -100 になる。
        let w = "4k4/9/9/9/9/9/9/9/4K4 w -";
        let f = "9/5k3/9/9/9/9/9/5K3/9 w -";
        let parsed = parse_master_rows(
            master(&[(w, "5a4b", "main", "30"), (f, "4b5b", "main", "-100")]).as_bytes(),
        )
        .unwrap();
        let (_, summary, book) =
            audit(&parsed, DrawValues::both(0), 1, Fill::Bridge, None).unwrap();
        let index = parsed.0.keys().position(|k| k == w).unwrap();
        let main = audited_moves(&book.graph, w, &parsed.0[w], &book.known[index]).unwrap()[0]
            .as_ref()
            .map(|m| m.value);
        assert_eq!((summary.bridged_positions, main), (1, Some(-100)));
    }

    #[test]
    fn bridge_replies_apply_replaces_main() {
        // 補うと main 5i4h は B の -100 になり、元データの局面 c に着く 5i6h (+20) が 1 位になるので、--apply で
        // main を替える。補った局面 (A) は元データに書かない。
        let c = "4k4/9/9/9/9/9/9/3K5/9 w -";
        let dir = tempfile::tempdir().unwrap();
        let mut args = test_args(dir.path());
        std::fs::write(
            &args.master,
            master(&[
                (ROOT, "5i4h", "main", "50"),
                (ROOT, "5i6h", "alt", "20"),
                (B, "4h3h", "main", "-100"),
                (c, "5a4a", "main", "-20"),
            ]),
        )
        .unwrap();
        args.bridge_replies = true;
        args.apply = true;
        args.since = Some("t2".into());
        args.line = 40;
        run_in_pool(args).unwrap();
        let text = std::fs::read_to_string(dir.path().join("moves.tsv")).unwrap();
        let rows = super::super::master_table::parse_master(&text).unwrap();
        let main: Vec<_> = rows
            .iter()
            .filter(|r| r.get("key") == ROOT && r.get("role") == "main")
            .map(|r| r.get("move").to_owned())
            .collect();
        assert_eq!(main, ["5i6h"]);
        assert!(!rows.iter().any(|r| r.get("key") == A));
    }

    /// `--switch-rule propagated` で `--apply` し、(ROOT の main, キューの行) を返す。
    fn propagated_switch(rows: &[(&str, &str, &str, &str)], bridge: bool) -> (String, Vec<Line>) {
        propagated_switch_with(rows, bridge, false)
    }

    fn propagated_switch_with(
        rows: &[(&str, &str, &str, &str)],
        bridge: bool,
        opp_records: bool,
    ) -> (String, Vec<Line>) {
        let dir = tempfile::tempdir().unwrap();
        let mut args = test_args(dir.path());
        std::fs::write(&args.master, master(rows)).unwrap();
        let queue = dir.path().join("single.jsonl");
        args.bridge_replies = bridge;
        args.opp_records = opp_records;
        args.apply = true;
        args.since = Some("t2".into());
        args.line = 40;
        args.switch_rule = SwitchRule::Propagated;
        args.single.single_enqueue_out = Some(queue.clone());
        run_in_pool(args).unwrap();
        let text = std::fs::read_to_string(dir.path().join("moves.tsv")).unwrap();
        let rows = super::super::master_table::parse_master(&text).unwrap();
        let main = rows
            .iter()
            .find(|r| r.get("key") == ROOT && r.get("role") == "main")
            .unwrap()
            .get("move")
            .to_owned();
        let lines = std::fs::read_to_string(queue)
            .unwrap()
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect();
        (main, lines)
    }

    #[test]
    fn propagated_rule_switches_on_any_gap_when_both_values_come_from_children() {
        let c = "4k4/9/9/9/9/9/9/3K5/9 w -";
        let rows = [
            (ROOT, "5i4h", "main", "10"),
            (ROOT, "5i6h", "alt", "20"),
            (A, "5a4a", "main", "-15"),
            (c, "5a4a", "main", "-16"),
        ];
        let (main, lines) = propagated_switch(&rows, false);
        assert_eq!(main, "5i6h");
        assert!(lines.is_empty());
        // 同点なら main を残す。
        let mut tied = rows;
        tied[3].3 = "-15";
        assert_eq!(propagated_switch(&tied, false).0, "5i4h");
    }

    #[test]
    fn propagated_rule_keeps_main_only_when_the_best_is_a_direct_read() {
        let c = "4k4/9/9/9/9/9/9/3K5/9 w -";
        // 1 位 5i5h は 直接の読み。
        let (main, lines) = propagated_switch(
            &[
                (ROOT, "5i4h", "main", "10"),
                (ROOT, "5i5h", "alt", "99"),
                (A, "5a4a", "main", "-15"),
            ],
            false,
        );
        assert_eq!(main, "5i4h");
        assert_eq!(lines.len(), 1);
        let line = &lines[0];
        assert_eq!(line.root, format!("sfen {ROOT} 1"));
        assert_eq!((line.own.as_str(), line.depth), ("b", 6));
        assert_eq!(line.game, vec![vec!["5i5h".to_owned()]]);
        assert_eq!(
            (line.opts.opp_n, line.opts.stop, line.opts.rounds),
            (Some(3), Some(300), Some(3))
        );
        assert_eq!((line.opts.draw_black, line.opts.draw_white), (Some(-70), Some(70)));
        // main 5i4h は直接の読みで、伝播した 1 位 5i6h の方が良いので替え、読み足さない。
        let (main, lines) = propagated_switch(
            &[
                (ROOT, "5i4h", "main", "10"),
                (ROOT, "5i6h", "alt", "20"),
                (c, "5a4a", "main", "-16"),
            ],
            false,
        );
        assert_eq!(main, "5i6h");
        assert!(lines.is_empty());
    }

    #[test]
    fn single_queue_uses_walk_weights_instead_of_frequency_weights() {
        use crate::book_tree::reply_graph::HIRATE_KEY;
        let after = crate::book_tree::model::child(HIRATE_KEY, "2g2f").unwrap();
        let run_with = |min_weight: f64| {
            let dir = tempfile::tempdir().unwrap();
            let mut args = test_args(dir.path());
            // main 2g2f は先の局面から、1 位 7g7f は 直接の読み。
            std::fs::write(
                &args.master,
                master(&[
                    (HIRATE_KEY, "2g2f", "main", "10"),
                    (HIRATE_KEY, "7g7f", "alt", "30"),
                    (&after, "8c8d", "main", "-10"),
                ]),
            )
            .unwrap();
            let freq = dir.path().join("freq.db");
            std::fs::write(&freq, "#YANEURAOU-DB2016 1.00\n").unwrap();
            let walk = dir.path().join("walk.tsv");
            std::fs::write(&walk, "side\tweight\tmoves\nb\t0.25\t\nw\t0.5\t\n").unwrap();
            let queue = dir.path().join("single.jsonl");
            args.switch_rule = SwitchRule::Propagated;
            args.single.single_enqueue_out = Some(queue.clone());
            // 頻度の重みは 1 以下なので、--min-weight 2 が効けば行が落ちる。
            args.weight.opp_freq = Some(freq);
            args.weight.min_weight = 2.0;
            args.single.walk_table = vec![walk];
            args.single.single_min_weight = min_weight;
            run_in_pool(args).unwrap();
            std::fs::read_to_string(queue).unwrap()
        };
        let text = run_with(0.25);
        assert_eq!(text.lines().count(), 1);
        assert!(text.contains("single=7g7f weight=0.25000\""), "{text}");
        assert_eq!(run_with(0.375), "");
    }

    #[test]
    fn switch_rule_rejects_options_of_the_other_rule() {
        let dir = tempfile::tempdir().unwrap();
        let mut args = test_args(dir.path());
        std::fs::write(&args.master, master(&[(ROOT, "5i4h", "main", "10")])).unwrap();
        args.single.single_enqueue_out = Some(dir.path().join("single.jsonl"));
        assert!(run_in_pool(args).is_err());
        let mut args = test_args(dir.path());
        args.switch_rule = SwitchRule::Propagated;
        args.deep_plies = Some(6);
        assert!(run_in_pool(args).is_err());
    }

    #[test]
    fn propagated_rule_treats_a_bridged_read_as_a_single_read() {
        // 補った A では、定跡の応手 5a5b の先 B (+100) より着く手の読みの値 +50 が悪いので、5i4h の値は読みそのもの。
        let c = "4k4/9/9/9/9/9/9/3K5/9 w -";
        let rows = [
            (ROOT, "5i6h", "main", "10"),
            (ROOT, "5i4h", "alt", "50"),
            (B, "4h3h", "main", "100"),
            (c, "5a4a", "main", "-20"),
        ];
        let (main, lines) = propagated_switch(&rows, true);
        assert_eq!(main, "5i6h");
        assert_eq!(lines[0].game, vec![vec!["5i4h".to_owned()]]);
        // B の値が読みより悪ければ、5i4h の値は応手の先から来るので替える。
        let mut worse = rows;
        worse[2].3 = "30";
        let (main, lines) = propagated_switch(&worse, true);
        assert_eq!(main, "5i4h");
        assert!(lines.is_empty());
    }

    #[test]
    fn propagated_rule_counts_a_record_reply_as_a_value_from_the_child() {
        // A は record だけの局面。record 5a4a の読みが着く手の読み (+10) より A の手番に良ければ、5i4h の値は
        // A の先の値なので、両方とも伝播の値として替える。
        let c = "4k4/9/9/9/9/9/9/3K5/9 w -";
        let rows = [
            (ROOT, "5i4h", "main", "10"),
            (ROOT, "5i6h", "alt", "20"),
            (A, "5a4a", "record", "-5"),
            (c, "5a4a", "main", "-16"),
        ];
        let (main, lines) = propagated_switch_with(&rows, false, true);
        assert_eq!(main, "5i6h");
        assert!(lines.is_empty());
        // record が悪ければ 5i4h の値は着く手の読みそのものだが、伝播した 5i6h の方が良いので替える。
        let mut worse = rows;
        worse[2].3 = "-20";
        let (main, lines) = propagated_switch_with(&worse, false, true);
        assert_eq!(main, "5i6h");
        assert!(lines.is_empty());
    }

    #[test]
    fn single_queue_skips_positions_already_queued() {
        let read = SingleRead {
            key: ROOT.into(),
            ply: "1".into(),
            main: "5i4h".into(),
            main_value: 10,
            best: "5i5h".into(),
            best_value: 99,
            moves: vec!["5i5h".into()],
            weight: None,
        };
        let dir = tempfile::tempdir().unwrap();
        let mut args = switch::test_args();
        let after = crate::book_tree::model::child(ROOT, "5i5h").unwrap();
        let root = format!("sfen {ROOT} 1");
        let next = format!("sfen {after} 2");
        for (root, own, depth, game, expected) in [
            (&root, "b", 6, "", 0),
            (&root, "b", 6, r#","game":[["5i5h","5a5b"]]"#, 1),
            (&root, "b", 1, r#","game":[["5i5h","5a5b"]]"#, 1),
            (&root, "b", 0, r#","game":[["5i5h"]]"#, 0),
            (&root, "b", 6, r#","game":[["5i4h"]]"#, 0),
            (&root, "w", 6, r#","game":[["5i5h"]]"#, 0),
            (&next, "b", 6, "", 1),
            (&next, "w", 6, "", 0),
        ] {
            let path = dir.path().join("queue.jsonl");
            std::fs::write(
                &path,
                format!(r#"{{"id":"x","root":"{root}","own":"{own}","depth":{depth}{game}}}"#)
                    + "\n",
            )
            .unwrap();
            args.exclude_queue = vec![path];
            let (lines, excluded) = switch::queue(std::slice::from_ref(&read), &args).unwrap();
            assert_eq!((lines.len(), excluded), (1 - expected, expected), "{root} {own} {game}");
        }
        // 段数 depth の局面は伸ばさないので、game の depth+1 手目は除外に使わない。
        let deep = SingleRead {
            key: B.into(),
            moves: vec!["4h3h".into()],
            ..read.clone()
        };
        for (depth, expected) in [(2, 0), (3, 1)] {
            std::fs::write(
                &args.exclude_queue[0],
                format!(
                    r#"{{"id":"x","root":"{root}","own":"b","depth":{depth},"game":[["5i4h","5a5b","4h3h"]]}}"#
                ) + "\n",
            )
            .unwrap();
            let (_, excluded) = switch::queue(std::slice::from_ref(&deep), &args).unwrap();
            assert_eq!(excluded, expected, "depth {depth}");
        }
        // id ごとに最初の行の根に固定するので、根を替えた行は除外に使わない。
        std::fs::write(
            &args.exclude_queue[0],
            format!(
                "{}\n{}\n",
                r#"{"id":"x","root":"ROOTW","own":"w","depth":6}"#.replace("ROOTW", &next),
                r#"{"id":"x","root":"ROOTB","own":"b","depth":6,"game":[["5i5h"]]}"#
                    .replace("ROOTB", &root)
            ),
        )
        .unwrap();
        assert_eq!(switch::queue(std::slice::from_ref(&read), &args).unwrap().1, 0);
        // 両方が 直接の読みなら、積んでいない手だけを行に入れる。
        std::fs::write(
            &args.exclude_queue[0],
            format!(r#"{{"id":"x","root":"{next}","own":"b","depth":6}}"#) + "\n",
        )
        .unwrap();
        let both = SingleRead {
            moves: vec!["5i4h".into(), "5i5h".into()],
            ..read
        };
        let (lines, excluded) = switch::queue(std::slice::from_ref(&both), &args).unwrap();
        assert_eq!(excluded, 0);
        assert_eq!(lines[0].game, vec![vec!["5i4h".to_owned()]]);
        args.exclude_queue.clear();
        args.single_max = Some(0);
        assert!(switch::queue(&[both], &args).unwrap().0.is_empty());
    }

    #[test]
    fn bridge_replies_does_not_follow_flipped_children() {
        // ROOT の 5i4h の直接の子局面 A は無く、反転した局面だけがある。補わない伝播は反転した局面の値を使い、
        // 補う伝播は反転の辺を張らずに読みの値 +50 を使う。
        let flipped = rshogi_book::flipped_key(&format!("{A} 1")).unwrap();
        let flipped_a = strip_ply(&flipped).to_owned();
        let rows = [
            (ROOT, "5i4h", "main", "50"),
            (flipped_a.as_str(), "5i5h", "main", "100"),
        ];
        let parsed = parse_master_rows(master(&rows).as_bytes()).unwrap();
        let main = |fill: Fill| {
            let (_, _, book) = audit(&parsed, DrawValues::both(0), 1, fill, None).unwrap();
            let index = parsed.0.keys().position(|k| k == ROOT).unwrap();
            audited_moves(&book.graph, ROOT, &parsed.0[ROOT], &book.known[index]).unwrap()[0]
                .as_ref()
                .map(|m| m.value)
        };
        assert_eq!(main(Fill::Off), Some(-100));
        assert_eq!(main(Fill::Bridge), Some(50));
    }

    #[test]
    fn bridge_replies_does_not_fill_after_unread_moves() {
        // 読みの値の無い 5i4h の行き先 A は補わない (補うと定跡の応手だけの甘い値になる)。
        let (summary, main) =
            bridge_audit(&[(ROOT, "5i4h", "main", ""), (B, "4h3h", "main", "50")]);
        assert_eq!((summary.reply_positions, main), (0, None));
    }

    #[test]
    fn bridge_replies_revive_does_not_use_flipped_child() {
        // bench 5i4h の直接の子局面は無く、反転した局面だけが元データにある。補う伝播は反転の辺を張らないので、
        // 復帰の判定も読みの値 -999 を使い、bench のまま残す。補わなければ反転した局面の値で alt に戻す。
        let rows = [
            (ROOT, "5i6h", "main", "0"),
            (ROOT, "5i4h", "bench", "-999"),
            (A_FLIPPED, "5i5h", "main", "-10"),
        ];
        for (bridge, expected) in [(true, "bench"), (false, "alt")] {
            let dir = tempfile::tempdir().unwrap();
            let mut args = test_args(dir.path());
            std::fs::write(&args.master, master(&rows)).unwrap();
            args.bridge_replies = bridge;
            args.revive_bench = true;
            args.apply = true;
            args.since = Some("t2".into());
            run_in_pool(args).unwrap();
            let text = std::fs::read_to_string(dir.path().join("moves.tsv")).unwrap();
            let role = super::super::master_table::parse_master(&text)
                .unwrap()
                .iter()
                .find(|r| r.get("key") == ROOT && r.get("move") == "5i4h")
                .map(|r| r.get("role").to_owned())
                .unwrap();
            assert_eq!(role, expected, "bridge {bridge}");
        }
    }

    #[test]
    fn bridge_table_lists_worsened_mains() {
        let dir = tempfile::tempdir().unwrap();
        let mut args = test_args(dir.path());
        std::fs::write(
            &args.master,
            master(&[(ROOT, "5i4h", "main", "50"), (B, "4h3h", "main", "-100")]),
        )
        .unwrap();
        args.bridge_replies = true;
        args.bridge_table = Some(dir.path().join("bridge.tsv"));
        args.draw_value_black = 0;
        args.line = 40;
        run_in_pool(args).unwrap();
        let text = std::fs::read_to_string(dir.path().join("bridge.tsv")).unwrap();
        let rows: Vec<&str> = text.lines().collect();
        assert_eq!(rows.len(), 2, "{text}");
        assert_eq!(rows[1], format!("{ROOT}\t1\tb\t5i4h\t50\t-100\t150\t5i4h\t-100\t50\t-100\t"));
    }

    fn bridge_row(key: &str, main: &str, drop: i32) -> BridgeFinding {
        BridgeFinding {
            key: key.into(),
            ply: "7".into(),
            main: main.into(),
            plain: 50,
            bridged: 50 - drop,
            best: main.into(),
            best_value: 50 - drop,
            weight: None,
        }
    }

    #[test]
    fn bridge_queue_preserves_root_side_main_and_options() {
        let dir = tempfile::tempdir().unwrap();
        let mut args = test_args(dir.path());
        args.bridge_depth = 8;
        args.bridge_priority = 321;
        args.bridge_opp_n = Some(3);
        args.bridge_stop = Some(90);
        args.bridge_rounds = Some(2);
        args.bridge_draw_black = Some(-70);
        args.bridge_draw_white = Some(-20);
        for (key, mv, side, id) in [
            (ROOT, "5i4h", "b", "18064834fcf08122_bridge_b"),
            (A, "5a5b", "w", "8c610a1b413a2d6e_bridge_w"),
        ] {
            let row = bridge_row(key, mv, 150);
            let line = bridge_queue_line(&row, 2, &args).unwrap();
            assert_eq!(line.root, format!("sfen {key} 7"));
            assert_eq!(line.own, side);
            assert_eq!(line.game, vec![vec![mv]]);
            assert!(line.roots.is_empty());
            assert!(!line.hold);
            assert_eq!((line.depth, line.priority), (8, 323));
            assert_eq!(line.id, id);
            assert_eq!(line.opts, args.bridge_opts());
            assert_eq!(
                line.memo.as_deref(),
                Some(
                    format!("bridge main={mv} plain=50 bridged=-100 best={mv} best_value=-100")
                        .as_str()
                )
            );
            assert_eq!(bridge_queue_line(&row, 100, &args).unwrap().priority, 420);
            line.check().unwrap();
        }
    }

    #[test]
    fn bridge_queue_excludes_latest_active_roots_before_ranking_and_limit() {
        let dir = tempfile::tempdir().unwrap();
        let mut args = test_args(dir.path());
        let rows = vec![bridge_row(ROOT, "5i4h", 150), bridge_row(B, "4h3h", 100)];
        let mut line = bridge_queue_line(&rows[0], 0, &args).unwrap();
        line.roots = vec![format!("sfen {B} 3")];
        let first = dir.path().join("first.jsonl");
        let last = dir.path().join("last.jsonl");
        std::fs::write(&first, refutation::format_queue(&[line.clone()]).unwrap()).unwrap();
        line.hold = true;
        std::fs::write(&last, refutation::format_queue(&[line.clone()]).unwrap()).unwrap();
        args.bridge_exclude_queue = vec![first.clone(), last.clone()];
        assert_eq!(bridge_queue(&rows, &args).unwrap().0.len(), 2);
        args.bridge_exclude_queue = vec![last, first.clone()];
        let (lines, excluded) = bridge_queue(&rows, &args).unwrap();
        assert!(lines.is_empty());
        assert_eq!(excluded, 2);
        line.hold = false;
        line.roots.clear();
        std::fs::write(&first, refutation::format_queue(&[line.clone()]).unwrap()).unwrap();
        args.bridge_exclude_queue = vec![first.clone()];
        args.bridge_max = Some(1);
        let (lines, excluded) = bridge_queue(&rows, &args).unwrap();
        assert_eq!(excluded, 1);
        assert_eq!(lines.len(), 1);
        assert!(lines[0].root.contains(B));
        assert_eq!(lines[0].priority, DEFAULT_PRIORITY);
        for (depth, own) in [(5, "b"), (6, "w")] {
            line.depth = depth;
            line.own = own.into();
            std::fs::write(&first, refutation::format_queue(&[line.clone()]).unwrap()).unwrap();
            assert_eq!(bridge_queue(&rows, &args).unwrap().1, 0);
        }
    }

    #[test]
    fn bridge_weights_sort_by_side_weight_drop_and_key_and_filter_table_and_queue() {
        use std::collections::HashMap;
        let dir = tempfile::tempdir().unwrap();
        let args = test_args(dir.path());
        let input = vec![
            bridge_row(ROOT, "5i4h", 150),
            bridge_row(A, "5a5b", 100),
            bridge_row(B, "4h3h", 100),
        ];
        let weights: SideWeights = [
            HashMap::from([(ROOT.into(), 0.2), (A.into(), 99.0), (B.into(), 0.5)]),
            HashMap::from([(A.into(), 0.5), (ROOT.into(), 99.0)]),
        ];
        let mut rows = input.clone();
        weight_bridge_findings(&mut rows, Some(&weights), 0.2);
        let mut tied = [A, B];
        tied.sort();
        assert_eq!(
            rows.iter().map(|r| r.key.as_str()).collect::<Vec<_>>(),
            [tied[0], tied[1], ROOT]
        );
        rows.iter_mut().find(|r| r.key == B).unwrap().bridged = -200;
        weight_bridge_findings(&mut rows, Some(&weights), 0.3);
        assert_eq!(rows.iter().map(|r| r.key.as_str()).collect::<Vec<_>>(), [B, A]);
        let table = format_bridge_table(&rows);
        assert!(table.lines().next().unwrap().ends_with("\tweight"));
        assert!(table.lines().skip(1).all(|r| r.ends_with("\t0.500000")));
        assert_eq!(bridge_queue(&rows, &args).unwrap().0.len(), 2);
        weight_bridge_findings(&mut rows, Some(&weights), 0.6);
        assert_eq!(format_bridge_table(&rows).lines().count(), 1);
        assert!(bridge_queue(&rows, &args).unwrap().0.is_empty());
        let mut rows = input;
        weight_bridge_findings(&mut rows, None, 1.0);
        assert_eq!(rows[0].key, ROOT);
        assert_eq!(rows.len(), 3);
        assert!(format_bridge_table(&rows).lines().skip(1).all(|r| r.ends_with('\t')));
    }

    #[test]
    fn bridge_enqueue_requires_bridge_replies_and_valid_options() {
        #[derive(clap::Parser, Debug)]
        struct Cli {
            #[command(flatten)]
            args: AuditArgs,
        }
        use clap::Parser;
        let base = [
            "audit",
            "--master",
            "moves.tsv",
            "--table",
            "audit.tsv",
            "--bridge-enqueue-out",
            "queue.jsonl",
        ];
        assert_eq!(
            Cli::try_parse_from(base).unwrap_err().kind(),
            clap::error::ErrorKind::MissingRequiredArgument
        );
        let args = Cli::try_parse_from(base.into_iter().chain([
            "--bridge-replies",
            "--bridge-draw-black",
            "-70",
            "--bridge-draw-white",
            "-10",
        ]))
        .unwrap()
        .args;
        assert!(args.bridge_table.is_none());
        assert_eq!(args.bridge_depth, 6);
        assert_eq!(args.bridge_priority, DEFAULT_PRIORITY);
        assert_eq!(args.bridge_exclude_min_depth, 6);
        args.bridge_opts().check().unwrap();
        for extra in [["--bridge-depth", "999"], ["--bridge-priority", "1000000"]] {
            assert!(
                Cli::try_parse_from(base.into_iter().chain(["--bridge-replies"]).chain(extra))
                    .is_err()
            );
        }
        let args = Cli::try_parse_from(base.into_iter().chain([
            "--bridge-replies",
            "--bridge-stop",
            "-1",
        ]))
        .unwrap()
        .args;
        assert!(args.bridge_opts().check().is_err());
    }

    #[test]
    fn bridge_outputs_accept_frequency_alone_and_with_refutation() {
        let dir = tempfile::tempdir().unwrap();
        let freq = dir.path().join("freq.db");
        std::fs::write(&freq, "#YANEURAOU-DB2016 1.00\n").unwrap();
        std::fs::write(
            dir.path().join("moves.tsv"),
            master(&[(ROOT, "5i4h", "main", "50"), (B, "4h3h", "main", "-100")]),
        )
        .unwrap();
        for (table, queue, refutation) in [
            (true, false, false),
            (false, true, false),
            (true, true, true),
        ] {
            let mut args = test_args(dir.path());
            args.bridge_replies = true;
            args.weight.opp_freq = Some(freq.clone());
            args.bridge_table = table.then(|| dir.path().join("bridge.tsv"));
            args.bridge_enqueue_out = queue.then(|| dir.path().join("bridge.jsonl"));
            args.refutation_table = refutation.then(|| dir.path().join("refutation.tsv"));
            run_in_pool(args).unwrap();
            if table {
                assert!(
                    std::fs::read_to_string(dir.path().join("bridge.tsv"))
                        .unwrap()
                        .lines()
                        .nth(1)
                        .unwrap()
                        .ends_with("\t0.000000")
                );
            }
            if queue {
                assert_eq!(
                    std::fs::read_to_string(dir.path().join("bridge.jsonl"))
                        .unwrap()
                        .lines()
                        .count(),
                    1
                );
            }
        }
    }

    #[test]
    fn bridge_enqueue_works_without_bridge_table_and_rejects_collisions() {
        let dir = tempfile::tempdir().unwrap();
        let mut args = test_args(dir.path());
        std::fs::write(
            &args.master,
            master(&[(ROOT, "5i4h", "main", "50"), (B, "4h3h", "main", "-100")]),
        )
        .unwrap();
        args.bridge_replies = true;
        let out = dir.path().join("bridge.jsonl");
        args.bridge_enqueue_out = Some(out.clone());
        run_in_pool(args).unwrap();
        let mut count = 0;
        read_checked_lines(&out, |line, _, _| {
            assert_eq!(line.root, format!("sfen {ROOT} 1"));
            count += 1;
            Ok(())
        })
        .unwrap();
        assert_eq!(count, 1);
        for collision in [
            out.clone(),
            dir.path().join("audit.tsv"),
            dir.path().join("moves.tsv"),
        ] {
            let mut args = test_args(dir.path());
            args.bridge_replies = true;
            args.bridge_enqueue_out = Some(collision);
            args.bridge_exclude_queue = vec![out.clone()];
            assert!(run_in_pool(args).is_err());
        }
    }

    #[test]
    fn bad_bridge_exclude_queue_writes_no_outputs() {
        let dir = tempfile::tempdir().unwrap();
        let mut args = test_args(dir.path());
        std::fs::write(
            &args.master,
            master(&[(ROOT, "5i4h", "main", "50"), (B, "4h3h", "main", "-100")]),
        )
        .unwrap();
        args.bridge_replies = true;
        args.bridge_table = Some(dir.path().join("bridge.tsv"));
        args.bridge_enqueue_out = Some(dir.path().join("bridge.jsonl"));
        args.bridge_exclude_queue = vec![dir.path().join("missing.jsonl")];
        assert!(run_in_pool(args).is_err());
        for name in ["audit.tsv", "bridge.tsv", "bridge.jsonl"] {
            assert!(!dir.path().join(name).exists(), "{name}");
        }
    }

    #[test]
    fn bridge_queue_line_rejects_rows_without_ply() {
        let dir = tempfile::tempdir().unwrap();
        let args = test_args(dir.path());
        for ply in ["", "0"] {
            let mut row = bridge_row(ROOT, "5i4h", 150);
            row.ply = ply.into();
            let err = bridge_queue_line(&row, 0, &args).unwrap_err();
            assert!(format!("{err:#}").contains("手数"), "{err:#}");
        }
    }

    #[test]
    fn fill_replies_propagates_through_missing_opponent_position() {
        // A (後手番) は元データに無い。A の応手 5a5b で着く B の読みの値が ROOT の main に届く。
        let rows = [(ROOT, "5i4h", "main", ""), (B, "4h3h", "main", "50")];
        let (summary, main) = fill_audit(&rows);
        assert_eq!((summary.reply_positions, main), (1, Some(50)));
        let (_, summary) = run_audit(&master(&rows), 1);
        assert_eq!((summary.reply_positions, summary.unknown_main), (0, [1, 0]));
    }

    #[test]
    fn fill_replies_keeps_read_values() {
        // 読みの値のある手が A に着くなら、定跡の応手だけで決まる甘い値で置き換えない。
        let (summary, main) =
            fill_audit(&[(ROOT, "5i4h", "main", "10"), (B, "4h3h", "main", "50")]);
        assert_eq!((summary.reply_positions, main), (0, Some(10)));
        // 別の局面の読みの値のある手が A に着くときも補わない。
        let c = "4k4/9/9/9/9/9/9/6K2/9 b -";
        let (summary, main) = fill_audit(&[
            (ROOT, "5i4h", "main", ""),
            (c, "3h4h", "main", "10"),
            (B, "4h3h", "main", "50"),
        ]);
        assert_eq!((summary.reply_positions, main), (0, None));
    }

    #[test]
    fn fill_replies_keeps_smallest_ply_of_parents() {
        // ROOT (1 手目) と c (9 手目) の読みの値の無い手が同じ A に着く。A は 1 つだけ補い、手数は小さい方。
        let c = "4k4/9/9/9/9/9/9/6K2/9 b -";
        let text = master(&[
            (ROOT, "5i4h", "main", ""),
            (c, "3h4h", "main", ""),
            (B, "4h3h", "main", "50"),
        ]);
        let (mut positions, _) = parse_master_rows(text.as_bytes()).unwrap();
        positions.get_mut(c).unwrap().ply = "9".into();
        let replies = reply_positions(&positions, Fill::Unread, &FixedLeaves::new()).unwrap();
        assert_eq!(replies.keys().collect::<Vec<_>>(), vec![A]);
        assert_eq!(replies[A].ply, "2");
    }

    #[test]
    fn fill_replies_skips_flipped_destinations_of_book_moves() {
        // d の 5b6b の行き先 (A を反転した局面) は元データに無いので、A を補うと book_backprop がその辺を A に
        // 張り替え、反転で合流する。そのため A も、A を反転した局面も補わない。
        let d = "9/4k4/9/9/9/9/9/9/4K4 w -";
        let (summary, main) = fill_audit(&[
            (ROOT, "5i4h", "main", ""),
            (d, "5b6b", "main", ""),
            (B, "4h3h", "main", "50"),
        ]);
        assert_eq!((summary.reply_positions, main), (0, None));
    }

    #[test]
    fn fill_replies_does_not_reach_flipped_positions() {
        // B に値の分かる手が無く、反転した B にあるとき、A の応手を反転した B へ張り替えさせない。
        let flipped = rshogi_book::flipped_key(&format!("{B} 1")).unwrap();
        let flipped_b = strip_ply(&flipped);
        let (summary, main) = fill_audit(&[
            (ROOT, "5i4h", "main", ""),
            (B, "4h3h", "main", ""),
            (flipped_b, "6b6c", "main", "30"),
        ]);
        assert_eq!((summary.reply_positions, main), (0, None));
    }

    #[test]
    fn rejects_non_canonical_keys() {
        // 正規の表記は持ち駒を飛・角・金・銀・桂・香・歩の順に並べる。
        let text = master(&[("4k4/9/9/9/9/9/9/9/4K4 b PG", "5i5h", "main", "0")]);
        let error = run_audit_with(&text, 1, DrawValues::both(0)).unwrap_err();
        assert!(error.to_string().contains("正規の SFEN"), "{error}");
    }

    #[test]
    fn revive_bench_connects_chains_of_bench_only_positions_in_one_run() {
        // ROOT → A (後手番、控えだけ) → B (先手番、控えだけ) → C (後手番、main)。
        const C: &str = "9/4k4/9/9/9/9/5K3/9/9 w -";
        let dir = tempfile::tempdir().unwrap();
        let mut args = test_args(dir.path());
        std::fs::write(
            &args.master,
            master(&[
                (ROOT, "5i4h", "main", "0"),
                (A, "5a5b", "bench", "-300"),
                (A, "5a4a", "bench", "-100"),
                (A, "5a6a", "bench", "-700"),
                (B, "4h4g", "bench", "300"),
                (C, "5b5a", "main", "-40"),
            ]),
        )
        .unwrap();
        let db = dir.path().join("audit.db");
        (args.revive_bench, args.demote_alts, args.apply, args.out_db) =
            (true, true, true, Some(db.clone()));
        args.since = Some("確認".into());
        let path = args.master.clone();
        run(args).unwrap();
        let rows = parse_master(&std::fs::read_to_string(path).unwrap()).unwrap();
        let role = |key: &str, mv: &str| {
            rows.iter()
                .find(|r| r.get("key") == key && r.get("move") == mv)
                .unwrap()
                .get("role")
                .to_owned()
        };
        // 読んだ時点の値の 1 位 5a4a をいったん main にするが、先を伝播すると 5a5b が 1 位なので同じ実行で main が
        // 替わる。値の悪い 5a6a は伝播の後で控えに戻る。
        assert_eq!(role(A, "5a5b"), "main");
        assert_eq!(role(A, "5a4a"), "alt");
        assert_eq!(role(A, "5a6a"), "bench");
        assert_eq!(role(B, "4h4g"), "main");
        let db = std::fs::read_to_string(db).unwrap();
        // C の読み (先手から +40) が B・A を通って ROOT まで伝わり、depth の列は伝播を示す。
        assert!(db.contains(&format!("sfen {ROOT} 1\n5i4h none 40 2 2\n")), "{db}");
        assert!(db.contains(&format!("sfen {C} 1\n5b5a none -40 1 2\n")), "{db}");
    }

    #[test]
    fn revive_bench_with_propagated_switch_replaces_the_direct_main_with_the_propagated_best() {
        const C: &str = "9/4k4/9/9/9/9/5K3/9/9 w -";
        let dir = tempfile::tempdir().unwrap();
        let mut args = test_args(dir.path());
        std::fs::write(
            &args.master,
            master(&[
                (ROOT, "5i4h", "main", "0"),
                (A, "5a5b", "bench", "-300"),
                (A, "5a4a", "bench", "-100"),
                (A, "5a6a", "bench", "-700"),
                (B, "4h4g", "bench", "300"),
                (C, "5b5a", "main", "-40"),
            ]),
        )
        .unwrap();
        let db = dir.path().join("audit.db");
        (args.switch_rule, args.line, args.draw_value_white) = (SwitchRule::Propagated, 40, 70);
        (args.revive_bench, args.demote_alts, args.replace_curated) = (true, true, true);
        (args.opp_bench, args.opp_joins, args.bridge_replies) = (true, true, true);
        (args.apply, args.out_db) = (true, Some(db.clone()));
        args.since = Some("確認".into());
        let path = args.master.clone();
        run(args).unwrap();
        let rows = parse_master(&std::fs::read_to_string(path).unwrap()).unwrap();
        let role = |key: &str, mv: &str| {
            rows.iter()
                .find(|r| r.get("key") == key && r.get("move") == mv)
                .unwrap()
                .get("role")
                .to_owned()
        };
        // 仮の main 5a4a は直接の読みで、伝播した 5a5b が上回るので置換する。局面の値は 5a5b の先の値。
        assert_eq!(role(A, "5a4a"), "alt");
        assert_eq!(role(A, "5a5b"), "main");
        assert_eq!(role(A, "5a6a"), "bench");
        let db = std::fs::read_to_string(db).unwrap();
        assert!(db.contains(&format!("sfen {ROOT} 1\n5i4h none 40 2 2\n")), "{db}");
    }

    #[test]
    fn revive_bench_keeps_bench_only_positions_without_replaceable_values() {
        let dir = tempfile::tempdir().unwrap();
        let mut args = test_args(dir.path());
        std::fs::write(
            &args.master,
            master(&[
                (ROOT, "5i4h", "main", "0"),
                (A, "5a5b", "bench", ""),
                (A, "5a4a", "record", "50"),
            ]),
        )
        .unwrap();
        (args.revive_bench, args.apply) = (true, true);
        args.since = Some("確認".into());
        let path = args.master.clone();
        let before = std::fs::read_to_string(&path).unwrap();
        run(args).unwrap();
        assert_eq!(std::fs::read_to_string(path).unwrap(), before);
    }

    fn test_args(dir: &Path) -> AuditArgs {
        AuditArgs {
            master: dir.join("moves.tsv"),
            apply: false,
            replace_curated: true,
            demote_alts: false,
            revive_bench: false,
            bad_eval: -150,
            since: None,
            schema: None,
            table: dir.join("audit.tsv"),
            line: 1,
            switch_rule: SwitchRule::Line,
            single: switch::test_args(),
            deep_plies: None,
            deep: DeepArgs {
                deep_opp_freq: None,
                deep_min_games: 3,
            },
            demote_line: 100,
            draw_value_black: -70,
            draw_value_white: 0,
            out_db: None,
            refutation_table: None,
            refutation_margin: 1,
            enqueue_out: None,
            refutation_depth: 2,
            refutation_max: None,
            priority: 100,
            fill_replies: false,
            bridge_replies: false,
            opp_records: false,
            opp_bench: false,
            opp_joins: false,
            with_bench: false,
            with_joins: false,
            bridge_table: None,
            bridge_enqueue_out: None,
            bridge_depth: 6,
            bridge_max: None,
            bridge_priority: DEFAULT_PRIORITY,
            bridge_opp_n: None,
            bridge_stop: None,
            bridge_rounds: None,
            bridge_draw_black: None,
            bridge_draw_white: None,
            bridge_exclude_queue: Vec::new(),
            bridge_exclude_min_depth: 6,
            weight: WeightArgs {
                opp_freq: None,
                min_games: 3,
                max_ply: 80,
                weight_floor: 1e-5,
                min_weight: 0.0,
                opp_book: None,
                opp_book_diff: 30,
                opp_book_best: 0.9,
                opp_book_first: false,
            },
            threads: 1,
        }
    }

    fn replacement_fixture() -> String {
        let text = master(&[
            (ROOT, "5i6h", "main", "10"),
            (ROOT, "5i4h", "alt", "0"),
            (ROOT, "5i5h", "record", "999"),
            (A, "5a5b", "main", "-80"),
        ]);
        let mut rows = super::super::master_table::parse_master(&text).unwrap();
        rows[0].set("tier", "curated".into());
        rows[0].set("note", "元の注記".into());
        format_master(&rows)
    }

    #[test]
    fn lightweight_audit_matches_full_rows_outputs() {
        let dir = tempfile::tempdir().unwrap();
        let mut rows = parse_master(&replacement_fixture()).unwrap();
        rows[0].set("evals", "100".into());
        let original = format_master(&rows);
        let path = dir.path().join("moves.tsv");
        std::fs::write(&path, &original).unwrap();
        for (name, demote_alts) in [("light", false), ("full", true)] {
            let mut args = test_args(dir.path());
            args.demote_alts = demote_alts;
            args.table = dir.path().join(format!("{name}.tsv"));
            args.out_db = Some(dir.path().join(format!("{name}.db")));
            args.refutation_table = Some(dir.path().join(format!("{name}.refutation.tsv")));
            args.enqueue_out = Some(dir.path().join(format!("{name}.jsonl")));
            run(args).unwrap();
        }
        for suffix in ["tsv", "db", "refutation.tsv", "jsonl"] {
            assert_eq!(
                std::fs::read(dir.path().join(format!("light.{suffix}"))).unwrap(),
                std::fs::read(dir.path().join(format!("full.{suffix}"))).unwrap(),
                "{suffix}"
            );
        }
        assert_eq!(
            std::fs::read_to_string(dir.path().join("light.refutation.tsv"))
                .unwrap()
                .lines()
                .count(),
            2
        );
        assert_eq!(
            std::fs::read_to_string(dir.path().join("light.jsonl")).unwrap().lines().count(),
            1
        );
        assert_eq!(std::fs::read_to_string(path).unwrap(), original);
    }

    #[test]
    fn lightweight_audit_rejects_duplicate_record_moves() {
        let dir = tempfile::tempdir().unwrap();
        for roles in [
            ["record", "record"],
            ["main", "record"],
            ["record", "main"],
            ["alt", "record"],
            ["record", "alt"],
        ] {
            let other_role = if roles.contains(&"main") {
                "alt"
            } else {
                "main"
            };
            let text = master(&[
                (ROOT, "5i6h", other_role, "10"),
                (ROOT, "5i4h", roles[0], "0"),
                (ROOT, "5i4h", roles[1], "0"),
            ]);
            std::fs::write(dir.path().join("moves.tsv"), text).unwrap();
            for demote_alts in [false, true] {
                let mut args = test_args(dir.path());
                args.demote_alts = demote_alts;
                let error = run(args).unwrap_err().to_string();
                assert!(error.contains("同じ手の行が重なっています"), "{roles:?}: {error}");
            }
            assert!(!dir.path().join("audit.tsv").exists());
        }
    }

    #[test]
    fn curated_records_protect_replacements_without_retaining_rows() {
        let text = replacement_fixture();
        let positions = parse_master_rows(text.as_bytes()).unwrap();
        let (findings, _, _) = audit(&positions, DrawValues::both(0), 1, Fill::Off, None).unwrap();
        let mut rows = parse_master(&text).unwrap();
        rows[0].set("tier", "wide".into());
        rows[2].set("tier", "curated".into());
        let (_, expected) =
            plan_replacements(&rows, &BTreeSet::new(), &findings, &Schema::default(), "tag", false)
                .unwrap();
        rows.retain(|row| row.get("role") != "record");
        let (_, actual) = plan_replacements(
            &rows,
            &BTreeSet::from([ROOT.to_owned()]),
            &findings,
            &Schema::default(),
            "tag",
            false,
        )
        .unwrap();
        assert_eq!(actual, expected);
        assert_eq!(actual.skipped_curated, 1);
    }

    #[test]
    fn propagated_best_inherits_curated_tier_and_preserves_other_columns() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("moves.tsv");
        let text = replacement_fixture();
        std::fs::write(&path, &text).unwrap();
        let (findings, _) = run_audit(&text, 40);
        assert_eq!(findings.len(), 1);
        let (changes, summary) = plan_replacements(
            &parse_master(&text).unwrap(),
            &BTreeSet::new(),
            &findings,
            &Schema::default(),
            "tag",
            true,
        )
        .unwrap();
        assert_eq!(summary.replaced, [1, 0]);
        assert_eq!(summary.curated, 1);
        let mut rewritten = parse_master(&text).unwrap();
        rewrite_rows(&mut rewritten, &changes);
        write_master(&path, text.as_bytes(), &rewritten).unwrap();
        let after = std::fs::read_to_string(path).unwrap();
        let original = super::super::master_table::parse_master(&text).unwrap();
        let rows = super::super::master_table::parse_master(&after).unwrap();
        super::super::master_table::validate(&rows).unwrap();
        assert_eq!((rows[0].get("role"), rows[0].get("tier")), ("alt", "wide"));
        assert_eq!((rows[1].get("role"), rows[1].get("tier")), ("main", "curated"));
        assert_eq!(
            rows[0].get("note"),
            "元の注記。tag: 伝播後の 1 位でないので main から alt (curated から wide)"
        );
        assert_eq!(rows[1].get("note"), "tag: 伝播後の 1 位なので alt から main");
        for (before, after) in original.iter().zip(&rows) {
            for column in COLUMNS.into_iter().filter(|c| !["role", "tier", "note"].contains(c)) {
                assert_eq!(before.get(column), after.get(column), "{column}");
            }
        }
        assert_eq!(original[2..], rows[2..]);
    }

    #[test]
    fn eval_best_and_protected_source_are_not_replaced() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("moves.tsv");
        let text = replacement_fixture();
        std::fs::write(&path, &text).unwrap();
        let (mut findings, _) = run_audit(&text, 40);
        findings[0].best.origin = Origin::Eval;
        let (changes, summary) = plan_replacements(
            &parse_master(&text).unwrap(),
            &BTreeSet::new(),
            &findings,
            &Schema::default(),
            "tag",
            true,
        )
        .unwrap();
        assert!(changes.is_empty());
        assert_eq!(summary.eval, 1);
        findings[0].best.origin = Origin::Propagated;
        super::super::schema::test_schema(dir.path());
        std::fs::write(
            dir.path().join("sources.tsv"),
            "source\tdescription\treplaceable\nread\t保護\t0\n",
        )
        .unwrap();
        let schema = Schema::load(Some(dir.path())).unwrap();
        let (changes, summary) = plan_replacements(
            &parse_master(&text).unwrap(),
            &BTreeSet::new(),
            &findings,
            &schema,
            "tag",
            true,
        )
        .unwrap();
        assert!(changes.is_empty());
        assert_eq!(summary.protected, 1);
        for mv in ["5i5h", "missing"] {
            findings[0].best.mv = mv.into();
            let (changes, summary) = plan_replacements(
                &parse_master(&text).unwrap(),
                &BTreeSet::new(),
                &findings,
                &Schema::default(),
                "tag",
                true,
            )
            .unwrap();
            assert!(changes.is_empty());
            assert_eq!(summary.missing, 1);
        }
        assert_eq!(std::fs::read_to_string(path).unwrap(), text);
    }

    #[test]
    fn curated_rows_require_opt_in_even_when_record() {
        for index in [0, 2] {
            let mut rows = parse_master(&replacement_fixture()).unwrap();
            rows[0].set("tier", "wide".into());
            rows[index].set("tier", "curated".into());
            let (findings, _) = run_audit(&format_master(&rows), 40);
            let (changes, summary) = plan_replacements(
                &rows,
                &BTreeSet::new(),
                &findings,
                &Schema::default(),
                "tag",
                false,
            )
            .unwrap();
            assert!(changes.is_empty());
            assert_eq!(summary.skipped_curated, 1);
            let (changes, summary) = plan_replacements(
                &rows,
                &BTreeSet::new(),
                &findings,
                &Schema::default(),
                "tag",
                true,
            )
            .unwrap();
            assert_eq!(changes.len(), 2);
            assert_eq!(summary.replaced, [1, 0]);
        }
    }

    #[test]
    fn rewrite_checks_concurrent_changes_and_normalizes_line_endings() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("moves.tsv");
        let original = replacement_fixture().replace('\n', "\r\n");
        let rows = parse_master(&original).unwrap();
        std::fs::write(&path, &original).unwrap();
        write_master(&path, original.as_bytes(), &rows).unwrap();
        assert_eq!(std::fs::read_to_string(&path).unwrap(), format_master(&rows));
        let concurrent = format!("{} ", format_master(&rows));
        std::fs::write(&path, &concurrent).unwrap();
        assert!(write_master(&path, original.as_bytes(), &rows).is_err());
        assert_eq!(std::fs::read_to_string(&path).unwrap(), concurrent);
        let mut invalid = rows.clone();
        invalid[1].set("role", "main".into());
        assert!(write_master(&path, concurrent.as_bytes(), &invalid).is_err());
        assert_eq!(std::fs::read_to_string(&path).unwrap(), concurrent);
    }

    #[test]
    fn multiple_replacements_include_white_and_flipped_destination() {
        let dir = tempfile::tempdir().unwrap();
        let mut rows = parse_master(&replacement_fixture()).unwrap();
        let black_rows = rows.clone();
        for row in &black_rows {
            let mut flipped = row.clone();
            let key = rshogi_book::flipped_key(&format!("{} 1", row.get("key"))).unwrap();
            flipped.set("key", strip_ply(&key).into());
            let mv: String = row
                .get("move")
                .chars()
                .map(|c| match c {
                    '1'..='9' => char::from(b'0' + 10 - (c as u8 - b'0')),
                    'a'..='i' => char::from(b'a' + b'i' - c as u8),
                    _ => c,
                })
                .collect();
            flipped.set("move", mv);
            rows.push(flipped);
        }
        std::fs::write(dir.path().join("moves.tsv"), format_master(&rows)).unwrap();
        let mut args = test_args(dir.path());
        args.apply = true;
        args.since = Some("tag".into());
        args.line = 40;
        args.demote_line = 40;
        run(args).unwrap();
        let text = std::fs::read_to_string(dir.path().join("moves.tsv")).unwrap();
        assert!(run_audit(&text, 40).0.is_empty());
        let updated = parse_master(&text).unwrap();
        assert_eq!(updated.iter().filter(|r| r.get("note").contains("alt から main")).count(), 2);

        let text = master(&[
            (ROOT, "5i6h", "main", "-100"),
            (ROOT, "5i4h", "alt", ""),
            (A_FLIPPED, "5i5h", "main", "30"),
        ]);
        let (findings, _) = run_audit(&text, 40);
        assert_eq!(findings.len(), 1);
        let mut rows = parse_master(&text).unwrap();
        let (changes, _) =
            plan_replacements(&rows, &BTreeSet::new(), &findings, &Schema::default(), "tag", true)
                .unwrap();
        rewrite_rows(&mut rows, &changes);
        assert_eq!(rows[1].get("role"), "main");
        assert!(run_audit(&format_master(&rows), 40).0.is_empty());
    }

    #[test]
    fn bench_revival_respects_mover_draw_in_asymmetric_cycle() {
        let dir = tempfile::tempdir().unwrap();
        let c = super::super::model::child(B, "4h3h").unwrap();
        let d = super::super::model::child(&c, "5b5a").unwrap();
        let text = master(&[
            (ROOT, "5i6h", "main", "-30"),
            (ROOT, "5i4h", "bench", "999"),
            (A, "5a6a", "main", "30"),
            (A, "5a5b", "alt", "0"),
            (B, "4h5h", "main", "-50"),
            (B, "4h3h", "alt", "0"),
            (&c, "5b5a", "main", "0"),
            (&d, "3h4h", "main", "0"),
        ]);
        let positions = parse_master_rows(text.as_bytes()).unwrap();
        let draws = DrawValues {
            black: -70,
            white: 0,
        };
        let (_, _, book) = audit(&positions, draws, 15, Fill::Off, None).unwrap();
        let mut rows = parse_master(&text).unwrap();
        let target = bench_target(&rows[1], &book.graph).unwrap().unwrap();
        let naive = -book
            .graph
            .moves(target.0)
            .filter(|m| m.usable)
            .map(|m| m.new + i32::from(m.tie_lowered))
            .max()
            .unwrap();
        assert_eq!(naive, -30);
        assert_eq!(evaluate_edges(&book.graph, draws, &[target]).unwrap(), [-50]);
        let mut args = test_args(dir.path());
        args.draw_value_black = -70;
        args.draw_value_white = 0;
        args.demote_line = 15;
        let summary = revive_bench(
            &mut rows,
            &positions.0,
            &mut AuditedEdgeValues::new(&book, draws),
            &BTreeMap::new(),
            &Schema::default(),
            &args,
        )
        .unwrap();
        assert_eq!(summary.revived, [0, 0]);
        assert_eq!(rows[1].get("role"), "bench");
    }

    #[test]
    fn cli_separates_replacement_and_demotion_thresholds() {
        #[derive(clap::Parser)]
        struct Cli {
            #[command(flatten)]
            args: AuditArgs,
        }
        use clap::Parser;
        let base = ["audit", "--master", "moves.tsv", "--table", "audit.tsv"];
        let defaults = Cli::try_parse_from(base).unwrap().args;
        assert_eq!((defaults.line, defaults.demote_line), (40, 100));
        assert!(!defaults.opp_records);
        assert!(!defaults.opp_joins);
        let combined = Cli::try_parse_from(base.into_iter().chain([
            "--opp-records",
            "--opp-joins",
            "--bridge-replies",
            "--deep-plies",
            "2",
            "--deep-opp-freq",
            "frequency.db",
            "--revive-bench",
            "--demote-alts",
        ]))
        .unwrap()
        .args;
        assert!(combined.opp_records);
        assert!(combined.opp_joins);
        assert!(combined.bridge_replies);

        let custom = Cli::try_parse_from(base.into_iter().chain(["--demote-line", "70"]))
            .unwrap()
            .args;
        assert_eq!((custom.line, custom.demote_line), (40, 70));
    }

    #[test]
    fn cli_deep_plies_requires_positive_value() {
        #[derive(clap::Parser, Debug)]
        struct Cli {
            #[command(flatten)]
            args: AuditArgs,
        }
        use clap::Parser;
        let base = ["audit", "--master", "moves.tsv", "--table", "audit.tsv"];
        assert!(Cli::try_parse_from(base).unwrap().args.deep_plies.is_none());
        assert_eq!(
            Cli::try_parse_from(base.into_iter().chain(["--deep-plies", "0"]))
                .unwrap_err()
                .kind(),
            clap::error::ErrorKind::ValueValidation
        );
        let args = Cli::try_parse_from(base.into_iter().chain(["--deep-plies", "1"])).unwrap().args;
        assert_eq!(args.deep_plies, Some(1));
    }

    #[test]
    fn standalone_revival_dry_run_matches_apply_with_default_demote_line() {
        let dir = tempfile::tempdir().unwrap();
        let text = master(&[
            (ROOT, "5i6h", "main", "100"),
            (ROOT, "5i4h", "bench", "1"),
            (ROOT, "5i5h", "bench", "0"),
        ]);
        for apply in [false, true] {
            let mut args = test_args(dir.path());
            std::fs::write(&args.master, &text).unwrap();
            args.revive_bench = true;
            args.apply = apply;
            args.since = Some("tag".into());
            args.line = 40;
            let result = run_with_revivals(args).unwrap();
            assert_eq!(result.revived, [1, 0]);
            let saved = std::fs::read_to_string(dir.path().join("moves.tsv")).unwrap();
            if apply {
                let rows = parse_master(&saved).unwrap();
                assert_eq!(rows[1].get("role"), "alt");
                assert_eq!(rows[2].get("role"), "bench");
            } else {
                assert_eq!(saved, text);
            }
        }
    }

    #[test]
    fn curated_bench_without_curated_main_is_counted_and_kept() {
        let dir = tempfile::tempdir().unwrap();
        let text = master(&[
            (ROOT, "5i6h", "main", "0"),
            (ROOT, "5i4h", "bench", "0"),
            (ROOT, "5i5h", "record", "0"),
        ]);
        let mut rows = parse_master(&text).unwrap();
        rows[1].set("tier", "curated".into());
        rows[2].set("tier", "curated".into());
        let text = format_master(&rows);
        let positions = parse_master_rows(text.as_bytes()).unwrap();
        let (_, _, book) = audit(&positions, DrawValues::both(0), 40, Fill::Off, None).unwrap();
        let mut args = test_args(dir.path());
        args.replace_curated = true;
        let summary = revive_bench(
            &mut rows,
            &positions.0,
            &mut AuditedEdgeValues::new(
                &book,
                DrawValues {
                    black: -70,
                    white: 0,
                },
            ),
            &BTreeMap::new(),
            &Schema::default(),
            &args,
        )
        .unwrap();
        assert_eq!(summary.revived, [0, 0]);
        assert_eq!(summary.curated_without_main, 1);
        master_table::validate(&rows).unwrap();
        std::fs::write(&args.master, &text).unwrap();
        args.revive_bench = true;
        args.apply = true;
        args.since = Some("tag".into());
        run(args).unwrap();
        assert_eq!(std::fs::read_to_string(dir.path().join("moves.tsv")).unwrap(), text);
    }

    #[test]
    fn bench_revival_thresholds_protection_and_apply() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("moves.tsv");
        for (main, bench, child, expected) in [
            ("100", "61", None, "alt"),
            ("100", "60", None, "bench"),
            ("-140", "-150", None, "bench"),
            ("100", "", None, "bench"),
            ("100", "999", Some("0"), "bench"),
            ("100", "-999", Some("-100"), "alt"),
        ] {
            for apply in [false, true] {
                for enabled in [false, true] {
                    let mut input =
                        vec![(ROOT, "5i6h", "main", main), (ROOT, "5i4h", "bench", bench)];
                    if let Some(child) = child {
                        input.push((A, "5a5b", "main", child));
                    }
                    let text = master(&input);
                    std::fs::write(&path, &text).unwrap();
                    let mut args = test_args(dir.path());
                    args.apply = apply;
                    args.revive_bench = enabled;
                    args.demote_alts = true;
                    args.line = 40;
                    args.demote_line = 40;
                    args.since = Some("tag".into());
                    run(args).unwrap();
                    let updated = parse_master(&std::fs::read_to_string(&path).unwrap()).unwrap();
                    assert_eq!(
                        updated[1].get("role"),
                        if apply && enabled { expected } else { "bench" }
                    );
                    if updated[1].get("role") == "alt" {
                        assert!(
                            updated[1]
                                .get("note")
                                .starts_with("tag: 値が戻ったので bench から alt (")
                        );
                    }
                }
            }
        }
        let text = master(&[
            (ROOT, "5i6h", "main", "100"),
            (ROOT, "5i4h", "bench", "100"),
        ]);
        let positions = parse_master_rows(text.as_bytes()).unwrap();
        let (_, _, book) = audit(&positions, DrawValues::both(0), 40, Fill::Off, None).unwrap();
        for curated in [false, true] {
            let mut rows = parse_master(&text).unwrap();
            if curated {
                rows[0].set("tier", "curated".into());
            } else {
                rows[1].set("source", "protected".into());
            }
            let mut args = test_args(dir.path());
            args.line = 40;
            args.demote_line = 40;
            args.replace_curated = false;
            assert_eq!(
                revive_bench(
                    &mut rows,
                    &positions.0,
                    &mut AuditedEdgeValues::new(
                        &book,
                        DrawValues {
                            black: -70,
                            white: 0
                        }
                    ),
                    &BTreeMap::new(),
                    &Schema::default(),
                    &args
                )
                .unwrap()
                .revived,
                [0, 0]
            );
            if curated {
                args.replace_curated = true;
                assert_eq!(
                    revive_bench(
                        &mut rows,
                        &positions.0,
                        &mut AuditedEdgeValues::new(
                            &book,
                            DrawValues {
                                black: -70,
                                white: 0
                            }
                        ),
                        &BTreeMap::new(),
                        &Schema::default(),
                        &args
                    )
                    .unwrap()
                    .revived,
                    [1, 0]
                );
            }
        }
    }

    #[test]
    fn bench_revival_uses_flipped_children_and_counts_both_sides() {
        let dir = tempfile::tempdir().unwrap();
        let white = "4k4/9/9/9/9/9/9/9/4K4 w -";
        let text = master(&[
            (ROOT, "5i6h", "main", "0"),
            (ROOT, "5i4h", "bench", "-999"),
            (A_FLIPPED, "5i5h", "main", "-10"),
            (white, "5a6b", "main", "0"),
            (white, "5a4b", "bench", "10"),
        ]);
        let positions = parse_master_rows(text.as_bytes()).unwrap();
        let (_, _, book) = audit(&positions, DrawValues::both(0), 40, Fill::Off, None).unwrap();
        let mut rows = parse_master(&text).unwrap();
        assert_eq!(
            evaluate_edges(
                &book.graph,
                DrawValues::both(0),
                &[bench_target(&rows[1], &book.graph).unwrap().unwrap()]
            )
            .unwrap(),
            [10]
        );
        let result = revive_bench(
            &mut rows,
            &positions.0,
            &mut AuditedEdgeValues::new(
                &book,
                DrawValues {
                    black: -70,
                    white: 0,
                },
            ),
            &BTreeMap::new(),
            &Schema::default(),
            &test_args(dir.path()),
        )
        .unwrap()
        .revived;
        assert_eq!(result, [1, 1]);
    }

    #[test]
    fn bench_revival_reference_excludes_direct_alt_and_requires_known_main_or_expansion() {
        let dir = tempfile::tempdir().unwrap();
        for (main, expected) in [("0", [1, 0]), ("", [0, 0])] {
            let text = master(&[
                (ROOT, "5i6h", "main", main),
                (ROOT, "5i5h", "alt", "9999"),
                (ROOT, "5i4h", "bench", "0"),
            ]);
            let positions = parse_master_rows(text.as_bytes()).unwrap();
            let (_, _, book) = audit(&positions, DrawValues::both(0), 40, Fill::Off, None).unwrap();
            let mut rows = parse_master(&text).unwrap();
            assert_eq!(
                revive_bench(
                    &mut rows,
                    &positions.0,
                    &mut AuditedEdgeValues::new(
                        &book,
                        DrawValues {
                            black: -70,
                            white: 0
                        }
                    ),
                    &BTreeMap::new(),
                    &Schema::default(),
                    &test_args(dir.path())
                )
                .unwrap()
                .revived,
                expected
            );
        }
    }

    #[test]
    fn bench_does_not_change_playable_values() {
        let text = master(&[
            (ROOT, "5i6h", "main", "10"),
            (ROOT, "5i4h", "bench", "9999"),
            (A, "5a5b", "main", "-9999"),
        ]);
        let positions = parse_master_rows(text.as_bytes()).unwrap();
        let values = master_values(&positions, DrawValues::both(0)).unwrap();
        assert_eq!(values[ROOT].best, Some(10));
        let mut rows = parse_master(&text).unwrap();
        rows.retain(|r| r.get("role") != "bench");
        let without = parse_master_rows(format_master(&rows).as_bytes()).unwrap();
        assert_eq!(values, master_values(&without, DrawValues::both(0)).unwrap());
    }

    #[test]
    fn demotions_use_values_before_tie_adjustment_and_keep_other_columns() {
        let dir = tempfile::tempdir().unwrap();
        let cases = [
            (-140, -150, 40, "bench", [1, 0], [0, 0]),
            (100, 60, 40, "bench", [0, 0], [1, 0]),
            (100, 60, 100, "alt", [0, 0], [0, 0]),
            (100, 30, 100, "alt", [0, 0], [0, 0]),
            (100, 1, 100, "alt", [0, 0], [0, 0]),
            (100, 0, 100, "bench", [0, 0], [1, 0]),
            (100, 100, 1, "alt", [0, 0], [0, 0]),
            (-200, -200, 1, "alt", [0, 0], [0, 0]),
            (-200, -210, 40, "bench", [1, 0], [0, 0]),
            (-200, -240, 40, "bench", [0, 0], [1, 0]),
        ];
        for (main, alt, line, role, bad, gap) in cases {
            let text = master(&[
                (ROOT, "5i6h", "main", &main.to_string()),
                (ROOT, "5i4h", "alt", &alt.to_string()),
                (ROOT, "5i5h", "record", "-999"),
                (ROOT, "5i4i", "alt", ""),
            ]);
            let positions = parse_master_rows(text.as_bytes()).unwrap();
            let (_, _, book) =
                audit(&positions, DrawValues::both(0), line, Fill::Off, None).unwrap();
            let original = parse_master(&text).unwrap();
            let mut rows = original.clone();
            let mut args = test_args(dir.path());
            args.demote_line = line;
            args.since = Some("tag".into());
            let result =
                demote_alts(&mut rows, &positions.0, &book, &Schema::default(), &args).unwrap();
            assert_eq!(result.bad, bad);
            assert_eq!(result.gap, gap);
            assert_eq!(result.unknown, 1);
            assert_eq!(rows[1].get("role"), role);
            assert_eq!(rows[0], original[0]);
            assert_eq!(rows[2..], original[2..]);
            for column in COLUMNS.into_iter().filter(|c| !["role", "note"].contains(c)) {
                assert_eq!(rows[1].get(column), original[1].get(column));
            }
            if role == "bench" {
                assert_eq!(
                    rows[1].get("note"),
                    format!(
                        "tag: 伝播後の値が悪いので alt から bench (控え) (基準との差 {} / 値 {alt} / demote-line {line} / bad-eval -150)",
                        main - alt
                    )
                );
            }
        }
    }

    #[test]
    fn demotions_judge_the_replaced_main_like_other_alts() {
        // 置き換えた main 5i4h (伝播 80) と元の main 5i6h (直接の読み 10) の差 70 は demote-line 40 以上。
        let dir = tempfile::tempdir().unwrap();
        super::super::schema::test_schema(dir.path());
        std::fs::write(
            dir.path().join("sources.tsv"),
            "source\tdescription\treplaceable\nread\t保護\t0\n",
        )
        .unwrap();
        let schema = Schema::load(Some(dir.path())).unwrap();
        let text = replacement_fixture();
        let positions = parse_master_rows(text.as_bytes()).unwrap();
        let (findings, _, book) =
            audit(&positions, DrawValues::both(0), 40, Fill::Off, None).unwrap();
        let mut rows = parse_master(&text).unwrap();
        let mut args = test_args(dir.path());
        args.line = 40;
        args.demote_line = 40;
        args.since = Some("tag".into());
        let result = demote_alts(&mut rows, &positions.0, &book, &schema, &args).unwrap();
        assert_eq!(result.total(), 0);
        let (changes, _) =
            plan_replacements(&rows, &BTreeSet::new(), &findings, &Schema::default(), "tag", true)
                .unwrap();
        rewrite_rows(&mut rows, &changes);
        let result = demote_alts(&mut rows, &positions.0, &book, &schema, &args).unwrap();
        assert_eq!((result.protected, result.total()), (1, 0));
        assert_eq!(rows[0].get("role"), "alt");
        let result =
            demote_alts(&mut rows, &positions.0, &book, &Schema::default(), &args).unwrap();
        assert_eq!(result.gap, [1, 0]);
        assert_eq!(rows[0].get("role"), "bench");
        assert_eq!(rows[1].get("role"), "main");
    }

    #[test]
    fn run_demotes_the_replaced_curated_main_in_the_same_run() {
        // 元の main 5i6h は curated。--replace-curated で置き換えると wide の alt になり、同じ実行で降格する。
        let original = parse_master(&replacement_fixture()).unwrap();
        assert_eq!((original[0].get("role"), original[0].get("tier")), ("main", "curated"));
        let [first, second] = apply_twice(&replacement_fixture(), |args| {
            args.demote_alts = true;
            (args.line, args.demote_line) = (40, 40);
        });
        assert_eq!(first, second);
        let rows = parse_master(&first).unwrap();
        assert_eq!((rows[0].get("role"), rows[0].get("tier")), ("bench", "wide"));
        assert_eq!(
            rows[0].get("note"),
            "元の注記。t: 伝播後の 1 位でないので main から alt (curated から wide)。t: 伝播後の値が悪いので alt から bench (控え) (基準との差 70 / 値 10 / demote-line 40 / bad-eval -150)"
        );
        assert_eq!((rows[1].get("role"), rows[1].get("tier")), ("main", "curated"));
    }

    #[test]
    fn run_demotions_protect_any_curated_row_by_default() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("moves.tsv");
        for curated in 0..3 {
            for replace_curated in [false, true] {
                let text = master(&[
                    (ROOT, "5i6h", "main", "100"),
                    (ROOT, "5i4h", "alt", "0"),
                    (ROOT, "5i5h", "record", "-999"),
                ]);
                let mut rows = parse_master(&text).unwrap();
                rows[curated].set("tier", "curated".into());
                if curated == 1 {
                    rows[0].set("tier", "curated".into());
                }
                let text = format_master(&rows);
                std::fs::write(&path, &text).unwrap();
                let mut args = test_args(dir.path());
                args.replace_curated = replace_curated;
                args.apply = true;
                args.demote_alts = true;
                args.since = Some("tag".into());
                let positions = parse_master_rows(text.as_bytes()).unwrap();
                let (_, _, book) =
                    audit(&positions, DrawValues::both(0), 1, Fill::Off, None).unwrap();
                let result =
                    demote_alts(&mut rows, &positions.0, &book, &Schema::default(), &args).unwrap();
                assert_eq!(result.skipped_curated, usize::from(!replace_curated));
                run(args).unwrap();
                let updated = parse_master(&std::fs::read_to_string(&path).unwrap()).unwrap();
                assert_eq!(updated, rows);
                assert_eq!(updated[1].get("role"), if replace_curated { "bench" } else { "alt" });
                if !replace_curated {
                    assert_eq!(std::fs::read_to_string(&path).unwrap(), text);
                }
            }
        }
    }

    #[test]
    fn demotions_ignore_eval_only_alts_as_reference() {
        let dir = tempfile::tempdir().unwrap();
        for main in ["0", ""] {
            for child in [false, true] {
                let mut input = vec![
                    (ROOT, "5i6h", "main", main),
                    (ROOT, "5i5h", "alt", "100"),
                    (ROOT, "5i4h", "alt", "50"),
                ];
                if child {
                    input.push((A, "5a5b", "main", "-50"));
                }
                let text = master(&input);
                let positions = parse_master_rows(text.as_bytes()).unwrap();
                let (_, _, book) =
                    audit(&positions, DrawValues::both(0), 40, Fill::Off, None).unwrap();
                let mut rows = parse_master(&text).unwrap();
                let original = rows.clone();
                let mut args = test_args(dir.path());
                args.line = 40;
                args.demote_line = 40;
                let result =
                    demote_alts(&mut rows, &positions.0, &book, &Schema::default(), &args).unwrap();
                assert_eq!(result.total(), 0);
                assert_eq!(rows, original);
            }
        }
    }

    #[test]
    fn demotions_keep_protected_alt_sources() {
        let dir = tempfile::tempdir().unwrap();
        super::super::schema::test_schema(dir.path());
        std::fs::write(
            dir.path().join("sources.tsv"),
            "source\tdescription\treplaceable\nread\t保護\t0\n",
        )
        .unwrap();
        let schema = Schema::load(Some(dir.path())).unwrap();
        let text = master(&[(ROOT, "5i6h", "main", "100"), (ROOT, "5i4h", "alt", "0")]);
        let positions = parse_master_rows(text.as_bytes()).unwrap();
        let (_, _, book) = audit(&positions, DrawValues::both(0), 40, Fill::Off, None).unwrap();
        let mut rows = parse_master(&text).unwrap();
        let result =
            demote_alts(&mut rows, &positions.0, &book, &schema, &test_args(dir.path())).unwrap();
        assert_eq!(result.protected, 1);
        assert_eq!(result.total(), 0);
        assert_eq!(rows[1].get("role"), "alt");
    }

    #[test]
    fn demote_alts_and_fill_replies_are_rejected_even_in_dry_run() {
        let dir = tempfile::tempdir().unwrap();
        for apply in [false, true] {
            let mut args = test_args(dir.path());
            args.apply = apply;
            args.since = Some("tag".into());
            args.demote_alts = true;
            args.fill_replies = true;
            assert!(run(args).unwrap_err().to_string().contains("--fill-replies"));
            assert!(!dir.path().join("audit.tsv").exists());
        }
    }

    #[test]
    fn demote_only_apply_keeps_dry_run_and_outputs_unchanged() {
        let dir = tempfile::tempdir().unwrap();
        let text = master(&[
            (ROOT, "5i6h", "main", "100"),
            (ROOT, "5i4h", "alt", "60"),
            ("4k4/9/9/9/9/9/9/9/4K4 w -", "5a6b", "main", "100"),
            ("4k4/9/9/9/9/9/9/9/4K4 w -", "5a4b", "alt", "60"),
        ]);
        let path = dir.path().join("moves.tsv");
        std::fs::write(&path, &text).unwrap();
        let mut args = test_args(dir.path());
        args.demote_alts = true;
        args.revive_bench = true;
        args.line = 40;
        args.demote_line = 40;
        run(args).unwrap();
        assert_eq!(std::fs::read_to_string(&path).unwrap(), text);
        let positions = parse_master_rows(text.as_bytes()).unwrap();
        let (_, _, book) = audit(&positions, DrawValues::both(0), 40, Fill::Off, None).unwrap();
        let mut rows = parse_master(&text).unwrap();
        let mut args = test_args(dir.path());
        args.demote_alts = true;
        args.revive_bench = true;
        args.line = 40;
        args.demote_line = 40;
        args.apply = true;
        args.since = Some("tag".into());
        args.out_db = Some(dir.path().join("audited.db"));
        let summary =
            demote_alts(&mut rows, &positions.0, &book, &Schema::default(), &args).unwrap();
        assert_eq!(summary.gap, [1, 1]);
        run(args).unwrap();
        let updated = parse_master(&std::fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(updated, rows);
        let db = std::fs::read_to_string(dir.path().join("audited.db")).unwrap();
        assert!(db.contains("5i4h none 60"));
        assert!(db.contains("5a4b none 60"));
    }

    #[test]
    fn schema_outputs_and_fill_replies_apply_are_rejected() {
        let dir = tempfile::tempdir().unwrap();
        super::super::schema::test_schema(dir.path());
        std::fs::write(
            dir.path().join("sources.tsv"),
            "source\tdescription\treplaceable\nread\t読み\t1\n",
        )
        .unwrap();
        std::fs::write(dir.path().join("moves.tsv"), replacement_fixture()).unwrap();
        let mut args = test_args(dir.path());
        args.schema = Some(dir.path().into());
        run(args).unwrap();
        for path in super::super::schema::paths(dir.path()) {
            let original = std::fs::read(&path).unwrap();
            for output in 0..4 {
                let mut args = test_args(dir.path());
                args.schema = Some(dir.path().into());
                match output {
                    0 => args.table = path.clone(),
                    1 => args.out_db = Some(path.clone()),
                    2 => args.refutation_table = Some(path.clone()),
                    _ => args.enqueue_out = Some(path.clone()),
                }
                let error = run(args).unwrap_err();
                assert!(format!("{error:#}").contains("同じです"), "{error:#}");
                assert_eq!(std::fs::read(&path).unwrap(), original);
            }
        }
        let mut args = test_args(dir.path());
        args.apply = true;
        args.since = Some("tag".into());
        args.fill_replies = true;
        assert!(run(args).unwrap_err().to_string().contains("--fill-replies"));
        for apply in [false, true] {
            let mut args = test_args(dir.path());
            args.apply = apply;
            args.since = Some("tag".into());
            args.schema = Some(dir.path().into());
            let invalid = replacement_fixture().replace("\tread\t", "\tunregistered\t");
            std::fs::write(&args.master, &invalid).unwrap();
            assert!(run(args).is_err());
            assert_eq!(std::fs::read_to_string(dir.path().join("moves.tsv")).unwrap(), invalid);
        }
    }

    #[test]
    fn run_writes_outputs_and_rejects_colliding_paths() {
        let dir = tempfile::tempdir().unwrap();
        let master_path = dir.path().join("moves.tsv");
        let text = master(&[
            (ROOT, "5i4h", "main", ""),
            (ROOT, "5i6h", "alt", "10"),
            (A, "5a5b", "main", "30"),
        ]);
        std::fs::write(&master_path, &text).unwrap();
        let args = |table: &str, out_db: Option<&str>| AuditArgs {
            table: dir.path().join(table),
            out_db: out_db.map(|p| dir.path().join(p)),
            ..test_args(dir.path())
        };
        assert!(run(args("moves.tsv", None)).is_err());
        assert!(run(args("audit.tsv", Some("audit.tsv"))).is_err());
        assert!(run(args("audit.tsv", Some("moves.tsv"))).is_err());
        assert!(run(args("fresh/audit.tsv", Some("fresh/../fresh/audit.tsv"))).is_err());
        assert_eq!(std::fs::read_to_string(&master_path).unwrap(), text);

        run(args("audit.tsv", Some("audited.db"))).unwrap();
        let table = std::fs::read_to_string(dir.path().join("audit.tsv")).unwrap();
        assert_eq!(table.lines().count(), 2);
        let db = std::fs::read_to_string(dir.path().join("audited.db")).unwrap();
        assert!(db.contains("5i4h none -30 2 2"), "{db}");
        assert!(db.contains("5i6h none 10 1 1"), "{db}");

        let mut with_refutation = args("audit2.tsv", None);
        with_refutation.refutation_table = Some(dir.path().join("refutation.tsv"));
        with_refutation.enqueue_out = Some(dir.path().join("audit2.tsv"));
        assert!(run(with_refutation).is_err());
        let mut deep_freq_only = args("audit2.tsv", None);
        deep_freq_only.deep.deep_opp_freq = Some(dir.path().join("freq.db"));
        assert!(run(deep_freq_only).unwrap_err().to_string().contains("--deep-plies"));
        let mut opp_freq_only = args("audit2.tsv", None);
        opp_freq_only.weight.opp_freq = Some(dir.path().join("freq.db"));
        assert!(run(opp_freq_only).is_err());
        let mut with_refutation = args("audit2.tsv", None);
        with_refutation.refutation_table = Some(dir.path().join("refutation.tsv"));
        with_refutation.enqueue_out = Some(dir.path().join("queue.jsonl"));
        run(with_refutation).unwrap();
        assert_eq!(std::fs::read_to_string(dir.path().join("audit2.tsv")).unwrap(), table);
        let refutation = std::fs::read_to_string(dir.path().join("refutation.tsv")).unwrap();
        assert_eq!(refutation.lines().count(), 2);
        let queue = std::fs::read_to_string(dir.path().join("queue.jsonl")).unwrap();
        assert_eq!(queue.lines().count(), 1);

        let text = replacement_fixture();
        std::fs::write(&master_path, &text).unwrap();
        run(args("audit.tsv", None)).unwrap();
        assert_eq!(std::fs::read_to_string(&master_path).unwrap(), text);
        let mut apply = args("audit.tsv", None);
        apply.apply = true;
        assert!(run(apply).is_err());
        for (table, out_db) in [("moves.tsv", None), ("audit.tsv", Some("moves.tsv"))] {
            let mut apply = args(table, out_db);
            apply.apply = true;
            apply.since = Some("tag".into());
            assert!(run(apply).is_err());
            assert_eq!(std::fs::read_to_string(&master_path).unwrap(), text);
        }
        let mut apply = args("audit.tsv", None);
        apply.apply = true;
        apply.since = Some("tag".into());
        run(apply).unwrap();
        let updated = std::fs::read_to_string(&master_path).unwrap();
        assert_ne!(updated, text);
        assert_eq!(master_table::read_master(&master_path).unwrap().0[ROOT].moves[0].mv, "5i4h");
    }

    #[test]
    fn revive_bench_connects_positions_left_without_moves_by_needless_unpromotions() {
        const W: &str = "4k4/7b1/9/9/9/9/9/9/4K4 w -";
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("moves.tsv");
        std::fs::write(&path, master(&[(W, "2b7g", "main", "50"), (W, "2b3c", "bench", "45")]))
            .unwrap();
        let mut args = test_args(dir.path());
        (args.revive_bench, args.apply) = (true, true);
        args.since = Some("T".into());
        run(args).unwrap();
        let rows = parse_master(&std::fs::read_to_string(&path).unwrap()).unwrap();
        let roles: Vec<_> = rows.iter().map(|r| (r.get("move"), r.get("role"))).collect();
        assert_eq!(roles, [("2b7g", "record"), ("2b3c", "main")]);
    }

    #[test]
    fn revive_bench_does_not_promote_illegal_bench_moves() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("moves.tsv");
        std::fs::write(
            &path,
            master(&[
                (ROOT, "5i4h", "main", "0"),
                (A, "1a1b", "bench", "-10"),
                (A, "5a5bx", "bench", "-20"),
                (A, "5a4a", "bench", "-50"),
            ]),
        )
        .unwrap();
        let mut args = test_args(dir.path());
        (args.revive_bench, args.apply) = (true, true);
        args.since = Some("T".into());
        run(args).unwrap();
        let rows = parse_master(&std::fs::read_to_string(&path).unwrap()).unwrap();
        let roles: Vec<_> = rows.iter().map(|r| (r.get("move"), r.get("role"))).collect();
        assert!(roles.contains(&("1a1b", "bench")), "{roles:?}");
        assert!(roles.contains(&("5a5bx", "bench")), "{roles:?}");
        assert!(roles.contains(&("5a4a", "main")), "{roles:?}");
    }

    #[test]
    fn revive_bench_keeps_bench_only_positions_with_curated_rows_without_replace_curated() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("moves.tsv");
        let text = master(&[
            (ROOT, "5i4h", "main", "0"),
            (A, "5a5b", "bench", "-100"),
            (A, "5a4a", "record", "50"),
        ]);
        let curated: String = text
            .lines()
            .map(|line| {
                if line.contains("\t5a4a\t") {
                    line.replace("\twide\t", "\tcurated\t")
                } else {
                    line.to_owned()
                }
            })
            .map(|line| line + "\n")
            .collect();
        assert_ne!(curated, text);
        for replace_curated in [false, true] {
            std::fs::write(&path, &curated).unwrap();
            let mut args = test_args(dir.path());
            (args.revive_bench, args.apply, args.replace_curated) = (true, true, replace_curated);
            args.since = Some("T".into());
            run(args).unwrap();
            let rows = parse_master(&std::fs::read_to_string(&path).unwrap()).unwrap();
            let role = rows.iter().find(|r| r.get("move") == "5a5b").unwrap().get("role");
            assert_eq!(role, if replace_curated { "main" } else { "bench" });
        }
    }

    #[test]
    fn revive_bench_does_not_return_needless_unpromotions() {
        const W: &str = "4k4/7b1/9/9/9/9/9/9/4K4 w -";
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("moves.tsv");
        let text = master(&[
            (W, "2b3c", "main", "45"),
            (W, "2b7g", "bench", "40"),
            (W, "2b6f", "bench", "40"),
        ]);
        std::fs::write(&path, &text).unwrap();
        let mut args = test_args(dir.path());
        args.revive_bench = true;
        args.apply = true;
        args.since = Some("T".into());
        run(args).unwrap();
        let rows = parse_master(&std::fs::read_to_string(&path).unwrap()).unwrap();
        let roles: Vec<_> = rows.iter().map(|r| (r.get("move"), r.get("role"))).collect();
        assert_eq!(roles, [("2b3c", "main"), ("2b7g", "bench"), ("2b6f", "alt")]);
    }

    #[test]
    fn apply_demotes_needless_unpromotions_and_reselects_the_main() {
        const W: &str = "4k4/7b1/9/9/8r/p8/9/9/4K4 w -";
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("moves.tsv");
        let text = master(&[
            (W, "2b7g", "main", "50"),
            (W, "2b3c", "alt", "45"),
            (W, "2b7g+", "alt", "40"),
            (W, "1e1h", "alt", "60"),
        ]);
        std::fs::write(&path, &text).unwrap();
        let mut args = test_args(dir.path());
        args.switch_rule = SwitchRule::Propagated;
        run(args).unwrap();
        assert_eq!(std::fs::read_to_string(&path).unwrap(), text);
        let mut args = test_args(dir.path());
        args.switch_rule = SwitchRule::Propagated;
        args.apply = true;
        args.since = Some("T".into());
        run(args).unwrap();
        let rows = parse_master(&std::fs::read_to_string(&path).unwrap()).unwrap();
        let roles: Vec<_> = rows.iter().map(|r| (r.get("move"), r.get("role"))).collect();
        assert_eq!(
            roles,
            [
                ("2b7g", "record"),
                ("2b3c", "main"),
                ("2b7g+", "alt"),
                ("1e1h", "record")
            ]
        );
        master_table::validate(&rows).unwrap();
        let report =
            master_table::validate_table(std::fs::read(&path).unwrap().as_slice()).unwrap();
        assert!(report.errors.is_empty(), "{:?}", report.errors);
    }
}
