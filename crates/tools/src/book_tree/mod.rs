//! 条件付き台帳を共有する、独立した定跡の木の生成。

mod add;
mod add_reads;
mod app_import;
mod audit;
mod book_diff;
mod borrow;
mod check;
mod close_alternatives;
mod cycles;
mod deep;
mod estimate;
mod exit_report;
mod exits;
mod export;
mod file_lock;
mod game_gaps;
mod hold_early;
mod inventory;
mod journal;
mod kif_tree;
mod line_db;
mod lines;
mod live_import;
mod main_changes;
mod main_line;
mod master_index;
mod master_table;
mod memo;
mod model;
mod one_way;
mod opening_report;
mod output;
mod paths;
mod queue;
mod queue_review;
mod refutation;
mod register;
mod rejoin;
mod reply_graph;
mod reservation;
mod schema;
mod seeds;
mod service;
mod slice;
mod source_buckets;
mod status;
mod switch;
mod targets;
#[cfg(test)]
mod tests;
mod transfer;
mod unpromotion;
mod walk;

pub use borrow::{BorrowArgs, run as run_borrow};

use anyhow::Result;
use clap::{Args, Subcommand};
use journal::Journal;
use model::{Definition, Tree};
use std::path::PathBuf;

/// 木の常駐・取り込み・再生の入口。
#[derive(Args, Debug)]
pub struct TreeArgs {
    #[command(subcommand)]
    command: TreeCommand,
}

#[derive(Subcommand, Debug)]
enum TreeCommand {
    /// 自己対局の棋譜から次に読む木のキューの行を作る
    Seeds(seeds::SeedsArgs),
    /// キューの対象を共有エンジンで読む
    Serve(ServeArgs),
    /// 複数の台の進みと局面の増加を含む残り時間を表示する
    Status(status::StatusArgs),
    /// キューに対象を足す (検査してから追記し、受領を出す)
    Enqueue(queue::EnqueueArgs),
    /// 受領の範囲の対象が処理され、終わるまで待つ
    Wait(queue::WaitArgs),
    /// 受付と進みの写しから未着手の木を点検し、保留候補の行を書く
    QueueReview(Box<queue_review::QueueReviewArgs>),
    /// 別の台帳の読みを元の条件のまま足す
    ImportJournal(transfer::ImportJournalArgs),
    /// 台帳だけから木を再生成する
    Replay(ReplayArgs),
    /// 積む前の行を台帳だけで組み立て、台帳から組める局面と次に読む局面を数える
    Estimate(estimate::EstimateArgs),
    /// ready の木の手を定跡の元データの表に登録する
    Register(register::RegisterArgs),
    /// 読み終わった木のうち、登録していない出力先を一覧にする
    Inventory(inventory::InventoryArgs),
    /// 完了した木の延長線と実戦手の伝播が止まった理由を表示する
    Lines(lines::LinesArgs),
}

#[derive(Args, Debug, Clone)]
struct ReadingArgs {
    #[arg(long)]
    engine: PathBuf,
    #[arg(long = "engine-option")]
    engine_options: Vec<String>,
    #[arg(long)]
    nodes: u64,
    #[arg(long, default_value_t = 3)]
    multipv: usize,
    #[arg(long, default_value_t = 1024)]
    hash: u32,
    /// エンジン 1 プロセスあたりの探索スレッド数
    #[arg(long, value_name = "N", default_value_t = 1,
        value_parser = clap::builder::RangedU64ValueParser::<usize>::new().range(1..))]
    threads: usize,
}

fn parse_accepted_fingerprint(value: &str) -> std::result::Result<String, String> {
    if value.len() == 64 && value.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    {
        Ok(value.to_owned())
    } else {
        Err("fingerprint は 64 桁の小文字の 16 進数で指定してください".into())
    }
}

#[derive(Args, Debug)]
struct ServeArgs {
    /// 短い読みの上位 2 手の差がこの値以上なら本読みを省く
    #[arg(long, value_parser = clap::value_parser!(i32).range(0..))]
    skip_gap: Option<i32>,
    #[arg(long, default_value_t = 1_000_000, value_parser = clap::value_parser!(u64).range(1..))]
    skip_nodes: u64,

    /// 互換用の非推奨オプション (動作に影響しない)
    #[arg(long, value_name = "FP", value_parser = parse_accepted_fingerprint)]
    accept_fingerprint: Vec<String>,
    #[arg(long)]
    state: PathBuf,
    #[arg(long)]
    journal: Option<PathBuf>,
    /// `<state>/import/` から取り込んだ行の追記先。省略時は `--journal` に追記する
    #[arg(long)]
    imported_journal: Option<PathBuf>,
    #[command(flatten)]
    reading: ReadingArgs,
    #[arg(long, default_value_t = 16)]
    workers: usize,
    #[arg(long, default_value_t = 600)]
    stall_secs: u64,
    #[arg(long)]
    prefetch: bool,
    #[arg(long)]
    prefetch_workers: Option<usize>,
    #[arg(long, default_value_t = 0.25)]
    prefetch_preempt_below: f64,
    #[arg(long, default_value_t = model::PREFETCH_WORK)]
    prefetch_work: usize,
    /// 読みがノード数のこの割合を越えたら、その時点の MultiPV の上位の手の子を先読みに回す
    /// (`--prefetch` と一緒に使う。例 0.25)
    #[arg(long)]
    speculate_at: Option<f64>,
    /// 優先度 (キューの priority) がこの値以下の木の子の先読みを、それより優先度の低い木の本来の
    /// 読みより先に配り、横取りの対象から外す
    #[arg(long)]
    speculate_priority: Option<u32>,
    /// 同じ優先度の木の間では、伸ばし直しが無く (settle_rounds が 0)、線の長さの上限 (depth + extend) が
    /// この手数以下の木を先に読む。`<state>/short-first` があればその値を使う。どちらも無ければ受付順
    #[arg(long, value_name = "PLIES")]
    short_first: Option<usize>,
    #[arg(long, default_value_t = 3)]
    max_restarts: usize,
    /// 対象の出力の根。`<out-root>/<id>/<own>/g<世代>/` に書く。state に固定される
    #[arg(long)]
    out_root: PathBuf,
    /// キューの行で opts.opp_n を省いたときの既定
    #[arg(long, default_value_t = 2)]
    opp_n: usize,
    /// キューの行で opts.stop を省いたときの既定
    #[arg(long, default_value_t = 300)]
    stop: i32,
    /// キューの行で opts.stop_run を省いたときの既定
    #[arg(long, default_value_t = 1)]
    stop_run: usize,
    /// キューの行で opts.rounds を省いたときの既定
    #[arg(long, default_value_t = 3)]
    rounds: usize,
    /// キューの行で opts.extend を省いたときの既定
    #[arg(long, default_value_t = 0)]
    extend: usize,
    /// キューの行で opts.extend_rounds を省いたときの既定
    #[arg(long, default_value_t = 1)]
    extend_rounds: usize,
    /// キューの行で opts.settle_rounds を省いたときの既定
    #[arg(long, default_value_t = 0)]
    settle_rounds: usize,
    /// キューの行で opts.draw を省いたときの既定
    #[arg(long, default_value_t = 0, allow_hyphen_values = true)]
    draw: i32,
    /// 読みごとに探索の途中の info 行を `<trace-dir>/<起動の id>.jsonl` に追記する。
    /// state に固定されず、起動ごとに付け外しできる
    #[arg(long)]
    trace_dir: Option<PathBuf>,
    /// 木ごとの「要るのにまだ読みが無い局面」を、この秒数ごとに `<state>/pending.jsonl` に書き出す
    #[arg(long, value_name = "SECS", value_parser = clap::value_parser!(u64).range(1..))]
    pending_secs: Option<u64>,
}

#[derive(Args, Debug)]
struct ReplayArgs {
    #[arg(long)]
    journal: PathBuf,
    #[arg(long)]
    tree: PathBuf,
    /// 優先する読み条件の指紋。無い局面や省略時はノード上限最大、PV 行数最多、指紋最小の順で選ぶ
    #[arg(long)]
    fingerprint: Option<String>,
}

/// 定跡の元データの表を扱う入口。
#[derive(Args, Debug)]
pub struct MasterArgs {
    #[command(subcommand)]
    command: MasterCommand,
}

#[derive(Subcommand, Debug)]
enum MasterCommand {
    /// 元データへ行を追加・置換する
    Add(add::AddArgs),
    /// 読みのログから追加候補を作る
    AddReads(add_reads::AddReadsArgs),
    /// 台帳の上位二手の差から一本道の区間を一覧にする
    OneWay(one_way::OneWayArgs),
    /// 序盤の main の替わりを保留に戻す
    HoldEarly(hold_early::HoldEarlyArgs),
    /// 元データから定跡・プリセット・注釈を書き出す
    Export(export::ExportArgs),
    /// 2 つの定跡の局面と手の差分を表示する
    Diff(book_diff::DiffArgs),
    /// 元データの書式・局面・合法手を全件検査する
    Validate(master_table::ValidateArgs),
    /// 書き出した定跡とプリセットの整合性・到達局面・循環への入口を検査する
    Check(check::CheckArgs),
    /// 読みの値を book_backprop で伝播し、main が伝播後の 1 位から負ける局面を点検する
    Audit(Box<audit::AuditArgs>),
    /// 相手の定跡に無い手で定跡に戻ると、戻った先の値が手前で期待した値より下がる所を一覧にする
    Rejoin(rejoin::RejoinArgs),
    /// 相手の合法手で定跡に戻る千日手の循環を、自分の手番の手を外して塞ぐ手の組を出す
    Cycles(cycles::CyclesArgs),
    /// 自分は main、相手は強い対局の頻度か大きい定跡の手で指すとして辿り、自分が読み始める局面と重みを出す
    Walk(walk::WalkArgs),
    /// 自前の main と外部定跡の手をぶつけ、出口・値・強い対局の実績を一覧にする
    Compare(walk::compare::CompareArgs),
    /// 自分は main、相手は main・alt を指して到達する出口を一覧にする
    Exits(exits::ExitsArgs),
    /// 対局の手順と元データの抜けを一覧にする
    GameGaps(Box<game_gaps::GameGapsArgs>),
    /// 負けた局の崩れまでの抜けをつなぎ、伝播後の値と照合する
    GamePave(Box<game_gaps::pave::GamePaveArgs>),
    /// 注目の線の元データと完了した木を合わせ、伝播した値つき定跡を書き出す
    LineDb(line_db::LineDbArgs),
    /// 指定した値以上の出口に着く線を、定跡 DB から変化つき KIF に書き出す
    KifTree(kif_tree::KifTreeArgs),
    /// 注目の線と候補手の値・出所を JSON に書き出す
    Slice(slice::SliceArgs),
    /// 研究ノートの記録つき書き出しを台帳と登録用の木に変換する
    AppImport(app_import::Args),
    /// 先手と後手の main を交互に辿り、定跡が切れる所や木の行、評価値つき KIF を出す
    MainLine(main_line::MainLineArgs),
    /// 2 つの元データの main の変更を報告する
    MainChanges(main_changes::MainChangesArgs),
    /// 木の main に値が近い未展開の候補手を探す。
    CloseAlternatives(close_alternatives::CloseAlternativesArgs),
    /// walk の止まりと伝播の切れ目を、有望・塞ぎたい・浅い・値の出所が弱いに分けて報告する
    ExitReport(exit_report::ExitReportArgs),
    /// 戦型の候補ごとに RAMU の手を替えて辿り、出口の値・確度・強い対局の実績・危ない局面を比べる
    OpeningReport(Box<opening_report::OpeningReportArgs>),
    /// walk と同じ辿りで RAMU の手番の局面の main の伝播の値と外部定跡の値を比べ、食い違う局面を出す
    OppBookDiff(Box<walk::opp_book_diff::OppBookDiffArgs>),
    /// 対局で定跡を出たときの定跡の値と、その後の評価値・勝敗を局ごとに並べて版ごとに要約する
    ExitDrift(Box<game_gaps::drift::ExitDriftArgs>),
    /// 他者の対局を自分の側だけ main を指し続けた線として当て、出口ごとに局数・勝敗・定跡の値と評価値を並べる
    GameExits(Box<game_gaps::game_exits::GameExitsArgs>),
    /// 対局で指した側が長く読んだ手を、時間で止めた読みの条件つきで台帳の行に変換する
    GameReads(Box<game_gaps::reads::GameReadsArgs>),
    /// 定跡の局面を別のエンジンで読み、main の値と大きく割れる局面を木の根の候補として並べる
    CrossRead(Box<main_line::cross::CrossReadArgs>),
}

/// CLI の指定に従い元データを処理する。
pub fn run_master(args: MasterArgs) -> Result<()> {
    match args.command {
        MasterCommand::Add(args) => add::run(args),
        MasterCommand::AddReads(args) => add_reads::run(args),
        MasterCommand::OneWay(args) => one_way::run(args),
        MasterCommand::HoldEarly(args) => hold_early::run(args),
        MasterCommand::Export(args) => export::run(args),
        MasterCommand::Diff(args) => book_diff::run(args),
        MasterCommand::Validate(args) => master_table::run_validate(args),
        MasterCommand::Check(args) => check::run(args),
        MasterCommand::Audit(args) => audit::run(*args),
        MasterCommand::Rejoin(args) => rejoin::run(args),
        MasterCommand::Cycles(args) => cycles::run(args),
        MasterCommand::Walk(args) => walk::run(args),
        MasterCommand::Compare(args) => walk::compare::run(args),
        MasterCommand::Exits(args) => exits::run(args),
        MasterCommand::GameGaps(args) => game_gaps::run(*args),
        MasterCommand::GamePave(args) => game_gaps::pave::run(*args),
        MasterCommand::LineDb(args) => line_db::run(args),
        MasterCommand::AppImport(args) => app_import::run(args),
        MasterCommand::Slice(args) => slice::run(args),
        MasterCommand::KifTree(args) => kif_tree::run(args),
        MasterCommand::MainLine(args) => main_line::run(args),
        MasterCommand::MainChanges(args) => main_changes::run(args),
        MasterCommand::CloseAlternatives(args) => close_alternatives::run(args),
        MasterCommand::ExitReport(args) => exit_report::run(args),
        MasterCommand::OpeningReport(args) => opening_report::run(*args),
        MasterCommand::OppBookDiff(args) => walk::opp_book_diff::run(*args),
        MasterCommand::ExitDrift(args) => game_gaps::drift::run(*args),
        MasterCommand::GameExits(args) => game_gaps::game_exits::run(*args),
        MasterCommand::GameReads(args) => game_gaps::reads::run(*args),
        MasterCommand::CrossRead(args) => main_line::cross::run(*args),
    }
}

/// CLI の指定に従い木を処理する。
pub fn run(args: TreeArgs) -> Result<()> {
    match args.command {
        TreeCommand::Seeds(args) => seeds::run(args),
        TreeCommand::Serve(args) => service::serve(args),
        TreeCommand::Status(args) => status::run(args),
        TreeCommand::Enqueue(args) => queue::enqueue(args),
        TreeCommand::Wait(args) => queue::wait(args),
        TreeCommand::QueueReview(args) => queue_review::run(*args),
        TreeCommand::Register(args) => register::run(args),
        TreeCommand::Inventory(args) => inventory::run(args),
        TreeCommand::Lines(args) => lines::run(args),
        TreeCommand::ImportJournal(args) => transfer::run(args),
        TreeCommand::Estimate(args) => estimate::run(args),
        TreeCommand::Replay(args) => {
            let definition = Definition::load(&args.tree)?;
            paths::reject_collisions(&args.journal, None, &[&definition])?;
            if definition.skip.is_none()
                && definition.out.is_dir()
                && register::tree_readings(&definition.out)?.iter().any(|r| r.skipped.is_some())
            {
                anyhow::bail!("出力に skipped 構造行があります。replay 定義に skip が必要です");
            }
            // tree.lock を先に取る。後から起動した serve はこの dir を用意する前に tree.lock を見る。
            let output_lock = journal::LockedFile::open(&definition.out.join("tree.lock"))?;
            let root_locks = paths::lock_serve_roots(&definition.out)?;
            paths::reject_symlink(&args.journal)?;
            let journal_lock = journal::LockedFile::open(&args.journal)?;
            model::remove_candidates(&definition.out)?;
            let out = definition.out.clone();
            let result = (|| -> Result<bool> {
                let (journal, settings) = Journal::select(
                    journal_lock,
                    args.fingerprint.as_deref().or_else(|| {
                        definition.skip.as_ref().and(definition.fingerprint.as_deref())
                    }),
                )?;
                if definition.skip.is_some() && settings.is_none() {
                    anyhow::bail!("skip を使う replay は本読みの fingerprint を指定してください");
                }
                let mut tree = Tree::load(definition, settings.as_ref())?;
                tree.def.preferred_fingerprint =
                    args.fingerprint.clone().or(tree.def.preferred_fingerprint);
                loop {
                    let missing = tree.advance(&journal)?;
                    if tree.finished {
                        break;
                    }
                    if let Some((key, _)) = missing.first() {
                        anyhow::bail!("読みが足りない: {key} (不足 {} 局面)", missing.len());
                    }
                }
                tree.write_outputs()
            })();
            if result.is_err() {
                model::remove_candidates(&out)?;
                service::monitor(&out.join("STATUS"), "FAIL\n");
            }
            drop(root_locks);
            drop(output_lock);
            if !result? {
                anyhow::bail!("未展開手が上回る局面: 登録禁止。伸ばし直し回数を増やして再開する");
            }
            Ok(())
        }
    }
}
