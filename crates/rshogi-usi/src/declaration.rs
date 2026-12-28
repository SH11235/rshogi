//! 入玉宣言探索 (`go declaration` と、通常対局で並行して走らせる探索) の設定と実行。

use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::Duration;

use anyhow::{Context, Result};
use rshogi_core::declaration::{DeclarationOptions, DeclarationResult, DeclarationSearch, Instant};
use rshogi_core::nnue::{NNUENetwork, get_network};
use rshogi_core::position::Position;
use rshogi_core::search::Search;

const DEFAULT_HASH_MB: usize = 256;

/// `Declaration*` と `GameDeclarationThreads` の値と、`go declaration` のスレッド。
pub(crate) struct DeclarationEngine {
    threads: usize,
    pub(crate) game_threads: usize,
    pub(crate) hash_mb: usize,
    eval_file: Option<String>,
    fv_scale: i32,
    /// `eval_file` を読んだもの。値を変えると捨て、次の isready か go で読み直す。
    network: Option<Arc<NNUENetwork>>,
    solver: Option<DeclarationSearch>,
    /// 終了時にソルバーを返す。panic したら `None`
    thread: Option<thread::JoinHandle<Option<DeclarationSearch>>>,
    stop: Arc<AtomicBool>,
    /// 応答を出す直前に下ろす。応答を読んだ GUI がすぐ送る isready を実行中と数えない。
    running: Arc<AtomicBool>,
}

impl DeclarationEngine {
    pub(crate) fn new() -> Self {
        Self {
            threads: 1,
            game_threads: 0,
            hash_mb: DEFAULT_HASH_MB,
            eval_file: None,
            fv_scale: 0,
            network: None,
            solver: None,
            thread: None,
            stop: Arc::new(AtomicBool::new(false)),
            running: Arc::new(AtomicBool::new(false)),
        }
    }

    pub(crate) fn option_lines() -> [String; 5] {
        [
            "option name DeclarationThreads type spin default 1 min 1 max 512".to_string(),
            "option name GameDeclarationThreads type spin default 0 min 0 max 512".to_string(),
            format!(
                "option name DeclarationHashMB type spin default {DEFAULT_HASH_MB} min 1 max 65536"
            ),
            "option name DeclarationEvalFile type string default <empty>".to_string(),
            "option name DeclarationFvScale type spin default 0 min 0 max 100".to_string(),
        ]
    }

    /// 自分の option なら適用して真を返す。
    pub(crate) fn set_option(&mut self, name: &str, value: &str) -> bool {
        match name {
            "DeclarationThreads" => {
                if let Ok(threads) = value.parse::<usize>()
                    && threads >= 1
                {
                    self.threads = threads.min(512);
                }
            }
            "GameDeclarationThreads" => {
                if let Ok(threads) = value.parse::<usize>() {
                    self.game_threads = threads.min(512);
                }
            }
            "DeclarationHashMB" => {
                if let Ok(size) = value.parse::<usize>()
                    && size >= 1
                {
                    self.hash_mb = size.min(65_536);
                }
            }
            "DeclarationEvalFile" => {
                self.eval_file =
                    (!value.is_empty() && value != "<empty>").then(|| value.to_string());
                self.network = None;
            }
            "DeclarationFvScale" => {
                if let Ok(scale @ 0..=100) = value.parse::<i32>() {
                    self.fv_scale = scale;
                    self.network = None;
                }
            }
            _ => return false,
        }
        true
    }

    /// 専用の評価関数。指定が無ければ `None`。
    pub(crate) fn load_network(&mut self) -> Result<Option<Arc<NNUENetwork>>> {
        let Some(path) = &self.eval_file else {
            return Ok(None);
        };
        if self.network.is_none() {
            let scale = (self.fv_scale > 0).then_some(self.fv_scale);
            let network = NNUENetwork::load_independent(Path::new(path), scale)
                .with_context(|| format!("failed to load DeclarationEvalFile {path}"))?;
            println!(
                "info string declaration NNUE loaded: {path} ({})",
                network.architecture_name()
            );
            self.network = Some(Arc::new(network));
        }
        Ok(self.network.clone())
    }

    /// 制限時間 `time_ms` (0 は無制限) の探索を別スレッドで始め、`declaration` で応答する。
    pub(crate) fn start(
        &mut self,
        position: &Position,
        search: Option<&Search>,
        time_ms: u64,
        suppress_response: Arc<AtomicBool>,
        stack_size: usize,
    ) -> Result<()> {
        // 評価関数の読み込みも制限時間に含める。
        let deadline = (time_ms > 0)
            .then(|| Instant::now().checked_add(Duration::from_millis(time_ms)))
            .flatten();
        let network = self.load_network()?;
        if network.is_none() && get_network().is_none() && !super::is_material_enabled() {
            println!("info string Warning: no evaluation is loaded; send isready first");
            println!("{}", response(&DeclarationResult::Unknown));
            return Ok(());
        }
        let options = DeclarationOptions {
            threads: self.threads,
            hash_mb: self.hash_mb,
            rule: search.map(Search::entering_king_rule).unwrap_or_default(),
            max_moves: search.map_or(0, Search::max_moves_to_draw),
            tune_params: search.map(Search::search_tune_params).unwrap_or_default(),
            network,
        };
        let position = position.clone();
        let mut solver = self.solver.take().unwrap_or_default();
        self.stop.store(false, Ordering::SeqCst);
        let stop = Arc::clone(&self.stop);
        self.running.store(true, Ordering::SeqCst);
        let running = Arc::clone(&self.running);
        let thread = thread::Builder::new().stack_size(stack_size).spawn(move || {
            // panic しても GUI は応答を待ち続けるので、捕まえて timeout として応答する。
            // panic = "abort" のビルド (production プロファイル) ではプロセスごと終了する。
            let solved = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                let side = position.side_to_move();
                let result =
                    solver.search(&position, side, &options, deadline, &stop, &mut |progress| {
                        let nps = progress.nodes * 1000 / progress.elapsed_ms.max(1);
                        println!(
                            "info time {} nodes {} nps {nps}",
                            progress.elapsed_ms, progress.nodes
                        );
                        super::flush_stdout();
                    });
                (solver, result)
            }));
            let (solver, result) = match solved {
                Ok((solver, result)) => (Some(solver), result),
                Err(_) => {
                    println!("info string declaration search panicked");
                    (None, DeclarationResult::Unknown)
                }
            };
            running.store(false, Ordering::SeqCst);
            if !suppress_response.load(Ordering::SeqCst) {
                if let DeclarationResult::Win { plies, .. } = result {
                    println!("info string declaration verified within {plies} plies");
                }
                println!("{}", response(&result));
                super::flush_stdout();
            }
            solver
        });
        match thread {
            Ok(thread) => self.thread = Some(thread),
            Err(error) => {
                self.running.store(false, Ordering::SeqCst);
                return Err(error).context("failed to start the declaration search");
            }
        }
        Ok(())
    }

    /// `go declaration` を止め、応答が出るまで待つ。
    pub(crate) fn stop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(thread) = self.thread.take() {
            self.solver = thread.join().ok().flatten();
        }
    }

    /// 前の探索から持ち越す証明と置換表を捨てる。
    pub(crate) fn discard_solver(&mut self) {
        self.stop();
        self.solver = None;
    }

    pub(crate) fn is_running(&self) -> bool {
        self.running.load(Ordering::SeqCst)
    }
}

fn response(result: &DeclarationResult) -> String {
    match result {
        DeclarationResult::Win { line, .. } => {
            let moves: Vec<String> = line.iter().map(|mv| mv.to_usi()).collect();
            format!("declaration {}", moves.join(" "))
        }
        DeclarationResult::NotFound => "declaration notfound".to_string(),
        DeclarationResult::Unknown => "declaration timeout".to_string(),
        DeclarationResult::Unsupported => "declaration notimplemented".to_string(),
    }
}
