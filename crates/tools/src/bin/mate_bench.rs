//! mate_bench - df-pn 詰み探索 (`go mate` と同じ solver) の局面集ベンチ
//!
//! # 使用方法
//!
//! ```bash
//! # やねうら王の詰将棋データセットの 11 手詰めから 1000 局面 (1000 行おき) を解き、
//! # 「最短 11 手の詰み」と照合する
//! cargo run --release -p tools --bin mate_bench -- \
//!   --input $SHOGI_DATA/tsume/yaneuraou-2020/mate11.sfen \
//!   --stride 1000 --limit 1000 --expect-mate-len 11 \
//!   --nodes 1000000 --out mate11.tsv
//!
//! # 実戦局面を手番そのままと手番反転 (詰めろ判定の使い方) の両方で解く
//! cargo run --release -p tools --bin mate_bench -- \
//!   --input positions.sfen --flip --time-ms 1000 --out real.tsv
//!
//! # 作品集 (各行 `<SFEN><TAB><作意手数>`) を最短手順モードで解き、作意手数と照合する
//! cargo run --release -p tools --bin mate_bench -- \
//!   --input works.tsv --shortest tsume --out works-result.tsv
//! ```
//!
//! 入力は読みながら解くので、メモリは局面数に依存しない (分位点は対数ヒストグラムで近似する)。
//! 出力の TSV は入力順で、1 行 1 局面の `sfen` `result` `pv_len` `nodes` `micros` `pv` `expect_len`。

use std::collections::BTreeMap;
use std::io::{BufRead, BufReader, BufWriter, Write};
use std::path::PathBuf;
use std::sync::Mutex;
use std::sync::atomic::AtomicBool;
use std::sync::mpsc::{Receiver, SyncSender, sync_channel};
use std::time::Instant;

use anyhow::{Context, Result, bail};
use clap::Parser;

use rshogi_core::mate::dfpn::{
    AlternativeKind, DfpnSolver, LeftoverCheck, MateLimits, MateLineKind, MateMode, MateProgress,
    MateResult, ShortestMode, WorkCheck,
};
use rshogi_core::position::Position;
use rshogi_core::types::Move;
use tools::output_path::ensure_safe_output_path;

#[derive(Parser)]
#[command(name = "mate_bench", about = "df-pn 詰み探索の局面集ベンチ")]
struct Cli {
    /// 入力 SFEN ファイル (1 行 1 局面。`sfen ` 接頭辞は外し、空行と `#` で始まる行は読み飛ばす)
    #[arg(long)]
    input: PathBuf,

    /// 有効な行のうち `index % stride == offset` の行だけを使う (調整用と評価用を分ける)
    #[arg(long, default_value_t = 1)]
    stride: usize,

    /// `--stride` と組で使う開始位置
    #[arg(long, default_value_t = 0)]
    offset: usize,

    /// 解く局面数の上限 (反転局面を含む。0 は無制限)
    #[arg(long, default_value_t = 0)]
    limit: usize,

    /// 手番を反転した局面も解く (元の手番側が王手されていない局面だけ)
    #[arg(long)]
    flip: bool,

    /// 1 局面あたりのノード数の上限 (0 は無制限)
    #[arg(long, default_value_t = 0)]
    nodes: u64,

    /// 1 局面あたりの時間の上限 (ミリ秒、0 は無制限)
    #[arg(long, default_value_t = 0)]
    time_ms: u64,

    /// 置換表のサイズ (MB、スレッドごと)
    #[arg(long, default_value_t = 64)]
    hash_mb: usize,

    /// 探索の進め方 (Speed / Power。USI の MateMode と同じ)
    #[arg(long, default_value = "Power", value_parser = parse_mode)]
    mode: MateMode,

    /// 最短手順を求める (USI の MateShortest と同じ)。`tsume` は詰将棋のルール (無駄合いを数えない、
    /// 同手数なら駒余りを避ける)、`all` は合駒を含むすべての応手を数える、`estimate` は `tsume` と同じ数え方の
    /// 正解手順を最短と証明せずに推定する。省略すると通常の詰み判定
    #[arg(long, value_parser = parse_shortest)]
    shortest: Option<ShortestMode>,

    /// `--shortest tsume` / `estimate` で、受け方が取り返せる合駒も、取った駒を戻した局面の詰み手数が合駒以外の
    /// 応手より延びなければ無駄合いとする (USI の MateRecapturableFutile と同じ)
    #[arg(long, requires = "shortest")]
    recapturable_futile: bool,

    /// 正解の詰み手数 (入力の行に `<TAB><手数>` があればその行はそちらを使う)。正解の分かっている局面で、
    /// 不詰・非対応の結果を誤りとして数える。この手数より短い詰み手順は、局面集の正解の側の誤りも
    /// ありうるので「要確認」として並べる。`--shortest` では、この手数より長い手順も「要確認」にする
    #[arg(long)]
    expect_mate_len: Option<usize>,

    /// 局面を並列に解くスレッド数 (時間を比べるときは 1)
    #[arg(long, default_value_t = 1)]
    jobs: usize,

    /// 1 局面を解くスレッド数 (置換表を共有する)
    #[arg(long, default_value_t = 1)]
    threads: usize,

    /// `--shortest tsume` の手順が駒余りで終わるとき、変長駒余りの候補 (手順上の受け方の局面で、手順の応手より
    /// 短く詰み、そこからの正解手順が駒余りなしで終わる応手) を探す。値は応手 1 つあたりのノード数の予算
    /// (0 は無制限)。TSV に `leftover` `leftover_unchecked` `leftover_complete` の列を足す
    #[arg(long)]
    check_leftover: Option<u64>,

    /// `--shortest tsume` の手順に、別の詰まし方 (余詰・迂回・手順前後・非限定・最終手余詰) と変同があるかを調べ、
    /// 作品として完全かを判定する。値は王手・応手 1 つにつき、読む段階 (詰むかの判定・手順の復元など) ごとの
    /// ノード数の予算 (0 は無制限)。TSV に `work` で始まる列を足す
    #[arg(long)]
    check_work: Option<u64>,

    /// `--shortest` で、最初の詰みの証明・手順の推定・その手数以内で詰む証明の各時点までのノード数と時間を
    /// TSV の列に足す。制限で打ち切った局面でも、そこまでに終えた段は残る
    #[arg(long, requires = "shortest", requires = "out")]
    stages: bool,

    /// 局面ごとの結果を書く TSV
    #[arg(long)]
    out: Option<PathBuf>,
}

/// 手順の手数と、それが分かった時点
type LineAt = (usize, MateProgress);

/// 最短の手順を求め終わるまでの途中の段 (`--stages`)。届かなかった段は `None`
#[derive(Default)]
struct Stages {
    proven: Option<MateProgress>,
    estimated: Option<LineAt>,
    bounded: Option<LineAt>,
}

impl Stages {
    fn reach(&mut self, kind: MateLineKind, len: usize, at: MateProgress) {
        let stage = match kind {
            MateLineKind::Estimated => &mut self.estimated,
            // 最短と確かめられなかった手順も最後に同じ種類で知らされるので、最初に証明した時点を残す
            MateLineKind::Bounded => &mut self.bounded,
        };
        stage.get_or_insert((len, at));
    }
}

struct Outcome {
    sfen: String,
    result: MateResult,
    nodes: u64,
    micros: u64,
    /// 正解の詰み手数 (入力の行か `--expect-mate-len`)
    expect: Option<usize>,
    /// 変長駒余りの候補 (`--check-leftover`)
    leftover: Option<LeftoverCheck>,
    /// 作品の検証の結果とかかった時間 (`--check-work`)
    work: Option<(WorkCheck, u64)>,
    stages: Stages,
}

/// 作品の検証の判定
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Verdict {
    /// 完全作: 指摘が無く、すべて調べた
    Perfect,
    /// 非限定・最終手余詰・変同だけがあり、すべて調べた
    Blemished,
    /// 余詰 (迂回・手順前後を含む) か駒余りがある
    Cooked,
    /// 調べきれなかった手があって、完全作か分からない
    Undecided,
}

impl Verdict {
    const ALL: [Verdict; 4] = [
        Verdict::Perfect,
        Verdict::Blemished,
        Verdict::Cooked,
        Verdict::Undecided,
    ];

    fn of(work: &WorkCheck) -> Self {
        let cooked = work.alternatives.iter().any(|a| a.kind.is_cook());
        if work.leftover || cooked && work.settled {
            Verdict::Cooked
        } else if cooked || !work.complete || !work.unchecked.is_empty() {
            Verdict::Undecided
        } else if !work.alternatives.is_empty() || !work.same_len_replies.is_empty() {
            Verdict::Blemished
        } else {
            Verdict::Perfect
        }
    }

    fn name(self) -> &'static str {
        match self {
            Verdict::Perfect => "perfect",
            Verdict::Blemished => "blemished",
            Verdict::Cooked => "cooked",
            Verdict::Undecided => "undecided",
        }
    }
}

fn kind_name(kind: AlternativeKind) -> &'static str {
    match kind {
        AlternativeKind::Cook => "cook",
        AlternativeKind::Detour => "detour",
        AlternativeKind::Transposition => "transposition",
        AlternativeKind::Placement => "placement",
        AlternativeKind::Promotion => "promotion",
        AlternativeKind::FinalMove => "final",
    }
}

/// TSV に足す列
#[derive(Clone, Copy)]
struct Columns {
    leftover: bool,
    work: bool,
    stages: bool,
}

impl Columns {
    const WORK: [&'static str; 10] = [
        "work",
        "work_pv",
        "work_alternatives",
        "work_lines",
        "work_same_len",
        "work_unchecked",
        "work_settled",
        "work_complete",
        "work_nodes",
        "work_micros",
    ];

    fn header(self) -> String {
        let mut names = vec![
            "sfen",
            "result",
            "pv_len",
            "nodes",
            "micros",
            "pv",
            "expect_len",
        ];
        if self.leftover {
            names.extend(["leftover", "leftover_unchecked", "leftover_complete"]);
        }
        if self.work {
            names.extend(Self::WORK);
        }
        if self.stages {
            names.extend([
                "proven_nodes",
                "proven_ms",
                "estimated_len",
                "estimated_nodes",
                "estimated_ms",
                "bounded_len",
                "bounded_nodes",
                "bounded_ms",
            ]);
        }
        names.join("\t")
    }
}

impl Outcome {
    fn tag(&self) -> &'static str {
        match self.result {
            MateResult::Mate(_) => "mate",
            MateResult::NoMate => "nomate",
            MateResult::Unknown => "unknown",
            MateResult::Unsupported => "unsupported",
        }
    }

    fn pv_len(&self) -> usize {
        match &self.result {
            MateResult::Mate(pv) => pv.len(),
            _ => 0,
        }
    }

    fn pv_usi(&self) -> String {
        match &self.result {
            MateResult::Mate(pv) => line_usi(pv),
            _ => String::new(),
        }
    }
}

fn line_usi(line: &[Move]) -> String {
    line.iter().map(|m| m.to_usi()).collect::<Vec<_>>().join(" ")
}

/// `items` を `f` で文字列にし、カンマで区切る
fn comma_list<T>(items: &[T], f: impl Fn(&T) -> String) -> String {
    items.iter().map(f).collect::<Vec<_>>().join(",")
}

/// 値の分布を対数の区間で数える (1 オクターブを 8 区間)。分位点は区間の上端で近似する。
struct LogHistogram {
    counts: Vec<u64>,
    total: u64,
}

impl LogHistogram {
    const SUB: f64 = 8.0;

    fn new() -> Self {
        Self {
            counts: vec![0; 64 * 8 + 1],
            total: 0,
        }
    }

    fn bucket(value: u64) -> usize {
        if value == 0 {
            0
        } else {
            1 + ((value as f64).log2() * Self::SUB).floor() as usize
        }
    }

    fn upper(bucket: usize) -> u64 {
        if bucket == 0 {
            0
        } else {
            (((bucket as f64) / Self::SUB).exp2()).ceil() as u64
        }
    }

    fn add(&mut self, value: u64) {
        let b = Self::bucket(value).min(self.counts.len() - 1);
        self.counts[b] += 1;
        self.total += 1;
    }

    fn percentile(&self, p: u64) -> u64 {
        if self.total == 0 {
            return 0;
        }
        let rank = (self.total * p).div_ceil(100).max(1);
        let mut seen = 0;
        for (b, &c) in self.counts.iter().enumerate() {
            seen += c;
            if seen >= rank {
                return Self::upper(b);
            }
        }
        Self::upper(self.counts.len() - 1)
    }
}

/// 集計 (局面数に依存しないメモリで持つ)
struct Summary {
    mate: usize,
    nomate: usize,
    unknown: usize,
    unsupported: usize,
    total_nodes: u64,
    nodes_hist: LogHistogram,
    micros_hist: LogHistogram,
    max_nodes: u64,
    max_micros: u64,
    /// ノード予算ごとの判定数
    within_budget: [usize; 5],
    /// 正解の詰み手数が分かっている局面数
    expect_known: usize,
    expect_wrong: usize,
    expect_too_short: usize,
    /// `--shortest` で正解より長い手順
    expect_too_long: usize,
    expect_shortest: usize,
    /// 作品の検証の判定ごとの局面数 (`Verdict::ALL` の順)
    verdicts: [usize; Verdict::ALL.len()],
}

const BUDGETS: [u64; 5] = [1_000, 10_000, 100_000, 1_000_000, 10_000_000];
/// 誤りとして標準出力に並べる局面数の上限
const MAX_REPORTED_ERRORS: usize = 50;

impl Summary {
    fn new() -> Self {
        Self {
            mate: 0,
            nomate: 0,
            unknown: 0,
            unsupported: 0,
            total_nodes: 0,
            nodes_hist: LogHistogram::new(),
            micros_hist: LogHistogram::new(),
            max_nodes: 0,
            max_micros: 0,
            within_budget: [0; 5],
            expect_known: 0,
            expect_wrong: 0,
            expect_too_short: 0,
            expect_too_long: 0,
            expect_shortest: 0,
            verdicts: [0; Verdict::ALL.len()],
        }
    }

    /// 1 局面を足す。正解と食い違うか要確認なら true。`shortest` は最短手順モードで解いたか。
    fn add(&mut self, o: &Outcome, shortest: bool) -> bool {
        self.total_nodes += o.nodes;
        match o.result {
            MateResult::Mate(_) => self.mate += 1,
            MateResult::NoMate => self.nomate += 1,
            MateResult::Unknown => self.unknown += 1,
            MateResult::Unsupported => self.unsupported += 1,
        }
        if matches!(o.result, MateResult::Mate(_) | MateResult::NoMate) {
            self.nodes_hist.add(o.nodes);
            self.micros_hist.add(o.micros);
            self.max_nodes = self.max_nodes.max(o.nodes);
            self.max_micros = self.max_micros.max(o.micros);
            for (count, &budget) in self.within_budget.iter_mut().zip(&BUDGETS) {
                *count += usize::from(o.nodes <= budget);
            }
        }
        if let Some((work, _)) = &o.work {
            self.verdicts[Verdict::of(work) as usize] += 1;
        }
        let Some(expect) = o.expect else {
            return false;
        };
        self.expect_known += 1;
        match o.result {
            MateResult::NoMate | MateResult::Unsupported => {
                self.expect_wrong += 1;
                true
            }
            MateResult::Mate(_) if o.pv_len() < expect => {
                self.expect_too_short += 1;
                true
            }
            MateResult::Mate(_) if shortest && o.pv_len() > expect => {
                self.expect_too_long += 1;
                true
            }
            MateResult::Mate(_) => {
                self.expect_shortest += usize::from(o.pv_len() == expect);
                false
            }
            MateResult::Unknown => false,
        }
    }
}

fn parse_shortest(name: &str) -> Result<ShortestMode, String> {
    ShortestMode::from_name(name).ok_or_else(|| format!("{name}: tsume / all / estimate のどれか"))
}

fn parse_mode(name: &str) -> Result<MateMode, String> {
    MateMode::from_name(name).ok_or_else(|| format!("{name}: Speed / Power のどちらか"))
}

/// TSV の 1 行 (`Columns::header` の列の順)
fn write_row(w: &mut impl Write, o: &Outcome, columns: Columns) -> std::io::Result<()> {
    write!(
        w,
        "{}\t{}\t{}\t{}\t{}\t{}\t{}",
        o.sfen,
        o.tag(),
        o.pv_len(),
        o.nodes,
        o.micros,
        o.pv_usi(),
        o.expect.map_or(String::new(), |n| n.to_string())
    )?;
    if columns.leftover {
        let (list, unchecked, complete) = match &o.leftover {
            Some(c) => (
                comma_list(&c.variations, |v| format!("{}:{}:{}", v.ply, v.reply.to_usi(), v.len)),
                c.unchecked.to_string(),
                c.complete.to_string(),
            ),
            None => (String::new(), String::new(), String::new()),
        };
        write!(w, "\t{list}\t{unchecked}\t{complete}")?;
    }
    if columns.work {
        match &o.work {
            Some((c, micros)) => {
                let alternatives = comma_list(&c.alternatives, |a| {
                    let len = a.ply + a.line.len();
                    let unproven = if a.shortest { "" } else { "?" };
                    format!("{}:{}:{}:{len}{unproven}", a.ply, a.mv.to_usi(), kind_name(a.kind))
                });
                write!(
                    w,
                    "\t{}\t{}\t{alternatives}\t{}\t{}\t{}\t{}\t{}\t{}\t{micros}",
                    Verdict::of(c).name(),
                    line_usi(&c.pv),
                    comma_list(&c.alternatives, |a| line_usi(&a.line)),
                    comma_list(&c.same_len_replies, |r| format!("{}:{}", r.ply, r.reply.to_usi())),
                    comma_list(&c.unchecked, |(ply, mv)| format!("{ply}:{}", mv.to_usi())),
                    c.settled,
                    c.complete,
                    c.nodes
                )?;
            }
            None => write!(w, "{}", "\t".repeat(Columns::WORK.len()))?,
        }
    }
    if columns.stages {
        match o.stages.proven {
            Some(at) => write!(w, "\t{}\t{}", at.nodes, at.elapsed_ms)?,
            None => write!(w, "\t\t")?,
        }
        for line in [o.stages.estimated, o.stages.bounded] {
            match line {
                Some((len, at)) => write!(w, "\t{len}\t{}\t{}", at.nodes, at.elapsed_ms)?,
                None => write!(w, "\t\t\t")?,
            }
        }
    }
    writeln!(w)
}

fn flip_side_to_move(sfen: &str) -> String {
    let mut fields: Vec<&str> = sfen.split_whitespace().collect();
    if fields.len() > 1 {
        fields[1] = if fields[1] == "b" { "w" } else { "b" };
    }
    fields.join(" ")
}

/// 解く局面の (通し番号, SFEN, 正解の詰み手数)
type Job = (usize, String, Option<usize>);

/// 入力の 1 行を SFEN と正解の詰み手数 (`<TAB><手数>` があれば) に分ける
fn parse_line(line: &str) -> Result<(String, Option<usize>)> {
    let (sfen, expect) = match line.split_once('\t') {
        Some((sfen, expect)) => {
            let expect = expect
                .trim()
                .parse()
                .with_context(|| format!("正解の詰み手数を読めない: {line}"))?;
            (sfen.trim(), Some(expect))
        }
        None => (line, None),
    };
    Ok((sfen.strip_prefix("sfen ").unwrap_or(sfen).to_string(), expect))
}

/// 入力を読み、使う局面に通し番号を付けて送る。`tickets` で未処理の件数に上限をかける。
fn feed(cli: &Cli, jobs_tx: SyncSender<Job>, tickets: Receiver<()>) -> Result<()> {
    let file = std::fs::File::open(&cli.input)
        .with_context(|| format!("{} を開けない", cli.input.display()))?;
    let mut line_index = 0usize;
    let mut sent = 0usize;
    for line in BufReader::new(file).lines() {
        let line = line?;
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let selected = line_index % cli.stride == cli.offset;
        line_index += 1;
        if !selected {
            continue;
        }
        let (sfen, expect) = parse_line(line)?;
        let expect = expect.or(cli.expect_mate_len);
        let mut pos = Position::new();
        pos.set_sfen(&sfen)
            .map_err(|e| anyhow::anyhow!("SFEN を読めない: {sfen}: {e:?}"))?;
        let flipped = (cli.flip && !pos.in_check()).then(|| flip_side_to_move(&sfen));
        // 反転局面は別の問題なので、正解の手数は付けない
        let jobs = std::iter::once((sfen, expect)).chain(flipped.map(|s| (s, None)));
        for (s, expect) in jobs {
            if tickets.recv().is_err() || jobs_tx.send((sent, s, expect)).is_err() {
                return Ok(());
            }
            sent += 1;
            // 上限に達したら次の行を読まない (その先の行が壊れていても上限までの結果を出す)
            if cli.limit != 0 && sent >= cli.limit {
                return Ok(());
            }
        }
    }
    Ok(())
}

fn solve_worker(
    cli: &Cli,
    jobs_rx: &Mutex<Receiver<Job>>,
    results_tx: SyncSender<(usize, Outcome)>,
) {
    let stop = AtomicBool::new(false);
    let limits = MateLimits {
        nodes: cli.nodes,
        time_ms: cli.time_ms,
    };
    let mut solver = DfpnSolver::with_mode(cli.hash_mb, cli.mode);
    solver.set_threads(cli.threads);
    solver.set_shortest(cli.shortest);
    solver.set_recapturable_futile(cli.recapturable_futile);
    loop {
        let job = jobs_rx.lock().expect("受け口のロック").recv();
        let Ok((index, sfen, expect)) = job else {
            break;
        };
        let mut pos = Position::new();
        pos.set_sfen(&sfen).expect("読み込み時に検査済み");
        let start = Instant::now();
        let mut stages = Stages::default();
        let result = solver.solve_with_lines(
            &mut pos,
            &limits,
            &stop,
            |_| {},
            |line| stages.reach(line.kind, line.pv.len(), line.at),
        );
        let nodes = solver.nodes();
        let micros = start.elapsed().as_micros() as u64;
        stages.proven = solver.proven_at();
        let leftover = match (&result, cli.check_leftover) {
            (MateResult::Mate(pv), Some(per_reply)) => {
                Some(solver.leftover_variations(&mut pos, pv, &limits, per_reply, &stop))
            }
            _ => None,
        };
        let work = match (&result, cli.check_work) {
            (MateResult::Mate(pv), Some(per_move)) => {
                let start = Instant::now();
                let check = solver.check_work(&mut pos, pv, &limits, per_move, &stop);
                check.map(|c| (c, start.elapsed().as_micros() as u64))
            }
            _ => None,
        };
        let outcome = Outcome {
            sfen,
            result,
            nodes,
            micros,
            expect,
            leftover,
            work,
            stages,
        };
        if results_tx.send((index, outcome)).is_err() {
            break;
        }
    }
}

fn main() -> Result<()> {
    let cli = Cli::parse();
    // worker が panic すると、その局面の結果を待つ並べ替えが止まって終わらなくなるので、panic したら即終了する
    let default_hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        default_hook(info);
        std::process::exit(101);
    }));
    if cli.stride == 0 || cli.offset >= cli.stride {
        bail!("--offset は --stride 未満にする");
    }
    if cli.check_leftover.is_some() && cli.shortest != Some(ShortestMode::Tsume) {
        bail!("--check-leftover は --shortest tsume と組で使う");
    }
    if cli.check_work.is_some() && cli.shortest != Some(ShortestMode::Tsume) {
        bail!("--check-work は --shortest tsume と組で使う");
    }
    if cli.recapturable_futile && cli.shortest == Some(ShortestMode::All) {
        bail!("--recapturable-futile は --shortest tsume か estimate と組で使う");
    }
    let jobs = cli.jobs.max(1);
    // 解いている途中と書き出し待ちの局面数の上限 (遅い局面があっても並べ替え待ちが膨らまない)
    let window = jobs * 64;

    let (jobs_tx, jobs_rx) = sync_channel::<Job>(jobs * 2);
    let (results_tx, results_rx) = sync_channel::<(usize, Outcome)>(jobs * 2);
    let (tickets_tx, tickets_rx) = sync_channel::<()>(window);
    for _ in 0..window {
        tickets_tx.send(()).expect("容量内");
    }
    let jobs_rx = Mutex::new(jobs_rx);

    let columns = Columns {
        leftover: cli.check_leftover.is_some(),
        work: cli.check_work.is_some(),
        stages: cli.stages,
    };
    let mut writer = match &cli.out {
        Some(path) => {
            ensure_safe_output_path(path, &cli.input)?;
            let mut w = BufWriter::new(
                std::fs::File::create(path)
                    .with_context(|| format!("{} を作れない", path.display()))?,
            );
            writeln!(w, "{}", columns.header())?;
            Some(w)
        }
        None => None,
    };

    let start = Instant::now();
    let mut summary = Summary::new();
    let mut reported = 0usize;
    // TSV の書き込みに失敗しても結果は最後まで受け取る (途中で受け取りをやめると、
    // 入力スレッドと worker が送り先の空きを待ち続けて終わらない)
    let mut write_error = None;
    let feed_result = std::thread::scope(|scope| -> Result<()> {
        let feeder = scope.spawn(|| feed(&cli, jobs_tx, tickets_rx));
        for _ in 0..jobs {
            let jobs_rx = &jobs_rx;
            let results_tx = results_tx.clone();
            let cli = &cli;
            std::thread::Builder::new()
                // 詰み探索の再帰は手数に比例して深くなる
                .stack_size(64 * 1024 * 1024)
                .spawn_scoped(scope, move || solve_worker(cli, jobs_rx, results_tx))
                .expect("スレッドを起動できない");
        }
        drop(results_tx);

        let mut pending: BTreeMap<usize, Outcome> = BTreeMap::new();
        let mut next = 0usize;
        for (index, outcome) in results_rx {
            pending.insert(index, outcome);
            while let Some(o) = pending.remove(&next) {
                if let Some(w) = writer.as_mut()
                    && write_error.is_none()
                    && let Err(e) = write_row(w, &o, columns)
                {
                    write_error = Some(e);
                }
                if summary.add(&o, cli.shortest.is_some()) && reported < MAX_REPORTED_ERRORS {
                    reported += 1;
                    let expect = o.expect.unwrap_or(0);
                    let label = match o.tag() {
                        "mate" if o.pv_len() < expect => "要確認 (正解より短い)",
                        "mate" => "要確認 (正解より長い)",
                        _ => "誤り",
                    };
                    println!(
                        "{label}: {} (手順 {} 手、正解 {expect} 手) {} {}",
                        o.tag(),
                        o.pv_len(),
                        o.sfen,
                        o.pv_usi()
                    );
                }
                next += 1;
                // 書き出したぶん次の局面を読ませる (読み手が先に終わっていれば送れなくてよい)
                let _ = tickets_tx.send(());
            }
        }
        feeder.join().expect("入力スレッドが panic した")
    });
    feed_result?;
    if let Some(e) = write_error {
        return Err(e).context("TSV に書き込めない");
    }
    if let Some(mut w) = writer {
        w.flush()?;
    }
    let wall_ms = start.elapsed().as_millis().max(1) as u64;

    let s = &summary;
    let total = s.mate + s.nomate + s.unknown + s.unsupported;
    println!(
        "局面 {total}: mate {} / nomate {} / unknown {} / unsupported {}",
        s.mate, s.nomate, s.unknown, s.unsupported
    );
    println!(
        "nodes {}、壁時計 {wall_ms} ms (jobs={jobs})、{} knps (全 job 合計)",
        s.total_nodes,
        s.total_nodes / wall_ms
    );
    println!(
        "判定できた局面 (分位点は区間の上端で近似): nodes 中央値 ~{} / 90% ~{} / 99% ~{} / 最大 {}、時間 (μs) 中央値 ~{} / 90% ~{} / 99% ~{} / 最大 {}",
        s.nodes_hist.percentile(50),
        s.nodes_hist.percentile(90),
        s.nodes_hist.percentile(99),
        s.max_nodes,
        s.micros_hist.percentile(50),
        s.micros_hist.percentile(90),
        s.micros_hist.percentile(99),
        s.max_micros
    );
    let curve: Vec<String> =
        BUDGETS.iter().zip(&s.within_budget).map(|(b, c)| format!("{b}:{c}")).collect();
    println!("ノード予算ごとの判定数: {}", curve.join(" "));
    if cli.check_work.is_some() {
        println!(
            "作品の検証 ({} 局面): 完全作 {} / 非限定・変同だけ {} / 余詰か駒余り {} / 未確定 {}",
            s.verdicts.iter().sum::<usize>(),
            s.verdicts[Verdict::Perfect as usize],
            s.verdicts[Verdict::Blemished as usize],
            s.verdicts[Verdict::Cooked as usize],
            s.verdicts[Verdict::Undecided as usize]
        );
    }
    if s.expect_known > 0 {
        let too_long = if cli.shortest.is_some() {
            format!(" / 正解より長い (要確認) {}", s.expect_too_long)
        } else {
            String::new()
        };
        println!(
            "正解の詰み手数との照合 ({} 局面): 誤り (不詰・非対応) {} / 正解より短い (要確認) {}{too_long} / 正解と同じ手数 {}",
            s.expect_known, s.expect_wrong, s.expect_too_short, s.expect_shortest
        );
        if s.expect_wrong > 0 {
            bail!("詰みの正解に対して不詰・非対応を返した局面がある");
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn log_histogram_percentiles_bound_the_values() {
        let mut h = LogHistogram::new();
        for v in 1..=1000u64 {
            h.add(v);
        }
        let p50 = h.percentile(50);
        // 区間の上端なので真値 (500) 以上、1/8 オクターブ (約 9%) 以内
        assert!((500..=546).contains(&p50), "{p50}");
        assert!(h.percentile(100) >= 1000);
        assert_eq!(LogHistogram::new().percentile(50), 0);
    }

    #[test]
    fn input_line_may_carry_the_expected_mate_length() {
        let sfen = "4k4/9/4P4/9/9/9/9/9/4K4 b G 1";
        assert_eq!(parse_line(sfen).unwrap(), (sfen.to_string(), None));
        assert_eq!(parse_line(&format!("sfen {sfen}\t1")).unwrap(), (sfen.to_string(), Some(1)));
        assert!(parse_line(&format!("{sfen}\tx")).is_err());
    }

    #[test]
    fn stage_columns_stay_aligned_when_a_stage_is_missing() {
        let at = |nodes| MateProgress {
            nodes,
            elapsed_ms: nodes / 10,
        };
        let mut o = Outcome {
            sfen: "s".to_string(),
            result: MateResult::Unknown,
            nodes: 300,
            micros: 1,
            expect: None,
            leftover: None,
            work: None,
            stages: Stages {
                proven: Some(at(100)),
                estimated: Some((5, at(200))),
                bounded: None,
            },
        };
        let row = |o: &Outcome| {
            let mut w = Vec::new();
            let columns = Columns {
                leftover: false,
                work: false,
                stages: true,
            };
            write_row(&mut w, o, columns).unwrap();
            String::from_utf8(w).unwrap()
        };
        assert_eq!(row(&o), "s\tunknown\t0\t300\t1\t\t\t100\t10\t5\t200\t20\t\t\t\n");
        let columns = row(&o).matches('\t').count();
        o.stages = Stages::default();
        assert_eq!(row(&o).matches('\t').count(), columns);
    }

    #[test]
    fn work_columns_describe_each_finding() {
        let sfen = "8k/9/9/6G1B/9/9/9/9/9 b 2Gsp 1";
        let mut pos = Position::new();
        pos.set_sfen(sfen).unwrap();
        let mut solver = DfpnSolver::new(16);
        solver.set_shortest(Some(ShortestMode::Tsume));
        let stop = AtomicBool::new(false);
        let limits = MateLimits::default();
        let result = solver.solve(&mut pos, &limits, &stop, |_| {});
        let MateResult::Mate(pv) = &result else {
            panic!("{result:?}");
        };
        let work = solver.check_work(&mut pos, pv, &limits, 0, &stop).unwrap();
        assert_eq!(Verdict::of(&work), Verdict::Cooked);
        let mut o = Outcome {
            sfen: sfen.to_string(),
            result,
            nodes: 1,
            micros: 1,
            expect: None,
            leftover: None,
            work: Some((work, 7)),
            stages: Stages::default(),
        };
        let columns = Columns {
            leftover: false,
            work: true,
            stages: false,
        };
        let header = columns.header();
        let row = |o: &Outcome| {
            let mut w = Vec::new();
            write_row(&mut w, o, columns).unwrap();
            let row = String::from_utf8(w).unwrap();
            let row = row.strip_suffix('\n').unwrap();
            assert_eq!(row.split('\t').count(), header.split('\t').count());
            header
                .split('\t')
                .map(str::to_string)
                .zip(row.split('\t').map(str::to_string))
                .collect::<Vec<_>>()
        };
        let cells = row(&o);
        let cell = |name: &str| cells.iter().find(|(n, _)| n == name).unwrap().1.as_str();
        assert_eq!(cell("work"), "cooked");
        assert_eq!(cell("work_pv"), "G*1b 1a1b 1d2c+ 1b1a G*1b");
        assert_eq!(
            cell("work_alternatives"),
            "0:G*2b:transposition:5,2:3d2c:cook:5,4:G*2b:final:5"
        );
        assert_eq!(cell("work_lines"), "G*2b 1a2b 1d2c+ 2b1a G*1b,3d2c 1b1a G*1b,G*2b");
        assert_eq!(cell("work_same_len"), "3:1b2a");
        assert_eq!(cell("work_unchecked"), "");
        assert_eq!(cell("work_settled"), "true");
        assert_eq!(cell("work_complete"), "true");
        assert_eq!(cell("work_micros"), "7");

        let (work, _) = o.work.as_mut().unwrap();
        work.settled = false;
        assert_eq!(Verdict::of(work), Verdict::Undecided);
        o.work = None;
        assert!(row(&o).iter().all(|(n, v)| !n.starts_with("work") || v.is_empty()));
    }

    #[test]
    fn stage_keeps_the_first_bound() {
        let at = |nodes| MateProgress {
            nodes,
            elapsed_ms: 0,
        };
        let mut stages = Stages::default();
        stages.reach(MateLineKind::Bounded, 7, at(100));
        stages.reach(MateLineKind::Bounded, 5, at(900));
        assert_eq!(stages.bounded, Some((7, at(100))));
    }

    #[test]
    fn flip_swaps_only_the_side_to_move() {
        assert_eq!(flip_side_to_move("4k4/9/9/9/9/9/9/9/4K4 b G 1"), "4k4/9/9/9/9/9/9/9/4K4 w G 1");
        assert_eq!(flip_side_to_move("4k4/9/9/9/9/9/9/9/4K4 w - 3"), "4k4/9/9/9/9/9/9/9/4K4 b - 3");
    }
}
