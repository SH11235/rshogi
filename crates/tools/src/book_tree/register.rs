//! 木の出力 (node_moves.tsv) から定跡の元データの表に手を登録する。

mod flip_skip;
mod keep;
mod move_cond;

use super::audit::{Fill, Flips};
use super::journal::LockedFile;
use super::master_table::{
    MasterPosition, ROLES, Row, format_master, format_nodes, parse_master, positions_from_rows,
    validate,
};
use super::model::child;
use super::output::NODE_MOVES;
use crate::book_backprop::{DrawValues, FlipFailure, MoveCache};
use crate::book_db::{position_from_sfen, strip_ply};
use crate::common::io::write_atomic;
use anyhow::{Context, Result, bail, ensure};
use clap::Args;
use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write;
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};

use super::audit::{reject_same_file, resolve, resolve_output};
use super::schema::Schema;
use super::switch::{self, SingleQueueArgs, SwitchRule};
pub(super) use keep::Kept;

#[derive(Args, Debug)]
pub(super) struct RegisterArgs {
    /// 定跡の元データの表 (TSV)
    #[arg(long)]
    master: PathBuf,
    /// 語彙と読み条件の表を置いたディレクトリ
    #[arg(long)]
    schema: Option<PathBuf>,
    /// 指紋の無い木の読みを照合する台帳 (読み取り専用)。候補を全て繰り返し指定
    #[arg(long)]
    journal: Vec<PathBuf>,
    /// 足す行の since 列
    #[arg(long)]
    since: String,
    /// 足す行の note 列の末尾に付ける文
    #[arg(long, default_value = "")]
    note: String,
    /// main からこの値未満の差の手を alt にする
    #[arg(long, default_value_t = 40)]
    alt_gap: i32,
    /// 木の中で先の局面を読んだ手 (value_kind が tree:K) は、main との差が --alt-gap 以上でも bench (控え) の行で残す
    #[arg(long)]
    bench_expanded: bool,
    /// 直接の読みの手 (value_kind が single) と、木の中で先を確かめられない手 (unknown) は、main との差が
    /// --alt-gap 以上でも bench (控え) の行で残す
    #[arg(long)]
    bench_single: bool,
    /// curated の行がある局面でも、main の source が置き換えてよいものなら main を木の 1 位に替える
    #[arg(long)]
    replace_curated: bool,
    /// 取り込まない局面の SFEN キーを 1 行に 1 つ書いたファイル
    #[arg(long, value_name = "FILE")]
    skip_keys: Option<PathBuf>,
    /// 取り込む局面と採用した木の番号 (引数順、0 始まり) を書く TSV
    #[arg(long)]
    node_sources: Option<PathBuf>,
    /// main を残して木の 1 位と食い違った局面の一覧 (TSV)。まだ無いファイルに限る
    #[arg(long)]
    conflicts: PathBuf,
    /// 元データを書き換える。省くと集計と食い違いの一覧だけを出す
    #[arg(long)]
    apply: bool,
    /// main を木の 1 位に替えるかの決め方。line は --keep-line・--keep-min-depth で元の main を残し、propagated は
    /// 登録後の元データを master audit と同じ伝播で解き、木の 1 位の値が手の先の局面から来て元の main を上回る局面を
    /// 替え、木の 1 位の値が 1 段なら替えない (--single-enqueue-out でその手を伸ばす木を出す)
    #[arg(long, value_enum, default_value_t = SwitchRule::Line)]
    switch_rule: SwitchRule,
    #[command(flatten)]
    single: SingleQueueArgs,
    /// 登録後の元データを master audit と同じ伝播で解き、元の main が木の 1 位をこの値以上上回る局面は
    /// main を替えずに食い違いの一覧に出す。0 で比べない (既定 20、--switch-rule line だけ)
    #[arg(long)]
    keep_line: Option<i32>,
    /// 元の main の値がこの数以上先の局面の読みから来たときだけ main を残す (0 なら元の main の 直接の読みでも残す)
    /// (既定 1、--switch-rule line だけ)
    #[arg(long)]
    keep_min_depth: Option<usize>,
    /// 比べる伝播で master audit --bridge-replies と同じく相手の手番の局面を補う
    #[arg(long)]
    bridge_replies: bool,
    /// 比べる伝播で master audit --opp-bench と同じく、相手の手番の局面で読みの値のある bench (控え) も使う
    #[arg(long, conflicts_with = "with_bench")]
    opp_bench: bool,
    /// 比べる伝播で master audit --with-bench と同じく、bench を両方の手番で使い 1 つのグラフで解く
    #[arg(long)]
    with_bench: bool,
    /// 比べる伝播で先手を自分として解くときの千日手の値 (master audit と揃える)
    #[arg(long, default_value_t = -70, allow_hyphen_values = true)]
    draw_value_black: i32,
    /// 比べる伝播で後手を自分として解くときの千日手の値 (master audit と揃える)
    #[arg(long, default_value_t = 70, allow_hyphen_values = true)]
    draw_value_white: i32,
    /// 登録した元データを master cycles と同じ伝播で解き、反転キーで合流した局面で止まる (その向きの値を保てない、
    /// 保証検査でその向きに破れる) なら、まず木ごとに独立に除く局面を探す。その後は全部の木の局面から絞り、通るまで足す。
    /// 足した局面の SFEN キーをこのファイルに書く (--skip-keys の形)。省くと検査しない
    #[arg(long, value_name = "OUT")]
    auto_skip_flip: Option<PathBuf>,
    /// --auto-skip-flip で並列に回す試行の数。1 なら逐次
    #[arg(long, value_name = "N", default_value_t = 4, requires = "auto_skip_flip",
        value_parser = clap::builder::RangedU64ValueParser::<usize>::new().range(1..))]
    auto_skip_flip_jobs: usize,
    /// --auto-skip-flip で木ごとの探索の後に取り込まない局面を足し直す回数の上限
    #[arg(
        long,
        value_name = "N",
        default_value_t = 10,
        requires = "auto_skip_flip"
    )]
    auto_skip_flip_rounds: usize,
    /// ready の木の出力先。同じ局面は、通常区間の残り段数 (remaining) の大きい木を使う
    #[arg(required = true)]
    trees: Vec<PathBuf>,
}

#[derive(Debug, Clone)]
pub(super) struct NodeMove {
    pub app_human_ok: Option<bool>,
    pub mv: String,
    pub value: i32,
    pub value_kind: String,
    pub cond: String,
}

#[derive(Debug, Clone)]
pub(super) struct Node {
    pub ply: String,
    pub remaining: usize,
    pub nodes: u64,
    /// 伝播後の値の順。
    pub moves: Vec<NodeMove>,
    pub tree: usize,
}

#[derive(Debug, Default, PartialEq)]
pub(super) struct Summary {
    pub added_main: BTreeMap<String, usize>,
    pub added_alt: BTreeMap<String, usize>,
    /// 差が `alt_gap` 以上なので bench で足した、木の中で先の局面を読んだ手。
    pub added_bench: BTreeMap<String, usize>,
    /// 差が `alt_gap` 以上なので bench で足した、直接の読みの手と、木の中で先を確かめられない手。
    pub added_bench_single: BTreeMap<String, usize>,
    pub replaced_main: usize,
    /// `replaced_main` のうち、curated の main を替えた局面。
    pub replaced_curated: usize,
    pub evals_updated: usize,
    pub record_skipped: usize,
    pub bench_revived: usize,
    pub bench_protected: usize,
    pub bench_curated_without_main: usize,
    pub conflicts: usize,
}

pub(super) struct Options<'a> {
    pub since: &'a str,
    pub note: &'a str,
    pub alt_gap: i32,
    /// 木の中で先の局面を読んだ手は、差が `alt_gap` 以上でも bench の行で残す。
    pub bench_expanded: bool,
    /// 直接の読みの手と、木の中で先を確かめられない手は、差が `alt_gap` 以上でも bench の行で残す。
    pub bench_single: bool,
    /// 足す行の source 列。
    pub source: &'a str,
    /// 足す行の lineage 列。
    pub lineage: &'a str,
    pub schema: &'a Schema,
    /// curated の局面でも main を木の 1 位に替える。
    pub replace_curated: bool,
    pub revive_bench: bool,
    /// 替えずに main を残す局面。
    pub kept: Option<&'a BTreeMap<String, Kept>>,
}

type TreeInput = (Option<String>, Vec<super::journal::Reading>, BTreeMap<String, Node>);

pub(super) fn load_tree(dir: &Path, tree: usize) -> Result<TreeInput> {
    let path = dir.join(NODE_MOVES);
    let text = std::fs::read_to_string(&path).with_context(|| {
        format!("{} を読めません (古い木は tree replay で作り直してください)", path.display())
    })?;
    let fingerprint = tree_fingerprint(dir)?;
    let tree_readings = tree_readings(dir)?;
    let known_nodes = tree_readings.iter().map(|r| r.key.clone()).collect();
    let mut parsed =
        parse_node_moves(&text, tree, (!tree_readings.is_empty()).then_some(&known_nodes))?;
    let metadata = dir.join("app_moves.json");
    if metadata.try_exists()? {
        let origins: BTreeMap<String, BTreeMap<String, bool>> =
            serde_json::from_reader(std::fs::File::open(metadata)?)?;
        app_value_kinds(&mut parsed, &known_nodes)?;
        for (key, node) in &mut parsed {
            for mv in &mut node.moves {
                mv.app_human_ok = Some(
                    *origins
                        .get(key)
                        .and_then(|moves| moves.get(&mv.mv))
                        .context("アプリの手の来歴がありません")?,
                );
            }
        }
    }
    Ok((fingerprint, tree_readings, parsed))
}

pub(super) fn run(args: RegisterArgs) -> Result<()> {
    ensure!(!args.since.trim().is_empty(), "--since を指定してください");
    for text in [&args.since, &args.note] {
        ensure!(!text.contains(['\t', '\r', '\n']), "since・note にタブや改行は使えません");
    }
    ensure!(args.alt_gap >= 0, "--alt-gap は 0 以上にしてください");
    let propagated = args.switch_rule == SwitchRule::Propagated;
    ensure!(
        !propagated || (args.keep_line.is_none() && args.keep_min_depth.is_none()),
        "--keep-line・--keep-min-depth は --switch-rule line と一緒に使います"
    );
    ensure!(
        propagated || args.single.single_enqueue_out.is_none(),
        "--single-enqueue-out は --switch-rule propagated と一緒に使います"
    );
    if let Some(out) = &args.node_sources {
        check_output(
            &args,
            out,
            "--node-sources",
            args.auto_skip_flip.as_deref().map(|p| ("--auto-skip-flip", p)),
        )?;
        ensure!(!out.try_exists()?, "--node-sources は新しいファイルにしてください");
    }
    let keep_line = args.keep_line.unwrap_or(20);
    ensure!(keep_line >= 0, "--keep-line は 0 以上にしてください");
    if let Some(out) = &args.single.single_enqueue_out {
        args.single.check()?;
        check_output(&args, out, "--single-enqueue-out", None)?;
    }
    if let Some(out) = &args.auto_skip_flip {
        let other = args.single.single_enqueue_out.as_deref().map(|p| ("--single-enqueue-out", p));
        check_output(&args, out, "--auto-skip-flip", other)?;
    }
    // 木を読む前に止める。書き出しの最後でも create_new で同じことを確かめる。
    ensure!(
        std::fs::symlink_metadata(&args.conflicts).is_err(),
        "{} は既にあります (--conflicts は新しいファイルにしてください)",
        args.conflicts.display()
    );
    let schema = Schema::load(args.schema.as_deref())?;
    let skip_keys = args.skip_keys.as_deref().map(read_skip_keys).transpose()?.unwrap_or_default();
    // 自動で探すときは木の組を替えて登録し直すので木ごとに持ち、そうでなければ読むたびにまとめて重なる局面を捨てる。
    let auto = args.auto_skip_flip.is_some();
    let mut trees = Vec::new();
    let mut merged = Merged::default();
    // 台帳と照合する木 (指紋が無い木) は、手ごとの cond を木 1 本の中の行き先を辿って決めるので、照合が済むまで
    // 木ごとに持つ。まとめる順を変えないよう、まとめた局面には後から cond だけを写す。
    let mut held: BTreeMap<usize, BTreeMap<String, Node>> = BTreeMap::new();
    let mut readings = Vec::new();
    // 木ごとに、読みが 1 つの条件に決まらなかったか。
    let mut undetermined = Vec::new();
    for (tree, dir) in args.trees.iter().enumerate() {
        // 打ち間違えた出力先に lock のために dir を作らない。
        ensure!(dir.is_dir(), "{}: 木の出力先がありません", dir.display());
        // 出力一式を置き換える間も同じ lock を参照できるよう、木の外で取る。
        let tree_path = std::fs::canonicalize(dir)?;
        let _publication = if tree_path.file_name().is_some_and(|name| name == "tree")
            && let Some(output) = tree_path.parent().filter(|p| p.file_name().is_some())
        {
            let lock = super::app_import::lock_path(output)?;
            if lock.try_exists()? {
                Some(LockedFile::open(&lock)?)
            } else {
                None
            }
        } else {
            None
        };
        // replay が出力を書き換えている途中の材料を読まない。
        let _lock = LockedFile::open(&dir.join("tree.lock"))?;
        let status = std::fs::read_to_string(dir.join("STATUS"))
            .with_context(|| format!("{}: STATUS を読めません", dir.display()))?;
        ensure!(
            is_done(&status),
            "{}: 終わった ready の木ではありません ({})",
            dir.display(),
            status.trim()
        );
        let (fingerprint, mut tree_readings, mut parsed) = load_tree(dir, tree)?;
        tree_readings.retain(|reading| reading.structural_move().is_none());
        let matching =
            fingerprint.is_none() && !args.journal.is_empty() && !tree_readings.is_empty();
        if let Some(fp) = &fingerprint {
            let cond = schema.condition(fp)?;
            for mv in parsed.values_mut().flat_map(|node| &mut node.moves) {
                mv.cond = cond.clone();
            }
        }
        undetermined.push(fingerprint.is_none());
        if auto {
            trees.push(parsed);
        } else {
            if matching {
                held.insert(tree, parsed.clone());
            }
            merged.add(parsed, &skip_keys);
        }
        readings.push(if matching { tree_readings } else { Vec::new() });
    }
    let matched = super::journal::match_fingerprints(&args.journal, &readings)?;
    for (tree, (readings, matched)) in readings.iter().zip(matched).enumerate() {
        if readings.is_empty() {
            continue;
        }
        let nodes = if auto {
            &mut trees[tree]
        } else {
            held.get_mut(&tree).context("照合する木の局面がありません")?
        };
        let name = |fp: &str| {
            schema.condition(fp).with_context(|| {
                format!("{}: 木の読みの条件に名前がありません", args.trees[tree].display())
            })
        };
        if let Some(fp) = super::journal::single_fingerprint(&matched) {
            let cond = name(fp)?;
            for mv in nodes.values_mut().flat_map(|node| &mut node.moves) {
                mv.cond = cond.clone();
            }
            undetermined[tree] = false;
        } else {
            let mut conds = BTreeMap::new();
            for (reading, fp) in readings.iter().zip(&matched) {
                if let Some(fp) = fp {
                    conds.insert(reading.key.clone(), name(fp)?);
                }
            }
            if !conds.is_empty() {
                if nodes.values().flat_map(|n| &n.moves).any(|mv| mv.app_human_ok.is_some()) {
                    let mut dependencies = nodes.clone();
                    let known: BTreeSet<_> = readings.iter().map(|r| r.key.clone()).collect();
                    for r in readings {
                        let node = dependencies.entry(r.key.clone()).or_insert_with(|| Node {
                            ply: r.ply.to_string(),
                            remaining: 0,
                            nodes: r.effective_nodes(),
                            moves: Vec::new(),
                            tree,
                        });
                        for pv in r.lines() {
                            if !node.moves.iter().any(|m| m.mv == pv.mv) {
                                node.moves.push(NodeMove {
                                    mv: pv.mv.clone(),
                                    value: pv.cp,
                                    value_kind: String::new(),
                                    cond: String::new(),
                                    app_human_ok: None,
                                });
                            }
                        }
                    }
                    app_value_kinds(&mut dependencies, &known)?;
                    move_cond::assign(&mut dependencies, &conds)?;
                    for (key, node) in nodes {
                        for (mv, dep) in node.moves.iter_mut().zip(&dependencies[key].moves) {
                            mv.cond.clone_from(&dep.cond);
                        }
                    }
                } else {
                    move_cond::assign(nodes, &conds)?;
                }
            }
        }
    }
    drop(readings);
    for (key, node) in &mut merged.nodes {
        if let Some(source) = held.get(&node.tree).and_then(|nodes| nodes.get(key)) {
            for (mv, from) in node.moves.iter_mut().zip(&source.moves) {
                mv.cond.clone_from(&from.cond);
            }
        }
    }
    drop(held);
    let text = std::fs::read_to_string(&args.master)
        .with_context(|| format!("{} を読めません", args.master.display()))?;
    let mut rows = parse_master(&text)?;
    for row in &rows {
        schema.validate_row(row)?;
    }
    let before = rows.len();
    let unpromoted = super::unpromotion::demote_rows(&mut rows, &args.since)?;
    validate(&rows)?;
    let options = Options {
        since: &args.since,
        note: &args.note,
        alt_gap: args.alt_gap,
        bench_expanded: args.bench_expanded,
        bench_single: args.bench_single,
        source: "read",
        lineage: "",
        schema: &schema,
        replace_curated: args.replace_curated,
        revive_bench: true,
        kept: None,
    };
    let draws = DrawValues {
        black: args.draw_value_black,
        white: args.draw_value_white,
    };
    let rule = keep::KeepRule {
        rule: args.switch_rule,
        line: keep_line,
        min_depth: args.keep_min_depth.unwrap_or(1),
        draws,
        fill: if args.bridge_replies {
            Fill::Bridge
        } else {
            Fill::Off
        },
        opp_bench: args.opp_bench,
        with_bench: args.with_bench,
    };
    let mut builder = Builder {
        trees,
        options: &options,
        rule,
    };
    let mut skip_keys = skip_keys;
    let mut searched = false;
    if let Some(out) = &args.auto_skip_flip {
        let trials = Trials {
            prepared: Prepared::new(&rows, &builder.trees, args.with_bench)?,
            builder: &builder,
        };
        let found = flip_skip::search(
            &trials,
            &args.trees,
            &skip_keys,
            args.auto_skip_flip_rounds,
            args.auto_skip_flip_jobs,
        )?;
        write_atomic(out, &found.keys.iter().map(|k| format!("{k}\n")).collect::<String>())?;
        ensure!(
            found.passed,
            "--auto-skip-flip-rounds {} 回で反転キーの検査を通りませんでした。元データは書き換えません (足した局面 {} を {} に書きました)",
            args.auto_skip_flip_rounds,
            found.keys.len(),
            out.display()
        );
        skip_keys.extend(found.keys);
        searched = true;
    }
    for parsed in std::mem::take(&mut builder.trees) {
        merged.add(parsed, &skip_keys);
    }
    if let Some(path) = &args.node_sources {
        use std::io::Write;
        let mut out = std::io::BufWriter::new(std::fs::File::create_new(path)?);
        writeln!(out, "key\ttree")?;
        for (key, node) in &merged.nodes {
            writeln!(out, "{key}\t{}", node.tree)?;
        }
        out.flush()?;
    }
    // [条件名, mixed, unknown] の順。
    let mut move_conds = [0usize; 3];
    for node in merged.nodes.values().filter(|node| undetermined[node.tree]) {
        for mv in &node.moves {
            move_conds[match mv.cond.as_str() {
                "mixed" => 1,
                "unknown" => 2,
                _ => 0,
            }] += 1;
        }
    }
    let Built {
        rows,
        conflicts,
        summary,
        kept,
        mut singles,
        disagreements,
        skipped,
        unpromoted_moves,
    } = builder.register_merged(rows, merged)?;
    if searched {
        // 試行は木にある局面の行だけを登録し直し、手の行き先の表を使い回して確かめた。書き出す前の確認は表を使わず
        // 全行から作り直した伝播で行い、試行の近道に誤りがあっても通らない元データを書かないようにする。
        let positions =
            positions_from_rows(rows.iter().enumerate().map(|(i, row)| Ok((i + 2, row))))?.0;
        super::audit::evaluate(&positions, draws).context(
            "--auto-skip-flip で通ると確かめた登録が、全行を登録した元データでは止まりました",
        )?;
    }
    eprintln!("{} / 木の手から外した不成 {unpromoted_moves}", unpromoted.format());
    let missing = skip_keys.iter().filter(|key| !contains_orientation(&skipped, key)).count();
    let skipped = skipped.len();
    let single = match &args.single.single_enqueue_out {
        Some(_) => {
            args.single.rank(&mut singles, None, 0.0)?;
            let (lines, excluded) = switch::queue(&singles, &args.single)?;
            Some((super::refutation::format_queue(&lines)?, lines.len(), excluded))
        }
        None => None,
    };
    let mut table = String::from(
        "key\tply\tside\tmain\tmain_source\tmain_tier\tmain_tree_value\ttree_best\ttree_value\ttree\treason\tmain_value\tmain_depth\tbest_value\tbest_depth\tgap\tmain_value_black\tbest_value_black\n",
    );
    for c in &conflicts {
        write!(table, "{c}\t{}\t", args.trees[c.tree].display())?;
        match &c.kept {
            Some(k) => {
                let black = |v: i32| {
                    if c.key.split(' ').nth(1) == Some("w") {
                        -v
                    } else {
                        v
                    }
                };
                writeln!(
                    table,
                    "keep\t{}\t{}\t{}\t{}\t{}\t{}\t{}",
                    k.old_value,
                    k.old_depth,
                    k.new_value,
                    k.new_depth,
                    k.gap(),
                    black(k.old_value),
                    black(k.new_value)
                )?;
            }
            None => writeln!(table, "protected\t-\t-\t-\t-\t-\t-\t-")?,
        }
    }
    write_new(&args.conflicts, &table)?;
    if let (Some(path), Some((text, queued, excluded))) = (&args.single.single_enqueue_out, single)
    {
        write_atomic(path, &text)?;
        println!(
            "直接の読みの手を伸ばす木のキューの行: {queued} (既存の木で除いた局面 {excluded})"
        );
    }
    for side in ["b", "w"] {
        println!(
            "{side}: main を足した局面 {} / alt を足した手 {}",
            summary.added_main.get(side).unwrap_or(&0),
            summary.added_alt.get(side).unwrap_or(&0)
        );
    }
    println!(
        "main を木の 1 位に替えた局面 {} (うち curated の main {}) / 評価値を伝播後の値にした行 {} / bench から戻した手 {} / 保護された控え {} / curated の main が無い控え {} / record なので足さなかった手 {} / 食い違い {} (うち元の main の値が上なので残した局面 {}) ({}) / 木どうしで 1 位が違った局面 {disagreements}",
        summary.replaced_main,
        summary.replaced_curated,
        summary.evals_updated,
        summary.bench_revived,
        summary.bench_protected,
        summary.bench_curated_without_main,
        summary.record_skipped,
        summary.conflicts,
        kept,
        args.conflicts.display()
    );
    for (on, what, added) in [
        (args.bench_expanded, "先を読んだ手", &summary.added_bench),
        (
            args.bench_single,
            "直接の読みの手・先を確かめられない手",
            &summary.added_bench_single,
        ),
    ] {
        if on {
            println!(
                "{what}を bench で足した手: 先手番 {} / 後手番 {}",
                added.get("b").unwrap_or(&0),
                added.get("w").unwrap_or(&0)
            );
        }
    }
    println!(
        "読みが 1 つの条件に決まらない木: {} (登録に使う局面の手の cond: 条件名 {} / mixed {} / unknown {})",
        undetermined.iter().filter(|&&u| u).count(),
        move_conds[0],
        move_conds[1],
        move_conds[2]
    );
    println!("指定で取り込まなかった局面 {skipped} / 指定したが木に無かった局面 {missing}");
    if args.apply {
        write_atomic(&args.master, &format_master(&rows))?;
        println!("書き換えました: 行 {before} -> {}", rows.len());
    } else {
        println!("確認だけ (--apply なし): 行 {before} -> {}", rows.len());
    }
    Ok(())
}

/// 書き出し先が入力と同じファイルでなく、木の出力先の中でもないことを確かめる。
fn check_output(
    args: &RegisterArgs,
    out: &Path,
    flag: &str,
    other: Option<(&str, &Path)>,
) -> Result<()> {
    let mut inputs = vec![
        ("--master", args.master.as_path()),
        ("--conflicts", args.conflicts.as_path()),
    ];
    inputs.extend(args.single.exclude_queue.iter().map(|p| ("--exclude-queue", p.as_path())));
    inputs.extend(args.single.walk_table.iter().map(|p| ("--walk-table", p.as_path())));
    inputs.extend(args.journal.iter().map(|p| ("--journal", p.as_path())));
    inputs.extend(args.skip_keys.iter().map(|p| ("--skip-keys", p.as_path())));
    if flag == "--node-sources" {
        inputs
            .extend(args.single.single_enqueue_out.as_deref().map(|p| ("--single-enqueue-out", p)));
    }
    inputs.extend(other);
    let schema_paths = args.schema.as_deref().map(super::schema::paths);
    inputs.extend(schema_paths.iter().flatten().map(|p| ("--schema", p.as_path())));
    reject_same_file(out, &inputs).with_context(|| format!("{flag} の出力先"))?;
    // 木の出力先の中のファイル (node_moves.tsv など) を書き換えない。
    let resolved = resolve_output(out)?;
    for tree in &args.trees {
        ensure!(
            !resolved.starts_with(resolve(tree)),
            "{flag} の出力先 {} が木の出力先 {} の中です",
            out.display(),
            tree.display()
        );
    }
    Ok(())
}

/// 読み込んだ木と元データから、木の組と取り込まない局面を替えて登録し直す。
struct Builder<'a> {
    /// 木ごとの局面 (`--trees` の順)。`--auto-skip-flip` のときだけ持つ。
    trees: Vec<BTreeMap<String, Node>>,
    options: &'a Options<'a>,
    rule: keep::KeepRule,
}

/// 登録した結果。
struct Built {
    rows: Vec<Row>,
    conflicts: Vec<Conflict>,
    summary: Summary,
    /// 元の main の値が上なので残した局面の数。
    kept: usize,
    singles: Vec<switch::SingleRead>,
    disagreements: usize,
    skipped: BTreeSet<String>,
    unpromoted_moves: usize,
}

/// 取り込まない局面を除いてまとめた木の局面。
#[derive(Default)]
struct Merged {
    nodes: BTreeMap<String, Node>,
    /// 木どうしで 1 位が違った局面の数。
    disagreements: usize,
    skipped: BTreeSet<String>,
}

impl Merged {
    fn add(&mut self, mut parsed: BTreeMap<String, Node>, skip: &BTreeSet<String>) {
        self.skipped.extend(skip_nodes(&mut parsed, skip));
        self.disagreements += merge(&mut self.nodes, parsed);
    }
}

impl Builder<'_> {
    fn register_merged(&self, rows: Vec<Row>, merged: Merged) -> Result<Built> {
        let Merged {
            mut nodes,
            disagreements,
            skipped,
        } = merged;
        let unpromoted_moves = super::unpromotion::drop_node_moves(&mut nodes)?;
        // 登録後の元データで比べるのは、続く master audit が見る値と揃え、木が元の main の先を読み直した分も入れるため。
        // main と alt の入れ替えは伝播の値を変えないので、仮の登録の値で残す局面を決めて登録し直せばよい。
        let (tentative, _, _) = register(rows.clone(), &nodes, self.options)?;
        let (kept, singles) = keep::kept_mains(&rows, &tentative, &nodes, self.rule)?;
        drop(tentative);
        let options = Options {
            kept: Some(&kept),
            ..*self.options
        };
        let (rows, conflicts, summary) = register(rows, &nodes, &options)?;
        Ok(Built {
            rows,
            conflicts,
            summary,
            kept: kept.len(),
            singles,
            disagreements,
            skipped,
            unpromoted_moves,
        })
    }
}

/// `--auto-skip-flip` の試行ごとに変わらない分。登録が書き換えるのは木にある局面の行だけなので、ほかの局面は
/// 一度だけ伝播用の形にし、局面と手を指した後の局面も一度だけ求めて、試行で使い回す。
struct Prepared {
    /// 木のどれかにある局面の行 (元データの順)。
    touched: Vec<Row>,
    /// それ以外の局面。登録後の行の並びで集めたもの。
    rest: BTreeMap<String, MasterPosition>,
    /// それ以外の局面の record の行の数。
    rest_records: usize,
    /// それ以外の局面の bench の手 (main を残すかの伝播で相手の bench を使うときに足す)。
    rest_bench: BTreeMap<String, MasterPosition>,
    cache: MoveCache,
    /// 木の局面の key ごとの、反転した局面の key。
    flipped: BTreeMap<String, Option<String>>,
}

fn numbered(rows: Vec<Row>) -> impl Iterator<Item = Result<(usize, Row)>> {
    rows.into_iter().enumerate().map(|(i, r)| Ok((i + 2, r)))
}

impl Prepared {
    fn new(rows: &[Row], trees: &[BTreeMap<String, Node>], with_bench: bool) -> Result<Self> {
        let keys: BTreeSet<&str> =
            trees.iter().flat_map(|tree| tree.keys().map(String::as_str)).collect();
        let (touched, mut rest): (Vec<Row>, Vec<Row>) =
            rows.iter().cloned().partition(|row| keys.contains(row.get("key")));
        sort_rows(&mut rest);
        let rest_bench = if with_bench {
            super::audit::bench_and_record_moves(&rest)?
        } else {
            super::audit::opponent_replies(&rest, &["bench"])?
        };
        let (rest, rest_records) = positions_from_rows(numbered(rest))?;
        let mut moves: BTreeMap<&str, BTreeSet<&str>> = BTreeMap::new();
        for row in rows {
            moves.entry(row.get("key")).or_default().insert(row.get("move"));
        }
        for (key, node) in trees.iter().flatten() {
            let entry = moves.entry(key).or_default();
            entry.extend(node.moves.iter().map(|m| m.mv.as_str()));
        }
        let entries: Vec<(&str, Vec<&str>)> = moves
            .into_iter()
            .map(|(key, moves)| (key, moves.into_iter().collect()))
            .collect();
        let flipped = keys
            .iter()
            .map(|&key| {
                let flipped = rshogi_book::flipped_key(&format!("{key} 1"));
                (key.to_owned(), flipped.map(|flipped| strip_ply(&flipped).to_owned()))
            })
            .collect();
        Ok(Self {
            touched,
            rest,
            rest_records,
            rest_bench,
            cache: MoveCache::build(&entries),
            flipped,
        })
    }

    /// 木にある局面の登録後の行 `rows` を足した、登録後の元データの全局面。
    fn book(&self, rows: Vec<Row>) -> Result<BTreeMap<String, MasterPosition>> {
        Ok(self.counted_book(rows)?.0)
    }

    /// [`Self::book`] と、record の行の数。
    fn counted_book(&self, rows: Vec<Row>) -> Result<(BTreeMap<String, MasterPosition>, usize)> {
        let (touched, records) = positions_from_rows(numbered(rows))?;
        let mut positions = self.rest.clone();
        positions.extend(touched);
        Ok((positions, self.rest_records + records))
    }
}

/// `--auto-skip-flip` の試行。[`Builder::register_merged`] で全行を登録し直した元データと同じ局面を、木にある
/// 局面の行だけ登録し直して作る。
struct Trials<'a> {
    builder: &'a Builder<'a>,
    prepared: Prepared,
}

impl Trials<'_> {
    /// `trees` の木を取り込んだ登録後の全局面。`keep` が偽なら main を残すかの判定を省く (判定は main と alt を
    /// 入れ替えるだけで、手とその値は変えない)。
    fn positions(
        &self,
        trees: &[usize],
        skip: &BTreeSet<String>,
        keep: bool,
    ) -> Result<BTreeMap<String, MasterPosition>> {
        let Builder {
            options,
            rule,
            trees: all,
            ..
        } = self.builder;
        // 取り込まない局面とその反転を、木ごとにでなく 1 回だけ求める ([`skip_nodes`] と同じ局面を除く)。
        let mut extra = Vec::new();
        let mut removed = BTreeSet::new();
        for key in skip {
            removed.insert(key.as_str());
            if let Some(flipped) = self.prepared.flipped.get(key.as_str()) {
                removed.extend(flipped.as_deref());
            } else if let Some(flipped) = rshogi_book::flipped_key(&format!("{key} 1")) {
                extra.push(strip_ply(&flipped).to_owned());
            }
        }
        removed.extend(extra.iter().map(String::as_str));
        let mut nodes = BTreeMap::new();
        for &tree in trees {
            let kept = all[tree].iter().filter(|(key, _)| !removed.contains(key.as_str()));
            merge(&mut nodes, kept.map(|(key, node)| (key.clone(), node.clone())).collect());
        }
        super::unpromotion::drop_node_moves(&mut nodes)?;
        let touched = &self.prepared.touched;
        let (tentative, _, _) = register(touched.clone(), &nodes, options)?;
        if !keep {
            return self.prepared.book(tentative);
        }
        let rest_bench = &self.prepared.rest_bench;
        let (kept, _) =
            keep::kept_mains_in(touched, &tentative, &nodes, *rule, rest_bench, || {
                self.prepared.counted_book(tentative.clone())
            })?;
        drop(tentative);
        let options = Options {
            kept: Some(&kept),
            ..**options
        };
        self.prepared.book(register(touched.clone(), &nodes, &options)?.0)
    }

    fn check(
        &self,
        trees: &[usize],
        skip: &BTreeSet<String>,
        keep: bool,
    ) -> Result<Option<String>> {
        let checked = self.positions(trees, skip, keep).and_then(|positions| {
            let cache = Some(&self.prepared.cache);
            super::audit::evaluate_with(&positions, self.builder.rule.draws, Flips::Shared, cache)
                .map(|_| ())
        });
        match checked {
            Ok(_) => Ok(None),
            Err(error) => match error.downcast_ref::<FlipFailure>() {
                Some(failure) => Ok(Some(failure.to_string())),
                None => Err(error),
            },
        }
    }
}

impl flip_skip::Trial for Trials<'_> {
    /// master cycles と同じく、千日手の値を先後で分けて値の分かる手だけを伝播する。main を替えるかを決める
    /// 仮の登録の伝播で止まったときも同じく見分ける。
    fn failure(&self, trees: &[usize], skip: &BTreeSet<String>) -> Result<Option<String>> {
        self.check(trees, skip, true)
    }

    fn rough_failure(&self, trees: &[usize], skip: &BTreeSet<String>) -> Result<Option<String>> {
        self.check(trees, skip, false)
    }

    fn keys(&self, trees: &[usize], skip: &BTreeSet<String>) -> BTreeSet<String> {
        trees
            .iter()
            .flat_map(|&t| self.builder.trees[t].keys())
            .filter(|key| !contains_orientation(skip, key))
            .cloned()
            .collect()
    }
}

fn read_skip_keys(path: &Path) -> Result<BTreeSet<String>> {
    let file =
        std::fs::File::open(path).with_context(|| format!("{} を読めません", path.display()))?;
    let mut keys = BTreeSet::new();
    for (i, line) in BufReader::new(file).lines().enumerate() {
        let line =
            line.with_context(|| format!("{}: {} 行目を読めません", path.display(), i + 1))?;
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let parsed = || -> Result<String> {
            let parts: Vec<_> = line.split_whitespace().collect();
            ensure!(matches!(parts.len(), 3 | 4), "SFEN は 3 または 4 フィールドにしてください");
            let key = parts[..3].join(" ");
            let sfen = format!("{key} {}", parts.get(3).unwrap_or(&"1"));
            let position = position_from_sfen(&sfen)?;
            Ok(strip_ply(&position.to_sfen()).to_owned())
        };
        keys.insert(parsed().with_context(|| {
            format!("{}: {} 行目の局面キーが不正です: {line}", path.display(), i + 1)
        })?);
    }
    Ok(keys)
}

fn contains_orientation(keys: &BTreeSet<String>, key: &str) -> bool {
    keys.contains(key)
        || rshogi_book::flipped_key(&format!("{key} 1"))
            .is_some_and(|flipped| keys.contains(strip_ply(&flipped)))
}

fn skip_nodes(nodes: &mut BTreeMap<String, Node>, keys: &BTreeSet<String>) -> BTreeSet<String> {
    let mut skipped = BTreeSet::new();
    for key in keys {
        if nodes.remove(key).is_some() {
            skipped.insert(key.clone());
        }
        if let Some(flipped) = rshogi_book::flipped_key(&format!("{key} 1")) {
            let flipped = strip_ply(&flipped);
            if nodes.remove(flipped).is_some() {
                skipped.insert(flipped.to_owned());
            }
        }
    }
    skipped
}

/// 食い違いの一覧は確認だけの実行でも書くので、まだ無いファイルにだけ書く。既にあるファイル (元データ・
/// 木の出力) は、リンク・`..`・大小文字を区別しない名前などどの書き方で指しても上書きしない。
fn write_new(path: &Path, text: &str) -> Result<()> {
    use std::io::Write as _;
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(path)
        .with_context(|| {
            format!("{} に書けません (既にあるファイルには書きません)", path.display())
        })?;
    file.write_all(text.as_bytes())?;
    file.sync_all()?;
    Ok(())
}

pub(super) fn parse_node_moves(
    text: &str,
    tree: usize,
    known_nodes: Option<&BTreeSet<String>>,
) -> Result<BTreeMap<String, Node>> {
    let mut lines = text.lines();
    ensure!(
        lines.next() == Some(super::output::NODE_MOVES_HEADER),
        "{NODE_MOVES} の見出しが違います"
    );
    let mut nodes: BTreeMap<String, Node> = BTreeMap::new();
    for line in lines {
        let cells: Vec<_> = line.split('\t').collect();
        ensure!(cells.len() == 9, "{NODE_MOVES} の列の数が違います: {line}");
        if let Some(reason) = super::master_table::ply_side_mismatch(cells[0], cells[1]) {
            bail!("{NODE_MOVES} の ply: {reason}: {}", cells[0]);
        }
        let node = nodes.entry(cells[0].to_owned()).or_insert_with(|| Node {
            ply: cells[1].to_owned(),
            remaining: 0,
            nodes: 0,
            moves: Vec::new(),
            tree,
        });
        node.remaining = cells[3].parse()?;
        node.nodes = cells[4].parse()?;
        ensure!(matches!(cells[7], "0" | "1"), "{NODE_MOVES}: expanded は 0 / 1 にしてください");
        node.moves.push(NodeMove {
            app_human_ok: None,
            cond: "unknown".into(),
            mv: cells[5].to_owned(),
            value: cells[6].parse()?,
            value_kind: if cells[7] == "1" {
                "unknown".into()
            } else {
                "single".into()
            },
        });
    }
    let remaining: BTreeMap<_, _> =
        nodes.iter().map(|(key, node)| (key.clone(), node.remaining)).collect();
    for (key, node) in &mut nodes {
        for mv in &mut node.moves {
            let destination = child(key, &mv.mv)?;
            mv.value_kind = tree_value_kind(
                remaining.get(&destination).copied(),
                node.nodes,
                known_nodes.map(|known| known.contains(&destination)),
                mv.value_kind == "unknown",
            )?;
        }
    }
    Ok(nodes)
}

pub(super) fn app_value_kinds(
    nodes: &mut BTreeMap<String, Node>,
    known: &BTreeSet<String>,
) -> Result<()> {
    let remaining: BTreeMap<_, _> = nodes.iter().map(|(k, n)| (k.clone(), n.remaining)).collect();
    for (key, node) in nodes {
        for mv in &mut node.moves {
            let dest = child(key, &mv.mv)?;
            mv.value_kind = if known.contains(&dest) {
                tree_value_kind(
                    Some(remaining.get(&dest).copied().unwrap_or_default()),
                    node.nodes,
                    Some(true),
                    true,
                )?
            } else {
                "single".into()
            };
        }
    }
    Ok(())
}

pub(super) fn tree_value_kind(
    remaining: Option<usize>,
    nodes: u64,
    known: Option<bool>,
    expanded: bool,
) -> Result<String> {
    if let Some(depth) = remaining {
        let depth = depth.checked_add(1).context("行き先の remaining が大きすぎます")?;
        return Ok(format!("tree:{depth}"));
    }
    Ok(match (nodes, known, expanded) {
        (0, Some(true), _) => "tree:1",
        (_, Some(false), false) => "single",
        _ => "unknown",
    }
    .into())
}

/// 同じ局面は、通常区間の残り段数 (remaining) の大きい木を使う。同じなら先に渡した木。
/// 木どうしで 1 位が違った局面の数を返す。
pub(super) fn merge(into: &mut BTreeMap<String, Node>, from: BTreeMap<String, Node>) -> usize {
    let mut disagreements = 0;
    for (key, node) in from {
        match into.get(&key) {
            Some(old) => {
                if old.moves.first().map(|m| &m.mv) != node.moves.first().map(|m| &m.mv) {
                    disagreements += 1;
                }
                if node.remaining > old.remaining {
                    into.insert(key, node);
                }
            }
            None => {
                into.insert(key, node);
            }
        }
    }
    disagreements
}

#[derive(Debug, Clone, PartialEq)]
pub(super) struct Conflict {
    pub key: String,
    pub ply: String,
    pub main: String,
    pub source: String,
    pub tier: String,
    pub main_value: Option<i32>,
    pub best: String,
    pub value: i32,
    pub tree: usize,
    /// 元の main の伝播後の値が上なので残したときの値。`None` は source・curated で替えなかった局面。
    pub kept: Option<Kept>,
}
impl std::fmt::Display for Conflict {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let side = self.key.split(' ').nth(1).unwrap_or("-");
        let main_value = self.main_value.map_or_else(|| "-".into(), |v| v.to_string());
        write!(
            f,
            "{}\t{}\t{side}\t{}\t{}\t{}\t{main_value}\t{}\t{}",
            self.key, self.ply, self.main, self.source, self.tier, self.best, self.value
        )
    }
}

/// 木の中で先の局面を読んだ手か (行き先が同じ木の局面)。
fn expanded(mv: &NodeMove) -> bool {
    mv.value_kind.starts_with("tree:")
}

/// 元データの行に木の結果を当てる。評価値は手番の側から。
pub(super) fn register(
    rows: Vec<Row>,
    nodes: &BTreeMap<String, Node>,
    options: &Options,
) -> Result<(Vec<Row>, Vec<Conflict>, Summary)> {
    register_with_gap(rows, nodes, options, |best, candidate| {
        i64::from(best.value) - i64::from(candidate.value)
    })
}

pub(super) fn register_with_gap(
    mut rows: Vec<Row>,
    nodes: &BTreeMap<String, Node>,
    options: &Options,
    move_gap: impl Fn(&NodeMove, &NodeMove) -> i64,
) -> Result<(Vec<Row>, Vec<Conflict>, Summary)> {
    let mut summary = Summary::default();
    let mut conflicts = Vec::new();
    let mut by_key: BTreeMap<String, Vec<usize>> = BTreeMap::new();
    for (i, row) in rows.iter().enumerate() {
        by_key.entry(row.get("key").to_owned()).or_default().push(i);
    }
    let suffix = if options.note.is_empty() {
        String::new()
    } else {
        format!("。{}", options.note)
    };
    for (key, node) in nodes {
        let side = key.split(' ').nth(1).context("局面の手番がありません")?.to_owned();
        let existing = by_key.get(key).cloned().unwrap_or_default();
        let find =
            |rows: &[Row], mv: &str| existing.iter().copied().find(|&i| rows[i].get("move") == mv);
        let main = existing.iter().copied().find(|&i| rows[i].get("role") == "main");
        let curated_main = main.is_some_and(|i| rows[i].get("tier") == "curated");
        let playable: Vec<&NodeMove> = node
            .moves
            .iter()
            .filter(|m| {
                let record = find(&rows, &m.mv).is_some_and(|i| rows[i].get("role") == "record");
                if record {
                    summary.record_skipped += 1;
                }
                let bench = find(&rows, &m.mv).filter(|&i| rows[i].get("role") == "bench");
                let protected =
                    bench.is_some_and(|i| !options.schema.replaceable(rows[i].get("source")));
                summary.bench_protected += usize::from(protected);
                let curated_without_main =
                    bench.is_some_and(|i| rows[i].get("tier") == "curated" && !curated_main);
                summary.bench_curated_without_main += usize::from(curated_without_main);
                !record
                    && !protected
                    && !curated_without_main
                    && (options.revive_bench || bench.is_none())
            })
            .collect();
        let Some(best) = playable.first().copied() else {
            continue;
        };
        let gap = |m: &NodeMove| move_gap(best, m);
        let alt_gap = i64::from(options.alt_gap);
        let alts: Vec<&NodeMove> =
            playable[1..].iter().copied().filter(|m| gap(m) < alt_gap).collect();
        // 行の無い手だけを控えで足す。既にある行 (record・保護された控えを含む) の役割は変えない。
        let benches: Vec<&NodeMove> = playable[1..]
            .iter()
            .copied()
            .filter(|m| {
                let wanted = if expanded(m) {
                    options.bench_expanded
                } else {
                    options.bench_single
                };
                wanted && gap(m) >= alt_gap && find(&rows, &m.mv).is_none()
            })
            .collect();
        let best_was_bench = find(&rows, &best.mv).is_some_and(|i| rows[i].get("role") == "bench");
        for candidate in std::iter::once(best).chain(alts.iter().copied()) {
            if let Some(i) = find(&rows, &candidate.mv)
                && rows[i].get("role") == "bench"
            {
                let role = if main.is_none() && candidate.mv == best.mv {
                    "main"
                } else {
                    "alt"
                };
                rows[i].set("role", role.into());
                let note = append(
                    rows[i].get("note"),
                    format!("{}: 値が戻ったので bench から {role}", options.since),
                );
                rows[i].set("note", note);
                summary.bench_revived += 1;
            }
        }
        let nodes_text = format_nodes(node.nodes);
        let new_row = |mv: &NodeMove, role: &str, why: String| {
            Row::from_fields(&[
                ("key", key.clone()),
                ("ply", node.ply.clone()),
                ("move", mv.mv.clone()),
                ("role", role.into()),
                (
                    "source",
                    if mv.app_human_ok.is_some() {
                        "app"
                    } else {
                        options.source
                    }
                    .into(),
                ),
                ("evals", mv.value.to_string()),
                ("nodes", nodes_text.clone()),
                ("cond", mv.cond.clone()),
                ("value_kind", mv.value_kind.clone()),
                (
                    "lineage",
                    match mv.app_human_ok {
                        Some(true) => "app:human-ok",
                        Some(false) => "",
                        None => options.lineage,
                    }
                    .into(),
                ),
                ("tier", "wide".into()),
                ("since", options.since.into()),
                ("note", format!("{why}{suffix}")),
            ])
        };
        let first_new = rows.len();
        let curated = existing.iter().any(|&i| rows[i].get("tier") == "curated");
        match main {
            None => {
                if let Some(i) = find(&rows, &best.mv) {
                    ensure!(
                        best_was_bench,
                        "{key}: main の無い局面に {} の行があります",
                        rows[i].get("move")
                    );
                    rows[i].set("role", "main".into());
                } else {
                    rows.push(new_row(best, "main", "木の伝播後の 1 位".into()));
                    *summary.added_main.entry(side.clone()).or_default() += 1;
                }
            }
            Some(m) if rows[m].get("move") == best.mv => {}
            Some(m)
                if options.schema.replaceable(rows[m].get("source"))
                    && (options.replace_curated || (rows[m].get("tier") == "wide" && !curated))
                    && !options.kept.is_some_and(|kept| kept.contains_key(key)) =>
            {
                // curated の main を替えるときは新しい main を curated にし、この局面の curated の main を 1 つに保つ。
                let tier = rows[m].get("tier").to_owned();
                rows[m].set("role", "alt".into());
                rows[m].set("tier", "wide".into());
                let demoted = if tier == "curated" {
                    summary.replaced_curated += 1;
                    " (curated から wide)"
                } else {
                    ""
                };
                let note = append(
                    rows[m].get("note"),
                    format!(
                        "{}: 木の伝播後の 1 位でないので main から alt{demoted}",
                        options.since
                    ),
                );
                rows[m].set("note", note);
                match find(&rows, &best.mv) {
                    Some(i) => {
                        rows[i].set("role", "main".into());
                        rows[i].set("tier", tier.clone());
                        let note = append(
                            rows[i].get("note"),
                            format!("{}: 木の伝播後の 1 位なので alt から main", options.since),
                        );
                        rows[i].set("note", note);
                    }
                    None => {
                        let mut row = new_row(best, "main", "木の伝播後の 1 位".into());
                        row.set("tier", tier);
                        rows.push(row);
                    }
                }
                summary.replaced_main += 1;
            }
            Some(m) => {
                let main_move = rows[m].get("move");
                conflicts.push(Conflict {
                    key: key.clone(),
                    ply: node.ply.clone(),
                    main: main_move.into(),
                    source: rows[m].get("source").into(),
                    tier: rows[m].get("tier").into(),
                    main_value: node.moves.iter().find(|x| x.mv == main_move).map(|x| x.value),
                    best: best.mv.clone(),
                    value: best.value,
                    tree: node.tree,
                    kept: options.kept.and_then(|kept| kept.get(key)).cloned(),
                });
                summary.conflicts += 1;
                if find(&rows, &best.mv).is_none() {
                    rows.push(new_row(best, "alt", "木の伝播後の 1 位 (main と食い違い)".into()));
                    *summary.added_alt.entry(side.clone()).or_default() += 1;
                }
            }
        }
        let present: BTreeSet<String> =
            rows[first_new..].iter().map(|r| r.get("move").to_owned()).collect();
        for alt in alts {
            if find(&rows, &alt.mv).is_none() && !present.contains(&alt.mv) {
                rows.push(new_row(alt, "alt", format!("木の伝播後で 1 位との差 {}", gap(alt))));
                *summary.added_alt.entry(side.clone()).or_default() += 1;
            }
        }
        for bench in benches {
            let (what, count) = if expanded(bench) {
                ("木で先を読んだ手", &mut summary.added_bench)
            } else if bench.value_kind == "single" {
                ("木の 直接の読みの手", &mut summary.added_bench_single)
            } else {
                ("木の中で先を確かめられない手", &mut summary.added_bench_single)
            };
            let why = format!("{what}。伝播後で 1 位との差 {}", gap(bench));
            rows.push(new_row(bench, "bench", why));
            *count.entry(side.clone()).or_default() += 1;
        }
        for &i in &existing {
            let row = &rows[i];
            if row.get("role") == "record"
                || (row.get("role") == "bench" && !options.revive_bench)
                || !options.schema.replaceable(row.get("source"))
            {
                continue;
            }
            if let Some(m) = node.moves.iter().find(|m| m.mv == row.get("move")) {
                let value = m.value.to_string();
                // `+5` と `5` のように表記だけが違う値で、分かっている条件を失わない。
                let same_value = row.get("evals").parse::<i64>().ok() == Some(i64::from(m.value))
                    && row.get("nodes") == nodes_text;
                let keep_known = |old: &str, new: &str| {
                    if same_value && new == "unknown" && !old.is_empty() {
                        old.to_owned()
                    } else {
                        new.to_owned()
                    }
                };
                let cond = keep_known(row.get("cond"), &m.cond);
                let kind = keep_known(row.get("value_kind"), &m.value_kind);
                let app_origin = m.app_human_ok.map(|ok| {
                    let mut lineage: Vec<_> = row
                        .get("lineage")
                        .split(',')
                        .filter(|token| !token.is_empty() && *token != "app:human-ok")
                        .collect();
                    if ok {
                        lineage.push("app:human-ok");
                    }
                    lineage.join(",")
                });
                if row.get("evals") != value
                    || row.get("nodes") != nodes_text
                    || row.get("cond") != cond
                    || app_origin.as_ref().is_some_and(|lineage| {
                        row.get("source") != "app" || row.get("lineage") != lineage
                    })
                    || row.get("value_kind") != kind
                {
                    if let Some(lineage) = app_origin {
                        rows[i].set("source", "app".into());
                        rows[i].set("lineage", lineage);
                    }
                    rows[i].set("evals", value);
                    rows[i].set("nodes", nodes_text.clone());
                    rows[i].set("cond", cond);
                    rows[i].set("value_kind", kind);
                    summary.evals_updated += 1;
                }
            }
        }
    }
    sort_rows(&mut rows);
    validate(&rows)?;
    for row in &rows {
        options.schema.validate_row(row)?;
    }
    Ok((rows, conflicts, summary))
}

/// 登録後の行の並び (key・role・手の順)。
fn sort_rows(rows: &mut [Row]) {
    rows.sort_by(|a, b| {
        let role = |r: &Row| ROLES.iter().position(|x| *x == r.get("role"));
        (a.get("key"), role(a), a.get("move")).cmp(&(b.get("key"), role(b), b.get("move")))
    });
}

fn tree_fingerprint(dir: &Path) -> Result<Option<String>> {
    let path = dir.join("registration_status.json");
    match std::fs::read(&path) {
        Ok(bytes) => {
            let status: serde_json::Value = serde_json::from_slice(&bytes)?;
            status
                .get("fingerprint")
                .map(|fp| {
                    fp.as_str().context("fingerprint は文字列にしてください").map(str::to_owned)
                })
                .transpose()
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error.into()),
    }
}

/// 登録が受け付ける `STATUS` の内容。
pub(super) fn is_done(status: &str) -> bool {
    status == "DONE\n"
}

/// 木の出力先の読みのファイル (`d<段>.jsonl`)。
pub(super) fn reading_files(dir: &Path) -> Result<Vec<PathBuf>> {
    let mut paths = Vec::new();
    for entry in std::fs::read_dir(dir)? {
        let entry = entry?;
        let name = entry.file_name().to_string_lossy().into_owned();
        if name
            .strip_prefix('d')
            .and_then(|s| s.strip_suffix(".jsonl"))
            .is_some_and(|s| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit()))
        {
            paths.push(entry.path());
        }
    }
    paths.sort();
    Ok(paths)
}

pub(super) fn tree_readings(dir: &Path) -> Result<Vec<super::journal::Reading>> {
    use std::io::BufRead;
    let mut readings = Vec::new();
    for path in reading_files(dir)? {
        for line in std::io::BufReader::new(std::fs::File::open(path)?).lines() {
            readings.push(serde_json::from_str(&line?)?);
        }
    }
    Ok(readings)
}

#[cfg(test)]
fn tree_condition(dir: &Path, journal: Option<&Path>, schema: &Schema) -> Result<String> {
    let fingerprint = match tree_fingerprint(dir)? {
        Some(fp) => Some(fp),
        None => match journal {
            Some(path) => {
                let matched =
                    super::journal::match_fingerprints(&[path.to_owned()], &[tree_readings(dir)?])?
                        .remove(0);
                super::journal::single_fingerprint(&matched).map(str::to_owned)
            }
            None => None,
        },
    };
    fingerprint.map_or_else(|| Ok("unknown".into()), |fp| schema.condition(&fp))
}

pub(super) fn append(note: &str, text: String) -> String {
    if note.is_empty() {
        text
    } else {
        format!("{note}。{text}")
    }
}

#[cfg(test)]
mod tests {
    use super::super::master_table::COLUMNS;
    use super::*;

    #[test]
    fn auto_skip_flip_jobs_cli_requires_positive_count_and_auto_skip() {
        use clap::Parser;
        #[derive(Parser)]
        struct Cli {
            #[command(flatten)]
            register: RegisterArgs,
        }
        let parse = |extra: &[&str]| {
            Cli::try_parse_from(
                [
                    "register",
                    "--master",
                    "moves.tsv",
                    "--since",
                    "T",
                    "--conflicts",
                    "c.tsv",
                    "tree",
                ]
                .into_iter()
                .chain(extra.iter().copied()),
            )
        };
        assert_eq!(parse(&[]).unwrap().register.auto_skip_flip_jobs, 4);
        assert!(parse(&["--auto-skip-flip-jobs", "1"]).is_err());
        assert!(parse(&["--auto-skip-flip", "auto.txt", "--auto-skip-flip-jobs", "0"]).is_err());
        for jobs in ["1", "4"] {
            let cli = parse(&[
                "--auto-skip-flip",
                "auto.txt",
                "--auto-skip-flip-jobs",
                jobs,
            ])
            .unwrap();
            assert_eq!(cli.register.auto_skip_flip_jobs.to_string(), jobs);
        }
    }

    const B: &str = "pos1 b -";
    const W: &str = "pos2 w -";

    fn row(key: &str, mv: &str, role: &str, source: &str, tier: &str, evals: &str) -> String {
        crate::book_tree::master_table::test_line(&[
            ("key", key.into()),
            ("ply", "10".into()),
            ("move", mv.into()),
            ("role", role.into()),
            ("source", source.into()),
            ("evals", evals.into()),
            ("nodes", "7e9".into()),
            ("tier", tier.into()),
            ("since", "old".into()),
            ("note", "n".into()),
        ])
    }
    fn master(rows: &[String]) -> Vec<Row> {
        let mut text = COLUMNS.join("\t");
        for r in rows {
            text.push('\n');
            text.push_str(r);
        }
        parse_master(&text).unwrap()
    }
    fn node(moves: &[(&str, i32)], remaining: usize, tree: usize) -> Node {
        Node {
            ply: "12".into(),
            remaining,
            nodes: 1_000_000_000,
            moves: moves
                .iter()
                .map(|(m, v)| NodeMove {
                    app_human_ok: None,
                    cond: "unknown".into(),
                    mv: (*m).into(),
                    value: *v,
                    value_kind: if remaining >= 1 {
                        format!("tree:{remaining}")
                    } else {
                        "single".into()
                    },
                })
                .collect(),
            tree,
        }
    }
    fn options() -> Options<'static> {
        static SCHEMA: std::sync::LazyLock<Schema> = std::sync::LazyLock::new(Schema::default);
        Options {
            schema: &SCHEMA,
            since: "tag",
            note: "plan",
            alt_gap: 40,
            bench_expanded: false,
            bench_single: false,
            source: "read",
            lineage: "",
            replace_curated: false,
            revive_bench: true,
            kept: None,
        }
    }
    fn find<'a>(rows: &'a [Row], key: &str, mv: &str) -> Option<&'a Row> {
        rows.iter().find(|r| r.get("key") == key && r.get("move") == mv)
    }

    #[test]
    fn new_positions_of_both_sides_get_main_and_close_alts() {
        let nodes = BTreeMap::from([
            (B.into(), node(&[("a", 50), ("b", 11), ("c", 10)], 2, 0)),
            (W.into(), node(&[("x", -80), ("y", -100)], 0, 0)),
        ]);
        let (rows, conflicts, summary) = register(master(&[]), &nodes, &options()).unwrap();
        assert!(conflicts.is_empty());
        let a = find(&rows, B, "a").unwrap();
        assert_eq!(
            (a.get("role"), a.get("source"), a.get("evals"), a.get("nodes")),
            ("main", "read", "50", "1e9")
        );
        assert_eq!((a.get("tier"), a.get("since"), a.get("ply")), ("wide", "tag", "12"));
        assert!(a.get("note").ends_with("。plan"));
        assert_eq!(find(&rows, B, "b").unwrap().get("role"), "alt");
        assert!(find(&rows, B, "c").is_none());
        assert_eq!(find(&rows, W, "x").unwrap().get("role"), "main");
        assert_eq!(find(&rows, W, "y").unwrap().get("role"), "alt");
        assert_eq!(summary.added_main, BTreeMap::from([("b".into(), 1), ("w".into(), 1)]));
        assert_eq!(summary.added_alt, BTreeMap::from([("b".into(), 1), ("w".into(), 1)]));
    }

    #[test]
    fn skip_keys_preserve_existing_rows_and_omit_new_positions() {
        let b = "4k4/9/9/9/9/9/9/9/4K4 b -";
        let w = child(b, "5i4i").unwrap();
        let added = child(&w, "5a4a").unwrap();
        let absent = child(&added, "4i3i").unwrap();
        let original = master(&[
            row(b, "5i6i", "main", "read", "curated", "1,2"),
            row(b, "5i4i", "alt", "read", "wide", "3"),
            row(b, "5i5h", "bench", "read", "wide", "4"),
        ]);
        let mut nodes = BTreeMap::from([
            (b.into(), node(&[("5i4i", 50), ("5i5h", 49), ("5i6h", 48)], 2, 0)),
            (w.clone(), node(&[("5a4a", 10)], 1, 0)),
            (added.clone(), node(&[("4i3i", 20), ("4i4h", 19)], 0, 0)),
        ]);
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("skip.txt");
        std::fs::write(&path, format!("# 除外\n\n {b} 17 \n{w}\n{b}\n{absent}\n")).unwrap();
        let keys = read_skip_keys(&path).unwrap();
        assert_eq!(keys.len(), 3);
        let skipped = skip_nodes(&mut nodes, &keys);
        assert_eq!(skipped.len(), 2);
        assert_eq!(keys.iter().filter(|key| !contains_orientation(&skipped, key)).count(), 1);
        let options = Options {
            replace_curated: true,
            ..options()
        };
        let (rows, conflicts, summary) = register(original.clone(), &nodes, &options).unwrap();
        let preserved: Vec<_> = rows.iter().filter(|r| r.get("key") == b).cloned().collect();
        assert_eq!(format_master(&preserved), format_master(&original));
        assert!(!rows.iter().any(|r| r.get("key") == w));
        assert_eq!(find(&rows, &added, "4i3i").unwrap().get("role"), "main");
        assert_eq!(find(&rows, &added, "4i4h").unwrap().get("role"), "alt");
        assert_eq!(summary.added_main["b"], 1);
        assert_eq!(summary.added_alt["b"], 1);
        assert_eq!(summary.evals_updated, 0);
        assert_eq!(summary.replaced_main, 0);
        assert_eq!(summary.bench_revived, 0);
        assert!(conflicts.is_empty());
    }

    #[test]
    fn skip_keys_normalize_ply_and_hand_order() {
        let key = "4k4/9/9/9/9/9/9/9/4K4 b 2BP";
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("skip.txt");
        for input in [
            format!("{key} 17"),
            format!("{key} +1"),
            format!("{key} -0"),
            key.replace("2BP", "P2B"),
            format!("{} +1", key.replace("2BP", "P2B")),
        ] {
            std::fs::write(&path, &input).unwrap();
            let keys = read_skip_keys(&path).unwrap();
            assert_eq!(keys, BTreeSet::from([key.to_owned()]), "{input}");
            let mut nodes = BTreeMap::from([(key.into(), node(&[("5i4i", 90)], 0, 0))]);
            assert_eq!(skip_nodes(&mut nodes, &keys).len(), 1, "{input}");
            let original = master(&[row(key, "5i4i", "main", "read", "wide", "3")]);
            let (rows, _, summary) = register(original.clone(), &nodes, &options()).unwrap();
            assert_eq!(format_master(&rows), format_master(&original), "{input}");
            assert_eq!(summary.evals_updated, 0);
        }
    }

    #[test]
    fn skipped_positions_do_not_count_as_tree_disagreements() {
        let key = "4k4/9/9/9/9/9/9/9/4K4 b -";
        let keys = BTreeSet::from([key.to_owned()]);
        let mut merged = BTreeMap::new();
        let mut skipped = BTreeSet::new();
        let mut disagreements = 0;
        for (tree, mv) in ["5i4i", "5i6i"].into_iter().enumerate() {
            let mut nodes = BTreeMap::from([(key.into(), node(&[(mv, 10)], 0, tree))]);
            skipped.extend(skip_nodes(&mut nodes, &keys));
            disagreements += merge(&mut merged, nodes);
        }
        assert_eq!(skipped.len(), 1);
        assert_eq!(disagreements, 0);
    }

    #[test]
    fn skip_keys_match_both_orientations_and_reject_invalid_sfen() {
        let b = "4k4/9/9/9/9/9/9/9/4K4 b -";
        let flipped = rshogi_book::flipped_key(&format!("{b} 1")).unwrap();
        let flipped = strip_ply(&flipped);
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("skip.txt");
        std::fs::write(&path, format!("{b}\n")).unwrap();
        let mut nodes = BTreeMap::from([
            (b.into(), node(&[("5i4i", 10)], 0, 0)),
            (flipped.into(), node(&[("5a4a", 10)], 0, 0)),
        ]);
        let keys = read_skip_keys(&path).unwrap();
        assert_eq!(skip_nodes(&mut nodes, &keys).len(), 2);
        assert!(nodes.is_empty());
        nodes.insert(flipped.into(), node(&[("5a4a", 10)], 0, 0));
        let skipped = skip_nodes(&mut nodes, &keys);
        assert_eq!(skipped.len(), 1);
        assert!(contains_orientation(&skipped, b));
        assert!(nodes.is_empty());
        for invalid in [
            "pos1 b -".to_owned(),
            b.replace(" b ", " x "),
            b.replace(" b -", " b X"),
            format!("{b} bad"),
            format!("{b} 1 extra"),
            "4k4/9/9/9/9/9/9/9/4K4 b".to_owned(),
        ] {
            std::fs::write(&path, format!("# 除外\n{invalid}\n")).unwrap();
            let error = read_skip_keys(&path).unwrap_err();
            assert!(error.to_string().contains("2 行目の局面キーが不正"), "{error}");
        }
    }

    #[test]
    fn read_main_is_replaced_but_owner_and_curated_mains_become_conflicts() {
        let k3 = "pos3 b -";
        let rows = master(&[
            row(B, "old", "main", "read", "wide", "1,2"),
            row(B, "new", "alt", "read", "wide", "5"),
            row(W, "pinned", "main", "team", "wide", "9"),
            row(k3, "careful", "main", "read", "curated", "3"),
        ]);
        let nodes = BTreeMap::from([
            (B.into(), node(&[("new", 30), ("old", -20)], 1, 0)),
            (W.into(), node(&[("tree", 10), ("pinned", 0)], 1, 1)),
            (k3.into(), node(&[("better", 60), ("careful", 0)], 1, 0)),
        ]);
        let (rows, conflicts, summary) = register(rows, &nodes, &options()).unwrap();
        assert_eq!(find(&rows, B, "new").unwrap().get("role"), "main");
        let old = find(&rows, B, "old").unwrap();
        assert_eq!((old.get("role"), old.get("evals"), old.get("since")), ("alt", "-20", "old"));
        let pinned = find(&rows, W, "pinned").unwrap();
        assert_eq!((pinned.get("role"), pinned.get("evals")), ("main", "9"));
        assert_eq!(find(&rows, W, "tree").unwrap().get("role"), "alt");
        assert_eq!(find(&rows, k3, "careful").unwrap().get("role"), "main");
        assert_eq!(find(&rows, k3, "better").unwrap().get("role"), "alt");
        assert_eq!(summary.replaced_main, 1);
        assert_eq!(conflicts.len(), 2);
        assert_eq!(
            (conflicts[0].main.as_str(), conflicts[0].main_value, conflicts[0].best.as_str()),
            ("pinned", Some(0), "tree")
        );
        assert_eq!(conflicts[0].tree, 1);
        assert_eq!(conflicts[1].main, "careful");
    }

    #[test]
    fn replace_curated_moves_curated_mains_but_keeps_protected_sources() {
        let k3 = "pos3 b -";
        let rows = master(&[
            row(B, "careful", "main", "read", "curated", "3"),
            row(B, "side", "alt", "read", "curated", "1"),
            row(W, "plugged", "main", "plug", "curated", "9"),
            row(k3, "old", "main", "read", "wide", "1"),
            row(k3, "never", "record", "read", "curated", "-30000"),
        ]);
        let nodes = BTreeMap::from([
            (B.into(), node(&[("better", 60), ("careful", 0)], 1, 0)),
            (W.into(), node(&[("tree", 60), ("plugged", 0)], 1, 0)),
            (k3.into(), node(&[("new", 30), ("old", -20)], 1, 0)),
        ]);
        let options = Options {
            replace_curated: true,
            ..options()
        };
        let (rows, conflicts, summary) = register(rows, &nodes, &options).unwrap();
        let get = |key, mv| {
            let r = find(&rows, key, mv).unwrap();
            (r.get("role").to_owned(), r.get("tier").to_owned())
        };
        assert_eq!(get(B, "better"), ("main".into(), "curated".into()));
        assert_eq!(get(B, "careful"), ("alt".into(), "wide".into()));
        assert_eq!(get(B, "side"), ("alt".into(), "curated".into()));
        assert_eq!(get(W, "plugged"), ("main".into(), "curated".into()));
        assert_eq!(get(k3, "new"), ("main".into(), "wide".into()));
        assert_eq!(get(k3, "never"), ("record".into(), "curated".into()));
        assert_eq!((summary.replaced_main, summary.replaced_curated, conflicts.len()), (2, 1, 1));
        assert!(find(&rows, B, "careful").unwrap().get("note").ends_with("(curated から wide)"));
        assert_eq!(conflicts[0].main, "plugged");
    }

    #[test]
    fn replace_curated_promotes_an_existing_alt_with_the_main_tier() {
        let rows = master(&[
            row(B, "careful", "main", "read", "curated", "3"),
            row(B, "better", "alt", "read", "wide", "1"),
        ]);
        let nodes = BTreeMap::from([(B.into(), node(&[("better", 60), ("careful", 0)], 1, 0))]);
        let options = Options {
            replace_curated: true,
            ..options()
        };
        let (rows, conflicts, summary) = register(rows, &nodes, &options).unwrap();
        let better = find(&rows, B, "better").unwrap();
        assert_eq!((better.get("role"), better.get("tier")), ("main", "curated"));
        let careful = find(&rows, B, "careful").unwrap();
        assert_eq!((careful.get("role"), careful.get("tier")), ("alt", "wide"));
        assert_eq!((summary.replaced_main, conflicts.len()), (1, 0));
    }

    #[test]
    fn curated_record_rows_also_keep_the_main() {
        let rows = master(&[
            row(B, "old", "main", "read", "wide", "1"),
            row(B, "never", "record", "read", "curated", "-30000"),
        ]);
        let nodes = BTreeMap::from([(B.into(), node(&[("new", 30), ("old", -20)], 1, 0))]);
        let (rows, conflicts, summary) = register(rows, &nodes, &options()).unwrap();
        assert_eq!(find(&rows, B, "old").unwrap().get("role"), "main");
        assert_eq!(find(&rows, B, "new").unwrap().get("role"), "alt");
        assert_eq!((conflicts.len(), summary.replaced_main), (1, 0));
    }

    #[test]
    fn conflicts_are_written_only_to_a_new_file() {
        let dir = tempfile::tempdir().unwrap();
        let master = dir.path().join("moves.tsv");
        std::fs::write(&master, "x").unwrap();
        assert!(write_new(&master, "y").is_err());
        #[cfg(unix)]
        {
            let link = dir.path().join("dangling.tsv");
            std::os::unix::fs::symlink(dir.path().join("none"), &link).unwrap();
            assert!(write_new(&link, "y").is_err());
            assert!(!dir.path().join("none").exists());
        }
        assert_eq!(std::fs::read_to_string(&master).unwrap(), "x");
        write_new(&dir.path().join("conflicts.tsv"), "z").unwrap();
    }

    #[test]
    fn run_checks_trees_and_writes_the_master_only_with_apply() {
        const B: &str = "4k4/9/9/9/9/9/9/9/4K4 b -";
        let white = child(B, "5i4i").unwrap();
        let w = white.as_str();
        let dir = tempfile::tempdir().unwrap();
        let master_path = dir.path().join("moves.tsv");
        let original = format_master(&master(&[row(B, "pinned", "main", "pin", "wide", "")]));
        std::fs::write(&master_path, &original).unwrap();
        let tree = dir.path().join("tree");
        std::fs::create_dir(&tree).unwrap();
        std::fs::write(tree.join("STATUS"), "DONE\n").unwrap();
        std::fs::write(
            tree.join(NODE_MOVES),
            format!("key\tply\tlevel\tremaining\tnodes\tmove\tvalue\texpanded\trank\n{B}\t3\t0\t2\t1000000000\t5i4i\t40\t1\t1\n{w}\t4\t1\t1\t1000000000\t5a4a\t-5\t1\t1\n"),
        )
        .unwrap();
        let args = |trees: Vec<PathBuf>, apply| RegisterArgs {
            master: master_path.clone(),
            schema: None,
            journal: Vec::new(),
            since: "tag".into(),
            note: String::new(),
            alt_gap: 40,
            bench_expanded: false,
            bench_single: false,
            replace_curated: false,
            skip_keys: None,
            node_sources: None,
            conflicts: dir.path().join("conflicts.tsv"),
            apply,
            switch_rule: SwitchRule::Line,
            single: switch::test_args(),
            keep_line: None,
            keep_min_depth: None,
            bridge_replies: false,
            opp_bench: false,
            with_bench: false,
            draw_value_black: -70,
            draw_value_white: 0,
            auto_skip_flip: None,
            auto_skip_flip_jobs: 4,
            auto_skip_flip_rounds: 10,
            trees,
        };
        run(args(vec![tree.clone()], false)).unwrap();
        assert_eq!(std::fs::read_to_string(&master_path).unwrap(), original);
        let conflicts = std::fs::read_to_string(dir.path().join("conflicts.tsv")).unwrap();
        assert_eq!(conflicts.lines().count(), 2);
        let line = conflicts.lines().nth(1).unwrap();
        assert!(line.starts_with(&format!("{B}\t3\tb\tpinned\tpin\twide\t-\t5i4i\t40\t")));
        assert!(line.ends_with("\tprotected\t-\t-\t-\t-\t-\t-\t-"));
        assert_eq!(conflicts.lines().next().unwrap().split('\t').count(), line.split('\t').count());
        assert!(run(args(vec![tree.clone()], true)).is_err());
        assert_eq!(std::fs::read_to_string(&master_path).unwrap(), original);
        std::fs::remove_file(dir.path().join("conflicts.tsv")).unwrap();
        run(args(vec![tree.clone()], true)).unwrap();
        let rows = parse_master(&std::fs::read_to_string(&master_path).unwrap()).unwrap();
        assert_eq!(find(&rows, w, "5a4a").unwrap().get("role"), "main");
        assert_eq!(
            find(&rows, B, "5i4i").unwrap().get("note"),
            "木の伝播後の 1 位 (main と食い違い)"
        );

        let skipped_original =
            format_master(&master(&[row(B, "5i4i", "main", "read", "wide", "7")]));
        std::fs::write(&master_path, &skipped_original).unwrap();
        let skip_path = dir.path().join("skip.txt");
        let mut skipping = args(vec![tree.clone()], true);
        std::fs::write(&skip_path, rshogi_book::flipped_key(&format!("{B} 1")).unwrap()).unwrap();
        let sources = dir.path().join("sources.tsv");
        skipping.node_sources = Some(sources.clone());
        skipping.skip_keys = Some(skip_path);
        skipping.conflicts = dir.path().join("skipped-conflicts.tsv");
        run(skipping).unwrap();
        assert_eq!(std::fs::read_to_string(sources).unwrap(), format!("key\ttree\n{w}\t0\n"));
        let rows = parse_master(&std::fs::read_to_string(&master_path).unwrap()).unwrap();
        assert_eq!(find(&rows, B, "5i4i").unwrap().get("evals"), "7");
        let preserved: Vec<_> = rows.iter().filter(|row| row.get("key") == B).cloned().collect();
        assert_eq!(format_master(&preserved), skipped_original);
        assert_eq!(find(&rows, w, "5a4a").unwrap().get("role"), "main");

        let missing = dir.path().join("typo");
        assert!(run(args(vec![missing.clone()], false)).is_err());
        assert!(!missing.exists());
        std::fs::write(tree.join("STATUS"), "NOT_READY\n").unwrap();
        assert!(run(args(vec![tree.clone()], false)).is_err());
        std::fs::write(tree.join("STATUS"), "DONE\n").unwrap();
        std::fs::remove_file(tree.join(NODE_MOVES)).unwrap();
        assert!(run(args(vec![tree], false)).is_err());
    }

    /// 木 `bad` が S に `leaf` の値の 5i6i を足し、`main_changes` なら 5i6i を木の 1 位にする。
    fn auto_skip_flip_scenario(leaf: i32, main_changes: bool) {
        // S から玉だけの 4 手で S に戻る循環。T から指すと S の後手番 (元データに無い) に着き、盤が点対称なので
        // 反転キーで S に合流する。木が S に千日手の値の間 (-70 と 70 の間) の値の手を足すと、千日手を -70 とみる先手はその手、+70 とみる後手は
        // 循環を選ぶので、S の 1 行では両方の向きを表せない。
        const S: &str = "4k4/9/9/9/9/9/9/9/4K4 b -";
        const T: &str = "4k4/9/9/9/9/9/9/4K4/9 b -";
        const U: &str = "4k4/9/9/9/9/9/9/9/4K4 b G";
        let c1 = child(S, "5i4i").unwrap();
        let c2 = child(&c1, "5a4a").unwrap();
        let c3 = child(&c2, "4i5i").unwrap();
        assert_eq!(child(&c3, "4a5a").unwrap(), S);
        let dir = tempfile::tempdir().unwrap();
        let master_path = dir.path().join("moves.tsv");
        let original = format_master(&master(&[
            row(S, "5i4i", "main", "read", "wide", "0"),
            row(&c1, "5a4a", "main", "read", "wide", "0"),
            row(&c2, "4i5i", "main", "read", "wide", "0"),
            row(&c3, "4a5a", "main", "read", "wide", "0"),
            row(T, "5h5i", "main", "read", "wide", "0"),
        ]));
        let header = "key\tply\tlevel\tremaining\tnodes\tmove\tvalue\texpanded\trank\n";
        let tree = |name: &str, lines: &str| {
            let tree = dir.path().join(name);
            std::fs::create_dir(&tree).unwrap();
            std::fs::write(tree.join("STATUS"), "DONE\n").unwrap();
            std::fs::write(tree.join(NODE_MOVES), format!("{header}{lines}")).unwrap();
            tree
        };
        let clean = tree("clean", &format!("{U}\t1\t0\t0\t1000000000\t5i4h\t10\t0\t1\n"));
        let (first, second) = if main_changes {
            (("5i6i", leaf), ("5i4i", 0))
        } else {
            (("5i4i", 0), ("5i6i", leaf))
        };
        let bad = tree(
            "bad",
            &format!(
                "{S}\t1\t0\t0\t1000000000\t{}\t{}\t0\t1\n{S}\t1\t0\t0\t1000000000\t{}\t{}\t0\t2\n",
                first.0, first.1, second.0, second.1
            ),
        );
        let out = dir.path().join("found.txt");
        let args = |name: &str, auto: Option<PathBuf>, rounds| RegisterArgs {
            master: master_path.clone(),
            schema: None,
            journal: Vec::new(),
            since: "tag".into(),
            note: String::new(),
            alt_gap: 40,
            bench_expanded: false,
            bench_single: false,
            replace_curated: false,
            skip_keys: None,
            node_sources: None,
            conflicts: dir.path().join(name),
            apply: true,
            switch_rule: SwitchRule::Propagated,
            single: switch::test_args(),
            keep_line: None,
            keep_min_depth: None,
            bridge_replies: false,
            opp_bench: false,
            with_bench: false,
            draw_value_black: -70,
            draw_value_white: 70,
            auto_skip_flip: auto,
            auto_skip_flip_jobs: 4,
            auto_skip_flip_rounds: rounds,
            trees: vec![clean.clone(), bad.clone()],
        };
        let draws = DrawValues {
            black: -70,
            white: 70,
        };
        let flip_failure = |path: &Path| {
            let positions = super::super::master_table::read_master(path).unwrap().0;
            let error = super::super::audit::evaluate(&positions, draws).unwrap_err();
            assert!(error.downcast_ref::<FlipFailure>().is_some(), "{error}");
        };

        // 付けないと今のまま登録し、反転キーの合流は後の master cycles で止まる。main を替えるときは、替えるかを
        // 決める伝播で登録が止まる。
        std::fs::write(&master_path, &original).unwrap();
        if main_changes {
            let error = run(args("c1.tsv", None, 10)).unwrap_err();
            assert!(error.downcast_ref::<FlipFailure>().is_some(), "{error:#}");
            assert_eq!(std::fs::read_to_string(&master_path).unwrap(), original);
        } else {
            run(args("c1.tsv", None, 10)).unwrap();
            flip_failure(&master_path);
            // 定跡を直接の key だけで引く前提の伝播は、同じ元データで止まらない。
            let positions = super::super::master_table::read_master(&master_path).unwrap().0;
            super::super::audit::evaluate_with(&positions, draws, Flips::DirectLookup, None)
                .unwrap();
        }
        assert!(!out.exists());

        std::fs::write(&master_path, &original).unwrap();
        run(args("c2.tsv", Some(out.clone()), 10)).unwrap();
        assert_eq!(std::fs::read_to_string(&out).unwrap(), format!("{S}\n"));
        let positions = super::super::master_table::read_master(&master_path).unwrap().0;
        super::super::audit::evaluate(&positions, draws).unwrap();
        let rows = parse_master(&std::fs::read_to_string(&master_path).unwrap()).unwrap();
        assert!(find(&rows, U, "5i4h").is_some());
        assert!(find(&rows, S, "5i6i").is_none());

        // 上限の回数で通らなければ、見つけた局面だけ書いて元データは書き換えない。
        std::fs::write(&master_path, &original).unwrap();
        assert!(run(args("c3.tsv", Some(out.clone()), 0)).is_err());
        assert_eq!(std::fs::read_to_string(&master_path).unwrap(), original);
        assert_eq!(std::fs::read_to_string(&out).unwrap(), "");
    }

    #[test]
    fn trials_register_the_same_positions_as_registering_every_row() {
        const R: &str = "4k4/9/9/9/9/9/9/9/4K4 b -";
        // 木に無い局面。alt が手の順に並んでいない。
        const X: &str = "4k4/9/9/9/9/9/9/9/4K4 b G";
        let a = child(R, "5i4i").unwrap();
        let b = child(R, "5i6i").unwrap();
        let rows = master(&[
            row(X, "5i6h", "alt", "read", "wide", "3"),
            row(X, "5i4h", "alt", "read", "wide", "4"),
            row(X, "5i5h", "main", "read", "wide", "5"),
            row(X, "G*5h", "bench", "read", "wide", "1"),
            row(R, "5i4i", "main", "read", "wide", "10"),
            row(&a, "5a4a", "main", "read", "wide", "-50"),
            row(&b, "5a6a", "main", "read", "wide", "-50"),
        ]);
        let options = options();
        let builder = Builder {
            trees: vec![
                BTreeMap::from([(R.to_owned(), node(&[("5i6i", 30), ("5i4i", 5)], 1, 0))]),
                BTreeMap::from([(a.clone(), node(&[("5a6a", 20), ("5a4a", -5)], 0, 1))]),
            ],
            options: &options,
            rule: keep::KeepRule {
                rule: SwitchRule::Propagated,
                line: 20,
                min_depth: 1,
                draws: DrawValues::both(0),
                fill: Fill::Off,
                opp_bench: true,
                with_bench: false,
            },
        };
        let trials = Trials {
            prepared: Prepared::new(&rows, &builder.trees, false).unwrap(),
            builder: &builder,
        };
        let every_row = |trees: &[usize], skip: &BTreeSet<String>, keep: bool| {
            let mut merged = Merged::default();
            for &tree in trees {
                merged.add(builder.trees[tree].clone(), skip);
            }
            let rows = if keep {
                builder.register_merged(rows.clone(), merged).unwrap().rows
            } else {
                register(rows.clone(), &merged.nodes, &options).unwrap().0
            };
            positions_from_rows(numbered(rows)).unwrap().0
        };
        let skips = [BTreeSet::new(), BTreeSet::from([R.to_owned()])];
        for trees in [&[][..], &[0], &[1], &[0, 1]] {
            for skip in &skips {
                for keep in [true, false] {
                    assert_eq!(
                        trials.positions(trees, skip, keep).unwrap(),
                        every_row(trees, skip, keep),
                        "{trees:?} {skip:?} {keep}"
                    );
                }
            }
        }
        // 同点なので元の main を残す。判定を省いた登録とは main と alt の順だけが違う。
        let main = |keep| trials.positions(&[0], &skips[0], keep).unwrap()[R].moves[0].mv.clone();
        assert_eq!((main(true).as_str(), main(false).as_str()), ("5i4i", "5i6i"));
    }

    #[test]
    fn auto_skip_flip_skips_the_tree_position_that_breaks_the_flipped_orientation() {
        auto_skip_flip_scenario(-30, false);
        auto_skip_flip_scenario(10, true);
    }

    #[test]
    fn run_demotes_needless_unpromotions_and_does_not_register_them_from_trees() {
        const W: &str = "4k4/7b1/9/9/9/9/9/9/4K4 w -";
        let dir = tempfile::tempdir().unwrap();
        let master_path = dir.path().join("moves.tsv");
        std::fs::write(
            &master_path,
            format_master(&master(&[
                row(W, "2b7g", "main", "ext", "wide", "50"),
                row(W, "2b3c", "alt", "ext", "wide", "45"),
                row(W, "2b6f", "alt", "ext", "wide", "20"),
            ])),
        )
        .unwrap();
        let tree = dir.path().join("tree");
        std::fs::create_dir(&tree).unwrap();
        std::fs::write(tree.join("STATUS"), "DONE\n").unwrap();
        std::fs::write(
            tree.join(NODE_MOVES),
            format!("key\tply\tlevel\tremaining\tnodes\tmove\tvalue\texpanded\trank\n{W}\t2\t0\t0\t1000000000\t2b8h\t90\t0\t1\n{W}\t2\t0\t0\t1000000000\t2b6f\t35\t0\t2\n"),
        )
        .unwrap();
        run(RegisterArgs {
            master: master_path.clone(),
            schema: None,
            journal: Vec::new(),
            since: "tag".into(),
            note: String::new(),
            alt_gap: 40,
            bench_expanded: false,
            bench_single: false,
            replace_curated: false,
            skip_keys: None,
            node_sources: None,
            conflicts: dir.path().join("conflicts.tsv"),
            apply: true,
            switch_rule: SwitchRule::Line,
            single: switch::test_args(),
            keep_line: None,
            keep_min_depth: None,
            bridge_replies: false,
            opp_bench: false,
            with_bench: false,
            draw_value_black: -70,
            draw_value_white: 0,
            auto_skip_flip: None,
            auto_skip_flip_jobs: 4,
            auto_skip_flip_rounds: 10,
            trees: vec![tree],
        })
        .unwrap();
        let rows = parse_master(&std::fs::read_to_string(&master_path).unwrap()).unwrap();
        validate(&rows).unwrap();
        assert_eq!(find(&rows, W, "2b7g").unwrap().get("role"), "record");
        assert!(find(&rows, W, "2b8h").is_none());
        let main: Vec<_> =
            rows.iter().filter(|r| r.get("role") == "main").map(|r| r.get("move")).collect();
        assert_eq!(main, ["2b6f"]);
    }

    #[test]
    fn main_backed_by_a_deeper_reply_is_kept_when_the_tree_best_is_worse() {
        const R: &str = "4k4/9/9/9/9/9/9/9/4K4 b -";
        let a = child(R, "5i4i").unwrap();
        let before = master(&[
            row(R, "5i4i", "main", "read", "wide", "10"),
            row(&a, "5a4a", "main", "read", "wide", "-50"),
        ]);
        let tree = |moves: &[(&str, i32)]| BTreeMap::from([(R.to_owned(), node(moves, 1, 0))]);
        let rule = |line, min_depth| keep::KeepRule {
            rule: SwitchRule::Line,
            line,
            min_depth,
            draws: DrawValues::both(0),
            fill: Fill::Off,
            opp_bench: false,
            with_bench: false,
        };
        let judge = |nodes: &BTreeMap<String, Node>, rule| {
            let (after, _, _) = register(before.clone(), nodes, &options()).unwrap();
            keep::kept_mains(&before, &after, nodes, rule).unwrap().0
        };
        // 木は 5i4i を 直接の読みで 5 としたが、元データでは応手 5a4a の先から 50 が伝わる。
        let nodes = tree(&[("5i6i", 30), ("5i4i", 5)]);
        let kept = judge(&nodes, rule(20, 1));
        let expected = Kept {
            old_value: 50,
            old_depth: 1,
            new_value: 30,
            new_depth: 0,
        };
        assert_eq!(kept, BTreeMap::from([(R.to_owned(), expected.clone())]));
        assert!(judge(&nodes, rule(21, 1)).is_empty());
        assert!(judge(&nodes, rule(20, 2)).is_empty());
        assert!(judge(&nodes, rule(0, 0)).is_empty());

        let keeping = Options {
            kept: Some(&kept),
            ..options()
        };
        let (rows, conflicts, summary) = register(before.clone(), &nodes, &keeping).unwrap();
        assert_eq!(find(&rows, R, "5i4i").unwrap().get("role"), "main");
        assert_eq!(find(&rows, R, "5i6i").unwrap().get("role"), "alt");
        assert_eq!((summary.replaced_main, summary.conflicts), (0, 1));
        assert_eq!(conflicts[0].kept, Some(expected));

        // 木の読みに無い元の main の値が 1 段だけなら、--keep-min-depth 1 では残さない。
        let single = master(&[row(R, "5i4i", "main", "read", "wide", "60")]);
        let nodes = tree(&[("5i6i", 30)]);
        let (after, _, _) = register(single.clone(), &nodes, &options()).unwrap();
        assert!(keep::kept_mains(&single, &after, &nodes, rule(20, 1)).unwrap().0.is_empty());
        let kept = keep::kept_mains(&single, &after, &nodes, rule(20, 0)).unwrap().0;
        assert_eq!((kept[R].gap(), kept[R].old_depth), (30, 0));
    }

    #[test]
    fn expanded_moves_beyond_the_alt_gap_are_kept_as_bench() {
        let mut position = node(&[("a", 50), ("b", 10), ("c", 9), ("d", 8), ("e", 7)], 2, 0);
        position.moves[2].value_kind = "single".into();
        position.moves[3].value_kind = "unknown".into();
        let nodes = BTreeMap::from([(W.to_owned(), position)]);
        let original = master(&[
            row(W, "a", "alt", "read", "wide", "0"),
            row(W, "e", "record", "read", "wide", "0"),
            row(W, "m", "main", "book", "wide", "0"),
        ]);
        let (rows, _, summary) = register(original.clone(), &nodes, &options()).unwrap();
        assert!(rows.iter().all(|r| r.get("role") != "bench"));
        assert!(summary.added_bench.is_empty());

        let options = Options {
            bench_expanded: true,
            ..options()
        };
        let (rows, _, summary) = register(original, &nodes, &options).unwrap();
        let b = find(&rows, W, "b").unwrap();
        assert_eq!(
            (
                b.get("role"),
                b.get("evals"),
                b.get("value_kind"),
                b.get("source"),
                b.get("tier")
            ),
            ("bench", "10", "tree:2", "read", "wide")
        );
        assert_eq!(b.get("note"), "木で先を読んだ手。伝播後で 1 位との差 40。plan");
        assert!(find(&rows, W, "c").is_none());
        assert!(find(&rows, W, "d").is_none());
        assert_eq!(find(&rows, W, "e").unwrap().get("role"), "record");
        assert_eq!(find(&rows, W, "m").unwrap().get("role"), "main");
        assert_eq!(summary.added_bench, BTreeMap::from([("w".into(), 1)]));

        // 足した控えは、次の登録で差が --alt-gap 未満になれば alt に戻り、開いたままなら値だけ替わる。
        for (value, role) in [(12, "alt"), (-5, "bench")] {
            let again = BTreeMap::from([(W.to_owned(), node(&[("a", 50), ("b", value)], 2, 0))]);
            let (rows, _, summary) = register(rows.clone(), &again, &options).unwrap();
            let b = find(&rows, W, "b").unwrap();
            assert_eq!((b.get("role"), b.get("evals")), (role, value.to_string().as_str()));
            assert!(summary.added_bench.is_empty());
        }
    }

    #[test]
    fn opponent_bench_lowers_the_kept_main_in_the_compared_propagation() {
        // 先手番の局面と、同じ形の後手番の局面。応手の側の控え (応手の側から 20) を使うと、元の main は
        // 手番の側から 50 が -20 に下がり、木の 1 位 30 に替わる。
        for (root, main, best, reply, bench) in [
            ("4k4/9/9/9/9/9/9/9/4K4 b -", "5i4i", "5i6i", "5a4a", "5a6a"),
            ("4k4/9/9/9/9/9/9/9/4K4 w -", "5a4a", "5a6a", "5i4i", "5i6i"),
        ] {
            let a = child(root, main).unwrap();
            let before = master(&[
                row(root, main, "main", "read", "wide", "10"),
                row(&a, reply, "main", "read", "wide", "-50"),
                row(&a, bench, "bench", "read", "wide", "20"),
            ]);
            let nodes = BTreeMap::from([(root.to_owned(), node(&[(best, 30), (main, 5)], 1, 0))]);
            let (after, _, _) = register(before.clone(), &nodes, &options()).unwrap();
            let kept = |opp_bench| {
                let rule = keep::KeepRule {
                    rule: SwitchRule::Line,
                    line: 20,
                    min_depth: 1,
                    draws: DrawValues::both(0),
                    fill: Fill::Off,
                    opp_bench,
                    with_bench: false,
                };
                keep::kept_mains(&before, &after, &nodes, rule).unwrap().0
            };
            assert_eq!(kept(false)[root].old_value, 50);
            assert!(kept(true).is_empty());
        }
    }

    #[test]
    fn main_backed_by_a_bench_only_reply_counts_the_reply_position() {
        const R: &str = "4k4/9/9/9/9/9/9/9/4K4 b -";
        let a = child(R, "5i4i").unwrap();
        // 元の main の読みは 100、行き先は控えだけの局面で、控えの読みは先手から 50。
        let before = master(&[
            row(R, "5i4i", "main", "read", "wide", "100"),
            row(&a, "5a4a", "bench", "read", "wide", "-50"),
        ]);
        let nodes = BTreeMap::from([(R.to_owned(), node(&[("5i6i", 30)], 1, 0))]);
        let (after, _, _) = register(before.clone(), &nodes, &options()).unwrap();
        let rule = keep::KeepRule {
            rule: SwitchRule::Line,
            line: 20,
            min_depth: 1,
            draws: DrawValues::both(0),
            fill: Fill::Off,
            opp_bench: true,
            with_bench: false,
        };
        let kept = keep::kept_mains(&before, &after, &nodes, rule).unwrap().0;
        assert_eq!((kept[R].old_value, kept[R].old_depth), (50, 1));
    }

    #[test]
    fn unexpanded_moves_beyond_the_alt_gap_are_kept_as_bench_with_their_kind() {
        let mut position = node(&[("a", 50), ("b", 10), ("c", 9), ("d", 8), ("e", 7)], 2, 0);
        position.moves[2].value_kind = "single".into();
        position.moves[3].value_kind = "unknown".into();
        position.moves[4].value_kind = "single".into();
        let nodes = BTreeMap::from([(B.to_owned(), position)]);
        let original = master(&[row(B, "e", "record", "read", "wide", "0")]);
        let roles = |expanded, single| {
            let options = Options {
                bench_expanded: expanded,
                bench_single: single,
                ..options()
            };
            let (rows, _, summary) = register(original.clone(), &nodes, &options).unwrap();
            let roles: Vec<String> = ["b", "c", "d", "e"]
                .iter()
                .map(|mv| find(&rows, B, mv).map_or("-", |r| r.get("role")).to_owned())
                .collect();
            (rows, summary, roles.join(" "))
        };
        let (rows, summary, single) = roles(false, true);
        assert_eq!(single, "- bench bench record");
        let c = find(&rows, B, "c").unwrap();
        assert_eq!((c.get("evals"), c.get("value_kind")), ("9", "single"));
        assert_eq!(c.get("note"), "木の 直接の読みの手。伝播後で 1 位との差 41。plan");
        let d = find(&rows, B, "d").unwrap();
        assert_eq!(d.get("value_kind"), "unknown");
        assert_eq!(d.get("note"), "木の中で先を確かめられない手。伝播後で 1 位との差 42。plan");
        assert!(summary.added_bench.is_empty());
        assert_eq!(summary.added_bench_single, BTreeMap::from([("b".into(), 2)]));

        let (_, summary, both) = roles(true, true);
        assert_eq!(both, "bench bench bench record");
        assert_eq!((summary.added_bench["b"], summary.added_bench_single["b"]), (1, 2));
        assert_eq!(roles(false, false).2, "- - - record");
    }

    #[test]
    fn single_read_at_the_alt_gap_is_bench_and_one_below_is_alt() {
        let mut position = node(&[("a", 50), ("b", 11), ("c", 10)], 2, 0);
        position.moves[1].value_kind = "single".into();
        position.moves[2].value_kind = "single".into();
        let options = Options {
            bench_single: true,
            ..options()
        };
        let nodes = BTreeMap::from([(B.to_owned(), position)]);
        let (rows, _, summary) = register(master(&[]), &nodes, &options).unwrap();
        assert_eq!(find(&rows, B, "b").unwrap().get("role"), "alt");
        assert_eq!(find(&rows, B, "c").unwrap().get("role"), "bench");
        assert_eq!(summary.added_bench_single, BTreeMap::from([("b".into(), 1)]));
    }

    #[test]
    fn expanded_bench_respects_curated_protected_and_skipped_positions() {
        const SKIP: &str = "4k4/9/9/9/9/9/9/9/4K4 b -";
        let original = master(&[
            row(B, "a", "main", "read", "curated", "50"),
            row(W, "x", "main", "read", "wide", "50"),
            row(W, "y", "bench", "book", "wide", "0"),
            row(SKIP, "5i4i", "main", "read", "wide", "50"),
        ]);
        let mut nodes = BTreeMap::from([
            (B.to_owned(), node(&[("a", 50), ("b", 0)], 2, 0)),
            (W.to_owned(), node(&[("x", 50), ("y", 5), ("z", 0)], 2, 0)),
            (SKIP.to_owned(), node(&[("5i4i", 50), ("5i6i", 0)], 2, 0)),
        ]);
        let skipped = skip_nodes(&mut nodes, &BTreeSet::from([SKIP.to_owned()]));
        assert_eq!(skipped.len(), 1);
        let options = Options {
            bench_expanded: true,
            ..options()
        };
        let (rows, _, summary) = register(original.clone(), &nodes, &options).unwrap();
        let b = find(&rows, B, "b").unwrap();
        assert_eq!((b.get("role"), b.get("tier")), ("bench", "wide"));
        assert_eq!(find(&rows, B, "a").unwrap().get("tier"), "curated");
        // 置き換えない source の控えは値も役割もそのまま。
        assert_eq!(find(&rows, W, "y"), find(&original, W, "y"));
        assert_eq!(find(&rows, W, "z").unwrap().get("role"), "bench");
        assert!(find(&rows, SKIP, "5i6i").is_none());
        assert_eq!(summary.added_bench, BTreeMap::from([("b".into(), 1), ("w".into(), 1)]));
        assert_eq!(summary.bench_protected, 1);
    }

    #[test]
    fn propagated_rule_switches_when_the_best_comes_from_children() {
        const R: &str = "4k4/9/9/9/9/9/9/9/4K4 b -";
        let a = child(R, "5i4i").unwrap();
        let b = child(R, "5i6i").unwrap();
        let rule = keep::KeepRule {
            rule: SwitchRule::Propagated,
            line: 20,
            min_depth: 1,
            draws: DrawValues::both(0),
            fill: Fill::Off,
            opp_bench: false,
            with_bench: false,
        };
        let nodes = BTreeMap::from([(R.to_owned(), node(&[("5i6i", 30), ("5i4i", 5)], 1, 0))]);
        let judge_with = |rows: &[String], with_bench: bool| {
            let before = master(rows);
            let (after, _, _) = register(before.clone(), &nodes, &options()).unwrap();
            let rule = keep::KeepRule { with_bench, ..rule };
            keep::kept_mains(&before, &after, &nodes, rule).unwrap()
        };
        let judge = |rows: &[String]| judge_with(rows, false);
        let main = row(R, "5i4i", "main", "read", "wide", "10");
        let old = row(&a, "5a4a", "main", "read", "wide", "-50");
        // 木の 1 位 5i6i の先が元データにあり 51 なら替え、同点なら残す。
        for (value, switched) in [("-51", true), ("-50", false)] {
            let (kept, singles) = judge(&[
                main.clone(),
                old.clone(),
                row(&b, "5a4a", "main", "read", "wide", value),
            ]);
            assert_eq!(kept.is_empty(), switched, "{value}");
            assert!(singles.is_empty());
            let rows = [
                main.clone(),
                old.clone(),
                row(&b, "5a4a", "main", "read", "wide", value),
            ];
            assert_eq!(judge_with(&rows, true).0.is_empty(), switched, "{value} 1 つのグラフ");
        }
        // 5i6i の値が木の 直接の読みだけなら、替えずに 5i6i を伸ばす行を出す。
        let (kept, singles) = judge(&[main.clone(), old.clone()]);
        assert_eq!((kept[R].old_depth, kept[R].new_depth), (1, 0));
        assert_eq!(singles.len(), 1);
        assert_eq!(
            (singles[0].moves.clone(), singles[0].ply.as_str()),
            (vec!["5i6i".to_owned()], "12")
        );
        // 元の main の値が 1 段でも、伝播した 1 位の方が良ければ替える。
        let (kept, singles) =
            judge(&[main.clone(), row(&b, "5a4a", "main", "read", "wide", "-60")]);
        assert!(kept.is_empty());
        assert!(singles.is_empty());
        // 元の main 5i4i の先は 2 段、木の 1 位 5i6i の先は 1 段で同値 (+50)。伝播は出口の短い 5i6i を残して 5i4i を
        // -1 するので、1 つのグラフでは同値でも替え、2 つのグラフのモードでは残す。
        let c = child(&a, "5a4a").unwrap();
        let rows = [
            main.clone(),
            row(&a, "5a4a", "main", "read", "wide", ""),
            row(&c, "4i4h", "main", "read", "wide", "50"),
            row(&b, "5a4a", "main", "read", "wide", "-50"),
        ];
        assert!(judge_with(&rows, true).0.is_empty());
        assert!(judge_with(&rows, false).0.contains_key(R));
    }

    #[test]
    fn run_lists_kept_mains_with_values_from_both_sides() {
        const W: &str = "4k4/9/9/9/9/9/9/9/4K4 w -";
        let a = child(W, "5a4a").unwrap();
        let dir = tempfile::tempdir().unwrap();
        let master_path = dir.path().join("moves.tsv");
        let original = format_master(&master(&[
            row(W, "5a4a", "main", "read", "wide", "10"),
            row(&a, "5i4i", "main", "read", "wide", "-50"),
        ]));
        std::fs::write(&master_path, &original).unwrap();
        let tree = dir.path().join("tree");
        std::fs::create_dir(&tree).unwrap();
        std::fs::write(tree.join("STATUS"), "DONE\n").unwrap();
        std::fs::write(
            tree.join(NODE_MOVES),
            format!("key\tply\tlevel\tremaining\tnodes\tmove\tvalue\texpanded\trank\n{W}\t4\t0\t0\t1000000000\t5a6a\t30\t0\t1\n{W}\t4\t0\t0\t1000000000\t5a4a\t5\t0\t2\n"),
        )
        .unwrap();
        run(RegisterArgs {
            master: master_path.clone(),
            schema: None,
            journal: Vec::new(),
            since: "tag".into(),
            note: String::new(),
            alt_gap: 40,
            bench_expanded: false,
            bench_single: false,
            replace_curated: false,
            skip_keys: None,
            node_sources: None,
            conflicts: dir.path().join("conflicts.tsv"),
            apply: true,
            switch_rule: SwitchRule::Line,
            single: switch::test_args(),
            keep_line: None,
            keep_min_depth: None,
            bridge_replies: false,
            opp_bench: false,
            with_bench: false,
            draw_value_black: -70,
            draw_value_white: 0,
            auto_skip_flip: None,
            auto_skip_flip_jobs: 4,
            auto_skip_flip_rounds: 10,
            trees: vec![tree],
        })
        .unwrap();
        let rows = parse_master(&std::fs::read_to_string(&master_path).unwrap()).unwrap();
        assert_eq!(find(&rows, W, "5a4a").unwrap().get("role"), "main");
        assert_eq!(find(&rows, W, "5a6a").unwrap().get("role"), "alt");
        let conflicts = std::fs::read_to_string(dir.path().join("conflicts.tsv")).unwrap();
        let line = conflicts.lines().nth(1).unwrap();
        assert!(line.starts_with(&format!("{W}\t4\tw\t5a4a\tread\twide\t5\t5a6a\t30\t")));
        assert!(line.ends_with("\tkeep\t50\t1\t30\t0\t20\t-50\t-30"), "{line}");
    }

    #[test]
    fn run_with_propagated_rule_writes_single_read_queue() {
        const W: &str = "4k4/9/9/9/9/9/9/9/4K4 w -";
        let a = child(W, "5a4a").unwrap();
        let dir = tempfile::tempdir().unwrap();
        let master_path = dir.path().join("moves.tsv");
        std::fs::write(
            &master_path,
            format_master(&master(&[
                row(W, "5a4a", "main", "read", "wide", "10"),
                row(&a, "5i4i", "main", "read", "wide", "-50"),
            ])),
        )
        .unwrap();
        let tree = dir.path().join("tree");
        std::fs::create_dir(&tree).unwrap();
        std::fs::write(tree.join("STATUS"), "DONE\n").unwrap();
        std::fs::write(
            tree.join(NODE_MOVES),
            format!("key\tply\tlevel\tremaining\tnodes\tmove\tvalue\texpanded\trank\n{W}\t4\t0\t0\t1000000000\t5a6a\t60\t0\t1\n{W}\t4\t0\t0\t1000000000\t5a4a\t5\t0\t2\n"),
        )
        .unwrap();
        let queue = dir.path().join("single.jsonl");
        let args = |keep_line| RegisterArgs {
            master: master_path.clone(),
            schema: None,
            journal: Vec::new(),
            since: "tag".into(),
            note: String::new(),
            alt_gap: 40,
            bench_expanded: false,
            bench_single: false,
            replace_curated: false,
            skip_keys: None,
            node_sources: None,
            conflicts: dir.path().join("conflicts.tsv"),
            apply: true,
            switch_rule: SwitchRule::Propagated,
            single: SingleQueueArgs {
                single_enqueue_out: Some(queue.clone()),
                ..switch::test_args()
            },
            keep_line,
            keep_min_depth: None,
            bridge_replies: false,
            opp_bench: false,
            with_bench: false,
            draw_value_black: -70,
            draw_value_white: 0,
            auto_skip_flip: None,
            auto_skip_flip_jobs: 4,
            auto_skip_flip_rounds: 10,
            trees: vec![tree.clone()],
        };
        assert!(run(args(Some(20))).is_err());
        let node_moves = std::fs::read(tree.join(NODE_MOVES)).unwrap();
        let mut inside = args(None);
        inside.single.single_enqueue_out = Some(tree.join(NODE_MOVES));
        assert!(run(inside).is_err());
        assert_eq!(std::fs::read(tree.join(NODE_MOVES)).unwrap(), node_moves);
        run(args(None)).unwrap();
        let rows = parse_master(&std::fs::read_to_string(&master_path).unwrap()).unwrap();
        assert_eq!(find(&rows, W, "5a4a").unwrap().get("role"), "main");
        assert_eq!(find(&rows, W, "5a6a").unwrap().get("role"), "alt");
        let conflicts = std::fs::read_to_string(dir.path().join("conflicts.tsv")).unwrap();
        assert!(conflicts.lines().nth(1).unwrap().contains("\tkeep\t50\t1\t60\t0\t"));
        let lines: Vec<crate::book_tree::targets::Line> = std::fs::read_to_string(&queue)
            .unwrap()
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect();
        assert_eq!(lines.len(), 1);
        assert_eq!(lines[0].root, format!("sfen {W} 4"));
        assert_eq!(lines[0].own, "w");
        assert_eq!(lines[0].game, vec![vec!["5a6a".to_owned()]]);
    }

    #[test]
    fn bench_source_and_caller_control_revival_without_main() {
        for has_main in [false, true] {
            for enabled in [false, true] {
                for protected in [false, true] {
                    let dir = tempfile::tempdir().unwrap();
                    crate::book_tree::schema::test_schema(dir.path());
                    std::fs::write(
                        dir.path().join("sources.tsv"),
                        format!(
                            "source\tdescription\treplaceable\nread\t読み\t1\ncustom\t控え\t{}\n",
                            usize::from(!protected)
                        ),
                    )
                    .unwrap();
                    let schema = Schema::load(Some(dir.path())).unwrap();
                    let mut input = vec![row(B, "best", "bench", "custom", "wide", "-999")];
                    if has_main {
                        input.push(row(B, "old", "main", "read", "wide", "0"));
                    }
                    let rows = master(&input);
                    let original = find(&rows, B, "best").unwrap().clone();
                    let nodes =
                        BTreeMap::from([(B.into(), node(&[("best", 100), ("old", 0)], 1, 0))]);
                    let (rows, _, summary) = register(
                        rows,
                        &nodes,
                        &Options {
                            schema: &schema,
                            revive_bench: enabled,
                            ..options()
                        },
                    )
                    .unwrap();
                    let best = find(&rows, B, "best").unwrap();
                    assert_eq!(
                        best.get("role"),
                        if enabled && !protected {
                            "main"
                        } else {
                            "bench"
                        }
                    );
                    if !has_main && enabled && !protected {
                        assert!(best.get("note").ends_with("bench から main"));
                        assert!(summary.added_main.is_empty());
                    }
                    if protected {
                        assert_eq!(best, &original);
                    }
                    assert_eq!(summary.bench_protected, usize::from(protected));
                    assert_eq!(summary.bench_revived, usize::from(enabled && !protected));
                    validate(&rows).unwrap();
                }
            }
        }
    }

    #[test]
    fn curated_bench_without_curated_main_is_excluded_from_candidates() {
        for has_main in [false, true] {
            for replace_curated in [false, true] {
                let mut input = vec![row(B, "bench", "bench", "read", "curated", "-999")];
                if has_main {
                    input.push(row(B, "old", "main", "read", "wide", "0"));
                }
                let moves = if has_main {
                    vec![("bench", 100), ("old", 0)]
                } else {
                    vec![("new", 100), ("bench", 99)]
                };
                let nodes = BTreeMap::from([(B.into(), node(&moves, 1, 0))]);
                let (rows, _, summary) = register(
                    master(&input),
                    &nodes,
                    &Options {
                        replace_curated,
                        ..options()
                    },
                )
                .unwrap();
                assert_eq!(find(&rows, B, "bench").unwrap().get("role"), "bench");
                assert_eq!(summary.bench_curated_without_main, 1);
                assert_eq!(summary.bench_revived, 0);
                assert_eq!(
                    find(&rows, B, if has_main { "old" } else { "new" }).unwrap().get("role"),
                    "main"
                );
                validate(&rows).unwrap();
            }
        }
    }

    #[test]
    fn bench_best_and_close_alts_return() {
        for source in ["read", "protected"] {
            let rows = master(&[
                row(B, "old", "main", source, "wide", "0"),
                row(B, "best", "bench", "read", "wide", "-999"),
                row(B, "close", "bench", "read", "wide", "-999"),
                row(B, "bad", "bench", "read", "wide", "-999"),
            ]);
            let nodes = BTreeMap::from([(
                B.into(),
                node(&[("best", 100), ("close", 99), ("old", 0), ("bad", -999)], 1, 0),
            )]);
            let (rows, _, summary) = register(rows, &nodes, &options()).unwrap();
            assert_eq!(
                find(&rows, B, "best").unwrap().get("role"),
                if source == "read" { "main" } else { "alt" }
            );
            assert_eq!(find(&rows, B, "best").unwrap().get("evals"), "100");
            assert_eq!(find(&rows, B, "close").unwrap().get("role"), "alt");
            assert_eq!(find(&rows, B, "bad").unwrap().get("role"), "bench");
            assert_eq!(summary.bench_revived, 2);
        }
    }

    #[test]
    fn record_moves_are_never_added_and_the_next_move_becomes_main() {
        let rows = master(&[row(B, "bad", "record", "read", "wide", "-30000")]);
        let nodes = BTreeMap::from([(B.into(), node(&[("bad", 90), ("ok", 80)], 1, 0))]);
        let (rows, _, summary) = register(rows, &nodes, &options()).unwrap();
        assert_eq!(find(&rows, B, "bad").unwrap().get("role"), "record");
        assert_eq!(find(&rows, B, "bad").unwrap().get("evals"), "-30000");
        assert_eq!(find(&rows, B, "ok").unwrap().get("role"), "main");
        assert_eq!(summary.record_skipped, 1);
    }

    #[test]
    fn deeper_tree_wins_and_rows_are_sorted_by_key_role_and_move() {
        let mut nodes = BTreeMap::from([(B.into(), node(&[("a", 10)], 1, 0))]);
        let deeper = BTreeMap::from([(B.into(), node(&[("b", 20), ("a", 0)], 3, 1))]);
        assert_eq!(merge(&mut nodes, deeper), 1);
        assert_eq!(nodes[B].moves[0].mv, "b");
        let shallower = BTreeMap::from([(B.into(), node(&[("c", 99)], 0, 2))]);
        merge(&mut nodes, shallower);
        assert_eq!(nodes[B].tree, 1);
        let (rows, _, _) = register(
            master(&[]),
            &nodes,
            &Options {
                alt_gap: 0,
                ..options()
            },
        )
        .unwrap();
        let order: Vec<_> =
            rows.iter().map(|r| (r.get("key"), r.get("role"), r.get("move"))).collect();
        assert_eq!(order, [(B, "main", "b")]);
        let text = format_master(&rows);
        assert_eq!(format_master(&parse_master(&text).unwrap()), text);
    }

    #[test]
    fn invalid_master_is_rejected() {
        let rows = master(&[row(B, "a", "alt", "read", "wide", "1")]);
        let nodes = BTreeMap::from([(B.into(), node(&[("a", 1)], 1, 0))]);
        assert!(register(rows, &nodes, &options()).is_err());
        assert_eq!(format_nodes(1_000_000_000), "1e9");
        assert_eq!(format_nodes(230_000_000), "2.3e8");
    }
    #[test]
    fn single_legal_registration_uses_propagated_value_and_child_condition() {
        use crate::book_tree::tests::{SINGLE_LEGAL, reading, settings, single_legal_tree};
        let dir = tempfile::tempdir().unwrap();
        let s = settings();
        let mut tree = single_legal_tree(dir.path(), 0, 0);
        let next = child(SINGLE_LEGAL, "1a1b").unwrap();
        let cache = BTreeMap::from([(next.clone(), reading(&next, &[("3c3b", 456)], &s))]);
        tree.advance(&cache).unwrap();
        assert!(tree.write_outputs().unwrap());
        let text = std::fs::read_to_string(tree.def.out.join(NODE_MOVES)).unwrap();
        let known = tree.nodes.keys().cloned().collect();
        let mut nodes = parse_node_moves(&text, 0, Some(&known)).unwrap();
        move_cond::assign(&mut nodes, &BTreeMap::from([(next, "child".into())])).unwrap();
        let (rows, _, _) = register(vec![], &nodes, &options()).unwrap();
        let row = find(&rows, SINGLE_LEGAL, "1a1b").unwrap();
        assert_eq!(
            (row.get("evals"), row.get("value_kind"), row.get("nodes"), row.get("cond")),
            ("-456", "tree:1", "0", "child")
        );
    }

    #[test]
    fn shallow_skip_registration_uses_propagated_value() {
        use crate::book_tree::tests::{reading, skip_fixture};
        let dir = tempfile::tempdir().unwrap();
        let (mut tree, mut journal, settings, key) = skip_fixture(dir.path(), 0, -500);
        let next = child(&key, "5a4a").unwrap();
        journal
            .append(reading(&next, &[("4i4h", 456)], &settings), &settings, "engine".into())
            .unwrap();
        tree.advance(&journal).unwrap();
        assert!(tree.write_outputs().unwrap());
        let text = std::fs::read_to_string(tree.def.out.join(NODE_MOVES)).unwrap();
        let known = tree.nodes.keys().cloned().collect();
        let mut nodes = parse_node_moves(&text, 0, Some(&known)).unwrap();
        move_cond::assign(&mut nodes, &BTreeMap::from([(next, "child".into())])).unwrap();
        let (rows, _, _) = register(vec![], &nodes, &options()).unwrap();
        let row = find(&rows, &key, "5a4a").unwrap();
        assert_eq!(
            (row.get("evals"), row.get("value_kind"), row.get("nodes"), row.get("cond")),
            ("-456", "tree:1", "0", "child")
        );
    }

    #[test]
    fn expanded_and_metadata_changes_are_registered_without_value_changes() {
        const B: &str = "4k4/9/9/9/9/9/9/9/4K4 b -";
        let white = child(B, "5i4i").unwrap();
        let w = white.as_str();
        let table = format!(
            "key\tply\tlevel\tremaining\tnodes\tmove\tvalue\texpanded\trank\n{B}\t1\t0\t2\t100\t5i4i\t10\t1\t1\n{B}\t1\t0\t2\t100\t5i6i\t9\t0\t2\n{w}\t2\t1\t1\t100\t5a4a\t8\t1\t1\n"
        );
        let mut nodes = parse_node_moves(&table, 0, Some(&BTreeSet::new())).unwrap();
        assert_eq!(nodes[B].moves[0].value_kind, "tree:2");
        assert_eq!(nodes[B].moves[1].value_kind, "single");
        assert_eq!(nodes[w].moves[0].value_kind, "unknown");
        assert!(
            parse_node_moves(&table.replace("\t1\t1\n", "\t2\t1\n"), 0, Some(&BTreeSet::new()))
                .is_err()
        );
        let shifted = table.replace(&format!("{w}\t2\t"), &format!("{w}\t3\t"));
        let error = parse_node_moves(&shifted, 0, Some(&BTreeSet::new())).unwrap_err();
        assert!(error.to_string().contains("後手番の局面なのに 3 手目"), "{error}");
        let (rows, _, _) = register(vec![], &nodes, &options()).unwrap();
        assert!(rows.iter().all(|r| r.get("lineage").is_empty()));
        for node in nodes.values_mut() {
            for mv in &mut node.moves {
                mv.cond = "abcd1234".into();
            }
        }
        let (rows, _, summary) = register(rows, &nodes, &options()).unwrap();
        assert_eq!(summary.evals_updated, 3);
        nodes.get_mut(B).unwrap().moves[0].value_kind = "tree:3".into();
        let (rows, _, summary) = register(rows, &nodes, &options()).unwrap();
        assert_eq!(summary.evals_updated, 1);
        assert_eq!(find(&rows, B, "5i4i").unwrap().get("value_kind"), "tree:3");
        let (_, _, summary) = register(rows, &nodes, &options()).unwrap();
        assert_eq!(summary.evals_updated, 0);
    }

    #[test]
    fn propagation_uses_child_remaining_and_never_flips_keys() {
        const ROOT: &str = "4k4/9/9/9/9/9/9/9/4K4 b -";
        let destination = child(ROOT, "5i4i").unwrap();
        let flipped = rshogi_book::flipped_key(&format!("{destination} 1")).unwrap();
        let flipped = crate::book_db::strip_ply(&flipped);
        let header = "key\tply\tlevel\tremaining\tnodes\tmove\tvalue\texpanded\trank\n";
        for expanded in [0, 1] {
            let parent = format!("{ROOT}\t1\t4\t0\t100\t5i4i\t10\t{expanded}\t1\n");
            let text = format!("{header}{parent}{destination}\t2\t1\t3\t100\t5a4a\t-10\t0\t1\n");
            let nodes = parse_node_moves(&text, 0, Some(&BTreeSet::new())).unwrap();
            assert_eq!(nodes[ROOT].moves[0].value_kind, "tree:4");
            let (rows, _, _) = register(vec![], &nodes, &options()).unwrap();
            assert_eq!(find(&rows, ROOT, "5i4i").unwrap().get("value_kind"), "tree:4");

            let text = format!("{header}{parent}{flipped}\t3\t1\t3\t100\t5i4i\t-10\t0\t1\n");
            let nodes = parse_node_moves(&text, 0, Some(&BTreeSet::new())).unwrap();
            assert_eq!(
                nodes[ROOT].moves[0].value_kind,
                if expanded == 0 { "single" } else { "unknown" }
            );
        }
    }

    #[test]
    fn destinations_omitted_from_node_moves_have_unknown_depth() {
        const ROOT: &str = "4k4/9/9/9/9/9/9/9/4K4 b -";
        let destination = child(ROOT, "5i4i").unwrap();
        for expanded in [0, 1] {
            let text = format!(
                "key\tply\tlevel\tremaining\tnodes\tmove\tvalue\texpanded\trank\n{ROOT}\t1\t0\t2\t100\t5i4i\t-30000\t{expanded}\t1\n"
            );
            let nodes =
                parse_node_moves(&text, 0, Some(&BTreeSet::from([destination.clone()]))).unwrap();
            assert_eq!(nodes[ROOT].moves[0].value_kind, "unknown");
            let nodes = parse_node_moves(&text, 0, None).unwrap();
            assert_eq!(nodes[ROOT].moves[0].value_kind, "unknown");
        }
    }

    #[test]
    fn unchanged_values_preserve_known_metadata_but_changed_values_replace_it() {
        let mut nodes = BTreeMap::from([(B.into(), node(&[("a", 10)], 2, 0))]);
        nodes.get_mut(B).unwrap().moves[0].cond = "known".into();
        let (original, _, _) = register(vec![], &nodes, &options()).unwrap();
        for (cond, kind, expected_cond, expected_kind, updates) in [
            ("unknown", "tree:2", "known", "tree:2", 0),
            ("known", "unknown", "known", "tree:2", 0),
            ("unknown", "unknown", "known", "tree:2", 0),
            ("other", "unknown", "other", "tree:2", 1),
            ("mixed", "unknown", "mixed", "tree:2", 1),
            ("unknown", "single", "known", "single", 1),
        ] {
            let mv = &mut nodes.get_mut(B).unwrap().moves[0];
            mv.cond = cond.into();
            mv.value_kind = kind.into();
            let (rows, _, summary) = register(original.clone(), &nodes, &options()).unwrap();
            assert_eq!(rows[0].get("cond"), expected_cond);
            assert_eq!(rows[0].get("value_kind"), expected_kind);
            assert_eq!(summary.evals_updated, updates);
        }
        for change_nodes in [false, true] {
            let n = nodes.get_mut(B).unwrap();
            n.moves[0].cond = "unknown".into();
            n.moves[0].value_kind = "unknown".into();
            n.moves[0].value = if change_nodes { 10 } else { 11 };
            n.nodes = if change_nodes {
                2_000_000_000
            } else {
                1_000_000_000
            };
            let (rows, _, summary) = register(original.clone(), &nodes, &options()).unwrap();
            assert_eq!(rows[0].get("cond"), "unknown");
            assert_eq!(rows[0].get("value_kind"), "unknown");
            assert_eq!(summary.evals_updated, 1);
        }
        let n = nodes.get_mut(B).unwrap();
        n.moves[0].value = 10;
        n.nodes = 1_000_000_000;
        let mut plus = original.clone();
        plus[0].set("evals", "+10".into());
        let (rows, _, _) = register(plus, &nodes, &options()).unwrap();
        assert_eq!(rows[0].get("evals"), "10");
        assert_eq!(rows[0].get("cond"), "known");
        assert_eq!(rows[0].get("value_kind"), "tree:2");
    }

    #[test]
    fn tree_status_resolves_names_and_requires_registered_fingerprints() {
        let dir = tempfile::tempdir().unwrap();
        let schema = Schema::default();
        assert_eq!(tree_condition(dir.path(), None, &schema).unwrap(), "unknown");
        let fp = "a".repeat(64);
        std::fs::write(
            dir.path().join("registration_status.json"),
            serde_json::json!({"ready":true,"unresolved":{},"fingerprint":fp}).to_string(),
        )
        .unwrap();
        assert_eq!(tree_condition(dir.path(), None, &schema).unwrap(), "aaaaaaaa");
        crate::book_tree::schema::test_schema(dir.path());
        std::fs::write(
            dir.path().join("sources.tsv"),
            "source\tdescription\treplaceable\nread\t読み\t1\n",
        )
        .unwrap();
        let schema = Schema::load(Some(dir.path())).unwrap();
        assert!(
            tree_condition(dir.path(), None, &schema)
                .unwrap_err()
                .to_string()
                .contains("追加")
        );
        let path = dir.path().join("conditions.tsv");
        let mut text = std::fs::read_to_string(&path).unwrap();
        text.push_str(&format!(
            "{}\n",
            ["named".into(), fp]
                .into_iter()
                .chain(std::iter::repeat_n(String::new(), 11))
                .collect::<Vec<_>>()
                .join("\t")
        ));
        std::fs::write(path, text).unwrap();
        let schema = Schema::load(Some(dir.path())).unwrap();
        assert_eq!(tree_condition(dir.path(), None, &schema).unwrap(), "named");
        std::fs::write(dir.path().join("registration_status.json"), r#"{"fingerprint":"bad"}"#)
            .unwrap();
        assert!(tree_condition(dir.path(), None, &schema).is_err());
    }

    #[test]
    fn run_writes_the_condition_of_each_move_from_the_journal() {
        use crate::book_tree::journal::{Journal, Pv, Reading, Settings};
        const B: &str = "4k4/9/9/9/9/9/9/9/4K4 b -";
        let white = child(B, "5i4i").unwrap();
        let w = white.as_str();
        let dir = tempfile::tempdir().unwrap();
        let engine = dir.path().join("engine");
        std::fs::write(&engine, "test engine").unwrap();
        let first = Settings::new(&crate::book_tree::ReadingArgs {
            engine_options: vec![format!("EvalFile={}", engine.display())],
            engine,
            nodes: 100,
            multipv: 2,
            hash: 16,
            threads: 1,
        })
        .unwrap();
        let mut second = first.clone();
        second.engine_sha256 = "another".into();
        second.fingerprint = second.computed_fingerprint().unwrap();
        let reading = |key: &str, ply, moves: &[(&str, i32)]| Reading {
            skipped: None,
            forced_move: None,
            tag: "test".into(),
            ply,
            key: key.into(),
            time_limit_ms: None,
            nodes_limit: Some(100),
            nodes: Some(100),
            sec: 0.1,
            threads: 1,
            hash: 16,
            draw: BTreeMap::new(),
            multipv: moves
                .iter()
                .map(|(mv, cp)| Pv {
                    mv: (*mv).into(),
                    cp: *cp,
                    depth: 1,
                })
                .collect(),
            bestmove: moves[0].0.into(),
        };
        let root = reading(B, 1, &[("5i4i", 30), ("5i6i", 9)]);
        let reply = reading(w, 2, &[("5a4a", -40)]);
        let tree = dir.path().join("tree");
        std::fs::create_dir(&tree).unwrap();
        std::fs::write(tree.join("STATUS"), "DONE\n").unwrap();
        std::fs::write(
            tree.join(NODE_MOVES),
            format!("key\tply\tlevel\tremaining\tnodes\tmove\tvalue\texpanded\trank\n{B}\t1\t0\t1\t100\t5i4i\t40\t1\t1\n{B}\t1\t0\t1\t100\t5i6i\t9\t0\t2\n{w}\t2\t1\t0\t100\t5a4a\t-40\t0\t1\n"),
        )
        .unwrap();
        for (name, reading) in [("d0.jsonl", &root), ("d1.jsonl", &reply)] {
            std::fs::write(
                tree.join(name),
                format!("{}\n", serde_json::to_string(reading).unwrap()),
            )
            .unwrap();
        }
        let run_with = |name: &str,
                        journal_rows: &[(&Reading, &Settings)],
                        schema: Option<PathBuf>| {
            let master_path = dir.path().join(format!("{name}.tsv"));
            std::fs::write(&master_path, format_master(&[])).unwrap();
            let journal = dir.path().join(format!("{name}.jsonl"));
            if !journal_rows.is_empty() {
                let mut file = Journal::open(&journal, &first.fingerprint).unwrap();
                for (reading, settings) in journal_rows {
                    file.append((*reading).clone(), settings, "test".into()).unwrap();
                }
            }
            run(RegisterArgs {
                master: master_path.clone(),
                schema,
                journal: (!journal_rows.is_empty()).then_some(journal).into_iter().collect(),
                since: "tag".into(),
                note: String::new(),
                alt_gap: 40,
                bench_expanded: false,
                bench_single: false,
                replace_curated: false,
                skip_keys: None,
                node_sources: None,
                conflicts: dir.path().join(format!("{name}.conflicts.tsv")),
                apply: true,
                switch_rule: SwitchRule::Line,
                single: switch::test_args(),
                keep_line: None,
                keep_min_depth: None,
                bridge_replies: false,
                opp_bench: false,
                with_bench: false,
                draw_value_black: -70,
                draw_value_white: 70,
                auto_skip_flip: None,
                auto_skip_flip_jobs: 4,
                auto_skip_flip_rounds: 10,
                trees: vec![tree.clone()],
            })
            .map(|()| {
                let rows = parse_master(&std::fs::read_to_string(&master_path).unwrap()).unwrap();
                [(B, "5i4i"), (B, "5i6i"), (w, "5a4a")]
                    .map(|(key, mv)| find(&rows, key, mv).unwrap().get("cond").to_owned())
            })
        };
        let conds = |name: &str, journal_rows: &[(&Reading, &Settings)]| {
            run_with(name, journal_rows, None).unwrap()
        };
        let (a, b) = (&first.fingerprint[..8], &second.fingerprint[..8]);
        assert_eq!(conds("none", &[]), ["unknown", "unknown", "unknown"]);
        assert_eq!(conds("same", &[(&root, &first), (&reply, &first)]), [a, a, a]);
        // 先を読んだ手の値は行き先の読みから来るので、行き先の読みの条件になる。
        assert_eq!(conds("mixed", &[(&root, &first), (&reply, &second)]), [b, a, b]);
        // 同じ値の読みが 2 つの指紋で台帳にある局面は、どちらの条件か決まらない。
        assert_eq!(
            conds("twice", &[(&root, &first), (&reply, &first), (&reply, &second)]),
            ["unknown", a, "unknown"]
        );

        let schema_dir = dir.path().join("schema");
        std::fs::create_dir(&schema_dir).unwrap();
        crate::book_tree::schema::test_schema(&schema_dir);
        std::fs::write(
            schema_dir.join("sources.tsv"),
            "source\tdescription\treplaceable\nread\t読み\t1\n",
        )
        .unwrap();
        let conditions = schema_dir.join("conditions.tsv");
        let mut text = std::fs::read_to_string(&conditions).unwrap();
        text.push_str(&format!("first\t{}{}\n", first.fingerprint, "\t".repeat(11)));
        std::fs::write(&conditions, &text).unwrap();
        let rows = [(&root, &first), (&reply, &second)];
        let error = run_with("unnamed", &rows, Some(schema_dir.clone())).unwrap_err();
        let message = format!("{error:#}");
        assert!(message.contains(&tree.display().to_string()), "{message}");
        assert!(message.contains(&second.fingerprint), "{message}");
        text.push_str(&format!("second\t{}{}\n", second.fingerprint, "\t".repeat(11)));
        std::fs::write(&conditions, text).unwrap();
        assert_eq!(
            run_with("named", &rows, Some(schema_dir)).unwrap(),
            ["second", "first", "second"]
        );
    }

    #[test]
    fn schema_replaceable_controls_main_and_values() {
        let dir = tempfile::tempdir().unwrap();
        crate::book_tree::schema::test_schema(dir.path());
        std::fs::write(
            dir.path().join("sources.tsv"),
            "source\tdescription\treplaceable\ncustom\t読み\t1\nread\t保護\t0\n",
        )
        .unwrap();
        let schema = Schema::load(Some(dir.path())).unwrap();
        let options = Options {
            schema: &schema,
            ..options()
        };
        for (source, tier, replaced, updated) in [
            ("custom", "wide", 1, 1),
            ("custom", "curated", 0, 1),
            ("read", "wide", 0, 0),
        ] {
            let rows = master(&[row(B, "a", "main", source, tier, "10")]);
            let nodes = BTreeMap::from([(B.into(), node(&[("b", 30), ("a", 20)], 2, 0))]);
            let (_, _, summary) = register(rows, &nodes, &options).unwrap();
            assert_eq!(summary.replaced_main, replaced);
            assert_eq!(summary.evals_updated, updated);
        }
    }
    #[test]
    fn legacy_tree_journal_matching_is_read_only_and_conservative() {
        use crate::book_tree::journal::{Journal, Pv, Reading, Settings};
        let dir = tempfile::tempdir().unwrap();
        let engine = dir.path().join("engine");
        std::fs::write(&engine, "test engine").unwrap();
        let mut settings = Settings::new(&crate::book_tree::ReadingArgs {
            engine_options: vec![format!("EvalFile={}", engine.display())],
            engine,
            nodes: 100,
            multipv: 1,
            hash: 16,
            threads: 1,
        })
        .unwrap();
        let mut reading = Reading {
            skipped: None,
            forced_move: None,
            tag: "test".into(),
            ply: 1,
            key: "4k4/9/9/9/9/9/9/9/4K4 b -".into(),
            time_limit_ms: None,
            nodes_limit: Some(100),
            nodes: Some(100),
            sec: 0.1,
            threads: 1,
            hash: 16,
            draw: BTreeMap::new(),
            multipv: vec![Pv {
                mv: "5i4i".into(),
                cp: 10,
                depth: 1,
            }],
            bestmove: "5i4i".into(),
        };
        let journal = dir.path().join("journal.jsonl");
        Journal::open(&journal, &settings.fingerprint)
            .unwrap()
            .append(reading.clone(), &settings, "test".into())
            .unwrap();
        let first = serde_json::to_string(&reading).unwrap();
        std::fs::write(dir.path().join("d0.jsonl"), format!("{first}\n")).unwrap();
        let schema = Schema::default();
        assert_eq!(
            tree_condition(dir.path(), Some(&journal), &schema).unwrap(),
            settings.fingerprint[..8]
        );
        settings.engine_sha256 = "another".into();
        settings.fingerprint = settings.computed_fingerprint().unwrap();
        reading.multipv[0].cp = 20;
        Journal::open(&journal, &settings.fingerprint)
            .unwrap()
            .append(reading.clone(), &settings, "test".into())
            .unwrap();
        std::fs::write(
            dir.path().join("d1.jsonl"),
            format!("{}\n", serde_json::to_string(&reading).unwrap()),
        )
        .unwrap();
        let before = std::fs::read(&journal).unwrap();
        assert_eq!(tree_condition(dir.path(), Some(&journal), &schema).unwrap(), "unknown");
        reading.multipv[0].cp = 21;
        std::fs::write(
            dir.path().join("d1.jsonl"),
            format!("{}\n", serde_json::to_string(&reading).unwrap()),
        )
        .unwrap();
        assert_eq!(tree_condition(dir.path(), Some(&journal), &schema).unwrap(), "unknown");
        assert_eq!(std::fs::read(&journal).unwrap(), before);
    }
}
