//! 定跡の局面を別のエンジンで読み、main の値と大きく割れる局面を木の根の候補として並べる。

use super::*;
use crate::selfplay::{EngineConfig, EngineProcess};
use crossbeam_channel as chan;
use std::time::Duration;

#[derive(Args, Debug)]
pub(in crate::book_tree) struct CrossReadArgs {
    /// 定跡の元データの表 (TSV)
    #[arg(long)]
    master: PathBuf,
    /// 語彙と読み条件の表を置いたディレクトリ
    #[arg(long)]
    schema: Option<PathBuf>,
    /// 読む局面の表 (TSV)。見出しの `key` の列を使う (`master main-line` や `master walk` の表)
    #[arg(long)]
    positions: PathBuf,
    /// 表の `moves` の列 (初期局面からの USI 手順、`master walk` の表) の途中の局面もすべて読む
    #[arg(long)]
    along_moves: bool,
    /// 読むエンジン (USI)
    #[arg(long)]
    engine: PathBuf,
    /// エンジンに渡す USI option (Name=Value、繰り返し可)
    #[arg(long = "engine-option")]
    engine_options: Vec<String>,
    /// go に続ける指定
    #[arg(long, default_value = "nodes 10000000")]
    go: String,
    /// エンジン 1 つの置換表 (MB)
    #[arg(long, default_value_t = 256)]
    hash: u32,
    /// 同時に動かすエンジンの数 (それぞれ 1 スレッド)
    #[arg(long, default_value_t = 1)]
    parallel: usize,
    /// 1 局面の読みの上限秒数
    #[arg(long, default_value_t = 600)]
    timeout_secs: u64,
    /// 割れの閾値。手番の側から見て、別のエンジンの値が main の値よりこれ以上低い局面に印を付ける
    #[arg(long)]
    gap: i64,
    /// 局面ごとの表 (TSV)
    #[arg(long)]
    table: PathBuf,
    /// 印の付いた局面を根にした木の行の案 (tree enqueue --from の形、積まない)
    #[arg(long, requires_all = ["tag", "priority"])]
    enqueue_out: Option<PathBuf>,
    /// 木の行の id の先頭
    #[arg(long)]
    tag: Option<String>,
    /// 木の行の priority
    #[arg(long)]
    priority: Option<u32>,
    /// 木の行の段数
    #[arg(long, default_value_t = 6)]
    depth: usize,
    /// 木の行の opts.opp_n
    #[arg(long)]
    opp_n: Option<usize>,
    /// 木の行の opts.stop
    #[arg(long)]
    stop: Option<i32>,
    /// 木の行の opts.rounds
    #[arg(long)]
    rounds: Option<usize>,
    /// 木の行の opts.draw_black
    #[arg(long, allow_hyphen_values = true)]
    draw_black: Option<i32>,
    /// 木の行の opts.draw_white
    #[arg(long, allow_hyphen_values = true)]
    draw_white: Option<i32>,
}

impl CrossReadArgs {
    fn opts(&self) -> Opts {
        Opts {
            opp_n: self.opp_n,
            stop: self.stop,
            rounds: self.rounds,
            draw_black: self.draw_black,
            draw_white: self.draw_white,
            ..Opts::default()
        }
    }
}

const MATE_CAP: i64 = 30000;

/// 読む局面と、その局面の main の行。
struct Target {
    key: String,
    ply: usize,
    main: String,
    /// main の値 (手番の側から見た値)
    value: Option<i64>,
    kind: String,
}

#[derive(Default)]
struct Read {
    /// 読みに失敗した理由。失敗した局面も表に残す
    error: Option<String>,
    bestmove: String,
    /// 手番の側から見た値
    value: Option<i64>,
    depth: Option<u32>,
    nodes: Option<u64>,
}

fn read_keys(path: &Path, along_moves: bool) -> Result<Vec<String>> {
    let mut lines = BufReader::new(File::open(path)?).lines();
    let header = lines.next().context("局面の表が空です")??;
    let columns: Vec<&str> = header.split('\t').collect();
    let column = columns
        .iter()
        .position(|c| *c == "key")
        .context("局面の表に key の列がありません")?;
    let moves_column = if along_moves {
        Some(
            columns
                .iter()
                .position(|c| *c == "moves")
                .context("局面の表に moves の列がありません")?,
        )
    } else {
        None
    };
    let mut seen = BTreeSet::new();
    let mut keys = Vec::new();
    for (n, line) in lines.enumerate() {
        let line = line?;
        if line.is_empty() {
            continue;
        }
        let fields: Vec<&str> = line.split('\t').collect();
        if let Some(m) = moves_column {
            let moves = fields
                .get(m)
                .with_context(|| format!("局面の表の {} 行目に moves がありません", n + 2))?;
            let mut pos = crate::book_db::position_from_sfen(&format!("{HIRATE_KEY} 1"))?;
            for mv in moves.split_whitespace() {
                let key = strip_ply(&pos.to_sfen()).to_owned();
                if seen.insert(key.clone()) {
                    keys.push(key);
                }
                apply_usi_move(&mut pos, mv).with_context(|| {
                    format!("局面の表の {} 行目の手順が指せません: {mv}", n + 2)
                })?;
            }
        }
        let key = fields
            .get(column)
            .with_context(|| format!("局面の表の {} 行目に key がありません", n + 2))?;
        if !key.is_empty() && seen.insert((*key).to_owned()) {
            keys.push((*key).to_owned());
        }
    }
    Ok(keys)
}

fn mate_value(n: i64) -> i64 {
    let distance = n.abs().min(MATE_CAP);
    if n > 0 {
        MATE_CAP - distance
    } else {
        distance - MATE_CAP
    }
}

/// 最後の exact な主の読みの値。bound の付いた値で止まった読みでも、その前の exact な値を使う。
fn score_value(eval: &crate::selfplay::EvalLog) -> Option<i64> {
    use crate::selfplay::types::PrimaryScore;
    if let Some(primary) = &eval.last_exact_primary {
        return Some(match primary.score {
            PrimaryScore::Cp(cp) => i64::from(cp).clamp(-MATE_CAP, MATE_CAP),
            PrimaryScore::Mate(n) => mate_value(i64::from(n)),
            PrimaryScore::MateWin => MATE_CAP,
            PrimaryScore::MateLoss => -MATE_CAP,
        });
    }
    if eval.score_bound.is_some() {
        return None;
    }
    if let Some(cp) = eval.score_cp {
        return Some(i64::from(cp).clamp(-MATE_CAP, MATE_CAP));
    }
    if let Some(n) = eval.score_mate {
        return Some(mate_value(i64::from(n)));
    }
    eval.score_mate_sign.map(|s| if s > 0 { MATE_CAP } else { -MATE_CAP })
}

fn worker(
    args: &CrossReadArgs,
    id: usize,
    tasks: chan::Receiver<(usize, String)>,
    results: chan::Sender<Result<(usize, Read)>>,
) {
    let config = EngineConfig {
        path: args.engine.clone(),
        args: Vec::new(),
        threads: 1,
        hash_mb: args.hash,
        network_delay: None,
        network_delay2: None,
        minimum_thinking_time: None,
        slowmover: None,
        ponder: false,
        usi_options: args.engine_options.clone(),
    };
    let spawn = || EngineProcess::spawn(&config, format!("cross-read-{id}"));
    let mut engine = match spawn() {
        Ok(engine) => engine,
        Err(e) => {
            let _ = results.send(Err(e.context("エンジンを起動できません")));
            return;
        }
    };
    let timeout = Duration::from_secs(args.timeout_secs);
    for (index, sfen) in tasks {
        // 局面の間で置換表を持ち越すと、どのエンジンがどの順に読んだかで値が変わる。
        let outcome = engine.new_game().and_then(|()| {
            let o = engine.search_raw_go(&sfen, &args.go, timeout, None)?;
            ensure!(!o.timed_out, "読みが上限の時間を超えました");
            let eval = o.eval.as_ref();
            Ok(Read {
                error: None,
                bestmove: o.bestmove.clone().unwrap_or_default(),
                value: eval.and_then(score_value),
                depth: eval.and_then(|e| e.depth),
                nodes: eval.and_then(|e| e.nodes),
            })
        });
        let read = match outcome {
            Ok(read) => read,
            Err(e) => {
                // 失敗した後は応答の対応が保てないので、エンジンを起動し直して次の局面へ進む。
                engine = match spawn() {
                    Ok(engine) => engine,
                    Err(spawn_error) => {
                        let _ =
                            results.send(Err(spawn_error.context("エンジンを起動し直せません")));
                        return;
                    }
                };
                Read {
                    error: Some(format!("{e:#}").replace(['\t', '\r', '\n'], " ")),
                    ..Read::default()
                }
            }
        };
        if results.send(Ok((index, read))).is_err() {
            break;
        }
    }
}

pub(in crate::book_tree) fn run(args: CrossReadArgs) -> Result<()> {
    ensure!(args.gap > 0, "--gap は正の値が必要です");
    ensure!(args.parallel > 0, "--parallel は 1 以上が必要です");
    ensure!(args.depth > 0 && args.depth <= MAX_DEPTH, "depth は 1〜{MAX_DEPTH} が必要です");
    args.opts().check()?;
    if let Some(tag) = &args.tag {
        check_tag(tag)?;
    }
    ensure!(args.priority.is_none_or(|p| p <= MAX_PRIORITY), "priority が大きすぎます");
    for option in &args.engine_options {
        let name = option.split_once('=').map_or(option.as_str(), |(n, _)| n).trim();
        ensure!(
            !["Threads", "USI_Hash", "Hash"].iter().any(|n| name.eq_ignore_ascii_case(n)),
            "{name} は --engine-option で渡せません (1 スレッド、置換表は --hash)"
        );
    }
    let schema = Schema::load(args.schema.as_deref())?;
    let inputs = [
        ("--master", args.master.as_path()),
        ("--positions", args.positions.as_path()),
    ];
    reject_same_file(&args.table, &inputs)?;
    if let Some(out) = &args.enqueue_out {
        reject_same_file(out, &inputs)?;
        reject_same_file(out, &[("--table", args.table.as_path())])?;
    }
    let mut master = MasterIndex::open(&args.master, &schema)?;
    let mut targets = Vec::new();
    let mut skipped = 0usize;
    let mut no_ply = 0usize;
    for key in read_keys(&args.positions, args.along_moves)? {
        let rows = master.rows(&key)?;
        let Some(main) = rows.iter().find(|r| r.get("role") == "main") else {
            skipped += 1;
            continue;
        };
        // 手数の無い行は元データでは正しいが、position の手数と木の根に使えない。
        let ply: usize = match main.get("ply") {
            "" => 0,
            text => text.parse().with_context(|| format!("ply が読めません: {key}"))?,
        };
        if ply == 0 {
            no_ply += 1;
            continue;
        }
        targets.push(Target {
            ply,
            main: main.get("move").to_owned(),
            value: mean_eval(main.get("evals"))?.map(i64::from),
            kind: main.get("value_kind").to_owned(),
            key,
        });
    }
    eprintln!(
        "読む局面 {} (main の行が無く飛ばした局面 {skipped}、main の行に手数が無く飛ばした局面 {no_ply})",
        targets.len()
    );

    let (task_tx, task_rx) = chan::bounded(args.parallel * 2);
    let (result_tx, result_rx) = chan::unbounded();
    let mut reads: Vec<Option<Read>> = (0..targets.len()).map(|_| None).collect();
    std::thread::scope(|scope| -> Result<()> {
        let targets = &targets;
        scope.spawn(move || {
            for (i, t) in targets.iter().enumerate() {
                // 読む側が全部止まっていれば送り先が無いので、そこで終える。
                if task_tx.send((i, format!("{} {}", t.key, t.ply))).is_err() {
                    break;
                }
            }
        });
        for id in 0..args.parallel.min(targets.len()) {
            let (tasks, results) = (task_rx.clone(), result_tx.clone());
            let args = &args;
            scope.spawn(move || worker(args, id, tasks, results));
        }
        drop(task_rx);
        drop(result_tx);
        let mut done = 0;
        for result in result_rx {
            let (index, read) = result?;
            reads[index] = Some(read);
            done += 1;
            if done % 50 == 0 {
                eprintln!("読んだ局面 {done}/{}", targets.len());
            }
        }
        Ok(())
    })?;
    ensure!(reads.iter().all(Option::is_some), "読み終わらない局面があります");

    let mut table = tempfile::tempfile()?;
    writeln!(
        table,
        "key\tply\tside\tmain\tbook_value_black\tbook_kind\tother_value_black\tother_bestmove\tother_depth\tother_nodes\tgap_side\tflag\terror"
    )?;
    let mut queue = tempfile::tempfile()?;
    let mut flagged = 0;
    let mut failed = 0;
    let mut unvalued = 0;
    for (t, read) in targets.iter().zip(reads.iter().flatten()) {
        let sign = if side(&t.key) == "b" { 1 } else { -1 };
        let black = |v: Option<i64>| v.map_or_else(String::new, |v| (v * sign).to_string());
        // 手番の側から見て、別のエンジンが main の値よりどれだけ低く読んだか。
        let gap = t.value.zip(read.value).map(|(book, other)| book - other);
        let flag = gap.is_some_and(|g| g >= args.gap);
        writeln!(
            table,
            "{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}",
            t.key,
            t.ply,
            side(&t.key),
            t.main,
            black(t.value),
            t.kind,
            black(read.value),
            read.bestmove,
            read.depth.map_or_else(String::new, |d| d.to_string()),
            read.nodes.map_or_else(String::new, |n| n.to_string()),
            gap.map_or_else(String::new, |g| g.to_string()),
            if flag { "1" } else { "" },
            read.error.as_deref().unwrap_or_default()
        )?;
        failed += usize::from(read.error.is_some());
        unvalued += usize::from(read.error.is_none() && read.value.is_none());
        if !flag {
            continue;
        }
        flagged += 1;
        if args.enqueue_out.is_some() {
            let own = side(&t.key);
            let line = Line {
                id: queue_id(args.tag.as_deref().context("--tag が必要です")?, t.ply, &t.key, own),
                root: format!("sfen {} {}", t.key, t.ply),
                roots: Vec::new(),
                own: own.into(),
                depth: args.depth,
                priority: args.priority.context("--priority が必要です")?,
                hold: false,
                game: Vec::new(),
                opts: args.opts(),
                memo: Some(format!(
                    "cross-read gap={} main={} other={}",
                    gap.unwrap_or_default(),
                    t.main,
                    read.bestmove
                )),
                group: None,
            };
            line.check()?;
            serde_json::to_writer(&mut queue, &line)?;
            writeln!(queue)?;
        }
    }
    copy_output(&mut table, &args.table)?;
    if let Some(out) = &args.enqueue_out {
        copy_output(&mut queue, out)?;
    }
    eprintln!(
        "割れの印 {flagged} 局面 (--gap {})、読みに失敗した局面 {failed}、値の無い読み {unvalued}",
        args.gap
    );
    Ok(())
}

fn copy_output(file: &mut File, path: &Path) -> Result<()> {
    use std::io::{Seek, SeekFrom};
    file.seek(SeekFrom::Start(0))?;
    let parent = path.parent().filter(|p| !p.as_os_str().is_empty()).unwrap_or(Path::new("."));
    let mut out = tempfile::NamedTempFile::new_in(parent)?;
    std::io::copy(file, &mut out)?;
    out.persist(path).map_err(|e| e.error)?;
    Ok(())
}

// 偽のエンジンを sh で書くので unix に限る。
#[cfg(all(test, unix))]
mod tests;
